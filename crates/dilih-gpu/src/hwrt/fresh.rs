//! `DILIH_HW_RT_TLAS_FRESH=1` (live, off by default): every top-level build gets a buffer of
//! its own instead of rebuilding the last one in place.
//!
//! Why: a trace binds the host top level found for the console structure when its list is
//! recorded ([`super::tlas_gpu_va`]), and lists are recorded on several threads in another order
//! than they run. A build recorded for the next frame can then rebuild, in place, the buffer a
//! trace of this frame (perhaps on another queue) still reads: that trace sees a structure half
//! built or already the next frame's. With the switch the build writes a new buffer and the
//! older one goes when no list keeps it (`retire_resource`). Cost: one buffer (4 MB or more)
//! made per top-level build until the lists in flight let the old ones go.
//!
//! Live: read at each top-level build. A frame half with and half without is a frame whose
//! builds half reuse their buffers, which is what the switch off does anyway.
//!
//! After Darner 3a7f6b9 (`DARNER_HW_RT_TLAS_FRESH`, trustno1-coder, after CodeFloe #343;
//! GPL-3.0-or-later; CREDITS.md).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::live::{Switch, one};

static FRESH: Switch = Switch::new("DILIH_HW_RT_TLAS_FRESH", one);

/// Top-level builds since the last line: 0 into a buffer of their own (the switch), 1 rebuilt in
/// place in the buffer they had.
static BUILDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether a top-level build is to get a new buffer now.
pub(super) fn on() -> bool {
    FRESH.on()
}

/// A top-level build took a new buffer for the switch (`fresh`) or was rebuilt in place.
pub(super) fn count(fresh: bool) {
    BUILDS[usize::from(!fresh)].fetch_add(1, Relaxed);
}

/// The counter line (with the other native RT lines), when the switch is on or was.
pub(super) fn line(frames: f64) {
    let [fresh, kept] = BUILDS.each_ref().map(|c| c.swap(0, Relaxed));
    if fresh > 0 || FRESH.on() {
        tracing::info!(
            "native RT top levels (DILIH_HW_RT_TLAS_FRESH={}): per frame {:.2} built into a buffer of their own, \
             {:.2} rebuilt in place",
            u8::from(FRESH.on()),
            fresh as f64 / frames.max(1.0),
            kept as f64 / frames.max(1.0),
        );
    }
}
