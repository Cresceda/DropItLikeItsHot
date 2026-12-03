//! Depth textures written whole get no copy from their twin first
//! (`DILIH_TWIN_WHOLE`, on unless `0`).
//!
//! A depth texture shaders also write has a colour twin (`crate::resource`
//! `twin`): before any use of the depth texture, what shaders wrote to the
//! twin is copied into it (`crate::host::HostList::twin_use`, or the list's
//! prelude when the list uses it as it finds it). Clears and copies counted
//! as such uses too, so a full clear of the depth target after a compute pass
//! wrote its twin (or a copy over all of it) was preceded by a copy of the
//! whole twin into it that the clear then overwrote: a full-screen texture
//! copied for nothing, on the card, each time.
//!
//! Now such a write names what it overwrites ([`overwriting`]), and the use
//! records no copy and asks the prelude for none when that covers all the
//! twin's copy would write ([`covers`]): the depth plane for a twin copied
//! whole, the stencil plane for a stencil twin (copied through a buffer). A
//! twin drawn into a depth plane by a pass of ours is left as it was. The
//! twin is then behind, as after any write of the depth texture.
//!
//! A write counts as whole only when it covers every subresource: a clear
//! without rectangles of a texture of one level and one layer
//! ([`clear_mask`]), or a copy of the whole resource from another texture.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What a write overwrites whole: the depth plane, the stencil plane.
pub(crate) const DEPTH: u8 = 1;
pub(crate) const STENCIL: u8 = 2;
pub(crate) const ALL: u8 = DEPTH | STENCIL;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_TWIN_WHOLE"))
}

thread_local! {
    /// The planes the use being recorded overwrites whole (0: none).
    static WHOLE: Cell<u8> = const { Cell::new(0) };
}

/// Since the start: copies from the twin left out, prelude copies not asked.
static SPARED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Runs `use_it` (a use of a depth texture: `twin_use`) as a write that
/// overwrites the planes `mask` whole.
pub(crate) fn overwriting<R>(mask: u8, use_it: impl FnOnce() -> R) -> R {
    let was = WHOLE.replace(if on() { mask } else { 0 });
    let r = use_it();
    WHOLE.set(was);
    r
}

/// Whether the use being recorded overwrites all a copy from the twin would
/// write: the stencil plane for a stencil twin, else the depth plane.
pub(crate) fn covers(stencil_twin: bool) -> bool {
    mask_covers(WHOLE.get(), stencil_twin)
}

fn mask_covers(mask: u8, stencil_twin: bool) -> bool {
    let plane = if stencil_twin { STENCIL } else { DEPTH };
    mask & plane != 0
}

/// The planes a clear of the depth target overwrites whole: its flags
/// (depth 1, stencil 2) when it has no rectangles and the texture one level
/// and one layer, else none.
pub(crate) fn clear_mask(flags: u32, rects: bool, levels: u16, layers: u16) -> u8 {
    if rects || levels != 1 || layers != 1 { 0 } else { (flags & u32::from(ALL)) as u8 }
}

/// A use that overwrote the depth texture whole left out a copy from the
/// twin (`copied`) or a prelude's copy (`asked`).
pub(crate) fn spared(copied: bool, asked: bool) {
    if copied {
        SPARED[0].fetch_add(1, Relaxed);
    }
    if asked {
        SPARED[1].fetch_add(1, Relaxed);
    }
    let n = SPARED[0].load(Relaxed) + SPARED[1].load(Relaxed);
    if (copied || asked) && n.is_power_of_two() {
        tracing::info!(
            "depth textures written whole, since the start (DILIH_TWIN_WHOLE=1): {} copies from their twin left out, \
             {} prelude copies not asked",
            SPARED[0].load(Relaxed),
            SPARED[1].load(Relaxed)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clear_is_whole_without_rectangles_of_one_level_and_layer() {
        assert_eq!(clear_mask(1, false, 1, 1), DEPTH);
        assert_eq!(clear_mask(3, false, 1, 1), ALL);
        assert_eq!(clear_mask(2, false, 1, 1), STENCIL);
        assert_eq!(clear_mask(3, true, 1, 1), 0);
        assert_eq!(clear_mask(3, false, 2, 1), 0);
        assert_eq!(clear_mask(3, false, 1, 6), 0);
        assert_eq!(clear_mask(0xff, false, 1, 1), ALL);
    }

    #[test]
    fn the_plane_the_twin_copy_writes_must_be_overwritten() {
        assert!(mask_covers(DEPTH, false));
        assert!(!mask_covers(DEPTH, true));
        assert!(mask_covers(STENCIL, true));
        assert!(!mask_covers(STENCIL, false));
        assert!(mask_covers(ALL, true) && mask_covers(ALL, false));
        assert!(!mask_covers(0, false) && !mask_covers(0, true));
    }

    #[test]
    fn the_mask_holds_only_inside_the_use() {
        assert!(!covers(false));
        let inside = overwriting(ALL, || covers(false) && covers(true));
        assert_eq!(inside, on());
        assert!(!covers(false));
        overwriting(DEPTH, || overwriting(0, || assert!(!covers(false))));
    }
}
