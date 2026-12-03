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
//!   all mapped, whose pages are all mapped ([`first_holding_in`]). A proper mip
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
//! ([`level_spans_in`]); never one made level by level (`crate::tiles` has its
//! own first level shown).
//!
//! `DILIH_FILLED_ARRAYS=1` (off): two-dimensional textures of several slices
//! too ([`slices_of`]). Their slices follow each other in memory, each with
//! its whole chain of levels, and a title that streams one maps the same
//! levels of every slice (runs AO26 and AO27: 512 x 512 arrays of three
//! slices, 1,179,648 bytes, with 196,608 or 393,216 mapped for the whole
//! run: the levels from 2 or from 1 on of each slice). A level of an array
//! holds bytes when the pages of every slice's part of it are mapped and no
//! slice has zeros there that has bytes in its smallest levels
//! ([`first_holding_in`]); the watch reads the lacking level in every slice
//! ([`print_slices`]). Without the switch an array is uploaded with zeros
//! in the levels that are not there and shown from the level its view
//! names, and it is not uploaded again while no more of it is mapped than at
//! its last upload (`crate::draw`, "in part, no more than at its last
//! upload"), whatever was written into the pages that were.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use dilih_formats::texture::{Dimension, Layout};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
};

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

/// `DILIH_FILLED_ARRAYS=1` (off; nothing without [`on`]): textures of
/// several slices are taken too.
pub(crate) fn arrays_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    on() && *ON.get_or_init(|| std::env::var_os("DILIH_FILLED_ARRAYS").is_some_and(|v| v == "1"))
}

/// The slices of `layout` and the bytes from one to the next, if its levels
/// can be told apart: a two-dimensional texture of one sample whose slices
/// each hold their whole chain, of one slice or, with `arrays`, of several.
/// `None`: 3D, thick, several samples, or an array without `arrays`.
pub(crate) fn slices_of(layout: &Layout, arrays: bool) -> Option<(usize, usize)> {
    let flat = !layout.thick && layout.desc.dimension == Dimension::Tex2d && layout.desc.samples == 1;
    (flat && (layout.slices == 1 || arrays && layout.slices > 1)).then_some((layout.slices as usize, layout.slice_size as usize))
}

/// The bytes of title memory level `level` of `layout` is read from in its
/// first slice, counted from the texture's start: (start, bytes); in slice
/// `n`, [`slices_of`]'s bytes times `n` later. The smallest levels share
/// the slice's first block. `None`: no such level, or a layout whose levels
/// this cannot tell apart ([`slices_of`]).
pub(crate) fn span_in(layout: &Layout, level: u32, arrays: bool) -> Option<(usize, usize)> {
    let m = layout.mips.get(level as usize).filter(|_| slices_of(layout, arrays).is_some())?;
    Some(match m.tail {
        Some(_) => (0, layout.alignment.min(layout.slice_size) as usize),
        None => (m.offset as usize, (u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes)) as usize),
    })
}

/// [`level_spans_in`] of a texture of one slice (the tests').
#[cfg(test)]
fn level_spans(layout: &Layout, first: u32) -> Vec<(u32, usize, usize)> {
    level_spans_in(layout, first, false)
}

/// [`span_in`] for each level from `first` on, most detailed first: (level,
/// start, bytes), those of the first slice. The smallest levels, which share
/// a block, come last as one entry under the first of them. Empty for a
/// layout [`span_in`] does not take.
pub(crate) fn level_spans_in(layout: &Layout, first: u32, arrays: bool) -> Vec<(u32, usize, usize)> {
    let tail = layout.first_tail_mip.min(layout.mips.len() as u32);
    let mut out = Vec::new();
    for level in first..tail {
        match span_in(layout, level, arrays) {
            Some((start, len)) => out.push((level, start, len)),
            None => return Vec::new(),
        }
    }
    let shared = tail.max(first);
    if let Some((start, len)) = span_in(layout, shared, arrays) {
        out.push((shared, start, len));
    }
    out
}

/// [`first_holding_in`] of a texture of one slice (the tests').
#[cfg(test)]
fn first_holding(spans: &[(u32, usize, usize)], tiled: &[u8], there: impl FnMut(usize, usize) -> bool) -> Option<u32> {
    first_holding_in(spans, (1, 0), tiled, there)
}

