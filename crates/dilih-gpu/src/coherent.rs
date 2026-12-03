//! (Plan step 3) `DILIH_COHERENT_SET=1|verify` (default off): no copy-back
//! of shader writes outside a coherent set.
//!
//! Today every range a list's shaders may write (`Shadow::shader_writes`,
//! then `Shadow::gpu_writes`) is
//! kept two-sided: a snapshot before the submission, a compare after it, the
//! dwords that differ fetched and merged into title memory, and later
//! submissions that refresh the range wait on its flights
//! (`stale_under_flights`). Most of those bytes are GPU-authoritative: the
//! title's CPU never reads them (render targets kept in buffers, compute
//! scratch, write-combined memory). With the switch a declared range of at
//! least `DILIH_COHERENT_SET_FLOOR_KB` (default 1024) none of whose 64 KiB
//! pages is in the coherent set is left on the card, as `DILIH_WC_NO_BACK`
//! leaves write-combined ranges: no snapshot, no compare, no fetch, no wait.
//!
//! The coherent set: pages on which the CPU was seen after their shader
//! writes were left on the card - a write the write watch or a guard found
//! there (title CPU or a writer of ours), an engine buffer lock over them
//! (read or write: `lockmeter::locked`), a title read the load-read meter
//! caught (`DILIH_LOAD_READ_METER=1`). Those stay two-sided for good (the
//! usual dword diff against the kept snapshot). Each such sighting is said
//! (the first 16, then every power of two) and counted on the region table
//! (`DILIH_REFRESH_ACCOUNT=1`): the first one may have read old bytes.
//!
//! What stays coherent whatever the switch: declared ranges under the floor
//! (the exposure / luminance results the title reads back are small; one
//! declared through a view over the floor is NOT protected by it; with no
//! floor `DILIH_WC_NO_BACK` turned cutscenes near black), texture-to-buffer
//! read-backs (`HostList::defer_read_back` and the read-back pool: not shader
//! writes, untouched here), the title's buffer copies done on the card (their
//! destination may be a buffer it reads back: only shaders' unordered-access
//! writes are looked at), in-place copies (nothing to copy back) and mapped
//! windows.
//!
//! Joining the set does not bring back what was left on the card before: the
//! diff of the next declaration finds only what that one changes.
//!
//! Not safe by construction, so off by default: a CPU read with no lock and
//! no guard (a plain load from a buffer the GPU wrote) is not seen, and reads
//! bytes from before the shaders' writes; a page the title writes is taken
//! whole from title memory and takes back the shaders' bytes in it (the
//! write marks it coherent, from the next declaration on). `=verify` keeps
//! the copy-back and counts what would have been left on the card and the
//! sightings (pages landed in the last frames are not counted as the CPU's:
//! the copy-back itself wrote them).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const PAGE: usize = crate::watch::PAGE;

/// Pages whose shader writes were left on the card (or, `=verify`, would
/// have been).
static NOBACK: crate::watch::Bits = crate::watch::Bits::new();
/// Pages the CPU was seen on after that: two-sided for good.
static COHERENT: crate::watch::Bits = crate::watch::Bits::new();

/// 0 off, 1 on, 2 verify.
pub(crate) fn mode() -> u8 {
    static M: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *M.get_or_init(|| {
        let m = parse_mode(std::env::var("DILIH_COHERENT_SET").ok().as_deref());
        if m != 0 {
            tracing::info!(
                "DILIH_COHERENT_SET={}: shader-write ranges of {} KiB or more in no page the CPU was seen on are {} (DILIH_COHERENT_SET_FLOOR_KB)",
                if m == 1 { "1" } else { "verify" },
                floor() >> 10,
                if m == 1 { "left on the card: no copy-back, no wait on their flights" } else { "counted (copy-back kept)" },
            );
        }
        m
    })
}

fn parse_mode(v: Option<&str>) -> u8 {
    match v.map(str::trim) {
        Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    }
}

/// Whether the switch is on in either mode (the runtime installs the
/// engine's lock hooks then).
pub fn on() -> bool {
    mode() != 0
}

