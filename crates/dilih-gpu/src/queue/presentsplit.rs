//! A present's wait for the one before it to be sent, split by what the
//! submit line's thread stood at meanwhile (`DILIH_ASYNC_SUBMIT`): for the
//! frame log's lines (`DILIH_FRAME_LOG=1`; a long frame's own line ends with
//! it). Always kept (twelve atomic loads a present); shown where a present
//! waited.
//!
//! **Why** (AO256, `DILIH_CARD_STEPS_ASIDE=1`): the long frames left while the
//! camera turns spend 40-89 ms in the present call with the card idle and the
//! submitting thread's preparing at its usual 20 ms; what the line waited for
//! (translation, a fence or memory value, nothing yet from the title, or its
//! own work) was not told.
//!
//! A stand is counted as it ends (the line's thread looks again at least every
//! millisecond while it stands at something), so a stand under way as the
//! wait ends goes to the next frame.

use crate::framelog::T;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Microseconds stood since the start, by the line's kinds of stand.
pub(super) static STOOD: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

const KINDS: [T; 6] = [
    T::PresentStoodEmpty,
    T::PresentStoodLists,
    T::PresentStoodFenceSent,
    T::PresentStoodFence,
    T::PresentStoodValue,
    T::PresentStoodOther,
];

pub(super) fn now() -> [u64; 6] {
    std::array::from_fn(|i| STOOD[i].load(Relaxed))
}

/// A present waited `waited_us`; `before` was [`now`] as it began.
pub(super) fn waited(before: [u64; 6], waited_us: u64) {
    crate::framelog::add(T::PresentWaitUs, waited_us);
    for (i, kind) in KINDS.into_iter().enumerate() {
        crate::framelog::add(kind, STOOD[i].load(Relaxed).saturating_sub(before[i]));
    }
}

/// The frame log's part (`t`: a frame's totals, microseconds); empty where
/// no present waited.
pub(crate) fn text(t: &dyn Fn(T) -> f64) -> String {
    let wait = t(T::PresentWaitUs);
    if wait < 1.0 {
        return String::new();
    }
    let ms = |x: T| t(x) / 1e3;
    let stood: f64 = KINDS.iter().map(|&k| ms(k)).sum();
    format!(
        " | the present waited {:.1} ms for the one before it to be sent; the line's thread meanwhile stood {:.1} with nothing \
         in the line, {:.1} at lists being translated, {:.1} at a fence behind flights sent, {:.1} at another fence, {:.1} at a \
         memory value, {:.1} other; worked (or between stands) {:.1}",
        wait / 1e3,
        ms(T::PresentStoodEmpty),
        ms(T::PresentStoodLists),
        ms(T::PresentStoodFenceSent),
        ms(T::PresentStoodFence),
        ms(T::PresentStoodValue),
        ms(T::PresentStoodOther),
        (wait / 1e3 - stood).max(0.0)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_is_split_by_stand_and_the_rest_is_work() {
        let at = |x: T| match x {
            T::PresentWaitUs => 80_000.0,
            T::PresentStoodLists => 50_000.0,
            T::PresentStoodValue => 10_000.0,
            _ => 0.0,
        };
        let s = text(&at);
        assert!(s.contains("waited 80.0 ms"), "{s}");
        assert!(s.contains("50.0 at lists being translated"), "{s}");
        assert!(s.contains("10.0 at a memory value"), "{s}");
        assert!(s.ends_with("worked (or between stands) 20.0"), "{s}");
        assert_eq!(text(&|_| 0.0), "");
    }
}
