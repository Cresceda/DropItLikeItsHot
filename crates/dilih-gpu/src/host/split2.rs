//! `DILIH_SUBMIT_SPLIT=2` (off by default; a live switch, read once per submission): the split of
//! preparing and sending (`DILIH_SUBMIT_SPLIT=1`, [`super::split_send`]) with the four rules of
//! Darner's mode 2 (tyr0nsur/Darner `host/split2.rs`, `DARNER_SUBMIT_SPLIT=2` with
//! `DARNER_OFF_LINE`, GPL-3.0; rewritten for DILIH). Darner: one player, preparing 43.4 -> 27.3 ms
//! a frame, frames over 50 ms 8.5/s -> 2.2/s. Mode 1 is not changed by any of this; with it the
//! same counters say how often a rule would have held (the check for each rule).
//!
//! What mode 1 leaves to the thread that sends ([`super::Host::send_published`]) and how each can
//! show a wrong frame, read against the order the one thread had (`DILIH_SUBMIT_SPLIT` unset):
//!
//! 1. Fills left for later. Darner's were upload-memory fills made only on the path that sends
//!    on the line's thread; DILIH makes every fill while preparing, and the fills it leaves to the
//!    sender are the descriptor slots its steps done on the card fill (`DILIH_OFF_LINE=1`,
//!    `card_steps::Slots`): written after later submissions were prepared, over what the title
//!    may have written in the slot since. Mode 2: those slots are written by the preparing thread
//!    as the steps are taken, in order, as with `DILIH_OFF_LINE` unset ([`Keep::Fills`]: the
//!    submissions whose slots stayed).
//! 2. No memory of its own for its sends (`send::take` gave none: no send pass, nothing in whole
//!    words, or no memory): `Host::card_record` then copies from the copies' CPU sides, and the
//!    sender puts that list on the queue after the preparing thread has refreshed those CPU sides
//!    for later submissions: the earlier submission is sent the later one's bytes. Mode 2: the
//!    take is recorded and sent by the preparing thread at once, behind every one published, and
//!    the submission is sent there ([`Keep::OwnNone`]).
//! 3. Memory the card owns, mapped on the queue: the pool mirror's new tiles
//!    (`DILIH_POOL_MIRROR`, mapped by the sender, `crate::pool_mirror::map_pending`) and the tiled
//!    windows' tiles (`DILIH_WINDOWS_TILED`, mapped on the queue by the take, on the preparing
//!    thread: ahead of the lists of submissions published and not sent yet). (DILIH has no
//!    `DARNER_GPU_OWNED`, whose blocks made no-access by the sender were Darner's case.) Mode 2:
//!    such a submission waits for those published and is sent by the preparing thread
//!    ([`Keep::CardOwned`]).
//! 4. A copy's "before" hashes (`Shadow::card_make_before`) made by the next submission's take
//!    while the sender records this one: the record's reads of whether there are hashes disagree
//!    within one list (no move to a read state for the sends, a hash pass behind them; or a
//!    compare against hashes only the later take fills, behind this list on the queue). Mode 2:
//!    what the take saw ([`note_befores`]) holds for the whole record ([`had`]); the copy is
//!    hashed whole by the take that made its hashes. Counted as `befores late` (both modes).
//!
//! Ruled out, as Darner (each ordered by DILIH's mode 1 already): heap records out of order (one
//! thread makes the rounds in order, the sender waits for its round); the present ahead of a
//! submission (sent with `publish` false: it waits for every one published, [`super::wait_sent`]);
//! fence values (given under the submission lock in title order, signalled by the sender in that
//! order); a landing before the plan is on its flight (the sender signals after); refreshes
//! against the title's next writes (made by the preparing thread in every mode).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::CardTake;

