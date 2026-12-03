//! Which slots a bake's pass found not all there, one by one.
//!
//! `crate::bakemap`'s line counts them ("memory away 3, in part and left for
//! later 13"). A bake picks its sources by index from constants, so the
//! counts are of the whole heap's due slots, and whether one of them is the
//! skin the bake then draws black cannot be read from them. This names up to
//! [`MOST`] of them a pass: the slot, the texture's size, format and levels,
//! the first level its view shows, how much of its memory is mapped, and
//! what the slot shows meanwhile, so that a run's black texture can be
//! matched by its size and format. Nothing is said for a pass that met none.
//! `DILIH_BAKE_SOURCES=0`: not said.
//!
//! The texture's layers are named when it has several, and the view's kind
//! and levels when it is not a plain two-dimensional one ([`shape_viewed`]):
//! the pass reads all of such a texture, whatever level its view starts at
//! (`crate::resource::first_mip`), so "from level 0, 196608 of 1179648 bytes
//! mapped" of runs AO26 and AO27 said neither that the texture was an array
//! of three slices nor which of its levels the title's view shows.

use std::cell::RefCell;

/// The most slots named for one pass.
pub(crate) const MOST: usize = 12;

/// `DILIH_BAKE_SOURCES` (on unless `0`).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_BAKE_SOURCES"))
}

/// The most slot numbers kept for one pass ([`met`]).
const MOST_MET: usize = 64;

thread_local! {
    /// The bake pass this thread runs: the slots named so far, how many
    /// were met in all, and the numbers of the first of them.
    static NOW: RefCell<Option<(Vec<String>, usize, Vec<u32>)>> = const { RefCell::new(None) };
}

/// A bake's pass begins on this thread.
pub(crate) fn begin() {
    if on() {
        NOW.set(Some((Vec::new(), 0, Vec::new())));
    }
}

/// The pass met slot `index` not all there; `describe` is asked only while
/// fewer than [`MOST`] are named.
pub(crate) fn note(index: u32, describe: impl FnOnce() -> String) {
    NOW.with_borrow_mut(|now| {
        if let Some((named, met, slots)) = now {
            *met += 1;
            if named.len() < MOST {
                named.push(describe());
            }
            if slots.len() < MOST_MET {
                slots.push(index);
            }
        }
    });
}

/// (`DILIH_BAKE_TRACE`, `crate::baketrace`) The slots the pass on this thread
/// has met not all there so far (the first [`MOST_MET`]), and how many in
/// all. Before [`end`], which forgets them.
pub(crate) fn met() -> (Vec<u32>, usize) {
    NOW.with_borrow(|now| now.as_ref().map_or_else(|| (Vec::new(), 0), |(_, met, slots)| (slots.clone(), *met)))
}

/// A texture's shape from its description's words (`crate::resource`
/// `ResourceDesc`: width in words 4 and 5, height in 6, layers and levels in
/// 7, format in 8). The layers (array slices, or a volume's depth) are named
/// when there are several.
pub(crate) fn shape(words: &[u32; 14]) -> String {
    let width = u64::from(words[4]) | u64::from(words[5]) << 32;
    let mut shape = format!("{width}x{} format {} levels {}", words[6], words[8], words[7] >> 16);
    let layers = words[7] & 0xffff;
    if layers > 1 {
        shape.push_str(&format!(", {layers} layers"));
    }
    shape
}

/// What a shader view shows of its texture: (first level, levels, first
/// slice, slices), `u32::MAX` levels or slices for all of them. From its
/// description's words, which are in the host's layout: the kind in word 1,
/// and from word 4 on the first level, the count of levels and, of an array,
/// the first slice and their count (the least level of detail the title
/// allows is each kind's last word, [`view_text`]).
pub(crate) fn view_levels(view: &[u32]) -> (u32, u32, u32, u32) {
    let word = |i: usize| view.get(i).copied().unwrap_or(0);
    match word(1) {
        // 1D, 2D, 3D, cube: the first level and how many.
        2 | 4 | 8 | 9 => (word(4), word(5), 0, u32::MAX),
        // Arrays of them (1D, 2D), and of cubes (the first face).
        3 | 5 | 10 => (word(4), word(5), word(6), word(7)),
        _ => (0, u32::MAX, 0, u32::MAX),
    }
}

/// [`view_levels`] in words, with the view's kind and, where the title set
/// one, the least level of detail it allows.
pub(crate) fn view_text(view: &[u32]) -> String {
    let word = |i: usize| view.get(i).copied().unwrap_or(0);
    let (first, levels, slice, slices) = view_levels(view);
    let levels = if levels == u32::MAX { format!("all levels from {first}") } else { format!("{levels} levels from {first}") };
    let (kind, clamp) = match word(1) {
        4 => ("2D view".to_owned(), word(7)),
        5 => (format!("array view, {slices} slices from {slice}"), word(9)),
        9 => ("cube view".to_owned(), word(6)),
        10 => (format!("cube array view, {slices} cubes from face {slice}"), word(8)),
        8 => ("3D view".to_owned(), word(6)),
        6 | 7 => return "multisample view".to_owned(),
        kind => return format!("view of kind {kind}"),
    };
    let clamp = f32::from_bits(clamp);
    if clamp > 0.0 { format!("{kind}, {levels}, least level {clamp}") } else { format!("{kind}, {levels}") }
}