/// The first level of `spans` that holds bytes, of a texture of `slices.0`
/// slices `slices.1` bytes apart ([`slices_of`]) read as `tiled` (its memory,
/// pages that are away as zeros); `spans` are those of its first slice.
/// `None`: no level holds any.
///
/// Of one slice: a level whose bytes are not all zero and that `there` says
/// is the texture's own (its pages all mapped; asked only of levels with
/// bytes). Of several: one slice at least has bytes there, no slice has
/// zeros there that has bytes in its smallest levels (the last of `spans`: a
/// slice of zeros there too is a layer the title left empty, and says
/// nothing), and `there` says so of every slice's part of it.
pub(crate) fn first_holding_in(
    spans: &[(u32, usize, usize)],
    slices: (usize, usize),
    tiled: &[u8],
    mut there: impl FnMut(usize, usize) -> bool,
) -> Option<u32> {
    let (count, stride) = (slices.0.max(1), slices.1);
    let bytes_of = |slice: usize, start: usize, len: usize| {
        let at = slice.saturating_mul(stride).saturating_add(start);
        tiled.get(at..at.saturating_add(len))
    };
    // (One slice: nothing to compare it with.)
    let empty: Vec<bool> = match spans.last() {
        Some(&(_, start, len)) if count > 1 => (0..count).map(|s| bytes_of(s, start, len).is_some_and(all_zero)).collect(),
        _ => vec![false; count],
    };
    spans
        .iter()
        .find(|&&(_, start, len)| {
            let mut any = false;
            for (slice, &left_empty) in empty.iter().enumerate() {
                match bytes_of(slice, start, len) {
                    // Past what was read: not judged.
                    None => return true,
                    Some(bytes) => {
                        let zeros = all_zero(bytes);
                        if zeros && !left_empty {
                            return false;
                        }
                        any |= !zeros;
                    }
                }
            }
            any && (0..count).all(|slice| there(slice * stride + start, len))
        })
        .map(|span| span.0)
}

/// The level a host copy is shown from after a fill of its levels from
/// `staged` on that found `found` the first to hold bytes ([`first_holding_in`];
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

/// [`print`] of `len` bytes at the same place in each of `slices.0` slices
/// `slices.1` bytes apart, as one number (of one slice: its [`print`]).
/// `read(offset, into)`: `offset` counted from those bytes in the first
/// slice. Never 0.
pub(crate) fn print_slices(len: usize, slices: (usize, usize), mut read: impl FnMut(usize, &mut [u8])) -> u64 {
    let mut all = 0u64;
    for slice in 0..slices.0.max(1) {
        let one = print(len, |at, into| read(slice * slices.1 + at, into));
        all = all.rotate_left(7) ^ one.wrapping_mul(2 * slice as u64 + 1);
    }
    all | 1
}

/// A host copy shown from a level past its own first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shown {
    /// The title's level it is shown from.
    from: u32,
    /// Where the texture's memory starts, and the title texture.
    start: u64,
    resource: usize,
    /// The level it lacks next (`from - 1`): its bytes from `start` on in
    /// the first slice (none: not known), the texture's slices
    /// ([`slices_of`]), and the print of those bytes in every slice
    /// ([`print_slices`]) when it was last filled or looked at (0: not read).
    lacks: (usize, usize),
    slices: (usize, usize),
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

/// (`DILIH_FILLED_ARRAYS`) Of textures of several slices, since the start:
/// host copies noted as shown from a later level; notes taken away by a fill
/// that found the level; textures the watch found changed; views that named
/// a level before the one shown and were moved to it ([`view_moved`]).
pub(crate) static ARRAYS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Views of textures of one slice that named a level before the one shown
/// and were moved to it, since the start ([`view_moved`]).
pub(crate) static MOVED: AtomicU64 = AtomicU64::new(0);

/// Whether a count is one a line is written for: the first `most`, then
/// every power of two.
fn worth_a_line(n: u64, most: u64) -> bool {
    n <= most || n.is_power_of_two()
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
    filled_in(fill, arrays_on(), there)
}

