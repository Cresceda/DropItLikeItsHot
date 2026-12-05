//! (`DILIH_PRESENT_NO_ROUND=1`, live; off unless `1`) The host's present list goes to the card
//! without a round of the heaps' records and without a pass of the graphics heap mirror.
//!
//! **Why.** The present's own list (the copy to the swap chain, the composer, sharpening, the
//! menu, FSR's prepare) is sent ahead like a title submission (`Host::execute_own`), on the
//! line's thread. It carries no mark of a round (`crate::heap_marks`: "1.0 had no mark" a frame
//! in every AO236 line), so it asked for a round of its own and waited for it: "anew at the
//! preparing 1.2 (1.6-2.8 ms)" a frame, behind whatever round ran. Its list's stamp is not known
//! to the heap mirror either, so it made a mirror pass too ("the stamp was not known 0.5").
//!
//! **Why that can go, exactly.** Both bring the title's descriptor heaps up to date on the host:
//! the records into the host heap, the CPU's writes into the mirror. The present list reads
//! neither: every pass in it binds heaps of its own (`compose`, `sharpen`, FSR), and the copies
//! read textures, not slots. Nothing later counts on the present's round: a title submission
//! waits for the round its own mark names, and the mirror's "a step of ours wrote" flag is left
//! for the next submission's pass. Waits for the card and the steps of the list are unchanged.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_PRESENT_NO_ROUND", crate::live::one);

thread_local! {
    /// This thread is sending the host's present list.
    static PRESENTING: Cell<bool> = const { Cell::new(false) };
}

/// Since the last line: present lists sent, rounds and mirror passes they were spared.
static STATS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Runs `send` (the present list's submission) marked as the present's.
pub(crate) fn sending<R>(send: impl FnOnce() -> R) -> R {
    struct Unmark;
    impl Drop for Unmark {
        fn drop(&mut self) {
            PRESENTING.set(false);
        }
    }
    PRESENTING.set(true);
    let _unmark = Unmark;
    STATS[0].fetch_add(1, Relaxed);
    send()
}

/// Whether the submission being prepared on this thread is the present's and needs no round of
/// the heaps' records nor mirror pass (read once a submission).
pub(crate) fn skip() -> bool {
    let skip = PRESENTING.get() && SWITCH.on();
    if skip {
        STATS[1].fetch_add(1, Relaxed);
    }
    skip
}

fn line_text(n: [u64; 2], frames: f64, on: bool) -> Option<String> {
    let [sent, spared] = n;
    (sent > 0 && frames > 0.0).then(|| {
        format!(
            "the host's present lists per frame (DILIH_PRESENT_NO_ROUND={}: 1 sends them without a round of the heaps' records \
             or a heap mirror pass, which they do not read): {:.2} sent, {:.2} of them spared both",
            u8::from(on),
            sent as f64 / frames,
            spared as f64 / frames,
        )
    })
}

/// With the frame lines, per frame over `frames`.
pub(crate) fn line(frames: f64) {
    let n = STATS.each_ref().map(|s| s.swap(0, Relaxed));
    if let Some(text) = line_text(n, frames, SWITCH.on()) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_present_is_marked_and_the_mark_goes_with_it() {
        assert!(!PRESENTING.get());
        let inside = sending(|| PRESENTING.get());
        assert!(inside);
        assert!(!PRESENTING.get());
        // A panic inside does not leave the thread marked.
        let _ = std::panic::catch_unwind(|| sending(|| panic!("in the send")));
        assert!(!PRESENTING.get());
        // Off (unset in tests): nothing is skipped, even for the present.
        if !SWITCH.on() {
            assert!(!sending(skip));
        }
        assert!(!skip(), "not the present");
    }

    #[test]
    fn the_line_is_per_frame_and_quiet_without_presents() {
        assert!(line_text([0, 0], 100.0, true).is_none());
        let text = line_text([100, 100], 100.0, true).unwrap();
        assert!(text.contains("DILIH_PRESENT_NO_ROUND=1"), "{text}");
        assert!(text.contains("1.00 sent, 1.00 of them spared both"), "{text}");
        assert!(line_text([50, 0], 100.0, false).unwrap().contains("=0"));
    }
}
