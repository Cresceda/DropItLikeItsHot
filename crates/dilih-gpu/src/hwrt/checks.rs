//! (After jaxe, eikkapine/jaxe, GPL-3.0; rewritten here) Three checks of what the title hands
//! the native RT builder, each behind a switch of its own, off by default and live (each is read
//! where the title's call is taken apart, so a change applies from the next call on; a structure
//! built before keeps what it was given until the title builds it again):
//!
//! - `DILIH_HW_RT_POINTER_TLAS_SKIP=1`: a top-level build whose instances come as an array of
//!   pointers (`ARRAY_OF_POINTERS`) is not built. The instance remap reads 64-byte instances one
//!   after the other from the address given, so pointers read as instances are garbage transforms
//!   and BLAS addresses. Skipped, the address keeps the top level it had (or none: every ray
//!   misses), as on jaxe.
//! - `DILIH_HW_RT_AABB_STRIDE=1`: a box (procedural) geometry is given to DXR only with a stride
//!   DXR takes ([`stride_ok`]: 0, packed 24-byte boxes, or a multiple of 8 that holds a box), and
//!   the title memory asked of the shadow ends with the last box ([`span`]) instead of a whole
//!   stride past it. Stride 0 is given to DXR as 24 (jaxe passes the 0 on, which DXR reads as every
//!   box at the first one's address). Off, as before: a stride under 24 (0 too) is refused, any
//!   other given as it is, and `count * stride` bytes asked.
//! - `DILIH_HW_RT_COPY_MODES=1`: a structure copy of a mode other than clone (0) and compact (1)
//!   (visualization decode 2, serialize 3, deserialize 4) is not done ([`copy_mode_done`]). Off,
//!   as before: every mode shares the source's structure with the destination, which for a
//!   serialize then deserialize happens to carry the structure through the blob's address.
//!
//! What they found, since the start, is one line of the 5 s report ([`report`], in
//! `native RT checks`), counted whether the switches are on or not.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The bytes of one box (`D3D12_RAYTRACING_AABB`: six floats).
const BOX: u64 = 24;

/// Since the start: 0 top-level builds of instances by pointer, 1 of them skipped; 2 box
/// geometries given to a build, 3 with stride 0, 4 with a stride over a box but not a multiple
/// of 8, 5 with a stride under a box (not 0), 6 refused by the check that the old one would have
/// given, 7 given by the check that the old one refused; 8..=11 structure copies of mode 2, 3, 4
/// and any higher mode, 12 of them not done.
pub(super) static CHECKS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// `DILIH_HW_RT_POINTER_TLAS_SKIP=1`.
fn pointer_tlas_skip() -> bool {
    static ON: crate::live::Switch =
        crate::live::Switch::new("DILIH_HW_RT_POINTER_TLAS_SKIP", crate::live::unless_zero);
    ON.on()
}

/// `DILIH_HW_RT_AABB_STRIDE=1`.
fn aabb_stride() -> bool {
    static ON: crate::live::Switch =
        crate::live::Switch::new("DILIH_HW_RT_AABB_STRIDE", crate::live::unless_zero);
    ON.on()
}

/// `DILIH_HW_RT_COPY_MODES=1`.
fn copy_modes() -> bool {
    static ON: crate::live::Switch =
        crate::live::Switch::new("DILIH_HW_RT_COPY_MODES", crate::live::one);
    ON.on()
}

/// Whether a build of `kind` (0 top level) with instances in `layout` (1: array of pointers) is
/// left out ([`pointer_tlas_skip`]); counted.
pub(super) fn skip_build(kind: u32, layout: u32) -> bool {
    skip_build_with(kind, layout, pointer_tlas_skip())
}

fn skip_build_with(kind: u32, layout: u32, on: bool) -> bool {
    if kind != 0 || layout == 0 {
        return false;
    }
    CHECKS[0].fetch_add(1, Relaxed);
    if on {
        CHECKS[1].fetch_add(1, Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "native RT: a top level of instances by pointer (ARRAY_OF_POINTERS) is not built \
                 (DILIH_HW_RT_POINTER_TLAS_SKIP=1)"
            );
        });
    }
    on
}

/// Whether DXR takes `stride` for boxes: 0 (packed), or a multiple of 8 that holds a box.
fn stride_ok(stride: u64) -> bool {
    stride == 0 || (stride >= BOX && stride.is_multiple_of(8))
}

/// The title bytes `count` boxes `stride` apart take, from the first box's start to the last
/// one's end (stride 0: packed); `None` for no boxes or a span past `u64`.
fn span(count: u64, stride: u64) -> Option<u64> {
    let last = count.checked_sub(1)?;
    last.checked_mul(if stride == 0 { BOX } else { stride })?
        .checked_add(BOX)
}

/// A box geometry of `count` boxes `stride` apart: the title bytes to ask of the shadow and the
/// stride to give DXR, or `None` when it is given inactive ([`aabb_stride`]); counted.
pub(super) fn aabb_layout(count: u64, stride: u64) -> Option<(u64, u64)> {
    aabb_layout_with(count, stride, aabb_stride())
}

