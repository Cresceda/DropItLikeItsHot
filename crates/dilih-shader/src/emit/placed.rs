//! `DILIH_PLACED_OFFSET`: the host's placed words of a heap slot, added to the raw reads and
//! writes a program makes through a descriptor table's view of a buffer
//! ([`super::super::placed_offset`]). A child module of the emitter so it shares its state
//! (and keeps `lower.rs` under the size cap).

use std::collections::HashMap;

use super::{Attr, Bin, Fields, Lower, NULL, Operand, Reg, RootType, Source, Tag, V, Val, pred};

/// (`DILIH_PLACED_OFFSET`) The host's placed words of a heap slot ([`Lower::placed`]): the
/// byte the title's view begins at in the slot's view, the title's view's bytes, and the
/// second word as read (the bytes' complement: 0 where the host gave none).
#[derive(Clone, Copy)]
pub(super) struct Placed {
    pub(super) base: V,
    pub(super) size: V,
    pub(super) cut: V,
    /// The block the words were read in.
    at: usize,
}

/// (`DILIH_PLACED_LEAN`) What a program made once for all its reads through placed words.
#[derive(Default)]
pub(super) struct Lean {
    /// Heap slots made in the first block, by the table pointer's value there and the
    /// descriptor's byte in the table ([`Lower::placed_home`]).
    slots: HashMap<(V, u32), V>,
    /// The limits made beside a slot's words, by the words' size and the dword of a load
    /// ([`Lower::placed_limit`]).
    limits: HashMap<(V, u32), V>,
}

