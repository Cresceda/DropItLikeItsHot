//! (#170, M3-M7) The RAM plan: RAM-aware defaults for the pools that keep
//! the PC's memory, and the "memory plan:" line beside the memory line
//! ([`crate::memline`], every 5 s with `-Diag`).
//!
//! Two switches above the pools' own ones (each pool's own switch, when
//! given, wins over both):
//! - `DILIH_RAM_AWARE` (on unless `=0`): on a PC with 32 GB of RAM or less
//!   (`crate::residency::limited_host_ram`) spare send buffers keep at most
//!   256 MB (768 before, `DILIH_SEND_SPARE_MB`; a frame sends 73-93 MB at
//!   most). Only memory kept unused is capped: a bigger send makes its
//!   buffer as before. (List scratch is RAM-aware already: 128 MiB.)
//! - `DILIH_MEM_PLAN=1` (off; the launcher's `-LowRam` sets it): what wants
//!   a game test first. On such a PC: the snapshot pool 256 MB (512,
//!   `DILIH_SNAPSHOT_KEPT_MB`), host lists idle for two minutes go (kept for
//!   good, `DILIH_LIST_POOL_IDLE_S`), staging blocks at most 512 MB
//!   (`DILIH_STAGING_CAP_MB`); on any PC windows go when the title unmaps the
//!   memory under them (`DILIH_WINDOW_UNMAP`).
//!
//! Staging pieces come back by fence (`DILIH_STAGING_FENCE`, on) and empty
//! staging blocks go after 15 s (`DILIH_STAGING_IDLE_MS`): `crate::pool`.

use std::sync::OnceLock;

/// A number switch, `None` when unset or not a number.
fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok())
}

/// `DILIH_RAM_AWARE` and the PC's RAM: whether the RAM-aware defaults apply.
pub(crate) fn ram_aware() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var_os("DILIH_RAM_AWARE").is_none_or(|v| v != "0");
        asked && crate::residency::limited_host_ram()
    })
}

/// `DILIH_MEM_PLAN=1`: the plan's items that wait for a game test.
pub(crate) fn plan() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_MEM_PLAN").is_some_and(|v| v == "1"))
}

/// [`plan`] on a PC of 32 GB or less.
pub(crate) fn plan_limited() -> bool {
    plan() && crate::residency::limited_host_ram()
}

/// (M5) The most bytes of spare send buffers when `DILIH_SEND_SPARE_MB` is
/// unset: `before` (the layer's own default), or 256 MB on a PC the
/// RAM-aware defaults apply to (a frame sends 73-93 MB at most, run card-3).
pub(crate) fn send_spare(before: u64, aware: bool) -> u64 {
    if aware { before.min(256 << 20) } else { before }
}

/// (M5) The most bytes the snapshot pool keeps: `DILIH_SNAPSHOT_KEPT_MB`,
/// else 512 MiB, 256 with [`plan_limited`].
pub(crate) fn snapshot_kept_of(given_mb: Option<u64>, low: bool) -> usize {
    match given_mb {
        Some(mb) => (mb << 20) as usize,
        None if low => 256 << 20,
        None => 512 << 20,
    }
}

/// [`snapshot_kept_of`] for this run.
pub(crate) fn snapshot_kept() -> usize {
    static KEPT: OnceLock<usize> = OnceLock::new();
    *KEPT.get_or_init(|| snapshot_kept_of(number("DILIH_SNAPSHOT_KEPT_MB"), plan_limited()))
}

/// (M5) Seconds an idle host list stays when `DILIH_LIST_POOL_IDLE_S` is
/// unset: kept for good (0), or two minutes with [`plan_limited`] (an idle
/// list has run and was reset: nothing names it).
pub(crate) fn list_idle_s(low: bool) -> u64 {
    if low { 120 } else { 0 }
}

/// (M3) The most bytes of staging blocks (`DILIH_STAGING_CAP_MB`; 0: none):
/// past it an upload takes a buffer of its own, freed with its last list,
/// as uploads of more than 32 MiB always do. Unset: none, or with
/// [`plan`] 512 MB on a PC of 32 GB or less.
pub(crate) fn staging_cap_of(given_mb: Option<u64>, plan: bool, limited: bool) -> Option<u64> {
    match given_mb {
        Some(0) => None,
        Some(mb) => Some(mb << 20),
        None if plan && limited => Some(512 << 20),
        None => None,
    }
}

