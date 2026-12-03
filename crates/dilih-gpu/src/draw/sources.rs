//! (`DILIH_BAKE_TRACE`, `crate::baketrace`) The textures a draw may pick,
//! and what the title and the host hold of each.
//!
//! A draw's shaders read textures through its tables, or pick them from the
//! heap by a number they take from a buffer. Which numbers a draw's shaders
//! take is not known to the translation (they are computed, per lane):
//! [`State::named_slots`] guesses them as the frame listing does
//! (`State::slots_text`, diagnostics builds): every word of the draw's small
//! buffers and constants that is the number of a slot holding a texture
//! view, and the same in the two records the title's character shaders read
//! (the material's, at the offset the draw's constants hold; the global one,
//! at the offset the second root constant holds). A word that is a small
//! number by chance names a slot too: what is found is a candidate, and says
//! so where it is written.

use super::*;
use crate::baketrace::{Bake, Held, Moments, Source};
use crate::descriptor::Heap;
use crate::descriptor::host::HostHeap;

/// Where a draw names a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    /// A texture its table holds: read through the table, a source for sure.
    Table,
    /// A word of a small buffer or of constants its table holds.
    Word,
    /// A word of the material's record.
    Material,
    /// A word of the global record.
    Global,
    /// A word of its root constants.
    Root,
}

/// A slot a draw names: how, in which root parameter, at which dword of
/// its table, and at which byte of the buffer or record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Named {
    slot: u32,
    how: How,
    root: u8,
    dwords: u32,
    at: u32,
}

impl Named {
    fn text(&self) -> String {
        let Named { root, dwords, at, .. } = *self;
        match self.how {
            How::Table => format!("table {root}+{dwords} (read through the table)"),
            How::Word => format!("table {root}+{dwords} byte {at:#x}"),
            How::Material => format!("the material's record byte {at:#x}"),
            How::Global => format!("the global record byte {at:#x}"),
            How::Root => format!("root constants {root} word {at}"),
        }
    }
}

/// The largest buffer looked at for slot numbers, and the bytes of it (or
/// of a record) looked at: of a draw of the frame looked at, and of a bake
/// draw, which is rare and whose buffers nobody knows.
const SMALL: (u64, usize) = (4096, 1024);
const SMALL_BAKE: (u64, usize) = (64 << 10, 8192);

/// The numbers of slots with a texture view among the first `most` of the
/// `len` bytes at `address`, each added to `out` once as `how`.
#[allow(clippy::too_many_arguments)] // where the words are, and where they are named
fn words_named(out: &mut Vec<Named>, heap: &Heap, address: u64, len: u64, most: usize, how: How, root: u8, dwords: u32) {
    let mut bytes = vec![0u8; (len.min(most as u64) as usize) & !3];
    if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
        return;
    }
    let words: Vec<u32> = bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
    slots_named(out, heap, &words, |at| Named { slot: 0, how, root, dwords, at: at as u32 * 4 });
}

/// [`crate::baketrace::names`] of `words` in `heap`, each new one added to
/// `out` as `named(word index)` says.
fn slots_named(out: &mut Vec<Named>, heap: &Heap, words: &[u32], named: impl Fn(usize) -> Named) {
    let found = crate::baketrace::names(words, |index| {
        heap.handle(index).and_then(crate::descriptor::view).as_ref().is_some_and(crate::descriptor::host::is_texture_view)
    });
    for (at, slot) in found {
        if !out.iter().any(|n| n.slot == slot) {
            out.push(Named { slot, ..named(at) });
        }
    }
}

/// The level a view shows first, the slices it shows (first, how many),
/// clamped to what a texture of `levels` levels and `layers` layers has.
fn view_part(view: &[u32], levels: u32, layers: u32) -> (u32, (u32, u32)) {
    let (first, _, slice, slices) = crate::bakesrc::view_levels(view);
    let slice = slice.min(layers.saturating_sub(1));
    (first.min(levels.saturating_sub(1)), (slice, slices.min(layers.max(1) - slice).max(1)))
}

/// The closer look at a source: the memory at `memory` of the texture `d`
/// describes is read, a letter a level noted from level `first` on of the
/// slices `slices` its view shows, the ledger's span set to the first of
/// them, and whether host copy `copy` holds those bytes returned.
fn look_closely(
    s: &mut Source,
    memory: *const u8,
    d: &crate::resource::ResourceDesc,
    first: u32,
    slices: (u32, u32),
    copy: Option<&crate::resource::HostTexture>,
) -> Option<bool> {
    let texture = crate::resource::texture_layout(d).filter(|t| t.planes.len() == 1)?;
    let layout = &texture.planes[0].layout;
    let (levels, holds) = crate::texture::read_as_held(memory, layout, copy, |tiled, holds| {
        let there = |start: usize, len: usize| crate::texture::committed(memory.wrapping_add(start), len);
        (crate::baketrace::letters(layout, first, slices, tiled, there), holds)
    });
    s.levels = levels;
    if let (Some((start, len)), Some((_, stride))) = (crate::filled::span_in(layout, first, true), crate::filled::slices_of(layout, true)) {
        s.span = (memory as u64 + (slices.0 as usize * stride + start) as u64, len as u64);
    }
    holds
}

