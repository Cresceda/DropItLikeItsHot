//! Survey shader containers: bitcode, console additions and native code.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::scanmemo::Index;

use anyhow::Result;
use dilih_game::sgd5;
use dilih_shader::gfx10::{self, Instruction};
use dilih_shader::{Container, DxilProgram, FourCC, HwStage, ShaderError, native_programs};

/// Files above this size are skipped (read whole into memory for now).
pub(crate) const MAX_FILE: u64 = 2 << 30;

/// A shader container in a file: as is, or packed in an SGD5 record.
pub(crate) enum Source<'a> {
    Raw { offset: usize, data: &'a [u8] },
    Packed(sgd5::Record<'a>),
}

impl Source<'_> {
    /// The container bytes; `None` if a packed record is corrupt.
    pub(crate) fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Source::Raw { data, .. } => Some(Cow::Borrowed(data)),
            Source::Packed(r) => r.unpack().map(Cow::Owned),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Source::Raw { offset, .. } => format!("@{offset:#x}"),
            Source::Packed(r) => format!("@{:#x} {}", r.offset, r.name.unwrap_or("?")),
        }
    }
}

/// The packed records of SGD5 data, and every container stored as is (the
/// executable keeps some records uncompressed), found by its magic.
///
/// (A file this finds nothing in is not read again by `dilih shaders`,
/// `crate::scanmemo`: when it comes to find containers it did not find
/// before, `scanmemo::VERSION` is to be raised.)
pub(crate) fn sources(data: &[u8]) -> Vec<Source<'_>> {
    let mut out: Vec<Source<'_>> = Vec::new();
    if sgd5::is_sgd5(data) {
        out.extend(sgd5::records(data).map(Source::Packed));
    }
    let raw = memchr::memmem::find_iter(data, b"DXBC")
        .filter(|&offset| Container::parse(&data[offset..]).is_ok())
        .map(|offset| Source::Raw {
            offset,
            data: &data[offset..],
        });
    out.extend(raw);
    out
}

/// Spans closer than this are read as one (a gap this small costs less to read than to seek over).
const SPAN_GAP: u64 = 1 << 20;

/// Where `sources`, found in a file of `len` bytes, are (`crate::scanmemo::Index`): a record's
/// [`sgd5::Record::span`], a container stored as is to the end of the file (its bytes run to
/// there, and so does the hash the cache keys it by).
pub(crate) fn index_of(sources: &[Source<'_>], len: u64) -> Index {
    let mut at = Vec::with_capacity(sources.len());
    let mut spans: Vec<(u64, u64)> = Vec::with_capacity(sources.len());
    for s in sources {
        let (packed, offset, (start, end)) = match s {
            Source::Raw { offset, .. } => (false, *offset as u64, (*offset as u64, len)),
            Source::Packed(r) => {
                let (a, b) = r.span();
                (true, r.offset as u64, (a as u64, b as u64))
            }
        };
        at.push((packed, offset));
        spans.push((start, end));
    }
    spans.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (a, b) in spans {
        match merged.last_mut() {
            Some(last) if a <= last.1.saturating_add(SPAN_GAP) => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    Index { at, spans: merged }
}

/// The sources `index` names in `data` (the file's bytes in the index's spans; elsewhere the
/// file's or zero), the same as [`sources`] finds in the whole file; `None` if one is not there.
pub(crate) fn indexed<'a>(data: &'a [u8], index: &Index) -> Option<Vec<Source<'a>>> {
    index
        .at
        .iter()
        .map(|&(packed, offset)| {
            let offset = usize::try_from(offset).ok()?;
            if packed {
                sgd5::record_at(data, offset).map(Source::Packed)
            } else {
                let tail = data.get(offset..)?;
                Container::parse(tail).is_ok().then_some(Source::Raw { offset, data: tail })
            }
        })
        .collect()
}

/// The file at `path`, `len` bytes, with only `index`'s spans read (the rest zero, never touched).
pub(crate) fn read_indexed(path: &Path, len: u64, index: &Index) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let mut data = vec![0; usize::try_from(len).map_err(std::io::Error::other)?];
    for &(start, end) in &index.spans {
        let span = data
            .get_mut(usize::try_from(start).unwrap_or(usize::MAX)..usize::try_from(end).unwrap_or(usize::MAX))
            .ok_or_else(|| std::io::Error::other("span past the end"))?;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(span)?;
    }
    Ok(data)
}

#[derive(Default)]
struct Totals {
    containers: usize,
    with_dxil_part: usize,
    with_bitcode: usize,
    standard_layout: usize,
    xdat: usize,
    xbop: usize,
    kinds: BTreeMap<String, usize>,
    with_native: usize,
    native_stages: BTreeMap<HwStage, usize>,
    native_errors: BTreeMap<String, usize>,
    decoded: usize,
    instructions: usize,
    unnamed: BTreeMap<String, usize>,
    decode_errors: BTreeMap<&'static str, usize>,
    files_with_shaders: usize,
}