fn aabb_layout_with(count: u64, stride: u64, on: bool) -> Option<(u64, u64)> {
    CHECKS[2].fetch_add(1, Relaxed);
    let class = match stride {
        0 => Some(3),
        s if s < BOX => Some(5),
        s if !s.is_multiple_of(8) => Some(4),
        _ => None,
    };
    if let Some(k) = class {
        CHECKS[k].fetch_add(1, Relaxed);
    }
    let old = (count != 0 && stride >= BOX).then(|| (count.saturating_mul(stride), stride));
    if !on {
        return old;
    }
    let new = if stride_ok(stride) {
        span(count, stride).map(|bytes| (bytes, stride.max(BOX)))
    } else {
        None
    };
    match (old.is_some(), new.is_some()) {
        (true, false) => CHECKS[6].fetch_add(1, Relaxed),
        (false, true) => CHECKS[7].fetch_add(1, Relaxed),
        _ => 0,
    };
    new
}

/// A copy mode this path does: clone (0) and compact (1), both by sharing the source's structure.
fn copy_mode_done(mode: u32) -> bool {
    matches!(mode, 0 | 1)
}

/// Whether a structure copy of `mode` is left out ([`copy_modes`]); counted.
pub(super) fn refuse_copy(mode: u32) -> bool {
    refuse_copy_with(mode, copy_modes())
}

fn refuse_copy_with(mode: u32, on: bool) -> bool {
    if copy_mode_done(mode) {
        return false;
    }
    CHECKS[8 + (mode.min(5) - 2) as usize].fetch_add(1, Relaxed);
    if on {
        CHECKS[12].fetch_add(1, Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(mode, "native RT: a structure copy of a mode other than clone and compact is not done (DILIH_HW_RT_COPY_MODES=1)");
        });
    }
    on
}

/// The 5 s line's text.
pub(super) fn report() -> String {
    let c = |i: usize| CHECKS[i].load(Relaxed);
    let state = |on: bool| if on { "on" } else { "off" };
    format!(
        "native RT checks (after jaxe), since the start: top levels of instances by pointer {} \
         (DILIH_HW_RT_POINTER_TLAS_SKIP {}: skipped {}); box geometries {}: stride 0 {}, not a multiple of 8 {}, \
         under a box {} (DILIH_HW_RT_AABB_STRIDE {}: refused {} that went before, given {} refused before); \
         structure copies of another mode: decode {}, serialize {}, deserialize {}, other {} \
         (DILIH_HW_RT_COPY_MODES {}: not done {})",
        c(0),
        state(pointer_tlas_skip()),
        c(1),
        c(2),
        c(3),
        c(4),
        c(5),
        state(aabb_stride()),
        c(6),
        c(7),
        c(8),
        c(9),
        c(10),
        c(11),
        state(copy_modes()),
        c(12),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_top_level_by_pointer_is_skipped_and_only_with_the_switch() {
        assert!(!skip_build_with(0, 0, true), "an array of instances");
        assert!(
            !skip_build_with(1, 1, true),
            "a bottom level of geometries by pointer"
        );
        assert!(skip_build_with(0, 1, true));
        assert!(!skip_build_with(0, 1, false), "off: built as before");
    }

    #[test]
    fn strides_dxr_takes() {
        assert!(stride_ok(0), "packed");
        assert!(stride_ok(24) && stride_ok(32) && stride_ok(64));
        assert!(!stride_ok(8) && !stride_ok(16), "under a box");
        assert!(!stride_ok(28) && !stride_ok(36), "not a multiple of 8");
    }

    #[test]
    fn a_box_span_ends_with_the_last_box() {
        assert_eq!(span(0, 24), None, "no boxes");
        assert_eq!(span(1, 64), Some(24), "one box, whatever the stride");
        assert_eq!(span(2, 64), Some(88), "boxes at 0 and 64");
        assert_eq!(span(3, 0), Some(72), "packed");
        assert_eq!(span(3, 24), Some(72));
        assert_eq!(
            span(64, 64),
            Some(63 * 64 + 24),
            "the last box ends inside a 4 KiB buffer"
        );
        assert_eq!(span(u64::MAX, 32), None, "overflow");
        assert_eq!(span(2, u64::MAX - 8), None, "overflow at the end");
    }

    #[test]
    fn box_layouts_with_and_without_the_check() {
        // Off: as before.
        assert_eq!(
            aabb_layout_with(2, 64, false),
            Some((128, 64)),
            "a whole stride past the last box"
        );
        assert_eq!(
            aabb_layout_with(2, 28, false),
            Some((56, 28)),
            "an odd stride went to DXR"
        );
        assert_eq!(aabb_layout_with(3, 0, false), None, "packed refused");
        assert_eq!(aabb_layout_with(0, 24, false), None);
        // On.
        assert_eq!(aabb_layout_with(2, 64, true), Some((88, 64)));
        assert_eq!(
            aabb_layout_with(2, 28, true),
            None,
            "DXR wants a multiple of 8"
        );
        assert_eq!(
            aabb_layout_with(3, 0, true),
            Some((72, 24)),
            "packed, given DXR as 24"
        );
        assert_eq!(aabb_layout_with(2, 16, true), None, "under a box");
        assert_eq!(aabb_layout_with(0, 24, true), None, "no boxes");
    }

    #[test]
    fn only_clone_and_compact_copies_are_done_with_the_switch() {
        for mode in [0, 1] {
            assert!(!refuse_copy_with(mode, true), "mode {mode}");
        }
        for mode in [2, 3, 4, 9] {
            assert!(refuse_copy_with(mode, true), "mode {mode}");
            assert!(
                !refuse_copy_with(mode, false),
                "off: mode {mode} shared as before"
            );
        }
    }
}
