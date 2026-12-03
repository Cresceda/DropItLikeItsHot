//! `%LOCALAPPDATA%\dilih\launcher.ini`, the launcher's settings, as the
//! launcher writes it (`launcher\Launcher.cs`, `Store`): `key=value` lines
//! sorted by key, a line break in a value written `\n` and a backslash
//! `\\`. The menu reads it fresh before every change and writes it whole
//! again, so what the launcher (open in the background) or a package's
//! settings script wrote meanwhile stays.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// The launcher's further switches: one `NAME=value` a line.
const EXTRA: &str = "extra";
/// What the launcher's first-start recommendations set themselves
/// (`key:value,...`); a key the player chose must not be listed there.
const AUTO_VALUES: &str = "auto_values";

/// The file's place.
pub(crate) fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(base).join("dilih").join("launcher.ini"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ini {
    values: BTreeMap<String, String>,
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn escape(v: &str) -> String {
    v.replace('\r', "").replace('\\', "\\\\").replace('\n', "\\n")
}

/// A further switch line's name as the launcher reads it: trimmed, `DILIH_`
/// put before it when missing, in capitals.
fn switch_name(raw: &str) -> String {
    let name = raw.trim();
    let prefixed = name.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("DILIH_"));
    let name = if prefixed { name.to_owned() } else { format!("DILIH_{name}") };
    name.to_ascii_uppercase()
}

/// The (name, value) of a further switch line; `None` for a comment or a
/// line without a name.
fn switch_line(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (name, value) = line.split_once('=')?;
    (!name.trim().is_empty()).then(|| (switch_name(name), value.trim()))
}

impl Ini {
    pub(crate) fn parse(text: &str) -> Ini {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let values = text
            .lines()
            .filter_map(|l| l.split_once('=').filter(|(k, _)| !k.is_empty()))
            .map(|(k, v)| (k.to_owned(), unescape(v)))
            .collect();
        Ini { values }
    }

    /// The file's text: sorted lines, each ended by CR LF.
    pub(crate) fn render(&self) -> String {
        self.values.iter().map(|(k, v)| format!("{k}={}\r\n", escape(v))).collect()
    }

    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    /// Sets `key`, and takes it out of the recommendations' own list: the
    /// player chose it.
    pub(crate) fn set(&mut self, key: &str, value: &str) {
        self.values.insert(key.to_owned(), value.to_owned());
        if let Some(auto) = self.values.get_mut(AUTO_VALUES) {
            let kept: Vec<&str> =
                auto.split(',').filter(|p| !p.is_empty() && p.split_once(':').is_none_or(|(k, _)| k != key)).collect();
            *auto = kept.join(",");
        }
    }

    /// The value of the further switch `name` (the last line naming it, as
    /// the launcher lets a later line win).
    pub(crate) fn switch(&self, name: &str) -> Option<String> {
        let want = switch_name(name);
        self.get(EXTRA)?
            .split('\n')
            .filter_map(switch_line)
            .rfind(|(n, _)| *n == want)
            .map(|(_, v)| v.to_owned())
    }

    /// Puts `name=value` at the end of the further switches (`None`: no
    /// line), taking out every line that named it before; the other lines
    /// stay as they were.
    pub(crate) fn set_switch(&mut self, name: &str, value: Option<&str>) {
        let want = switch_name(name);
        let mut lines: Vec<String> = self
            .get(EXTRA)
            .unwrap_or("")
            .split('\n')
            .filter(|l| switch_line(l).is_none_or(|(n, _)| n != want))
            .map(str::to_owned)
            .collect();
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        if let Some(value) = value {
            lines.push(format!("{want}={value}"));
        }
        self.values.insert(EXTRA.to_owned(), lines.join("\n"));
    }
}

/// The file at `path`; empty when there is none.
pub(crate) fn load(path: &Path) -> io::Result<Ini> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Ini::parse(&String::from_utf8_lossy(&bytes))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Ini::default()),
        Err(e) => Err(e),
    }
}

