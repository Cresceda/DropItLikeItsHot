//! `DILIH_HEAP_HEATMAP=1` (any build; off by default): where the layer's work
//! over title memory lands, by 1 MiB of title address. Per bucket, since the
//! last line:
//!
//! - compared: bytes of host copies held against their snapshot after a
//!   submission, to find what shaders wrote (in the PC's memory), or hashed
//!   on the card for the same (copies in the card's memory);
//! - changed: bytes of the 64 KiB pieces of those that differed (on the
//!   card: the pieces fetched);
//! - fetched: bytes brought down from copies in the card's memory;
//! - written back: bytes put into title memory from what shaders wrote;
//! - taken: bytes of title memory read into host copies by refreshes (what
//!   goes up), and of those, the bytes read from write-combined memory
//!   (slow to read from the CPU);
//! - guard faults: title writes that hit a write guard (one per 64 KiB
//!   block opened).
//!
//! Every 5 s: the totals per frame; how much of the comparing went to cold
//! buckets (compared, and nothing found changed in them the whole time); the
//! hottest buckets by comparing, by what came back, by what went up and by
//! faults.
//!
//! What it costs: off, a flag read where each is counted. On, a lock and a
//! map entry per counted range (thousands a frame). Guard faults go to a
//! table without locks or allocation, since they are counted in the fault
//! handler.
//!
//! Not counted: the tiled image (`DILIH_TILED`) and copies in place
//! (`crate::inplace`), which do neither compare nor copy by range.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A bucket is 1 MiB of title address.
const SHIFT: u32 = 20;
const BUCKET: u64 = 1 << SHIFT;
/// How often the line is made.
const EVERY: Duration = Duration::from_secs(5);
/// Buckets per list on the line.
const TOP: usize = 8;

/// What is counted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Work {
    Compared = 0,
    Changed = 1,
    Fetched = 2,
    Written = 3,
    Taken = 4,
    TakenCombined = 5,
    Faults = 6,
}
const WORKS: usize = 7;

type Counts = [u64; WORKS];

/// `DILIH_HEAP_HEATMAP=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_HEAP_HEATMAP").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "heap heatmap on (DILIH_HEAP_HEATMAP=1): compares, read-backs and uploads over title memory by 1 MiB bucket, every {} s",
                EVERY.as_secs()
            );
        }
        on
    })
}

static MAP: Mutex<Option<Map>> = Mutex::new(None);
static FAULTS: FaultTable = FaultTable::new();

/// `[at, at + len)` of title memory had `work` done on it.
pub(crate) fn add(work: Work, at: usize, len: usize) {
    if len == 0 || !on() {
        return;
    }
    let mut map = MAP.lock().unwrap_or_else(|e| e.into_inner());
    map.get_or_insert_with(Map::default)
        .add(work, at as u64, len as u64);
}

/// `[at, at + len)` of title memory was read into a host copy; `combined`:
/// the memory is write-combined.
pub(crate) fn taken(at: usize, len: usize, combined: bool) {
    if len == 0 || !on() {
        return;
    }
    let mut map = MAP.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(Map::default);
    map.add(Work::Taken, at as u64, len as u64);
    if combined {
        map.add(Work::TakenCombined, at as u64, len as u64);
    }
}

/// A title write at `at` hit a guard and opened it. In the fault handler:
/// takes no lock and allocates nothing.
pub(crate) fn fault(at: usize) {
    if on() {
        FAULTS.note(at as u64 >> SHIFT);
    }
}

/// Counts by bucket.
#[derive(Default)]
struct Map {
    buckets: HashMap<u64, Counts>,
}

impl Map {
    /// `len` bytes from `at`, each bucket its share.
    fn add(&mut self, work: Work, at: u64, len: u64) {
        let end = at.saturating_add(len);
        let mut a = at;
        while a < end {
            let b = (a | (BUCKET - 1)).saturating_add(1).min(end);
            self.buckets.entry(a >> SHIFT).or_default()[work as usize] += b - a;
            a = b;
        }
    }

    fn count(&mut self, work: Work, bucket: u64, n: u64) {
        self.buckets.entry(bucket).or_default()[work as usize] += n;
    }

    fn summary(&self) -> Summary {
        let mut s = Summary {
            buckets: self.buckets.len(),
            ..Summary::default()
        };
        for v in self.buckets.values() {
            for (total, n) in s.totals.iter_mut().zip(v) {
                *total += n;
            }
            if v[Work::Compared as usize] > 0 {
                s.compared_buckets += 1;
                if v[Work::Changed as usize] == 0 {
                    s.cold_buckets += 1;
                    s.cold_compared += v[Work::Compared as usize];
                }
            }
        }
        s
    }

    /// The `n` buckets with the most of `by` (those with none left out),
    /// the most first; the lower address first among equals.
    fn top(&self, by: impl Fn(&Counts) -> u64, n: usize) -> Vec<(u64, Counts)> {
        let mut all: Vec<(u64, Counts)> = self
            .buckets
            .iter()
            .filter(|&(_, v)| by(v) > 0)
            .map(|(&b, &v)| (b, v))
            .collect();
        all.sort_by(|a, b| by(&b.1).cmp(&by(&a.1)).then(a.0.cmp(&b.0)));
        all.truncate(n);
        all
    }
}

