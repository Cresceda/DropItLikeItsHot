//! Our own compiled shaders in place of the translator's output, chosen by the title
//! program's hash (`DILIH_SHADER_REPLACE`; the binding contract: `shaders/replace/README.md`).
//! Ported from larp (GPL-3.0-or-later, by CNF; `crates/larp-gpu/src/shader_replace.rs`), its
//! checks kept, its interface DILIH's.
//!
//! The folder ([`folder`]) is `DILIH_SHADER_REPLACE=<folder>` when that is set (`0`: off),
//! else `shader-replace` beside the executable when that exists (the build compiles
//! `shaders/replace/` there). No folder: nothing changes.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the log names a program by, and
//! `vertex`, `pixel`, `compute` or `mesh`. Only the code is replaced: the translation still
//! runs (or comes from the shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a replacement binds a
//! subset of what the translation binds, checked against the container's `PSV0` at the
//! program's first use; a replacement that binds more is refused and the translation runs.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views it traces with
//! ray queries ([`View`]): added to the interface as a lifted query's (`RayQueries::tlas_srvs`,
//! `t<SLOT_HW_TLAS_FIRST + k> space1`). `<hash>.<stage>.interface` gives a program the
//! translator refuses an interface made from the console layout ([`without_translation`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use dilih_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_HW_TLAS_FIRST, SLOT_HW_TLAS_LAST, SLOT_STRIDES,
    SLOT_TABLE_STRIDES, StaticSampler, USER_DATA_SPACE, USER_WIDE_GROUPS_X, UserData, is_tlas_slot,
};
use dilih_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

/// The host view heap's null slot replacements are written for (`min(slot, 999999)`): a heap of
/// 1,000,000 views (`descriptor::host::PORTABLE_VIEWS`, every NVIDIA card). On a host whose heap
/// is another size every replacement is refused.
pub const NULL_SLOT: u32 = 999_999;

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw, structured), 6 to 9 UAV
    /// (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// A `RaytracingAccelerationStructure` (DXIL resource kind 16, in `PSV0` records of
    /// version 1 and later; a raw SRV by its type).
    structure: bool,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_HW_TLAS_FIRST + k> space1` is the one the title's view names that begins at dword
/// `dword` of the descriptor table at root parameter `slot`, as a lifted ray query's
/// (`RayQueries::tlas_srvs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
}

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> wide-groups`: user-data dword `index` is the host's count of groups along X
///   of a dispatch it runs as rows (`USER_WIDE_GROUPS_X`; 0 for one of at most 65,535);
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the strides of the view heap's buffer
///   views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex, `n` from 0 without gaps.
#[derive(Debug, Clone, Default, PartialEq)]
struct Interface {
    wide_groups: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

/// A usable file of the folder.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (compiled without validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    views: Vec<View>,
    interface: Option<Interface>,
}

type Files = HashMap<(String, &'static str), File>;

/// The usable files of the folder, read at the first lookup; `None`: no folder.
static FOLDER: OnceLock<Option<Files>> = OnceLock::new();

/// Programs replaced; files refused (when the folder was read, or at a program's first use);
/// programs replaced without a translation.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static WITHOUT: AtomicU64 = AtomicU64::new(0);

fn files() -> Option<&'static Files> {
    FOLDER
        .get_or_init(|| {
            let dir = folder(std::env::var_os("DILIH_SHADER_REPLACE"), std::env::current_exe().ok())?;
            match read(&dir) {
                Ok((files, refused)) => {
                    REFUSED.fetch_add(refused, Relaxed);
                    tracing::info!(
                        folder = %dir.display(),
                        usable = files.len(),
                        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
                        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
                        refused,
                        "shader replacements: folder read"
                    );
                    Some(files)
                }
                Err(why) => {
                    tracing::warn!("shader replacements: {why}; none used");
                    None
                }
            }
        })
        .as_ref()
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    files()?.get(&(hash.to_owned(), stage))
}

/// The replacements' folder: `DILIH_SHADER_REPLACE` when set (`0` or empty: none), else
/// `shader-replace` beside the executable `exe` when it is a folder.
fn folder(var: Option<std::ffi::OsString>, exe: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = var {
        return (!dir.is_empty() && dir != "0").then(|| PathBuf::from(dir));
    }
    let dir = exe?.parent()?.join("shader-replace");
    dir.is_dir().then_some(dir)
}

/// The usable files of `dir` and how many were refused (each said in a line).
fn read(dir: &Path) -> Result<(Files, u64), String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let mut refuse = |path: &Path, why: String| {
        refused += 1;
        tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
    };
    let entries = std::fs::read_dir(dir).map_err(|e| format!("the folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    let ext = |p: &Path, e: &str| p.extension().is_some_and(|x| x == e);
    for path in paths.iter().filter(|p| !ext(p, "views") && !ext(p, "interface")) {
        match load(path) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => refuse(path, why),
        }
    }
    for path in paths.iter().filter(|p| ext(p, "views")) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let Some((hash, stage, _)) = key(name, ".views") else {
            refuse(path, "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned());
            continue;
        };
        let key = (hash, stage);
        if !files.contains_key(&key) {
            refuse(path, format!("structure views with no usable {}.{}.dxil beside them", key.0, key.1));
            continue;
        }
        match std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}")).and_then(|t| views(&t)) {
            Ok(views) => files.get_mut(&key).expect("checked above").views = views,
            Err(why) => {
                // The container was written to trace these views: without them it is not used.
                let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                refuse(path, format!("{why}; the replacement {name} beside it is not used"));
            }
        }
    }
    for path in paths.iter().filter(|p| ext(p, "interface")) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let Some((hash, stage, _)) = key(name, ".interface") else {
            refuse(path, "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned());
            continue;
        };
        let key = (hash, stage);
        if !files.contains_key(&key) {
            refuse(path, format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
            continue;
        }
        match std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}")).and_then(|t| interface_file(&t)) {
            Ok(i) => files.get_mut(&key).expect("checked above").interface = Some(i),
            Err(why) => refuse(path, why),
        }
    }
    Ok((files, refused))
}

/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

/// The lines of a file without comments (`#`) and blank lines, numbered from 1.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .enumerate()
        .map(|(n, l)| (n + 1, l.split('#').next().unwrap_or_default().trim()))
        .filter(|(_, l)| !l.is_empty())
}

