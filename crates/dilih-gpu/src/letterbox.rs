//! Diagnostic: when the title's large viewports change shape (the idle
//! camera's letterbox bars), with the frame and the viewport.
//!
//! Runs AO15a and AO15b: the character's arms went black, and parts of the
//! house, around the title's idle camera (letterboxed shots shown when the pad
//! is left alone). The viewports and scissors go to the host as the title sets
//! them (`crate::draw::viewports`), so a letterboxed pass draws where the
//! title asks; this line shows in a run when the letterbox comes and goes and
//! what the passes' viewports were, so the black can be set against it (and
//! against the bake lines of `crate::bakemap`).
//!
//! Counted for the frame's own passes alone ([`counted`]): viewports at least
//! [`WIDE`] pixels wide, wider than tall by [`ASPECT`] (not the decoration
//! bake's square 1024x1024 atlas tiles at y = 1024, 2048, 3072, which run
//! AO17 named letterboxed), and as wide as the widest such viewport seen (the
//! frame's target). A thread compares with the last viewport it saw before
//! taking any lock. Off with `DILIH_LETTERBOX_LINE=0`.

use std::sync::Mutex;

/// The narrowest viewport counted.
pub(crate) const WIDE: f32 = 1024.0;

/// How much wider than tall a counted viewport is at least.
pub(crate) const ASPECT: f32 = 1.2;

/// Whether a viewport `width` x `height` is one of the frame's own passes,
/// with `widest` the widest counted so far (0: none yet).
pub(crate) fn counted(width: f32, height: f32, widest: f32) -> bool {
    width >= WIDE && width >= height * ASPECT && width >= widest
}

/// Distinct viewports said at most.
const MOST_SHAPES: usize = 64;

/// Changes between full and letterboxed said at most.
const MOST_CHANGES: u64 = 64;

/// A large viewport's shape against the tallest seen at its width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// From the top, as tall as the tallest of its width.
    Full,
    /// Shorter than the tallest of its width, or below the top: bars.
    Letterboxed,
}

/// `(x, y, width, height)` against `tallest` (the tallest height seen at that
/// width, this one counted): letterboxed when it starts below the top or is
/// shorter by more than a pixel.
pub(crate) fn shape(v: (f32, f32, f32, f32), tallest: f32) -> Shape {
    let (_, y, _, h) = v;
    if y >= 1.0 || h + 1.0 < tallest { Shape::Letterboxed } else { Shape::Full }
}

/// `DILIH_LETTERBOX_LINE` (on unless `0`).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_LETTERBOX_LINE"))
}

/// What has been seen: the tallest height by width, the distinct viewports
/// said, the shape of the last, and changes said.
struct Seen {
    widest: f32,
    tallest: Vec<(u32, f32)>,
    shapes: Vec<[u32; 4]>,
    last: Option<Shape>,
    changes: u64,
}

static SEEN: Mutex<Seen> = Mutex::new(Seen { widest: 0.0, tallest: Vec::new(), shapes: Vec::new(), last: None, changes: 0 });

thread_local! {
    /// The last large viewport this thread passed on, as bits.
    static LAST: std::cell::Cell<[u32; 4]> = const { std::cell::Cell::new([0; 4]) };
}

/// The title set viewport `(x, y, width, height)` first in a call.
pub(crate) fn viewport(x: f32, y: f32, width: f32, height: f32) {
    if width < WIDE || !on() {
        return;
    }
    let bits = [x.to_bits(), y.to_bits(), width.to_bits(), height.to_bits()];
    if LAST.get() == bits {
        return;
    }
    LAST.set(bits);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !counted(width, height, seen.widest) {
        return;
    }
    seen.widest = width;
    let w = width as u32;
    let tallest = match seen.tallest.iter_mut().find(|(at, _)| *at == w) {
        Some((_, t)) => {
            *t = t.max(height);
            *t
        }
        None => {
            seen.tallest.push((w, height));
            height
        }
    };
    let now = shape((x, y, width, height), tallest);
    let frame = crate::frame::current();
    if seen.shapes.len() < MOST_SHAPES && !seen.shapes.contains(&bits) {
        seen.shapes.push(bits);
        tracing::info!(frame, x, y, width, height, tallest, shape = ?now, "a large viewport of the title, not seen before (DILIH_LETTERBOX_LINE)");
    }
    if seen.last.is_some_and(|was| was != now) && seen.changes < MOST_CHANGES {
        seen.changes += 1;
        tracing::info!(
            frame,
            x,
            y,
            width,
            height,
            tallest,
            shape = ?now,
            change = seen.changes,
            "the title's large viewports changed shape (letterbox bars came or went; DILIH_LETTERBOX_LINE)"
        );
    }
    seen.last = Some(now);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewport_below_the_top_or_shorter_is_letterboxed() {
        assert_eq!(shape((0.0, 0.0, 2560.0, 1440.0), 1440.0), Shape::Full);
        assert_eq!(shape((0.0, 0.0, 2560.0, 1439.5), 1440.0), Shape::Full);
        assert_eq!(shape((0.0, 180.0, 2560.0, 1080.0), 1440.0), Shape::Letterboxed);
        assert_eq!(shape((0.0, 0.0, 2560.0, 1080.0), 1440.0), Shape::Letterboxed);
        assert_eq!(shape((0.0, 2.0, 2560.0, 1440.0), 1440.0), Shape::Letterboxed);
    }

    #[test]
    fn only_the_frames_own_wide_viewports_are_counted() {
        // The bake's square atlas tiles, before and after the frame's target was seen.
        assert!(!counted(1024.0, 1024.0, 0.0));
        assert!(!counted(1024.0, 1024.0, 2560.0));
        assert!(counted(2560.0, 1440.0, 0.0));
        assert!(counted(2560.0, 1080.0, 2560.0));
        // Narrower than the frame's target: a smaller pass.
        assert!(!counted(1280.0, 720.0, 2560.0));
        // Too narrow at all.
        assert!(!counted(960.0, 540.0, 0.0));
    }

    #[test]
    fn small_viewports_are_not_counted() {
        viewport(0.0, 0.0, 512.0, 512.0);
        assert_eq!(LAST.get(), [0; 4]);
        viewport(0.0, 0.0, 2560.0, 1440.0);
        assert_eq!(LAST.get()[2], 2560.0f32.to_bits());
    }
}
