//! (`DILIH_STREAM_FINALS=1`) Final ranges of title memory: a streamed
//! resource's physical chunks, which the title says through its own calls it
//! does not write from their placement to their release. Host copies take a
//! final range once per generation and then neither ask the write watch or
//! the guards about it nor copy it again.
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/finals.rs:1-470
//! (class `Streamed` only) and crates/larp-gpu/src/streamed.rs:1-80,
//! GPL-3.0-or-later; the title's events come from `dilih_hle::streamfinals`.
//!
//! - A placed chunk's range (at the address the GPU is given: window B) is
//!   final with a new generation; a placement over a final range replaces it.
//! - A release ends it, and so does any write of ours there (a storage read,
//!   what shaders wrote put back, a mapping change): [`written`] before the
//!   write, after which the write watch and the guards cover it as before.
//! - A host copy (`crate::shadow::Shadow`) holds, per final range, the parts
//!   it took at that range's generation ([`Held`]); [`refresh`] takes what it
//!   lacks and leaves the rest of the range alone with nothing asked.
//!
//! The premise (larp's, checked there with a checksum): no title code writes
//! a placed chunk until its release. A title write there while final is not
//! seen by the copies until the range ends.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};

/// Whether the switch is on (read once).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_STREAM_FINALS").is_ok_and(|v| v.trim() == "1"))
}

pub(crate) struct Final {
    start: usize,
    end: usize,
    generation: u64,
}

static FINALS: RwLock<BTreeMap<usize, Arc<Final>>> = RwLock::new(BTreeMap::new());
/// The lowest start and highest end any final range had (never narrowed).
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn finals() -> std::sync::RwLockReadGuard<'static, BTreeMap<usize, Arc<Final>>> {
    FINALS.read().unwrap_or_else(|e| e.into_inner())
}

fn finals_mut() -> std::sync::RwLockWriteGuard<'static, BTreeMap<usize, Arc<Final>>> {
    FINALS.write().unwrap_or_else(|e| e.into_inner())
}

/// Whether `[from, to)` may share a byte with a final range. No lock.
#[inline]
pub(crate) fn touches(from: usize, to: usize) -> bool {
    from < to && from < SPAN[1].load(Relaxed) && to > SPAN[0].load(Relaxed)
}

/// The final ranges sharing a byte with `[from, to)`, in address order.
fn overlapping(map: &BTreeMap<usize, Arc<Final>>, from: usize, to: usize) -> Vec<Arc<Final>> {
    // Ranges do not overlap, so their ends rise with their starts.
    let mut v: Vec<Arc<Final>> = map.range(..to).rev().take_while(|(_, f)| f.end > from).map(|(_, f)| f.clone()).collect();
    v.reverse();
    v
}

// Counts for the line: made, ended by a release, ended by our write, replaced; bytes taken; bytes passed over.
const MADE: usize = 0;
const RELEASED: usize = 1;
const WRITTEN: usize = 2;
const REPLACED: usize = 3;
const TAKEN: usize = 4;
const PASSED: usize = 5;
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn end_in(map: &mut BTreeMap<usize, Arc<Final>>, from: usize, to: usize, why: usize) {
    for f in overlapping(map, from, to) {
        map.remove(&f.start);
        COUNTS[why].fetch_add(1, Relaxed);
    }
}

fn end(from: usize, to: usize, why: usize) {
    if !touches(from, to) || overlapping(&finals(), from, to).is_empty() {
        return;
    }
    end_in(&mut finals_mut(), from, to, why);
}

/// `[start, end)` is final from now on with a new generation, in place of any
/// final range it overlaps.
pub fn placed(start: usize, end: usize) {
    if start >= end {
        return;
    }
    let generation = GENERATION.fetch_add(1, Relaxed);
    let mut map = finals_mut();
    end_in(&mut map, start, end, REPLACED);
    map.insert(start, Arc::new(Final { start, end, generation }));
    COUNTS[MADE].fetch_add(1, Relaxed);
    SPAN[0].fetch_min(start, Relaxed);
    SPAN[1].fetch_max(end, Relaxed);
}

