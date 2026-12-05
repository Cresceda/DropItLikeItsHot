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
    use super::Done;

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
