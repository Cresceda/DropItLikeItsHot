//! (Plan step 1) `DILIH_ASK_CUT=1` (default off; acts only with a rule that
//! answers pages without the write watch: `DILIH_KNOWN_WRITES=1` or
//! `DILIH_GPU_ONLY=1`, which `-Hooks` turns on): the submission's one
//! write-watch asking (`watch::ask_once`) leaves out what those rules answer.
//!
//! Until now the rules answered at each refresh, but the submission's asking
//! had already asked the kernel about every range the submission refreshes:
//! the kernel walked (and reset) those pages anyway, and the rules saved only
//! the journal lookups after it. Here, before the asking:
//! - a range wholly under `DILIH_GPU_ONLY=1` (`pagekinds::exempt`) is left
//!   out whole: its refreshes answer from the journal whatever the asking
//!   did (`watch::writes`), and a sub-range of it is under the rule too;
//! - under `DILIH_KNOWN_WRITES=1`, runs of 1 MiB blocks whose every page the
//!   ledger would spare for a copy that took it a while ago
//!   (`knownwrites::ask_free`) are cut out, when the run is at least as
//!   long as the gap over which `watch::ask_ahead` joins ranges (a shorter
//!   hole is walked anyway, as one call).
//!
//! NOT safe by construction, so off by default: a page cut out here is not
//! asked about by the refresh that spares it either, so a write by a writer
//! the rules do not know is not seen until the block is asked again. Every
//! block is let through in one frame of `DILIH_ASK_CUT_SWEEP` (default 8), so
//! the copy can be that many frames old (longer if no submission refreshes the
//! block in its frame). The write is not lost: the kernel keeps the dirty bit
//! until it is asked, and the find is then taken and the page demoted
//! (`knownwrites::watch_wins`). A page left out that a refresh does not spare
//! is asked about by that refresh (`watch::writes`).
//! With the cut off, `DILIH_KNOWN_WRITES=1` spares only pages the standing
//! asking holds and found clean.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const PAGE: usize = crate::watch::PAGE;
/// The unit cut: 1 MiB of title addresses.
const BLOCK: usize = 1 << 20;

/// Whether the cut may act (`DILIH_ASK_CUT=1`; else every range is asked, as before).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_ASK_CUT").is_ok_and(|v| v.trim() == "1"))
}

/// Frames between the askings of a block left out (`DILIH_ASK_CUT_SWEEP`,
/// default 8; 1 asks every block every frame: no cut).
fn sweep() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("DILIH_ASK_CUT_SWEEP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).max(1))
}

/// Whether block `block` is asked in frame `frame` whatever the rules say:
/// each block once every `every` frames, the blocks spread over them.
pub(crate) fn swept(block: usize, frame: u64, every: u64) -> bool {
    (block as u64).wrapping_add(frame).is_multiple_of(every.max(1))
}

/// `ranges` (byte ranges) with holes cut: runs of at least `min_blocks`
/// whole blocks of `block` bytes inside a range that `free` calls free.
/// Ranges keep their own ends; empty pieces are dropped. Also the bytes cut.
pub(crate) fn cut_ranges(
    ranges: &[(usize, usize)],
    block: usize,
    min_blocks: usize,
    mut free: impl FnMut(usize) -> bool,
) -> (Vec<(usize, usize)>, u64) {
    let min_blocks = min_blocks.max(1);
    let mut out = Vec::with_capacity(ranges.len());
    let mut cut = 0u64;
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        let first = start.div_ceil(block);
        // (Each block's verdict asked once.)
        let free: Vec<bool> = (first..(end / block).max(first)).map(&mut free).collect();
        let mut at = start;
        let mut k = 0;
        while k < free.len() {
            if !free[k] {
                k += 1;
                continue;
            }
            let run = k;
            while k < free.len() && free[k] {
                k += 1;
            }
            if k - run >= min_blocks {
                let (hole_a, hole_b) = ((first + run) * block, (first + k) * block);
                if hole_a > at {
                    out.push((at, hole_a));
                }
                cut += (hole_b - hole_a) as u64;
                at = hole_b;
            }
        }
        if at < end {
            out.push((at, end));
        }
    }
    (out, cut)
}