impl Lower<'_> {
    /// (`DILIH_PLACED_OFFSET`) Notes the heap slot `slot` of `h`, a handle just made for
    /// `src`, if it is a raw buffer's through a view of a descriptor table: the reads and
    /// writes through it add the host's placed words of that slot ([`Self::placed`]). A
    /// view the program picks from the heap by an index is the title's own slot, where the
    /// host puts no view with words.
    pub(super) fn placed_note(&mut self, src: &Source, h: V, slot: V, sampler: bool, props: (u32, u32)) {
        if sampler || props.0 & 0xFF != 11 || !super::super::placed_offset() {
            return;
        }
        // (`DILIH_PLACED_LEAN`) An unordered view: the host serves none from a whole copy,
        // its words are zero, and nothing is added.
        let lean = super::super::placed_lean();
        if lean && props.0 & 0x1000 != 0 {
            return;
        }
        let tabled = |leaf: &&Source| {
            let (Source::Loaded { load, .. } | Source::Fetched { load, .. }) = leaf else {
                return false;
            };
            self.scalar
                .get(load)
                .and_then(|a| self.x.native.layout.get(a.param))
                .is_some_and(|p| p.root == RootType::Table)
        };
        if !src.leaves().iter().any(tabled) {
            return;
        }
        // (`DILIH_PLACED_LEAN`) The same slot as made in the first block, where it can be.
        let slot = if lean { self.placed_home(src).unwrap_or(slot) } else { slot };
        self.placed_index.insert(h, slot);
        self.placed_asked(h);
    }

    /// (`DILIH_PLACED_LEAN`) The heap slot of the descriptor `src` computed in the
    /// program's first block, as `heap_index` computes it where the handle is made: for
    /// a descriptor loaded at a fixed place of a table whose pointer is a value of that
    /// block (user data). One for every handle of the same descriptor, so its words are
    /// read once ([`Self::placed`]). `None`: it is not known there.
    fn placed_home(&mut self, src: &Source) -> Option<V> {
        let Source::Loaded { load, first } = *src else {
            return None;
        };
        let li = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Smem { base: Operand::Scalar { code, .. }, offset, soffset: Operand::Scalar { code: NULL, .. }, .. } = &li.fields
        else {
            return None;
        };
        let base = li.read(Reg::S(*code))?;
        let k = (*offset as u32).wrapping_add(4 * u32::from(first));
        let Some(&Val::I32(x)) = self.vals.get(&base) else {
            return None;
        };
        let entry = self.s.entry;
        if !self.s.m.made_in(entry, x) {
            return None;
        }
        if let Some(&slot) = self.lean.slots.get(&(x, k)) {
            return Some(slot);
        }
        let kv = self.s.m.i32(k);
        let addr = self.s.m.bin(entry, Bin::Add, x, kv);
        let five = self.s.m.i32(5);
        let slot = self.s.m.bin(entry, Bin::LShr, addr, five);
        self.lean.slots.insert((x, k), slot);
        Some(slot)
    }

    /// (`DILIH_PLACED_OFFSET`) Counts a handle with placed words asked for by code that
    /// does not add them ([`super::super::PLACED_UNBASED`]).
    pub(super) fn placed_asked(&mut self, h: V) {
        if self.placed_scope == 0 && self.placed_index.contains_key(&h) {
            super::super::PLACED_UNBASED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// (`DILIH_PLACED_OFFSET`) The host's placed words of the slot the raw buffer handle
    /// `h` was made at ([`super::super::shader::PLACED_WORDS_AT`]), read in the current block;
    /// `None` for a handle without any (the switch off, a root view, a view picked from
    /// the heap, anything but a raw buffer).
    pub(super) fn placed(&mut self, h: V) -> Option<Placed> {
        let &slot = self.placed_index.get(&h)?;
        // (`DILIH_PLACED_LEAN`) Once a program, in its first block, for a slot made there.
        let c = if super::super::placed_lean() && self.s.m.made_in(self.s.entry, slot) { self.s.entry } else { self.cur };
        let key = (c, slot);
        if let Some(&p) = self.placed_words.get(&key) {
            return Some(p);
        }
        // Inside the table whatever the index, as the strides are read (`slot_word`).
        let last = self.s.m.i32(super::super::shader::SLOT_STRIDES_COUNT - 1);
        let i32t = self.s.t.i32;
        let slot = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[slot, last]);
        self.s.m.tag(slot, Tag::Clamp);
        let three = self.s.m.i32(3);
        let byte = self.s.m.bin(c, Bin::Shl, slot, three);
        let first = self.s.m.i32(4 * super::super::shader::PLACED_WORDS_AT);
        let byte = self.s.m.bin(c, Bin::Add, byte, first);
        let t = self.s.root_srv_handle(super::super::shader::SLOT_TABLE_STRIDES);
        let iu = self.s.m.undef(self.s.t.i32);
        let mask = self.s.m.i8(3);
        let align = self.s.m.i32(4);
        let r = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[t, byte, iu, mask, align],
        );
        // (`as_int` casts in the current block: the words' own for these two.)
        let cur = std::mem::replace(&mut self.cur, c);
        let base = self.s.m.extract(c, r, 0);
        let base = self.as_int(base);
        let cut = self.s.m.extract(c, r, 1);
        let cut = self.as_int(cut);
        self.cur = cur;
        let ones = self.s.m.i32(u32::MAX);
        let size = self.s.m.bin(c, Bin::Xor, cut, ones);
        let p = Placed { base, size, cut, at: c };
        self.placed_words.insert(key, p);
        Some(p)
    }

    /// (`DILIH_PLACED_OFFSET`) The bytes of the title's view from its byte `addr` on (0
    /// from its end on).
    fn placed_left(&mut self, p: Placed, addr: V) -> V {
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let inside = self.s.m.cmp(c, pred::IULT, addr, p.size);
        let left = self.s.m.bin(c, Bin::Sub, p.size, addr);
        self.s.m.select(c, inside, left, zero)
    }

    /// (`DILIH_PLACED_LEAN`) The limit of dword `k` of a load through the words `p`: the
    /// dword at bytes `addr + 4k .. addr + 4k + 4` is whole inside the title's view of
    /// `size` bytes exactly when `addr` is below `max(size, 4k + 3) - (4k + 3)` (the
    /// title's bytes less the dword's last byte; 0, so never, where there are not that
    /// many). The same dwords as [`Self::placed_left`] keeps, for any size and address.
    /// Made once beside the words, in their block.
    fn placed_limit(&mut self, p: Placed, k: u32) -> V {
        if let Some(&limit) = self.lean.limits.get(&(p.size, k)) {
            return limit;
        }
        let last = self.s.m.i32(4 * k + 3);
        let i32t = self.s.t.i32;
        // (`dx.op.binary` UMax.)
        let most = self.s.op(p.at, "binary.i32", Attr::ReadNone, i32t, 39, &[p.size, last]);
        let limit = self.s.m.bin(p.at, Bin::Sub, most, last);
        self.lean.limits.insert((p.size, k), limit);
        limit
    }

    /// (`DILIH_PLACED_OFFSET`) `count` dwords of one console load from byte `addr` of the
    /// title's view on, through `h`, the view the host put in its slot: read at the
    /// host's offset ([`Self::raw_dwords`]), and each dword past the title's view's end
    /// zero, as the view the host made of just those bytes read it.
    pub(super) fn placed_dwords(&mut self, h: V, p: Placed, addr: V, count: u32) -> Vec<V> {
        let c = self.cur;
        if super::super::placed_lean() {
            let at = self.s.m.bin(c, Bin::Add, p.base, addr);
            let zero = self.s.m.i32(0);
            let raw = self.raw_dwords(h, at, count);
            return raw
                .into_iter()
                .enumerate()
                .map(|(k, x)| {
                    let limit = self.placed_limit(p, k as u32);
                    let inside = self.s.m.cmp(c, pred::IULT, addr, limit);
                    self.s.m.select(c, inside, x, zero)
                })
                .collect();
        }
        let left = self.placed_left(p, addr);
        let at = self.s.m.bin(c, Bin::Add, p.base, addr);
        let zero = self.s.m.i32(0);
        let raw = self.raw_dwords(h, at, count);
        raw.into_iter()
            .enumerate()
            .map(|(k, x)| {
                let need = self.s.m.i32(4 * k as u32 + 4);
                let inside = self.s.m.cmp(c, pred::IUGE, left, need);
                self.s.m.select(c, inside, x, zero)
            })
            .collect()
    }

    /// (`DILIH_PLACED_OFFSET`) Where a store or an atomic of the dword at byte `addr` of
    /// the title's view goes in the view the host put in its slot: at the host's offset,
    /// or past every such view ([`super::super::shader::PLACED_OUTSIDE`]: dropped, an atomic
    /// reads what a view's end gives) where the dword is not whole inside the title's.
    pub(super) fn placed_store_at(&mut self, p: Placed, addr: V) -> V {
        let c = self.cur;
        if super::super::placed_lean() {
            let limit = self.placed_limit(p, 0);
            let inside = self.s.m.cmp(c, pred::IULT, addr, limit);
            let at = self.s.m.bin(c, Bin::Add, p.base, addr);
            let outside = self.s.m.i32(super::super::shader::PLACED_OUTSIDE);
            return self.s.m.select(c, inside, at, outside);
        }
        let left = self.placed_left(p, addr);
        let four = self.s.m.i32(4);
        let inside = self.s.m.cmp(c, pred::IUGE, left, four);
        let at = self.s.m.bin(c, Bin::Add, p.base, addr);
        let outside = self.s.m.i32(super::super::shader::PLACED_OUTSIDE);
        self.s.m.select(c, inside, at, outside)
    }
}
