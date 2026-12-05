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
//! eviction's masking and rebuild when named again) is worth building. AO259: 0-1 of 170-360
//! a frame, not worth it.
//!
//! **Updates left out** (perf/rt-builds; live, off unless set; counted either way). A BLAS
//! update request the host leaves out keeps the structure it has (shown to top levels as
//! before): rays see it as it was one frame back. Only an update in place (its source its
//! destination), without size questions, for a structure shown now; those from another
//! address are counted, never left out. Per structure:
//! - **`DILIH_HW_RT_UPDATE_ONCE=1`**: a second update of a structure in the frame it was
//!   built for one is left out (later top levels of that frame get the first one's shape).
//! - **`DILIH_HW_RT_UPDATE_HALF=1`**: an update in the frame after one built is left out, so
//!   each moving structure is built every other frame (half start a frame later, by address,
//!   so the frames cost the same). Risk: shadows and reflections of what moves lag its
//!   picture by a frame every other frame.
//!
//! **`DILIH_HW_RT_TLAS_LEAN=1`** (live, off unless set): the remap's counts (32 bytes, two
//! transitions and a copy at every TLAS build, ~5 a frame) are copied back only 60 builds
//! before the line that reads them, and at it. Nothing the rays see changes.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION;

use crate::live::{Switch, one};

static NO_COMPACT: Switch = Switch::new("DILIH_HW_RT_NO_COMPACT", one);
static UPDATE_ONCE: Switch = Switch::new("DILIH_HW_RT_UPDATE_ONCE", one);
static UPDATE_HALF: Switch = Switch::new("DILIH_HW_RT_UPDATE_HALF", one);
static TLAS_LEAN: Switch = Switch::new("DILIH_HW_RT_TLAS_LEAN", one);

/// Per structure ([`skip_update`]'s key): the frame it was last built for an update.
static BUILT: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

/// Past this many structures [`BUILT`] starts again (each then builds its next update).
const BUILT_MOST: usize = 1 << 16;

/// Frames without a top level's mark after which an update counts as unnamed (well past the
/// marks' way back, a few frames).
pub(super) const UNNAMED_FRAMES: u64 = 16;

/// Since the last line: 0 builds that dropped `ALLOW_COMPACTION`, 1 update requests,
/// 2 of them unnamed, 3 of those never named at all; of the update requests looked at by
/// [`skip_update`]: 4 a second in the frame, 5 in the frame after a build, 6 left out,
/// 7 from another address (never left out); 8 TLAS count copies left out.
static COUNTS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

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

/// Of an update request at `frame` for the structure at `key` last built for one at
/// `built` (`None`: not known): `Some(0)` a second in the frame of that build, `Some(1)` in
/// the frame after (half of those not known start there, by address), `None` neither.
fn turn(built: Option<u64>, key: u64, frame: u64) -> Option<usize> {
    match built {
        Some(b) if b == frame => Some(0),
        Some(b) if b.saturating_add(1) == frame => Some(1),
        None if (key >> 8) & 1 == 1 => Some(1),
        _ => None,
    }
}

/// Whether the title's update request at `frame` for the structure at `key` is left out
/// (`may`: it can be, [`self`]; `in_place`: its source is `key`); noted either way.
pub(super) fn skip_update(key: u64, frame: u64, may: bool, in_place: bool) -> bool {
    if !in_place {
        COUNTS[7].fetch_add(1, Relaxed);
    }
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    let built = built.get_or_insert_with(HashMap::new);
    if built.len() >= BUILT_MOST {
        built.clear();
    }
    let last = built.get(&key).copied();
    let why = turn(last, key, frame);
    if let Some(w) = why {
        COUNTS[4 + w].fetch_add(1, Relaxed);
    }
    let skip = may && matches!((why, UPDATE_ONCE.on(), UPDATE_HALF.on()), (Some(0), true, _) | (Some(1), _, true));
    if skip {
        COUNTS[6].fetch_add(1, Relaxed);
        // Not known: as if built the frame before, so the next frame builds it.
        if last.is_none() {
            built.insert(key, frame.saturating_sub(1));
        }
    } else {
        built.insert(key, frame);
    }
    skip
}

/// Whether the TLAS build numbered `n` reads and copies back the remap's counts; the line
/// shows them at builds 1-5 and every 600th (the copy 60 builds before is done by then).
pub(super) fn tlas_counts_copy(n: u64) -> bool {
    let copy = !TLAS_LEAN.on() || n <= 5 || n.is_multiple_of(600) || n % 600 == 540;
    if !copy {
        COUNTS[8].fetch_add(1, Relaxed);
    }
    copy
}

/// The line, per frame since the last.
pub(super) fn line(frames: f64) {
    let [dropped, updates, unnamed, never, second, after, skipped, pairs, tlas] =
        COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames.max(1.0));
    let on = |s: &'static Switch| if s.on() { "on" } else { "off" };
    tracing::info!(
        "native RT builds per frame: {dropped:.1} without ALLOW_COMPACTION (DILIH_HW_RT_NO_COMPACT {}); BLAS updates \
         built {updates:.1}, of them {unnamed:.1} for structures no top level named in the last {UNNAMED_FRAMES} \
         frames ({never:.1} never named); update requests a second in the frame of a build {second:.1} \
         (DILIH_HW_RT_UPDATE_ONCE {}), in the frame after a build {after:.1} (DILIH_HW_RT_UPDATE_HALF {}), left out \
         {skipped:.1}; from another address (never left out) {pairs:.1}; TLAS count copies left out {tlas:.1} (DILIH_HW_RT_TLAS_LEAN {})",
        on(&NO_COMPACT),
        on(&UPDATE_ONCE),
        on(&UPDATE_HALF),
        on(&TLAS_LEAN),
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

    #[test]
    fn an_update_is_left_out_only_right_after_a_build_and_never_twice_running() {
        let (even, odd) = (0x1000, 0x1100);
        assert_eq!(turn(None, even, 10), None);
        assert_eq!(turn(None, odd, 10), Some(1));
        assert_eq!(turn(Some(10), even, 10), Some(0));
        assert_eq!(turn(Some(10), even, 11), Some(1));
        assert_eq!(turn(Some(10), even, 12), None);
        assert_eq!(turn(Some(9), odd, 12), None);
        // Left out with `skip_update`'s note: a frame not known is taken as built the frame before.
        assert_eq!(turn(Some(9), odd, 10), Some(1));
        assert_eq!(turn(Some(9), odd, 11), None);
    }

    #[test]
    fn the_tlas_counts_are_copied_for_every_line() {
        crate::live::set_for_test("DILIH_HW_RT_TLAS_LEAN", Some("1"));
        assert!(TLAS_LEAN.on());
        for n in [1, 5, 540, 600, 1140, 1200] {
            assert!(tlas_counts_copy(n), "{n}");
        }
        assert!(!tlas_counts_copy(6) && !tlas_counts_copy(599));
        crate::live::set_for_test("DILIH_HW_RT_TLAS_LEAN", None);
        assert!(tlas_counts_copy(6));
    }
}