#[derive(Default, Debug, PartialEq)]
struct Summary {
    totals: Counts,
    buckets: usize,
    /// Buckets compared at all; of them, those where nothing was found
    /// changed, and the bytes compared in those.
    compared_buckets: usize,
    cold_buckets: usize,
    cold_compared: u64,
}

const SLOTS: usize = 4096;
/// Probes before a fault is given up as lost (the table full).
const PROBES: usize = 32;

/// Faults by bucket without locks: open addressing over atomic words. A
/// slot's key (bucket + 1; 0 empty) is never let go, so a bucket keeps its
/// slot (4,096 buckets: 4 GiB of faulting memory).
struct FaultTable {
    keys: [AtomicU64; SLOTS],
    counts: [AtomicU64; SLOTS],
    lost: AtomicU64,
}

impl FaultTable {
    const fn new() -> Self {
        FaultTable {
            keys: [const { AtomicU64::new(0) }; SLOTS],
            counts: [const { AtomicU64::new(0) }; SLOTS],
            lost: AtomicU64::new(0),
        }
    }

    fn note(&self, bucket: u64) {
        let key = bucket.wrapping_add(1).max(1);
        let mut i = (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize % SLOTS;
        for _ in 0..PROBES {
            let k = self.keys[i].load(Relaxed);
            let mine = k == key
                || (k == 0
                    && match self.keys[i].compare_exchange(0, key, Relaxed, Relaxed) {
                        Ok(_) => true,
                        Err(now) => now == key,
                    });
            if mine {
                self.counts[i].fetch_add(1, Relaxed);
                return;
            }
            i = (i + 1) % SLOTS;
        }
        self.lost.fetch_add(1, Relaxed);
    }

    /// The counts since the last drain, by bucket; and the faults lost.
    fn drain(&self, mut each: impl FnMut(u64, u64)) -> u64 {
        for (key, count) in self.keys.iter().zip(&self.counts) {
            let n = count.swap(0, Relaxed);
            let k = key.load(Relaxed);
            if n > 0 && k > 0 {
                each(k - 1, n);
            }
        }
        self.lost.swap(0, Relaxed)
    }
}

/// Since the last line: when it was, frames, and the submitting thread's
/// busy milliseconds summed.
static WINDOW: Mutex<(Option<Instant>, f64, f64)> = Mutex::new((None, 0.0, 0.0));

/// For the frame lines (every second; `frames` since the last call,
/// `submit_ms` the submitting thread's preparing per frame over them):
/// every [`EVERY`], the heatmap.
pub(crate) fn line(frames: f64, submit_ms: f64) {
    if !on() {
        return;
    }
    let (frames, submit_ms, secs) = {
        let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let since = *w.0.get_or_insert_with(Instant::now);
        w.1 += frames;
        w.2 += submit_ms * frames;
        if since.elapsed() < EVERY {
            return;
        }
        let (frames, busy) = (std::mem::take(&mut w.1).max(1.0), std::mem::take(&mut w.2));
        w.0 = Some(Instant::now());
        (frames, busy / frames, since.elapsed().as_secs_f64())
    };
    let mut map = MAP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let lost = FAULTS.drain(|bucket, n| map.count(Work::Faults, bucket, n));
    let s = map.summary();
    let t = &s.totals;
    let pages = |b: u64| b as f64 / 4096.0 / frames;
    let mb = |b: u64| b as f64 / 1e6 / frames;
    tracing::info!(
        "heap heatmap per frame (DILIH_HEAP_HEATMAP, 1 MiB buckets, {secs:.1} s, {frames:.0} frames): compared {:.0} pages of 4 KiB, \
         in pieces found changed {:.0}, fetched from the card {:.2} MB, written back into title memory {:.2} MB, taken into copies \
         {:.2} MB (from write-combined memory {:.2} MB), guard faults {:.1} ({} lost); {} buckets touched; cold buckets (compared, \
         nothing found changed in {secs:.0} s) {} of {} compared, holding {:.0} compared pages ({:.0} % of the comparing); \
         the submitting thread preparing {submit_ms:.2} ms",
        pages(t[Work::Compared as usize]),
        pages(t[Work::Changed as usize]),
        mb(t[Work::Fetched as usize]),
        mb(t[Work::Written as usize]),
        mb(t[Work::Taken as usize]),
        mb(t[Work::TakenCombined as usize]),
        t[Work::Faults as usize] as f64 / frames,
        lost,
        s.buckets,
        s.cold_buckets,
        s.compared_buckets,
        pages(s.cold_compared),
        100.0 * s.cold_compared as f64 / t[Work::Compared as usize].max(1) as f64,
    );
    let lists: [(&str, fn(&Counts) -> u64); 4] = [
        ("compared", |v| v[Work::Compared as usize]),
        ("read back (fetched + written back)", |v| {
            v[Work::Fetched as usize] + v[Work::Written as usize]
        }),
        ("taken", |v| v[Work::Taken as usize]),
        ("guard faults", |v| v[Work::Faults as usize]),
    ];
    for (what, by) in lists {
        for (bucket, v) in map.top(by, TOP) {
            tracing::info!("  heap bucket by {what}: {}", row(bucket, &v, frames));
        }
    }
}

/// A bucket on the line, per frame.
fn row(bucket: u64, v: &Counts, frames: f64) -> String {
    let kb = |w: Work| v[w as usize] as f64 / 1024.0 / frames;
    let pages = |w: Work| v[w as usize] as f64 / 4096.0 / frames;
    format!(
        "{:#x} +1 MiB: compared {:.1} pages, changed {:.1}{}, fetched {:.1} KB, written back {:.1} KB, taken {:.1} KB \
         (write-combined {:.1}), guard faults {:.1}",
        bucket << SHIFT,
        pages(Work::Compared),
        pages(Work::Changed),
        if v[Work::Compared as usize] > 0 && v[Work::Changed as usize] == 0 {
            " (cold)"
        } else {
            ""
        },
        kb(Work::Fetched),
        kb(Work::Written),
        kb(Work::Taken),
        kb(Work::TakenCombined),
        v[Work::Faults as usize] as f64 / frames,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_shared_out_over_the_buckets_it_crosses() {
        let mut m = Map::default();
        m.add(Work::Compared, 0x10_0000 - 0x1000, 0x3000);
        assert_eq!(m.buckets[&0][Work::Compared as usize], 0x1000);
        assert_eq!(m.buckets[&1][Work::Compared as usize], 0x2000);
        m.add(Work::Taken, 0x30_0000, 3 << 20);
        for b in 3..6 {
            assert_eq!(m.buckets[&b][Work::Taken as usize], 1 << 20);
        }
        assert!(!m.buckets.contains_key(&6));
        // Nothing for nothing, and the top of the address space stays put.
        m.add(Work::Written, 0x50_0000, 0);
        assert!(!m.buckets.contains_key(&5) || m.buckets[&5][Work::Written as usize] == 0);
        m.add(Work::Written, u64::MAX - 10, 100);
        assert_eq!(m.buckets[&(u64::MAX >> SHIFT)][Work::Written as usize], 10);
    }

    #[test]
    fn cold_buckets_are_compared_and_never_changed() {
        let mut m = Map::default();
        m.add(Work::Compared, 0, 3 << 20);
        m.add(Work::Changed, 1 << 20, 0x1_0000);
        m.add(Work::Taken, 9 << 20, 100);
        let s = m.summary();
        assert_eq!(s.buckets, 4);
        assert_eq!(s.compared_buckets, 3);
        assert_eq!(s.cold_buckets, 2);
        assert_eq!(s.cold_compared, 2 << 20);
        assert_eq!(s.totals[Work::Compared as usize], 3 << 20);
        assert_eq!(s.totals[Work::Changed as usize], 0x1_0000);
        assert_eq!(s.totals[Work::Taken as usize], 100);
    }

    #[test]
    fn the_top_buckets_are_the_busiest_and_only_those_with_any() {
        let mut m = Map::default();
        m.add(Work::Written, 5 << 20, 10);
        m.add(Work::Fetched, 2 << 20, 30);
        m.add(Work::Written, 7 << 20, 30);
        m.add(Work::Compared, 1 << 20, 1000);
        let top = m.top(|v| v[Work::Fetched as usize] + v[Work::Written as usize], 2);
        assert_eq!(top.iter().map(|t| t.0).collect::<Vec<_>>(), vec![2, 7]);
        let all = m.top(
            |v| v[Work::Fetched as usize] + v[Work::Written as usize],
            10,
        );
        assert_eq!(all.iter().map(|t| t.0).collect::<Vec<_>>(), vec![2, 7, 5]);
    }

    #[test]
    fn faults_are_counted_by_bucket_without_locks() {
        let t = Box::new(FaultTable::new());
        for _ in 0..3 {
            t.note(5);
        }
        t.note(0);
        t.note(u64::MAX >> SHIFT);
        let mut got = Vec::new();
        assert_eq!(t.drain(|b, n| got.push((b, n))), 0);
        got.sort_unstable();
        assert_eq!(got, vec![(0, 1), (5, 3), (u64::MAX >> SHIFT, 1)]);
        // Drained: nothing more until the next fault; the slot stays the bucket's.
        let mut again = Vec::new();
        t.drain(|b, n| again.push((b, n)));
        assert!(again.is_empty());
        t.note(5);
        t.drain(|b, n| again.push((b, n)));
        assert_eq!(again, vec![(5, 1)]);
    }

    #[test]
    fn a_full_table_loses_faults_and_says_so() {
        let t = Box::new(FaultTable::new());
        for b in 0..(SLOTS as u64 + 50) {
            t.note(b);
        }
        let mut seen = 0;
        let lost = t.drain(|_, n| seen += n);
        assert_eq!(seen + lost, SLOTS as u64 + 50);
        assert!(lost >= 50);
    }
}