/// The smallest declared range left on the card, in bytes.
fn floor() -> usize {
    static F: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *F.get_or_init(|| std::env::var("DILIH_COHERENT_SET_FLOOR_KB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1024) << 10)
}

/// What [`leave_on_card`] decides for a declared range of `len` bytes, given
/// whether any of its pages is coherent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Verdict {
    /// Under the floor: two-sided.
    Small,
    /// A page of it is in the coherent set: two-sided.
    Coherent,
    /// Left on the card (`=1`) or counted as such (`=verify`).
    Card,
}

pub(crate) fn verdict(len: usize, floor: usize, coherent: bool) -> Verdict {
    if len < floor.max(1) {
        Verdict::Small
    } else if coherent {
        Verdict::Coherent
    } else {
        Verdict::Card
    }
}

/// Since the line: ranges declared two-sided for size, for coherence, left
/// on the card; their bytes; sightings by kind (write, lock, read).
static N: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const SIGHT_WRITE: usize = 6;
const SIGHT_LOCK: usize = 7;
const SIGHT_READ: usize = 8;
/// Since the start: sightings.
static SIGHTED: AtomicU64 = AtomicU64::new(0);

/// (`Shadow::shader_writes`) Whether the shader writes of `[address, address +
/// len)` stay on the card (`=1`); `false` when off, under `=verify`, for a
/// small range or one with a coherent page.
pub(crate) fn leave_on_card(address: usize, len: usize) -> bool {
    let m = mode();
    if m == 0 || len == 0 {
        return false;
    }
    let (first, last) = (address / PAGE, address.saturating_add(len).div_ceil(PAGE));
    let v = verdict(len, floor(), len >= floor() && COHERENT.any(first, last));
    let k = match v {
        Verdict::Small => 0,
        Verdict::Coherent => 1,
        Verdict::Card => 2,
    };
    N[k].fetch_add(1, Relaxed);
    N[3 + k].fetch_add(len as u64, Relaxed);
    maybe_line();
    if v != Verdict::Card {
        return false;
    }
    if !NOBACK.all(first, last) {
        for page in first..last {
            NOBACK.set(page);
        }
    }
    m == 1
}

/// A sighting of the CPU on `[at, at + len)`: its pages left on the card
/// join the coherent set. `kind` names it.
fn sighted(at: usize, len: usize, kind: usize) {
    let (first, last) = (at / PAGE, at.saturating_add(len.max(1)).div_ceil(PAGE));
    // (Bounded: a lock of a huge range.)
    let last = last.min(first + (1 << 16));
    if !NOBACK.any(first, last) {
        return;
    }
    let mut new = false;
    for page in NOBACK.set_in(first, last) {
        if !COHERENT.any(page, page + 1) {
            COHERENT.set(page);
            new = true;
        }
    }
    if !new {
        return;
    }
    N[kind].fetch_add(1, Relaxed);
    crate::regionacct::noback_touched(at);
    let n = SIGHTED.fetch_add(1, Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            bytes = len,
            sighting = n,
            region = crate::lockmeter::region_of(at as u64).1,
            what = ["", "", "", "", "", "", "a write (write watch / guard)", "an engine buffer lock", "a title read (load-read meter)"][kind],
            "DILIH_COHERENT_SET: the CPU touched a range whose shader writes were left on the card: two-sided from its next declaration on; what shaders wrote before that never reached title memory"
        );
    }
}

/// (`watch::kernel_written`) The write watch found 64 KiB page `page`
/// written. Under `=verify` a page the copy-back landed on lately is ours.
pub(crate) fn found_written(pages: &[(usize, u16)]) {
    let m = mode();
    if m == 0 {
        return;
    }
    for &(page, _) in pages {
        if !NOBACK.any(page, page + 1) || COHERENT.any(page, page + 1) {
            continue;
        }
        if m == 2 && crate::watch::landed_lately(page * PAGE, PAGE, 2) {
            continue;
        }
        sighted(page * PAGE, PAGE, SIGHT_WRITE);
    }
}

/// The last address a sighting inside an exception handler was made at (said
/// on the line: no logging in the handler).
static LAST_IN_HANDLER: AtomicU64 = AtomicU64::new(0);

/// A sighting inside an exception handler: the bits and counts only (no
/// lock, no read of title memory, no logging there).
fn sighted_in_handler(at: usize, kind: usize) {
    let page = at / PAGE;
    if NOBACK.any(page, page + 1) && !COHERENT.any(page, page + 1) {
        COHERENT.set(page);
        N[kind].fetch_add(1, Relaxed);
        SIGHTED.fetch_add(1, Relaxed);
        LAST_IN_HANDLER.store(at as u64, Relaxed);
    }
}