/// The structure views a `.views` file declares: one per line, `<k> <root parameter> <dword>`
/// (decimal), `k` below the lifted queries' slots and each at most once, the dword a multiple
/// of 8 (a view descriptor is 32 bytes).
fn views(text: &str) -> Result<Vec<View>, String> {
    let count = u32::from(SLOT_HW_TLAS_LAST - SLOT_HW_TLAS_FIRST + 1);
    let mut views: Vec<View> = Vec::new();
    for (n, line) in lines(text) {
        let bad = |what: &str| format!("line {n}: {what} (a line is `<k> <root parameter> <dword>`)");
        if line == "heap" || line.ends_with("positions") {
            // larp's structures in heap slots and its pool of positions: DILIH's host has neither.
            return Err(bad(&format!("`{line}`: DILIH's host shows no structures in heap slots and keeps no pool of positions")));
        }
        let words: Vec<u32> =
            line.split_whitespace().map(str::parse).collect::<Result<_, _>>().map_err(|_| bad("not decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= count {
            return Err(bad(&format!("structure view {k}: there are {count} (t{SLOT_HW_TLAS_FIRST}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok(views)
}

/// What an `.interface` file declares ([`Interface`]).
fn interface_file(text: &str) -> Result<Interface, String> {
    let mut f = Interface::default();
    for (n, line) in lines(text) {
        let bad = |what: &str| format!("line {n}: {what}");
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            ["user", index, "wide-groups"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.wide_groups.replace(index).is_some() {
                    return Err(bad("the wide groups declared twice"));
                }
            }
            ["user", _, "group-base"] => {
                return Err(bad("larp's group base: DILIH runs a wide dispatch as rows, `user <index> wide-groups`"));
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => return Err(bad("not `user <index> wide-groups`, `strides` or `sampler <n> <four hex words> [compare]`")),
        }
    }
    Ok(f)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is refused.
fn load(path: &Path) -> Result<((String, &'static str), File), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let (hash, stage, _) = key(name, ".dxil").ok_or(
        "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, .interface)",
    )?;
    let bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    let (bytes, digest_set, bindings) = container(bytes, stage)?;
    Ok(((hash, stage), File { path: path.to_owned(), bytes, digest_set, bindings, views: Vec::new(), interface: None }))
}

/// A replacement's container for `stage` checked: its bytes (the digest set if it did not
/// match: compiled without validation), whether it was set, and its bindings.
fn container(mut bytes: Vec<u8>, stage: &str) -> Result<(Vec<u8>, bool, Vec<Binding>), String> {
    let kind = STAGES.iter().find(|s| s.0 == stage).ok_or("no such stage")?.1;
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    let size = bytes.get(24..28).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")) as usize);
    if size != Some(bytes.len()) {
        return Err(format!("{} bytes, its container {size:?}", bytes.len()));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let before = bytes[4..20].to_vec();
    dilih_shader::emit::sign(&mut bytes);
    let digest_set = bytes[4..20] != before[..];
    Ok((bytes, digest_set, bindings))
}

/// The resources a container binds by register (`PSV0`: the runtime info's size and the info,
/// the resource count, the record size, the records, each starting type, space, lower and upper
/// register, from version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of binding `b`'s kind for a
/// stage translated as `host` (`pipeline::host::stage_bindings`): user data as root constants
/// at `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs raw), immediate
/// samplers at `s<n> space0`. A structure binds only at a host structure's slot, and nothing
/// else binds there.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs),
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_tlas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_tlas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0 [{}]",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
        host.samplers.iter().map(|w| format!("{:x}/{:x}/{:x}/{:x}", w[0], w[1], w[2], w[3])).collect::<Vec<_>>().join(" "),
    )
}

/// `host` with the structure views `views` declared as a lifted query's. A view the
/// translation already declares must be declared at the same place; why not otherwise.
fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let slot = SLOT_HW_TLAS_FIRST + v.k;
        match host.ray_queries.tlas_srvs.iter().find(|q| q.0 == slot) {
            Some(&(_, table, dword)) if (table, dword) != (v.slot, v.dword) => {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter \
                     {table} dword {dword}",
                    v.k, v.slot, v.dword
                ));
            }
            Some(_) => {}
            None => with.ray_queries.tlas_srvs.push((slot, v.slot, v.dword)),
        }
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
    }
    Ok(with)
}

/// `host` as the replacement `file` makes it, or why the replacement is refused. `null_slot`:
/// the null slot of this host's view heap (0: not known).
fn replaced(file: &File, host: &HostShader, null_slot: u32, native_rt: bool) -> Result<HostShader, String> {
    if null_slot != 0 && null_slot != NULL_SLOT {
        return Err(format!("it is written for a view heap whose null slot is {NULL_SLOT}, this host's is {null_slot}"));
    }
    if !file.views.is_empty() && !native_rt {
        return Err("it traces structure views, which need native ray tracing (DILIH_RT_NATIVE=1)".to_owned());
    }
    let mut with = with_views(host, &file.views)?;
    let undeclared = file.bindings.iter().find(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))
    });
    if let Some(b) = undeclared {
        return Err(format!(
            "it binds {b}, which the host does not declare for this program (it declares: {})",
            interface(&with)
        ));
    }
    with.dxil = file.bytes.clone();
    // The replacement's own code says how it reads its views: no place is shown an unsigned
    // twin for it (`HostShader::half_views`).
    with.half_views.clear();
    Ok(with)
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a usable one, in place
/// of `host`'s code, with the structure views it declares added to the interface. The file's
/// path when it did; with none or a refused one `host` is left as it was.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let file = file(hash, stage)?;
    let null_slot = dilih_shader::emit::view_heap_limit();
    match replaced(file, host, null_slot, crate::hwrt::requested()) {
        Ok(with) => *host = with,
        Err(why) => {
            static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if !said.iter().any(|h| h == hash) {
                said.push(hash.to_owned());
                REFUSED.fetch_add(1, Relaxed);
                tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}; the translation is used");
            }
            return None;
        }
    }
    REPLACED.fetch_add(1, Relaxed);
    let views = file
        .views
        .iter()
        .map(|v| format!("t{}={}/{}", SLOT_HW_TLAS_FIRST + v.k, v.slot, v.dword))
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views,
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

