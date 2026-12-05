//! `DILIH_PACKED_STORE` (on unless `=0`): a typed image store of words no float operation
//! made, at least one of them put together from bit fields, goes out as an integer store
//! (`textureStore.i32` through an integer handle) and keeps its 32 bits, as the console's store
//! does.
//!
//! Why: the title packs light as R9G9B9E5 into R32_UINT textures with compute programs (the
//! screen probes' light atlas, the diffuse resolve: see `dilih-gpu`'s `resource::alias_of` and
//! `ambient::LIGHT`) and keeps masks, indices and "none" markers (`0xFFFFFFFF`) in integer
//! textures. Every image store went out as `textureStore.f32`, and a float store of a word
//! whose bits read as a NaN reached an integer view as 0 on NVIDIA (`packed_store_tests`).
//! An R9G9B9E5 word is such a NaN when its exponent is 15 and blue's top bits are set: bright
//! white or blue-white light, which the probes then held as black (dark bands and blobs
//! with native ray tracing, where the probes see that light). The NaN meter (AO103) counted
//! about 11 million such words a frame, 461,000 of them from the screen probes' ray binning.
//!
//! Which stores (all four channels written, 32 bits each; [`Lower::packed_words`]):
//! - every channel's word, followed back through plain VGPR copies, is made by an integer
//!   or bit-field instruction ([`BIT_MADE`]) or is a constant; no channel is float-made;
//! - at least one channel is put together from bit fields ([`ASSEMBLY`]) or is a constant
//!   whose bits read as a NaN or an infinity (the only words the float store changes).
//!
//! Such words are integers or packed fields, written to integer views. The integer store
//! writes their bits unchanged, so it is exact; through a 32-bit float view the bits are the
//! same as well. Ported from Tidewalk (`packed_word`, squash 38b7e54, GPL-3.0), which takes
//! one word copied to all four channels and made by a bit-field instruction; here the
//! channels may differ (R32G32_UINT and wider) and integer arithmetic counts too.
//! Part of the translation: the shader cache keys on the switch.

use super::super::bitcode::{Attr, V};
use super::{Lower, Value, Why};
use crate::gfx10::{Fields, Operand};
use crate::ir::{Inst, Reg};
use crate::resource::{Site, Source};

/// Instructions that put a word together from bit fields.
const ASSEMBLY: &[&str] = &[
    "v_or_b32",
    "v_or3_b32",
    "v_lshl_or_b32",
    "v_and_or_b32",
    "v_bfi_b32",
    "v_perm_b32",
    "v_alignbit_b32",
    "v_alignbyte_b32",
    "v_xor_b32",
    "v_xor3_b32",
    "v_lshl_add_u32",
    "v_cvt_pk_u16_u32",
    "v_cvt_pk_i16_i32",
];

/// Instructions whose result is an integer or a field of bits (with [`ASSEMBLY`]): what a
/// float store may change only where its bits read as a NaN.
const BIT_MADE: &[&str] = &[
    "v_and_b32",
    "v_not_b32",
    "v_bfrev_b32",
    "v_bfe_u32",
    "v_bfe_i32",
    "v_bfm_b32",
    "v_lshlrev_b32",
    "v_lshrrev_b32",
    "v_ashrrev_i32",
    "v_add_nc_u32",
    "v_sub_nc_u32",
    "v_subrev_nc_u32",
    "v_add_co_u32",
    "v_sub_co_u32",
    "v_add3_u32",
    "v_add_lshl_u32",
    "v_mul_lo_u32",
    "v_mul_hi_u32",
    "v_mul_u32_u24",
    "v_mad_u32_u24",
    "v_min_u32",
    "v_max_u32",
    "v_min_i32",
    "v_max_i32",
    "v_bcnt_u32_b32",
    "v_mbcnt_lo_u32_b32",
    "v_mbcnt_hi_u32_b32",
    "v_ffbh_u32",
    "v_ffbl_b32",
    "v_cvt_u32_f32",
    "v_cvt_i32_f32",
];

/// Whether the bits of `w` read as a float NaN or infinity.
pub(super) fn nan_or_inf_bits(w: u32) -> bool {
    w & 0x7F80_0000 == 0x7F80_0000
}

/// What made one channel's word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    /// Put together from bit fields ([`ASSEMBLY`]).
    Assembled,
    /// Another integer instruction ([`BIT_MADE`]).
    Integer,
    /// Something else: a float operation, a load, a merge of paths.
    Other,
}

