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

use std::cell::RefCell;

/// The most slots named for one pass.
pub(crate) const MOST: usize = 12;

/// `DILIH_BAKE_SOURCES` (on unless `0`).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_BAKE_SOURCES"))
}

thread_local! {
    /// The bake pass this thread runs: the slots named so far, and how many
    /// were met in all.
    static NOW: RefCell<Option<(Vec<String>, usize)>> = const { RefCell::new(None) };
}

/// A bake's pass begins on this thread.
pub(crate) fn begin() {
    if on() {
        NOW.set(Some((Vec::new(), 0)));
    }
}

/// The pass met a slot not all there; `describe` is asked only while fewer
/// than [`MOST`] are named.
pub(crate) fn note(describe: impl FnOnce() -> String) {
    NOW.with_borrow_mut(|now| {
        if let Some((named, met)) = now {
            *met += 1;
            if named.len() < MOST {
                named.push(describe());
            }
        }
    });
}

/// A texture's shape from its description's words (`crate::resource`
/// `ResourceDesc`: width in words 4 and 5, height in 6, layers and levels in
/// 7, format in 8).
pub(crate) fn shape(words: &[u32; 14]) -> String {
    let width = u64::from(words[4]) | u64::from(words[5]) << 32;
    format!("{width}x{} format {} levels {}", words[6], words[8], words[7] >> 16)
}

/// One slot's text: `what` happened to slot `index`, whose view shows the
/// texture `shape` from level `first`, `mapped` of `len` bytes of it mapped.
pub(crate) fn slot(what: &str, index: u32, shape: &str, first: u32, mapped: u64, len: u64) -> String {
    format!("slot {index} {shape} from level {first}, {mapped} of {len} bytes mapped: {what}")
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
    let Some((named, met)) = NOW.take() else {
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
    fn a_slot_reads_in_the_line() {
        assert_eq!(
            slot("uploaded in part", 4711, "2048x2048 format 98 levels 12", 1, 65536, 1441792),
            "slot 4711 2048x2048 format 98 levels 12 from level 1, 65536 of 1441792 bytes mapped: uploaded in part"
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
        note(|| unreachable!("no pass runs"));
        assert!(NOW.with_borrow(|now| now.is_none()));
        begin();
        for i in 0..MOST + 3 {
            note(|| format!("slot {i}"));
        }
        let (named, met) = NOW.take().unwrap();
        assert_eq!((named.len(), met), (MOST, MOST + 3));
        assert_eq!(named[0], "slot 0");
        // Over: nothing is kept for the next.
        end(0);
        assert!(NOW.with_borrow(|now| now.is_none()));
    }
}