/// Writes `ini` to `path` whole: into a file beside it, then put in its
/// place, so a reader never sees half of it.
pub(crate) fn save(path: &Path, ini: &Ini) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let fresh = path.with_extension("ini.menu");
    std::fs::write(&fresh, ini.render())?;
    std::fs::rename(&fresh, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_back_as_they_went_in() {
        let mut ini = Ini::default();
        ini.set("save_dir", r"D:\saves\new");
        ini.set("extra", "DILIH_A=1\nB=2");
        ini.set("dlss", "quality");
        let text = ini.render();
        assert_eq!(text, "dlss=quality\r\nextra=DILIH_A=1\\nB=2\r\nsave_dir=D:\\\\saves\\\\new\r\n");
        assert_eq!(Ini::parse(&text), ini);
    }

    #[test]
    fn the_launchers_file_is_read_as_it_wrote_it() {
        let ini = Ini::parse("\u{feff}a=1\nb=x=y\n\njunk\n=nokey\nc=\\\\n\\n\n");
        assert_eq!(ini.get("a"), Some("1"));
        assert_eq!(ini.get("b"), Some("x=y"));
        assert_eq!(ini.get("c"), Some("\\n\n"));
        assert_eq!(ini.get("junk"), None);
        assert_eq!(ini.values.len(), 3);
    }

    #[test]
    fn a_chosen_key_leaves_the_recommendations_list() {
        let mut ini = Ini::parse("auto_values=dlss:balanced,raytracing:on,textures:auto\n");
        ini.set("raytracing", "off");
        assert_eq!(ini.get("auto_values"), Some("dlss:balanced,textures:auto"));
        ini.set("dlss", "off");
        ini.set("textures", "sharp");
        assert_eq!(ini.get("auto_values"), Some(""), "kept, empty");
        let mut none = Ini::default();
        none.set("dlss", "off");
        assert_eq!(none.get("auto_values"), None, "not made where there was none");
    }

    #[test]
    fn further_switches_are_changed_line_by_line() {
        let mut ini = Ini::parse("extra=# mine\\nlow_vram=1\\nDILIH_CAS=0.5\\ndilih_low_vram=tight\\n\\n\n");
        assert_eq!(ini.switch("DILIH_LOW_VRAM").as_deref(), Some("tight"), "the last line wins");
        assert_eq!(ini.switch("DILIH_CAS").as_deref(), Some("0.5"));
        assert_eq!(ini.switch("DILIH_SHARPEN"), None);
        ini.set_switch("DILIH_LOW_VRAM", Some("0"));
        assert_eq!(ini.get("extra"), Some("# mine\nDILIH_CAS=0.5\nDILIH_LOW_VRAM=0"));
        ini.set_switch("DILIH_CAS", None);
        ini.set_switch("DILIH_SHARPEN", None);
        assert_eq!(ini.get("extra"), Some("# mine\nDILIH_LOW_VRAM=0"));
        let mut empty = Ini::default();
        empty.set_switch("DILIH_MOTION_BLUR", Some("0"));
        assert_eq!(empty.get("extra"), Some("DILIH_MOTION_BLUR=0"));
        empty.set_switch("DILIH_MOTION_BLUR", None);
        assert_eq!(empty.get("extra"), Some(""));
    }

    #[test]
    fn the_file_is_saved_and_loaded() {
        let dir = std::env::temp_dir().join(format!("dilih-menu-ini-{}", std::process::id()));
        let file = dir.join("launcher.ini");
        assert_eq!(load(&file).unwrap(), Ini::default(), "no file: empty");
        let mut ini = Ini::default();
        ini.set("overlay", "on");
        ini.set_switch("DILIH_SHARPEN", Some("cas:0.7"));
        save(&file, &ini).unwrap();
        assert_eq!(load(&file).unwrap(), ini);
        ini.set("overlay", "off");
        save(&file, &ini).unwrap();
        assert_eq!(load(&file).unwrap().get("overlay"), Some("off"), "written over");
        assert!(!file.with_extension("ini.menu").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
