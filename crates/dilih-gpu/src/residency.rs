//! Host-memory admission for speculative texture work and reusable upload storage.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
static PRESSURED: AtomicBool = AtomicBool::new(false);
static HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);

fn memory_status() -> Option<MEMORYSTATUSEX> {
    // SAFETY: the API initializes the fields of a correctly sized structure.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status)
}

/// Free physical memory and commit left now, in bytes (the card-memory
/// governor's parked blocks, `crate::governor::park_room`).
pub(crate) fn system_free() -> Option<(u64, u64)> {
    memory_status().map(|s| (s.ullAvailPhys, s.ullAvailPageFile))
}

// The texture sweep may run for seconds inside a single submitted frame.
static NEXT_COMMIT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static RETRY_UPLOAD_AT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn allocation_error(error: &windows::core::Error) {
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        RETRY_UPLOAD_AT.fetch_max(crate::host::coarse_ms().saturating_add(500), Ordering::Relaxed);
        OUT_OF_MEMORY.set(true);
    }
}

thread_local! {
    static STAGING_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// This thread was refused memory since [`take_out_of_memory`].
    static OUT_OF_MEMORY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread was refused memory ([`allocation_error`]) since the
/// last call.
pub(crate) fn take_out_of_memory() -> bool {
    OUT_OF_MEMORY.replace(false)
}

pub(crate) fn note_staging_deferred() {
    STAGING_DEFERRED.set(true);
}

pub(crate) fn take_staging_deferred() -> bool {
    STAGING_DEFERRED.replace(false)
}

pub(crate) fn upload_refused() -> bool {
    crate::host::coarse_ms() < RETRY_UPLOAD_AT.load(Ordering::Relaxed)
}

/// The commit the floors below go by: what is left under the limit of now, and with
/// `DILIH_COMMIT_GROWABLE=1` (off by default) what the page files can still grow by
/// (`crate::lowvram::pagefile`).
fn commit_left(status: &MEMORYSTATUSEX) -> u64 {
    status.ullAvailPageFile.saturating_add(crate::lowvram::pagefile::counted())
}

fn sample_commit(now: u64) -> u64 {
    let next = NEXT_COMMIT_SAMPLE.load(Ordering::Relaxed);
    if now >= next
        && NEXT_COMMIT_SAMPLE
            .compare_exchange(next, now.saturating_add(32), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some(status) = memory_status()
    {
        AVAILABLE_COMMIT.store(commit_left(&status), Ordering::Relaxed);
    }
    AVAILABLE_COMMIT.load(Ordering::Relaxed)
}

/// The commit left as the floors go by it (the sample [`critical_commit`] reads), in bytes.
pub(crate) fn commit_left_now() -> u64 {
    sample_commit(crate::host::coarse_ms())
}

fn has_upload_reserve(commit: u64, bake: bool) -> bool {
    // Keep a protective floor against Rust/game OOM aborts without starving
    // bindless world textures or one-shot ped decoration bakes when steady-state
    // commit headroom sits in the 1-4 GiB range on 32 GiB hosts.
    commit >= if bake { 256 * MIB } else { 512 * MIB }
}

fn has_growth_reserve(commit: u64, bake: bool) -> bool {
    // Growing a fresh 64 MiB upload block for speculative bindless prefetch
    // requires more headroom than reusing slices already committed inside the
    // staging pool.
    commit >= if bake { 256 * MIB } else { 1024 * MIB }
}

/// Leave commit for game allocations and submissions already in flight while
/// still letting bindless textures and one-shot material bakes upload.
pub(crate) fn admit_texture_pass(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_upload_reserve(sample_commit(now), bake)
}

/// Whether the staging allocator may commit a brand-new OS upload buffer
/// (reusing existing free ranges in already-committed pool blocks stays open
/// whenever `admit_texture_pass` is true).
pub(crate) fn allow_staging_growth(bake: bool) -> bool {
    #[cfg(test)]
    if GROWTH_IN_TEST.get() {
        return true;
    }
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_growth_reserve(sample_commit(now), bake)
}

#[cfg(test)]
thread_local! {
    /// Growth allowed on this thread, whatever commit the PC has free: a test
    /// of what is done with it is no test of the PC (#98).
    pub(crate) static GROWTH_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn limited_host_ram() -> bool {
    static LIMITED: OnceLock<bool> = OnceLock::new();
    *LIMITED.get_or_init(|| memory_status().is_some_and(|s| s.ullTotalPhys <= 32 * GIB))
}

/// `DILIH_PRESSURE_RELATIVE=1` (off; live): host memory pressure by the PC's own sizes
/// ([`next_pressure_relative`]) instead of the fixed 3/4 GB to enter and 5/6 GB to leave, which
/// our 32 GB PC is under for most of a run (and a 16 GB one would never leave); under it the
/// soft cap halves the texture pass instead of a flat 64 MiB ([`prefetch_limit`]). Port of
/// foxhound 804431e. Read at each once-a-second sample and each pass: a change takes the next.
static PRESSURE_RELATIVE: crate::live::Switch = crate::live::Switch::new("DILIH_PRESSURE_RELATIVE", crate::live::one);

/// [`PRESSURE_RELATIVE`]'s rule. Commit first (what fails): entered at a headroom of
/// max(3 GB, 8 % of the commit limit) or less, left at 1.5 times that. Physical second, by the
/// PC's RAM: entered at 6 % of it free or less, left at 10 %. Either enters; both must clear.
fn next_pressure_relative(was: bool, physical: u64, commit: u64, total_physical: u64, commit_limit: u64) -> bool {
    let commit_line = (3 * GIB).max(commit_limit / 100 * 8);
    if was {
        commit < commit_line / 2 * 3 || physical < total_physical / 10
    } else {
        commit <= commit_line || physical <= total_physical / 100 * 6
    }
}

/// Once-a-second samples since the last [`line`], and those under pressure.
static PRESSURE_SECONDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn next_pressure(was: bool, physical: u64, commit: u64) -> bool {
    if was {
        physical < 5 * GIB || commit < 6 * GIB
    } else {
        physical <= 3 * GIB || commit <= 4 * GIB
    }
}

/// Called by the once-per-second submission sweep. A failed sample keeps the last good state.
pub(crate) fn refresh() {
    let Some(status) = memory_status() else { return };
    let (physical, commit) = (status.ullAvailPhys, commit_left(&status));
    HEADROOM.store(physical.min(commit), Ordering::Relaxed);
    let was = pressured();
    let pressure = if PRESSURE_RELATIVE.on() {
        next_pressure_relative(was, physical, commit, status.ullTotalPhys, status.ullTotalPageFile)
    } else {
        next_pressure(was, physical, commit)
    };
    PRESSURE_SECONDS[0].fetch_add(1, Ordering::Relaxed);
    PRESSURE_SECONDS[1].fetch_add(u64::from(pressure), Ordering::Relaxed);
    if pressure != was {
        PRESSURED.store(pressure, Ordering::Relaxed);
        if pressure {
            tracing::warn!(
                pid = std::process::id(),
                frame = crate::frame::current(),
                physical_free_mib = physical >> 20,
                available_commit_mib = commit >> 20,
                buffer_mirror_span_mib = crate::shadow::live_span_bytes() >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                spare_scratch_mib = crate::host::ALIVE[4].load(Ordering::Relaxed) >> 20,
                game_filled_gpu_texture_mib = crate::resource::KINDS[1].load(Ordering::Relaxed) >> 20,
                "host memory pressure: limiting texture prefetch and idle upload storage"
            );
        } else {
            tracing::info!(physical_free_mib = physical >> 20, available_commit_mib = commit >> 20, "host memory pressure cleared");
        }
    }
}

pub(crate) fn headroom() -> Option<u64> {
    let bytes = HEADROOM.load(Ordering::Relaxed);
    (bytes != u64::MAX).then_some(bytes)
}

pub(crate) fn pressured() -> bool {
    PRESSURED.load(Ordering::Relaxed)
}

/// True when OS commit headroom is critically low (< 1.5 GiB) or an allocation
/// just failed with `E_OUTOFMEMORY`, requiring emergency throttling.
pub(crate) fn critical_commit() -> bool {
    let now = crate::host::coarse_ms();
    now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) || sample_commit(now) < 1536 * MIB
}

/// On our PC (32 GB, run-100) pressure was on for most of the run from 2.9 GB free
/// physical memory alone, and the soft caps cut the pass to a third of ours (192 MiB):
/// textures came later ("due" 58,726 against 29,900). The critical clause alone still
/// guards against aborts.
pub(crate) fn soft_caps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_TEXTURE_RAM_CAPS").is_none_or(|v| v != "0");
        tracing::info!(
            "texture pass picked by index under host-RAM pressure: {} (DILIH_TEXTURE_RAM_CAPS={})",
            if on { "soft caps of 64 / 128 MiB a frame and the critical 16 MiB" } else { "only the critical 16 MiB cap (commit < 1.5 GiB or out of memory)" },
            u8::from(on)
        );
        on
    })
}

