//! `DILIH_PLACED_OFFSET`: the host's placed words of a heap slot, added to the raw reads and
//! writes a program makes through a descriptor table's view of a buffer
//! ([`super::super::placed_offset`]). A child module of the emitter so it shares its state
//! (and keeps `lower.rs` under the size cap).

use super::{Attr, Bin, Lower, RootType, Source, Tag, V, pred};

/// (`DILIH_PLACED_OFFSET`) The host's placed words of a heap slot ([`Lower::placed`]): the
/// byte the title's view begins at in the slot's view, the title's view's bytes, and the
/// second word as read (the bytes' complement: 0 where the host gave none).
#[derive(Clone, Copy)]
pub(super) struct Placed {
    pub(super) base: V,
    pub(super) size: V,
    pub(super) cut: V,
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
        self.placed_index.insert(h, slot);
        self.placed_asked(h);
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
        let key = (self.cur, slot);
        if let Some(&p) = self.placed_words.get(&key) {
            return Some(p);
        }
        let c = self.cur;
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
        let base = self.s.m.extract(c, r, 0);
        let base = self.as_int(base);
        let cut = self.s.m.extract(c, r, 1);
        let cut = self.as_int(cut);
        let ones = self.s.m.i32(u32::MAX);
        let size = self.s.m.bin(c, Bin::Xor, cut, ones);
        let p = Placed { base, size, cut };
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

    /// (`DILIH_PLACED_OFFSET`) `count` dwords of one console load from byte `addr` of the
    /// title's view on, through `h`, the view the host put in its slot: read at the
    /// host's offset ([`Self::raw_dwords`]), and each dword past the title's view's end
    /// zero, as the view the host made of just those bytes read it.
    pub(super) fn placed_dwords(&mut self, h: V, p: Placed, addr: V, count: u32) -> Vec<V> {
        let c = self.cur;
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
        let left = self.placed_left(p, addr);
        let four = self.s.m.i32(4);
        let inside = self.s.m.cmp(c, pred::IUGE, left, four);
        let at = self.s.m.bin(c, Bin::Add, p.base, addr);
        let outside = self.s.m.i32(super::super::shader::PLACED_OUTSIDE);
        self.s.m.select(c, inside, at, outside)
    }
}
