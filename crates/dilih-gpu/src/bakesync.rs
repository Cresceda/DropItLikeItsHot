//! Before a bake's pass the heaps' records are brought up to date
//! (`DILIH_BAKE_SYNC`, on; `=0` as before).
//!
//! The title writes its view heap with plain stores. What it wrote is made
//! known to the host heap, and its texture slots queued for the texture
//! pass, by a round of the heaps' records (`crate::descriptor::sync_heaps`):
//! one for every submission, begun after the title's submit, and one every
//! few milliseconds between them while submissions come. A draw that reads a
//! slot through a table makes it from the title's record when it is
//! recorded; a shader that picks slots by index reads the host heap, which
//! is right by the time its list runs: the submission waits for its round.
//!
//! The pass ahead of a bake (`crate::draw`, `State::early_textures`) runs
//! when the bake's draw is recorded, and uploads the textures of the slots
//! the queue knows to be due. A slot the title wrote a moment before the
//! draw, with no round since, is not in the queue yet: its texture is not
//! uploaded by the pass, the round of the bake's own submission then makes
//! the slot null (a placed texture waits for the pass), and the bake samples
//! nothing there. A draw of every frame shows such a texture a frame late; a
//! bake keeps what it sampled: black skin, black decorations, more of them
//! with every cut of the camera, each of which writes new slots and bakes in
//! the same frames (runs AO15a to AO19; a bake's pass there forced up to
//! 3,227 uploads and still met slots with no view yet).
//!
//! With the switch a round is made, and waited for, at a bake draw before
//! its pass ([`crate::descriptor::sync_heaps_now`]; at most one every
//! [`EVERY_MS`] milliseconds, [`take`]): the slots written
//! up to that draw are queued, and the pass that follows uploads them. At a
//! later bake of the same frame the pass also takes the slots never looked
//! at that wait a few frames for a table's draw ([`takes_new`]): the first
//! bake of a frame looks that far ahead already.
//!
//! The line says how many slots each round found written (the count of
//! writes of the texture queue across it): a run with none says the bakes'
//! sources were known, and the fault is elsewhere.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `DILIH_BAKE_SYNC` (on unless `0`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_BAKE_SYNC"))
}

/// Whether a bake's pass also takes the slots written and never looked at
/// that are due only some frames on: at a later bake of a frame (`again`),
/// with the switch `on`. The frame's first bake takes every slot due in
/// those frames, looked at before or not.
pub(crate) fn takes_new(on: bool, again: bool) -> bool {
    on && again
}

/// The least milliseconds between two rounds made for bakes: a frame bakes
/// up to sixteen times in a burst (and the terrain's page writes are bakes
/// too), and a round was made for the first of them.
pub(crate) const EVERY_MS: u64 = 2;

/// When the last round was made for a bake (`crate::host::now_ms`;
/// `u64::MAX`: none yet).
static LAST_MS: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether a round is made for a bake at `now`, the last one having been
/// made at `last` (`u64::MAX`: none yet): not within [`EVERY_MS`] of it.
pub(crate) fn due(now: u64, last: u64) -> bool {
    last == u64::MAX || now.saturating_sub(last) >= EVERY_MS
}

/// [`due`] now, for the thread that asks first; notes that a round is made.
pub(crate) fn take() -> bool {
    let now = crate::host::now_ms();
    let last = LAST_MS.load(Relaxed);
    due(now, last) && LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_ok()
}

/// Since the start: rounds made ahead of bakes; of them ones that found
/// slots written; the slots they found; microseconds waited for them.
pub(crate) static N: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Rounds said whatever they found.
const FIRST_SAID: u64 = 8;

/// Whether the `n`th round (from 1), the `with`th that found something if it
/// did (`written > 0`), is said: the first [`FIRST_SAID`], then those that
/// found something at every power of two of them.
pub(crate) fn worth_saying(n: u64, written: u64, with: u64) -> bool {
    n <= FIRST_SAID || (written > 0 && with.is_power_of_two())
}

/// A round ahead of a bake at `frame` took `us` microseconds and found
/// `written` slots written (or made due) since the round before.
pub(crate) fn synced(written: u64, us: u64, frame: u64) {
    let n = N[0].fetch_add(1, Relaxed) + 1;
    let with = if written > 0 { N[1].fetch_add(1, Relaxed) + 1 } else { N[1].load(Relaxed) };
    let all = N[2].fetch_add(written, Relaxed) + written;
    let waited = N[3].fetch_add(us, Relaxed) + us;
    if worth_saying(n, written, with) {
        tracing::info!(
            frame,
            written,
            ms = format_args!("{:.2}", us as f64 / 1e3),
            rounds = n,
            rounds_that_found_some = with,
            written_in_all = all,
            waited_ms_in_all = waited / 1000,
            "a bake: the heaps' records were brought up to date before its pass; that many texture slots had been written with no round since (DILIH_BAKE_SYNC)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_later_bake_of_the_frame_takes_the_new_slots_in_their_grace() {
        assert!(takes_new(true, true));
        assert!(!takes_new(true, false), "the first bake looks that far ahead already");
        assert!(!takes_new(false, true), "the switch is off");
    }

    #[test]
    fn a_round_is_made_for_the_first_bake_of_a_burst() {
        assert!(due(0, u64::MAX), "none yet");
        assert!(!due(1000, 1000));
        assert!(!due(1000 + EVERY_MS - 1, 1000));
        assert!(due(1000 + EVERY_MS, 1000));
        // A clock read before the last round was noted: not due.
        assert!(!due(999, 1000));
    }

    #[test]
    fn the_first_rounds_are_said_then_those_that_found_slots() {
        assert!(worth_saying(1, 0, 0));
        assert!(worth_saying(FIRST_SAID, 0, 0));
        assert!(!worth_saying(FIRST_SAID + 1, 0, 3));
        assert!(worth_saying(FIRST_SAID + 1, 5, 4));
        assert!(!worth_saying(FIRST_SAID + 1, 5, 5));
        assert!(worth_saying(1000, 1, 64));
    }
}
