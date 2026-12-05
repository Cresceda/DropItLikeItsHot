//! `dilih checks [GAME FOLDER]`: what the launcher says before a start, from this program, a line
//! each: `build <commit> <commit time>` (for the launcher's update check), then `notice <text>`
//! for each thing found (desktop memory under its sticks' speed, `dilih_gpu::ramspeed`; a missing
//! or damaged archive of the game, [`archive_notices`]). `dilih run` says the same in its log.

use std::path::{Path, PathBuf};

/// The archives beside the title's executable (Xbox Series 1.0.2.1, as Darner's known build
/// lists them): the title stops, at an address that names nothing, without one.
const ARCHIVES: [&str; 12] = [
    "anim.rpf",
    "appdata0.rpf",
    "audio.rpf",
    "common.rpf",
    "data.rpf",
    "levels.rpf",
    "movies.rpf",
    "navmeshes.rpf",
    "packs.rpf",
    "script.rpf",
    "shaders.rpf",
    "textures.rpf",
];

pub fn run(dir: Option<PathBuf>) -> anyhow::Result<()> {
    println!("build {} {}", env!("DILIH_COMMIT"), env!("DILIH_COMMIT_TIME"));
    if let Some((running, made_for)) = dilih_gpu::ramspeed::below_rating() {
        println!("notice {}", dilih_gpu::ramspeed::advice(running, made_for));
    }
    // (The executable's path or its folder.)
    if let Some(dir) = dir.map(|d| if d.is_file() { d.parent().map(Path::to_path_buf).unwrap_or(d) } else { d }) {
        for line in archive_notices(&dir) {
            println!("notice {line}");
        }
    }
    Ok(())
}

/// (From Darner's `ARCHIVE_CHECK`, 3825c0a and `run.rs`; GPL-3.0; rewritten.) The game's archives
/// in `title_dir` that are missing or damaged, a sentence each (none: all well). Only names,
/// presence and the first four bytes of each `.rpf` (beside the executable and under `pack`) are
/// read: every one of the title's archives starts as an RPF9 one ("9FPR"), so one that does not
/// is damaged (a resumed download left one with its first 16 MiB zeroed: Marvisak/VIctory#3492).
/// Blocks damaged further in are not seen here. Only told, never stops a start.
/// `DILIH_ARCHIVE_CHECK=0`: nothing is looked at.
pub(crate) fn archive_notices(title_dir: &Path) -> Vec<String> {
    if std::env::var("DILIH_ARCHIVE_CHECK").is_ok_and(|v| v.trim() == "0") {
        return Vec::new();
    }
    let mut said = Vec::new();
    // shortcut: a folder holding none of them is taken for another packaging and not told of
    // missing ones; when DILIH knows its builds (dilih_game::KNOWN_BUILDS), check by build.
    if ARCHIVES.iter().any(|name| title_dir.join(name).is_file()) {
        let missing: Vec<String> = missing_archives(title_dir, &ARCHIVES)
            .into_iter()
            .map(|(name, alike)| match alike.as_slice() {
                [] => name,
                _ => format!("{name} (there is {}: rename it if it is that archive)", alike.join(", ")),
            })
            .collect();
        if !missing.is_empty() {
            said.push(format!(
                "{} of the game's archives are not beside the game's executable in {}: {}. The game stops without them; put them back from your copy of the game. (DILIH_ARCHIVE_CHECK=0: not checked)",
                missing.len(),
                title_dir.display(),
                missing.join("; ")
            ));
        }
    }
    let damaged: Vec<String> =
        damaged_archives(title_dir).iter().map(|p| p.strip_prefix(title_dir).unwrap_or(p).display().to_string()).collect();
    if !damaged.is_empty() {
        said.push(format!(
            "{} of the game's archives do not start as game archives, so they are damaged (often by an interrupted or resumed download): {}. The game stops on them later, saying nothing of why; restore them from your copy of the game. (DILIH_ARCHIVE_CHECK=0: not checked)",
            damaged.len(),
            damaged.join(", ")
        ));
    }
    said
}

/// The `.rpf` files beside the executable and under its `pack` folder that do not start as RPF9
/// archives ("9FPR"); only their first four bytes are read.
fn damaged_archives(title_dir: &Path) -> Vec<PathBuf> {
    use std::io::Read;
    let is_rpf = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("rpf"));
    let beside = std::fs::read_dir(title_dir).into_iter().flatten().flatten().map(|e| e.path());
    let pack = walkdir::WalkDir::new(title_dir.join("pack")).into_iter().flatten().map(walkdir::DirEntry::into_path);
    let mut damaged: Vec<PathBuf> = beside
        .chain(pack)
        .filter(|p| is_rpf(p) && p.is_file())
        .filter(|p| {
            let mut magic = [0; 4];
            !std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut magic)).is_ok_and(|()| magic == *b"9FPR")
        })
        .collect();
    damaged.sort();
    damaged
}

/// The archives of `names` not beside the executable, each with the files there whose name
/// begins as its own and ends in `.rpf`: a second copy of a download is saved as
/// `appdata0 (1).rpf`, which the title never opens.
fn missing_archives(title_dir: &Path, names: &[&str]) -> Vec<(String, Vec<String>)> {
    let present: Vec<String> = std::fs::read_dir(title_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names
        .iter()
        .filter(|name| !title_dir.join(name).is_file())
        .map(|name| {
            let stem = name.strip_suffix(".rpf").unwrap_or(name).to_ascii_lowercase();
            let mut alike: Vec<String> = present
                .iter()
                .filter(|p| {
                    let p = p.to_ascii_lowercase();
                    p.starts_with(&stem) && p.ends_with(".rpf")
                })
                .cloned()
                .collect();
            alike.sort();
            ((*name).to_owned(), alike)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{ARCHIVES, archive_notices};

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dilih-checks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Made-up files of a few bytes: no game file is read.
    #[test]
    fn missing_and_damaged_archives_are_named() {
        let dir = folder("archives");
        for name in ARCHIVES {
            std::fs::write(dir.join(name), b"9FPR and more").unwrap();
        }
        assert!(archive_notices(&dir).is_empty(), "{:?}", archive_notices(&dir));
        // A second copy under another name, and one zeroed at its start under pack.
        std::fs::rename(dir.join("appdata0.rpf"), dir.join("appdata0 (1).rpf")).unwrap();
        std::fs::create_dir_all(dir.join("pack").join("story")).unwrap();
        std::fs::write(dir.join("pack").join("story").join("story.rpf"), [0u8; 16]).unwrap();
        std::fs::write(dir.join("short.rpf"), b"9F").unwrap();
        let said = archive_notices(&dir);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].starts_with("1 of the game's archives are not beside") && said[0].contains("appdata0.rpf (there is appdata0 (1).rpf"), "{}", said[0]);
        // ("appdata0 (1).rpf" is an RPF9 archive: only the zeroed and the short one are damaged.)
        assert!(said[1].starts_with("2 of the game's archives do not start as game archives"), "{}", said[1]);
        assert!(said[1].contains("short.rpf") && said[1].contains("story.rpf"), "{}", said[1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder with none of the archives is another packaging: nothing is said of missing ones.
    #[test]
    fn a_folder_without_the_archives_is_not_told_of_missing_ones() {
        let dir = folder("other");
        std::fs::write(dir.join("readme.txt"), b"x").unwrap();
        assert!(archive_notices(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
