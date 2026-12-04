//! Four ALU results lowered as RDNA 2 gives them, where the plain lowering left them to the host
//! driver or got a flag wrong. Each has a switch, on unless `=0` (the earlier lowering). Part of
//! the translation: the shader cache keys on every `DILIH_*` switch the source reads.
//!
//! - `DILIH_NAN_EXACT`: a float compare tells a NaN by its bits (`|x|` above infinity's bits),
//!   never by an unordered or ordered `fcmp` alone. The NVIDIA driver compiles DXIL with fast
//!   math and may fold a compare's NaN case away; the title's NaN guards are such compares
//!   (`v_cmp_u_f32 x, x`, `v_cmp_neq_f32 x, x`), and a NaN that slips past one reaches the
//!   temporal filters (lighting, reflections, water), where it spreads into dark blocks that grow
//!   frame by frame.
//! - `DILIH_DIV_FIXUP_ZERO_FIRST`: `v_div_fixup_f32` gives 0 for `0 / y` and `x / inf` even when
//!   the quotient it is handed is NaN, as the ISA orders its cases; the plain lowering let a NaN
//!   quotient make an infinity there, which turns into NaN at the next multiply by zero.
//! - `DILIH_CVT_SATURATE`: `v_cvt_{i32,u32,flr_i32,rpi_i32}_f32` clamp their operand before the
//!   conversion (NaN to 0, past the range its end) instead of leaving it to the host's
//!   conversion: in DXIL's own terms a conversion out of range is undefined, and a driver may
//!   fold it with what follows.
//! - `DILIH_SCALAR_SCC`: `s_min_*` / `s_max_*` set SCC to whether the first operand is the
//!   result, and `s_lshl{1..4}_add_u32` to the carry out of `(a << n) + b`; the plain lowering
//!   set SCC to whether the result was not zero, which a following `s_cselect` or
//!   `s_cbranch_scc*` then read.

use super::{Bin, Cast, Lower, V, pred};

#[cfg(test)]
thread_local! {
    /// Tests: each switch as given (`[nan_exact, div_fixup_zero_first, cvt_saturate,
    /// scalar_scc]`; `None`: the environment) for this thread's translations only.
    pub(crate) static TEST_EXACT_ALU: std::cell::Cell<[Option<bool>; 4]> = const { std::cell::Cell::new([None; 4]) };
}

/// Switch `name` (`index` in [`TEST_EXACT_ALU`]): on unless `=0`.
fn switch(index: usize, name: &str, cell: &'static std::sync::OnceLock<bool>) -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_EXACT_ALU.get()[index] {
        return on;
    }
    let _ = index;
    *cell.get_or_init(|| on_unless_zero(std::env::var_os(name).as_deref()))
}

/// A switch's value from its text: on unless exactly `0`.
fn on_unless_zero(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_none_or(|v| v != "0")
}

/// `DILIH_NAN_EXACT` (see the module's notes).
pub(super) fn nan_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    switch(0, "DILIH_NAN_EXACT", &ON)
}

#[cfg(test)]
thread_local! {
    /// Tests: [`nan_joined`] as given for this thread's translations only.
    pub(crate) static TEST_NAN_JOINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `DILIH_NAN_JOINED=1` (off by default until a game run has tested it), with
/// [`nan_exact`]: a float compare asks once whether either operand is a NaN, of the larger
/// of the two magnitudes' bits (`umax(|a|, |b|)` above infinity's bits, the bits of one
/// operand alone where the other is a constant number), and takes the answer in the sense
/// it needs (above, or not above) from that one compare. The same answer for every input
/// (integer arithmetic on the operands' bits, as before): two instructions fewer for each
/// compare of two values (and, compare, and, compare, or, not: and, and, umax, compare),
/// one fewer where one is a constant. Part of the translation: the shader cache keys on it
/// by name.
pub(super) fn nan_joined() -> bool {
    #[cfg(test)]
    {
        TEST_NAN_JOINED.get()
    }
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("DILIH_NAN_JOINED").is_some_and(|v| v == "1"))
    }
}

/// Whether either of two floats is a NaN, by the larger of their magnitudes' bits: what
/// [`nan_joined`] writes. Pure, for testing.
#[cfg(test)]
pub(super) fn either_nan_joined(a: u32, b: u32) -> bool {
    (a & 0x7FFF_FFFF).max(b & 0x7FFF_FFFF) > 0x7F80_0000
}

/// `DILIH_DIV_FIXUP_ZERO_FIRST` (see the module's notes).
fn div_fixup_zero_first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    switch(1, "DILIH_DIV_FIXUP_ZERO_FIRST", &ON)
}