/// The title released `[at, at + len)`: what is final there ends.
pub fn released(at: usize, len: usize) {
    end(at, at.saturating_add(len), RELEASED);
}

/// The pager's windows as the title holds them (A, its size, B), told with
/// each event: a write at a window-A address ends what is final at its
/// window-B address too.
static WINDOWS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// The pager's windows now: A's base, their size, B's base.
pub fn windows(a: usize, size: usize, b: usize) {
    for (w, v) in WINDOWS.iter().zip([a, size, b]) {
        w.store(v, Relaxed);
    }
}

/// The address the GPU is given for `at`: moved from window A to window B; else itself.
pub fn bound(at: usize) -> usize {
    let (a, size, b) = (WINDOWS[0].load(Relaxed), WINDOWS[1].load(Relaxed), WINDOWS[2].load(Relaxed));
    if a != 0 && at >= a && at - a < size { at - a + b } else { at }
}

/// A write of ours into `[at, at + len)` is about to be made (or the memory's
/// mapping changes): what is final there stops being so first.
pub(crate) fn written(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    end(at, at.saturating_add(len), WRITTEN);
    let b = bound(at);
    if b != at {
        end(b, b.saturating_add(len), WRITTEN);
    }
}

/// What a host copy holds of final ranges: per range (by start), its
/// generation and the parts of it taken at that generation, in order, apart.
#[derive(Default)]
pub(crate) struct Held(Mutex<BTreeMap<usize, (u64, Vec<(usize, usize)>)>>);

impl Held {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<usize, (u64, Vec<(usize, usize)>)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `[a, b)` of `f` is in the copy now, at `f`'s generation.
    fn mark(&self, f: &Final, a: usize, b: usize) {
        let mut held = self.lock();
        let entry = held.entry(f.start).or_insert_with(|| (f.generation, Vec::new()));
        if entry.0 != f.generation {
            // Another generation took the entry meanwhile: these are not its bytes.
            return;
        }
        let parts = &mut entry.1;
        parts.push((a, b));
        parts.sort_unstable();
        let mut joined: Vec<(usize, usize)> = Vec::with_capacity(parts.len());
        for &(x, y) in parts.iter() {
            match joined.last_mut() {
                Some(last) if x <= last.1 => last.1 = last.1.max(y),
                _ => joined.push((x, y)),
            }
        }
        *parts = joined;
    }
}

/// `[a, b)` without `parts` (in order, apart).
fn missing(parts: &[(usize, usize)], a: usize, b: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = a;
    for &(x, y) in parts {
        if y <= at {
            continue;
        }
        if x >= b {
            break;
        }
        if x > at {
            out.push((at, x));
        }
        at = at.max(y);
        if at >= b {
            break;
        }
    }
    if at < b {
        out.push((at, b));
    }
    out
}