/// What is on the drawing queue: the last send of title bytes to card copies there (its number,
/// `QUEUE_ORDER`'s) and the host fence value of the last flight there. Raised under this lock as
/// each goes there ([`super::Host::card_record`], [`super::Host::send_published`], the line's
/// thread's sends): a relay fetch put on the drawing queue under it runs behind exactly those
/// and ahead of everything later. With the split a send is numbered when it is taken, on the
/// preparing thread, and put on the queue later by the sender; without this the fetch counted
/// those taken and not sent as ahead of it and merged older card bytes over the title's newer
/// ones. That is why the split needed `DILIH_RELAY_COPY=1` (AO245: that switch alone cost ~10 ms
/// of frame, the title's waits for memory values 3 -> 10 ms a frame).
static ON_QUEUE: Mutex<(u64, u64)> = Mutex::new((0, 0));

pub(super) fn on_queue() -> MutexGuard<'static, (u64, u64)> {
    ON_QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The sends a fetch put on the drawing queue now runs behind: of those numbered, those there.
pub(super) fn fetch_behind(numbered: u64, on_queue: u64) -> u64 {
    numbered.min(on_queue)
}

/// Whether this submission follows mode 2's rules. Read once per submission
/// ([`super::Host::submit`]).
pub(super) fn on() -> bool {
    super::split_mode() == 2
}

/// Why a submission (or its fills) stays on the preparing thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Keep {
    /// Slots its steps on the card fill, written while preparing (`DILIH_OFF_LINE`).
    Fills = 0,
    /// No memory of its own for its sends.
    OwnNone = 1,
    /// Memory the card owns, mapped on the queue (pool mirror, tiled windows).
    CardOwned = 2,
}

/// Counters since the last line ([`line`]).
pub(super) mod stat {
    pub(in super::super) const SUBMISSIONS: usize = 0;
    pub(in super::super) const PUBLISHED: usize = 1;
    /// .. + 3, by [`super::Keep`].
    pub(in super::super) const KEPT: usize = 2;
    pub(in super::super) const BEFORES_LATE: usize = 5;
    pub(in super::super) const N: usize = 6;
}

static STATS: [AtomicU64; stat::N] = [const { AtomicU64::new(0) }; stat::N];

pub(super) fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Ordering::Relaxed);
}

/// Whether the slots a published submission's steps on the card fill are left to the sender
/// (rule 1): only with `DILIH_OFF_LINE` and not in mode 2.
pub(super) fn slots_later(publish: bool, off_line: bool, careful: bool) -> bool {
    publish && off_line && !careful
}

/// Known before the take: kept when it uses memory the card owns (rule 3).
pub(super) fn keep_before_take(card_owned: bool) -> Option<Keep> {
    card_owned.then_some(Keep::CardOwned)
}

/// After the take: kept when it has bytes to send and no memory of its own for them (rule 2).
pub(super) fn keep_after_take(take: Option<&CardTake>) -> Option<Keep> {
    take.is_some_and(|t| t.own.is_none() && t.dirty.iter().any(|(_, ranges)| !ranges.is_empty())).then_some(Keep::OwnNone)
}

/// Whether a submission that would be published still is: counted by `why` in both modes; in
/// mode 2 (`careful`) one with a reason is not.
pub(super) fn publish(publish: bool, why: Option<Keep>, careful: bool) -> bool {
    match why {
        Some(why) if publish => {
            add(stat::KEPT + why as usize, 1);
            !careful
        }
        _ => publish,
    }
}

/// Rule 4: the copies (by address, sorted) that had their "before" hashes when `take` was made,
/// for the record the sender makes of it.
pub(super) fn note_befores(take: &mut CardTake) {
    let mut had: Vec<usize> = take
        .dirty
        .iter()
        .map(|(s, _)| s)
        .chain(take.declared.iter().map(|d| &d.0))
        .chain(take.looked.iter().map(|l| &l.0))
        .filter(|s| s.card_sides().is_some_and(|(_, before, _)| before.is_some()))
        .map(|s| std::sync::Arc::as_ptr(s) as usize)
        .collect();
    had.sort_unstable();
    had.dedup();
    take.befores = Some(had);
}

/// Rule 4: whether `shadow`'s hashes are there for this record: as the take saw them in mode 2
/// (and still there), else as they are now; where the two differ it is counted.
pub(super) fn had(befores: Option<&[usize]>, shadow: &crate::shadow::Shadow) -> bool {
    let now = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
    held(befores, std::ptr::from_ref(shadow) as usize, now, on())
}