/// Program `hash` of `stage` does not translate: said if the folder has a replacement for it
/// without an `.interface`, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else { return };
    if file.interface.is_none() {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement not used: the program does not translate, and its binding interface comes from the \
             translation (an .interface file gives it one)"
        );
    }
}

/// For program `hash` of `stage`, which does not translate, the interface its replacement's
/// `.interface` file asks for, if the folder has both: what [`apply`] then puts the replacement
/// in. Made from the console layout `native`:
/// - user data for each `Constants` and `Table` parameter: dword `d` at index `user_data + d`;
/// - the strides and placed words `t<SLOT_TABLE_STRIDES>` when a table holds views;
/// - root descriptors as root views `b`, `t` or `u<root parameter> space1` by the kind the
///   used-resource list gives;
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused, as is a layout parameter of another kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    match interface_of(native, f) {
        Ok(host) => {
            WITHOUT.fetch_add(1, Relaxed);
            tracing::info!(
                hash,
                stage,
                file = %file.path.display(),
                interface = %interface(&host),
                "shader does not translate: its replacement's interface is made from the console layout and its \
                 .interface file"
            );
            Some(host)
        }
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
            None
        }
    }
}

fn interface_of(native: &NativeProgram, f: &Interface) -> Result<HostShader, String> {
    if dilih_shader::spill::is_spilled(native) {
        return Err("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        ray_queries: Default::default(),
        half_views: Vec::new(),
        table_reads: None,
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return Err(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return Err(format!("a layout parameter of kind {n}")),
        }
    }
    if native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler)) {
        host.root_srvs.push(SLOT_TABLE_STRIDES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    if let Some(index) = f.wide_groups {
        if host.user_data.iter().any(|u| u.index == index) {
            return Err(format!("user-data dword {index} is the layout's and the wide groups'"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_WIDE_GROUPS_X), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let mut s = StaticSampler::from_words(words);
        if compare {
            s.filter |= 0x80;
        }
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    Ok(host)
}

/// Programs replaced, files refused, programs replaced without a translation, since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), WITHOUT.load(Relaxed)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![1],
            user_data: vec![UserData { index: 5, slot: 1, root: RootType::Table, dword: 0 }],
            samplers: vec![[0; 4]],
            static_samplers: vec![StaticSampler::from_words([0; 4])],
            root_cbvs: vec![],
            root_srvs: vec![SLOT_TABLE_STRIDES],
            root_uavs: vec![],
            root_indexed_views: vec![],
            ray_queries: Default::default(),
            half_views: vec![(1, 8)],
            table_reads: None,
        }
    }

    fn file(bindings: Vec<Binding>, views: Vec<View>) -> File {
        File { path: "x".into(), bytes: vec![9, 9], digest_set: false, bindings, views, interface: None }
    }

    const fn b(kind: u32, space: u32, register: u32) -> Binding {
        Binding { kind, space, lower: register, upper: register, structure: false }
    }

    #[test]
    fn keys_are_hash_and_stage() {
        assert_eq!(key("0123456789abcdef.compute.dxil", ".dxil").map(|k| (k.0, k.1)), Some(("0123456789abcdef".into(), "compute")));
        assert!(key("0123456789ABCDEF.compute.dxil", ".dxil").is_none());
        assert!(key("0123456789abcde.pixel.dxil", ".dxil").is_none());
        assert!(key("0123456789abcdef.hull.dxil", ".dxil").is_none());
        assert!(key("0123456789abcdef.pixel.views", ".dxil").is_none());
    }

    #[test]
    fn folder_is_the_switch_or_beside_the_exe() {
        assert_eq!(folder(Some("0".into()), None), None);
        assert_eq!(folder(Some("".into()), None), None);
        assert_eq!(folder(Some("C:/r".into()), None), Some(PathBuf::from("C:/r")));
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("dilih.exe");
        assert_eq!(folder(None, Some(exe.clone())), None);
        std::fs::create_dir(dir.path().join("shader-replace")).unwrap();
        assert_eq!(folder(None, Some(exe)), Some(dir.path().join("shader-replace")));
    }

    #[test]
    fn views_parse_and_refuse() {
        assert_eq!(views("# c\n0 1 8\n2 1 56 # x\n").unwrap(), vec![View { k: 0, slot: 1, dword: 8 }, View { k: 2, slot: 1, dword: 56 }]);
        for bad in ["", "0 1 9", "0 1 8\n0 1 16", "12 1 8", "0 1", "0 1 8 positions", "heap\n0 1 8", "a b c"] {
            assert!(views(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn interface_files_parse_and_refuse() {
        let f = interface_file("user 7 wide-groups\nstrides\nsampler 0 0 00c00000 18500000 0\nsampler 1 92 0 0 0 compare\n").unwrap();
        assert_eq!(f.wide_groups, Some(7));
        assert!(f.strides);
        assert_eq!(f.samplers, vec![([0, 0xc0_0000, 0x1850_0000, 0], false), ([0x92, 0, 0, 0], true)]);
        for bad in ["user 7 group-base", "sampler 1 0 0 0 0", "sampler 0 0 0 0 0 x", "user 1 wide-groups\nuser 2 wide-groups", "what"] {
            assert!(interface_file(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_replacement_binding_the_interface_is_used() {
        let bindings = vec![b(2, 0, 0), b(4, 1, u32::from(SLOT_TABLE_STRIDES)), b(1, 0, 0)];
        let with = replaced(&file(bindings, vec![]), &host(), NULL_SLOT, false).unwrap();
        assert_eq!(with.dxil, vec![9, 9]);
        assert!(with.half_views.is_empty());
        assert_eq!(with.user_data, host().user_data);
    }

    #[test]
    fn a_replacement_binding_more_is_refused() {
        // larp's view shifts at t253: not ours.
        for extra in [b(4, 1, 253), b(7, 1, 4), b(2, 1, 2), b(1, 0, 1), b(3, 1, 252), b(2, 0, 1)] {
            let why = replaced(&file(vec![b(2, 0, 0), extra], vec![]), &host(), 0, true).unwrap_err();
            assert!(why.contains("which the host does not declare") && why.contains("raw SRVs t space1 [252]"), "{why}");
        }
        let unbounded = Binding { kind: 4, space: 1, lower: 0, upper: u32::MAX, structure: false };
        assert!(replaced(&file(vec![unbounded], vec![]), &host(), 0, true).is_err());
    }

    #[test]
    fn structures_bind_only_at_declared_views() {
        let tlas = Binding { structure: true, ..b(4, 1, u32::from(SLOT_HW_TLAS_FIRST)) };
        assert!(replaced(&file(vec![tlas], vec![]), &host(), 0, true).is_err());
        let v = View { k: 0, slot: 1, dword: 8 };
        let with = replaced(&file(vec![tlas], vec![v]), &host(), 0, true).unwrap();
        assert_eq!(with.ray_queries.tlas_srvs, vec![(SLOT_HW_TLAS_FIRST, 1, 8)]);
        assert!(with.root_srvs.contains(&SLOT_HW_TLAS_FIRST));
        // A raw view at a structure's slot, and views without native ray tracing.
        assert!(replaced(&file(vec![b(4, 1, u32::from(SLOT_HW_TLAS_FIRST))], vec![v]), &host(), 0, true).is_err());
        assert!(replaced(&file(vec![tlas], vec![v]), &host(), 0, false).unwrap_err().contains("native ray tracing"));
        // The translation's own view at another place.
        let mut lifted = host();
        lifted.ray_queries.tlas_srvs.push((SLOT_HW_TLAS_FIRST, 1, 16));
        assert!(replaced(&file(vec![tlas], vec![v]), &lifted, 0, true).unwrap_err().contains("the translation at"));
    }

    #[test]
    fn another_heap_size_is_refused() {
        let why = replaced(&file(vec![], vec![]), &host(), (1 << 21) - 1, true).unwrap_err();
        assert!(why.contains("null slot"), "{why}");
    }

    #[test]
    fn containers_with_a_root_signature_or_another_stage_are_refused() {
        // A DXBC container of the parts given (no DXIL program: refused before any other check).
        fn dxbc(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
            let mut out = b"DXBC".to_vec();
            out.extend([0; 16]);
            out.extend(1u16.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            let head = 32 + 4 * parts.len();
            let total = head + parts.iter().map(|p| 8 + p.1.len()).sum::<usize>();
            out.extend((total as u32).to_le_bytes());
            out.extend((parts.len() as u32).to_le_bytes());
            let mut at = head;
            for p in parts {
                out.extend((at as u32).to_le_bytes());
                at += 8 + p.1.len();
            }
            for (cc, data) in parts {
                out.extend(*cc);
                out.extend((data.len() as u32).to_le_bytes());
                out.extend(*data);
            }
            out
        }
        assert!(container(dxbc(&[(b"RTS0", &[0; 4])]), "compute").unwrap_err().contains("DXIL"));
        let mut cut = dxbc(&[(b"PSV0", &[0; 4])]);
        cut.push(0);
        assert!(container(cut, "compute").unwrap_err().contains("bytes"));
        assert!(container(b"nope".to_vec(), "compute").is_err());
    }

    #[test]
    fn psv0_records_are_read() {
        let mut psv = Vec::new();
        psv.extend(4u32.to_le_bytes()); // runtime info of 4 bytes
        psv.extend([0; 4]);
        psv.extend(2u32.to_le_bytes()); // two records
        psv.extend(24u32.to_le_bytes()); // of 24 bytes
        for (kind, space, reg, rkind) in [(4u32, 1u32, 230u32, 16u32), (2, 0, 0, 0)] {
            for w in [kind, space, reg, reg, rkind, 0] {
                psv.extend(w.to_le_bytes());
            }
        }
        let mut bytes = b"DXBC".to_vec();
        bytes.extend([0; 16]);
        bytes.extend([1, 0, 0, 0]);
        let total = 36 + 8 + psv.len();
        bytes.extend((total as u32).to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(36u32.to_le_bytes());
        bytes.extend(b"PSV0");
        bytes.extend((psv.len() as u32).to_le_bytes());
        bytes.extend(&psv);
        let c = Container::parse(&bytes).unwrap();
        let got = bindings(&c).unwrap();
        assert_eq!(got, vec![Binding { structure: true, ..b(4, 1, 230) }, b(2, 0, 0)]);
        assert_eq!(got[0].to_string(), "ray-tracing structure t230 space1");
    }

    #[test]
    fn interfaces_are_made_from_the_layout() {
        use dilih_shader::RootParam;
        let native = NativeProgram {
            layout: vec![
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 0 },
                RootParam { root: RootType::Descriptor, table_offset_dwords: 0, sgprs: 2, base_register: 0, user_data: 6, slot: 2 },
            ],
            used: vec![
                dilih_shader::UsedResource { kind: ResourceType::Srv, root: RootType::Table, table_offset_dwords: 0, lower_bound: 0, stride: 0, dwords: 8, user_data: 4, slot: 0 },
                dilih_shader::UsedResource { kind: ResourceType::Uav, root: RootType::Descriptor, table_offset_dwords: 0, lower_bound: 0, stride: 0, dwords: 2, user_data: 6, slot: 2 },
            ],
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 0,
            io: Default::default(),
            code: Vec::new(),
        };
        let f = interface_file("user 9 wide-groups\nstrides\nsampler 0 0 0 0 0\n").unwrap();
        let host = interface_of(&native, &f).unwrap();
        assert_eq!(host.user_data.iter().map(|u| u.index).collect::<Vec<_>>(), vec![4, 9]);
        assert_eq!(host.root_uavs, vec![2]);
        assert_eq!(host.root_srvs, vec![SLOT_TABLE_STRIDES, SLOT_STRIDES]);
        assert_eq!(host.static_samplers.len(), 1);
        let clash = interface_file("user 4 wide-groups").unwrap();
        assert!(interface_of(&native, &clash).is_err());
    }
}