/// [`staging_cap_of`] for this run.
pub(crate) fn staging_cap() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = staging_cap_of(number("DILIH_STAGING_CAP_MB"), plan(), crate::residency::limited_host_ram());
        if let Some(cap) = cap {
            tracing::info!(mb = cap >> 20, "staging blocks: at most {} MB, past it uploads take buffers of their own (DILIH_STAGING_CAP_MB)", cap >> 20);
        }
        cap
    })
}

/// (M3) `DILIH_STAGING_FENCE` (on unless `=0`): a staging piece given back
/// is used again once every submission begun or queued when it came back has
/// finished, plus the layer's bury lag (`crate::host::retire`'s rule for
/// any object let go), instead of after 2.5 s. A piece comes back only when
/// the last list that recorded its copy is reset; uploads too big for a
/// block have buffers of their own, freed at that moment.
pub(crate) fn staging_fence() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_STAGING_FENCE").is_none_or(|v| v != "0"))
}

/// (M3) Milliseconds a staging block stays wholly empty before it goes
/// (`DILIH_STAGING_IDLE_MS`, 15,000; 0: as before, only past the spare
/// count); one empty block stays for the next upload.
pub(crate) fn staging_idle_ms_of(given: Option<u64>) -> Option<u64> {
    match given {
        Some(0) => None,
        Some(ms) => Some(ms),
        None => Some(15_000),
    }
}

/// [`staging_idle_ms_of`] for this run.
pub(crate) fn staging_idle_ms() -> Option<u64> {
    static MS: OnceLock<Option<u64>> = OnceLock::new();
    *MS.get_or_init(|| staging_idle_ms_of(number("DILIH_STAGING_IDLE_MS")))
}

/// (M4) `DILIH_WINDOW_UNMAP`: `=1` on, `=0` off, unset: [`plan`].
pub(crate) fn window_unmap_of(given: Option<&str>, plan: bool) -> bool {
    match given.map(str::trim) {
        Some("1") => true,
        Some(_) => false,
        None => plan,
    }
}

/// The figures of the line, in bytes where a size.
#[derive(Default)]
pub(crate) struct Figures {
    /// Staging blocks: alive, empty, live bytes, resting bytes, let go since
    /// the start, of them as idle, blocks the cap held back, the rest (ms).
    pub staging: [u64; 8],
    pub fence: bool,
    pub cap: Option<u64>,
    /// Placed textures and their estimate, placed raw descriptions and theirs.
    pub placed: [u64; 4],
    /// Windows and bytes, of them let go on an unmap since the start.
    pub windows: [u64; 4],
    pub unmap: bool,
    /// Snapshot buffers and bytes kept, and the most bytes.
    pub snapshots: [u64; 3],
    /// Spare send buffers' bytes and the most kept.
    pub send: [u64; 2],
    pub aware: bool,
    pub plan: bool,
}

/// The "memory plan:" line.
pub(crate) fn text(f: &Figures) -> String {
    let mb = |b: u64| b >> 20;
    let s = &f.staging;
    format!(
        "memory plan: staging blocks {} ({} MB; {} empty): live {} MB, resting {} MB ({}), let go {} (as idle {}), blocks held back by the cap {} ({}); \
         placed textures {} (~{} MB), placed raw {} (~{} MB); windows {} ({} MB), let go on unmap {} ({} MB) (DILIH_WINDOW_UNMAP {}); \
         snapshot pool {} ({} MB of {} MB); spare send {} MB of {} MB; RAM-aware defaults {} (DILIH_RAM_AWARE), plan {} (DILIH_MEM_PLAN)",
        s[0],
        s[0] * 64,
        s[1],
        mb(s[2]),
        mb(s[3]),
        if f.fence { "by fence".to_string() } else { format!("{} ms", s[7]) },
        s[4],
        s[5],
        s[6],
        f.cap.map_or("no cap".to_string(), |c| format!("cap {} MB", mb(c))),
        f.placed[0],
        mb(f.placed[1]),
        f.placed[2],
        mb(f.placed[3]),
        f.windows[0],
        mb(f.windows[1]),
        f.windows[2],
        mb(f.windows[3]),
        if f.unmap { "on" } else { "off" },
        f.snapshots[0],
        mb(f.snapshots[1]),
        mb(f.snapshots[2]),
        mb(f.send[0]),
        mb(f.send[1]),
        if f.aware { "on" } else { "off" },
        if f.plan { "on" } else { "off" },
    )
}

