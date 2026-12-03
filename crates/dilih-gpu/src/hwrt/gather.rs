//! (`DILIH_HW_RT_FREED_GATHERED`, on by default since 2026-12-03, tested in the pan bench AO113
//! and the live A/B AO114; `=0` off; a live switch) The title memory a
//! page-mapping copy unmaps leaves the native RT tables once, at the copy's end, instead of
//! once per range it is told.
//!
//! Why: [`super::title_memory_freed`] takes six locks of the RT manager (its structures, the
//! top levels' list, the build queue, the LRU, the decoded and the validated index buffers)
//! and walks the queue, the LRU's lists and both index-buffer tables whole, and the GPU view's
//! page-mapping copies (`CopyPageMappingsBatchX`) tell it a page at a time (with
//! `DILIH_MAP_JOIN=1`, a run of views at a time). In the pan benches the title's mapping calls
//! were a fifth of the time the long frames lose (research note 2026-12-03-inline-stalls);
//! Darner measured the walk at 97 % of the copies' time with hardware RT on, ~80 us a page,
//! calls of 400-7,000 pages taking 20-105 ms on the title's thread, and growing as the tables
//! grow (its 7a9d3fd, PR #92 by f41: median 9.75 vs 8.90 fps; rewritten here).
//!
//! With the switch, the ranges `title_memory_unmapping` is told on a thread inside
//! [`freed_gathered`] (the copies, `dilih-hle` `xmem::map_aliases` and `map_alias`) are kept
//! and handed to [`freed_many`] when the outermost one ends, before the call returns to the
//! title: each lock taken once, each table walked once for all of them (the ordered maps by
//! range, the rest by a search among the joined ranges). Whatever `DILIH_MAP_JOIN` did to the
//! notes, each still arrives here as a range, so the two compose.
//!
//! Why nothing else changes: every table loses what lies in any of the ranges, as it did one
//! range after the other (removals of distinct keys commute). What moves is when: at the
//! copy's end, not before each page went. The title cannot name a structure in memory a call of
//! its own is still changing, and what the copy maps is title memory with no structure of ours
//! in it until a build names it.
//!
//! A line every 5 s (target `dilih_gpu::hwrt::gather`), with the switch on or off while native
//! RT is on: ranges told one at a time and their ms, the copies gathered, their ranges, pages,
//! walks and ms, and the structures those walks removed.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use super::{BlasLru, HwRtManager, STATS, manager, requested};

/// Whether a copy's ranges are gathered (`DILIH_HW_RT_FREED_GATHERED`; on unless `0`; live: a
/// copy reads it once, at its start).
fn on() -> bool {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_HW_RT_FREED_GATHERED", READ);
    ON.on()
}

/// The switch's value from its text: on unless `0` (unset, or `NAME=` in the live file: on).
const READ: fn(Option<&str>) -> u64 = crate::live::unless_zero;

/// Whether a copy beginning now gathers: native RT on, and the switch.
fn gathering() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED.with(std::cell::Cell::get) {
        return forced;
    }
    requested() && on()
}

#[cfg(test)]
thread_local! {
    /// (Tests) The switch on this thread alone.
    static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// How deep this thread is in [`freed_gathered`] calls that gather, and the ranges kept.
    static KEPT: RefCell<(u32, Vec<(u64, u64)>)> = const { RefCell::new((0, Vec::new())) };
}

/// Runs `f`, a page-mapping copy: with the switch (and native RT), the ranges unmapped in it
/// leave the RT tables once, at its end ([`freed_many`]); inside another, they go with that
/// one's.
pub fn freed_gathered<R>(f: impl FnOnce() -> R) -> R {
    let _gather = Gather::begin();
    f()
}

/// [`KEPT`]'s depth while it lives.
struct Gather(bool);

impl Gather {
    fn begin() -> Self {
        let on = gathering();
        if on {
            KEPT.with(|k| k.borrow_mut().0 += 1);
        }
        Gather(on)
    }
}

impl Drop for Gather {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        let kept = KEPT.with(|k| {
            let mut k = k.borrow_mut();
            k.0 -= 1;
            if k.0 == 0 { std::mem::take(&mut k.1) } else { Vec::new() }
        });
        if kept.is_empty() || !requested() {
            return;
        }
        let started = Instant::now();
        let removed = freed_many(&kept);
        COUNTS[2].fetch_add(1, Relaxed);
        COUNTS[3].fetch_add(kept.len() as u64, Relaxed);
        COUNTS[4].fetch_add(kept.iter().map(|r| r.1.div_ceil(4096)).sum(), Relaxed);
        COUNTS[5].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        COUNTS[6].fetch_add(removed as u64, Relaxed);
        line();
    }
}

