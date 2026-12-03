//! Placed texture views made stale by a neighbour's newer view
//! (`crate::descriptor::host`, `Spans::note`): counted, and the rule that
//! spares neighbours shorter than the head (`DILIH_STALE_TEXTURES=start`: the older one, that did not).
//!
//! A console title need not clear a descriptor when it streams a texture
//! out, so a newer view that cannot be there with an older one is what says
//! the older one is stale: its slot is made null and leaves the queue of
//! textures picked by index until it is written again. The start rule
//! takes every view that starts within 4 KiB of the new one, before or
//! after, for one that cannot be there with it: "no two textures share the
//! block of their smallest levels". That holds for textures with levels.
//! It does not hold for the small ones a title packs back to back: run AO47
//! showed textures of 16 texels by 4 to 14 rows (1,024 to 3,584 bytes) in
//! cells 1 KiB apart, read by index by the frame's draws, of which about 110
//! in the trace's sample had no host texture 85 to 200 seconds after their
//! memory was mapped, runs of neighbours together. Each view written took
//! the others within 4 KiB off the card.
//!
//! [`heads_clash`] is the rule with a head no longer than the texture: a
//! view is stale only if the new one starts where it starts, inside its
//! first 4 KiB or its length, whichever is less, or the other way round.
//!
//! The first 48 such views are said one by one in the log, which a launch
//! uses up before the world is there. Here is a line every five seconds,
//! whatever the rule: the slots made stale since the last one, and of all
//! made stale those not written again, by what they showed.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether a view of `[start, end)` and an older one of `[at, old_end)`
/// cannot be there together when each texture's own block is its first
/// `head` bytes or its length, whichever is less: they start at the same
/// address, or one starts inside the other's block. (A view of the same
/// span is the same texture's: the caller lets it be.)
pub(crate) fn heads_clash(start: u64, end: u64, at: u64, old_end: u64, head: u64) -> bool {
    let own = |from: u64, to: u64| head.min(to.saturating_sub(from));
    match at.cmp(&start) {
        std::cmp::Ordering::Equal => true,
        std::cmp::Ordering::Greater => at - start < own(start, end),
        std::cmp::Ordering::Less => start - at < own(at, old_end),
    }
}

/// Slots told apart without a lock: the first two million.
const SLOTS: usize = 1 << 21;
/// A bit for each slot made stale and not written since.
static MARKS: [AtomicU64; SLOTS / 64] = [const { AtomicU64::new(0) }; SLOTS / 64];
/// Slots made stale since the last line and since the start; calls of [`tick`].
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// When the next line is due (`crate::host::now_ms`).
static NEXT_MS: AtomicU64 = AtomicU64::new(0);
/// The slots made stale and not written since, each with the description of
/// the texture its view showed (none: the host slot was not made).
static BOOK: Mutex<Option<HashMap<u32, Option<[u32; 14]>>>> = Mutex::new(None);

fn mark(slot: u32) -> Option<(&'static AtomicU64, u64)> {
    MARKS.get(slot as usize / 64).map(|word| (word, 1u64 << (slot % 64)))
}

/// A newer view made slot `slot`'s view stale; `what`: the description of
/// the texture it showed, asked once for a slot until it is written again.
pub(crate) fn made_stale(slot: u32, what: impl FnOnce() -> Option<[u32; 14]>) {
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(1, Relaxed);
    let Some((word, bit)) = mark(slot) else {
        return;
    };
    if word.fetch_or(bit, Relaxed) & bit == 0 {
        BOOK.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(slot, what());
    }
}

/// The title wrote slot `slot`: it is no longer one that was made stale and
/// left so.
pub(crate) fn written(slot: u32) {
    let Some((word, bit)) = mark(slot) else {
        return;
    };
    if word.load(Relaxed) & bit != 0 {
        word.fetch_and(!bit, Relaxed);
        if let Some(book) = BOOK.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            book.remove(&slot);
        }
    }
}

/// The kinds of the slots still stale, each by what it showed and its bytes:
/// how many of each, the most first (then the larger).
fn kinds(still: impl Iterator<Item = (String, u64)>) -> Vec<(String, u64, usize)> {
    let mut counts: HashMap<(String, u64), usize> = HashMap::new();
    for kind in still {
        *counts.entry(kind).or_default() += 1;
    }
    let mut kinds: Vec<_> = counts.into_iter().map(|((shape, bytes), n)| (shape, bytes, n)).collect();
    kinds.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.cmp(&a.1)).then(a.0.cmp(&b.0)));
    kinds
}

/// The line: `lately` slots made stale since the last one, `so_far` since
/// the start, and the kinds of those still stale ([`kinds`]).
fn text(rule: &str, lately: u64, so_far: u64, kinds: &[(String, u64, usize)]) -> String {
    let still: usize = kinds.iter().map(|kind| kind.2).sum();
    let mut text = format!(
        "placed views made stale by a neighbour's newer view (rule {rule}; DILIH_STALE_TEXTURES=start: not sparing a neighbour that starts past the other's length): {lately} slots since the last line, {so_far} since the start; {still} are stale now and were not written again"
    );
    if let Some(largest) = kinds.iter().max_by_key(|kind| kind.1) {
        let most: Vec<String> =
            kinds.iter().take(4).map(|(shape, bytes, n)| format!("{n} of {shape} ({bytes} bytes)")).collect();
        text.push_str(&format!("; the most of them: {}; the largest: {} ({} bytes)", most.join(", "), largest.0, largest.1));
    }
    text
}

