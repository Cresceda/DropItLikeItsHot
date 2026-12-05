//! (`DILIH_BFE_NATIVE=1`, off unless set; part of the translation, the shader cache keys on
//! it) `v_bfe_*` and `s_bfe_*` as DXIL `Ibfe` (51) / `Ubfe` (52): one instruction (plus a
//! select for `s_bfe`'s widths from 32 on) in place of 12 to 17 shifts, masks and selects.
//! Bit fields are how the title unpacks its G-buffer, meshlets and constants.
//!
//! Exact for every input: DXIL's `[iu]bfe` takes width and offset mod 32, gives 0 for width
//! 0, and where the field runs to or past bit 31 gives `src >> offset` (arithmetic for
//! `Ibfe`), which is the hardware's sign extension from bit 31 ([`Lower::bfe`]'s rule). Only
//! widths from 32 on differ (DXIL: mod 32; here every bit from the offset): the select takes
//! the shift there. `v_bfe_*` hands its width mod 32 already. (Tidewalk's `bfe_native`,
//! CREDITS: Rulemore, GPL-3.0.)

use super::{Attr, Bin, Lower, V, pred};

pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_BFE_NATIVE").is_some_and(|v| v == "1"))
}

impl Lower<'_> {
    // (Moved here from `lower.rs`, which is near the policy's size cap.)
    /// `(a >> off[4:0]) & ((1 << width) - 1)`, sign-extended from the field's
    /// top bit when `signed`; widths from 32 on take every bit. A signed
    /// field that runs past bit 31 extends from bit 31, as the hardware
    /// does: the shift is arithmetic then.
    pub(super) fn bfe(&mut self, a: V, off: V, width: V, signed: bool) -> V {
        if on() {
            return self.bfe_native(a, off, width, signed);
        }
        let c = self.cur;
        let (k31, k32, zero, one, ones) = (
            self.s.m.i32(31),
            self.s.m.i32(32),
            self.s.m.i32(0),
            self.s.m.i32(1),
            self.s.m.i32(u32::MAX),
        );
        let off = self.s.m.bin(c, Bin::And, off, k31);
        let shift = if signed { Bin::AShr } else { Bin::LShr };
        let shifted = self.s.m.bin(c, shift, a, off);
        let full = self.s.m.cmp(c, pred::IUGE, width, k32);
        let w = self.s.m.bin(c, Bin::And, width, k31);
        let mask = self.s.m.bin(c, Bin::Shl, one, w);
        let mask = self.s.m.bin(c, Bin::Sub, mask, one);
        let mask = self.s.m.select(c, full, ones, mask);
        let r = self.s.m.bin(c, Bin::And, shifted, mask);
        if !signed {
            return r;
        }
        // Sign-extend a field narrower than 32 bits (none for width 0).
        let left = self.s.m.bin(c, Bin::Sub, k32, w);
        let left = self.s.m.bin(c, Bin::And, left, k31);
        let t = self.s.m.bin(c, Bin::Shl, r, left);
        let t = self.s.m.bin(c, Bin::AShr, t, left);
        let is0 = self.s.m.cmp(c, pred::EQ, w, zero);
        let keep = self.s.m.bin(c, Bin::Or, full, is0);
        self.s.m.select(c, keep, r, t)
    }

    /// [`Lower::bfe`] with DXIL's bit field extract.
    pub(super) fn bfe_native(&mut self, a: V, off: V, width: V, signed: bool) -> V {
        let c = self.cur;
        let (k31, k32) = (self.s.m.i32(31), self.s.m.i32(32));
        let off = self.s.m.bin(c, Bin::And, off, k31);
        let i32t = self.s.t.i32;
        let field = self.s.op(c, "tertiary.i32", Attr::ReadNone, i32t, if signed { 51 } else { 52 }, &[width, off, a]);
        let shifted = self.s.m.bin(c, if signed { Bin::AShr } else { Bin::LShr }, a, off);
        let full = self.s.m.cmp(c, pred::IUGE, width, k32);
        self.s.m.select(c, full, shifted, field)
    }
}

#[cfg(test)]
mod tests {
    /// The hardware's rule, as [`super::Lower::bfe`] writes it.
    fn hardware(a: u32, off: u32, width: u32, signed: bool) -> u32 {
        let off = off & 31;
        let shifted = if signed { ((a as i32) >> off) as u32 } else { a >> off };
        if width >= 32 {
            return shifted;
        }
        let r = shifted & ((1u32 << width) - 1);
        if !signed || width == 0 {
            return r;
        }
        let left = (32 - width) & 31;
        (((r << left) as i32) >> left) as u32
    }

    /// DXIL's `ibfe`/`ubfe` (D3D11 functional spec), and the select of [`super::Lower::bfe_native`].
    fn native(a: u32, off: u32, width: u32, signed: bool) -> u32 {
        let off = off & 31;
        let shifted = if signed { ((a as i32) >> off) as u32 } else { a >> off };
        if width >= 32 {
            return shifted;
        }
        let (w, o) = (width & 31, off);
        if w == 0 {
            0
        } else if w + o < 32 {
            let up = a << (32 - (w + o));
            if signed { ((up as i32) >> (32 - w)) as u32 } else { up >> (32 - w) }
        } else if signed {
            ((a as i32) >> o) as u32
        } else {
            a >> o
        }
    }

    #[test]
    fn native_extract_is_the_hardware_rule() {
        for a in [0u32, 1, 0x8000_0000, 0xFFFF_FFFF, 0x1234_5678, 0xDEAD_BEEF, 0x7FFF_FFFF, 0xF0F0_0F0F] {
            for off in 0..40 {
                for width in 0..70 {
                    for signed in [false, true] {
                        assert_eq!(native(a, off, width, signed), hardware(a, off, width, signed), "{a:#x} {off} {width} {signed}");
                    }
                }
            }
        }
    }
}
