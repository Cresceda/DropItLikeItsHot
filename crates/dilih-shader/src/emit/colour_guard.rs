//! The guard on float colours a pixel program exports (`DILIH_NAN_GUARD`) and, with
//! `DILIH_NAN_GUARD_STORES=1`, on typed stores (every NaN of a value a float operation
//! made, only `0x7FC00000` of other values): a child module of the emitter so it shares
//! its state (and keeps `lower.rs` under the size cap).
//!
//! Why the bound is 64512 (`DILIH_HDR_CLAMP`, on unless `0`): the console packs a pixel
//! program's colour toward zero and its colour blocks keep a value too big for the target's
//! format at the format's largest; the host converts to the nearest, and a value past the
//! format's largest becomes an infinity there. 64512 is the largest 10-bit float (the blue of R11G11B10,
//! the usual target of lit colour), below the largest 11-bit float (65024) and the largest
//! half (65504), so one bound serves every float target. An infinity in a lit-colour target does
//! not stay put: the title's temporal passes, filters and the exposure read it, and
//! `inf * 0` and `inf - inf` are NaNs that the next pass spreads (black that grows over
//! frames). Before, an infinity became 65504, which an R11G11B10 target turns back into an
//! infinity, and a finite value past 65504 went through as it was.

use super::{Bin, Lower, V, pred};

/// The largest magnitude a float colour export keeps with `DILIH_HDR_CLAMP` (the largest
/// 10-bit float, below the largest 11-bit float and half).
const HDR_MAX: f32 = 64512.0;

/// The magnitude an infinity becomes without `DILIH_HDR_CLAMP` (the largest half).
const HALF_MAX: f32 = 65504.0;

/// `DILIH_HDR_CLAMP` (on unless `0`): float colour exports held to `[-HDR_MAX, HDR_MAX]`
/// and an infinity anywhere the guard runs made `+-HDR_MAX`. `=0`: as before (an
/// infinity made +-65504, finite values as they are).
fn hdr_clamp_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HDR_CLAMP").is_none_or(|v| v != "0"))
}

/// What the guard is given: a float colour export, or a value a typed store writes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::emit) enum Guarded {
    /// A float a pixel program exports to a colour target.
    Colour,
    /// A typed store's value a float operation made: every NaN is the host's, whatever its
    /// bits (NVIDIA's is `0x7FFFFFFF`, not `0x7FC00000`).
    FloatStore,
    /// A typed store's value of integer or unknown origin: it may carry an integer's bits.
    Store,
}

/// What the guard makes of a float's bits `bits`: the reference the emitted code follows,
/// for the tests. [`Guarded::Colour`]: every NaN 0; with `clamp`, every magnitude past
/// [`HDR_MAX`] held to it. [`Guarded::FloatStore`]: every NaN 0 (any exponent of all ones
/// with a mantissa not 0), and only an infinity bounded. [`Guarded::Store`]: only the
/// quiet NaN of IEEE (`0x7FC00000`, either sign) is 0, and only an infinity is bounded, as
/// such a store may carry an integer's bits.
pub(in crate::emit) fn guarded_bits(bits: u32, kind: Guarded, clamp: bool) -> u32 {
    let abs = bits & 0x7FFF_FFFF;
    let sign = bits & 0x8000_0000;
    let strict = kind == Guarded::Colour;
    let nan = if kind == Guarded::Store {
        abs == 0x7FC0_0000
    } else {
        abs > 0x7F80_0000
    };
    if nan {
        return 0;
    }
    let bound = if clamp { HDR_MAX } else { HALF_MAX }.to_bits();
    let over = if strict && clamp {
        abs > bound
    } else {
        abs == 0x7F80_0000
    };
    if over { sign | bound } else { bits }
}

impl Lower<'_> {
    /// `DILIH_NAN_GUARD` (on unless `0`): a float a pixel program exports to a colour target
    /// with NaN made 0 and a magnitude past what the target keeps bounded ([`guarded_bits`]),
    /// so one bad pixel does not stay in a history the title blends into each frame (glowing
    /// eyes, white shots, black that spreads). A typed store ([`Guarded::FloatStore`],
    /// [`Guarded::Store`]) is guarded only with `DILIH_NAN_GUARD_STORES=1`. Done on the
    /// bits, so a host compiler that takes floats as never NaN cannot fold the tests away.
    pub(super) fn nan_guard(&mut self, f: V, kind: Guarded) -> V {
        let strict = kind == Guarded::Colour;
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("DILIH_NAN_GUARD").is_none_or(|v| v != "0")) {
            return f;
        }
        // (D1) Typed stores may carry an integer's bits (a packed colour 0xFF800000 became
        // -65504.0), which the console stores as they are.
        if !strict && !super::nan_guard_stores() {
            return f;
        }
        let clamp = hdr_clamp_on();
        // A constant is guarded here (a colour the program writes as a literal).
        if let Some(k) = self.s.m.float_k(f) {
            return self.s.m.f32(guarded_bits(k.to_bits(), kind, clamp));
        }
        let c = self.cur;
        let bits = self.as_int(f);
        let mag = self.s.m.i32(0x7FFF_FFFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mag);
        let inf_bits = self.s.m.i32(0x7F80_0000);
        let nan = if kind == Guarded::Store {
            let quiet = self.s.m.i32(0x7FC0_0000);
            self.s.m.cmp(c, pred::EQ, abs, quiet)
        } else {
            self.s.m.cmp(c, pred::IUGT, abs, inf_bits)
        };
        let bound = if clamp { HDR_MAX } else { HALF_MAX }.to_bits();
        let over = if strict && clamp {
            // (Unsigned on the magnitude's bits: the order of non-negative floats, an
            // infinity past every number; a NaN too, which the select after this one takes.)
            let k = self.s.m.i32(bound);
            self.s.m.cmp(c, pred::IUGT, abs, k)
        } else {
            self.s.m.cmp(c, pred::EQ, abs, inf_bits)
        };
        let sign_bit = self.s.m.i32(0x8000_0000);
        let sign = self.s.m.bin(c, Bin::And, bits, sign_bit);
        let big = self.s.m.i32(bound);
        let big = self.s.m.bin(c, Bin::Or, sign, big);
        let zero = self.s.m.i32(0);
        let r = self.s.m.select(c, over, big, bits);
        let r = self.s.m.select(c, nan, zero, r);
        self.as_float(r)
    }
}