/// Called where placed views are noted: every five seconds the line, if a
/// slot was made stale since the last one or one is still stale.
pub(crate) fn tick(rule: impl FnOnce() -> String) {
    if !COUNTS[2].fetch_add(1, Relaxed).is_multiple_of(1024) {
        return;
    }
    let now = crate::host::now_ms();
    let due = NEXT_MS.load(Relaxed);
    if now < due || NEXT_MS.compare_exchange(due, now + 5000, Relaxed, Relaxed).is_err() {
        return;
    }
    let lately = COUNTS[0].swap(0, Relaxed);
    let mut still: HashMap<Option<[u32; 14]>, usize> = HashMap::new();
    if let Some(book) = BOOK.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        for what in book.values() {
            *still.entry(*what).or_default() += 1;
        }
    }
    if lately == 0 && still.is_empty() {
        return;
    }
    let kinds = kinds(still.into_iter().flat_map(|(what, n)| {
        let kind = match what {
            Some(desc) => (crate::bakesrc::shape(&desc), crate::resource::placed_bytes(&desc).unwrap_or(0)),
            None => ("a slot not made".to_owned(), 0),
        };
        std::iter::repeat_n(kind, n)
    }));
    tracing::info!("{}", text(&rule(), lately, COUNTS[1].load(Relaxed), &kinds));
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: u64 = 4096;

    #[test]
    fn a_neighbour_past_a_short_textures_end_is_no_clash() {
        // (AO47) Cells of 1 KiB back to back: 16x4 textures of 0x400 bytes.
        let at = 0xb_551c_2400u64;
        assert!(!heads_clash(at + 0x400, at + 0x800, at, at + 0x400, HEAD));
        assert!(!heads_clash(at, at + 0x400, at + 0x400, at + 0x800, HEAD));
        // One of 0x700 bytes (16x7) and the next cell after it.
        assert!(!heads_clash(at + 0x700, at + 0xb00, at, at + 0x700, HEAD));
        // The same start is a replacement, and so is a start inside the other's bytes.
        assert!(heads_clash(at, at + 0x800, at, at + 0x400, HEAD));
        assert!(heads_clash(at + 0x200, at + 0x600, at, at + 0x400, HEAD));
        assert!(heads_clash(at, at + 0x400, at + 0x200, at + 0x600, HEAD));
    }

    #[test]
    fn a_long_textures_block_is_its_first_four_kib() {
        // (Run 188) 0x2c000 bytes each, the starts 0x2000 and 0x4000 apart: neighbours.
        let at = 0xb_86bf_8000u64;
        assert!(!heads_clash(at + 0x2000, at + 0x2e000, at, at + 0x2c000, HEAD));
        assert!(!heads_clash(at, at + 0x2c000, at + 0x2000, at + 0x2e000, HEAD));
        // One that starts inside the first 4 KiB of the other, before or after it, cannot be there with it.
        assert!(heads_clash(at + 0x800, at + 0x2c800, at, at + 0x2c000, HEAD));
        assert!(heads_clash(at, at + 0x2c000, at + 0xfff, at + 0x2cfff, HEAD));
        assert!(!heads_clash(at, at + 0x2c000, at + 0x1000, at + 0x2d000, HEAD));
    }

    #[test]
    fn the_line_says_the_counts_and_the_kinds_still_stale() {
        let cell = || ("16x4 format 10 levels 1".to_owned(), 1024u64);
        let kinds = kinds(
            [cell(), ("2048x1024 format 98 levels 9".to_owned(), 2_801_664), cell(), ("16x7 format 10 levels 1".to_owned(), 1792), cell()]
                .into_iter(),
        );
        assert_eq!(kinds[0], ("16x4 format 10 levels 1".to_owned(), 1024, 3));
        assert_eq!(kinds[1].1, 2_801_664);
        let text = text("Start", 40, 900, &kinds);
        assert!(text.contains("(rule Start;"), "{text}");
        assert!(text.contains(": 40 slots since the last line, 900 since the start; 5 are stale now and were not written again"), "{text}");
        assert!(text.contains("; the most of them: 3 of 16x4 format 10 levels 1 (1024 bytes), 1 of 2048x1024 format 98 levels 9 (2801664 bytes), 1 of 16x7 format 10 levels 1 (1792 bytes); the largest: 2048x1024 format 98 levels 9 (2801664 bytes)"), "{text}");
        // None still stale: the counts alone.
        assert!(super::text("Head", 0, 900, &[]).ends_with("0 are stale now and were not written again"));
    }

    #[test]
    fn a_slot_is_one_made_stale_until_it_is_written() {
        // (Slots of this test's own, far from the others'.)
        let slot = (SLOTS - 7) as u32;
        let before = COUNTS[1].load(Relaxed);
        made_stale(slot, || None);
        made_stale(slot, || unreachable!("asked once until it is written again"));
        assert_eq!(COUNTS[1].load(Relaxed) - before, 2);
        assert!(BOOK.lock().unwrap().as_ref().is_some_and(|book| book.contains_key(&slot)));
        written(slot);
        assert!(BOOK.lock().unwrap().as_ref().is_some_and(|book| !book.contains_key(&slot)));
        // One past the bits is counted and not kept.
        made_stale(SLOTS as u32, || unreachable!("not kept"));
        written(SLOTS as u32);
    }
}