/// [`filled`] with [`slices_of`]'s `arrays`.
fn filled_in(fill: &Fill, arrays: bool, there: impl FnMut(usize, usize) -> bool) -> bool {
    let Some(slices) = slices_of(fill.layout, arrays) else {
        return false;
    };
    let spans = level_spans_in(fill.layout, fill.staged, arrays);
    if spans.is_empty() {
        return false;
    }
    let found = first_holding_in(&spans, slices, fill.tiled, there);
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
            let was = map.remove(&fill.serial).is_some();
            if was {
                N[1].fetch_add(1, Relaxed);
                remark(map);
            }
            drop(shown);
            if was && slices.0 > 1 {
                let n = ARRAYS[1].fetch_add(1, Relaxed) + 1;
                if worth_a_line(n, 32) {
                    tracing::info!(
                        address = format_args!("{:#x}", fill.start),
                        was_shown_from = old,
                        so_far = n,
                        "an array's larger levels hold bytes now: shown from its own first level again (DILIH_FILLED_ARRAYS)"
                    );
                }
            }
            return old != 0;
        }
        // The level it lacks next, and what its bytes are now (not read by
        // this fill if it lies before the staging buffer's first level).
        let lacks = span_in(fill.layout, new - 1, arrays).unwrap_or((0, 0));
        // (Read by this fill: in every slice.)
        let end = (slices.0 - 1).saturating_mul(slices.1).saturating_add(lacks.0).saturating_add(lacks.1);
        let read = lacks.1 != 0 && end <= fill.tiled.len();
        let before = map.get(&fill.serial).copied();
        let print = if read {
            print_slices(lacks.1, slices, |at, into| into.copy_from_slice(&fill.tiled[lacks.0 + at..lacks.0 + at + into.len()]))
        } else {
            // Not read by this fill: what an earlier fill or look made of
            // the same bytes stands (0: nothing yet, the first look tells).
            before.filter(|s| s.lacks == lacks).map_or(0, |s| s.print)
        };
        let looked = before.map_or(0, |s| s.looked);
        map.insert(fill.serial, Shown { from: new, start: fill.start, resource: fill.resource, lacks, slices, print, looked });
        remark(map);
        (old, new)
    };
    if old == 0 {
        N[0].fetch_add(1, Relaxed);
        said(fill, new);
    }
    if slices.0 > 1 && new != old {
        said_array(fill, slices, old, new);
    }
    new != old
}