pub fn run(paths: Vec<PathBuf>, verbose: bool, disasm: bool, only: &[String]) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let mut t = Totals::default();
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if entry.metadata().map(|m| m.len()).unwrap_or(0) > MAX_FILE {
                eprintln!("skipping large file {}", path.display());
                continue;
            }
            let Ok(data) = std::fs::read(path) else {
                continue;
            };
            let mut found_here = 0;
            for source in sources(&data) {
                let Some(bytes) = source.bytes() else {
                    eprintln!("corrupt record {}{}", path.display(), source.label());
                    continue;
                };
                let Ok(container) = Container::parse(&bytes) else {
                    continue;
                };
                // (`--only`) The shaders named, by the hash a run's log names them by.
                if !only.is_empty() {
                    let hash = blake3::hash(&bytes).to_hex();
                    if !only.iter().any(|h| h.trim().eq_ignore_ascii_case(&hash[..16])) {
                        continue;
                    }
                }
                found_here += 1;
                t.containers += 1;
                let dxil = container.part(FourCC::DXIL).or(container.part(FourCC::ACCC));
                t.with_dxil_part += usize::from(dxil.is_some());
                let program = dxil.and_then(|p| DxilProgram::parse(p.data).ok());
                let mut listing = Vec::new();
                // Independent of the bitcode: titles may strip it.
                let native = match dxil.map(|p| native_programs(p.data)) {
                    Some(Ok(programs)) if !programs.is_empty() => {
                        t.with_native += 1;
                        let mut list = Vec::new();
                        for n in &programs {
                            *t.native_stages.entry(n.stage).or_default() += 1;
                            list.push(format!("{:?} {} B", n.stage, n.code.len()));
                            if disasm {
                                listing.push(format!(
                                    "    {:?} tag {:016x} (DILIH_NAN_ORIGIN)",
                                    n.stage,
                                    dilih_shader::emit::code_tag(&n.code)
                                ));
                                listing.push(format!("    {:?} stage I/O: {:?}", n.stage, n.io));
                                listing.extend(n.layout.iter().map(|p| format!("    {p:?}")));
                                listing.extend(n.used.iter().map(|u| format!("    {u:?}")));
                            }
                            match gfx10::decode(&n.code) {
                                Ok(insts) => {
                                    t.decoded += 1;
                                    t.instructions += insts.len();
                                    for i in insts.iter().filter(|i| i.name().is_none()) {
                                        let key = format!("{:?} {:#x}", i.encoding, i.opcode);
                                        *t.unnamed.entry(key).or_default() += 1;
                                    }
                                    if disasm {
                                        listing.extend(
                                            insts.iter().map(|i| format_instruction(i, n.wave64)),
                                        );
                                    }
                                }
                                Err(e) => {
                                    let reason = match e {
                                        ShaderError::Isa { reason, .. } => reason,
                                        _ => "other",
                                    };
                                    *t.decode_errors.entry(reason).or_default() += 1;
                                    list.push(format!("({e})"));
                                }
                            }
                        }
                        format!(", native {}", list.join(" "))
                    }
                    Some(Err(e)) => {
                        *t.native_errors.entry(e.to_string()).or_default() += 1;
                        format!(", native: {e}")
                    }
                    _ => String::new(),
                };
                let line = match &program {
                    Some(p) => {
                        t.with_bitcode += 1;
                        let x = p.xbox_extras();
                        t.standard_layout += usize::from(p.is_standard_layout());
                        t.xdat += usize::from(x.xdat);
                        t.xbop += usize::from(x.xbop);
                        *t.kinds.entry(format!("{:?}", p.kind)).or_default() += 1;
                        format!(
                            "{:?} sm{}.{} bitcode {} B, xdat {}, xbop {}",
                            p.kind,
                            p.shader_model.0,
                            p.shader_model.1,
                            p.bitcode.len(),
                            x.xdat,
                            x.xbop
                        )
                    }
                    None => "no parsable DXIL program".to_owned(),
                } + &native;
                if verbose {
                    // As a run's log and a replay name it (`hash=`).
                    let hash = blake3::hash(&bytes).to_hex();
                    println!("{}{} #{}: {line}", path.display(), source.label(), &hash[..16]);
                    for l in &listing {
                        println!("{l}");
                    }
                }
            }
            t.files_with_shaders += usize::from(found_here > 0);
        }
    }
    println!(
        "containers found       {} (in {} files)",
        t.containers, t.files_with_shaders
    );
    println!("  with DXIL part       {}", t.with_dxil_part);
    println!("  with LLVM bitcode    {}", t.with_bitcode);
    println!("  PC-standard layout   {}", t.standard_layout);
    println!("  XDAT prefix          {}", t.xdat);
    println!("  xbop trailer         {}", t.xbop);
    for (k, n) in &t.kinds {
        println!("  {k:<20} {n}");
    }
    println!("  with native code     {}", t.with_native);
    for (stage, n) in &t.native_stages {
        println!("    {:<18} {n}", format!("{stage:?}"));
    }
    for (e, n) in &t.native_errors {
        println!("  native unreadable    {n}: {e}");
    }
    if t.with_native > 0 {
        println!(
            "  decoded programs     {} ({} instructions)",
            t.decoded, t.instructions
        );
        for (e, n) in &t.decode_errors {
            println!("  decode failed        {n}: {e}");
        }
        let mut unnamed: Vec<_> = t.unnamed.iter().collect();
        unnamed.sort_by_key(|&(_, n)| std::cmp::Reverse(*n));
        for (op, n) in unnamed.iter().take(10) {
            println!("  opcode not in table  {op} x{n}");
        }
    }
    if t.containers == 0 {
        println!("(none found: shaders may sit in compressed or encrypted archives)");
    }
    Ok(())
}