/// `DILIH_CVT_SATURATE` (see the module's notes).
fn cvt_saturate() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    switch(2, "DILIH_CVT_SATURATE", &ON)
}

/// `DILIH_SCALAR_SCC` (see the module's notes).
pub(super) fn scalar_scc() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    switch(3, "DILIH_SCALAR_SCC", &ON)
}

/// The float range a conversion to 32-bit integers keeps: the lowest and highest floats inside
/// it, and the integer past its top (`unsigned`: `v_cvt_u32_f32`).
pub(super) fn cvt_bounds(unsigned: bool) -> (f32, f32, u32) {
    if unsigned {
        (0.0, 4_294_967_040.0, u32::MAX)
    } else {
        (-2_147_483_648.0, 2_147_483_520.0, i32::MAX as u32)
    }
}

impl Lower<'_> {
    /// Whether `f` is NaN: by its bits with [`nan_exact`], else an unordered compare.
    pub(super) fn nan_test(&mut self, f: V) -> V {
        if nan_exact() {
            self.is_nan_f32(f)
        } else {
            let c = self.cur;
            self.s.m.cmp(c, pred::UNO, f, f)
        }
    }

    /// `v_cmp_<op>_f32` (and `_f16`, its halves widened) of `a` and `b`; `None` for an unknown
    /// `op`. With [`nan_exact`] no `fcmp` is left whose NaN case fast math could drop: an ordered
    /// compare is the ordered `fcmp` and no NaN, an unordered one the ordered `fcmp` of its sense
    /// or a NaN.
    pub(super) fn f32_compare(&mut self, op: &str, a: V, b: V) -> Option<V> {
        let c = self.cur;
        // Ordered and not equal, false for a NaN, as `olt | ogt`: `fcmp one` means the same, but
        // the AMD D3D12 driver runs it as unordered (true for a NaN) where NVIDIA and WARP do not.
        let lg = |l: &mut Self| {
            let lt = l.s.m.cmp(c, pred::OLT, a, b);
            let gt = l.s.m.cmp(c, pred::OGT, a, b);
            l.s.m.bin(c, Bin::Or, lt, gt)
        };
        if nan_exact() && !matches!(op, "f" | "tru") {
            let (nan, no_nan) = if nan_joined() {
                self.either_nan(a, b)
            } else {
                let nan_a = self.is_nan_f32(a);
                let nan_b = self.is_nan_f32(b);
                let nan = self.s.m.bin(c, Bin::Or, nan_a, nan_b);
                let yes = self.s.m.bool(true);
                (nan, self.s.m.bin(c, Bin::Xor, nan, yes))
            };
            // (the ordered sense, whether a NaN makes it true)
            let (sense, unordered) = match op {
                "o" => return Some(no_nan),
                "u" => return Some(nan),
                "lt" => (Some(pred::OLT), false),
                "eq" => (Some(pred::OEQ), false),
                "le" => (Some(pred::OLE), false),
                "gt" => (Some(pred::OGT), false),
                "ge" => (Some(pred::OGE), false),
                "lg" => (None, false),
                // Not >= is < or unordered, not <> is == or unordered, and so on.
                "nge" => (Some(pred::OLT), true),
                "nlg" => (Some(pred::OEQ), true),
                "ngt" => (Some(pred::OLE), true),
                "nle" => (Some(pred::OGT), true),
                "neq" => (None, true),
                "nlt" => (Some(pred::OGE), true),
                _ => return None,
            };
            let r = match sense {
                Some(p) => self.s.m.cmp(c, p, a, b),
                None => lg(self),
            };
            return Some(if unordered {
                self.s.m.bin(c, Bin::Or, r, nan)
            } else {
                self.s.m.bin(c, Bin::And, r, no_nan)
            });
        }
        if op == "lg" {
            return Some(lg(self));
        }
        let p = match op {
            "f" => pred::FALSE,
            "lt" => pred::OLT,
            "eq" => pred::OEQ,
            "le" => pred::OLE,
            "gt" => pred::OGT,
            "ge" => pred::OGE,
            "o" => pred::ORD,
            "u" => pred::UNO,
            "nge" => pred::ULT,
            "nlg" => pred::UEQ,
            "ngt" => pred::ULE,
            "nle" => pred::UGT,
            "neq" => pred::UNE,
            "nlt" => pred::UGE,
            "tru" => pred::TRUE,
            _ => return None,
        };
        Some(self.s.m.cmp(c, p, a, b))
    }

    /// ([`nan_joined`]) Whether `a` or `b` is a NaN, and whether neither is: the larger of
    /// the two magnitudes' bits against infinity's (a constant that is a number is never the
    /// NaN: the other's magnitude alone).
    fn either_nan(&mut self, a: V, b: V) -> (V, V) {
        let c = self.cur;
        let number = |l: &Self, x: V| l.s.m.float_k(x).is_some_and(|k| !k.is_nan());
        let mask = self.s.m.i32(0x7FFF_FFFF);
        let most = match (number(self, a), number(self, b)) {
            (true, true) => self.s.m.i32(0),
            (true, false) | (false, true) => {
                let x = if number(self, a) { b } else { a };
                let bits = self.as_int(x);
                self.s.m.bin(c, Bin::And, bits, mask)
            }
            (false, false) => {
                let (ia, ib) = (self.as_int(a), self.as_int(b));
                let (ma, mb) = (self.s.m.bin(c, Bin::And, ia, mask), self.s.m.bin(c, Bin::And, ib, mask));
                let i32t = self.s.t.i32;
                self.s.op(c, "binary.i32", super::Attr::ReadNone, i32t, 39, &[ma, mb])
            }
        };
        let inf = self.s.m.i32(0x7F80_0000);
        (self.s.m.cmp(c, pred::IUGT, most, inf), self.s.m.cmp(c, pred::IULE, most, inf))
    }

    /// `v_div_fixup_f32` of the quotient `q`, denominator `den` and numerator `num`, as integer
    /// bits: NaN operands quieted, 0/0 and inf/inf the negative quiet NaN, `0 / y` and `x / inf`
    /// a signed zero, `x / 0` and `inf / y` a signed infinity, else `|q|` with the sign of
    /// `num ^ den`. A NaN `q` becomes a signed infinity, after the zero cases with
    /// [`div_fixup_zero_first`] (before them without).
    pub(super) fn div_fixup_bits(&mut self, q: V, den: V, num: V) -> V {
        let c = self.cur;
        let (qi, di, ni) = (self.as_int(q), self.as_int(den), self.as_int(num));
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let (ksign, kabs, kinf) = (k(self, 0x8000_0000), k(self, 0x7FFF_FFFF), k(self, 0x7F80_0000));
        let (kqnan_bit, kneg_qnan, zero) = (k(self, 0x0040_0000), k(self, 0xFFC0_0000), k(self, 0));
        let sign = {
            let x = self.s.m.bin(c, Bin::Xor, ni, di);
            self.s.m.bin(c, Bin::And, x, ksign)
        };
        let q_abs = self.s.m.bin(c, Bin::And, qi, kabs);
        let d_abs = self.s.m.bin(c, Bin::And, di, kabs);
        let n_abs = self.s.m.bin(c, Bin::And, ni, kabs);
        let q_nan = self.s.m.cmp(c, pred::IUGT, q_abs, kinf);
        let d_nan = self.s.m.cmp(c, pred::IUGT, d_abs, kinf);
        let n_nan = self.s.m.cmp(c, pred::IUGT, n_abs, kinf);
        let d_inf = self.s.m.cmp(c, pred::EQ, d_abs, kinf);
        let n_inf = self.s.m.cmp(c, pred::EQ, n_abs, kinf);
        let d_zero = self.s.m.cmp(c, pred::EQ, d_abs, zero);
        let n_zero = self.s.m.cmp(c, pred::EQ, n_abs, zero);
        let both_inf = self.s.m.bin(c, Bin::And, n_inf, d_inf);
        let both_zero = self.s.m.bin(c, Bin::And, n_zero, d_zero);
        let invalid = self.s.m.bin(c, Bin::Or, both_inf, both_zero);
        let zero_first = div_fixup_zero_first();
        let make_inf = {
            let t = self.s.m.bin(c, Bin::Or, n_inf, d_zero);
            if zero_first { t } else { self.s.m.bin(c, Bin::Or, t, q_nan) }
        };
        let make_zero = self.s.m.bin(c, Bin::Or, d_inf, n_zero);
        let signed_q = self.s.m.bin(c, Bin::Or, sign, q_abs);
        let signed_inf = self.s.m.bin(c, Bin::Or, sign, kinf);
        let n_qnan = self.s.m.bin(c, Bin::Or, ni, kqnan_bit);
        let d_qnan = self.s.m.bin(c, Bin::Or, di, kqnan_bit);
        let r = if zero_first { self.s.m.select(c, q_nan, signed_inf, signed_q) } else { signed_q };
        let r = self.s.m.select(c, make_zero, sign, r);
        let r = self.s.m.select(c, make_inf, signed_inf, r);
        let r = self.s.m.select(c, invalid, kneg_qnan, r);
        let r = self.s.m.select(c, d_nan, d_qnan, r);
        self.s.m.select(c, n_nan, n_qnan, r)
    }

    /// `name` (`v_cvt_i32_f32`, `_u32_`, `_flr_i32_`, `_rpi_i32_`) of the float `a`, as an i32.
    /// D3D's conversions saturate and give 0 for NaN, as the hardware does (checked on the RX
    /// 6700 XT and WARP); with [`cvt_saturate`] the operand is clamped here first, so the
    /// conversion is never out of range whatever the driver makes of it.
    pub(super) fn cvt_f32_to_int(&mut self, name: &str, mut a: V) -> V {
        let c = self.cur;
        if name == "v_cvt_rpi_i32_f32" {
            let h = self.s.m.f32(0.5f32.to_bits());
            a = self.s.m.bin(c, Bin::Add, a, h);
        }
        if name != "v_cvt_i32_f32" && name != "v_cvt_u32_f32" {
            a = self.unary(27, a);
        }
        let unsigned = name == "v_cvt_u32_f32";
        let op = if unsigned { Cast::FpToUi } else { Cast::FpToSi };
        if !cvt_saturate() {
            return self.s.m.cast(c, op, a, self.s.t.i32);
        }
        let (low, high, top) = cvt_bounds(unsigned);
        let nan = self.is_nan_f32(a);
        let (low, high) = (self.s.m.f32(low.to_bits()), self.s.m.f32(high.to_bits()));
        let over = self.s.m.cmp(c, pred::OGT, a, high);
        let t = self.binary(35, a, low);
        let t = self.binary(36, t, high);
        let zero = self.s.m.f32(0);
        let a = self.s.m.select(c, nan, zero, t);
        let r = self.s.m.cast(c, op, a, self.s.t.i32);
        let top = self.s.m.i32(top);
        self.s.m.select(c, over, top, r)
    }

    /// SCC of `s_lshl<n>_add_u32` of `a` (`t = a << n`, `r = t + b`): whether the sum needs a
    /// 33rd bit, bits shifted out of `a` or the add wrapping. `None` without [`scalar_scc`].
    pub(super) fn lshl_add_carry(&mut self, a: V, n: u32, t: V, r: V) -> Option<V> {
        if !scalar_scc() {
            return None;
        }
        let c = self.cur;
        let (back, z) = (self.s.m.i32(32 - n), self.s.m.i32(0));
        let out = self.s.m.bin(c, Bin::LShr, a, back);
        let shifted_out = self.s.m.cmp(c, pred::NE, out, z);
        let wrapped = self.s.m.cmp(c, pred::IULT, r, t);
        Some(self.s.m.bin(c, Bin::Or, shifted_out, wrapped))
    }
}

