//! The lists of submissions prepared together given to the queue in one call
//! (`DILIH_SEND_JOINED=1`; off by default: a call for each part, as before).
//!
//! Submissions the line's thread prepares together (`DILIH_JOIN_PARTS`) are
//! sent ahead as one, but their lists went to the queue part by part, each
//! part in a call of its own. Of 41 submissions a frame 23 were prepared with
//! the one before them (run AO17, 2026-12-02), and the thread that sends,
//! which works 47 ms of a 58 ms frame there, spent 1.8 ms of them in these
//! calls.
//!
//! A call runs its lists in the order given and the queue runs its calls in
//! the order made, so one call for all the parts runs the same lists in the
//! same order; the fence behind them is signalled once either way, and a
//! submission that is not sent ahead goes in one call already. What is saved
//! is the calls themselves (each is a hand-over to the system's scheduler):
//! how much of the 1.8 ms that is, a run with the switch has to say; until
//! one has, it stays off. The frame line counts the calls and their lists.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether all the parts' lists go in one call.
fn one_call() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_SEND_JOINED"))
}

/// Where a submission's lists are cut into calls to the queue: before the
/// first list of each run that begins a part (`parts`, runs by their number;
/// `firsts`, each run's first list), or nowhere with `one_call`. Pure, for
/// testing.
fn cuts_for(parts: &[usize], firsts: &[usize], one_call: bool) -> Vec<usize> {
    if one_call {
        return Vec::new();
    }
    parts.iter().filter_map(|&n| firsts.get(n).copied()).collect()
}

/// [`cuts_for`] by the switch.
pub(super) fn cuts(parts: &[usize], firsts: &[usize]) -> Vec<usize> {
    cuts_for(parts, firsts, one_call())
}

/// Since the last frame line: calls that gave the queue lists sent ahead,
/// and the lists.
static SENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A call gave the queue `lists` lists (none: a part's cut at the very
/// front, not counted).
pub(super) fn called(lists: usize) {
    if lists != 0 {
        SENT[0].fetch_add(1, Relaxed);
        SENT[1].fetch_add(lists as u64, Relaxed);
    }
}

/// For the frame lines.
pub(super) fn line(frames: f64) {
    let [calls, lists] = [0, 1].map(|i| SENT[i].swap(0, Relaxed) as f64 / frames.max(1.0));
    if calls == 0.0 {
        return;
    }
    tracing::info!(
        "lists sent ahead per frame: {lists:.1} in {calls:.1} calls to the queue (DILIH_SEND_JOINED={}: 1 gives the parts \
         prepared together in one call)",
        u8::from(one_call())
    );
}

#[cfg(test)]
mod tests {
    use super::cuts_for;

    /// Three runs whose first lists are 1, 4 and 6 (a list of ours in front
    /// of the first); parts begin at the second and the third.
    #[test]
    fn parts_are_cut_before_their_first_lists() {
        assert_eq!(cuts_for(&[1, 2], &[1, 4, 6], false), [4, 6]);
        // One part: nothing to cut.
        assert!(cuts_for(&[], &[1, 4, 6], false).is_empty());
        // A part that names no run is no cut.
        assert_eq!(cuts_for(&[1, 9], &[1, 4, 6], false), [4]);
    }

    #[test]
    fn in_one_call_nothing_is_cut() {
        assert!(cuts_for(&[1, 2], &[1, 4, 6], true).is_empty());
        assert!(cuts_for(&[], &[], true).is_empty());
    }

    /// The calls a send makes over `len` lists with `cuts`, as the two places
    /// that send do it: every list once, in order.
    fn calls(cuts: Vec<usize>, len: usize) -> Vec<(usize, usize)> {
        let mut from = 0;
        let mut calls = Vec::new();
        for to in cuts.into_iter().chain([len]) {
            calls.push((from, to));
            from = to;
        }
        calls
    }

    #[test]
    fn either_way_every_list_is_sent_once_and_in_order() {
        for one_call in [false, true] {
            let sent = calls(cuts_for(&[1, 2], &[1, 4, 6], one_call), 9);
            let lists: Vec<usize> = sent.iter().flat_map(|&(from, to)| from..to).collect();
            assert_eq!(lists, (0..9).collect::<Vec<_>>(), "{sent:?}");
        }
        assert_eq!(calls(cuts_for(&[1, 2], &[1, 4, 6], false), 9), [(0, 4), (4, 6), (6, 9)]);
        assert_eq!(calls(cuts_for(&[1, 2], &[1, 4, 6], true), 9), [(0, 9)]);
    }
}
