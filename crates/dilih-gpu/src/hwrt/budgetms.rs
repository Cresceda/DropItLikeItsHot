//! **`DILIH_HW_RT_BUILD_BUDGET_MS=<ms>`** (live, off unless set; perf/rt-budget): the BLAS
//! builds and rehydrates a frame gives the card, bounded by their estimated card time as
//! well as by the frame budget's counts and bytes (`Budget`). AO270: single runs of BLAS
//! builds up to 10.6 ms and of updates up to 9.3 ms (new geometry coming into view), against
//! ~1.2 ms a frame on average: pan stutter.
//!
//! - A build's cost: [`FIXED_US`] plus its primitives (triangles, boxes) at
//!   **`DILIH_HW_RT_BUILD_NS_PER_PRIM`** ns each (live; [`NS_PER_PRIM`] unless set). The
//!   line gives the estimate a frame gave beside psoprof's measured `native RT BLAS builds`
//!   and `updates`: their ratio calibrates it.
//! - What does not fit waits for the next frames, oldest first (the backlog); until built,
//!   instances naming it are masked: a new object is briefly without RT shadows and
//!   reflections. A rebuild never shows the old structure meanwhile (masked too), so a
//!   resized or re-topologised mesh is never traced stale.
//! - Updates of structures in use are always given (counted against the frame's estimate):
//!   masking them would blink what moves; the new builds wait instead.
//! - A build whose only postbuild questions are sizes is no longer forced past the budget:
//!   the sizes are answered now (the size told at prebuild) and the build waits. A copy of
//!   a structure still waiting moves its request to the copy's address instead of forcing
//!   the build.
//! - At least one build is still given each frame, whatever its estimate.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{OwnedBuild, OwnedGeometry};
use crate::live::{Switch, number};

/// The budget in µs (0 off) from milliseconds as text (`2`, `1.5`).
fn ms_as_us(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map_or(0, |ms| (ms * 1000.0) as u64)
}

static BUDGET_MS: Switch = Switch::new("DILIH_HW_RT_BUILD_BUDGET_MS", ms_as_us);
static NS: Switch = Switch::new("DILIH_HW_RT_BUILD_NS_PER_PRIM", number);

/// Card time of a build whatever its size, µs (launch, barrier share, its sanitising copies).
const FIXED_US: u64 = 5;
/// Card time per primitive, ns, unless `DILIH_HW_RT_BUILD_NS_PER_PRIM` says (a fast-trace
/// build at ~200 M triangles a second).
const NS_PER_PRIM: u64 = 5;

/// The frame's cap in µs; 0: off.
pub(super) fn cap_us() -> u64 {
    BUDGET_MS.get()
}

/// The primitives of `b`.
fn prims(b: &OwnedBuild) -> u64 {
    b.geometries
        .iter()
        .map(|g| match *g {
            OwnedGeometry::Triangles { index_count, vertex_count, .. } => {
                u64::from(if index_count > 0 { index_count } else { vertex_count }) / 3
            }
            OwnedGeometry::Aabbs { count, .. } => count,
        })
        .sum()
}

/// The estimated card time of building `b`, µs.
pub(super) fn cost_us(b: &OwnedBuild) -> u64 {
    let ns = match NS.get() {
        0 => NS_PER_PRIM,
        n => n,
    };
    FIXED_US + prims(b).saturating_mul(ns) / 1000
}

/// Since the last line: 0 frames, 1 their estimated µs given, 2 the most µs one frame gave,
/// 3 builds deferred by the estimate, 4 of them with their sizes answered first, 5 copies
/// that moved a waiting request, 6 updates given past the estimate, 7 the most frames one
/// waited until given.
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Waiting structures: the frame each started to wait.
static SINCE: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

fn since<R>(f: impl FnOnce(&mut HashMap<u64, u64>) -> R) -> R {
    let mut m = SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(HashMap::new);
    // Keys the title freed while waiting are never given: start again past this.
    if m.len() > 1 << 16 {
        m.clear();
    }
    f(m)
}

/// A frame ended having given an estimated `us`.
pub(super) fn frame_done(us: u64) {
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(us, Relaxed);
    COUNTS[2].fetch_max(us, Relaxed);
}