/// What title slot `slot` of `heap` holds, if it is a texture view, and what
/// the host has for it. `close(wrong, bytes)`: whether its memory (`bytes`)
/// is read for the closer look, asked when some of it is mapped; `wrong`:
/// something is not as it should be at first sight.
fn slot_source(heap: &Heap, host: &HostHeap, slot: u32, close: impl FnOnce(bool, u64) -> bool) -> Option<Source> {
    use std::sync::atomic::Ordering::Relaxed;
    let handle = heap.handle(slot)?;
    let view = crate::descriptor::view(handle)?;
    let shows = if host.shows_none(slot) { None } else { Some(host.texture_slot_made_from(slot, handle)) };
    let mut s = Source { slot, shows, looked_us: crate::baketrace::now_us(), ..Source::default() };
    let held_of = |copy: &crate::resource::HostTexture| Held {
        base: copy.base,
        shown_from: crate::filled::shown_from(copy.serial),
        uploads: copy.uploads.load(Relaxed),
        holds: None,
    };
    match &view {
        View::Placed(false, resource, desc) if resource[0] != 1 => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let len = crate::resource::placed_bytes_from(resource, crate::resource::first_mip(desc)).unwrap_or(1);
            let mapped = crate::texture::mapped_bytes(address as *const u8, len as usize);
            let (first, slices) = view_part(desc, resource[7] >> 16, resource[7] & 0xffff);
            let texture = crate::resource::placed_known(address, resource);
            let copy = texture.and_then(crate::resource::made_copy);
            let mut held = copy.as_deref().map(held_of);
            s.what = format!("{}; {}", crate::bakesrc::shape(resource), crate::bakesrc::view_text(desc));
            (s.first, s.mapped, s.len, s.span) = (first, mapped, len, (address, len));
            let mut more = Vec::new();
            match host.texture_slot_mapped(slot) {
                0 => {}
                at_last => more.push(format!("last uploaded in part with {at_last} bytes mapped")),
            }
            match texture {
                None => more.push("no texture made for this memory yet".to_owned()),
                Some(texture) if crate::texture::is_staged(texture) => more.push("read through tables (it has a staging buffer)".to_owned()),
                Some(_) => {}
            }
            s.more = more.join(", ");
            let wrong = shows != Some(true) || mapped < len || held.is_some_and(|h| h.shown_from > first);
            if mapped != 0 && close(wrong, len) {
                // SAFETY: 56 bytes in the description's layout.
                let d = unsafe { resource.as_ptr().cast::<crate::resource::ResourceDesc>().read_unaligned() };
                let holds = look_closely(&mut s, address as *const u8, &d, first, slices, copy.as_deref());
                if let Some(held) = &mut held {
                    held.holds = holds;
                }
            }
            s.held = held;
        }
        View::Shader(object, desc) if crate::resource::buffer_bytes(*object as This).is_none() => {
            let object = *object as This;
            let (width, height, format) = crate::resource::texture_kind(object).unwrap_or((0, 0, 0));
            let copy = crate::resource::made_copy(object);
            let mut held = copy.as_deref().map(held_of);
            let fills = crate::resource::title_fills(object);
            let kind = if crate::texture::host_wrote(object as usize) {
                "the host wrote it by a copy or resolve"
            } else if fills {
                "the title fills it"
            } else {
                "the host's own: a target, depth or unordered access"
            };
            s.what = format!("a texture object {width}x{height} format {format} ({kind})");
            // One the title fills lies in its memory too.
            if fills && let Some((memory, d)) = crate::resource::texture_memory(object) {
                let len = crate::resource::texture_layout(&d).filter(|t| t.planes.len() == 1).map_or(0, |t| t.planes[0].layout.size);
                let mapped = if len == 0 { 0 } else { crate::texture::mapped_bytes(memory, len as usize) };
                (s.mapped, s.len, s.span) = (mapped, len, (memory as u64, len));
                let (first, slices) = match desc {
                    Some(view) => view_part(view, u32::MAX, u32::MAX),
                    None => (0, (0, u32::MAX)),
                };
                s.first = first;
                if let Some(view) = desc {
                    s.what.push_str(&format!("; {}", crate::bakesrc::view_text(view)));
                }
                let wrong = shows != Some(true) || mapped < len || held.is_some_and(|h| h.shown_from > first);
                if mapped != 0 && close(wrong, len) {
                    let holds = look_closely(&mut s, memory, &d, first, slices, copy.as_deref());
                    if let Some(held) = &mut held {
                        held.holds = holds;
                    }
                }
            }
            s.held = held;
        }
        _ => return None,
    }
    s.before = crate::baketrace::times_of(s.span.0, s.span.1);
    Some(s)
}

