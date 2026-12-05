//! (`DILIH_LOCK_FLAGS=1`, live; off unless `1`) Two locks taken on every call only to find
//! nothing, skipped when a flag kept beside what they guard says there is nothing.
//!
//! After a Darner code audit (tyr0nsur/Darner; `has_twins`, `has_pending`):
//! - `HostList::twins_written`, after every draw and dispatch a list records: the list's twins'
//!   lock, to find none being written (AO207: 0.59 ms a frame own on the translating threads, 56 %
//!   of it the lock). The flag is set under that lock where a twin is marked written, and
//!   cleared under it where the marks are taken.
//! - `Shadow`'s ranges shaders of flights may be writing (`writes_pending`, `writes_pending_in`
//!   and the looks of `nothing_new`): the copy's `pending` lock on every look, nearly always
//!   empty. The flag is set under that lock before a range goes in, and set to "not empty" under
//!   it after ranges go.
//!
//! **Exact.** A flag that is clear was cleared under the lock with nothing there, and anything
//! put there sets it first under the same lock: a reader that finds it clear sees what a reader
//! that took the lock just before the writer would have. The flags are kept whatever the
//! switch says; the switch only says whether a reader trusts them.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_LOCK_FLAGS", crate::live::one);

/// Since the last line: lock takings spared, by place (twins, pending).
static SPARED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
pub(crate) const TWINS: usize = 0;
pub(crate) const PENDING: usize = 1;

/// Whether a reader may skip the lock on a clear flag (read per call).
#[inline]
pub(crate) fn on() -> bool {
    SWITCH.on()
}

/// A lock taking spared at `place`.
#[inline]
pub(crate) fn spared(place: usize) {
    SPARED[place].fetch_add(1, Relaxed);
}

/// Whether to skip the lock: the switch on and the flag clear.
#[inline]
pub(crate) fn skip(flag: &std::sync::atomic::AtomicBool, place: usize) -> bool {
    let skip = on() && !flag.load(std::sync::atomic::Ordering::Acquire);
    if skip {
        spared(place);
    }
    skip
}

fn line_text(n: [u64; 2], frames: f64, on: bool) -> Option<String> {
    (frames > 0.0 && n.iter().any(|&x| x > 0)).then(|| {
        format!(
            "locks skipped on a clear flag per frame (DILIH_LOCK_FLAGS={}, after a Darner audit): a list's twins {:.0}, a copy's \
             ranges under flights' writes {:.0}",
            u8::from(on),
            n[TWINS] as f64 / frames,
            n[PENDING] as f64 / frames
        )
    })
}

/// With the frame lines, per frame over `frames`.
pub(crate) fn line(frames: f64) {
    if let Some(text) = line_text(SPARED.each_ref().map(|n| n.swap(0, Relaxed)), frames, on()) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_set_flag_is_never_skipped_and_off_skips_nothing() {
        let set = AtomicBool::new(true);
        assert!(!skip(&set, TWINS));
        let clear = AtomicBool::new(false);
        assert_eq!(skip(&clear, PENDING), on());
    }

    #[test]
    fn the_line_is_per_frame() {
        assert!(line_text([0, 0], 10.0, true).is_none());
        let text = line_text([500, 2000], 10.0, true).unwrap();
        assert!(text.contains("=1, after a Darner audit"), "{text}");
        assert!(text.contains("twins 50, a copy's ranges under flights' writes 200"), "{text}");
    }
}
