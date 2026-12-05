//! Where the user's files live.
//!
//! Resolution order for each value: environment variable, then the config
//! file (`DILIH_CONFIG`, else `./dilih.toml`), then the default.
//! See `dilih.example.toml` at the repository root.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::policy::ensure_outside_repo;

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title.
    pub game_dir: Option<PathBuf>,
    /// Root for all derived data. Always outside the repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep (persistent local storage). Never
    /// inside the cache, which may be deleted at any time.
    pub data_dir: PathBuf,
    /// Other titles used to exercise platform-level code.
    pub test_titles: Vec<PathBuf>,
    /// The config file that was read, if any.
    pub source: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    paths: FilePaths,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePaths {
    game_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    #[serde(default)]
    test_titles: Vec<PathBuf>,
}

impl Config {
    /// Loads configuration from the environment and the config file.
    pub fn load() -> Result<Self> {
        let explicit = explicit_config_path(|k| std::env::var_os(k));
        let path = explicit
            .clone()
            .unwrap_or_else(|| PathBuf::from("dilih.toml"));
        let file = if path.is_file() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            Some((path, text))
        } else if let Some(p) = explicit {
            anyhow::bail!(
                "DILIH_CONFIG points at {}, which does not exist",
                p.display()
            );
        } else {
            None
        };
        let (source, parsed) = match file {
            Some((path, text)) => {
                let parsed: FileConfig =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                (Some(path), parsed)
            }
            None => (None, FileConfig::default()),
        };
        Self::resolve(parsed.paths, source, |k| std::env::var_os(k))
    }

    fn resolve(
        file: FilePaths,
        source: Option<PathBuf>,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self> {
        let env_path = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let test_titles = match env("DILIH_TEST_TITLES") {
            Some(v) if !v.is_empty() => std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            _ => file.test_titles,
        };
        let cache_dir = env_path("DILIH_CACHE_DIR")
            .or(file.cache_dir)
            .map_or_else(|| default_dir("cache"), Ok)?;
        let data_dir = env_path("DILIH_DATA_DIR")
            .or(file.data_dir)
            .map_or_else(|| default_dir("data"), Ok)?;
        Ok(Config {
            game_dir: env_path("DILIH_GAME_DIR").or(file.game_dir),
            cache_dir,
            data_dir,
            test_titles,
            source,
        })
    }

    /// The game directory, or a helpful error if it is not configured.
    pub fn require_game_dir(&self) -> Result<&Path> {
        self.game_dir.as_deref().context(
            "no game directory configured: set DILIH_GAME_DIR or [paths].game_dir in \
             dilih.toml (see dilih.example.toml)",
        )
    }

    /// Returns `<cache>/<sub>`, creating it, after checking the asset policy.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking the asset policy.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }
}

/// The config file explicitly named by the environment, if any. An empty
/// `DILIH_CONFIG` means unset, like the other path variables.
fn explicit_config_path(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    env("DILIH_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// `%LOCALAPPDATA%/dilih/<name>` (elsewhere the XDG or home cache). A folder of that name left
/// by an earlier build under the old folder name (saves, the shader cache) is moved here the
/// first time ([`migrate_old`]), so no save is left behind.
fn default_dir(name: &str) -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("cannot determine a user directory; set DILIH_CACHE_DIR and DILIH_DATA_DIR")?;
    let root = home_root(&base);
    if root != base.join("dilih") {
        // (The old folder is in the place that cannot be written either: not moved.)
        return Ok(root.join(name));
    }
    Ok(migrate_old(&base.join(OLD_FOLDER).join(name), root.join(name)))
}

/// `<base>\dilih`, unless it cannot be made or written in (os error 5 where Explorer can: a
/// process at low integrity, started from a sandbox or some download managers, or a deny entry
/// on the folder): then `%USERPROFILE%\AppData\LocalLow\dilih`, which such a process can write,
/// said once. `DILIH_CACHE_DIR` and `DILIH_DATA_DIR` still win. (From Darner 8d03b9a.)
fn home_root(base: &Path) -> PathBuf {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let low = cfg!(windows)
            .then(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .flatten()
            .map(|p| PathBuf::from(p).join("AppData").join("LocalLow").join("dilih"));
        let (root, moved) = pick_root(base.join("dilih"), low);
        if moved {
            eprintln!(
                "DILIH: {} cannot be written by this program (access denied), so its caches, logs and saves are kept in {} instead. \
         Start DILIH normally (not from a sandbox or a download manager), or set DILIH_CACHE_DIR and DILIH_DATA_DIR.",
                base.join("dilih").display(),
                root.display()
            );
        }
        root
    })
    .clone()
}

