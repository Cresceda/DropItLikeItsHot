//! A bench's tool, diagnostics only (from JustCity 6c793ec and 17201ed): programs left out while
//! the title runs, and an inventory of the programs drawn and dispatched.
//!
//! `DILIH_LEAVE_OUT` is read once, where a pipeline is made, so what a pass costs took a run of
//! the game for each pass. `DILIH_PROBE=<list>` given at the start turns the probe on: the draws
//! and dispatches of every pipeline one of the list's entries names are dropped. The list is a
//! live switch: a line `PROBE=<list>` of the live file (`DILIH_LIVE_FILE`, `crate::live`)
//! changes it in the run, and ends a segment whose line names the list, so one session measures
//! the frame with and without each pass in the same scene. Entries, comma-separated: a shader
//! hash (16 hex digits), a program's name as its container gives it (`CS_InterpolateStrands`),
//! the beginning of names before `*` (`CS_PedStandardSkinning*`), the end after `*`
//! (`*_ParaboloidShadows`), or a part between two (`*Shadow*`). `-` (or `PROBE=`) is none:
//! start with `DILIH_PROBE=-` to have the probe on and nothing dropped yet.
//!
//! Every 5 s the inventory is written to `DILIH_PROBE_INVENTORY` (default `probe-inventory.txt`;
//! relative to the press file's folder when there is one): each program drawn or dispatched
//! since, with its calls a frame, the most first. Without `DILIH_PROBE` nothing here runs:
//! [`out`] is one load of a flag.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{OnceLock, RwLock};

use crate::pipeline::host::HostPipeline;

/// The list as set last, and how many times it was set.
static LIST: RwLock<Vec<String>> = RwLock::new(Vec::new());
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// Draws and dispatches dropped since the last inventory.
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The live switch's reading of a list: kept in [`LIST`]; its value, the change's number.
fn read(text: Option<&str>) -> u64 {
    *LIST.write().unwrap_or_else(|e| e.into_inner()) = parse(text);
    CHANGES.fetch_add(1, Relaxed) + 1
}

static PROBE: crate::live::Switch = crate::live::Switch::new("DILIH_PROBE", read);

/// The entries of a list (`-`, empty or unset: none).
fn parse(text: Option<&str>) -> Vec<String> {
    text.unwrap_or("")
        .split([',', ';', ' '])
        .map(str::trim)
        .filter(|e| !e.is_empty() && *e != "-")
        .map(str::to_owned)
        .collect()
}

/// What is kept of a pipeline: its programs' names and hashes, the change of the list it was
/// looked at in and whether it is left out then, and its calls since the last inventory.
struct Seen {
    name: String,
    hashes: String,
    change: AtomicU64,
    out: AtomicBool,
    calls: AtomicU64,
}

/// By pipeline (its address).
static SEEN: RwLock<Option<HashMap<usize, Seen>>> = RwLock::new(None);

/// The inventory's rows: per program set, calls a frame over `frames` (the counts taken), the most
/// first.
fn rows(frames: f64) -> String {
    let mut by_name: HashMap<String, (u64, String)> = HashMap::new();
    if let Some(map) = SEEN.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        // Pipelines of the same programs (other state) are one row.
        for seen in map.values() {
            let calls = seen.calls.swap(0, Relaxed);
            if calls > 0 {
                by_name.entry(seen.name.clone()).or_insert((0, seen.hashes.clone())).0 += calls;
            }
        }
    }
    let mut rows: Vec<(u64, String, String)> = by_name.into_iter().map(|(n, (c, h))| (c, n, h)).collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.iter().map(|(calls, name, hashes)| format!("{:.1}\t{name}\t{hashes}\n", *calls as f64 / frames.max(1.0))).collect()
}

/// Where the inventory goes.
fn inventory_path() -> std::path::PathBuf {
    let path = std::path::PathBuf::from(std::env::var("DILIH_PROBE_INVENTORY").unwrap_or_else(|_| "probe-inventory.txt".into()));
    match std::env::var_os("DILIH_PRESS_FILE").map(std::path::PathBuf::from).as_deref().and_then(std::path::Path::parent) {
        Some(folder) if path.is_relative() => folder.join(path),
        _ => path,
    }
}