fn held(befores: Option<&[usize]>, key: usize, now: bool, careful: bool) -> bool {
    let Some(befores) = befores else {
        return now;
    };
    let then = befores.binary_search(&key).is_ok();
    if then != now {
        add(stat::BEFORES_LATE, 1);
    }
    if careful { then && now } else { now }
}

/// Its line, with the frame-rate line's (per frame over `frames`), while the split is on.
pub(super) fn line(frames: f64) {
    let s: [f64; stat::N] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if s[stat::SUBMISSIONS] == 0.0 {
        return;
    }
    let kept = |k: Keep| s[stat::KEPT + k as usize];
    tracing::info!(
        "DILIH_SUBMIT_SPLIT={} per frame: {:.1} submissions prepared, {:.1} sends moved to the sender; kept on the preparing thread{} by \
         reason: slot fills of steps on the card {:.2}, no send memory of its own {:.2}, memory the card owns {:.2}; {:.2} reads of \
         copies' hashes made after their take{}",
        super::split_mode(),
        s[stat::SUBMISSIONS],
        s[stat::PUBLISHED],
        if on() { "" } else { " (mode 1: published all the same, each a possible wrong frame)" },
        kept(Keep::Fills),
        kept(Keep::OwnNone),
        kept(Keep::CardOwned),
        s[stat::BEFORES_LATE],
        if on() { " (held to the take)" } else { "" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_go_to_the_sender_only_in_mode_1_with_off_line() {
        assert!(slots_later(true, true, false));
        assert!(!slots_later(true, true, true));
        assert!(!slots_later(true, false, false));
        assert!(!slots_later(false, true, false));
    }

    #[test]
    fn kept_reasons() {
        assert_eq!(keep_before_take(false), None);
        assert_eq!(keep_before_take(true), Some(Keep::CardOwned));
        assert_eq!(keep_after_take(None), None);
    }

    /// Mode 2 keeps a submission with a reason on the preparing thread; mode 1 publishes it and
    /// counts it; one not to be published stays so and is not counted.
    #[test]
    fn a_reason_keeps_it_in_mode_2_only() {
        let at = stat::KEPT + Keep::OwnNone as usize;
        let before = STATS[at].load(Ordering::Relaxed);
        assert!(!publish(true, Some(Keep::OwnNone), true));
        assert!(publish(true, Some(Keep::OwnNone), false));
        assert!(!publish(false, Some(Keep::OwnNone), true));
        assert!(publish(true, None, true));
        assert_eq!(STATS[at].load(Ordering::Relaxed) - before, 2);
    }

    /// Rule 4: in mode 2 a copy whose hashes came after the take is read as without them for the
    /// whole record; in mode 1 as it is now. Either way the late one is counted.
    #[test]
    fn hashes_made_after_the_take_hold_to_the_take_in_mode_2() {
        let took = [16usize, 32, 48];
        let late = STATS[stat::BEFORES_LATE].load(Ordering::Relaxed);
        assert!(held(Some(&took), 32, true, true));
        assert!(!held(Some(&took), 40, true, true));
        assert!(held(Some(&took), 40, true, false));
        assert!(STATS[stat::BEFORES_LATE].load(Ordering::Relaxed) - late >= 2);
        // No take noted (sent on the preparing thread): as now.
        assert!(held(None, 40, true, true));
        assert!(!held(None, 40, false, true));
    }

    /// A fetch on the drawing queue runs behind the sends put there, not those only numbered
    /// (taken 1..=5, the sender has put 1..=3 there); without the split the two are the same.
    #[test]
    fn a_fetch_runs_behind_what_is_on_the_queue_not_what_is_numbered() {
        assert_eq!(fetch_behind(5, 3), 3);
        assert_eq!(fetch_behind(3, 3), 3);
        assert_eq!(fetch_behind(2, 3), 2);
    }

    #[test]
    fn kept_counters_do_not_overlap_the_others() {
        const { assert!(stat::KEPT + Keep::CardOwned as usize + 1 == stat::BEFORES_LATE) };
        const { assert!(stat::PUBLISHED < stat::KEPT) };
    }
}
