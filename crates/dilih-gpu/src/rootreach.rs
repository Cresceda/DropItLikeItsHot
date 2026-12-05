//! (`DILIH_ROOT_REACH`, live; on by default, `=0` off) Root views near their cell's end read
//! past it.
//!
//! A root shader resource view gives no length, so the window of title memory it reads ends
//! with its 4 MiB cell (`crate::shadow`; with `DILIH_WINDOW_TAILS` too). The title binds each
//! mesh's vertex block that way and the block's streams (positions, normals, texture
//! coordinates) lie up to megabytes apart: a block that begins near the cell's end has its
//! later streams past the window, and the bounded view reads zeros there. The mesh is drawn
//! with triangles to its origin and no normals or texture coordinates: untextured or missing
//! car bodies. Darner found it (`DARNER_WINDOW_REACH_KB`, darner-src `shadow.rs`; the same in
//! Tidewalk): one captured frame had 3,613 such views, a van's 1.1 MB block began 128 KiB
//! below the line, and the longest stream offset seen was 2.4 MB.
//!
//! Here a root view with less than the reach left in its cell asks with the reach as its
//! length, so its window runs into the next cell. Views further from the line, and views
//! inside a title buffer (whose copy is the buffer's), ask as before.
//!
//! - unset, `1` or `on`: 2 MiB of reach. A number of KiB, a multiple of 64 up to 4096: that
//!   reach. `0`: off, as before.
//!
//! The cost: a near-line view's window is longer by up to the reach (more copied and compared
//! per frame), and memory past the line lies in two windows (the cell's and the longer one):
//! what a shader writes through one reaches the other only through title memory. Vertex
//! blocks are read, not written, by the draws that bind them this way.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::live::Switch;

/// The reach in bytes; 0 off.
static ROOT_REACH: Switch = Switch::new("DILIH_ROOT_REACH", reach_of);

/// The cell an ask without a length reads to the end of (`shadow::WINDOW`).
const CELL: u64 = 4 << 20;
/// The reach unless the switch says other.
const DEFAULT: u64 = 2 << 20;

fn reach_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        None | Some("" | "1" | "on") => DEFAULT,
        Some(kb) => match kb.parse::<u64>() {
            Ok(kb) if kb.is_multiple_of(64) && kb <= 4096 => kb << 10,
            _ => DEFAULT,
        },
    }
}

/// Since the last line: root views given the reach, bytes of reach added.
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The bytes a root view at `address` has left in its cell, if fewer than `reach`.
fn short_of(address: u64, reach: u64) -> Option<u64> {
    let left = CELL - (address & (CELL - 1));
    (left < reach).then_some(left)
}

/// The length a root view at `address` asks with: the reach when the view lies nearer its
/// cell's end than that and not in a title buffer; else 1 (no length, as before).
pub(crate) fn len(address: u64) -> u64 {
    let reach = ROOT_REACH.get();
    let Some(left) = short_of(address, reach) else {
        return 1;
    };
    if crate::shadow::in_buffer(address, 1).is_some() {
        return 1;
    }
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    COUNTS[1].fetch_add(reach - left, Ordering::Relaxed);
    reach
}

/// For the frame lines.
pub(crate) fn line(frames: f64) {
    let v: [u64; 2] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if v[0] == 0 {
        return;
    }
    let f = frames.max(1.0);
    tracing::info!(
        target: "dilih_gpu::host",
        "root views near their 4 MiB cell's end given {} KiB of reach past it (DILIH_ROOT_REACH; =0 off: their \
         vertex streams past the line read zeros) per frame: {:.1}, {:.1} MB more reach",
        ROOT_REACH.get() >> 10,
        v[0] as f64 / f,
        v[1] as f64 / f / 1e6,
    );
}

#[cfg(test)]
mod tests {
    use super::{CELL, DEFAULT, reach_of, short_of};

    #[test]
    fn the_switch_is_on_unless_0() {
        assert_eq!(reach_of(None), DEFAULT);
        assert_eq!(reach_of(Some("1")), DEFAULT);
        assert_eq!(reach_of(Some("0")), 0);
        assert_eq!(reach_of(Some("1024")), 1 << 20);
        assert_eq!(reach_of(Some(" 4096 ")), 4 << 20);
        for odd in ["100", "8192", "x"] {
            assert_eq!(reach_of(Some(odd)), DEFAULT, "{odd}");
        }
    }

    /// Only a view with less than the reach left in its cell is short; off (0), none is.
    #[test]
    fn a_view_near_the_line_is_short_of_the_reach() {
        let cell = 0xd_1200_0000;
        assert_eq!(short_of(cell, DEFAULT), None);
        assert_eq!(short_of(cell + CELL - DEFAULT, DEFAULT), None);
        assert_eq!(
            short_of(cell + CELL - DEFAULT + 16, DEFAULT),
            Some(DEFAULT - 16)
        );
        // Darner's van: 128 KiB below the line.
        assert_eq!(
            short_of(cell + CELL - (128 << 10), DEFAULT),
            Some(128 << 10)
        );
        assert_eq!(short_of(cell + CELL - 16, 0), None);
    }
}