/// Frames whose texture pass a host-RAM cap made smaller, since the start:
/// by the critical clause, by the soft ones.
pub(crate) static CAPPED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `DILIH_TEXTURE_BURST=1` (off; live): while the texture queue has at least 512 slots due
/// (`=N`: N) at the pass's own count, host-RAM pressure does not cut the pass's bytes (the
/// staging guard and the critical 16 MiB still do). Driving, 850-930 slots were due with the
/// oldest 27-86 frames late while the card had room, the pass held to 64 MiB a frame by
/// pressure alone (foxhound 1b2678b). Read at each pass.
static TEXTURE_BURST: crate::live::Switch = crate::live::Switch::new("DILIH_TEXTURE_BURST", burst_due);

/// [`TEXTURE_BURST`]'s value: the slots due from which a pass bursts (0: off).
fn burst_due(text: Option<&str>) -> u64 {
    match crate::live::number(text) {
        1 => 512,
        n => n,
    }
}

/// Passes that kept their whole budget under pressure for a backlog ([`TEXTURE_BURST`]),
/// since the last [`line`].
static BURSTS: AtomicU64 = AtomicU64::new(0);

/// Whether the pressure cut is lifted: the switch's threshold `at_least` (0: off) reached by
/// the slots `due`, under pressure, without a critical commit.
fn bursts(at_least: u64, due: u64, pressure: bool, critical: bool) -> bool {
    at_least > 0 && due >= at_least && pressure && !critical
}