/// Logs the line (the frame log's target, as the memory line).
pub(crate) fn line() {
    use std::sync::atomic::Ordering::Relaxed;
    let b = crate::pool::staging_blocks();
    let [idle, capped] = crate::pool::staging_plan();
    let copies = crate::shadow::memory();
    let send = crate::host::send_meter();
    let f = Figures {
        staging: [b[0], b[1], b[2], b[3], b[4], idle, capped, b[5]],
        fence: staging_fence(),
        cap: staging_cap(),
        placed: crate::resource::placed_memory(),
        windows: [
            copies[2],
            copies[3],
            crate::shadow::UNMAP_LET_GO[0].load(Relaxed),
            crate::shadow::UNMAP_LET_GO[1].load(Relaxed),
        ],
        unmap: crate::shadow::window_unmap(),
        snapshots: [copies[4], copies[5], snapshot_kept() as u64],
        send: [send[3], send[5]],
        aware: ram_aware(),
        plan: plan(),
    };
    tracing::info!(target: "dilih_gpu::framelog", "{}", text(&f));
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn ram_aware_defaults_cap_only_what_is_kept_unused() {
        assert_eq!(send_spare(768 * MB, false), 768 * MB);
        assert_eq!(send_spare(768 * MB, true), 256 * MB);
        // Never more than the layer's own default (in the card's memory: 256).
        assert_eq!(send_spare(128 * MB, true), 128 * MB);
        assert_eq!(snapshot_kept_of(None, false), 512 << 20);
        assert_eq!(snapshot_kept_of(None, true), 256 << 20);
        assert_eq!(snapshot_kept_of(Some(64), false), 64 << 20);
        assert_eq!(list_idle_s(false), 0);
        assert_eq!(list_idle_s(true), 120);
    }

    #[test]
    fn the_staging_cap_needs_the_plan_or_a_number() {
        assert_eq!(staging_cap_of(None, false, true), None);
        assert_eq!(staging_cap_of(None, true, true), Some(512 * MB));
        assert_eq!(staging_cap_of(None, true, false), None);
        assert_eq!(staging_cap_of(Some(0), true, true), None);
        assert_eq!(staging_cap_of(Some(1024), false, false), Some(1024 * MB));
        assert_eq!(staging_idle_ms_of(None), Some(15_000));
        assert_eq!(staging_idle_ms_of(Some(0)), None);
        assert_eq!(staging_idle_ms_of(Some(500)), Some(500));
    }

    #[test]
    fn window_unmap_follows_its_switch_then_the_plan() {
        assert!(window_unmap_of(Some("1"), false));
        assert!(!window_unmap_of(Some("0"), true));
        assert!(window_unmap_of(None, true));
        assert!(!window_unmap_of(None, false));
    }

    #[test]
    fn the_line_names_every_pool() {
        let f = Figures {
            staging: [6, 1, 100 * MB, 20 * MB, 9, 3, 2, 0],
            fence: true,
            cap: Some(512 * MB),
            placed: [1000, 400 * 1024, 10, 640],
            windows: [700, 2900 * MB, 5, 20 * MB],
            unmap: false,
            snapshots: [4, 300 * MB, 256 * MB],
            send: [128 * MB, 256 * MB],
            aware: true,
            plan: false,
        };
        let line = text(&f);
        assert!(line.starts_with("memory plan: staging blocks 6 (384 MB; 1 empty): live 100 MB, resting 20 MB (by fence), let go 9 (as idle 3), blocks held back by the cap 2 (cap 512 MB)"), "{line}");
        assert!(line.contains("placed textures 1000 (~0 MB), placed raw 10"), "{line}");
        assert!(line.contains("windows 700 (2900 MB), let go on unmap 5 (20 MB) (DILIH_WINDOW_UNMAP off)"), "{line}");
        assert!(line.contains("snapshot pool 4 (300 MB of 256 MB); spare send 128 MB of 256 MB; RAM-aware defaults on"), "{line}");
    }
}
