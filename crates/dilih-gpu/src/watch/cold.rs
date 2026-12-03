//! (`DILIH_COLD_WW=<frames>`, on by default at 8 frames; `=0` turns it off) Cold write-watched memory is
//! not asked about at every submission.
//!
//! A submission's asking ([`super::ask_ahead`]) makes the kernel walk every
//! page of every range its refreshes name, and most of those pages were not
//! written for many frames: the big heaps' copies are refreshed whole, again
//! and again, for a few pages written in them. Here title memory is taken in
//! blocks of 1 MiB. A block that askings covered whole and found nothing
//! written in for `frames` frames is cold: it is left out of the askings, and
//! the journal answers for it as for memory asked about, until `frames`
//! frames after it was last asked about. Then it is asked about again; a page
//! found written makes it hot (asked at every submission) for `frames` frames
//! more.
//!
//! What changes: a write into a cold block is seen up to `frames` frames
//! late (the kernel keeps its dirty bits until it is asked; nothing is lost,
//! it comes later). Our own writes are told to the journal as before, and
//! what lands from the card, or memory the runtime gives the title anew,
//! makes its blocks hot at once.
//!
//! Cold blocks are left out only in runs of at least `DILIH_COLD_MIN_RUN`
//! (8) blocks: a short run between hot blocks is asked along with them, as
//! one kernel call costs more than walking a few MiB of clean pages.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Journal pages to a block: 1 MiB.
pub(super) const BLOCK: usize = (1 << 20) / super::PAGE;

/// The frames a block must be found clean for, and between askings of a
/// cold one; 0: off (`DILIH_COLD_WW=0`). Unset, `1` (or any value under 2) is 8 frames.
pub(super) fn frames() -> u64 {
    static FRAMES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FRAMES.get_or_init(|| match std::env::var("DILIH_COLD_WW").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(0) => 0,
        None => 8,
        Some(n) if n < 2 => 8,
        Some(n) => n,
    })
}

/// The fewest cold blocks on end that are left out (`DILIH_COLD_MIN_RUN`, 8).
fn min_run() -> usize {
    static RUN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *RUN.get_or_init(|| std::env::var("DILIH_COLD_MIN_RUN").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(8).max(1))
}

/// Of a block: the last frame a written page was found in it (from the
/// first frame it was asked about whole), the last frame it was asked about
/// whole.
#[derive(Clone, Copy)]
struct Block {
    written: u64,
    asked: u64,
}

impl Block {
    fn cold(&self, frame: u64, frames: u64) -> bool {
        frame.wrapping_sub(self.written) >= frames && frame.wrapping_sub(self.asked) < frames
    }
}

static BLOCKS: Mutex<Option<std::collections::HashMap<usize, Block>>> = Mutex::new(None);

/// Since the last frame line: page ranges left out, their pages, pages
/// asked about by the askings that were made; cold blocks found written when
/// asked again.
static TOLD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `pieces` (journal page ranges, in order of their starts) as the parts to
/// ask about (in order of their starts) and the parts left out as cold, by
/// `cold` of each block: only runs of at least `min_run` cold blocks are
/// left out.
fn split_by(pieces: &[(usize, usize)], block: usize, min_run: usize, cold: impl Fn(usize) -> bool) -> (Vec<(usize, usize)>, Vec<(usize, usize)>) {
    let (mut ask, mut out) = (Vec::new(), Vec::new());
    for &(first, last) in pieces {
        if first >= last {
            continue;
        }
        let mut at = first;
        let mut b = first / block;
        let end = (last - 1) / block;
        while b <= end {
            if !cold(b) {
                b += 1;
                continue;
            }
            let mut c = b;
            while c < end && cold(c + 1) {
                c += 1;
            }
            if c + 1 - b >= min_run {
                let (lo, hi) = ((b * block).max(first), ((c + 1) * block).min(last));
                if at < lo {
                    ask.push((at, lo));
                }
                out.push((lo, hi));
                at = hi;
            }
            b = c + 1;
        }
        if at < last {
            ask.push((at, last));
        }
    }
    ask.sort_unstable();
    (ask, out)
}