/// `DILIH_SMALL_PAST_CAP=1` (off; live; from Leila V2, tshadofr/Leila, GPL-3.0,
/// `LEILA_SMALL_UPLOAD_KB` / `LEILA_SMALL_UPLOAD_ROOM_MB`): once the pass has spent what the
/// host-RAM pressure cut left it, textures of at most [`SMALL_BYTES`] still go, up to
/// [`SMALL_ROOM`] more (never past the uncut budget); larger ones wait for the next pass. Not
/// under the critical 16 MiB clause or the staging guard. Driving, the cut to 64 MiB a frame
/// left the many small textures of a street (signs, decals, far levels) behind the big ones.
static SMALL_PAST_CAP: crate::live::Switch = crate::live::Switch::new("DILIH_SMALL_PAST_CAP", crate::live::set_not_zero);

/// The largest texture (bytes) that goes past the cut ([`SMALL_PAST_CAP`]).
const SMALL_BYTES: u64 = 512 << 10;
/// What small textures may take past the cut in a pass ([`SMALL_PAST_CAP`]).
const SMALL_ROOM: u64 = 192 * MIB;

/// Since the last [`line`]: textures let past the cut for being small, larger ones left for
/// the next pass then ([`SMALL_PAST_CAP`]).
static SMALL_PAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The room past `limit` for small textures, with `bytes` the uncut budget (0: none).
fn small_room(on: bool, bytes: u64, limit: u64, critical: bool, guarded: bool) -> u64 {
    if !on || critical || guarded { 0 } else { bytes.saturating_sub(limit).min(SMALL_ROOM) }
}