#[cfg(test)]
mod tests {
    use super::{Guarded, HDR_MAX, guarded_bits};

    fn colour(x: f32) -> f32 {
        f32::from_bits(guarded_bits(x.to_bits(), Guarded::Colour, true))
    }

    #[test]
    fn a_colour_export_is_held_to_what_every_float_target_keeps() {
        assert_eq!(colour(1.5), 1.5);
        assert_eq!(colour(-2.0), -2.0);
        assert_eq!(colour(HDR_MAX), HDR_MAX);
        assert_eq!(colour(65500.0), HDR_MAX);
        assert_eq!(colour(1e30), HDR_MAX);
        assert_eq!(colour(-1e30), -HDR_MAX);
        assert_eq!(colour(f32::INFINITY), HDR_MAX);
        assert_eq!(colour(f32::NEG_INFINITY), -HDR_MAX);
        assert_eq!(colour(f32::NAN).to_bits(), 0);
        assert_eq!(
            f32::from_bits(guarded_bits(0xFFC0_0001, Guarded::Colour, true)).to_bits(),
            0
        );
        // -0 and denormals stay as they are.
        assert_eq!(guarded_bits(0x8000_0000, Guarded::Colour, true), 0x8000_0000);
        assert_eq!(guarded_bits(1, Guarded::Colour, true), 1);
    }

    #[test]
    fn the_bound_fits_every_float_target() {
        // The largest 10-bit float (exponent 30, mantissa 31 of 32), the largest 11-bit float
        // (mantissa 63 of 64) and the largest half.
        assert_eq!(2f32.powi(15) * (1.0 + 31.0 / 32.0), HDR_MAX);
        assert!(HDR_MAX < 2f32.powi(15) * (1.0 + 63.0 / 64.0));
        const { assert!(HDR_MAX < 65504.0) };
    }

    #[test]
    fn without_the_clamp_an_infinity_is_the_largest_half_as_before() {
        assert_eq!(
            f32::from_bits(guarded_bits(f32::INFINITY.to_bits(), Guarded::Colour, false)),
            65504.0
        );
        assert_eq!(
            f32::from_bits(guarded_bits(1e30f32.to_bits(), Guarded::Colour, false)),
            1e30
        );
        assert_eq!(guarded_bits(f32::NAN.to_bits(), Guarded::Colour, false), 0);
    }

    #[test]
    fn a_typed_store_keeps_integer_bits() {
        // A packed colour whose bits read as a big float or a signalling NaN stays.
        for bits in [0xFF80_0001u32, 0x7F80_0001, 0x4780_0000, 0xC77F_E000] {
            assert_eq!(guarded_bits(bits, Guarded::Store, true), bits, "{bits:#x}");
        }
        assert_eq!(guarded_bits(0x7FC0_0000, Guarded::Store, true), 0);
        assert_eq!(
            f32::from_bits(guarded_bits(f32::INFINITY.to_bits(), Guarded::Store, true)),
            HDR_MAX
        );
    }

    #[test]
    fn a_float_made_store_loses_every_nan() {
        // The host's NaNs, whatever their bits: NVIDIA's (0x7FFFFFFF), IEEE's quiet one, a
        // signalling one, either sign.
        for bits in [0x7FFF_FFFFu32, 0xFFFF_FFFF, 0x7F80_0001, 0x7FC0_0000, 0xFFC0_0000, 0x7FC0_0001] {
            assert_eq!(guarded_bits(bits, Guarded::FloatStore, true), 0, "{bits:#x}");
        }
        // An infinity is bounded; numbers, -0 and denormals stay as they are (no colour bound).
        assert_eq!(
            f32::from_bits(guarded_bits(f32::NEG_INFINITY.to_bits(), Guarded::FloatStore, true)),
            -HDR_MAX
        );
        for bits in [0x4780_0000u32, 0x7F7F_FFFF, 0x8000_0000, 1, 0x3F80_0000] {
            assert_eq!(guarded_bits(bits, Guarded::FloatStore, true), bits, "{bits:#x}");
        }
        // A store of unknown origin keeps all but the quiet NaN, as before.
        assert_eq!(guarded_bits(0x7FFF_FFFF, Guarded::Store, true), 0x7FFF_FFFF);
    }
}
