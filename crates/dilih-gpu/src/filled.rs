//! A texture is shown from the first level that holds its bytes
//! (`DILIH_FILLED_LEVELS`, on; `=0` as before), and its slots are looked at
//! again when the bytes it lacked change (`DILIH_FILLED_WATCH`, on; `=0`:
//! left to the queue and the tables' draws, as before).
//!
//! A title that streams a texture writes its view before the pages of the
//! new, larger level are mapped (`crate::draw`, `State::heap_textures`), and
//! maps pages before their bytes are written. A texture found so is uploaded
//! with what is there: the level whose pages are away, or mapped and not
//! written yet, goes up as zeros. Its slots were then made from the title's
//! view, which starts at that level: the texture read black until its bytes
//! came and it was uploaded again, and for good where nothing looked at it
//! again or where a one-shot bake sampled it meanwhile (the idle camera of
//! runs AO15a to AO19: the main character's arms black after it, more of the
//! picture black with every cut; the bakes of those runs met 0 to 13 sources
//! in part and 0 to 20 with their memory away each time).
//!
//! - [`filled`]: when a staging buffer is filled (`crate::texture`,
//!   `Staging::detile`), the first level from the one it starts at that holds
//!   bytes is found: one whose bytes are not all zero and, for a texture not
//!   all mapped, whose pages are all mapped ([`first_holding`]). A proper mip
//!   chain has no all-zero level above one with bytes; a level of zeros there
//!   is one that is not there. The host copy is noted as shown from that level
//!   ([`shown_after`]), by its serial.
//! - `crate::descriptor::host` `make`: a view of a host copy noted so starts
//!   at that level (`crate::tiles::show_from`, as levels on demand do):
//!   lower detail in place of black. When a later fill finds the level, the
//!   note goes and the texture's slots are made again once that upload has
//!   run (`crate::descriptor::host::levels_changed_after`).
//! - [`changed`] (the watch): every few frames, and at every bake, a few
//!   bytes of the level each such texture lacks are read; where they are no
//!   longer what the fill read, the texture's staging buffer is let go and its
//!   slots are made due at once (`HostHeap::texture_slots_at_due`), whether a
//!   draw read them through a table lately or not. The queue's own looks cover
//!   slots it still holds; this covers the ones it let go of (read through a
//!   table once and picked by index since, or looked at for the last time).
//!
//! Only textures the title placed in memory (their slots are found by their
//! address), of one slice, whose levels lie apart in memory
//! ([`level_spans`]); never one made level by level (`crate::tiles` has its
//! own first level shown).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use dilih_formats::texture::{Dimension, Layout};

/// `DILIH_FILLED_LEVELS` (on unless `0`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_FILLED_LEVELS"))
}

/// `DILIH_FILLED_WATCH` (on unless `0`; nothing without [`on`]).
pub(crate) fn watch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    on() && *ON.get_or_init(|| crate::switch::default_on("DILIH_FILLED_WATCH"))
}

/// Whether `bytes` are all zero: 64 at a time, done at the first that are not.
pub(crate) fn all_zero(bytes: &[u8]) -> bool {
    let mut chunks = bytes.chunks_exact(64);
    chunks.by_ref().all(|c| c.iter().fold(0u8, |any, &b| any | b) == 0) && chunks.remainder().iter().all(|&b| b == 0)
}

/// The bytes of title memory level `level` of `layout` is read from, counted
/// from the texture's start: (start, bytes). The smallest levels share the
/// texture's first block. `None`: no such level, or a layout whose levels
/// this cannot tell apart (arrays, 3D, thick, several samples).
pub(crate) fn span_of(layout: &Layout, level: u32) -> Option<(usize, usize)> {
    let apart = layout.slices == 1 && !layout.thick && layout.desc.dimension == Dimension::Tex2d && layout.desc.samples == 1;
    let m = layout.mips.get(level as usize).filter(|_| apart)?;
    Some(match m.tail {
        Some(_) => (0, layout.alignment.min(layout.slice_size) as usize),
        None => (m.offset as usize, (u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes)) as usize),
    })
}