/// A pipeline's programs, the first sixteen letters of each.
fn programs(p: &HostPipeline) -> String {
    p.stages.iter().map(|s| s.shader.hash.get(..16).unwrap_or(s.shader.hash.as_str())).collect::<Vec<_>>().join("+")
}

impl State {
    /// The slots a graphics draw with `p` may pick textures from, each once
    /// with where it is named first (the module's text): a guess, but for
    /// the textures its tables hold. `bake`: a bake draw, more of whose
    /// buffers is looked at.
    pub(super) fn named_slots(&self, p: &HostPipeline, heap: &Heap, bake: bool) -> Vec<Named> {
        let (small, most) = if bake { SMALL_BAKE } else { SMALL };
        // Where the title's character shaders keep slot numbers
        // (`State::slots_text`): the dwords of the tables' entries.
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let roots = self.roots_ref(false);
        let table = |root: u8| match roots.get(usize::from(root)) {
            Some(Root::Table(table)) => Some(*table),
            _ => None,
        };
        let entry = |root: u8, dwords: u32| crate::descriptor::view(table(root)? + u64::from(dwords) * 4);
        let mut out = Vec::new();
        let mut material = None;
        let (mut materials, mut global, mut constants) = (false, false, None);
        for stage in &p.stages {
            let used = &stage.translated().used;
            materials |= used.iter().any(|u| u.root == RootType::Table && u.slot == 0 && u.table_offset_dwords == MATERIALS);
            global |= used.iter().any(|u| u.root == RootType::Table && u.slot == 0 && u.table_offset_dwords == GLOBAL);
            constants = constants.or(used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot));
            for u in used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                    continue;
                };
                let range = match &view {
                    View::Constant(address, size) => Some((*address, u64::from(*size))),
                    other => crate::descriptor::host::buffer_range(other),
                };
                match range {
                    // A small buffer or constants: its words.
                    Some((address, len)) if len <= small => {
                        words_named(&mut out, heap, address, len, most, How::Word, u.slot, u.table_offset_dwords);
                        if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                            let mut word = [0u8; 4];
                            if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                                material = Some(u64::from(u32::from_le_bytes(word)));
                            }
                        }
                    }
                    Some(_) => {}
                    // A texture read through the table: the title slot it sits in.
                    None => {
                        let slot = table(u.slot).and_then(|start| heap.index(start + u64::from(u.table_offset_dwords) * 4));
                        if let Some(slot) = slot
                            && crate::descriptor::host::is_texture_view(&view)
                            && !out.iter().any(|n: &Named| n.slot == slot)
                        {
                            out.push(Named { slot, how: How::Table, root: u.slot, dwords: u.table_offset_dwords, at: 0 });
                        }
                    }
                }
            }
        }
        // The material's record: the slots at its start, and 512 bytes of
        // them from byte 1936 on.
        if let Some(at) = material
            && materials
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            if at + 64 <= len {
                words_named(&mut out, heap, base + at, 64, 64, How::Material, 0, MATERIALS);
            }
            if at + 1936 + 512 <= len {
                let before = out.len();
                words_named(&mut out, heap, base + at + 1936, 512, 512, How::Material, 0, MATERIALS);
                for n in &mut out[before..] {
                    n.at += 1936;
                }
            }
        }
        // The global record, at the offset the second root constant holds.
        if global
            && let Some(Root::Constants(words)) = constants.and_then(|root| roots.get(usize::from(root)))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
            && u64::from(at) + 64 <= len
        {
            words_named(&mut out, heap, base + u64::from(at), 64, 64, How::Global, 0, GLOBAL);
        }
        // The root constants themselves.
        for (root, words) in roots.iter().enumerate() {
            if let Root::Constants(words) = words {
                slots_named(&mut out, heap, words, |at| Named { slot: 0, how: How::Root, root: root as u8, dwords: 0, at: at as u32 });
            }
        }
        out
    }

    /// A bake draw's pass has run and its uploads with it: the slots the
    /// draw names and those the pass met not all there (`met`: the first of
    /// them, and how many) are looked at and handed to `crate::baketrace`.
    /// `read_us`: when the pass began; `ran`: whether it ran.
    #[allow(clippy::too_many_arguments)] // one call, with what the bake branch has at hand
    pub(super) fn bake_traced(
        &self,
        list: &HostList,
        p: &HostPipeline,
        heap: &Heap,
        host: &HostHeap,
        frame: u64,
        read_us: u64,
        met: &(Vec<u32>, usize),
        ran: bool,
    ) {
        /// Sources looked at for one bake: of those it names, and of those
        /// only the pass met.
        const NAMED_MOST: usize = 48;
        const MET_MOST: usize = 16;
        let named = self.named_slots(p, heap, true);
        let tabled = named.iter().filter(|n| n.how == How::Table).count();
        let mut sources = Vec::new();
        for n in named.iter().take(NAMED_MOST) {
            if let Some(mut s) = slot_source(heap, host, n.slot, |_, _| true) {
                s.from = n.text();
                s.met = met.0.contains(&n.slot);
                sources.push(s);
            }
        }
        for &slot in met.0.iter().filter(|&&slot| !named.iter().any(|n| n.slot == slot)).take(MET_MOST) {
            if let Some(mut s) = slot_source(heap, host, slot, |_, _| true) {
                s.met = true;
                sources.push(s);
            }
        }
        let target = match self.targets.first().and_then(|&t| crate::resource::texture_kind(t as This)) {
            Some((width, height, _)) => format!("target {width}x{height}"),
            None => "no target known".to_owned(),
        };
        // The title's submission is found by the recording the draw is in, or by its list.
        let key = crate::list::thin::translating().unwrap_or_else(|| crate::baketrace::list_key(std::ptr::from_ref(list) as usize));
        crate::baketrace::bake(Bake {
            frame,
            read_us,
            done_us: crate::baketrace::now_us(),
            key,
            what: format!("programs {}, {target}", programs(p)),
            named: named.len(),
            tabled,
            met: met.1,
            ran,
            sources,
            id: 0,
            moments: Moments::default(),
        });
    }

    /// A draw of the frame `crate::baketrace` looks at
    /// (`crate::baketrace::census_frame`): the slots it names that nobody
    /// looked at in this frame are, and those not whole are handed over with
    /// the draw's programs.
    pub(super) fn draw_traced(&self, p: &HostPipeline) {
        let Some(heap) = self.heaps.iter().filter(|&&h| h != 0).map(|&h| crate::descriptor::heap(h as This)).find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        let named = self.named_slots(p, heap, false);
        let slots: Vec<u32> = named.iter().map(|n| n.slot).collect();
        let namer = |slot: u32| {
            let at = named.iter().find(|n| n.slot == slot).map(Named::text).unwrap_or_default();
            format!("programs {} at {at}", programs(p))
        };
        for slot in crate::baketrace::census_draw(&slots, namer) {
            let close = |wrong: bool, bytes: u64| wrong || crate::baketrace::census_close(bytes);
            if let Some(mut s) = slot_source(heap, host, slot, close) {
                s.from = named.iter().find(|n| n.slot == slot).map(Named::text).unwrap_or_default();
                crate::baketrace::census_slot(s, namer(slot));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_slot_says_where_it_is_named() {
        let named = |how: How| Named { slot: 9, how, root: 1, dwords: 56, at: 0x1c }.text();
        assert_eq!(named(How::Table), "table 1+56 (read through the table)");
        assert_eq!(named(How::Word), "table 1+56 byte 0x1c");
        assert_eq!(named(How::Material), "the material's record byte 0x1c");
        assert_eq!(named(How::Global), "the global record byte 0x1c");
        assert_eq!(named(How::Root), "root constants 1 word 28");
    }

    #[test]
    fn a_views_part_is_kept_within_its_texture() {
        // An array view of the levels from 1 on of slices 0 to 2, of a texture of 8 levels and 3 layers.
        let mut view = [0u32; 16];
        (view[1], view[4], view[5], view[6], view[7]) = (5, 1, 7, 0, 3);
        assert_eq!(view_part(&view, 8, 3), (1, (0, 3)));
        // A view that names more than the texture has.
        (view[4], view[6], view[7]) = (12, 5, 9);
        assert_eq!(view_part(&view, 8, 3), (7, (2, 1)));
        // A plain view shows the texture's one layer; one of all of an array, all its layers.
        let mut plain = [0u32; 16];
        (plain[1], plain[4]) = (4, 2);
        assert_eq!(view_part(&plain, 8, 1), (2, (0, 1)));
        assert_eq!(view_part(&plain, 8, 6), (2, (0, 6)));
        // Nothing known of the texture: as the view says.
        assert_eq!(view_part(&plain, u32::MAX, u32::MAX), (2, (0, u32::MAX)));
    }
}