/// Page ranges joined where they overlap or meet, in order: the same pages.
pub(super) fn union(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// [`split_by`] with what is known of the blocks, at `frame`.
pub(super) fn split(pieces: &[(usize, usize)], frame: u64) -> (Vec<(usize, usize)>, Vec<(usize, usize)>) {
    let frames = frames();
    let held = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(blocks) = held.as_ref() else {
        return (pieces.to_vec(), Vec::new());
    };
    let (ask, out) = split_by(pieces, BLOCK, min_run(), |b| blocks.get(&b).is_some_and(|k| k.cold(frame, frames)));
    drop(held);
    TOLD[0].fetch_add(out.len() as u64, Relaxed);
    TOLD[1].fetch_add(out.iter().map(|r| (r.1 - r.0) as u64).sum(), Relaxed);
    (ask, out)
}

/// The kernel was asked about `asked` (journal page ranges) at `frame` and
/// found `written` (journal pages) written.
pub(super) fn noted(asked: &[(usize, usize)], written: &[(usize, u16)], frame: u64) {
    TOLD[2].fetch_add(asked.iter().map(|r| (r.1 - r.0) as u64).sum(), Relaxed);
    let frames = frames();
    let mut held = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    let blocks = held.get_or_insert_with(Default::default);
    for &(first, last) in asked {
        // Only blocks asked about whole: of any other some pages may not be
        // write-watched at all.
        for b in first.div_ceil(BLOCK)..last / BLOCK {
            let k = blocks.entry(b).or_insert(Block { written: frame, asked: frame });
            k.asked = frame;
        }
    }
    for &(page, _) in written {
        if let Some(k) = blocks.get_mut(&(page / BLOCK)) {
            // (Counted once a frame per block: was it cold until now?)
            if k.written != frame && frame.wrapping_sub(k.written) >= frames {
                TOLD[3].fetch_add(1, Relaxed);
            }
            k.written = frame;
        }
    }
}

/// Title memory `[at, at + len)` (bytes) is written by us, or given anew:
/// its blocks are hot.
pub(super) fn touched(at: usize, len: usize) {
    if frames() == 0 || len == 0 {
        return;
    }
    let frame = crate::frame::current();
    let mut held = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(blocks) = held.as_mut() else {
        return;
    };
    let (first, last) = (at / super::PAGE / BLOCK, (at.saturating_add(len) - 1) / super::PAGE / BLOCK);
    for b in first..=last {
        if let Some(k) = blocks.get_mut(&b) {
            k.written = frame;
        }
    }
}

/// [`TOLD`] for the frame line, taken (per frame), and the blocks known.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let t: Vec<f64> = TOLD.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
    let (known, cold) = {
        let held = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let frame = crate::frame::current();
        held.as_ref().map_or((0, 0), |b| (b.len(), b.values().filter(|k| k.cold(frame, self::frames())).count()))
    };
    let mb = (super::PAGE as f64) / 1048576.0;
    tracing::info!(
        "cold write-watched memory per frame (DILIH_COLD_WW={}, DILIH_COLD_MIN_RUN={}): {:.0} ranges of {:.1} MB left out, {:.1} MB \
         asked about by the submissions' askings; {:.1} cold blocks found written when asked again; {known} blocks of 1 MiB known, \
         {cold} cold now",
        self::frames(),
        min_run(),
        t[0],
        t[1] * mb,
        t[2] * mb,
        t[3],
    );
}

#[cfg(test)]
mod tests {
    use super::{split_by, union};

    #[test]
    fn union_joins_what_meets() {
        assert_eq!(union(vec![(160, 200), (0, 16), (16, 160), (300, 310), (305, 320), (400, 400)]), vec![(0, 200), (300, 320)]);
    }

    #[test]
    fn a_split_range_is_held_whole_again() {
        let (ask, out) = split_by(&[(0, 200)], 16, 8, |b| (1..=9).contains(&b));
        assert_eq!(union(ask.into_iter().chain(out).collect()), vec![(0, 200)]);
    }

    #[test]
    fn nothing_cold_asks_everything() {
        let (ask, out) = split_by(&[(0, 100), (200, 300)], 16, 8, |_| false);
        assert_eq!(ask, vec![(0, 100), (200, 300)]);
        assert!(out.is_empty());
    }

    #[test]
    fn a_long_cold_run_is_left_out() {
        // Blocks 1..=9 cold (pages 16..160).
        let (ask, out) = split_by(&[(0, 200)], 16, 8, |b| (1..=9).contains(&b));
        assert_eq!(out, vec![(16, 160)]);
        assert_eq!(ask, vec![(0, 16), (160, 200)]);
    }

    #[test]
    fn a_short_cold_run_is_bridged() {
        let (ask, out) = split_by(&[(0, 200)], 16, 8, |b| (2..=5).contains(&b));
        assert!(out.is_empty());
        assert_eq!(ask, vec![(0, 200)]);
    }

    #[test]
    fn cold_runs_are_cut_to_the_piece() {
        // The piece begins and ends inside cold blocks.
        let (ask, out) = split_by(&[(5, 150)], 16, 8, |_| true);
        assert_eq!(out, vec![(5, 150)]);
        assert!(ask.is_empty());
    }

    #[test]
    fn the_parts_asked_come_in_order() {
        // Overlapping pieces: what is asked stays sorted by start.
        let (ask, out) = split_by(&[(0, 300), (10, 20)], 16, 8, |b| (1..=10).contains(&b));
        assert_eq!(out, vec![(16, 176)]);
        assert_eq!(ask, vec![(0, 16), (10, 20), (176, 300)]);
    }

    #[test]
    fn every_page_is_asked_or_left_out() {
        let pieces = [(3, 77), (90, 401), (401, 402), (500, 1000)];
        let cold = |b: usize| b % 13 < 9;
        let (ask, out) = split_by(&pieces, 16, 3, cold);
        for &(a, b) in &pieces {
            for page in a..b {
                let n = ask.iter().chain(&out).filter(|r| r.0 <= page && page < r.1).count();
                assert_eq!(n, 1, "page {page}");
            }
        }
        // Nothing outside the pieces.
        for r in ask.iter().chain(&out) {
            assert!(pieces.iter().any(|p| p.0 <= r.0 && r.1 <= p.1));
        }
    }
}
