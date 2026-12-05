//! (`DILIH_GPU_RO_SKIP`, `DILIH_GPU_RO_CHECK`) Title memory the title asked for
//! with a read-only GPU protection (`PAGE_GRAPHICS_READONLY`, `_EXECUTE` or
//! `_EXECUTE_READ`, and neither `_READWRITE` nor `_EXECUTE_READWRITE`), kept
//! as sorted, disjoint `[start, end)` intervals.
//!
//! On the console shaders cannot store to such pages. A title may still bind
//! one raw unordered-access view over neighbouring regions of different GPU
//! protections (the graphics heap's read-only constant ring next to memory
//! shaders write), so the read-only part was declared shader-written:
//! snapshotted, compared and waited on before the title's CPU wrote it again.
//! With the skip, [`crate::shadow::Shadow::shader_writes`] leaves those
//! intervals out. With the check, the protections are noted, ranges stay
//! whole, and the card compare warns for each changed piece in read-only memory.
//!
//! Port of readmet3xt-lab/foxhound a22f620 and 70abcab (`VICTORY_GPU_RO_SKIP`,
//! `_CHECK`; itself after VIctory-NVIDIA 62312dfd by Mikael Järvinen and
//! 02a28cd4 by FIocker), GPL-3.0-or-later. Not its guard or its title
//! `VirtualProtect` hook (DILIH does not hook the title's `VirtualProtect`).

use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static READONLY: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());
/// The lowest start and highest end in [`READONLY`] (both 0 when empty): most
/// declared ranges miss them all without taking the lock.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Bytes shaders were declared to write that the skip left out, since the last line.
static LEFT: AtomicU64 = AtomicU64::new(0);

fn env_one(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

/// `DILIH_GPU_RO_SKIP=1` (off): declared shader writes leave out read-only
/// memory. Not with [`check`], which keeps the whole ranges to check them.
pub(crate) fn skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !check() && env_one("DILIH_GPU_RO_SKIP"))
}

/// `DILIH_GPU_RO_CHECK=1` (off): the card compare warns for changed pieces in
/// read-only memory: a check that [`skip`] would leave out nothing shaders wrote.
pub(crate) fn check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_one("DILIH_GPU_RO_CHECK"))
}

/// Whether GPU protections are noted at all (either switch).
pub fn noted() -> bool {
    skip() || check()
}

fn set_bounds(all: &[(u64, u64)]) {
    let (lo, hi) = match (all.first(), all.last()) {
        (Some(&(lo, _)), Some(&(_, hi))) => (lo, hi),
        _ => (0, 0),
    };
    BOUNDS[0].store(lo, Relaxed);
    BOUNDS[1].store(hi, Relaxed);
}

fn misses(start: u64, end: u64) -> bool {
    end <= start || BOUNDS[1].load(Relaxed) <= start || BOUNDS[0].load(Relaxed) >= end
}

/// The title asked for `[at, at + len)` with a read-only GPU protection.
pub fn readonly(at: usize, len: usize) {
    if len == 0 || !noted() {
        return;
    }
    let (mut from, mut to) = (at as u64, (at as u64).saturating_add(len as u64));
    let mut all = READONLY.write().unwrap_or_else(|e| e.into_inner());
    let mut merged = Vec::with_capacity(all.len() + 1);
    let mut placed = false;
    for &(a, b) in all.iter() {
        if b < from {
            merged.push((a, b));
        } else if a > to {
            if !placed {
                merged.push((from, to));
                placed = true;
            }
            merged.push((a, b));
        } else {
            // Touching or overlapping: one interval.
            from = from.min(a);
            to = to.max(b);
        }
    }
    if !placed {
        merged.push((from, to));
    }
    *all = merged;
    set_bounds(&all);
    let n = all.len();
    drop(all);
    static NOTED: AtomicU64 = AtomicU64::new(0);
    let times = NOTED.fetch_add(1, Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::info!("title memory with a read-only GPU protection noted {times} times, last {at:#x}+{len:#x}; {n} regions now (DILIH_GPU_RO_SKIP)");
    }
}

/// The title asked for `[at, at + len)` with any other GPU protection (or let
/// it go): read-only intervals in it are cut out. Cutting too much only
/// declares more written, never less.
pub fn writable(at: usize, len: usize) {
    if len == 0 || !noted() {
        return;
    }
    cut(at as u64, (at as u64).saturating_add(len as u64));
}

fn cut(start: u64, end: u64) {
    if misses(start, end) {
        return;
    }
    let mut all = READONLY.write().unwrap_or_else(|e| e.into_inner());
    let mut next = Vec::with_capacity(all.len() + 1);
    for &(a, b) in all.iter() {
        if b <= start || a >= end {
            next.push((a, b));
            continue;
        }
        if a < start {
            next.push((a, start));
        }
        if b > end {
            next.push((end, b));
        }
    }
    *all = next;
    set_bounds(&all);
}

/// The title let go of `[at, at + len)`. `len` 0: the allocation at `at`, whose
/// end was not found; neighbouring allocations were merged when noted, so the
/// interval holding `at` is cut from `at` to its end.
pub(crate) fn freed(at: usize, len: usize) {
    if !noted() {
        return;
    }
    let start = at as u64;
    if BOUNDS[1].load(Relaxed) <= start {
        return;
    }
    let end = if len != 0 {
        start.saturating_add(len as u64)
    } else {
        let all = READONLY.read().unwrap_or_else(|e| e.into_inner());
        match all.get(all.partition_point(|&(_, b)| b <= start)) {
            Some(&(a, b)) if a <= start => b,
            _ => return,
        }
    };
    cut(start, end);
}

