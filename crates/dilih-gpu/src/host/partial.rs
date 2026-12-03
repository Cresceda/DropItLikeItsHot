//! (`DILIH_LAZY_COMPARE`, on by default; `=0` turns it off) Big copies in the card's memory
//! compared in part after each submission.
//!
//! The compare after a submission hashes every 64 KiB piece of every range
//! its shaders were declared to write. Passes that declare a whole big buffer
//! written (the skinning passes declare the 174 MB ring of constants) have
//! every piece of it read on the card after every submission: gigabytes a
//! frame, to find a few megabytes written. With this switch, of a copy of at
//! least `DILIH_LAZY_COMPARE_MB` (64 unless given), a submission's compare
//! takes only:
//! - warm pieces: found written within their last `DILIH_LAZY_COMPARE_HOT`
//!   compares (64 unless given);
//! - owed pieces: left out of a compare, then sent up over before one took
//!   them. Their hashes are not made again at the send (that would hide what
//!   shaders wrote there before it), so they are compared in this
//!   submission;
//! - the sweep: the next `DILIH_LAZY_COMPARE_SWEEP` pieces left out (128
//!   unless given), in turn, so a piece written for the first time, or again
//!   after it went cold, is found within one round of the copy.
//!
//! A piece left out keeps its hash, so what shaders wrote there is found by
//! whichever compare takes it next. These compares store the hashes they
//! make: a piece sent up and not written is not found again and again. What
//! is found is fetched and merged as before (only bytes that differ from the
//! CPU's side go into title memory).
//!
//! The price: a write to a cold piece reaches title memory up to a round of
//! the sweep late; and shader bytes in a page the CPU sends up before the
//! piece is compared are lost under the send.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::shadow::{CardSpan, Shadow};

/// The least size (bytes) of a copy compared in part; `None` when the switch
/// is off (`DILIH_LAZY_COMPARE=0`; `DILIH_LAZY_COMPARE_MB`).
pub(super) fn least() -> Option<u64> {
    static LEAST: OnceLock<Option<u64>> = OnceLock::new();
    *LEAST.get_or_init(|| {
        if std::env::var_os("DILIH_LAZY_COMPARE").is_some_and(|v| v == "0") {
            return None;
        }
        let mb = number("DILIH_LAZY_COMPARE_MB", 64).max(1);
        tracing::info!(
            "copies in the card's memory of {mb} MB and more are compared in part: pieces written within their last {} \
             compares, pieces sent up over since they were left out, and {} more a submission in turn (DILIH_LAZY_COMPARE)",
            warm_for(),
            sweep_len()
        );
        Some(mb << 20)
    })
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// Compares a piece stays warm after it was last found written.
fn warm_for() -> u8 {
    static N: OnceLock<u8> = OnceLock::new();
    *N.get_or_init(|| number("DILIH_LAZY_COMPARE_HOT", 64).clamp(1, 255) as u8)
}

/// Pieces left out that each submission's compare takes in turn.
fn sweep_len() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| number("DILIH_LAZY_COMPARE_SWEEP", 128) as usize)
}

/// Whether `shadow` is compared in part.
pub(super) fn takes(shadow: &Shadow) -> bool {
    least().is_some_and(|least| shadow.span().1 >= least)
}

/// Since the last frame line: pieces compared as warm, as owed, by the
/// sweep; pieces left out; pieces found written.
static TALLY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const WARM: usize = 0;
const OWED: usize = 1;
const SWEPT: usize = 2;
const LEFT: usize = 3;
const FOUND: usize = 4;

/// What one copy's pieces are to the compare.
#[derive(Default)]
struct Pieces {
    /// Compares left while the piece counts as warm (0: cold).
    warm: Vec<u8>,
    /// Left out of a compare since its last one.
    behind: Vec<bool>,
    /// Behind, and bytes were sent up over it since.
    owed: Vec<bool>,
    /// Where the sweep goes on.
    next: usize,
}

impl Pieces {
    fn fit(&mut self, n: usize) {
        if self.warm.len() < n {
            self.warm.resize(n, 0);
            self.behind.resize(n, false);
            self.owed.resize(n, false);
        }
    }

    /// Of pieces `first..first + count`, which a submission's shaders may
    /// have written: the runs `[lo, hi)` (by place among them) to compare
    /// now. The others are behind from here on. Also how many were taken and
    /// left out.
    fn choose(&mut self, first: u32, count: u32) -> (Vec<(u32, u32)>, u64, u64) {
        let mut out: Vec<(u32, u32)> = Vec::new();
        let (mut taken, mut left) = (0, 0);
        for i in 0..count {
            let p = (first + i) as usize;
            // (A piece we know nothing of is compared.)
            let now = p >= self.warm.len() || self.warm[p] > 0 || self.owed[p];
            if now {
                if p < self.warm.len() {
                    self.behind[p] = false;
                    self.owed[p] = false;
                }
                taken += 1;
                match out.last_mut() {
                    Some(run) if run.1 == i => run.1 = i + 1,
                    _ => out.push((i, i + 1)),
                }
            } else {
                self.behind[p] = true;
                left += 1;
            }
        }
        (out, taken, left)
    }