/// Verdicts of this frame: a block free for the ledger, a range wholly under
/// GPU_ONLY.
struct Cache {
    frame: u64,
    blocks: HashMap<usize, bool>,
    exempt: HashMap<(usize, usize), bool>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// Since the line: askings looked at, bytes offered, bytes left out under
/// GPU_ONLY, bytes cut for the ledger, bytes kept for the sweep, ns spent.
static N: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// (`watch::ask_once`, `watch::ask_more`) What of `ranges` the submission's
/// asking is to ask about; `None`: all of it (the cut is off, or no rule
/// acts).
pub(crate) fn apply(ranges: &[(usize, usize)]) -> Option<Vec<(usize, usize)>> {
    if !on() || ranges.is_empty() {
        return None;
    }
    let gpu_only = crate::pagekinds::gpu_only_mode() == 1;
    let ledger = crate::knownwrites::filter_acting();
    if !gpu_only && !ledger {
        return None;
    }
    let began = std::time::Instant::now();
    let frame = crate::frame::current();
    let every = sweep();
    let mut held = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = held.get_or_insert_with(|| Cache { frame, blocks: HashMap::new(), exempt: HashMap::new() });
    if cache.frame != frame {
        cache.frame = frame;
        cache.blocks.clear();
        cache.exempt.clear();
    }
    let offered: u64 = ranges.iter().map(|r| r.1.saturating_sub(r.0) as u64).sum();
    let (mut dropped, mut kept) = (0u64, 0u64);
    let mut left: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        if gpu_only {
            let exempt = *cache.exempt.entry((start, end)).or_insert_with(|| crate::pagekinds::exempt(start, end));
            if exempt {
                if swept(start / BLOCK, frame, every) {
                    kept += (end - start) as u64;
                } else {
                    dropped += (end - start) as u64;
                    continue;
                }
            }
        }
        left.push((start, end));
    }
    let mut cut = 0;
    if ledger {
        // A hole shorter than the joining gap is walked anyway (one call).
        let min_blocks = (crate::watch::join_gap() * PAGE).div_ceil(BLOCK).max(1);
        let blocks = &mut cache.blocks;
        let mut sweep_kept = 0u64;
        let (pieces, c) = cut_ranges(&left, BLOCK, min_blocks, |b| {
            let free = *blocks.entry(b).or_insert_with(|| crate::knownwrites::ask_free(b * BLOCK / PAGE, (b + 1) * BLOCK / PAGE));
            if free && swept(b, frame, every) {
                sweep_kept += BLOCK as u64;
                return false;
            }
            free
        });
        kept += sweep_kept;
        left = pieces;
        cut = c;
    }
    drop(held);
    N[0].fetch_add(1, Relaxed);
    N[1].fetch_add(offered, Relaxed);
    N[2].fetch_add(dropped, Relaxed);
    N[3].fetch_add(cut, Relaxed);
    N[4].fetch_add(kept, Relaxed);
    N[5].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    maybe_line();
    (dropped != 0 || cut != 0).then_some(left)
}

/// Every 5 s, while it acts: what was left out of the askings.
fn maybe_line() {
    static LAST: Mutex<Option<(std::time::Instant, u64)>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let frame = crate::frame::current();
    let frames = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let (at, f) = *last.get_or_insert((now, frame));
        if now.duration_since(at).as_secs() < 5 {
            return;
        }
        *last = Some((now, frame));
        frame.saturating_sub(f).max(1) as f64
    };
    let n: Vec<u64> = N.iter().map(|v| v.swap(0, Relaxed)).collect();
    let mb = |v: u64| v as f64 / 1048576.0 / frames;
    tracing::info!(
        "write-watch ask cut (DILIH_ASK_CUT) per frame: {:.1} askings looked at, {:.0} MB offered; left out under DILIH_GPU_ONLY=1 {:.0} MB, \
         cut for DILIH_KNOWN_WRITES=1 {:.0} MB; asked anyway for the sweep (every block once in {} frames, DILIH_ASK_CUT_SWEEP) {:.0} MB; \
         the cut's own cost {:.3} ms; since the start: pages the write watch reported that the ledger would have spared (taken, demoted) {}",
        n[0] as f64 / frames,
        mb(n[1]),
        mb(n[2]),
        mb(n[3]),
        sweep(),
        mb(n[4]),
        n[5] as f64 / 1e6 / frames,
        crate::knownwrites::overruled_total(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: usize = 16;

    /// Runs of free blocks at least `min` long are cut; shorter ones and
    /// blocks only partly in a range stay; ranges keep their own ends.
    #[test]
    fn long_free_runs_are_cut_short_ones_stay() {
        // Range of blocks 0..10 plus a ragged start and end.
        let ranges = [(3, 10 * B + 5)];
        let free = |b: usize| (2..6).contains(&b) || b == 8;
        let (out, cut) = cut_ranges(&ranges, B, 3, free);
        assert_eq!(out, vec![(3, 2 * B), (6 * B, 10 * B + 5)]);
        assert_eq!(cut, 4 * B as u64);
    }

    /// A range wholly free is left out; nothing free leaves ranges as they
    /// were; empty ranges are dropped.
    #[test]
    fn all_or_nothing() {
        let ranges = [(0, 4 * B), (8 * B, 12 * B), (5, 5)];
        let (out, cut) = cut_ranges(&ranges, B, 1, |b| b < 4);
        assert_eq!(out, vec![(8 * B, 12 * B)]);
        assert_eq!(cut, 4 * B as u64);
        let (out, cut) = cut_ranges(&ranges, B, 1, |_| false);
        assert_eq!(out, vec![(0, 4 * B), (8 * B, 12 * B)]);
        assert_eq!(cut, 0);
    }

    /// A range shorter than a block, or holding no whole block, is never cut.
    #[test]
    fn no_whole_block_no_cut() {
        let ranges = [(B + 1, 2 * B + 3), (3 * B + 2, 3 * B + 9)];
        let (out, cut) = cut_ranges(&ranges, B, 1, |_| true);
        assert_eq!(out, ranges.to_vec());
        assert_eq!(cut, 0);
    }

    /// Two holes in one range; the pieces between them stay in order.
    #[test]
    fn two_holes() {
        let ranges = [(0, 20 * B)];
        let free = |b: usize| (2..5).contains(&b) || (10..14).contains(&b);
        let (out, cut) = cut_ranges(&ranges, B, 2, free);
        assert_eq!(out, vec![(0, 2 * B), (5 * B, 10 * B), (14 * B, 20 * B)]);
        assert_eq!(cut, 7 * B as u64);
    }

    /// Every block is swept once in `every` frames, and in one frame a
    /// share of `1 / every` of consecutive blocks is.
    #[test]
    fn every_block_is_swept_in_turn() {
        for block in 0..32 {
            let hits = (0..8).filter(|&f| swept(block, f, 8)).count();
            assert_eq!(hits, 1, "block {block}");
        }
        assert_eq!((0..64).filter(|&b| swept(b, 3, 8)).count(), 8);
        assert!((0..5).all(|f| swept(7, f, 1)));
    }
}