/// Past the cut ([`SMALL_PAST_CAP`]): whether a texture of `len` bytes goes (counted).
pub(crate) fn small_passes(len: Option<u64>) -> bool {
    let small = len.is_some_and(|len| len <= SMALL_BYTES);
    SMALL_PAST[usize::from(!small)].fetch_add(1, Ordering::Relaxed);
    small
}

/// [`prefetch_limit`] as the pass takes it ([`soft_caps`]), counted; and the room past it for
/// small textures ([`SMALL_PAST_CAP`]).
pub(crate) fn texture_pass_limit(bytes: u64) -> (u64, u64) {
    let critical = critical_commit();
    let soft = soft_caps();
    let mut pressure = soft && pressured();
    let due = crate::draw::HEAP_TEXTURES_QUEUE[1].load(Ordering::Relaxed);
    if bursts(TEXTURE_BURST.get(), due, pressure, critical) {
        BURSTS.fetch_add(1, Ordering::Relaxed);
        pressure = false;
    }
    let (limited, staging) = (soft && limited_host_ram(), crate::texture::live_staging_bytes());
    let limit = prefetch_limit(bytes, pressure, critical, limited, staging, PRESSURE_RELATIVE.on());
    if limit < bytes {
        CAPPED[usize::from(!critical)].fetch_add(1, Ordering::Relaxed);
    }
    (limit, small_room(SMALL_PAST_CAP.on(), bytes, limit, critical, limited && staging >= GIB))
}

/// The 5-second line of these switches: passes that burst, seconds under pressure, and the
/// stand-ins of textures made small while the card was full (`crate::resource::small_counts`).
pub(crate) fn line() {
    let bursts = BURSTS.swap(0, Ordering::Relaxed);
    let [seen, under] = [0, 1].map(|i| PRESSURE_SECONDS[i].swap(0, Ordering::Relaxed));
    let [small, large] = [0, 1].map(|i| SMALL_PAST[i].swap(0, Ordering::Relaxed));
    let [made, grown, gone, whole, waiting] = crate::resource::small_counts();
    tracing::info!(
        "texture budget switches, last {seen} s: host memory pressure {under} s (DILIH_PRESSURE_RELATIVE={}), passes that kept \
         their whole budget for a backlog of due slots {bursts} (DILIH_TEXTURE_BURST={}), small textures past the cut {small}          and larger ones left for the next pass then {large} (DILIH_SMALL_PAST_CAP={}); since the start, textures shown from \
         their small levels while the card was full {made} (and {whole} small enough to make whole), grown back {grown}, gone \
         before they grew {gone}, waiting to grow {waiting} (DILIH_SMALL_WHEN_FULL={})",
        PRESSURE_RELATIVE.get(),
        TEXTURE_BURST.get(),
        SMALL_PAST_CAP.get(),
        crate::resource::small_when_full(),
    );
}