/// (The guard handler) A write fault at `at` was taken.
pub(crate) fn fault_written(at: usize) {
    if mode() != 0 {
        sighted_in_handler(at, SIGHT_WRITE);
    }
}

/// (`lockmeter::locked`) The engine locked `[ptr, ptr + bytes)`, mode `mode`.
pub(crate) fn locked(ptr: u64, bytes: u64, ok: bool) {
    if mode() == 0 || !ok || ptr == 0 || bytes == 0 {
        return;
    }
    sighted(ptr as usize, bytes as usize, SIGHT_LOCK);
}

/// (`loadmeter::fault`, inside the handler) Title code read `at`.
pub(crate) fn title_read(at: usize) {
    if mode() != 0 {
        sighted_in_handler(at, SIGHT_READ);
    }
}

fn maybe_line() {
    static LAST: std::sync::Mutex<Option<(std::time::Instant, u64)>> = std::sync::Mutex::new(None);
    let now = std::time::Instant::now();
    let frame = crate::frame::current();
    let frames = {
        let Ok(mut last) = LAST.try_lock() else { return };
        let (at, f) = *last.get_or_insert((now, frame));
        if now.duration_since(at).as_secs() < 5 {
            return;
        }
        *last = Some((now, frame));
        frame.saturating_sub(f).max(1) as f64
    };
    let n: Vec<u64> = N.iter().map(|v| v.swap(0, Relaxed)).collect();
    let mb = |v: u64| v as f64 / 1e6 / frames;
    tracing::info!(
        "coherent set (DILIH_COHERENT_SET={}) per frame: shader-write declarations two-sided for size {:.0} ({:.1} MB), for a coherent page {:.0} ({:.1} MB), \
         {} {:.0} ({:.1} MB); new sightings of the CPU on ranges left on the card: writes {}, engine locks {}, title reads {} (since the start {}; the last one in a fault handler at {:#x})",
        if mode() == 1 { "1" } else { "verify" },
        n[0] as f64 / frames,
        mb(n[3]),
        n[1] as f64 / frames,
        mb(n[4]),
        if mode() == 1 { "left on the card" } else { "would be left on the card" },
        n[2] as f64 / frames,
        mb(n[5]),
        n[SIGHT_WRITE],
        n[SIGHT_LOCK],
        n[SIGHT_READ],
        SIGHTED.load(Relaxed),
        LAST_IN_HANDLER.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_parsed_strictly() {
        assert_eq!(parse_mode(Some("1")), 1);
        assert_eq!(parse_mode(Some(" verify ")), 2);
        assert_eq!(parse_mode(Some("on")), 0);
        assert_eq!(parse_mode(None), 0);
    }

    /// Under the floor two-sided; at or over it two-sided only with a
    /// coherent page.
    #[test]
    fn floor_then_coherence() {
        let floor = 1 << 20;
        assert_eq!(verdict(4096, floor, false), Verdict::Small);
        assert_eq!(verdict(floor - 1, floor, true), Verdict::Small);
        assert_eq!(verdict(floor, floor, false), Verdict::Card);
        assert_eq!(verdict(floor * 8, floor, true), Verdict::Coherent);
        // A floor of 0 still keeps empty ranges out.
        assert_eq!(verdict(0, 0, false), Verdict::Small);
    }

    /// A sighting moves only pages left on the card into the coherent set,
    /// and a range with one coherent page is seen as such.
    #[test]
    fn sightings_join_only_pages_left_on_the_card() {
        let base = 0x7e_0000_0000usize / PAGE;
        for p in base..base + 4 {
            NOBACK.set(p);
        }
        // Outside: nothing.
        sighted((base + 10) * PAGE, PAGE, SIGHT_LOCK);
        assert!(!COHERENT.any(base + 10, base + 11));
        // Over the edge: only the page left on the card.
        sighted((base + 3) * PAGE + 16, 2 * PAGE, SIGHT_LOCK);
        assert!(COHERENT.any(base + 3, base + 4));
        assert!(!COHERENT.any(base + 4, base + 5));
        assert!(!COHERENT.any(base, base + 3));
        assert!(COHERENT.any(base, base + 4));
    }
}
