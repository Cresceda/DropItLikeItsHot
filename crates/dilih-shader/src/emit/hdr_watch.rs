//! The emitted side of [`super::super::hdr_max`]: the huge meter (`DILIH_NAN_METER_HUGE`) and
//! a named program's bound (`DILIH_HDR_MAX_OF`). A child module of the emitter so it shares
//! its state (and keeps `lower.rs` under the size cap).

use super::super::hdr_max::{NAN_HUGE_DWORDS, NAN_HUGE_FIRST, here, huge_threshold};
use super::{Attr, Bin, Lower, V, pred};
use crate::native::RootType;

impl Lower<'_> {
    /// (`DILIH_NAN_METER_HUGE`) Counts `f` in the program's huge counts when it is finite
    /// and past the threshold (`hdr_max::huge_bits`, the tests' reference), for lanes that run
    /// (`guard`), by the NaN meter's `class`: 0 a typed store of a value a float operation
    /// made (dword 0), 2 a colour export (dword 1); 1 (integer or unknown origin) is not
    /// counted. Called by the NaN meter, which binds the buffer.
    pub(super) fn huge_count(&mut self, f: V, guard: Option<V>, class: u8) {
        let Some(threshold) = huge_threshold() else { return };
        if class == 1 {
            return;
        }
        let c = self.cur;
        let bits = self.as_int(f);
        let mag = self.s.m.i32(0x7FFF_FFFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mag);
        let k = self.s.m.i32(threshold.to_bits());
        let past = self.s.m.cmp(c, pred::IUGT, abs, k);
        let inf = self.s.m.i32(0x7F80_0000);
        let finite = self.s.m.cmp(c, pred::IULT, abs, inf);
        let mut huge = self.s.m.bin(c, Bin::And, past, finite);
        if let Some(g) = guard {
            huge = self.s.m.bin(c, Bin::And, huge, g);
        }
        let gate = self.begin_guarded(Some(huge));
        let c = self.cur;
        let slot = self.host_word(RootType::Other(super::super::USER_NAN_SLOT), 0, 0);
        let last = self.s.m.i32(super::super::NAN_SLOTS - 1);
        let slot = self.s.m.bin(c, Bin::And, slot, last);
        let per = self.s.m.i32(NAN_HUGE_DWORDS * 4);
        let byte = self.s.m.bin(c, Bin::Mul, slot, per);
        let first = self.s.m.i32(NAN_HUGE_FIRST * 4 + if class == 0 { 0 } else { 4 });
        let byte = self.s.m.bin(c, Bin::Add, byte, first);
        let h = self.s.root_uav_handle(super::super::SLOT_NAN);
        let (i32t, one, zero) = (self.s.t.i32, self.s.m.i32(1), self.s.m.i32(0));
        let iu = self.s.m.undef(i32t);
        self.s.op(c, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, byte, iu, iu, one]);
        self.end_guarded(gate, &[]);
    }

    /// (`DILIH_HDR_MAX_OF`) `f` held to the bound of the program being translated
    /// (`hdr_max::bounded_bits`, the tests' reference) when `DILIH_HDR_MAX_OF` names it and a float
    /// operation made `f` (`float_made`: a typed store may carry an integer's bits); else `f`.
    pub(super) fn hdr_max_of(&mut self, f: V, float_made: bool) -> V {
        let Some(max) = here().filter(|_| float_made) else { return f };
        let c = self.cur;
        let bits = self.as_int(f);
        let mag = self.s.m.i32(0x7FFF_FFFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mag);
        let inf = self.s.m.i32(0x7F80_0000);
        let nan = self.s.m.cmp(c, pred::IUGT, abs, inf);
        let k = self.s.m.i32(max.to_bits());
        let over = self.s.m.cmp(c, pred::IUGT, abs, k);
        let sign_bit = self.s.m.i32(0x8000_0000);
        let sign = self.s.m.bin(c, Bin::And, bits, sign_bit);
        let held = self.s.m.bin(c, Bin::Or, sign, k);
        let zero = self.s.m.i32(0);
        let r = self.s.m.select(c, over, held, bits);
        let r = self.s.m.select(c, nan, zero, r);
        self.as_float(r)
    }
}