fn format_instruction(i: &Instruction, wave64: bool) -> String {
    let words: Vec<_> = i.words.iter().map(|w| format!("{w:08X}")).collect();
    let text = match i.name() {
        Some(_) => i.text(wave64),
        None => format!("<{:?} {:#x}>", i.encoding, i.opcode),
    };
    format!("    {:06x}: {:<44} {text}", i.offset, words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A container with no parts: the header alone (made up, no title's bytes).
    fn container() -> Vec<u8> {
        let mut c = b"DXBC".to_vec();
        c.extend_from_slice(&[7; 16]);
        c.extend_from_slice(&[1, 0, 0, 0]);
        c.extend_from_slice(&0x20u32.to_le_bytes());
        c.extend_from_slice(&0u32.to_le_bytes());
        c
    }

    /// An SGD5 record as `dilih_game::sgd5` reads it; its "packed" bytes are filler.
    fn record(name: &str, packed: &[u8]) -> Vec<u8> {
        let n = (packed.len() + 12) as u32;
        let mut r = vec![0, name.len() as u8 + 1];
        r.extend_from_slice(name.as_bytes());
        r.extend_from_slice(&[0, 0x32]);
        for v in [n, 0x000D_DCE7, n, 64] {
            r.extend_from_slice(&v.to_le_bytes());
        }
        r.extend_from_slice(packed);
        r
    }

    /// The same source: the same kind, place and bytes.
    fn same(a: &Source<'_>, b: &Source<'_>) -> bool {
        match (a, b) {
            (Source::Raw { offset: x, data: d }, Source::Raw { offset: y, data: e }) => x == y && d == e,
            (Source::Packed(r), Source::Packed(s)) => r == s,
            _ => false,
        }
    }

    /// A made-up title file: records and a container among megabytes of filler. Read only
    /// where its index says, the very same sources are found, and far fewer bytes are read.
    #[test]
    fn an_indexed_file_gives_the_same_sources_from_its_spans() {
        let dir = std::env::temp_dir().join(format!("dilih-shader-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut file = b"SGD5".to_vec();
        file.extend(vec![0x5A; 3 << 20]);
        file.extend(record("VS_first_0011aabb_Wrapped", &[1; 300]));
        file.extend(record(&format!("PS_{}_Wrapped", "z".repeat(40)), &[2; 500]));
        file.extend(vec![0x5A; 3 << 20]);
        file.extend(record("CS_far", &[3; 40]));
        file.extend(vec![0x5A; 3 << 20]);
        file.extend(container());
        file.extend(vec![0x5A; 1000]);
        let path = dir.join("title.pak");
        std::fs::write(&path, &file).unwrap();
        let len = file.len() as u64;

        let whole = std::fs::read(&path).unwrap();
        let found = sources(&whole);
        assert_eq!(found.len(), 4);
        let index = index_of(&found, len);
        assert_eq!(index.spans.len(), 3, "the two near records share a span: {:?}", index.spans);
        assert!(index.spans.iter().map(|(a, b)| b - a).sum::<u64>() < 3000);
        let part = read_indexed(&path, len, &index).unwrap();
        let again = indexed(&part, &index).unwrap();
        assert_eq!(again.len(), found.len());
        assert!(found.iter().zip(&again).all(|(a, b)| same(a, b)));
        // The whole file gives them too (a file read whole, then indexed).
        assert!(indexed(&whole, &index).unwrap().iter().zip(&found).all(|(a, b)| same(a, b)));

        // A source not where the index says: no sources (the file is then read whole).
        let mut wrong = index.clone();
        wrong.at[0].1 += 1;
        assert!(indexed(&part, &wrong).is_none());
        // A span past the end of the file: an error.
        let mut past = index.clone();
        past.spans.push((len, len + 10));
        assert!(read_indexed(&path, len, &past).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