/// [`span_of`] for each level from `first` on, most detailed first: (level,
/// start, bytes). The smallest levels, which share a block, come last as one
/// entry under the first of them. Empty for a layout [`span_of`] does not
/// take.
pub(crate) fn level_spans(layout: &Layout, first: u32) -> Vec<(u32, usize, usize)> {
    let tail = layout.first_tail_mip.min(layout.mips.len() as u32);
    let mut out = Vec::new();
    for level in first..tail {
        match span_of(layout, level) {
            Some((start, len)) => out.push((level, start, len)),
            None => return Vec::new(),
        }
    }
    let shared = tail.max(first);
    if let Some((start, len)) = span_of(layout, shared) {
        out.push((shared, start, len));
    }
    out
}

/// The first level of `spans` that holds bytes: one whose bytes in `tiled`
/// (the texture's memory as read, pages that are away as zeros) are not all
/// zero and that `there` says is the texture's own (its pages all mapped;
/// asked only of levels with bytes). `None`: no level holds any.
pub(crate) fn first_holding(
    spans: &[(u32, usize, usize)],
    tiled: &[u8],
    mut there: impl FnMut(usize, usize) -> bool,
) -> Option<u32> {
    spans
        .iter()
        .find(|&&(_, start, len)| match tiled.get(start..start.saturating_add(len)) {
            Some(bytes) => !all_zero(bytes) && there(start, len),
            // Past what was read: not judged.
            None => true,
        })
        .map(|span| span.0)
}

/// The level a host copy is shown from after a fill of its levels from
/// `staged` on that found `found` the first to hold bytes ([`first_holding`];
/// `None`: none did, which says nothing of where to begin). `old`: the level
/// it was shown from; `base`: its own first level. 0: from its own first
/// level, nothing held back.
///
/// A fill says nothing of the levels before `staged`: one that finds bytes
/// from `staged` on leaves an earlier limit at or before `staged` as it is,
/// and brings a later one down to `staged`.
pub(crate) fn shown_after(old: u32, base: u32, staged: u32, found: Option<u32>) -> u32 {
    let old = old.max(base);
    let new = match found {
        Some(level) if level > staged => level,
        _ => old.min(staged),
    };
    if new > base { new } else { 0 }
}

/// Places a print reads ([`print`]), and the bytes at each.
const PROBES: usize = 8;
const PROBE: usize = 64;

/// A print of `len` bytes that `read(offset, into)` gives: of all of them up
/// to 512, else of 64 bytes at eight places spread over them. Never 0.
pub(crate) fn print(len: usize, mut read: impl FnMut(usize, &mut [u8])) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut take = |at: usize, n: usize| {
        let mut bytes = [0u8; PROBE];
        read(at, &mut bytes[..n]);
        for &b in &bytes[..n] {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    if len <= PROBES * PROBE {
        let mut at = 0;
        while at < len {
            let n = PROBE.min(len - at);
            take(at, n);
            at += n;
        }
    } else {
        // (The last one ends with the bytes.)
        for i in 0..PROBES - 1 {
            take(((len - PROBE) / (PROBES - 1) * i) & !15, PROBE);
        }
        take(len - PROBE, PROBE);
    }
    hash | 1
}

/// A host copy shown from a level past its own first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shown {
    /// The title's level it is shown from.
    from: u32,
    /// Where the texture's memory starts, and the title texture.
    start: u64,
    resource: usize,
    /// The level it lacks next (`from - 1`): its bytes from `start` on
    /// (none: not known), and their print when it was last filled or looked
    /// at (0: not read).
    lacks: (usize, usize),
    print: u64,
    /// The frame the watch last looked at it.
    looked: u64,
}

/// The host copies shown from a later level, by their serial.
static SHOWN: Mutex<Option<HashMap<u64, Shown>>> = Mutex::new(None);

/// How many [`SHOWN`] holds.
static HELD: AtomicUsize = AtomicUsize::new(0);

/// A bit per serial modulo [`MARKS`]`* 64`, set while [`SHOWN`] holds one of
/// that remainder: asked in front of the lock by every view made.
const MARKS: usize = 64;
static MARKED: [AtomicU64; MARKS] = [const { AtomicU64::new(0) }; MARKS];