/// `usual` if it can be made and written in, else `fallback` if that can (and true: moved),
/// else `usual` (whatever uses it says why it cannot).
fn pick_root(usual: PathBuf, fallback: Option<PathBuf>) -> (PathBuf, bool) {
    if writable(&usual) {
        return (usual, false);
    }
    match fallback.filter(|f| writable(f)) {
        Some(f) => (f, true),
        None => (usual, false),
    }
}

/// Whether `dir` can be made (or is there) and written in.
fn writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".dilih-write-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// The folder earlier builds kept their caches and saves in, under the same base.
const OLD_FOLDER: &str = "victory";

/// `new`, after moving `old` there when `new` does not exist yet and `old` does (one rename on
/// the same drive: saves and caches keep every byte). If the move fails (a file in use), `old` is
/// used as it is, so nothing is lost or split, and the next start tries again.
fn migrate_old(old: &Path, new: PathBuf) -> PathBuf {
    if new.exists() || !old.is_dir() {
        return new;
    }
    if let Some(parent) = new.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::rename(old, &new) {
        Ok(()) => {
            tracing::info!("moved {} to {} (the folder's new name)", old.display(), new.display());
            new
        }
        Err(e) => {
            tracing::warn!("could not move {} to {} ({e}); using it where it is", old.display(), new.display());
            old.to_path_buf()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn an_old_folder_is_moved_to_the_new_name_once() {
        let root = std::env::temp_dir().join(format!("dilih-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (old, new) = (root.join("old").join("data"), root.join("new").join("data"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("save.bin"), b"keep me").unwrap();
        assert_eq!(migrate_old(&old, new.clone()), new);
        assert_eq!(std::fs::read(new.join("save.bin")).unwrap(), b"keep me");
        assert!(!old.exists());
        // An existing new folder is never touched again, and no old one is needed.
        std::fs::create_dir_all(&old).unwrap();
        assert_eq!(migrate_old(&old, new.clone()), new);
        assert!(old.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A folder that cannot be made (a file stands at its path) gives way to the fallback, when
    /// that one can be written.
    #[test]
    fn an_unwritable_home_falls_back_to_one_that_can_be_written() {
        let root = std::env::temp_dir().join(format!("dilih-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (usual, low) = (root.join("local").join("dilih"), root.join("low").join("dilih"));
        assert_eq!(pick_root(usual.clone(), Some(low.clone())), (usual.clone(), false));
        let blocked = root.join("blocked");
        std::fs::write(&blocked, b"a file, not a folder").unwrap();
        let usual = blocked.join("dilih");
        assert_eq!(pick_root(usual.clone(), Some(low.clone())), (low, true));
        // No fallback, or one that cannot be written either: the usual one, to say why.
        assert_eq!(pick_root(usual.clone(), None), (usual.clone(), false));
        assert_eq!(pick_root(usual.clone(), Some(blocked.join("low"))), (usual, false));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn environment_overrides_file() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            cache_dir: Some("cache-from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "DILIH_GAME_DIR").then(|| OsString::from("from-env"));
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-env"));
        assert_eq!(cfg.cache_dir, PathBuf::from("cache-from-file"));
    }

    #[test]
    fn empty_env_values_are_ignored() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "DILIH_GAME_DIR").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-file"));
    }

    #[test]
    fn empty_test_titles_env_is_ignored() {
        let file = FilePaths {
            test_titles: vec!["from-file".into()],
            ..Default::default()
        };
        let env = |k: &str| (k == "DILIH_TEST_TITLES").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.test_titles, vec![PathBuf::from("from-file")]);
    }

    #[test]
    fn test_titles_env_splits_paths() {
        let value = std::env::join_paths(["first", "second"]).unwrap();
        let file = FilePaths::default();
        let env = |k: &str| (k == "DILIH_TEST_TITLES").then(|| value.clone());
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(
            cfg.test_titles,
            vec![PathBuf::from("first"), PathBuf::from("second")]
        );
    }

    #[test]
    fn empty_config_env_is_ignored() {
        let empty = |k: &str| (k == "DILIH_CONFIG").then(OsString::new);
        assert_eq!(explicit_config_path(empty), None);
        let set = |k: &str| (k == "DILIH_CONFIG").then(|| OsString::from("custom.toml"));
        assert_eq!(
            explicit_config_path(set),
            Some(PathBuf::from("custom.toml"))
        );
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../dilih.example.toml");
        let parsed: FileConfig = toml::from_str(text).unwrap();
        assert!(parsed.paths.game_dir.is_some());
    }

    #[test]
    fn cache_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache");
        let cfg = Config {
            cache_dir: inside,
            ..Default::default()
        };
        assert!(cfg.cache_subdir("x").is_err());
    }

    #[test]
    fn data_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let cfg = Config {
            data_dir: inside,
            ..Default::default()
        };
        assert!(cfg.data_subdir("x").is_err());
    }
}
