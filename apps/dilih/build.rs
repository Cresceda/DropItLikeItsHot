//! Stamps the commit the exe is built from, so a run's log says which
//! binary ran (#124: a stale exe ran in place of the checked-out ref's).

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
}

fn main() {
    let commit = git(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=DILIH_COMMIT={commit}");
    // (The launcher's update check: a release published after this commit is a newer one.)
    let time = git(&["log", "-1", "--format=%ct", "HEAD"]).unwrap_or_else(|| "0".into());
    println!("cargo:rustc-env=DILIH_COMMIT_TIME={time}");
    // `--cfg dilih_pgo` (`scripts\build-fast.ps1 -Pgo instrument`): the instrumented build, whose
    // counters `src/pgo.rs` writes while the title runs, into the folder the script names.
    println!("cargo:rustc-check-cfg=cfg(dilih_pgo)");
    println!("cargo:rerun-if-env-changed=DILIH_PGO_DIR");
    if let Ok(dir) = std::env::var("DILIH_PGO_DIR")
        && !dir.trim().is_empty()
    {
        println!("cargo:rustc-env=DILIH_PGO_DIR_BUILT={}", dir.trim());
    }
    // Built again whenever HEAD moves: the worktree's own HEAD file (a branch switch), the branch
    // it names (a commit; a loose ref, or packed-refs once packed) and the reflog. Each path is the
    // worktree's (`--git-path`), so a build in a linked worktree does not keep the main checkout's
    // commit (a stale stamp named another commit than the one built).
    for path in ["HEAD", "logs/HEAD", "packed-refs"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={}", absolute(&p));
        }
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(p) = git(&["rev-parse", "--git-path", &branch])
    {
        println!("cargo:rerun-if-changed={}", absolute(&p));
    }
}

/// `p` as git printed it (relative to the package directory, where the script runs) made absolute.
fn absolute(p: &str) -> String {
    let path = std::path::Path::new(p);
    if path.is_absolute() {
        return p.to_owned();
    }
    std::env::current_dir().map(|d| d.join(path).display().to_string()).unwrap_or_else(|_| p.to_owned())
}