fn mark_of(serial: u64) -> (usize, u64) {
    ((serial as usize / 64) % MARKS, 1 << (serial % 64))
}

fn marked(serial: u64) -> bool {
    let (word, bit) = mark_of(serial);
    MARKED[word].load(Relaxed) & bit != 0
}

/// [`MARKED`] and [`HELD`] as `map` is now.
fn remark(map: &HashMap<u64, Shown>) {
    let mut words = [0u64; MARKS];
    for &serial in map.keys() {
        let (word, bit) = mark_of(serial);
        words[word] |= bit;
    }
    for (mark, word) in MARKED.iter().zip(words) {
        mark.store(word, Relaxed);
    }
    HELD.store(map.len(), Relaxed);
}

/// Since the start: host copies noted as shown from a later level; notes
/// taken away by a fill that found the level; views made from a later level;
/// textures the watch found changed; fills of textures not all mapped.
pub(crate) static N: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Host copies shown from a later level now.
pub(crate) fn held() -> usize {
    HELD.load(Relaxed)
}

/// A filling of a staging buffer.
pub(crate) struct Fill<'a> {
    /// The host copy it uploads into, and that copy's first level.
    pub serial: u64,
    pub base: u32,
    /// The first level the staging buffer holds.
    pub staged: u32,
    pub layout: &'a Layout,
    /// The texture's memory as read, from its start.
    pub tiled: &'a [u8],
    /// Where that memory is, and the title texture.
    pub start: u64,
    pub resource: usize,
}

/// A staging buffer was filled: notes from which level its host copy holds
/// bytes. `there(start, bytes)`: whether those bytes of the texture's memory
/// are all mapped (asked only when a level has bytes). Returns whether the
/// level the copy is shown from changed: its slots are to be made again once
/// the upload has run.
pub(crate) fn filled(fill: &Fill, there: impl FnMut(usize, usize) -> bool) -> bool {
    let spans = level_spans(fill.layout, fill.staged);
    if spans.is_empty() {
        return false;
    }
    let found = first_holding(&spans, fill.tiled, there);
    // Nothing lacking and nothing noted: most fills.
    if found.is_none_or(|level| level == fill.staged) && !marked(fill.serial) {
        return false;
    }
    let (old, new) = {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let map = shown.get_or_insert_with(HashMap::new);
        let old = map.get(&fill.serial).map_or(0, |s| s.from);
        let new = shown_after(old, fill.base, fill.staged, found);
        if new == 0 {
            if map.remove(&fill.serial).is_some() {
                N[1].fetch_add(1, Relaxed);
                remark(map);
            }
            return old != 0;
        }
        // The level it lacks next, and what its bytes are now (not read by
        // this fill if it lies before the staging buffer's first level).
        let lacks = span_of(fill.layout, new - 1).unwrap_or((0, 0));
        let read = fill.tiled.get(lacks.0..lacks.0.saturating_add(lacks.1)).filter(|bytes| !bytes.is_empty());
        let before = map.get(&fill.serial).copied();
        let print = match read {
            Some(bytes) => print(bytes.len(), |at, into| into.copy_from_slice(&bytes[at..at + into.len()])),
            // Not read by this fill: what an earlier fill or look made of
            // the same bytes stands (0: nothing yet, the first look tells).
            None => before.filter(|s| s.lacks == lacks).map_or(0, |s| s.print),
        };
        let looked = before.map_or(0, |s| s.looked);
        map.insert(fill.serial, Shown { from: new, start: fill.start, resource: fill.resource, lacks, print, looked });
        remark(map);
        (old, new)
    };
    if old == 0 {
        N[0].fetch_add(1, Relaxed);
        said(fill, new);
    }
    new != old
}

/// The title's level host copy `serial` is shown from; 0: its own first.
pub(crate) fn shown_from(serial: u64) -> u32 {
    if !marked(serial) {
        return 0;
    }
    let shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    shown.as_ref().and_then(|map| map.get(&serial)).map_or(0, |s| s.from)
}