#[cfg(test)]
mod tests {
    use super::{cvt_bounds, either_nan_joined, on_unless_zero};

    #[test]
    fn the_larger_magnitude_tells_whether_either_is_a_nan() {
        let values = [0u32, 0x8000_0000, 1, 0x3F80_0000, 0xBF80_0000, 0x7F7F_FFFF, 0x7F80_0000, 0xFF80_0000, 0x7F80_0001, 0x7FC0_0000, 0xFFC0_0000, 0xFFFF_FFFF, 0xFF80_0001];
        for a in values {
            for b in values {
                let want = f32::from_bits(a).is_nan() || f32::from_bits(b).is_nan();
                assert_eq!(either_nan_joined(a, b), want, "{a:#x} {b:#x}");
            }
        }
    }

    #[test]
    fn the_switches_are_on_unless_zero() {
        use std::ffi::OsStr;
        assert!(on_unless_zero(None));
        assert!(on_unless_zero(Some(OsStr::new("1"))));
        assert!(on_unless_zero(Some(OsStr::new(""))));
        assert!(!on_unless_zero(Some(OsStr::new("0"))));
    }

    #[test]
    fn conversion_bounds_are_the_last_floats_inside_the_range() {
        let (low, high, top) = cvt_bounds(false);
        assert_eq!(low as i64, i64::from(i32::MIN));
        assert!(f64::from(high) <= f64::from(i32::MAX));
        assert!(f64::from(f32::from_bits(high.to_bits() + 1)) > f64::from(i32::MAX), "the next float is past the top");
        assert_eq!(top, i32::MAX as u32);
        let (low, high, top) = cvt_bounds(true);
        assert_eq!(low, 0.0);
        assert!(f64::from(high) <= f64::from(u32::MAX));
        assert!(f64::from(f32::from_bits(high.to_bits() + 1)) > f64::from(u32::MAX));
        assert_eq!(top, u32::MAX);
    }
}
