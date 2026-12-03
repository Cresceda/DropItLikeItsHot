//! Two readings of 64-bit integer operations, a child module of the lowering so it shares the
//! emitter's state.
//!
//! * `DILIH_INLINE_F64` (on; `=0` as before): a float inline constant (codes 240 to 248: 0.5,
//!   -0.5, 1.0, -1.0, 2.0, -2.0, 4.0, -4.0, 1/(2 pi)) in any 64-bit operand, integer ones too, is
//!   the double's bits ([`double_bits`]), as LLVM's AMDGPU backend decodes and encodes it. It
//!   used to be the float's bits: zero-extended in a vector 64-bit source (64-bit shifts, the
//!   addend of `v_mad_u64_u32`, the 64-bit integer compares), so `v_cmp_eq_u64 1.0, v[1:2]`
//!   compared with `0x00000000_3f800000`, and with the float's sign as the high dword in a
//!   scalar one (`s_mov_b64`, `s_cselect_b64` and the other 64-bit SOP sources).
//! * `DILIH_MAD64_CARRY_DWORDS` (on; `=0` as before): the carry out of `v_mad_u64_u32`, `r < c`
//!   unsigned with `r` the low 64 bits of `a * b + c`, is compared dword by dword, high first
//!   ([`Lower::mad64_carry`]). As one 64-bit compare, AMD's D3D12 compiler answered wrong where
//!   the addend shares a register with the second factor (`v_mad_u64_u32 v[5:6], s20, v1, v2,
//!   v[2:3]`): 124 of 324 cases on an RX 7900 XT. WARP is right either way.
//!
//! Part of the translation: the shader cache keys every `DILIH_*` name in this crate.

use super::{Bin, Lower, V, pred};

/// The double's bits of inline float constant `c` (240..=248). 1/(2 pi) is
/// `0x3fc45f306dc9c882`, as the hardware and LLVM hold it (the nearest double ends in ...883).
pub(super) fn double_bits(c: u8) -> u64 {
    match c {
        248 => 0x3FC4_5F30_6DC9_C882,
        _ => [0.5f64, -0.5, 1.0, -1.0, 2.0, -2.0, 4.0, -4.0][usize::from(c.clamp(240, 247) - 240)].to_bits(),
    }
}

/// Whether float inline constants in 64-bit integer operands are doubles (`DILIH_INLINE_F64`).
pub(super) fn inline_f64_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_INLINE_F64").is_none_or(|v| v != "0"))
}

/// Whether the `v_mad_u64_u32` carry is compared on dwords (`DILIH_MAD64_CARRY_DWORDS`).
fn carry_dwords_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_MAD64_CARRY_DWORDS").is_none_or(|v| v != "0"))
}

impl Lower<'_> {
    /// The carry out of `r = a * b + x` (64 bits; `lo`, `hi` its dwords): `r < x` unsigned.
    pub(super) fn mad64_carry(&mut self, r: V, x: V, lo: V, hi: V) -> V {
        let c = self.cur;
        if !carry_dwords_on() {
            return self.s.m.cmp(c, pred::IULT, r, x);
        }
        let (xlo, xhi) = self.split64(x);
        let hi_lt = self.s.m.cmp(c, pred::IULT, hi, xhi);
        let hi_eq = self.s.m.cmp(c, pred::EQ, hi, xhi);
        let lo_lt = self.s.m.cmp(c, pred::IULT, lo, xlo);
        let lo_lt = self.s.m.bin(c, Bin::And, hi_eq, lo_lt);
        self.s.m.bin(c, Bin::Or, hi_lt, lo_lt)
    }
}

#[cfg(test)]
mod tests {
    use super::double_bits;

    #[test]
    fn the_nine_constants_as_doubles() {
        let want: [u64; 9] = [
            0x3FE0_0000_0000_0000,
            0xBFE0_0000_0000_0000,
            0x3FF0_0000_0000_0000,
            0xBFF0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0xC000_0000_0000_0000,
            0x4010_0000_0000_0000,
            0xC010_0000_0000_0000,
            0x3FC4_5F30_6DC9_C882,
        ];
        for (i, w) in want.iter().enumerate() {
            assert_eq!(double_bits(240 + i as u8), *w, "code {}", 240 + i);
        }
    }

    #[test]
    fn both_switches_are_keyed() {
        let keyed: Vec<&str> = env!("DILIH_SHADER_SWITCHES").split(',').collect();
        assert!(keyed.contains(&"DILIH_INLINE_F64"));
        assert!(keyed.contains(&"DILIH_MAD64_CARRY_DWORDS"));
    }
}