/// A soft per-frame admission limit. A single texture can cross it. The
/// queue retains unserved slots so they can be retried on later frames.
/// `relative` ([`PRESSURE_RELATIVE`]): pressure alone halves it, not a cliff.
pub(crate) fn prefetch_limit(bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64, relative: bool) -> u64 {
    if critical {
        bytes.min(16 << 20)
    } else if pressure && relative && !(limited && staging >= GIB) {
        bytes / 2
    } else if pressure || (limited && staging >= GIB) {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bake_and_lookahead_leave_room_for_live_game_allocations() {
        for (commit, bake, lookahead, growth) in [
            (128 * MIB, false, false, false),
            (256 * MIB, true, false, false),
            (512 * MIB, true, true, false),
            (768 * MIB, true, true, false),
            (1024 * MIB, true, true, true),
        ] {
            assert_eq!(has_upload_reserve(commit, true), bake);
            assert_eq!(has_upload_reserve(commit, false), lookahead);
            assert_eq!(has_growth_reserve(commit, false), growth);
        }
    }

    #[test]
    fn either_constraint_enters_pressure_and_both_must_recover() {
        assert!(next_pressure(false, 12 * GIB, 4 * GIB));
        assert!(next_pressure(false, 3 * GIB, 16 * GIB));
        assert!(next_pressure(true, 4 * GIB, 7 * GIB));
        assert!(next_pressure(true, 6 * GIB, 5 * GIB));
        assert!(!next_pressure(true, 5 * GIB, 6 * GIB));
        assert!(!next_pressure(false, 4 * GIB, 5 * GIB));
    }

    /// The relative rule: our PC driving (32 GB, 2.5 GB free, 26 GB of a 64 GB commit limit
    /// left) is not under pressure; a 16 GB PC goes by its own sizes; both must clear to leave.
    #[test]
    fn relative_pressure_goes_by_the_pcs_own_sizes() {
        let r = next_pressure_relative;
        assert!(!r(false, 2560 * MIB, 26 * GIB, 32 * GIB, 64 * GIB));
        assert!(r(false, 1800 * MIB, 26 * GIB, 32 * GIB, 64 * GIB), "under 6 % of RAM free");
        assert!(r(false, 8 * GIB, 5 * GIB, 32 * GIB, 64 * GIB), "commit at its line (5.1 GB)");
        assert!(r(true, 3 * GIB, 26 * GIB, 32 * GIB, 64 * GIB), "physical not back to 10 %");
        assert!(!r(true, 4 * GIB, 26 * GIB, 32 * GIB, 64 * GIB), "both clear");
        assert!(r(true, 8 * GIB, 7 * GIB, 32 * GIB, 64 * GIB), "commit not yet 1.5 times its line");
        assert!(!r(false, 1200 * MIB, 10 * GIB, 16 * GIB, 32 * GIB));
        assert!(r(false, 900 * MIB, 10 * GIB, 16 * GIB, 32 * GIB));
        assert!(r(false, 4 * GIB, 3 * GIB, 16 * GIB, 32 * GIB));
        // Graded: half, the staging guard and the critical cap as before.
        assert_eq!(prefetch_limit(192 << 20, true, false, false, 0, true), 96 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, false, true, GIB, true), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, true, false, 0, true), 16 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, false, 0, true), 512 << 20);
    }

    #[test]
    fn a_backlog_lifts_the_pressure_cut_not_the_critical_one() {
        assert_eq!((burst_due(None), burst_due(Some("0")), burst_due(Some("1")), burst_due(Some("300"))), (0, 0, 512, 300));
        assert!(bursts(512, 512, true, false));
        assert!(!bursts(512, 511, true, false), "below the backlog");
        assert!(!bursts(0, 5000, true, false), "off");
        assert!(!bursts(512, 5000, false, false), "nothing to lift");
        assert!(!bursts(512, 5000, true, true), "critical commit still cuts");
    }

    #[test]
    fn small_textures_pass_the_cut_only_within_their_room() {
        // Cut from 576 to 64 MiB by pressure: 192 MiB more for small ones; less where the cut was smaller.
        assert_eq!(small_room(true, 576 * MIB, 64 * MIB, false, false), 192 * MIB);
        assert_eq!(small_room(true, 192 * MIB, 64 * MIB, false, false), 128 * MIB);
        assert_eq!(small_room(true, 192 * MIB, 192 * MIB, false, false), 0, "nothing cut");
        assert_eq!(small_room(false, 576 * MIB, 64 * MIB, false, false), 0, "off");
        assert_eq!(small_room(true, 576 * MIB, 16 * MIB, true, false), 0, "the critical clause stays");
        assert_eq!(small_room(true, 576 * MIB, 64 * MIB, false, true), 0, "the staging guard stays");
        assert!(small_passes(Some(512 << 10)));
        assert!(!small_passes(Some((512 << 10) + 1)));
        assert!(!small_passes(None), "size not known: waits");
    }

    #[test]
    fn prefetch_respects_existing_budgets_and_resumes_after_recovery() {
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB, false), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB - 1, false), 512 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, false, 2 * GIB, false), 512 << 20);
        assert_eq!(prefetch_limit(0, true, true, false, 0, false), 0);
        assert_eq!(prefetch_limit(8 << 20, true, true, false, 0, false), 8 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, false, false, 0, false), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, true, false, 0, false), 16 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, false, 0, false), 192 << 20);
    }
}