/// `title_memory_unmapping`'s note to the RT tables: kept, inside a gathering copy, else
/// [`super::title_memory_freed`] now.
pub(crate) fn unmapping(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let kept = KEPT.with(|k| {
        let mut k = k.borrow_mut();
        let inside = k.0 > 0;
        if inside {
            k.1.push((at as u64, len as u64));
        }
        inside
    });
    if kept || !requested() {
        return;
    }
    let started = Instant::now();
    super::title_memory_freed(at, len);
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    line();
}

/// Since the last line: ranges told one at a time, their ns; copies gathered, their ranges,
/// pages, ns, structures and requests their walks removed.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The 5 s line, when it is due.
fn line() {
    static START: OnceLock<Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let last = LAST_MS.load(Relaxed);
    if now < last + 5000 || LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let c: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect();
    if c.iter().all(|&n| n == 0) {
        return;
    }
    tracing::info!(target: "dilih_gpu::hwrt::gather", "{}", line_text((now - last) as f64 / 1e3, on(), &c));
}

/// The line's words: `c` as [`COUNTS`].
fn line_text(secs: f64, on: bool, c: &[u64]) -> String {
    format!(
        "native RT tables told of unmapped title memory, last {secs:.1} s (DILIH_HW_RT_FREED_GATHERED={}): {} ranges one at a time, {:.1} ms; {} copies gathered {} ranges ({} pages) into one walk each, {:.1} ms, {} structures and requests gone",
        u8::from(on),
        c[0],
        c[1] as f64 / 1e6,
        c[2],
        c[3],
        c[4],
        c[5] as f64 / 1e6,
        c[6],
    )
}

