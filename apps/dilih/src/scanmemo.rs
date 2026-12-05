//! Which files of the game's folder hold no shader, remembered between passes
//! of `dilih shaders` (`DILIH_SHADER_SCAN_MEMO`, on by default; `=0`: every
//! file is read, as before).
//!
//! The pass that translates the title's shaders ahead of a run (the
//! launchers run it whenever DILIH or a switch its shaders depend on changes)
//! reads every file of the game's folder up to 2 GB whole, one after the
//! other on one thread, and looks through its bytes for shader containers;
//! only the translating itself runs on every processor. On the development PC
//! (prepare.log, 2026-12-01) it took 203 s for 25,782 shaders: the first
//! 1,000 were counted 126 s in, 21,000 more in the 26 s after that, the last
//! 3,800 in another 51 s. Most of the pass went by before and between the
//! files that hold shaders, on files that hold none (textures, audio, video,
//! models), the same ones at every pass; how much of it was their reading the
//! log does not say, and the pass's last line now does (files and megabytes
//! not read again).
//!
//! A file that was read whole and held no shader is written down with its
//! length and its time of last change; while both stay what they were it is
//! not read again. Files that hold shaders are read as before (their shaders
//! are what the pass translates), and so is every file the list does not
//! know, has with another length or time, or was written down by a pass that
//! looked for less ([`VERSION`]).
//!
//! Files that hold shaders get an index (`DILIH_SHADER_INDEX`, on; `=0`: read whole, as
//! before): where each shader source starts, and the byte spans that hold them. While the file's
//! length and time stay, the pass reads only those spans ([`crate::shader::read_indexed`]) and
//! finds the very same sources in them; if a span does not read or a source is not found
//! again, the file is read whole.
//!
//! Only a hint, as the pass itself is: a shader the pass does not translate is
//! translated when the title first makes a pipeline with it.
//!
//! The list is `scan\shader-scan.txt` in the cache folder: a first line with
//! the version, then `length<TAB>changed<TAB>sources<TAB>path` per file, or
//! `length<TAB>changed<TAB>sources<TAB>index<TAB>path` for a file with an index (a build
//! without indexes reads such a line as a file it does not know, and drops it when it
//! writes the list, so builds with and without indexes share one cache folder and [`VERSION`]
//! stays: it says what a pass looks for, which the index does not change). It names files of the
//! user's own folder and stays with the other derived data.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// What a pass looks for. A list written by another version is not used:
/// to be raised whenever `crate::shader::sources` finds containers it did
/// not find before.
pub(crate) const VERSION: u32 = 1;

const HEAD: &str = "dilih shader scan";
const FILE: &str = "shader-scan.txt";
/// A pass that is stopped keeps what it found up to here.
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// Whether files known to hold no shader are left out.
pub(crate) fn on() -> bool {
    std::env::var_os("DILIH_SHADER_SCAN_MEMO").is_none_or(|v| v != "0")
}

/// Whether files that hold shaders are read only where their shaders are.
pub(crate) fn index_on() -> bool {
    std::env::var_os("DILIH_SHADER_INDEX").is_none_or(|v| v != "0")
}

/// Where a file's shader sources are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Index {
    /// Each source in the order the pass found it: an SGD5 record (`true`, its marker's offset)
    /// or a container stored as is (`false`, its start).
    pub(crate) at: Vec<(bool, u64)>,
    /// The bytes that hold them, `(start, end)`, in order and apart.
    pub(crate) spans: Vec<(u64, u64)>,
}

impl Index {
    fn text(&self) -> String {
        let at: Vec<String> = self.at.iter().map(|&(packed, o)| format!("{}{o}", if packed { 'p' } else { 'r' })).collect();
        let spans: Vec<String> = self.spans.iter().map(|(a, b)| format!("{a}-{b}")).collect();
        format!("{};{}", at.join(","), spans.join(","))
    }

