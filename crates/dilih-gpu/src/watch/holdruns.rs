//! (CPU round 2) `DILIH_ASK_HOLD_RUNS=1` (default off): a submission's asking ahead
//! ([`super::ask_ahead`]) holds, in [`super::ASKING`], only the page runs it asks the kernel about,
//! not all memory.
//!
//! An asking forgets what it answers, so no two threads may ask about the same pages at once
//! (the second would be told they were not written). The submission's asking held everything:
//! it waited for every other thread's asking to end (the graphics heap mirror's thread asks
//! some 30 times a frame, texture refreshes beside it), and every one of those waited for it,
//! the kernel's walk over a frame's 2 GB of heap buffer views among it. Held by its runs, the
//! rule is the same (the runs are all it asks about, the halves of a run that fails lie inside
//! it), and askings of other memory go on beside it. The runs are taken together, once none of
//! them meets a range held, so two holders never wait for each other.
//!
//! The second part of the asking ([`super::ask_rest`]) still holds everything, so this thread
//! still waits there for askings under way; what goes on is the others' during the first part.
//! Cold blocks left out (`DILIH_COLD_WW`) are not held: another thread's asking of one under way
//! is noted with a later number than the asking that stands, so it is taken at the next refresh
//! that looks, not lost.

use super::{ASKING, Asking};

/// `DILIH_ASK_HOLD_RUNS=1`.
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_ASK_HOLD_RUNS").is_ok_and(|v| v.trim() == "1"))
}

/// Sorted page ranges `pieces` in the runs [`super::ask_ahead`] asks together: pieces closer than
/// `gap` pages, no run longer than `most` pages. Per run: its first piece, the piece past its
/// last, and its pages `[first, last)`.
pub(super) fn groups(pieces: &[(usize, usize)], gap: usize, most: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len() && pieces[k].0 <= last + gap && last.max(pieces[k].1) - first <= most {
            last = last.max(pieces[k].1);
            k += 1;
        }
        out.push((i, k, first, last));
        i = k;
    }
    out
}

/// Of `groups`, the pages of those the kernel is asked about: runs of two pieces or more, and, with
/// cold blocks left out (`cold`), a piece alone too.
pub(super) fn asked_extents(groups: &[(usize, usize, usize, usize)], cold: bool) -> Vec<(usize, usize)> {
    groups.iter().filter(|g| g.1 - g.0 >= 2 || cold).map(|g| (g.2, g.3)).collect()
}

/// Page ranges held together in [`ASKING`] until dropped.
pub(super) struct AskingMany(Vec<(usize, usize)>);

fn meets(held: &[(usize, usize)], ours: &[(usize, usize)]) -> bool {
    ours.iter().any(|&(first, last)| held.iter().any(|&(a, b)| a < last && first < b))
}

impl Asking {
    /// [`Asking::hold`] of every range of `ranges` at once: once none of them meets a range
    /// another thread holds.
    pub(super) fn hold_many(ranges: Vec<(usize, usize)>) -> AskingMany {
        let ranges: Vec<(usize, usize)> = ranges.into_iter().filter(|r| r.0 < r.1).collect();
        if ranges.is_empty() {
            return AskingMany(ranges);
        }
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if meets(&held, &ranges) {
            held = super::waited(0, || {
                let mut held = held;
                while meets(&held, &ranges) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.extend_from_slice(&ranges);
        AskingMany(ranges)
    }
}

impl Drop for AskingMany {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        for r in &self.0 {
            if let Some(i) = held.iter().position(|h| h == r) {
                held.swap_remove(i);
            }
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn runs_are_cut_as_before_and_only_those_asked_are_held() {
        let pieces = [(0, 2), (3, 5), (40, 41), (100, 300), (290, 600), (601, 602)];
        let got = groups(&pieces, 4, 400);
        assert_eq!(got, [(0, 2, 0, 5), (2, 3, 40, 41), (3, 4, 100, 300), (4, 6, 290, 602)]);
        // A piece alone is left to `writes` unless cold blocks are left out.
        assert_eq!(asked_extents(&got, false), [(0, 5), (290, 602)]);
        assert_eq!(asked_extents(&got, true), [(0, 5), (40, 41), (100, 300), (290, 602)]);
    }

    #[test]
    fn disjoint_holders_go_on_and_one_that_meets_waits() {
        let ours = Asking::hold_many(vec![(1_000_000, 1_000_010), (1_000_100, 1_000_200)]);
        // Other memory: at once.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _r = Asking::hold(2_000_000, 2_000_001);
            tx.send(()).ok();
        });
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok(), "a disjoint hold waited");
        // Pages of ours (a whole-memory hold among them): until ours are let go.
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _r = Asking::hold(1_000_150, 1_000_151);
            tx.send(()).ok();
        });
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "an overlapping hold went on");
        drop(ours);
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok(), "the hold never went on");
        waiter.join().ok();
        // All of it let go.
        assert!(ASKING.0.lock().unwrap().iter().all(|r| r.0 < 1_000_000 || r.0 >= 2_000_000));
    }

    #[test]
    fn many_held_wait_for_a_whole_memory_hold() {
        let all = Asking::hold_all();
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _m = Asking::hold_many(vec![(5, 6), (900, 901)]);
            tx.send(()).ok();
        });
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        drop(all);
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok());
        waiter.join().ok();
    }
}