/// `ranges` (address, bytes; in any order) as `[start, end)` spans joined where they touch or
/// overlap, in order; empty ones out.
fn joined(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut spans: Vec<(u64, u64)> =
        ranges.iter().filter(|r| r.1 != 0).map(|&(at, len)| (at, at.saturating_add(len))).collect();
    spans.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for (lo, hi) in spans {
        match out.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// Whether `va` lies in one of `spans` ([`joined`]).
fn inside(spans: &[(u64, u64)], va: u64) -> bool {
    let i = spans.partition_point(|s| s.1 <= va);
    spans.get(i).is_some_and(|s| s.0 <= va)
}

/// [`super::title_memory_freed`] of every one of `ranges`, each lock taken and each table
/// walked once. How many structures and waiting requests went.
fn freed_many(ranges: &[(u64, u64)]) -> usize {
    let spans = joined(ranges);
    let Some(mgr) = manager().filter(|_| !spans.is_empty()) else { return 0 };
    if crate::pagemap::on() {
        for &(lo, hi) in &spans {
            crate::pagemap::undeclare(lo, hi - lo);
        }
    }
    let gone = |va: u64| inside(&spans, va);
    let mut removed = {
        let mut map = mgr.as_map.write().unwrap_or_else(|e| e.into_inner());
        spans.iter().map(|&(lo, hi)| map.take_range(lo, hi).len()).sum::<usize>()
    };
    mgr.hide_spans(&spans);
    // Requests waiting for a structure there go with it.
    {
        let mut q = mgr.queue.lock().unwrap_or_else(|e| e.into_inner());
        removed += q.waiting.retain(|va| !gone(va));
        q.given.retain(|va| !gone(va));
    }
    // Nor are those evicted built again.
    mgr.lru.lock().unwrap_or_else(|e| e.into_inner()).forget_spans(&spans);
    let stale = mgr.decoded_ibs.write().unwrap_or_else(|e| e.into_inner()).forget(gone);
    drop(stale);
    mgr.validated_ibs.write().unwrap_or_else(|e| e.into_inner()).retain(|&(ib_va, ..), _| !gone(ib_va));
    if removed > 0 {
        mgr.as_map_version.fetch_add(1, std::sync::atomic::Ordering::Release);
        STATS[5].fetch_add(removed as u64, Relaxed);
    }
    removed
}

impl HwRtManager {
    /// No top level names the addresses in `spans` ([`joined`]) any more: the list locked once.
    fn hide_spans(&self, spans: &[(u64, u64)]) {
        let old: Vec<_> = {
            let mut shown = self.shown.write().unwrap_or_else(|e| e.into_inner());
            spans.iter().flat_map(|&(lo, hi)| shown.take_range(lo, hi)).collect()
        };
        if !old.is_empty() {
            crate::host::retire(old);
        }
    }
}

impl BlasLru {
    /// `forget_range` of every one of `spans` ([`joined`]), the unordered lists walked once.
    fn forget_spans(&mut self, spans: &[(u64, u64)]) {
        for &(lo, hi) in spans {
            drop(self.last.take_range(lo, hi));
            drop(self.recipes.take_range(lo, hi));
            drop(self.evicted.take_range(lo, hi));
        }
        self.rebuilding.retain(|&k| !inside(spans, k));
        self.wanted.retain(|&k| !inside(spans, k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ranges of one copy joined: what lies in one of them, and only that, is gone, as
    /// when each was told alone.
    #[test]
    fn joined_ranges_name_what_each_alone_names() {
        let ranges = [(0x3000, 0x1000), (0x1000, 0x1000), (0x2000, 0x1000), (0x9000, 0x2000), (0x5000, 0), (0x9800, 0x100)];
        let spans = joined(&ranges);
        assert_eq!(spans, vec![(0x1000, 0x4000), (0x9000, 0xb000)]);
        for va in (0..0xc000u64).step_by(0x80) {
            let alone = ranges.iter().any(|&(at, len)| at <= va && va < at + len);
            assert_eq!(inside(&spans, va), alone, "{va:#x}");
        }
        assert!(joined(&[(0x1000, 0)]).is_empty());
        assert_eq!(joined(&[(u64::MAX - 0xfff, 0x2000)]), vec![(u64::MAX - 0xfff, u64::MAX)]);
    }

    /// The LRU forgets the same keys gathered as range by range.
    #[test]
    fn the_lru_forgets_the_same_keys_gathered() {
        let fill = || {
            let mut lru = BlasLru::new(0);
            for k in [0x1000u64, 0x1800, 0x2000, 0x4000, 0x8000, 0x9000] {
                lru.last.insert(k, 1);
                lru.wanted.push(k);
                lru.rebuilding.insert(k);
            }
            lru
        };
        let ranges = [(0x1000u64, 0x1000u64), (0x8000, 0x1000), (0x3000, 0x1800)];
        let mut one_by_one = fill();
        for &(at, len) in &ranges {
            one_by_one.forget_range(at, at + len);
        }
        let mut gathered = fill();
        gathered.forget_spans(&joined(&ranges));
        let keys = |lru: &BlasLru| {
            let mut w = lru.wanted.clone();
            let mut r: Vec<u64> = lru.rebuilding.iter().copied().collect();
            r.sort_unstable();
            w.sort_unstable();
            (w, r, (0..0x10000u64).step_by(0x800).filter(|k| lru.last.get(k).is_some()).collect::<Vec<_>>())
        };
        assert_eq!(keys(&gathered), keys(&one_by_one));
        assert_eq!(keys(&gathered).0, vec![0x2000, 0x9000]);
    }

    /// Inside a gathering copy the ranges are kept and handed on at the outermost one's end;
    /// with the switch off, or outside, nothing is kept.
    #[test]
    fn ranges_are_kept_until_the_outermost_copy_ends() {
        let depth = || KEPT.with(|k| (k.borrow().0, k.borrow().1.len()));
        FORCED.with(|f| f.set(Some(true)));
        freed_gathered(|| {
            unmapping(0x1000, 0x1000);
            freed_gathered(|| unmapping(0x2000, 0x1000));
            assert_eq!(depth(), (1, 2));
        });
        // (Without native RT, as in tests, the end asks no manager.)
        assert_eq!(depth(), (0, 0));
        FORCED.with(|f| f.set(Some(false)));
        freed_gathered(|| {
            unmapping(0x1000, 0x1000);
            assert_eq!(depth(), (0, 0));
        });
        FORCED.with(|f| f.set(None));
    }

    /// The switch: on unless turned off (`0`), also when the live file sets it back (`NAME=`).
    #[test]
    fn gathering_is_on_unless_turned_off() {
        assert_eq!([None, Some(""), Some("1"), Some(" 1 ")].map(READ), [1; 4]);
        assert_eq!([Some("0"), Some(" 0 ")].map(READ), [0; 2]);
    }

    #[test]
    fn the_line_says_both_ways() {
        let t = line_text(5.0, true, &[3, 2_500_000, 2, 40, 40, 1_200_000, 7]);
        assert_eq!(
            t,
            "native RT tables told of unmapped title memory, last 5.0 s (DILIH_HW_RT_FREED_GATHERED=1): 3 ranges one at a time, 2.5 ms; 2 copies gathered 40 ranges (40 pages) into one walk each, 1.2 ms, 7 structures and requests gone"
        );
    }
}
