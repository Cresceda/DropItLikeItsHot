//! (From Darner d13a67c, `DARNER_PRECOMPILE_SKIP_DONE`; GPL-3.0; rewritten.) Title files that
//! `dilih shaders` finished cleanly under this set of translations, so that a pass that was
//! stopped (the launcher's Cancel, a closed window) does not read them again
//! (`DILIH_SHADER_SKIP_DONE`, on by default; `=0`: every file is read, as before).
//!
//! Clean: every shader found in the file is in the cache now (none failed, here or in an
//! earlier file with the same shader). The list is `precompiled-<16 hex>.txt` in the shader
//! cache folder, named by the translations' key (`dilih_gpu::shader_cache::translation_hex`,
//! whole on its first line): another translator, switch or host has a list of its own, and
//! deleting the cache deletes the lists with it. A line per file, `length<TAB>changed<TAB>path`,
//! appended as each file finishes; a file whose length or time changed is read again.

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;

/// Whether finished files are left out.
pub(crate) fn on() -> bool {
    std::env::var_os("DILIH_SHADER_SKIP_DONE").is_none_or(|v| v != "0")
}

/// Whether a pass is left out whole when nothing it depends on changed (`DILIH_SHADER_SKIP_UNCHANGED`,
/// on by default; `=0`: the pass runs, as before).
pub(crate) fn unchanged_on() -> bool {
    std::env::var_os("DILIH_SHADER_SKIP_UNCHANGED").is_none_or(|v| v != "0")
}

/// The passes that ended: `passes-done.txt` in the shader cache folder, a print per line.
const PASSES: &str = "passes-done.txt";
/// Prints kept (one per set of switches the passes ran with, the newest).
const PASSES_KEPT: usize = 32;

/// What a whole pass depends on: the translations `key`, what a pass looks for
/// (`crate::scanmemo::VERSION`), every `DILIH_` / `VICTORY_` switch in `env` (but the log's and the
/// launcher's gate file), and each file's path, length and time. `None` when one of these is not
/// known (no key, a file without a time): such a pass is never left out.
pub(crate) fn pass_print(
    key: &str,
    files: &[(std::path::PathBuf, Option<(u64, u64)>)],
    env: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let mut h = blake3::Hasher::new();
    h.update(format!("dilih shaders pass 1\0{key}\0{}\0", crate::scanmemo::VERSION).as_bytes());
    let mut switches: Vec<(String, String)> = env
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .filter(|(k, _)| {
            let k = k.to_ascii_uppercase();
            (k.starts_with("DILIH_") || k.starts_with("VICTORY_"))
                && !matches!(k.as_str(), "DILIH_LOG" | "VICTORY_LOG" | "DILIH_PRELOAD_GATE" | "VICTORY_PRELOAD_GATE")
        })
        .collect();
    switches.sort();
    for (k, v) in &switches {
        h.update(format!("{k}={v}\0").as_bytes());
    }
    let mut stamps = files
        .iter()
        .map(|(path, stamp)| stamp.map(|(len, changed)| format!("{len}\t{changed}\t{}\0", path.display())))
        .collect::<Option<Vec<String>>>()?;
    stamps.sort();
    for s in &stamps {
        h.update(s.as_bytes());
    }
    Some(h.finalize().to_hex().to_string())
}

/// Whether a pass with `print` ended in `dir`.
pub(crate) fn pass_was_done(dir: &Path, print: &str) -> bool {
    std::fs::read_to_string(dir.join(PASSES)).is_ok_and(|t| t.lines().any(|l| l == print))
}

/// A pass with `print` ended in `dir`.
pub(crate) fn pass_done(dir: &Path, print: &str) {
    let file = dir.join(PASSES);
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let mut prints: Vec<&str> = text.lines().filter(|l| *l != print && l.len() == 64).collect();
    prints.push(print);
    let keep = &prints[prints.len().saturating_sub(PASSES_KEPT)..];
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, keep.join("\n") + "\n").and_then(|()| std::fs::rename(&tmp, &file)).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn line(path: &str, len: u64, changed: u64) -> String {
    format!("{len}\t{changed}\t{path}")
}

/// The list of one set of translations, and what this pass left out.
pub(crate) struct Done {
    known: HashSet<String>,
    out: Option<std::fs::File>,
    /// Files left out by this pass, and their bytes.
    left_out: (u64, u64),
}

impl Done {
    /// The list for the translations `key` in `dir`; with `None` nothing is left out or kept.
    pub(crate) fn open(dir: Option<&Path>, key: &str) -> Done {
        let mut done = Done { known: HashSet::new(), out: None, left_out: (0, 0) };
        let Some(dir) = dir.filter(|_| key.len() >= 16) else { return done };
        let file = dir.join(format!("precompiled-{}.txt", &key[..16]));
        let head = format!("dilih precompiled {key}");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut lines = text.lines();
        let ours = lines.next() == Some(head.as_str());
        if ours {
            done.known = lines.map(str::to_owned).collect();
        }
        let opened = if ours {
            std::fs::OpenOptions::new().append(true).open(&file)
        } else {
            // (A list of another key under the same name, or a torn first line: begun again.)
            std::fs::write(&file, format!("{head}\n")).and_then(|()| std::fs::OpenOptions::new().append(true).open(&file))
        };
        done.out = opened.ok();
        done
    }