/// A view was made from a later level ([`shown_from`]).
pub(crate) fn made_lower() {
    N[2].fetch_add(1, Relaxed);
}

/// Host copy `serial` is gone, or the card writes it from now on (a copy
/// into it, or into the texture whose memory it lies in): nothing is held
/// back of it any more. Whether something was.
pub(crate) fn copy_gone(serial: u64) -> bool {
    if !marked(serial) {
        return false;
    }
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = shown.as_mut() else {
        return false;
    };
    let was = map.remove(&serial).is_some();
    if was {
        remark(map);
    }
    was
}

/// The card writes title texture `resource` (a copy or resolve into it, or
/// a copy into it from the texture whose memory it lies in): what its host
/// copy holds no longer comes from title memory, so what a fill found
/// lacking there says nothing of it. Its slots are made again from their own
/// views if one was held back.
pub(crate) fn card_writes(resource: crate::object::This) {
    if held() == 0 {
        return;
    }
    if let Some(copy) = crate::resource::made_copy(resource)
        && copy_gone(copy.serial)
        && let Some((memory, _)) = crate::resource::texture_memory(resource)
    {
        crate::descriptor::host::levels_changed(memory as u64);
    }
}

/// Frames between two looks of the watch at one texture, and the most it
/// looks at in a call that is not a bake's.
const EVERY: u64 = 8;
const MOST: usize = 32;

/// The watch: the textures shown from a later level whose lacking level's
/// bytes, read with `read(address, into)`, are no longer what they were at
/// the fill (or at the last look): (where the texture's memory starts, the
/// title texture), each once per change. `all`: every one not looked at in
/// this frame yet is (a bake's pass); else each at most every [`EVERY`]
/// frames, [`MOST`] a call.
pub(crate) fn changed(frame: u64, all: bool, mut read: impl FnMut(u64, &mut [u8])) -> Vec<(u64, usize)> {
    if HELD.load(Relaxed) == 0 {
        return Vec::new();
    }
    // Which to look at, under the lock; the reading without it.
    let due: Vec<(u64, Shown)> = {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(map) = shown.as_mut() else {
            return Vec::new();
        };
        let mut due = Vec::new();
        for (&serial, s) in map.iter_mut() {
            // (A bake's pass looks at each once a frame, however many bakes
            // the frame has.)
            let lately = if all { s.looked == frame } else { due.len() >= MOST || frame < s.looked.saturating_add(EVERY) };
            if s.lacks.1 == 0 || lately {
                continue;
            }
            s.looked = frame;
            due.push((serial, *s));
        }
        due
    };
    let mut out = Vec::new();
    for (serial, s) in due {
        let now = print(s.lacks.1, |at, into| read(s.start + (s.lacks.0 + at) as u64, into));
        if now == s.print {
            continue;
        }
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        // (Filled again meanwhile: that fill's print stands.)
        if let Some(kept) = shown.as_mut().and_then(|map| map.get_mut(&serial)).filter(|kept| kept.print == s.print) {
            kept.print = now;
            N[3].fetch_add(1, Relaxed);
            out.push((s.start, s.resource));
        }
    }
    out
}

/// [`changed`] of title memory as it is now (pages that are away read as
/// zeros, as a fill reads them). Nothing with the watch off.
pub(crate) fn arrived(frame: u64, all: bool) -> Vec<(u64, usize)> {
    if !watch_on() {
        return Vec::new();
    }
    changed(frame, all, |at, into| {
        into.fill(0);
        crate::host::copy_mapped(into.as_mut_ptr(), at as *const u8, into.len(), false);
    })
}

