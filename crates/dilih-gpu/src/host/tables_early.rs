//! `DILIH_TABLES_EARLY=1` (off by default; live): the dynamic slots of a flight's descriptor tables are given back
//! as soon as the card has run the flight: at the start of its landing ([`release_flown`]), and by a recording
//! thread that finds the ring without room ([`slots`], before it waits for the flights in the air). Only the card
//! reads the slots, and what follows a flight (copies back, read-backs, telling the title) took milliseconds a
//! flight during which a heavy frame's recording found the ring full and waited for every flight in the air. Off:
//! at the end of the landing, as before (where a list given back early finds nothing left).
//!
//! Ported from OP-lite's `VICTORY_TABLES_EARLY` (`crates/victory-gpu/src/host.rs`, `release_flown_tables`,
//! `release_finished_tables`, and `table_slots` in its `draw.rs`; GPL-3.0-or-later), itself from
//! ProjectLeonida/mandy 4ad46cfc, from aki-gta6/aki-runtime d9d1341 (Aki-Developer), GPL-3.0.
//!
//! Line every 5 s with the flights' line, when any table was helped: tables that found no slots at first and got
//! them from flights the card had run, and those for which the flights in the air were waited for.

use std::sync::atomic::{AtomicU64, Ordering};

use super::{Late, host, late, line};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_TABLES_EARLY", crate::live::one);

/// Read at each landing and each table without room: a change in between only moves one flight's give-back to
/// the end of its landing, where it was before.
fn on() -> bool {
    SWITCH.on()
}

/// Since the last line: tables that got slots from flights the card had run, and tables that waited for the card.
static HELPED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// At a landing: the tables' slots of the flights the card has run are given back before anything else is done
/// for them.
pub(super) fn release_flown(items: &mut [Late]) {
    if !on() {
        return;
    }
    for item in items {
        if let Late::Run(flight) = item {
            for detached in &mut flight.lists {
                detached.release_tables();
            }
        }
    }
}

/// For a recording thread that found no dynamic slots: gives back the slots of the flights in the line the card
/// has run already and the landing thread has not taken yet, without waiting for anything. Whether any were.
fn release_finished() -> bool {
    if !late() {
        return false;
    }
    let Some(host) = host() else {
        return false;
    };
    // SAFETY: a plain query.
    let done = unsafe { host.fence.GetCompletedValue() };
    // (A removed device says `u64::MAX`: nothing has run.)
    if done == u64::MAX {
        return false;
    }
    // Taken under the line's lock, given back after it is let go: giving slots back takes the heaps' locks.
    let taken: Vec<(usize, u32, u32)> = {
        let mut line = line();
        line.line
            .iter_mut()
            .filter_map(|item| match item {
                Late::Run(flight) if flight.fence <= done => Some(flight),
                _ => None,
            })
            .flat_map(|flight| flight.lists.iter_mut().flat_map(|detached| detached.take_dynamic()))
            .collect()
    };
    if taken.is_empty() {
        return false;
    }
    crate::descriptor::release_dynamic_all(&taken);
    true
}

/// A table's dynamic slots once `fast` (the ring) found none: with the switch, first from the flights the card has
/// run; then (as before) after the flights in the air were waited for.
pub(crate) fn slots(fast: impl Fn() -> Option<u32>) -> Option<u32> {
    if on() {
        if release_finished()
            && let Some(first) = fast()
        {
            HELPED[0].fetch_add(1, Ordering::Relaxed);
            return Some(first);
        }
        HELPED[1].fetch_add(1, Ordering::Relaxed);
    }
    super::settle_for_fence();
    fast()
}

/// For the line of flights.
pub(super) fn line_stats(frames: f64) {
    let helped = HELPED.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames.max(1.0));
    if helped.iter().any(|&n| n > 0.0) {
        tracing::info!(
            "tables without slots at first, per frame (DILIH_TABLES_EARLY): {:.1} got them from flights the card had run, {:.1} waited for the card",
            helped[0],
            helped[1]
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn the_ring_is_asked_again_after_the_settle_either_way() {
        let asked = std::cell::Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            Some(7)
        };
        // Off: settled (no host here: nothing to settle) and asked again; nothing counted.
        crate::live::set_for_test("DILIH_TABLES_EARLY", None);
        let before = super::HELPED.each_ref().map(|n| n.load(Relaxed));
        assert_eq!((super::slots(ask), asked.get()), (Some(7), 1));
        assert_eq!(super::HELPED.each_ref().map(|n| n.load(Relaxed)), before);
        // On, no flights the card has run: counted as a wait for the card, then asked again.
        crate::live::set_for_test("DILIH_TABLES_EARLY", Some("1"));
        assert_eq!((super::slots(ask), asked.get()), (Some(7), 2));
        assert_eq!(super::HELPED[1].load(Relaxed), before[1] + 1);
        crate::live::set_for_test("DILIH_TABLES_EARLY", None);
    }
}
