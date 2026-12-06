//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source or than any include (`*.hlsli`,
//! `*.h` under `shaders/`); and a `.views` or `.interface` file beside a
//! source is copied beside the output. A file that fails, or is misnamed,
//! fails the build.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path. Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads.
//!
//! A compute source that declares no wave size is compiled with `[WaveSize(32)]`
//! (`pin_wave32`): the replacements were made and tested in NVIDIA's 32-lane
//! waves, which an AMD card (waves of 32 or 64) then runs too. The source
//! itself is not changed. A source compiles again when this script changes.
//!
//! With `LARP_SHADERS_610_DIR` set, the sources under its `replace\` (the 6.10 variants that
//! read hit triangles' positions from the structure, `cargo xtask posfetch610`) are compiled
//! the same way at `*_6_10` into `target/shader-replace-610/`, by the preview dxc that `DXC_610`
//! names (default `%LOCALAPPDATA%\dilih\sm610-preview\dxc\build\native\bin\x64\dxc.exe`).
//! The layer uses them only under `LARP_RT_POSITION_FETCH=1` (`larp_gpu` `posfetch`).
//!
//! The script runs again when anything under `shaders/` changes, and when
//! the output folder does: a compiled file taken out of it (to see a fault
//! go with a replacement) is put back by the next build. A build that
//! wrote into that folder is therefore followed by one more run of the
//! script, which writes nothing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        // Windows reads `D3D12SDKVersion` when `d3d12.dll` is loaded: on
        // its first use, after `agility::choose` set it in `main`.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    // The replacement shaders are translations of the title's own programs, so they are
    // not in the repository (docs/asset-policy.md): LARP_SHADERS_DIR names the local copy.
    println!("cargo:rerun-if-env-changed=LARP_SHADERS_DIR");
    let shaders = std::env::var_os("LARP_SHADERS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| repo.join("shaders"));
    println!("cargo:rerun-if-env-changed=DXC");
    replacements(&shaders, &repo.join("target").join("shader-replace"), "6_6", dxc);
    println!("cargo:rerun-if-env-changed=LARP_SHADERS_610_DIR");
    println!("cargo:rerun-if-env-changed=DXC_610");
    if let Some(variants) = std::env::var_os("LARP_SHADERS_610_DIR").filter(|d| !d.is_empty()) {
        replacements(Path::new(&variants), &repo.join("target").join("shader-replace-610"), "6_10", dxc_610);
    }
}

/// The preview dxc for shader model 6.10: `DXC_610`, else where DropItLikeItsHot's
/// `scripts/get-sm610-preview.ps1` unpacks it.
fn dxc_610() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC_610").filter(|d| !d.is_empty()) {
        return named.into();
    }
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    local.join(r"dilih\sm610-preview\dxc\build\native\bin\x64\dxc.exe")
}

/// A replacement's stage names and dxc's target profiles' stages.
const STAGES: [(&str, &str); 4] = [("compute", "cs"), ("pixel", "ps"), ("vertex", "vs"), ("mesh", "ms")];

/// The target profile at shader model `model` (`6_6`) of a file named
/// `<16 hex>.<stage>` (without its extension); `None` for any other name.
fn profile(name: &str, model: &str) -> Option<String> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| format!("{p}_{model}"))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            newest_include(&path, newest);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("hlsli" | "h")) {
            *newest = (*newest).max(modified(&path));
        }
    }
}

fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// A compute source with `[WaveSize(32)]` put before its `[numthreads(...)]`, where it declares
/// no wave size of its own; `None` where it does, or where it has no one `[numthreads]` line to
/// put it before. The replacements were made and tested on NVIDIA, whose waves are all 32
/// lanes; an AMD card would otherwise be free to run them in waves of 64. The pin goes on the
/// same line, after a `#line` naming the source, so dxc's messages keep its lines.
fn pin_wave32(source: &str, from: &Path) -> Option<String> {
    let attribute = |l: &str, name: &str| l.trim_start().starts_with(name);
    if source.lines().any(|l| attribute(l, "[WaveSize")) {
        return None;
    }
    let mut at = source.lines().enumerate().filter(|(_, l)| attribute(l, "[numthreads")).map(|(i, _)| i);
    let (Some(line), None) = (at.next(), at.next()) else {
        return None;
    };
    let name = from.display().to_string().replace('\\', "/");
    let mut pinned = format!("#line 1 \"{name}\"\n");
    for (i, l) in source.lines().enumerate() {
        if i == line {
            pinned.push_str("[WaveSize(32)] ");
        }
        pinned.push_str(l);
        pinned.push('\n');
    }
    Some(pinned)
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays. A compute
/// source without a wave size of its own is compiled pinned to waves of 32
/// ([`pin_wave32`]), from a copy under `OUT_DIR`; the source is left as it is.
fn compile(dxc: &Path, from: &Path, to: &Path, profile: &str, heap_size: Option<u32>) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut source = from.to_path_buf();
    if profile.starts_with("cs_") {
        let text = std::fs::read_to_string(from).map_err(|e| format!("{}: {e}", from.display()))?;
        if let Some(pinned) = pin_wave32(&text, from) {
            let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
            source = out.join(from.file_name().ok_or_else(|| format!("{}: no file name", from.display()))?);
            std::fs::write(&source, pinned).map_err(|e| format!("{}: {e}", source.display()))?;
        }
    }
    // (`-I` the source's folder: the pinned copy's `#include "..."` still find what is beside it)
    let folder = from.parent().unwrap_or(Path::new("."));
    let mut command = Command::new(dxc);
    command.args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"]).arg("-I").arg(folder);
    if let Some(size) = heap_size {
        // No -validator-version pin: dxc 1.8 (the current Windows SDK) rejects
        // 1.9, and the DXIL it emits is what every existing replacement uses.
        command.arg(format!("-DLARP_VIEW_HEAP_SIZE={size}u"));
    }
    let run = command
        .arg(&source)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// The sources under `shaders/replace` compiled at shader model `model` by `dxc` into `out`.
fn replacements(shaders: &Path, out: &Path, model: &str, dxc: fn() -> PathBuf) {
    let sources = shaders.join("replace");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    let Ok(entries) = std::fs::read_dir(&sources) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    if !files.iter().any(|f| f.extension().is_some_and(|e| e == "hlsl")) {
        println!("cargo:warning=no replacement shaders in {}: set LARP_SHADERS_DIR to the local copy", sources.display());
    }
    std::fs::create_dir_all(out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut include = None;
    newest_include(shaders, &mut include);
    // (this script counts as an include: how a source is compiled changing makes it again)
    include = include.max(modified(&Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs")));
    let mut compiler: Option<PathBuf> = None;
    let mut failed: Vec<String> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name, model) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let uses_layout = source.lines().any(|line| line.trim() == "#include \"view_heap_layout.hlsli\"");
        for (dir, wide) in [(out.to_path_buf(), false), (out.join("heap-2097152"), true)] {
            if wide && !uses_layout {
                continue;
            }
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            let to = dir.join(format!("{name}.dxil"));
            if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
                continue;
            }
            if let Err(e) = compile(compiler.get_or_insert_with(dxc), path, &to, &profile, uses_layout.then_some(if wide { 2_097_152 } else { 1_000_000 })) {
                failed.push(e);
            }
        }
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
}