/// `key` waits from `frame` (deferred by the estimate when `by_ms`; `answered`: its sizes
/// answered first).
pub(super) fn deferred(key: u64, frame: u64, by_ms: bool, answered: bool) {
    if by_ms {
        COUNTS[3].fetch_add(1, Relaxed);
    }
    if answered {
        COUNTS[4].fetch_add(1, Relaxed);
    }
    since(|m| {
        m.entry(key).or_insert(frame);
    });
}

/// `keys` left the backlog at `frame`.
pub(super) fn given(keys: &[u64], frame: u64) {
    since(|m| {
        for k in keys {
            if let Some(f) = m.remove(k) {
                COUNTS[7].fetch_max(frame.saturating_sub(f), Relaxed);
            }
        }
    });
}

/// The waiting request at `src` moved to `dest` (a copy).
pub(super) fn moved(dest: u64, src: u64) {
    COUNTS[5].fetch_add(1, Relaxed);
    since(|m| {
        if let Some(f) = m.remove(&src) {
            m.insert(dest, f);
        }
    });
}

/// An update given past the estimate.
pub(super) fn update_given() {
    COUNTS[6].fetch_add(1, Relaxed);
}

/// The line, with the backlog's oldest at `now`.
pub(super) fn line(now: u64) {
    let [frames, us, most, by_ms, answered, moves, updates, age] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let oldest = since(|m| m.values().map(|&f| now.saturating_sub(f)).max().unwrap_or(0));
    let per = |n: u64| n as f64 / frames.max(1) as f64;
    tracing::info!(
        "native RT build budget (DILIH_HW_RT_BUILD_BUDGET_MS {:.2}, {} ns a primitive): estimated card time given \
         {:.2} ms a frame, the most {:.2} ms; builds deferred by it {by_ms} ({answered} with their sizes answered \
         first), copies that moved a waiting build {moves}, updates given past it {updates}; the longest wait given \
         {age} frames, the oldest waiting {oldest} frames",
        cap_us() as f64 / 1000.0,
        match NS.get() {
            0 => NS_PER_PRIM,
            n => n,
        },
        per(us) / 1000.0,
        most as f64 / 1000.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri(index_count: u32, vertex_count: u32) -> OwnedGeometry {
        OwnedGeometry::Triangles {
            flags: 0,
            transform3x4: 0,
            index_format: 0,
            vertex_format: 0,
            index_count,
            vertex_count,
            index_buffer: 0,
            vertex_buffer: 0,
            vertex_stride: 12,
            recorded_tx: None,
        }
    }

    #[test]
    fn milliseconds_read_as_microseconds_and_nonsense_is_off() {
        assert_eq!(ms_as_us(Some("2")), 2000);
        assert_eq!(ms_as_us(Some(" 1.5 ")), 1500);
        for t in [None, Some(""), Some("0"), Some("-1"), Some("x"), Some("NaN")] {
            assert_eq!(ms_as_us(t), 0, "{t:?}");
        }
    }

    #[test]
    fn a_build_costs_its_primitives() {
        let b = OwnedBuild {
            dest_va: 0x1000,
            source_va: 0,
            is_tlas: false,
            is_rehydrate: false,
            flags: 0,
            num_descs: 3,
            instance_descs_va: 0,
            geometries: vec![
                tri(3000, 10),
                tri(0, 600),
                OwnedGeometry::Aabbs { flags: 0, count: 100, start_address: 0, stride: 24 },
            ],
            postbuild: Vec::new(),
        };
        assert_eq!(prims(&b), 1000 + 200 + 100);
        assert_eq!(cost_us(&b), FIXED_US + 1300 * NS_PER_PRIM / 1000);
    }

    #[test]
    fn the_longest_wait_follows_a_moved_request() {
        deferred(0xA000, 10, true, false);
        moved(0xB000, 0xA000);
        given(&[0xB000], 13);
        assert!(COUNTS[7].load(Relaxed) >= 3);
        assert!(since(|m| !m.contains_key(&0xA000) && !m.contains_key(&0xB000)));
    }
}
