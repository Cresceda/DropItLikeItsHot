//! `DILIH_FLIP_REQUEUE` (live, off; `=1` on). Hand-ported from Leila V2
//! (tshadofr/Leila, GPL-3.0, `LEILA_FLIP_REQUEUE`).
//!
//! A slot shown after its texture's upload (`DILIH_SHOW_AFTER`) flips when
//! that upload has run. When the texture's memory was unmapped by then the
//! flip was dropped: the slot stayed on the neutral texture, out of the
//! texture queue, until the title wrote it again. With the switch it goes
//! back in the queue as if written now, so the pass looks at it again once
//! its memory is mapped (while driving: textures that would otherwise stay
//! gray). Counted in the late-flip line ("queued again").

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::HostHeap;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_FLIP_REQUEUE", crate::live::set_not_zero);

/// Late flips whose slot went back in the queue, since the start.
pub(super) static REQUEUED: AtomicU64 = AtomicU64::new(0);

pub(super) fn on() -> bool {
    SWITCH.on()
}

impl HostHeap {
    /// Title slot `index` is in the texture queue again, due now. Takes the
    /// queue's lock: call it without the slot's own (`Made`) lock held.
    pub(crate) fn texture_slot_sampled_again(&self, index: u32) {
        self.queue().written(index, crate::frame::current(), 0, false);
        REQUEUED.fetch_add(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_unless_set() {
        crate::live::set_for_test("DILIH_FLIP_REQUEUE", None);
        assert!(!on());
        crate::live::set_for_test("DILIH_FLIP_REQUEUE", Some("1"));
        assert!(on());
        crate::live::set_for_test("DILIH_FLIP_REQUEUE", Some("0"));
        assert!(!on());
        crate::live::set_for_test("DILIH_FLIP_REQUEUE", None);
    }

    #[test]
    fn a_slot_sampled_again_is_due_now() {
        let Some(heap) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let frame = crate::frame::current();
        assert!(heap.texture_slots_due(frame, 8).0.iter().all(|&(i, _)| i != 2));
        let before = REQUEUED.load(Relaxed);
        heap.texture_slot_sampled_again(2);
        assert!(heap.texture_slots_due(frame, 8).0.iter().any(|&(i, _)| i == 2));
        assert!(REQUEUED.load(Relaxed) > before);
    }
}
