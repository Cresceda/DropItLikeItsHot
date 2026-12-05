//! `DILIH_CUT_TABLES=1` (off by default; read once). Ported from AnyXboxX's a4f706a as OP-lite
//! carries it (`VICTORY_CUT_TABLES`, GPL-3.0).
//!
//! A list cut at a wait for a memory value (`list::cut`) records the part after the cut into
//! another host list, and [`super::State::replay`] keeps the tables made before the cut for it.
//! A table holding a constant buffer has its constant views in the earlier host list's upload
//! memory, filled when that part is submitted; that part runs (and its host list is reset and
//! used again, `list::recycle`) before the later part's wait is met, so the later part's draws
//! may read constants another list wrote there since. With the switch the tables made before a
//! cut are forgotten at it and made again in the later part.
//!
//! Line every 5 s (with the frame lines): cuts per frame, tables made before a cut taken again
//! after it (with the switch off: the draws that may read stale constants; with it on: 0), and
//! tables let go at cuts.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether the tables made before a cut are made again after it.
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_CUT_TABLES").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(test)]
thread_local! {
    /// Tests: [`on`] as given instead of the switch.
    static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `state`'s list was cut at a wait: the part after it begins, and with the switch the tables
/// made before it are forgotten.
pub(super) fn cut(state: &mut super::State) {
    state.part = state.part.wrapping_add(1);
    COUNTS[0].fetch_add(1, Relaxed);
    if on() {
        COUNTS[2].fetch_add(state.fresh_tables.len() as u64, Relaxed);
        state.fresh_tables.clear();
    }
}

/// Cuts replayed, tables made before a cut taken again after it, tables let go at cuts.
pub(super) static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the frame lines: [`COUNTS`] per frame, once a list was cut in the run.
pub(crate) fn line(frames: f64) {
    static SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let c: [u64; 3] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if c[0] > 0 {
        SEEN.store(true, Relaxed);
    }
    if !SEEN.load(Relaxed) {
        return;
    }
    let f = frames.max(1.0);
    tracing::info!(
        "lists cut at waits per frame: {:.1} cuts, {:.1} tables made before a cut taken again after it, {:.1} let go at cuts \
         (DILIH_CUT_TABLES={})",
        c[0] as f64 / f,
        c[1] as f64 / f,
        c[2] as f64 / f,
        u8::from(on()),
    );
}

#[cfg(test)]
mod tests {
    use super::super::{FreshTable, State};

    fn with_table() -> State {
        let mut state = State::default();
        state.fresh_tables.insert((1, 4, 7), FreshTable { first: 9, part: state.part, built: None, epoch: 0, ready: Vec::new() });
        state
    }

    #[test]
    fn a_cut_forgets_the_tables_made_before_it_only_with_the_switch() {
        for on in [false, true] {
            super::TEST_ON.set(Some(on));
            let mut state = with_table();
            super::cut(&mut state);
            assert_eq!(state.part, 1, "a new part");
            assert_eq!(state.fresh_tables.is_empty(), on, "switch {on}");
            if let Some(kept) = state.fresh_tables.values().next() {
                assert_ne!(kept.part, state.part, "a table kept over the cut is of the part before");
            }
        }
        super::TEST_ON.set(None);
    }
}