    fn parse(text: &str) -> Option<Index> {
        let (at, spans) = text.split_once(';')?;
        let at = at
            .split(',')
            .map(|a| match a.split_at_checked(1)? {
                ("p", o) => Some((true, o.parse().ok()?)),
                ("r", o) => Some((false, o.parse().ok()?)),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let spans = spans
            .split(',')
            .map(|s| s.split_once('-').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
            .collect::<Option<Vec<(u64, u64)>>>()?;
        spans.iter().all(|&(a, b)| a < b).then_some(Index { at, spans })
    }
}

/// A file as it was when it was looked through.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    len: u64,
    /// Nanoseconds since 1970 of its last change.
    changed: u64,
    /// Shader sources found in it.
    sources: u32,
    /// Where they are.
    index: Option<Index>,
}

/// A file's length and time of last change (ns since 1970); `None` where the
/// system does not give the time (such a file is always read).
pub(crate) fn stamp(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    let changed = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    let ns = u64::try_from(changed.as_nanos()).ok().filter(|&ns| ns != 0)?;
    Some((meta.len(), ns))
}

/// The list of one cache folder, and what this pass adds to it.
pub(crate) struct Memo {
    file: Option<PathBuf>,
    known: HashMap<String, Entry>,
    seen: HashMap<String, Entry>,
    /// Files left out by this pass, and their bytes.
    left_out: (u64, u64),
    saved: Instant,
}

impl Memo {
    /// The list in `dir`; with `None` nothing is left out and nothing kept.
    pub(crate) fn open(dir: Option<&Path>) -> Self {
        let file = dir.map(|d| d.join(FILE));
        let known = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).map(|text| parse(&text)).unwrap_or_default();
        Self { file, known, seen: HashMap::new(), left_out: (0, 0), saved: Instant::now() }
    }

    /// Whether the file at `path`, `len` bytes long and last changed at
    /// `changed`, is known to hold no shader: it need not be read.
    pub(crate) fn holds_none(&mut self, path: &str, len: u64, changed: u64) -> bool {
        let now = Entry { len, changed, sources: 0, index: None };
        if self.file.is_none() || changed == 0 || self.known.get(path) != Some(&now) {
            return false;
        }
        self.seen.insert(path.to_owned(), now);
        self.left_out.0 += 1;
        self.left_out.1 += len;
        true
    }

    /// Where the shaders of the file at `path`, `len` bytes long and last
    /// changed at `changed`, are, if a pass found them there.
    pub(crate) fn index(&self, path: &str, len: u64, changed: u64) -> Option<Index> {
        let e = self.known.get(path).filter(|e| self.file.is_some() && changed != 0 && e.len == len && e.changed == changed)?;
        e.index.clone().filter(|i| !i.at.is_empty())
    }

    /// The file at `path` was looked through and the shader sources `index`
    /// names were found in it. Writes the list now and then, for a pass that is stopped.
    pub(crate) fn note(&mut self, path: &str, len: u64, changed: u64, index: Index) {
        if self.file.is_none() {
            return;
        }
        let sources = u32::try_from(index.at.len()).unwrap_or(u32::MAX);
        let index = (sources > 0).then_some(index);
        self.seen.insert(path.to_owned(), Entry { len, changed, sources, index });
        if self.saved.elapsed() >= SAVE_EVERY {
            self.save();
        }
    }

    /// Files this pass left out, and their bytes.
    pub(crate) fn left_out(&self) -> (u64, u64) {
        self.left_out
    }

    /// Writes the list: what this pass saw, and what earlier ones knew of
    /// files this pass has not come to (a stopped pass loses nothing).
    pub(crate) fn save(&mut self) {
        self.saved = Instant::now();
        let Some(file) = &self.file else { return };
        let mut all = self.known.clone();
        all.extend(self.seen.iter().map(|(path, entry)| (path.clone(), entry.clone())));
        let tmp = file.with_extension("tmp");
        let written = std::fs::write(&tmp, text_of(&all)).and_then(|()| std::fs::rename(&tmp, file));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// The list's text.
fn text_of(all: &HashMap<String, Entry>) -> String {
    let mut lines: Vec<String> = all
        .iter()
        // (A path with a line break or a tab in it cannot be written down: it is read every time.)
        .filter(|(path, _)| !path.contains(['\n', '\r', '\t']))
        .map(|(path, e)| match &e.index {
            Some(index) => format!("{}\t{}\t{}\t{}\t{path}", e.len, e.changed, e.sources, index.text()),
            None => format!("{}\t{}\t{}\t{path}", e.len, e.changed, e.sources),
        })
        .collect();
    lines.sort();
    format!("{HEAD} {VERSION}\n{}\n", lines.join("\n"))
}

/// The files a list's text names; none if it is of another version or its
/// first line is not ours. A line that does not read is left out.
fn parse(text: &str) -> HashMap<String, Entry> {
    let mut lines = text.lines();
    if lines.next() != Some(format!("{HEAD} {VERSION}").as_str()) {
        return HashMap::new();
    }
    lines
        .filter_map(|line| {
            let fields: Vec<&str> = line.splitn(5, '\t').collect();
            let (index, path) = match fields[..] {
                [_, _, _, path] => (None, path),
                [_, _, _, index, path] => (Some(Index::parse(index)?), path),
                _ => return None,
            };
            let len = fields[0].parse().ok()?;
            let changed = fields[1].parse().ok()?;
            let sources = fields[2].parse().ok()?;
            (!path.is_empty()).then(|| (path.to_owned(), Entry { len, changed, sources, index }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of this test's own under the system's temporary one.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dilih-scanmemo-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An index of `n` sources.
    fn found(n: u64) -> Index {
        Index { at: (0..n).map(|i| (i % 2 == 0, 100 + i * 10)).collect(), spans: vec![(90, 100 + n * 10)] }
    }

    /// The index of a file with shaders comes back while it stays as it was; a build without
    /// indexes (four fields) still reads the other lines.
    #[test]
    fn a_files_index_reads_back_while_it_stays_as_it_was() {
        let dir = folder("index");
        let mut memo = Memo::open(Some(&dir));
        memo.note("g/shaders.rpf", 500, 78, found(3));
        memo.note("g/textures.pak", 1000, 77, Index::default());
        memo.save();
        let next = Memo::open(Some(&dir));
        assert_eq!(next.index("g/shaders.rpf", 500, 78), Some(found(3)));
        assert_eq!(next.index("g/shaders.rpf", 501, 78), None, "another length");
        assert_eq!(next.index("g/shaders.rpf", 500, 79), None, "another time");
        assert_eq!(next.index("g/textures.pak", 1000, 77), None, "no shaders, no index");
        assert_eq!(Memo::open(None).index("g/shaders.rpf", 500, 78), None);
        // Four fields as a build without indexes splits the line: its path is not a file's.
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        let line = text.lines().find(|l| l.ends_with("shaders.rpf")).unwrap();
        assert_eq!(line, "500\t78\t3\tp100,r110,p120;90-130\tg/shaders.rpf");
        assert_eq!(line.splitn(4, '\t').nth(3), Some("p100,r110,p120;90-130\tg/shaders.rpf"));
        // A torn index: the line is left out.
        assert!(parse(&format!("{HEAD} {VERSION}\n5\t6\t1\tp1;9-\tg/a\n5\t6\t1\tq1;1-9\tg/b\n5\t6\t1\tp1;9-3\tg/c\n")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_without_shaders_is_left_out_while_it_stays_as_it_was() {
        let dir = folder("unchanged");
        let mut memo = Memo::open(Some(&dir));
        assert!(!memo.holds_none("g/textures.pak", 1000, 77), "nothing is known at first");
        memo.note("g/textures.pak", 1000, 77, Index::default());
        memo.note("g/shaders.pak", 500, 78, found(12));
        memo.save();

        let mut next = Memo::open(Some(&dir));
        assert!(next.holds_none("g/textures.pak", 1000, 77));
        assert_eq!(next.left_out(), (1, 1000));
        // One with shaders is read at every pass.
        assert!(!next.holds_none("g/shaders.pak", 500, 78));
        // Another length or another time: read again.
        assert!(!next.holds_none("g/textures.pak", 1001, 77));
        assert!(!next.holds_none("g/textures.pak", 1000, 79));
        // A file the list does not name.
        assert!(!next.holds_none("g/new.pak", 1000, 77));
        assert_eq!(next.left_out(), (1, 1000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file whose time the system does not give is never left out.
    #[test]
    fn a_file_without_a_time_is_always_read() {
        let dir = folder("no-time");
        let mut memo = Memo::open(Some(&dir));
        memo.note("g/a.bin", 10, 0, Index::default());
        memo.save();
        assert!(!Memo::open(Some(&dir)).holds_none("g/a.bin", 10, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pass that is stopped half way keeps what earlier passes knew of the
    /// files it did not come to, and a file found changed takes its new entry.
    #[test]
    fn a_stopped_pass_loses_nothing() {
        let dir = folder("stopped");
        let mut first = Memo::open(Some(&dir));
        first.note("g/a.bin", 10, 5, Index::default());
        first.note("g/b.bin", 20, 6, Index::default());
        first.save();

        let mut second = Memo::open(Some(&dir));
        assert!(second.holds_none("g/a.bin", 10, 5));
        // b was changed and now holds shaders; the pass stops before any other file.
        assert!(!second.holds_none("g/b.bin", 21, 7));
        second.note("g/b.bin", 21, 7, found(3));
        second.save();

        let mut third = Memo::open(Some(&dir));
        assert!(third.holds_none("g/a.bin", 10, 5));
        assert!(!third.holds_none("g/b.bin", 21, 7));
        assert!(!third.holds_none("g/b.bin", 20, 6), "the old entry is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_a_folder_nothing_is_left_out_or_kept() {
        let mut memo = Memo::open(None);
        memo.note("g/a.bin", 10, 5, Index::default());
        memo.save();
        assert!(!memo.holds_none("g/a.bin", 10, 5));
        assert_eq!(memo.left_out(), (0, 0));
    }

    #[test]
    fn the_text_reads_back_and_another_version_is_not_used() {
        let mut all = HashMap::new();
        all.insert("D:\\title\\common.pak".to_owned(), Entry { len: 1 << 31, changed: 1_700_000_000_123_456_700, sources: 0, index: None });
        all.insert("D:\\title\\a file with spaces.bin".to_owned(), Entry { len: 0, changed: 9, sources: 4, index: None });
        let text = text_of(&all);
        assert!(text.starts_with("dilih shader scan 1\n"));
        assert_eq!(parse(&text), all);
        // Another version, or no first line of ours: nothing is known.
        assert!(parse(&text.replacen("scan 1", "scan 2", 1)).is_empty());
        assert!(parse("").is_empty());
        assert!(parse("10\t5\t0\tg/a.bin\n").is_empty());
        // A torn or foreign line is left out, the others stay.
        let torn = format!("{text}12\t34\n\nnot a line\n7\t8\t0\tg/whole.bin\n9\t9\t0\t\n");
        let read = parse(&torn);
        assert_eq!(read.len(), 3);
        assert_eq!(read.get("g/whole.bin"), Some(&Entry { len: 7, changed: 8, sources: 0, index: None }));
    }

    /// A path that cannot stand in a line of the list is not written down.
    #[test]
    fn a_path_with_a_line_break_is_not_written() {
        let mut all = HashMap::new();
        all.insert("g/odd\nname".to_owned(), Entry { len: 1, changed: 2, sources: 0, index: None });
        all.insert("g/tab\tname".to_owned(), Entry { len: 1, changed: 2, sources: 0, index: None });
        all.insert("g/plain".to_owned(), Entry { len: 1, changed: 2, sources: 0, index: None });
        let read = parse(&text_of(&all));
        assert_eq!(read.len(), 1);
        assert!(read.contains_key("g/plain"));
    }

    /// The stamp of a real file: its length, and a time that changes when it
    /// is written again later.
    #[test]
    fn a_files_stamp_is_its_length_and_time() {
        let dir = folder("stamp");
        let file = dir.join("a.bin");
        std::fs::write(&file, b"twelve bytes").unwrap();
        let (len, changed) = stamp(&std::fs::metadata(&file).unwrap()).unwrap();
        assert_eq!(len, 12);
        assert!(changed > 1_600_000_000_000_000_000, "nanoseconds since 1970");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