/// A line for the first copy noted as shown from a later level, and for
/// every power of two of them.
fn said(fill: &Fill, from: u32) {
    let n = N[0].load(Relaxed);
    if n.is_power_of_two() {
        tracing::info!(
            shown_from = from,
            copy_from = fill.base,
            read_from = fill.staged,
            address = format_args!("{:#x}", fill.start),
            levels = fill.layout.mips.len(),
            so_far = n,
            shown_so_now = held(),
            given_back_so_far = N[1].load(Relaxed),
            "a texture's larger levels hold no bytes yet (pages away, or mapped and not written): shown from the first level that does, and from its own again when they come (DILIH_FILLED_LEVELS)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dilih_formats::texture::{Desc, Swizzle};

    fn layout(width: u32, height: u32, mips: u32, swizzle: Swizzle) -> Layout {
        let desc =
            Desc { dimension: Dimension::Tex2d, width, height, depth: 1, mips, element_bytes: 16, block: 4, samples: 1, swizzle };
        Layout::new(&desc).unwrap()
    }

    /// The texture's memory with bytes in the levels from `from` on.
    fn memory(layout: &Layout, from: u32) -> Vec<u8> {
        let mut tiled = vec![0u8; layout.size as usize];
        for (_, start, len) in level_spans(layout, from) {
            tiled[start..start + len].fill(0x5a);
        }
        tiled
    }

    #[test]
    fn zeros_are_told_from_bytes_at_any_place() {
        assert!(all_zero(&[]));
        assert!(all_zero(&[0; 200]));
        for at in [0, 1, 63, 64, 65, 127, 128, 199] {
            let mut bytes = [0u8; 200];
            bytes[at] = 1;
            assert!(!all_zero(&bytes), "byte {at}");
        }
    }

    #[test]
    fn the_levels_lie_apart_and_the_larger_the_later() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S, Swizzle::SW_64KB_S, Swizzle::SW_64KB_D] {
            let layout = layout(1024, 1024, 11, swizzle);
            let spans = level_spans(&layout, 0);
            assert!(!spans.is_empty(), "{swizzle:?}");
            assert_eq!(spans[0].0, 0);
            // Most detailed first, each within the texture, none over another.
            for pair in spans.windows(2) {
                assert!(pair[0].0 < pair[1].0);
                assert!(pair[1].1 + pair[1].2 <= pair[0].1, "{swizzle:?}: level {} lies before level {}", pair[1].0, pair[0].0);
            }
            assert!(spans.iter().all(|&(_, start, len)| len > 0 && (start + len) as u64 <= layout.size));
            // The smallest levels share the first block.
            let last = spans[spans.len() - 1];
            assert_eq!(last.0, layout.first_tail_mip.min(10));
            // What a view from level `first` reads ends where its first level does.
            for first in 0..layout.first_tail_mip.min(10) {
                let from = level_spans(&layout, first);
                assert_eq!(from[0].0, first);
                assert_eq!((from[0].1 + from[0].2) as u64, layout.bytes_from(first), "{swizzle:?} from {first}");
            }
        }
    }

    #[test]
    fn a_view_inside_the_shared_block_is_one_span() {
        let layout = layout(1024, 1024, 11, Swizzle::SW_64KB_S);
        let tail = layout.first_tail_mip;
        assert!(tail < 10, "the layout has shared levels");
        let spans = level_spans(&layout, tail + 1);
        assert_eq!(spans, vec![(tail + 1, 0, layout.alignment as usize)]);
        assert!(level_spans(&layout, 40).is_empty());
    }

    #[test]
    fn arrays_and_volumes_are_not_judged() {
        let array =
            Desc { dimension: Dimension::Tex2d, width: 128, height: 128, depth: 6, mips: 8, element_bytes: 8, block: 4, samples: 1, swizzle: Swizzle::SW_64KB_S };
        assert!(level_spans(&Layout::new(&array).unwrap(), 0).is_empty());
        assert_eq!(span_of(&Layout::new(&array).unwrap(), 0), None);
    }

    #[test]
    fn the_first_level_with_bytes_is_found() {
        let layout = layout(1024, 1024, 11, Swizzle::SW_64KB_S);
        let spans = level_spans(&layout, 0);
        // All there.
        assert_eq!(first_holding(&spans, &memory(&layout, 0), |_, _| true), Some(0));
        // The two largest levels are zeros.
        assert_eq!(first_holding(&spans, &memory(&layout, 2), |_, _| true), Some(2));
        // Only the shared block holds bytes.
        let tail = layout.first_tail_mip;
        assert_eq!(first_holding(&spans, &memory(&layout, tail), |_, _| true), Some(tail));
        // Nothing does.
        assert_eq!(first_holding(&spans, &vec![0; layout.size as usize], |_, _| true), None);
        // A view from level 1 does not ask about level 0.
        assert_eq!(first_holding(&level_spans(&layout, 1), &memory(&layout, 1), |_, _| true), Some(1));
    }

    #[test]
    fn a_level_with_bytes_whose_pages_are_not_all_mapped_does_not_count() {
        let layout = layout(1024, 1024, 11, Swizzle::SW_64KB_S);
        let spans = level_spans(&layout, 0);
        let tiled = memory(&layout, 0);
        // Level 0's pages are mapped in part: its bytes are not all its own.
        let level0 = spans[0];
        let mut asked = Vec::new();
        let found = first_holding(&spans, &tiled, |start, len| {
            asked.push((start, len));
            (start, len) != (level0.1, level0.2)
        });
        assert_eq!(found, Some(1));
        assert_eq!(asked, vec![(level0.1, level0.2), (spans[1].1, spans[1].2)]);
        // A level of zeros is not asked about.
        let mut asked = 0;
        assert_eq!(first_holding(&spans, &memory(&layout, 3), |_, _| { asked += 1; true }), Some(3));
        assert_eq!(asked, 1);
    }

    #[test]
    fn the_level_shown_follows_the_fills() {
        // A copy from level 3 whose fill finds level 3 and 4 empty.
        assert_eq!(shown_after(0, 3, 3, Some(5)), 5);
        // Then level 4 arrives, then level 3.
        assert_eq!(shown_after(5, 3, 3, Some(4)), 4);
        assert_eq!(shown_after(4, 3, 3, Some(3)), 0);
        // Nothing lacking, nothing noted.
        assert_eq!(shown_after(0, 3, 3, Some(3)), 0);
        assert_eq!(shown_after(0, 0, 0, Some(0)), 0);
        // A fill of the levels from 4 on says nothing of level 3: a limit at
        // 5 comes down to 4, one at 4 stays, none stays none.
        assert_eq!(shown_after(5, 3, 4, Some(4)), 4);
        assert_eq!(shown_after(4, 3, 4, Some(4)), 4);
        assert_eq!(shown_after(0, 3, 4, Some(4)), 0);
        // A fill from a later level than the limit leaves it.
        assert_eq!(shown_after(5, 3, 6, Some(6)), 5);
        // But what it finds empty is not shown.
        assert_eq!(shown_after(5, 3, 6, Some(7)), 7);
        // A fill that found nothing at all gives no level to begin at.
        assert_eq!(shown_after(0, 3, 3, None), 0);
        assert_eq!(shown_after(5, 3, 3, None), 0);
        assert_eq!(shown_after(5, 3, 6, None), 5);
    }

    #[test]
    fn a_print_tells_a_change_at_the_places_it_reads() {
        let zeros = |_: usize, into: &mut [u8]| into.fill(0);
        for len in [1, 63, 64, 100, 512, 513, 4096, 1 << 20] {
            let empty = print(len, zeros);
            assert_ne!(empty, 0);
            assert_eq!(empty, print(len, zeros), "{len}");
            // Bytes at its start and its end are read whatever the length.
            for at in [0, len - 1] {
                let other = print(len, |from, into: &mut [u8]| {
                    into.fill(0);
                    if (from..from + into.len()).contains(&at) {
                        into[at - from] = 7;
                    }
                });
                assert_ne!(other, empty, "{len} bytes, byte {at}");
            }
        }
        // Nothing is read past the bytes.
        let mut most = 0;
        print(1 << 20, |from, into: &mut [u8]| most = most.max(from + into.len()));
        assert_eq!(most, 1 << 20);
        print(100, |from, into: &mut [u8]| assert!(from + into.len() <= 100));
    }

    /// The registry is one for the process: these serials are this test's.
    #[test]
    fn a_copy_is_noted_shown_made_whole_and_forgotten() {
        let layout = layout(1024, 1024, 11, Swizzle::SW_64KB_S);
        let (serial, start) = (u64::MAX - 77, 0x7000_0000);
        let fill = |tiled: &[u8], staged: u32| {
            filled(&Fill { serial, base: 0, staged, layout: &layout, tiled, start, resource: 9 }, |_, _| true)
        };
        assert_eq!(shown_from(serial), 0);
        // Whole: nothing noted, nothing changed.
        assert!(!fill(&memory(&layout, 0), 0));
        assert_eq!(shown_from(serial), 0);
        // Levels 0 and 1 are zeros: shown from 2, and that is a change.
        assert!(fill(&memory(&layout, 2), 0));
        assert_eq!(shown_from(serial), 2);
        assert!(held() >= 1);
        // The same again: no change.
        assert!(!fill(&memory(&layout, 2), 0));
        // Level 1 arrives.
        assert!(fill(&memory(&layout, 1), 0));
        assert_eq!(shown_from(serial), 1);
        // The watch: level 0's bytes are as the fill read them (zeros).
        let zeros = |_: u64, into: &mut [u8]| into.fill(0);
        assert!(!changed(100, true, zeros).iter().any(|c| c.0 == start));
        // They arrive: told once, with the texture.
        let bytes = |_: u64, into: &mut [u8]| into.fill(3);
        assert!(changed(200, true, bytes).contains(&(start, 9)));
        assert!(!changed(300, true, bytes).iter().any(|c| c.0 == start));
        // The fill that follows finds every level: nothing held back.
        assert!(fill(&memory(&layout, 0), 0));
        assert_eq!(shown_from(serial), 0);
        // Noted again and the copy goes.
        assert!(fill(&memory(&layout, 3), 0));
        assert_eq!(shown_from(serial), 3);
        copy_gone(serial);
        assert_eq!(shown_from(serial), 0);
    }

    #[test]
    fn the_watch_looks_at_a_texture_every_few_frames() {
        let layout = layout(512, 512, 10, Swizzle::SW_64KB_S);
        let (serial, start) = (u64::MAX - 78, 0x7100_0000);
        let tiled = memory(&layout, 1);
        assert!(filled(&Fill { serial, base: 0, staged: 0, layout: &layout, tiled: &tiled, start, resource: 5 }, |_, _| true));
        // The reads of this texture's memory in one call of the watch.
        let look = |frame: u64| {
            let mut reads = 0;
            changed(frame, false, |at, into: &mut [u8]| {
                if (start..start + layout.size).contains(&at) {
                    reads += 1;
                }
                into.fill(0);
            });
            reads
        };
        assert!(look(1000) > 0);
        assert_eq!(look(1000 + EVERY - 1), 0, "not looked at again before {EVERY} frames");
        assert!(look(1000 + EVERY) > 0);
        copy_gone(serial);
    }

    #[test]
    fn a_level_before_the_staging_buffers_first_is_looked_at_once() {
        // A copy from level 0 limited to level 2; a fill of the levels from 1
        // on finds them: shown from 1, and level 0 was not read by it.
        let layout = layout(512, 512, 10, Swizzle::SW_64KB_S);
        let (serial, start) = (u64::MAX - 79, 0x7200_0000);
        let fill = |tiled: &[u8], staged: u32| {
            filled(&Fill { serial, base: 0, staged, layout: &layout, tiled, start, resource: 6 }, |_, _| true)
        };
        assert!(fill(&memory(&layout, 2), 0));
        // (A staging buffer from level 1 holds the bytes up to that level's end.)
        let from_one = memory(&layout, 1);
        assert!(fill(&from_one[..layout.bytes_from(1) as usize], 1));
        assert_eq!(shown_from(serial), 1);
        // Its print is not known: the first look tells it, the next does not.
        let zeros = |_: u64, into: &mut [u8]| into.fill(0);
        assert!(changed(5000, true, zeros).contains(&(start, 6)));
        assert!(!changed(5100, true, zeros).iter().any(|c| c.0 == start));
        copy_gone(serial);
    }
}