/// Brings `[from, to)` of a host copy up to date as far as final ranges go:
/// the parts of final ranges the copy lacks at their generation are taken with
/// `copy` (title memory into the copy, returning its bytes) and noted in
/// `held`; the parts it holds are left alone, nothing asked. Returns the parts
/// outside final ranges, in order, for the caller to bring up to date as
/// before, and what `copy` returned in all. `None` if no final range meets
/// `[from, to)`.
pub(crate) fn refresh(held: &Held, from: usize, to: usize, mut copy: impl FnMut(usize, usize) -> usize) -> Option<(Vec<(usize, usize)>, usize)> {
    if !touches(from, to) {
        return None;
    }
    let finals = overlapping(&finals(), from, to);
    if finals.is_empty() {
        return None;
    }
    let mut plain = Vec::new();
    let mut take: Vec<(usize, usize, &Arc<Final>)> = Vec::new();
    {
        let mut h = held.lock();
        // Entries of ranges no longer final, inside what is asked: gone.
        h.retain(|&start, (generation, _)| !(from <= start && start < to) || finals.iter().any(|f| f.start == start && f.generation == *generation));
        let mut at = from;
        for f in &finals {
            let (a, b) = (f.start.max(from), f.end.min(to));
            if at < a {
                plain.push((at, a));
            }
            let entry = h.entry(f.start).or_insert_with(|| (f.generation, Vec::new()));
            if entry.0 != f.generation {
                *entry = (f.generation, Vec::new());
            }
            let wanted = missing(&entry.1, a, b);
            let taking: usize = wanted.iter().map(|r| r.1 - r.0).sum();
            COUNTS[PASSED].fetch_add((b - a - taking) as u64, Relaxed);
            take.extend(wanted.into_iter().map(|(x, y)| (x, y, f)));
            at = b;
        }
        if at < to {
            plain.push((at, to));
        }
    }
    let mut copied = 0;
    for &(a, b, f) in &take {
        copied += copy(a, b);
        held.mark(f, a, b);
        COUNTS[TAKEN].fetch_add((b - a) as u64, Relaxed);
    }
    Some((plain, copied))
}

/// The line over the last `secs` seconds (nothing with the switch off).
pub fn line(secs: f64) {
    if !on() {
        return;
    }
    let c: [f64; 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / secs);
    let (n, bytes) = {
        let map = finals();
        (map.len(), map.values().map(|f| (f.end - f.start) as u64).sum::<u64>())
    };
    tracing::info!(
        "DILIH_STREAM_FINALS, a second: {:.1} ranges made final, {:.1} released, {:.1} ended by a write of ours, {:.1} replaced; \
         copies took {:.1} MB of final ranges and passed over {:.1} MB without asking; final now {n} ranges, {} MB",
        c[MADE],
        c[RELEASED],
        c[WRITTEN],
        c[REPLACED],
        c[TAKEN] / 1048576.0,
        c[PASSED] / 1048576.0,
        bytes >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test: the registry is global.
    #[test]
    fn a_final_range_is_taken_once_per_generation_and_ends_on_a_write() {
        let base = 0x6600_0000_0000usize;
        let held = Held::default();
        let mut took = Vec::new();
        // Nothing final there: nothing done.
        assert!(refresh(&held, base, base + 0x1000, |a, b| b - a).is_none());
        placed(base + 0x1000, base + 0x3000);
        let (plain, copied) = refresh(&held, base, base + 0x4000, |a, b| {
            took.push((a, b));
            b - a
        })
        .unwrap();
        assert_eq!(plain, [(base, base + 0x1000), (base + 0x3000, base + 0x4000)]);
        assert_eq!((copied, took.as_slice()), (0x2000, &[(base + 0x1000, base + 0x3000)][..]));
        // Again: held at this generation, nothing taken.
        let (_, copied) = refresh(&held, base, base + 0x4000, |_, _| panic!("taken again")).unwrap();
        assert_eq!(copied, 0);
        // A placement over it: a new generation, taken again.
        placed(base + 0x1000, base + 0x2000);
        let (_, copied) = refresh(&held, base + 0x1000, base + 0x2000, |a, b| b - a).unwrap();
        assert_eq!(copied, 0x1000);
        // A write of ours ends it: the caller's way from then on.
        written(base + 0x1800, 4);
        assert!(refresh(&held, base + 0x1000, base + 0x2000, |_, _| panic!("not final")).is_none());
        placed(base + 0x5000, base + 0x6000);
        released(base + 0x5000, 0x1000);
        assert!(refresh(&held, base + 0x5000, base + 0x6000, |_, _| panic!("released")).is_none());
    }

    #[test]
    fn missing_parts() {
        assert_eq!(missing(&[(2, 4), (6, 8)], 0, 10), [(0, 2), (4, 6), (8, 10)]);
        assert_eq!(missing(&[(0, 10)], 2, 8), []);
        assert_eq!(missing(&[], 3, 5), [(3, 5)]);
    }
}
