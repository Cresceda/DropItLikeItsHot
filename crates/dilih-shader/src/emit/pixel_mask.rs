//! (From Darner's sample mask, draw.rs `pixel_mask` and lower.rs `with_pixel_mask`, #1407;
//! GPL-3.0; rewritten.) Pixel programs translated a second time for draws under the console's
//! sample mask (`OMSetSampleMaskX`, list method 0x470): the title fades between the levels of
//! detail of an object by drawing the old and the new one with complementary masks, a quarter of
//! each 2x2 quad more every few frames. A host pipeline has no per-draw mask, so the host draws
//! those draws with this translation, which discards the pixels the mask leaves out, and every
//! other draw with the first (`dilih-gpu`'s `DILIH_SAMPLE_MASK`, off by default).

use super::super::container::SigElement;
use super::super::shader::{USER_PIXEL_MASK, flags};
use super::{Attr, Bin, Cast, Input, Lower, RootType, Stop, Val, pred, unsupported};

thread_local! {
    /// Whether pixel programs translate for the console's sample mask ([`with_pixel_mask`]).
    static PIXEL_MASK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` (a translation) with pixel programs made for draws under the console's sample mask:
/// each pixel whose place in its 2x2 quad has its bit clear in the dword the host sets
/// ([`USER_PIXEL_MASK`]) is discarded at entry, and the program loses the early depth test (a
/// discarded pixel must not write depth).
pub fn with_pixel_mask<T>(f: impl FnOnce() -> T) -> T {
    let before = PIXEL_MASK.replace(true);
    let out = f();
    PIXEL_MASK.set(before);
    out
}

impl Lower<'_> {
    /// The sample mask's test at entry, for a pixel program translated under [`with_pixel_mask`]
    /// (nothing otherwise): the pixel's place in its quad from `SV_Position` (an input the
    /// program is given when its signature lacks one), its bit in the host's dword, and a discard
    /// when it is clear.
    pub(super) fn pixel_mask(&mut self) -> Result<(), Stop> {
        if !self.s.pixel || !PIXEL_MASK.get() {
            return Ok(());
        }
        if self.twin.is_some() {
            // (two console pixels a host lane: one discard would take both)
            return Err(unsupported(0, "the sample mask in the paired form"));
        }
        self.s.flags &= !flags::EARLY_DEPTH;
        if !self.s.inputs.iter().any(|e| e.kind == 3) {
            let row = self.s.inputs.iter().filter_map(|e| e.row).map(|r| r + 1).max().unwrap_or(0);
            self.s.inputs.push(SigElement {
                name: "SV_Position".into(),
                index: 0,
                kind: 3,
                comp: 9,
                interp: 4,
                row: Some(row),
                col: 0,
                cols: 4,
                usage: 0,
                half: false,
            });
        }
        let entry = self.s.entry;
        let one = self.s.m.i32(1);
        let mut quad = Vec::new();
        for c in 0..2 {
            let Val::I32(bits) = self.input(Input::Position(c)) else {
                return Err(unsupported(0, "the pixel position for the sample mask"));
            };
            let f = self.s.m.cast(entry, Cast::Bitcast, bits, self.s.t.f32);
            let i = self.s.m.cast(entry, Cast::FpToUi, f, self.s.t.i32);
            quad.push(self.s.m.bin(entry, Bin::And, i, one));
        }
        let y = self.s.m.bin(entry, Bin::Shl, quad[1], one);
        let place = self.s.m.bin(entry, Bin::Or, quad[0], y);
        let mask = self.host_word(RootType::Other(USER_PIXEL_MASK), 0, 0);
        let bit = self.s.m.bin(entry, Bin::LShr, mask, place);
        let bit = self.s.m.bin(entry, Bin::And, bit, one);
        let zero = self.s.m.i32(0);
        let kill = self.s.m.cmp(entry, pred::EQ, bit, zero);
        self.s.op(entry, "discard", Attr::NoUnwind, self.s.t.void, 82, &[kill]);
        Ok(())
    }
}