/// Whether the probe is on (`DILIH_PROBE` given at the start); starts the inventory's thread.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var_os("DILIH_PROBE").is_none() {
            return false;
        }
        let path = inventory_path();
        tracing::info!(
            inventory = %path.display(),
            "probe (DILIH_PROBE): the programs it names are left out; PROBE=<list> in the live file changes it; the \
             inventory of programs and their calls a frame every 5 s"
        );
        let _ = std::thread::Builder::new().name("dilih-probe".into()).spawn(move || {
            let mut frames = crate::frame::current();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                let now = crate::frame::current();
                let n = now.saturating_sub(frames).max(1) as f64;
                frames = now;
                tracing::info!(
                    left_out = %LIST.read().unwrap_or_else(|e| e.into_inner()).join(","),
                    "probe: {:.1} draws or dispatches dropped a frame",
                    DROPPED.swap(0, Relaxed) as f64 / n
                );
                let _ = std::fs::write(&path, rows(n));
            }
        });
        true
    })
}

/// Whether `line` names a program of hash `hash` and name `name`.
fn matches(line: &str, hash: &str, name: Option<&str>) -> bool {
    if line.len() == 16 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return line.eq_ignore_ascii_case(hash);
    }
    let Some(name) = name else { return false };
    if let Some(part) = line.strip_prefix('*').and_then(|l| l.strip_suffix('*')) {
        name.contains(part)
    } else if let Some(head) = line.strip_suffix('*') {
        name.starts_with(head)
    } else if let Some(tail) = line.strip_prefix('*') {
        name.ends_with(tail)
    } else {
        line == name
    }
}

/// Whether the draws and dispatches of `p` are dropped now. Called once for each draw and
/// dispatch of the title: counted for the inventory.
pub(crate) fn out(p: &HostPipeline) -> bool {
    if !on() {
        return false;
    }
    let change = PROBE.get();
    let key = std::ptr::from_ref(p) as usize;
    let judge = |seen: &Seen| {
        seen.calls.fetch_add(1, Relaxed);
        let out = if seen.change.load(Relaxed) == change {
            seen.out.load(Relaxed)
        } else {
            let list = LIST.read().unwrap_or_else(|e| e.into_inner());
            let out = !list.is_empty()
                && p.stages.iter().any(|s| {
                    let name = s.shader.program_name();
                    list.iter().any(|l| matches(l, &s.shader.hash, name.as_deref()))
                });
            seen.out.store(out, Relaxed);
            seen.change.store(change, Relaxed);
            out
        };
        if out {
            DROPPED.fetch_add(1, Relaxed);
        }
        out
    };
    if let Some(seen) = SEEN.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key)) {
        return judge(seen);
    }
    let names: Vec<String> = p.stages.iter().map(|s| s.shader.program_name().unwrap_or_else(|| "?".into())).collect();
    let seen = Seen {
        name: format!("{} {}", if p.compute { "compute" } else if p.mesh { "mesh" } else { "draw" }, names.join(" + ")),
        hashes: p.stages.iter().map(|s| s.shader.hash.as_str()).collect::<Vec<_>>().join(" + "),
        change: AtomicU64::new(u64::MAX),
        out: AtomicBool::new(false),
        calls: AtomicU64::new(0),
    };
    let mut map = SEEN.write().unwrap_or_else(|e| e.into_inner());
    judge(map.get_or_insert_with(HashMap::new).entry(key).or_insert(seen))
}

#[cfg(test)]
mod tests {
    use super::{matches, parse};

    #[test]
    fn entries_name_programs_by_hash_name_head_tail_or_part() {
        assert!(matches("02384a60fda6f2d0", "02384a60fda6f2d0", None));
        assert!(matches("02384A60FDA6F2D0", "02384a60fda6f2d0", Some("CS_X")));
        assert!(!matches("02384a60fda6f2d1", "02384a60fda6f2d0", Some("CS_X")));
        assert!(matches("CS_InterpolateStrands", "0", Some("CS_InterpolateStrands")));
        assert!(!matches("CS_Interpolate", "0", Some("CS_InterpolateStrands")));
        assert!(matches("CS_Interpolate*", "0", Some("CS_InterpolateStrands")));
        assert!(matches("*Strands", "0", Some("CS_InterpolateStrands")));
        assert!(matches("*polate*", "0", Some("CS_InterpolateStrands")));
        assert!(!matches("*Shadow*", "0", Some("CS_InterpolateStrands")));
        assert!(!matches("CS_X", "0", None));
    }

    #[test]
    fn a_list_is_comma_separated_and_a_dash_is_none() {
        assert!(parse(None).is_empty());
        assert!(parse(Some("-")).is_empty());
        assert_eq!(parse(Some("CS_A*, *Shadow*,02384a60fda6f2d0")), ["CS_A*", "*Shadow*", "02384a60fda6f2d0"]);
    }
}
