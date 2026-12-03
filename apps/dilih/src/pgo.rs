//! Profile-guided optimisation: the counters of an instrumented build
//! written to disk while the title runs (`scripts\build-fast.ps1 -Pgo
//! instrument`; no other build has this module).
//!
//! Why it is needed: a build made with `-Cprofile-generate` counts how often
//! every branch of ours is taken and writes the counts when the process ends
//! by itself. A game run never does: the harness, the launcher's Stop and
//! the window's close all end the process from outside, and the counts were
//! gone with it. So a thread of ours writes them every few seconds
//! (`DILIH_PGO_DUMP_S`, 20), each time whole, into a file of its own that
//! then takes the place of the one before: whenever the process is ended,
//! the last whole file is there.
//!
//! Where: `DILIH_PGO_DIR` at the run, else the folder the build was told
//! (`-PgoDir`, which the script gives the compiler too), else `pgo` beside
//! the exe. `dilih-run-<pid>.profraw` is the last file written while the
//! title ran; `dilih-run-<pid>-exit.profraw` the one written if the process
//! did end by itself (the script takes that one where there is one).
//!
//! An instrumented build is slower than a release one (every branch counts,
//! and threads that run the same code share the counters): its frame rate
//! says nothing. What it runs through is what the next build is laid out
//! for, so the training run should be the bench: the world, walking.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Seconds between two writes: `DILIH_PGO_DUMP_S`, 1 to 600; 20 unless it
/// says a number in that range.
fn interval(spec: Option<&str>) -> Duration {
    let seconds = spec
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|s| (1..=600).contains(s))
        .unwrap_or(20);
    Duration::from_secs(seconds)
}

/// The folder the counts go to: the run's `DILIH_PGO_DIR`, else the build's,
/// else `pgo` beside the exe (the current folder if the exe's is not known).
fn folder(at_run: Option<&str>, at_build: Option<&str>, exe: Option<&Path>) -> PathBuf {
    let given = |s: &&str| !s.trim().is_empty();
    match at_run.filter(given).or(at_build.filter(given)) {
        Some(dir) => PathBuf::from(dir.trim()),
        None => exe
            .and_then(Path::parent)
            .map_or_else(|| PathBuf::from("pgo"), |dir| dir.join("pgo")),
    }
}

/// The files of process `pid` in `dir`: the last one written while it ran,
/// the one being written, and the one the runtime writes if the process
/// ends by itself.
struct Files {
    last: PathBuf,
    writing: PathBuf,
    at_exit: PathBuf,
}

fn files(dir: &Path, pid: u32) -> Files {
    Files {
        last: dir.join(format!("dilih-run-{pid}.profraw")),
        writing: dir.join(format!("dilih-run-{pid}.writing")),
        at_exit: dir.join(format!("dilih-run-{pid}-exit.profraw")),
    }
}

#[cfg(dilih_pgo)]
unsafe extern "C" {
    /// The profiling runtime's (linked with `-Cprofile-generate`): where the
    /// next write goes (the name is copied).
    fn __llvm_profile_set_filename(name: *const std::ffi::c_char);
    /// Writes the counters as they are now; 0 if it did.
    fn __llvm_profile_write_file() -> std::ffi::c_int;
}

#[cfg(dilih_pgo)]
fn name_now(path: &Path) -> bool {
    let Ok(name) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else {
        return false;
    };
    // SAFETY: a NUL-terminated name, which the runtime copies.
    unsafe { __llvm_profile_set_filename(name.as_ptr()) };
    true
}

/// Starts the thread that writes the counters while the title runs.
#[cfg(dilih_pgo)]
pub(crate) fn start() {
    let exe = std::env::current_exe().ok();
    let dir = folder(
        std::env::var("DILIH_PGO_DIR").ok().as_deref(),
        option_env!("DILIH_PGO_DIR_BUILT"),
        exe.as_deref(),
    );
    if let Err(e) = std::fs::create_dir_all(&dir) {
        println!(
            "pgo            the folder {} could not be made ({e}): no counts are written while the title runs",
            dir.display()
        );
        return;
    }
    let every = interval(std::env::var("DILIH_PGO_DUMP_S").ok().as_deref());
    let files = files(&dir, std::process::id());
    // Until the first write, and between writes: a process that ends by
    // itself leaves its counts in the file of its own.
    if !name_now(&files.at_exit) {
        println!(
            "pgo            the folder's name cannot be given to the profiling runtime: {}",
            dir.display()
        );
        return;
    }
    println!(
        "pgo            an instrumented build (slower: its frame rate says nothing); counts written to {} every {} s (DILIH_PGO_DUMP_S)",
        files.last.display(),
        every.as_secs()
    );
    let writer = move || loop {
        std::thread::sleep(every);
        // The runtime appends to what is there: a file of its own each time.
        let _ = std::fs::remove_file(&files.writing);
        if !name_now(&files.writing) {
            return;
        }
        // SAFETY: the profiling runtime's own write of its counters.
        let written = unsafe { __llvm_profile_write_file() } == 0;
        name_now(&files.at_exit);
        if written {
            // (Takes the place of the one before in one step.)
            let _ = std::fs::rename(&files.writing, &files.last);
        } else {
            let _ = std::fs::remove_file(&files.writing);
        }
    };
    if let Err(e) = std::thread::Builder::new()
        .name("dilih-pgo".into())
        .spawn(writer)
    {
        println!(
            "pgo            no thread to write the counts ({e}): only a process that ends by itself leaves them"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_is_twenty_seconds_unless_a_sensible_number_is_given() {
        assert_eq!(interval(None), Duration::from_secs(20));
        assert_eq!(interval(Some("5")), Duration::from_secs(5));
        assert_eq!(interval(Some(" 600 ")), Duration::from_secs(600));
        for bad in ["0", "601", "-3", "soon", "", "2.5"] {
            assert_eq!(interval(Some(bad)), Duration::from_secs(20), "{bad:?}");
        }
    }

    /// The run's folder wins over the build's, the build's over the one
    /// beside the exe; an empty name is none.
    #[test]
    fn the_folder_is_the_runs_then_the_builds_then_beside_the_exe() {
        let exe = Path::new(r"C:\layer\target\fast\dilih.exe");
        assert_eq!(
            folder(Some(r"D:\run"), Some(r"D:\build"), Some(exe)),
            PathBuf::from(r"D:\run")
        );
        assert_eq!(
            folder(None, Some(r" D:\build "), Some(exe)),
            PathBuf::from(r"D:\build")
        );
        assert_eq!(
            folder(Some("  "), Some(r"D:\build"), Some(exe)),
            PathBuf::from(r"D:\build")
        );
        assert_eq!(
            folder(None, None, Some(exe)),
            exe.parent().unwrap().join("pgo")
        );
        assert_eq!(folder(Some(""), Some(""), None), PathBuf::from("pgo"));
    }

    /// One process, three names, all in the folder and none the same; the
    /// script (`build-fast.ps1`) knows the two that end in `.profraw`.
    #[test]
    fn a_process_has_three_files_of_its_own() {
        let dir = Path::new(r"C:\pgo");
        let f = files(dir, 4242);
        assert_eq!(f.last, dir.join("dilih-run-4242.profraw"));
        assert_eq!(f.at_exit, dir.join("dilih-run-4242-exit.profraw"));
        assert_eq!(f.writing, dir.join("dilih-run-4242.writing"));
        assert!(
            f.writing.extension().is_some_and(|e| e != "profraw"),
            "a file half written is never taken for a whole one"
        );
        let other = files(dir, 4243);
        assert_ne!(f.last, other.last);
    }
}