/// [`shape`] and, of a view that is not a plain one of a texture of one
/// layer, [`view_text`]: for such a view the level the pass reads from says
/// nothing of the levels it shows.
pub(crate) fn shape_viewed(words: &[u32; 14], view: &[u32]) -> String {
    let shape = shape(words);
    let plain = view.get(1) == Some(&4) && words[7] & 0xffff <= 1 && f32::from_bits(view.get(7).copied().unwrap_or(0)) <= 0.0;
    if plain { shape } else { format!("{shape}; {}", view_text(view)) }
}

/// One slot's text: `what` happened to slot `index`, whose texture `shape`
/// the pass reads from level `first` on (the level a plain view starts at;
/// 0, all of it, for another kind of view), `mapped` of those `len` bytes
/// mapped.
pub(crate) fn slot(what: &str, index: u32, shape: &str, first: u32, mapped: u64, len: u64) -> String {
    format!("slot {index} {shape}, read from level {first}, {mapped} of {len} bytes mapped: {what}")
}

/// The line's text: the slots named, and how many more were met.
pub(crate) fn text(named: &[String], met: usize) -> String {
    let more = met.saturating_sub(named.len());
    let mut text = named.join("; ");
    if more > 0 {
        text.push_str(&format!("; and {more} more"));
    }
    text
}

/// The bake pass on this thread is over: its line, if it met any.
pub(crate) fn end(frame: u64) {
    let Some((named, met, _)) = NOW.take() else {
        return;
    };
    if met == 0 {
        return;
    }
    tracing::info!(
        frame,
        met,
        shown_from_a_later_level_now = crate::filled::held(),
        "a bake's pass, the slots not all there (DILIH_BAKE_SOURCES): {}",
        text(&named, met)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_reads_as_a_shape() {
        let mut words = [0u32; 14];
        (words[4], words[6], words[7], words[8]) = (2048, 1024, 12 << 16 | 1, 98);
        assert_eq!(shape(&words), "2048x1024 format 98 levels 12");
    }

    #[test]
    fn layers_and_a_views_levels_are_named_where_they_say_something() {
        let mut words = [0u32; 14];
        (words[4], words[6], words[7], words[8]) = (512, 512, 8 << 16 | 3, 83);
        assert_eq!(shape(&words), "512x512 format 83 levels 8, 3 layers");
        // An array view of the levels from 1 on of its three slices.
        let mut view = [0u32; 16];
        (view[1], view[4], view[5], view[6], view[7]) = (5, 1, 7, 0, 3);
        assert_eq!(view_levels(&view), (1, 7, 0, 3));
        assert_eq!(view_text(&view), "array view, 3 slices from 0, 7 levels from 1");
        assert_eq!(shape_viewed(&words, &view), "512x512 format 83 levels 8, 3 layers; array view, 3 slices from 0, 7 levels from 1");
        // With a least level of detail.
        view[9] = 2.5f32.to_bits();
        assert_eq!(view_text(&view), "array view, 3 slices from 0, 7 levels from 1, least level 2.5");
        // A plain view of a texture of one layer says nothing more than the shape.
        words[7] = 8 << 16 | 1;
        let mut plain = [0u32; 16];
        (plain[1], plain[4], plain[5]) = (4, 2, u32::MAX);
        assert_eq!(view_levels(&plain), (2, u32::MAX, 0, u32::MAX));
        assert_eq!(view_text(&plain), "2D view, all levels from 2");
        assert_eq!(shape_viewed(&words, &plain), "512x512 format 83 levels 8");
        // Unless it holds levels back by the least level of detail.
        plain[7] = 1.0f32.to_bits();
        assert_eq!(shape_viewed(&words, &plain), "512x512 format 83 levels 8; 2D view, all levels from 2, least level 1");
        // Other kinds.
        let mut cube = [0u32; 16];
        (cube[1], cube[4], cube[5]) = (9, 0, 9);
        assert_eq!(view_text(&cube), "cube view, 9 levels from 0");
        assert_eq!(view_text(&[0, 1, 0, 0]), "view of kind 1");
        assert_eq!(view_levels(&[]), (0, u32::MAX, 0, u32::MAX));
    }

    #[test]
    fn a_slot_reads_in_the_line() {
        assert_eq!(
            slot("uploaded in part", 4711, "2048x2048 format 98 levels 12", 1, 65536, 1441792),
            "slot 4711 2048x2048 format 98 levels 12, read from level 1, 65536 of 1441792 bytes mapped: uploaded in part"
        );
    }

    #[test]
    fn the_line_names_some_and_counts_the_rest() {
        let named = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(text(&named, 2), "a; b");
        assert_eq!(text(&named, 5), "a; b; and 3 more");
    }

    #[test]
    fn slots_are_named_only_inside_a_bake_pass_and_at_most_so_many() {
        note(1, || unreachable!("no pass runs"));
        assert!(NOW.with_borrow(|now| now.is_none()));
        assert_eq!(met(), (Vec::new(), 0));
        begin();
        for i in 0..MOST + 3 {
            note(100 + i as u32, || format!("slot {i}"));
        }
        // Their numbers can be asked for while the pass is not over.
        let (slots, count) = met();
        assert_eq!((slots.len(), count, slots[0], slots[MOST + 2]), (MOST + 3, MOST + 3, 100, 102 + MOST as u32));
        let (named, met, _) = NOW.take().unwrap();
        assert_eq!((named.len(), met), (MOST, MOST + 3));
        assert_eq!(named[0], "slot 0");
        // Over: nothing is kept for the next.
        end(0);
        assert!(NOW.with_borrow(|now| now.is_none()));
    }
}