/// Whether `[start, start + len)` overlaps read-only memory.
pub(crate) fn overlaps(start: u64, len: u64) -> bool {
    let end = start.saturating_add(len);
    if len == 0 || misses(start, end) {
        return false;
    }
    let all = READONLY.read().unwrap_or_else(|e| e.into_inner());
    all.get(all.partition_point(|&(_, b)| b <= start)).is_some_and(|&(a, _)| a < end)
}

/// The parts of `[start, start + len)` shaders may write: `None` when no
/// read-only interval overlaps it, else what is left (empty when all of it is
/// read-only). Counts what is left out for [`line`].
pub(crate) fn writable_parts(start: u64, len: u64) -> Option<Vec<(u64, u64)>> {
    let end = start.saturating_add(len);
    if len == 0 || misses(start, end) {
        return None;
    }
    let all = READONLY.read().unwrap_or_else(|e| e.into_inner());
    let mut i = all.partition_point(|&(_, b)| b <= start);
    if all.get(i).is_none_or(|&(a, _)| a >= end) {
        return None;
    }
    let mut out = Vec::new();
    let mut cursor = start;
    while let Some(&(a, b)) = all.get(i) {
        if a >= end {
            break;
        }
        if a > cursor {
            out.push((cursor, a));
        }
        cursor = cursor.max(b.min(end));
        if cursor >= end {
            break;
        }
        i += 1;
    }
    if cursor < end {
        out.push((cursor, end));
    }
    let kept: u64 = out.iter().map(|&(a, b)| b - a).sum();
    LEFT.fetch_add(len - kept, Relaxed);
    Some(out)
}

/// `DILIH_GPU_RO_CHECK=1`: a changed piece `[at, at + len)` the card compare
/// found (in a declared range) is warned of if it overlaps read-only memory.
pub(crate) fn changed_piece(at: u64, len: u64, declared: (usize, usize)) {
    if !overlaps(at, len) {
        return;
    }
    static WARNED: AtomicU64 = AtomicU64::new(0);
    let hit = WARNED.fetch_add(1, Relaxed) + 1;
    if hit <= 16 || hit.is_power_of_two() {
        tracing::warn!(
            hit,
            piece = format_args!("{at:#x}..{:#x}", at + len),
            declared = format_args!("{:#x}..{:#x}", declared.0, declared.1),
            "DILIH_GPU_RO_CHECK: the compare found changed bytes in memory with a read-only GPU protection"
        );
    }
}

/// The frame-rate line's part: MB per frame the skip left out.
pub(crate) fn line(frames: f64) {
    let mb = LEFT.swap(0, Relaxed) as f64 / 1e6 / frames;
    if mb > 0.0 {
        tracing::info!("{mb:.1} MB per frame declared written by shaders in read-only GPU memory, left out (DILIH_GPU_RO_SKIP)");
    }
}

#[cfg(test)]
mod tests {
    use super::{READONLY, cut, overlaps, set_bounds, writable_parts};

    // The intervals are one process-wide list: each test uses its own addresses
    // and puts them in directly (the switches are off in tests).
    fn put(a: u64, b: u64) {
        let mut all = READONLY.write().unwrap();
        all.push((a, b));
        all.sort_unstable();
        set_bounds(&all);
    }

    /// A hole in the middle leaves two parts, a range all inside it none,
    /// ranges beside it are left whole.
    #[test]
    fn read_only_parts_are_cut_out() {
        let base = 0x7e20_0000_0000u64;
        put(base + 0x2_0000, base + 0x5_0000);
        assert_eq!(writable_parts(base + 0x3_0000, 0x1_0000), Some(vec![]));
        assert_eq!(writable_parts(base, 0x8_0000), Some(vec![(base, base + 0x2_0000), (base + 0x5_0000, base + 0x8_0000)]));
        assert_eq!(writable_parts(base, 0x4_0000), Some(vec![(base, base + 0x2_0000)]));
        assert_eq!(writable_parts(base, 0x2_0000), None);
        assert_eq!(writable_parts(base + 0x5_0000, 0x3_0000), None);
        assert!(overlaps(base + 0x4_f000, 0x2000));
        assert!(!overlaps(base + 0x5_0000, 0x1000));
        cut(base, base + 0x8_0000);
        assert!(!overlaps(base, 0x8_0000));
    }

    /// Two neighbouring read-only allocations are one interval; cutting the
    /// second leaves it writable and the first still read-only.
    #[test]
    fn a_freed_neighbour_is_writable_again() {
        let base = 0x7e30_0000_0000u64;
        let (a, b) = ((base, base + 0x1_0000), (base + 0x1_0000, base + 0x3_0000));
        put(a.0, b.1);
        cut(b.0, b.1);
        assert!(!overlaps(b.0, b.1 - b.0));
        assert!(overlaps(a.0, a.1 - a.0));
        assert_eq!(writable_parts(a.0, b.1 - a.0), Some(vec![b]));
        cut(a.0, a.1);
        assert!(!overlaps(a.0, b.1 - a.0));
    }
}
