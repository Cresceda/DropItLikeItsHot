//! What is in the air on the card, for the line of submissions
//! (`crate::queue::behind`): presents sent whose copy has not landed (the
//! frame log's "frames in the air at present", which nothing fed before),
//! and fence signals that wait behind flights already sent
//! (`DILIH_WAIT_SENT`).
//!
//! Every submission of the title's queues goes to our one direct queue, in
//! the line's order, and the card runs the sends of one queue in the order
//! they were made. A signal that is in [`super::LINE`] stands behind flights
//! already given to that queue (or published to the sender, which sends
//! nothing of ours ahead of them, [`super::split_send`]): whatever is sent
//! after it runs on the card after them. A queue's wait for that value is
//! therefore met in the card's order already; only the CPU has not seen it
//! (the relay sets the fence when the flights have landed).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};

use super::{FINISHED, Late, line};

/// Whether `fence` (its address) has a signal of `value` or more waiting in
/// the relay's line behind flights sent: it will be set once they land, and
/// nothing sent from now on runs on the card before them. False without
/// flights sent ahead ([`super::late`]); false, too, for a signal being
/// landed this moment (taken out of the line, not set yet): the caller then
/// waits as before.
pub(crate) fn signal_pending(fence: usize, value: u64) -> bool {
    if !super::late() {
        return false;
    }
    pending_in(&line().line, fence, value)
}

fn pending_in(items: &[Late], fence: usize, value: u64) -> bool {
    items.iter().any(|item| matches!(*item, Late::Signal(f, v) if f == fence && v >= value))
}

/// Presents sent ahead, by the submission they flew as (0: none), the last
/// [`SENT`]`.len()` of them.
static SENT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A present's copy was sent ahead as submission `flown` (0: it was not).
pub(super) fn present_sent(flown: u64) {
    if flown == 0 {
        return;
    }
    let at = NEXT.fetch_add(1, Relaxed) % SENT.len();
    SENT[at].store(flown, Relaxed);
}

/// Presents sent whose copy the card has not run yet (or not landed).
pub(crate) fn presents_on_card() -> u64 {
    let flown: [u64; 8] = std::array::from_fn(|i| SENT[i].load(Relaxed));
    above(&flown, FINISHED.load(Acquire))
}

fn above(flown: &[u64], finished: u64) -> u64 {
    flown.iter().filter(|&&f| f > finished).count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_is_pending_when_it_reaches_the_value_on_the_same_fence() {
        let items = [Late::Signal(0x10, 4), Late::Signal(0x20, 9)];
        assert!(pending_in(&items, 0x10, 4));
        assert!(pending_in(&items, 0x10, 3), "a higher value meets a lower wait");
        assert!(!pending_in(&items, 0x10, 5), "a lower value does not");
        assert!(!pending_in(&items, 0x30, 1), "another fence's signal says nothing");
        assert!(!pending_in(&[], 0x10, 1));
    }

    #[test]
    fn presents_on_the_card_are_those_flown_after_the_last_landed() {
        assert_eq!(above(&[0, 0, 0], 0), 0);
        assert_eq!(above(&[5, 7, 9, 0], 6), 2);
        assert_eq!(above(&[5, 7, 9], 9), 0);
    }
}