    /// Pieces just sent up: those whose hash may be made again, sorted, each
    /// once. The ones behind keep theirs and are owed a compare.
    fn sent(&mut self, pieces: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let mut out = Vec::new();
        for piece in pieces {
            let p = piece as usize;
            if p < self.behind.len() && self.behind[p] {
                self.owed[p] = true;
            } else {
                out.push(piece);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The pieces to compare besides the declared ones: every owed piece,
    /// and the next `sweep` behind, sorted, each once. Also how many of each.
    fn catch_up(&mut self, sweep: usize) -> (Vec<u32>, u64, u64) {
        let n = self.behind.len();
        let mut out = Vec::new();
        for p in 0..n {
            if self.owed[p] {
                self.owed[p] = false;
                self.behind[p] = false;
                out.push(p as u32);
            }
        }
        let owed = out.len() as u64;
        let (mut swept, mut looked) = (0, 0);
        while swept < sweep && looked < n {
            let p = self.next % n;
            self.next = (p + 1) % n;
            looked += 1;
            if self.behind[p] {
                self.behind[p] = false;
                out.push(p as u32);
                swept += 1;
            }
        }
        out.sort_unstable();
        out.dedup();
        (out, owed, swept as u64)
    }

    /// The compare of pieces `first..first + count` ran: `written(i)` says
    /// whether the one at place `i` was found written. How many were.
    fn seen(&mut self, first: u32, count: u32, life: u8, written: impl Fn(u32) -> bool) -> u64 {
        let mut found = 0;
        for i in 0..count {
            let Some(warm) = self.warm.get_mut((first + i) as usize) else {
                continue;
            };
            if written(i) {
                *warm = life;
                found += 1;
            } else {
                *warm = warm.saturating_sub(1);
            }
        }
        found
    }

    fn warm_now(&self) -> usize {
        self.warm.iter().filter(|&&w| w > 0).count()
    }
}

/// Runs of consecutive pieces in sorted, unique `pieces`: (first, last).
fn runs(pieces: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &p in pieces {
        match out.last_mut() {
            Some(run) if run.1 + 1 == p => run.1 = p,
            _ => out.push((p, p)),
        }
    }
    out
}

/// The copies' pieces, by copy number.
static COPIES: Mutex<Option<HashMap<u64, Pieces>>> = Mutex::new(None);

fn with<R>(shadow: &Shadow, f: impl FnOnce(&mut Pieces) -> R) -> R {
    let n = shadow.card_pieces() as usize;
    let mut copies = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let pieces = copies.get_or_insert_with(HashMap::new).entry(shadow.id()).or_default();
    pieces.fit(n);
    f(pieces)
}

/// Spans of the copy for sorted, unique `pieces`, whole pieces each.
fn spans(shadow: &Shadow, pieces: &[u32]) -> Vec<CardSpan> {
    runs(pieces)
        .into_iter()
        .filter_map(|(a, b)| {
            let (lo, hi) = (shadow.card_piece_bounds(a).0, shadow.card_piece_bounds(b).1);
            (lo < hi).then(|| shadow.card_run(lo, hi))
        })
        .collect()
}

/// The hash passes after a send: `runs` without the pieces behind (they
/// keep their hashes, and are compared in this submission).
pub(super) fn after_send(shadow: &Shadow, runs: Vec<CardSpan>) -> Vec<CardSpan> {
    let kept = with(shadow, |pieces| pieces.sent(runs.iter().flat_map(|r| r.first..r.first + r.pieces)));
    spans(shadow, &kept)
}

/// Of a declared `span` of the copy: the pieces to compare now, whole (not
/// cut to the span), as spans. The rest is left behind.
///
/// Whole, because these compares store the hashes they make: when two
/// declared ranges share a piece, the first compare's store makes the second
/// find nothing, so the first must fetch all of the piece.
pub(super) fn choose(shadow: &Shadow, span: &CardSpan) -> Vec<CardSpan> {
    let (chosen, taken, left) = with(shadow, |pieces| pieces.choose(span.first, span.pieces));
    TALLY[WARM].fetch_add(taken, Ordering::Relaxed);
    TALLY[LEFT].fetch_add(left, Ordering::Relaxed);
    chosen
        .into_iter()
        .filter_map(|(i0, i1)| {
            let (lo, hi) = (shadow.card_piece_bounds(span.first + i0).0, shadow.card_piece_bounds(span.first + i1 - 1).1);
            (lo < hi).then(|| shadow.card_run(lo, hi))
        })
        .collect()
}

/// After the declared spans: the owed pieces and the sweep's next ones, as
/// spans to compare now.
pub(super) fn catch_up(shadow: &Shadow) -> Vec<CardSpan> {
    let (pieces, owed, swept) = with(shadow, |pieces| pieces.catch_up(sweep_len()));
    TALLY[OWED].fetch_add(owed, Ordering::Relaxed);
    TALLY[SWEPT].fetch_add(swept, Ordering::Relaxed);
    spans(shadow, &pieces)
}

/// The compare of `span` ran: `written(i)` says whether its piece at place
/// `i` was found written.
pub(super) fn seen(shadow: &Shadow, span: &CardSpan, written: impl Fn(u32) -> bool) {
    let found = with(shadow, |pieces| pieces.seen(span.first, span.pieces, warm_for(), written));
    TALLY[FOUND].fetch_add(found, Ordering::Relaxed);
}

/// For the frame line of our passes: per frame, pieces compared as warm,
/// owed, swept; left out; found written; and warm now (all copies).
pub(super) fn tally(frames: f64) -> Option<[f64; 6]> {
    least()?;
    let [warm, owed, swept, left, found] = std::array::from_fn(|i| TALLY[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let warm_now = COPIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(0, |c| c.values().map(Pieces::warm_now).sum::<usize>());
    Some([warm, owed, swept, left, found, warm_now as f64])
}

#[cfg(test)]
mod tests {
    use super::{Pieces, runs};

    fn pieces(n: usize) -> Pieces {
        let mut p = Pieces::default();
        p.fit(n);
        p
    }

    /// A cold copy: nothing is compared at once, everything is left behind,
    /// and the sweep then takes every piece within one round.
    #[test]
    fn cold_pieces_wait_for_the_sweep_and_all_get_their_turn() {
        let mut p = pieces(10);
        let (chosen, taken, left) = p.choose(0, 10);
        assert!(chosen.is_empty());
        assert_eq!((taken, left), (0, 10));
        let mut seen = Vec::new();
        for _ in 0..4 {
            let (got, owed, _) = p.catch_up(3);
            assert_eq!(owed, 0);
            seen.extend(got);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..10).collect::<Vec<u32>>());
        // Nothing behind any more: the sweep has nothing to take.
        assert!(p.catch_up(3).0.is_empty());
    }

    /// A piece found written is compared at every submission while warm,
    /// and goes cold after that many compares that found nothing.
    #[test]
    fn written_pieces_stay_warm_for_their_life() {
        let mut p = pieces(8);
        let _ = p.choose(0, 8);
        let _ = p.catch_up(8);
        assert_eq!(p.seen(0, 8, 2, |i| i == 5), 1);
        assert_eq!(p.choose(0, 8).0, vec![(5, 6)]);
        p.seen(5, 1, 2, |_| false);
        assert_eq!(p.choose(0, 8).0, vec![(5, 6)]);
        p.seen(5, 1, 2, |_| false);
        assert!(p.choose(0, 8).0.is_empty());
    }

    /// A piece behind that is sent up over keeps its hash and is owed a
    /// compare; one compared since is hashed again as usual.
    #[test]
    fn pieces_behind_are_not_hashed_at_a_send_but_compared() {
        let mut p = pieces(6);
        let _ = p.choose(0, 3); // 0, 1, 2 behind
        assert_eq!(p.sent([1, 2, 3, 4, 3]), vec![3, 4]);
        let (got, owed, swept) = p.catch_up(0);
        assert_eq!((got, owed, swept), (vec![1, 2], 2, 0));
        // Owed ones go out with the next declared compare instead, if there is one.
        let _ = p.choose(0, 1);
        assert_eq!(p.sent([0]), Vec::<u32>::new());
        assert_eq!(p.choose(0, 2).0, vec![(0, 1)]);
        assert!(p.catch_up(0).0.is_empty());
    }

    /// Runs relative to the span's first piece, joined where they touch.
    #[test]
    fn chosen_runs_are_relative_and_joined() {
        let mut p = pieces(20);
        p.warm[11] = 1;
        p.warm[12] = 1;
        p.warm[15] = 1;
        p.owed[16] = true;
        let (chosen, taken, left) = p.choose(10, 8);
        assert_eq!(chosen, vec![(1, 3), (5, 7)]);
        assert_eq!((taken, left), (4, 4));
        // Pieces past what is known are compared.
        assert_eq!(p.choose(18, 4).0, vec![(2, 4)]);
    }

    #[test]
    fn runs_of_pieces() {
        assert_eq!(runs(&[]), Vec::<(u32, u32)>::new());
        assert_eq!(runs(&[1, 2, 3, 7, 9, 10]), vec![(1, 3), (7, 7), (9, 10)]);
    }
}