    /// Whether the file at `path`, `len` bytes long and last changed at `changed` (0: not
    /// known), was finished cleanly under these translations: it need not be read.
    pub(crate) fn holds(&mut self, path: &str, len: u64, changed: u64) -> bool {
        if changed == 0 || !self.known.contains(&line(path, len, changed)) {
            return false;
        }
        self.left_out.0 += 1;
        self.left_out.1 += len;
        true
    }

    /// The file at `path` was read whole and every shader in it is in the cache.
    pub(crate) fn note(&mut self, path: &str, len: u64, changed: u64) {
        if changed == 0 || path.contains(['\n', '\r', '\t']) {
            return;
        }
        let entry = line(path, len, changed);
        if let Some(out) = &mut self.out
            && !self.known.contains(&entry)
        {
            let _ = writeln!(out, "{entry}");
            self.known.insert(entry);
        }
    }

    /// Files this pass left out, and their bytes.
    pub(crate) fn left_out(&self) -> (u64, u64) {
        self.left_out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dilih-shaderdone-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn a_finished_file_is_left_out_while_it_and_the_translations_stay() {
        let dir = folder("kept");
        let mut first = Done::open(Some(&dir), KEY);
        assert!(!first.holds("g/a.rpf", 10, 5));
        first.note("g/a.rpf", 10, 5);
        first.note("g/odd\tname", 1, 2);
        drop(first);
        let mut second = Done::open(Some(&dir), KEY);
        assert!(second.holds("g/a.rpf", 10, 5));
        assert!(!second.holds("g/a.rpf", 11, 5), "another length");
        assert!(!second.holds("g/a.rpf", 10, 6), "another time");
        assert!(!second.holds("g/odd\tname", 1, 2));
        assert_eq!(second.left_out(), (1, 10));
        // Other translations: a list of their own.
        let mut other = Done::open(Some(&dir), "fedcba9876543210ffff");
        assert!(!other.holds("g/a.rpf", 10, 5));
        // The same first 16 digits with another key: the old list is not trusted.
        let mut clash = Done::open(Some(&dir), "0123456789abcdefXXXX");
        assert!(!clash.holds("g/a.rpf", 10, 5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pass is left out only when the translations, every switch and every file are as they
    /// were when one ended; the newest prints are kept.
    #[test]
    fn a_pass_is_left_out_only_when_nothing_changed() {
        use std::ffi::OsString;
        use std::path::PathBuf;
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))).collect::<Vec<_>>();
        let files = vec![(PathBuf::from("g/a.rpf"), Some((10, 5))), (PathBuf::from("g/b.bin"), Some((20, 6)))];
        let base = env(&[("DILIH_X", "1"), ("PATH", "a"), ("DILIH_LOG", "warn")]);
        let print = |key: &str, files: &[(PathBuf, Option<(u64, u64)>)], env: &[(OsString, OsString)]| pass_print(key, files, env.iter().cloned());
        let p = print(KEY, &files, &base).unwrap();
        assert_eq!(p.len(), 64);
        // Order of files and of switches, other variables, the log level: the same print.
        let mut flipped = files.clone();
        flipped.reverse();
        assert_eq!(print(KEY, &flipped, &env(&[("DILIH_LOG", "info"), ("DILIH_X", "1"), ("PATH", "b")])), Some(p.clone()));
        // Anything else: another print.
        assert_ne!(print("fedcba9876543210", &files, &base), Some(p.clone()));
        assert_ne!(print(KEY, &files, &env(&[("DILIH_X", "2")])), Some(p.clone()));
        assert_ne!(print(KEY, &files, &env(&[("DILIH_X", "1"), ("VICTORY_Y", "1")])), Some(p.clone()));
        let mut touched = files.clone();
        touched[1].1 = Some((20, 7));
        assert_ne!(print(KEY, &touched, &base), Some(p.clone()));
        assert_ne!(print(KEY, &files[..1], &base), Some(p.clone()));
        // No key, or a file without a time: never left out.
        assert_eq!(print("", &files, &base), None);
        touched[1].1 = None;
        assert_eq!(print(KEY, &touched, &base), None);

        let dir = folder("passes");
        assert!(!pass_was_done(&dir, &p));
        pass_done(&dir, &p);
        assert!(pass_was_done(&dir, &p));
        let other = print(KEY, &files, &env(&[("DILIH_X", "2")])).unwrap();
        assert!(!pass_was_done(&dir, &other));
        for i in 0..PASSES_KEPT {
            pass_done(&dir, &print(KEY, &files, &env(&[("DILIH_N", &i.to_string())])).unwrap());
        }
        assert!(!pass_was_done(&dir, &p), "the oldest print is let go");
        assert_eq!(std::fs::read_to_string(dir.join(PASSES)).unwrap().lines().count(), PASSES_KEPT);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_a_folder_or_a_time_nothing_is_left_out() {
        let mut none = Done::open(None, KEY);
        none.note("g/a.rpf", 10, 5);
        assert!(!none.holds("g/a.rpf", 10, 5));
        let dir = folder("no-time");
        let mut first = Done::open(Some(&dir), KEY);
        first.note("g/b.rpf", 10, 0);
        drop(first);
        assert!(!Done::open(Some(&dir), KEY).holds("g/b.rpf", 10, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
