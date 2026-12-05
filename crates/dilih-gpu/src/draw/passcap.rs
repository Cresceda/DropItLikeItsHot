//! (`DILIH_TEXTURE_PASS_FRAME_MS=N`, off unless set; live) All of a frame's
//! texture passes on the lists' threads together within N ms: each pass's
//! time span (`DILIH_TEXTURE_STAGE_MS`, 250 unless set, which is per pass) is
//! cut to what the frame has left; what is not served waits for the next
//! frame, as past the per-pass span. A bake's pass (it samples at once and
//! cannot come back) is never cut. Ported from Darner's
//! `DARNER_TEXSPK_PASS_MS` (8 ms in its player; walking 39.4 -> 47.0 fps on
//! its bench; CREDITS.md).
//!
//! **Why** (AO232, camera turns): the texture pass on the lists' threads goes
//! from 5.2 ms a frame standing to 11-17 ms turning (`the texture pass per
//! frame` line), on the threads whose backlog the submitting thread waits for.
//!
//! **Live**: read once per pass as its span is set; a pass begun before a
//! change keeps its span.
//!
//! Line every 5 s (log target `dilih_gpu::draw::passcap`, while on): passes
//! cut short, of all, and the passes' ms a frame.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

static CAP_MS: crate::live::Switch = crate::live::Switch::new("DILIH_TEXTURE_PASS_FRAME_MS", crate::live::number);

static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
/// The frame's passes so far (ns).
static NANOS: AtomicU64 = AtomicU64::new(0);
/// For the line: passes, those cut, their ns, frames, since the last line.
static PASSES: AtomicU64 = AtomicU64::new(0);
static CUT: AtomicU64 = AtomicU64::new(0);
static ALL_NS: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LINE_MS: AtomicU64 = AtomicU64::new(0);

/// A pass's span under a cap of `cap_ms` a frame with `spent_ns` gone
/// already; and whether the cap cut it.
fn left(cap_ms: u64, spent_ns: u64, span: Duration) -> (Duration, bool) {
    let left = Duration::from_nanos((cap_ms * 1_000_000).saturating_sub(spent_ns));
    if left < span { (left, true) } else { (span, false) }
}

/// The span for a pass of `frame` that would have `span` (`required`: a
/// bake's, never cut).
pub(crate) fn span(frame: u64, span: Duration, required: bool) -> Duration {
    let cap = CAP_MS.get();
    if cap == 0 || required {
        return span;
    }
    if FRAME.swap(frame, Relaxed) != frame {
        NANOS.store(0, Relaxed);
        FRAMES.fetch_add(1, Relaxed);
    }
    PASSES.fetch_add(1, Relaxed);
    let (span, cut) = left(cap, NANOS.load(Relaxed), span);
    if cut {
        CUT.fetch_add(1, Relaxed);
    }
    span
}

/// A pass of `frame` (on a list's thread) took `took`.
pub(crate) fn spent(frame: u64, took: Duration) {
    let cap = CAP_MS.get();
    if cap == 0 {
        return;
    }
    let ns = took.as_nanos() as u64;
    if FRAME.load(Relaxed) == frame {
        NANOS.fetch_add(ns, Relaxed);
    }
    ALL_NS.fetch_add(ns, Relaxed);
    let now = crate::host::now_ms();
    let last = LINE_MS.load(Relaxed);
    if now.saturating_sub(last) >= 5000 && LINE_MS.compare_exchange(last, now, Relaxed, Relaxed).is_ok() && last != 0 {
        let frames = FRAMES.swap(0, Relaxed).max(1);
        tracing::info!(
            "{}",
            line(cap, CUT.swap(0, Relaxed), PASSES.swap(0, Relaxed), ALL_NS.swap(0, Relaxed) as f64 / 1e6 / frames as f64)
        );
    }
}

fn line(cap: u64, cut: u64, passes: u64, ms_a_frame: f64) -> String {
    format!(
        "texture passes a frame within {cap} ms (DILIH_TEXTURE_PASS_FRAME_MS: live): {cut} of {passes} passes cut short; \
         the passes {ms_a_frame:.1} ms a frame"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_gets_what_the_frame_has_left() {
        let ms = Duration::from_millis;
        assert_eq!(left(8, 0, ms(250)), (ms(8), true));
        assert_eq!(left(8, 3_000_000, ms(250)), (ms(5), true));
        assert_eq!(left(8, 9_000_000, ms(250)), (ms(0), true));
        assert_eq!(left(8, 0, ms(2)), (ms(2), false));
    }

    #[test]
    fn the_line_says_cuts_and_time() {
        assert_eq!(
            line(8, 3, 40, 7.26),
            "texture passes a frame within 8 ms (DILIH_TEXTURE_PASS_FRAME_MS: live): 3 of 40 passes cut short; the passes 7.3 ms a frame"
        );
    }
}