/// The first level a two-dimensional view (of one texture or of an array)
/// shows; `None` for another kind of view.
pub(crate) fn first_level(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> Option<u32> {
    if desc.ViewDimension == D3D12_SRV_DIMENSION_TEXTURE2D {
        // SAFETY: the member its dimension says.
        let view = unsafe { desc.Anonymous.Texture2D };
        Some(view.MostDetailedMip)
    } else if desc.ViewDimension == D3D12_SRV_DIMENSION_TEXTURE2DARRAY {
        // SAFETY: the member its dimension says.
        let view = unsafe { desc.Anonymous.Texture2DArray };
        Some(view.MostDetailedMip)
    } else {
        None
    }
}

/// A view of host copy `serial` was made from the level the copy is shown
/// from: it named level `before` and names `after` now (levels of the copy;
/// [`first_level`]). Counted, and said of an array, when the two differ: the
/// title's view named a level that holds no bytes, and without this the
/// texture read as zeros there.
pub(crate) fn view_moved(serial: u64, before: Option<u32>, after: Option<u32>) {
    let (Some(before), Some(after)) = (before, after) else {
        return;
    };
    if before == after {
        return;
    }
    let slices = {
        let shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        shown.as_ref().and_then(|map| map.get(&serial)).map_or((1, 0), |s| s.slices)
    };
    if slices.0 <= 1 {
        MOVED.fetch_add(1, Relaxed);
        return;
    }
    let n = ARRAYS[3].fetch_add(1, Relaxed) + 1;
    if worth_a_line(n, 64) {
        tracing::info!(
            named_level = before,
            moved_to_level = after,
            slices = slices.0,
            slice_bytes = slices.1,
            copy = serial,
            so_far = n,
            "a view of an array named a level that holds no bytes: moved to the first level that does (DILIH_FILLED_ARRAYS; without it the view reads zeros there)"
        );
    }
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
        let now = print_slices(s.lacks.1, s.slices, |at, into| read(s.start + (s.lacks.0 + at) as u64, into));
        if now == s.print {
            continue;
        }
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        // (Filled again meanwhile: that fill's print stands.)
        if let Some(kept) = shown.as_mut().and_then(|map| map.get_mut(&serial)).filter(|kept| kept.print == s.print) {
            kept.print = now;
            N[3].fetch_add(1, Relaxed);
            if s.slices.0 > 1 {
                ARRAYS[2].fetch_add(1, Relaxed);
            }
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

/// (`DILIH_FILLED_ARRAYS`) A line for an array noted as shown from a later
/// level, or from another one than before: the first 64, then every power
/// of two.
fn said_array(fill: &Fill, slices: (usize, usize), old: u32, new: u32) {
    let n = if old == 0 { ARRAYS[0].fetch_add(1, Relaxed) + 1 } else { ARRAYS[0].load(Relaxed) };
    if !worth_a_line(n, 64) {
        return;
    }
    let d = &fill.layout.desc;
    tracing::info!(
        shown_from = new,
        was_shown_from = old,
        read_from = fill.staged,
        address = format_args!("{:#x}", fill.start),
        size = format_args!("{}x{}", d.width, d.height),
        levels = fill.layout.mips.len(),
        slices = slices.0,
        slice_bytes = slices.1,
        bytes = fill.layout.size,
        arrays_so_far = n,
        given_back_so_far = ARRAYS[1].load(Relaxed),
        found_changed_so_far = ARRAYS[2].load(Relaxed),
        views_moved_so_far = ARRAYS[3].load(Relaxed),
        "an array's larger levels hold no bytes yet (pages away, or mapped and not written): shown from the first level that does in every slice (DILIH_FILLED_ARRAYS)"
    );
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
        assert_eq!(span_in(&Layout::new(&array).unwrap(), 0, false), None);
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

    /// The array of runs AO26 and AO27: 512 x 512, eight levels, three
    /// slices, a block-compressed format of 16 bytes a block, 64 KiB blocks.
    fn array() -> Layout {
        let desc = Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth: 3,
            mips: 8,
            element_bytes: 16,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        Layout::new(&desc).unwrap()
    }

    /// An array's memory with bytes in the levels of each slice that `has`
    /// (slice, level) names (the levels of the shared block as its first).
    fn array_memory(layout: &Layout, has: impl Fn(usize, u32) -> bool) -> Vec<u8> {
        let (count, stride) = slices_of(layout, true).unwrap();
        let mut tiled = vec![0u8; layout.size as usize];
        for slice in 0..count {
            for (level, start, len) in level_spans_in(layout, 0, true) {
                if has(slice, level) {
                    tiled[slice * stride + start..slice * stride + start + len].fill(0x5a);
                }
            }
        }
        tiled
    }

    #[test]
    fn an_array_is_taken_only_with_the_switch_and_its_slices_follow_each_other() {
        let layout = array();
        // The bytes the runs' lines gave: 1,179,648, of which 196,608 are the
        // levels from 2 on of every slice and 393,216 those from 1 on.
        assert_eq!((layout.slices, layout.slice_size, layout.size), (3, 393_216, 1_179_648));
        assert_eq!(slices_of(&layout, false), None);
        assert_eq!(slices_of(&layout, true), Some((3, 393_216)));
        assert!(level_spans_in(&layout, 0, false).is_empty());
        let spans = level_spans_in(&layout, 0, true);
        assert_eq!(spans, vec![(0, 131_072, 262_144), (1, 65_536, 65_536), (2, 0, 65_536)]);
        assert_eq!(3 * spans[2].2, 196_608);
        assert_eq!(3 * (spans[2].2 + spans[1].2), 393_216);
        // One slice is taken either way, and is one slice.
        let one = layout_of_one();
        assert_eq!(slices_of(&one, false), slices_of(&one, true));
        assert_eq!(slices_of(&one, true).map(|s| s.0), Some(1));
        // A volume never.
        let volume = Desc {
            dimension: Dimension::Tex3d,
            width: 64,
            height: 64,
            depth: 8,
            mips: 4,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        assert_eq!(slices_of(&Layout::new(&volume).unwrap(), true), None);
    }

    fn layout_of_one() -> Layout {
        layout(512, 512, 8, Swizzle::SW_64KB_S)
    }

    #[test]
    fn an_arrays_level_holds_bytes_when_every_slice_does() {
        let layout = array();
        let slices = slices_of(&layout, true).unwrap();
        let spans = level_spans_in(&layout, 0, true);
        let find = |tiled: &[u8]| first_holding_in(&spans, slices, tiled, |_, _| true);
        // All of it; the levels from 2 on of every slice; nothing.
        assert_eq!(find(&array_memory(&layout, |_, _| true)), Some(0));
        assert_eq!(find(&array_memory(&layout, |_, level| level >= 2)), Some(2));
        assert_eq!(find(&vec![0; layout.size as usize]), None);
        // Level 1 written in two slices and not yet in the third: not shown.
        assert_eq!(find(&array_memory(&layout, |slice, level| level >= 2 || level == 1 && slice != 1)), Some(2));
        // A slice the title left empty at every level says nothing.
        assert_eq!(find(&array_memory(&layout, |slice, _| slice != 1)), Some(0));
        assert_eq!(find(&array_memory(&layout, |slice, level| slice != 1 && level >= 1)), Some(1));
        // Every slice's pages are asked for, and one slice's level away is the level away.
        let whole = array_memory(&layout, |_, _| true);
        let mut asked = Vec::new();
        let found = first_holding_in(&spans, slices, &whole, |start, len| {
            asked.push((start, len));
            // The third slice's level 0 is not all mapped.
            start != 2 * 393_216 + 131_072
        });
        assert_eq!(found, Some(1));
        let level = |slice: usize, at: usize, len: usize| (slice * 393_216 + at, len);
        assert_eq!(
            asked,
            vec![
                level(0, 131_072, 262_144),
                level(1, 131_072, 262_144),
                level(2, 131_072, 262_144),
                level(0, 65_536, 65_536),
                level(1, 65_536, 65_536),
                level(2, 65_536, 65_536),
            ]
        );
        // Of one slice it is the rule there was.
        let one = layout_of_one();
        let spans = level_spans(&one, 0);
        for from in 0..3 {
            let tiled = memory(&one, from);
            assert_eq!(first_holding_in(&spans, (1, 0), &tiled, |_, _| true), first_holding(&spans, &tiled, |_, _| true));
        }
        // A buffer that ends before a slice's level is not judged there.
        let short = &whole[..2 * 393_216];
        assert_eq!(first_holding_in(&level_spans_in(&layout, 0, true), slices, short, |_, _| true), Some(0));
    }

    #[test]
    fn a_print_of_slices_tells_a_change_in_any_of_them() {
        let zeros = |_: usize, into: &mut [u8]| into.fill(0);
        // Of one slice: the print there was.
        for len in [1, 64, 513, 65_536] {
            assert_eq!(print_slices(len, (1, 0), zeros), print(len, zeros));
            assert_eq!(print_slices(len, (1, 393_216), zeros), print(len, zeros));
        }
        let (len, stride) = (65_536usize, 393_216usize);
        let empty = print_slices(len, (3, stride), zeros);
        assert_ne!(empty, 0);
        assert_eq!(empty, print_slices(len, (3, stride), zeros));
        for slice in 0..3 {
            let other = print_slices(len, (3, stride), |from, into: &mut [u8]| {
                into.fill(0);
                // The first byte of the level in this slice alone.
                if from == slice * stride {
                    into[0] = 9;
                }
            });
            assert_ne!(other, empty, "slice {slice}");
        }
        // Nothing is read outside the level's bytes in each slice.
        print_slices(len, (3, stride), |from, into: &mut [u8]| assert!(from % stride + into.len() <= len && from / stride < 3));
    }

    /// The registry is one for the process: these serials are this test's.
    #[test]
    fn an_array_is_noted_watched_in_every_slice_and_made_whole() {
        let layout = array();
        let (serial, start) = (u64::MAX - 80, 0x7300_0000u64);
        let fill = |tiled: &[u8], arrays: bool| {
            filled_in(&Fill { serial, base: 0, staged: 0, layout: &layout, tiled, start, resource: 11 }, arrays, |_, _| true)
        };
        // Without the switch nothing is noted of an array.
        assert!(!fill(&array_memory(&layout, |_, level| level >= 2), false));
        assert_eq!(shown_from(serial), 0);
        // With it: the levels from 2 on are there, shown from 2.
        let (noted, moved) = (ARRAYS[0].load(Relaxed), ARRAYS[3].load(Relaxed));
        assert!(fill(&array_memory(&layout, |_, level| level >= 2), true));
        assert_eq!(shown_from(serial), 2);
        assert!(ARRAYS[0].load(Relaxed) > noted);
        // A view the title wrote from level 1 is moved, and that is counted; one from 2 is not.
        view_moved(serial, Some(1), Some(2));
        view_moved(serial, Some(2), Some(2));
        view_moved(serial, None, Some(2));
        assert_eq!(ARRAYS[3].load(Relaxed), moved + 1);
        // The watch: level 1 as the fill read it in every slice.
        let zeros = |_: u64, into: &mut [u8]| into.fill(0);
        assert!(!changed(100, true, zeros).iter().any(|c| c.0 == start));
        // Its bytes come in the third slice alone: told once.
        let third = |at: u64, into: &mut [u8]| {
            let within = (start + 2 * 393_216 + 65_536..start + 2 * 393_216 + 131_072).contains(&at);
            into.fill(if within { 4 } else { 0 });
        };
        assert!(changed(200, true, third).contains(&(start, 11)));
        assert!(!changed(300, true, third).iter().any(|c| c.0 == start));
        // The fill that follows finds level 1 in one slice only: still from 2.
        assert!(!fill(&array_memory(&layout, |slice, level| level >= 2 || level == 1 && slice == 2), true));
        assert_eq!(shown_from(serial), 2);
        // Then in all: from 1, and at last whole.
        assert!(fill(&array_memory(&layout, |_, level| level >= 1), true));
        assert_eq!(shown_from(serial), 1);
        let given_back = ARRAYS[1].load(Relaxed);
        assert!(fill(&array_memory(&layout, |_, _| true), true));
        assert_eq!(shown_from(serial), 0);
        assert!(ARRAYS[1].load(Relaxed) > given_back);
    }

    #[test]
    fn a_views_first_level_is_read_and_a_moved_view_of_one_slice_is_counted() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_SHADER_RESOURCE_VIEW_DESC_0, D3D12_SRV_DIMENSION, D3D12_SRV_DIMENSION_TEXTURECUBE, D3D12_TEX2D_ARRAY_SRV,
            D3D12_TEX2D_SRV, D3D12_TEXCUBE_SRV,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        let view = |kind: D3D12_SRV_DIMENSION, of: D3D12_SHADER_RESOURCE_VIEW_DESC_0| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: kind,
            Shader4ComponentMapping: 5768,
            Anonymous: of,
        };
        let flat = view(
            D3D12_SRV_DIMENSION_TEXTURE2D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 3, MipLevels: 5, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
            },
        );
        assert_eq!(first_level(&flat), Some(3));
        let array = view(
            D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 1,
                    MipLevels: 7,
                    FirstArraySlice: 0,
                    ArraySize: 3,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        );
        assert_eq!(first_level(&array), Some(1));
        let cube = view(
            D3D12_SRV_DIMENSION_TEXTURECUBE,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCube: D3D12_TEXCUBE_SRV { MostDetailedMip: 2, MipLevels: 4, ResourceMinLODClamp: 0.0 },
            },
        );
        assert_eq!(first_level(&cube), None);
        // A copy nothing is noted of is one of one slice.
        let moved = MOVED.load(Relaxed);
        view_moved(u64::MAX - 81, Some(0), Some(2));
        view_moved(u64::MAX - 81, Some(2), Some(2));
        assert_eq!(MOVED.load(Relaxed), moved + 1);
        // The lines: the first few, then the powers of two.
        assert!(worth_a_line(1, 64) && worth_a_line(64, 64) && !worth_a_line(65, 64) && worth_a_line(128, 64) && !worth_a_line(129, 64));
    }
}