impl Lower<'_> {
    /// The instruction that writes `v`.
    fn writer_of(&self, v: Value) -> Option<&Inst> {
        self.x
            .p
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.writes.iter().any(|w| w.1 == v))
    }

    /// `v` followed back through plain VGPR copies (`v_mov_b32` without modifiers) to the
    /// value first computed, and its writer.
    fn copied_from(&self, mut v: Value) -> (Value, Option<&Inst>) {
        for _ in 0..8 {
            let Some(w) = self.writer_of(v) else {
                return (v, None);
            };
            let Fields::Valu(f) = &w.fields else {
                return (v, Some(w));
            };
            let plain = f.neg == 0 && f.abs == 0 && !f.clamp && f.omod == 0 && f.sdwa.is_none() && f.dpp.is_none();
            match (w.name(), f.src.first()) {
                ("v_mov_b32", Some(&Operand::Vector { reg, .. })) if plain => match w.read(Reg::V(reg)) {
                    Some(from) => v = from,
                    None => return (v, Some(w)),
                },
                _ => return (v, Some(w)),
            }
        }
        (v, self.writer_of(v))
    }

    fn made(&self, v: Value) -> Made {
        let (v, w) = self.copied_from(v);
        if self.floats.contains_key(&v) {
            return Made::Other;
        }
        match w.map(Inst::name) {
            Some(n) if ASSEMBLY.contains(&n) => Made::Assembled,
            Some(n) if BIT_MADE.contains(&n) => Made::Integer,
            _ => Made::Other,
        }
    }

    /// The bits of `v` if it is lowered already to a constant.
    fn constant_bits(&self, v: Value) -> Option<u32> {
        match self.vals.get(&v) {
            Some(&super::Val::I32(x)) => self.s.m.int_k(x).map(|(_, k)| k as u32),
            _ => None,
        }
    }

    /// `textureStore.i32` of `vals` at `coords` through the integer handle `h`, under `guard`.
    pub(super) fn texture_store_i32(&mut self, h: V, coords: Vec<V>, vals: [V; 4], guard: Option<V>) {
        let at = self.begin_guarded(guard);
        let mut args = vec![h];
        args.extend(coords);
        args.extend(vals);
        args.push(self.s.m.i8(0xF));
        let void = self.s.t.void;
        self.s.op(self.cur, "textureStore.i32", Attr::NoUnwind, void, 67, &args);
        self.end_guarded(at, &[]);
    }

    /// The NaN meter on a packed word (counted as integer-made words with such bits, as before).
    pub(super) fn packed_meter(&mut self, x: V, guard: Option<V>) {
        let f = self.as_float(x);
        self.nan_meter(f, guard, 1);
    }

    /// (`DILIH_PACKED_STORE`) A 32-bit image store of VGPRs `reg..reg + 4` at `coords` as an
    /// integer store through a handle of four 32-bit integer channels (view kind `kind`),
    /// when its words are packed ones; whether it stored.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn packed_image_store(
        &mut self,
        inst: &Inst,
        reg: u8,
        site: Site,
        src: &Source,
        kind: u32,
        coords: &[V],
        guard: Option<V>,
    ) -> Result<bool, Why> {
        let Some(words) = self.packed_words(inst, reg) else {
            return Ok(false);
        };
        let mut lowered = [self.s.m.i32(0); 4];
        for (x, v) in lowered.iter_mut().zip(words) {
            *x = self.i32_of(v)?;
        }
        for &x in &lowered {
            self.packed_meter(x, guard);
        }
        let h = self.handle(site, src, false, (kind, 0x405))?;
        self.texture_store_i32(h, coords.to_vec(), lowered, guard);
        Ok(true)
    }

    /// (`DILIH_PACKED_STORE`) Whether a typed buffer store of `data` writes packed words.
    pub(super) fn packed_buffer_words(&self, inst: &Inst, data: Option<&Operand>) -> bool {
        matches!(data, Some(&Operand::Vector { reg, .. }) if self.packed_words(inst, reg).is_some())
    }

    /// (`DILIH_PACKED_STORE`) The four words a 32-bit image store at `inst` writes from
    /// VGPRs `reg..reg + 4`, if it is to be an integer store (see the module's notes).
    pub(super) fn packed_words(&self, inst: &Inst, reg: u8) -> Option<[Value; 4]> {
        if !super::super::packed_store() {
            return None;
        }
        let mut words = [Value(0); 4];
        let mut packed = false;
        for (k, word) in words.iter_mut().enumerate() {
            let v = inst.read(Reg::V(reg + k as u8))?;
            *word = v;
            if let Some(bits) = self.constant_bits(v) {
                packed |= nan_or_inf_bits(bits);
                continue;
            }
            match self.made(v) {
                Made::Assembled => packed = true,
                Made::Integer => {}
                Made::Other => return None,
            }
        }
        packed.then_some(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The switch is one the shader cache keys on (every `DILIH_*` literal of this crate).
    #[test]
    fn the_switch_is_keyed() {
        assert!(env!("DILIH_SHADER_SWITCHES").split(',').any(|s| s == "DILIH_PACKED_STORE"));
    }

    #[test]
    fn nan_and_infinity_patterns_are_told() {
        for w in [0x7F80_0000, 0xFF80_0000, 0x7FC0_0000, 0x7FA5_5A5A, 0xFFFF_FFFF] {
            assert!(nan_or_inf_bits(w), "{w:#x}");
        }
        for w in [0, 1, 0x3F80_0000, 0x7F7F_FFFF, 0x807F_FFFF] {
            assert!(!nan_or_inf_bits(w), "{w:#x}");
        }
    }

    /// An R9G9B9E5 word reads as a NaN for bright white light: exponent 15, every channel
    /// at the top of its range.
    #[test]
    fn bright_packed_light_is_a_nan_pattern() {
        let rgb9e5 = |r: u32, g: u32, b: u32, e: u32| r | g << 9 | b << 18 | e << 27;
        assert!(nan_or_inf_bits(rgb9e5(0x1FF, 0x1FF, 0x1FF, 15)));
        assert!(!nan_or_inf_bits(rgb9e5(0x1FF, 0x1FF, 0x0FF, 15)));
        assert!(!nan_or_inf_bits(rgb9e5(0x1FF, 0x1FF, 0x1FF, 14)));
    }
}
