//! (`DILIH_MINMAX_NONZERO=1`, off unless set; part of the translation, the shader cache keys
//! on it) The hardware's maximum and minimum of floats order -0 below +0, so their lowering
//! tests the two operands for both being zeros (on their bits) and picks the sign then. Where
//! one operand is a constant whose magnitude bits are not all zero the two are never both
//! zeros: the test and its select decide nothing and are left out, FMax/FMin alone. Exact on
//! every host (a denormal or NaN constant counts: its bits are not zero). From Darner
//! (`lower/minmax.rs`, `DARNER_MINMAX_NONZERO`, de329bf; credit Darner).

use super::bitcode::{Module, V};

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_MINMAX_NONZERO").is_some_and(|v| v == "1"))
}

/// Whether the maximum or minimum of `a` and `b` needs no zeros test (and the switch is on).
pub(super) fn skips(m: &Module, a: V, b: V) -> bool {
    on() && never_both_zero(m.float_k(a), m.float_k(b))
}

/// Whether two operands, of which these are the constants among them, can never both be zeros.
fn never_both_zero(a: Option<f32>, b: Option<f32>) -> bool {
    let nonzero = |k: Option<f32>| k.is_some_and(|k| k.to_bits() & 0x7FFF_FFFF != 0);
    nonzero(a) || nonzero(b)
}

#[cfg(test)]
mod tests {
    use super::never_both_zero;

    #[test]
    fn only_a_constant_off_zero_spares_the_test() {
        assert!(never_both_zero(Some(1.0), None));
        assert!(never_both_zero(None, Some(-0.5)));
        assert!(never_both_zero(Some(f32::from_bits(1)), None), "a denormal is no zero");
        assert!(never_both_zero(Some(f32::NAN), None));
        assert!(!never_both_zero(Some(0.0), None));
        assert!(!never_both_zero(Some(-0.0), Some(0.0)));
        assert!(!never_both_zero(None, None));
    }
}
