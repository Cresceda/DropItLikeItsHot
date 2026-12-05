//! Card time of the structure builds (perf/card-3).
//!
//! **`DILIH_HW_RT_NO_COMPACT=1`** (live, off unless set): every BLAS and TLAS build leaves
//! out `ALLOW_COMPACTION`. The host never compacts a structure: the title's compaction copy
//! shares the built structure (`execute_copy`), and its compacted-size question is answered
//! with the size told at prebuild (`postbuild_answer`, a constant written on the card). So the
//! flag only makes the driver build a compactable layout and work out its compacted size, in
//! every one of the ~58 BLAS updates a frame (each rebuilt whole) and the title's builds
//! (run AO232: every update request carries the flag). Nothing the rays see changes.
//! Live: read at each build; a structure built either way is a valid one.
//!
//! **Updates of structures no top level names** (log only): of the title's BLAS update
//! requests, those whose structure no TLAS instance named in the last [`UNNAMED_FRAMES`]
//! frames (the card's marks, `BlasLru::complete`). Each is a whole rebuild that no ray can
//! reach until a top level names it again: the count says whether skipping them (with the
//! eviction's masking and rebuild when named again) is worth building.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION;

use crate::live::{Switch, one};

static NO_COMPACT: Switch = Switch::new("DILIH_HW_RT_NO_COMPACT", one);

/// Frames without a top level's mark after which an update counts as unnamed (well past the
/// marks' way back, a few frames).
pub(super) const UNNAMED_FRAMES: u64 = 16;

/// Since the last line: 0 builds that dropped `ALLOW_COMPACTION`, 1 update requests,
/// 2 of them unnamed, 3 of those never named at all.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `flags` as built: without `ALLOW_COMPACTION` when `on`.
pub(super) fn flags_of(flags: i32, on: bool) -> i32 {
    let compact = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0;
    if on && flags & compact != 0 { flags & !compact } else { flags }
}

/// [`flags_of`] by the switch; counted.
pub(super) fn build_flags(flags: i32) -> i32 {
    let out = flags_of(flags, NO_COMPACT.on());
    if out != flags {
        COUNTS[0].fetch_add(1, Relaxed);
    }
    out
}

/// Whether a structure last named by a top level at `named` (`None`: never) is unnamed at `now`.
pub(super) fn unnamed(named: Option<u64>, now: u64) -> bool {
    named.is_none_or(|f| f.saturating_add(UNNAMED_FRAMES) < now)
}

/// The title asked to update a BLAS last named at `named` (frame `now`).
pub(super) fn note_update(named: Option<u64>, now: u64) {
    COUNTS[1].fetch_add(1, Relaxed);
    if unnamed(named, now) {
        COUNTS[2].fetch_add(1, Relaxed);
        if named.is_none() {
            COUNTS[3].fetch_add(1, Relaxed);
        }
    }
}

/// The line, per frame since the last.
pub(super) fn line(frames: f64) {
    let [dropped, updates, unnamed, never] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames.max(1.0));
    tracing::info!(
        "native RT builds per frame: {dropped:.1} without ALLOW_COMPACTION (DILIH_HW_RT_NO_COMPACT {}); BLAS updates \
         {updates:.1}, of them {unnamed:.1} for structures no top level named in the last {UNNAMED_FRAMES} frames \
         ({never:.1} never named)",
        if NO_COMPACT.on() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE as UPDATE,
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE as TRACE,
    };

    #[test]
    fn compaction_left_out_only_when_on() {
        let compact = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0;
        let asked = TRACE.0 | UPDATE.0 | compact;
        assert_eq!(flags_of(asked, true), TRACE.0 | UPDATE.0);
        assert_eq!(flags_of(asked, false), asked);
        assert_eq!(flags_of(TRACE.0, true), TRACE.0);
    }

    #[test]
    fn unnamed_after_the_window() {
        assert!(unnamed(None, 0));
        assert!(!unnamed(Some(100), 100 + UNNAMED_FRAMES));
        assert!(unnamed(Some(100), 101 + UNNAMED_FRAMES));
        assert!(!unnamed(Some(200), 100));
    }
}
