//! Stamps the commit the exe is built from, so a run's log says which
//! binary ran (#124: a stale exe ran in place of the checked-out ref's), and
//! compiles the replacement shaders ([`replacements`]).

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
}

fn main() {
    replacements();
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

/// `shaders/replace/<16 hex>.<stage>.hlsl` (README there; `DILIH_SHADER_REPLACE`) compiled into
/// `shader-replace/<16 hex>.<stage>.dxil` beside the exe (`target\<profile>`, three folders above
/// `OUT_DIR`), when missing or older than its source or an include (`*.hlsli`); `.views` and
/// `.interface` files copied beside. As larp's build compiles them (`apps/larp/build.rs`): dxc
/// (`DILIH_PC_DXC`, else the newest Windows SDK's), `-HV 2021 -O3 -Qstrip_reflect`, validated so the
/// container carries its digest. A file that fails, or is misnamed, fails the build; no dxc: a
/// warning, and no replacements.
fn replacements() {
    use std::path::{Path, PathBuf};
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("shaders").join("replace");
    println!("cargo:rerun-if-changed={}", dir.display());
    println!("cargo:rerun-if-env-changed=DILIH_PC_DXC");
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let Some(out) = std::env::var_os("OUT_DIR").map(PathBuf::from).and_then(|o| Some(o.ancestors().nth(3)?.join("shader-replace"))) else {
        return;
    };
    let profile = |name: &str| {
        let (hash, stage) = name.split_once('.')?;
        let hex = hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let p = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];
        p.iter().find(|s| hex && s.0 == stage).map(|s| s.1)
    };
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    let include = files.iter().filter(|p| p.extension().is_some_and(|e| e == "hlsli")).filter_map(|p| modified(p)).max();
    let dxc = std::env::var_os("DILIH_PC_DXC").map(PathBuf::from).or_else(|| {
        let mut found: Vec<PathBuf> = std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin")
            .into_iter()
            .flatten()
            .flatten()
            .map(|v| v.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        found.pop()
    });
    let mut failed = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) = (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str())) else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(target) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let Some(dxc) = &dxc else {
            println!("cargo:warning=no dxc.exe (DILIH_PC_DXC or a Windows SDK): the replacement shaders are not compiled");
            return;
        };
        let _ = std::fs::create_dir_all(&out);
        let from = modified(path);
        let to = out.join(if kind == "hlsl" { format!("{name}.dxil") } else { format!("{name}.{kind}") });
        if modified(&to).is_some_and(|made| Some(made) >= from && (kind != "hlsl" || Some(made) >= include)) {
            continue;
        }
        if kind != "hlsl" {
            if let Err(e) = std::fs::copy(path, &to) {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        // Written beside and renamed: a reader never sees half a file, and on failure the old one stays.
        let part = to.with_extension("dxil.part");
        let run = Command::new(dxc)
            .args(["-nologo", "-T", target, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"])
            .arg(path)
            .arg("-Fo")
            .arg(&part)
            .output();
        match run {
            Ok(r) if r.status.success() => {
                if let Err(e) = std::fs::rename(&part, &to) {
                    failed.push(format!("{}: {e}", to.display()));
                }
            }
            Ok(r) => failed.push(format!("{}:\n{}", path.display(), String::from_utf8_lossy(&r.stderr))),
            Err(e) => failed.push(format!("dxc ({}) did not start: {e}", dxc.display())),
        }
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
}
