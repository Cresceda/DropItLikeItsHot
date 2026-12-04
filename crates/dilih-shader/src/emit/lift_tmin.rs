//! `DILIH_HW_RT_TMIN_BIAS=<relative>[,<metres>]` (on by default since 2026-12-03 as
//! [`DEFAULT`], `1e-6,0.002`, against shadow acne; off with `0`, `off` or anything not a
//! number): a lifted query's `TMin` is raised to at least `relative * |origin|_max + metres`,
//! in the ray's own units (divided by the direction's length, as DXR measures `t` along the
//! unnormalised direction), and never past its `TMax`.
//!
//! Why (a guess, not shown by a run yet): the title's rays start on surfaces (roof edges, eaves, the underside of overhangs,
//! the inside of thin walls) with an offset tuned for the console's structures. The host's
//! structures are built from the same triangles by another builder, and the host's
//! watertight test with them may hit the surface a ray starts on where the console's walk
//! did not: acne, and patches lit or dark at random near the roof. A bias that grows with the
//! distance from the world's origin follows the float's precision there (one step of a
//! position 4 km out is about 0.5 mm). `TMin` the title asks for that is already larger is
//! kept. Part of the translation: the shader cache keys every `DILIH_*` name in this crate.

use super::super::{Bin, Lower, V};

/// The bias as written: `(relative, metres)`, both finite and 0 or more, not both 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bias {
    pub relative: f32,
    pub metres: f32,
}

/// The bias when the switch is unset: `1e-6,0.002`. Applied whether or not acne is what
/// darkens the roofs (owner, 2026-12-03: a fix just in case).
pub(super) const DEFAULT: Bias = Bias { relative: 1e-6, metres: 0.002 };

/// The bias from the switch's value: [`DEFAULT`] when unset, `None` (off) for `off`,
/// `0` and anything [`parse`] does not take. Pure, for testing.
pub(super) fn from_switch(value: Option<&str>) -> Option<Bias> {
    match value {
        None => Some(DEFAULT),
        Some(t) if t.trim().eq_ignore_ascii_case("off") => None,
        Some(t) => parse(t),
    }
}

/// [`Bias`] from the switch's text; `None` (off) for anything else. Pure, for testing.
pub(super) fn parse(text: &str) -> Option<Bias> {
    let mut parts = text.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let relative = parts.next().flatten()?;
    let metres = match parts.next() {
        None => 0.0,
        Some(m) => m?,
    };
    if parts.next().is_some() || (relative == 0.0 && metres == 0.0) {
        return None;
    }
    Some(Bias { relative, metres })
}

/// `DILIH_HW_RT_TMIN_BIAS`, read once ([`from_switch`]).
pub(super) fn bias() -> Option<Bias> {
    static SET: std::sync::OnceLock<Option<Bias>> = std::sync::OnceLock::new();
    *SET.get_or_init(|| from_switch(std::env::var("DILIH_HW_RT_TMIN_BIAS").ok().as_deref()))
}

/// The `TMin` a lifted query traces with: the reference the emitted code follows, for the
/// tests. The largest of `tmin` and the bias, at most `tmax`; a NaN origin or direction
/// leaves `tmin` (DXIL's `FMax`/`FMin` take the number of a number and a NaN).
#[cfg(test)]
fn biased(tmin: f32, origin: [f32; 3], dir: [f32; 3], tmax: f32, b: Bias) -> f32 {
    let far = origin[0].abs().max(origin[1].abs()).max(origin[2].abs());
    let len_sq = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
    let inv_len = 1.0 / len_sq.max(1e-30).sqrt();
    let t = far.mul_add(b.relative, b.metres) * inv_len;
    tmin.max(t).min(tmax)
}

impl Lower<'_> {
    /// `tmin` raised by [`bias`] (the tests' `biased`) at the current block, or `tmin` when it is off.
    pub(in crate::emit::lower) fn biased_tmin(&mut self, tmin: V, origin: [V; 3], dir: [V; 3], tmax: V) -> V {
        let Some(b) = bias() else { return tmin };
        let c = self.cur;
        // dx.op.unary FAbs 6, Rsqrt 25; dx.op.binary FMax 35, FMin 36.
        let ax = self.unary(6, origin[0]);
        let ay = self.unary(6, origin[1]);
        let az = self.unary(6, origin[2]);
        let far = self.binary(35, ax, ay);
        let far = self.binary(35, far, az);
        let xx = self.s.m.bin(c, Bin::Mul, dir[0], dir[0]);
        let yy = self.s.m.bin(c, Bin::Mul, dir[1], dir[1]);
        let zz = self.s.m.bin(c, Bin::Mul, dir[2], dir[2]);
        let len_sq = self.s.m.bin(c, Bin::Add, xx, yy);
        let len_sq = self.s.m.bin(c, Bin::Add, len_sq, zz);
        let tiny = self.s.m.f32(1e-30f32.to_bits());
        let len_sq = self.binary(35, len_sq, tiny);
        let inv_len = self.unary(25, len_sq);
        let rel = self.s.m.f32(b.relative.to_bits());
        let metres = self.s.m.f32(b.metres.to_bits());
        let t = self.fmad(far, rel, metres);
        let t = self.s.m.bin(c, Bin::Mul, t, inv_len);
        let t = self.binary(35, tmin, t);
        self.binary(36, t, tmax)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: Bias = Bias { relative: 1e-6, metres: 0.002 };

    #[test]
    fn the_switch_reads_a_relative_share_and_metres() {
        assert_eq!(parse("1e-6"), Some(Bias { relative: 1e-6, metres: 0.0 }));
        assert_eq!(parse(" 1e-6 , 0.002 "), Some(B));
        assert_eq!(parse("0,0.01"), Some(Bias { relative: 0.0, metres: 0.01 }));
        for off in ["", "0", "0,0", "x", "-1", "1e-6,-1", "1e-6,x", "inf", "1,2,3", "NaN"] {
            assert_eq!(parse(off), None, "{off:?}");
        }
    }

    #[test]
    fn unset_means_the_default_and_zero_or_off_turn_it_off() {
        assert_eq!(from_switch(None), Some(B));
        assert_eq!(DEFAULT, B);
        for off in ["0", "0,0", "off", " OFF ", "", "x"] {
            assert_eq!(from_switch(Some(off)), None, "{off:?}");
        }
        assert_eq!(from_switch(Some("2e-6,0.01")), Some(Bias { relative: 2e-6, metres: 0.01 }));
        assert_eq!(from_switch(Some("1e-6")), Some(Bias { relative: 1e-6, metres: 0.0 }));
    }

    #[test]
    fn the_bias_grows_with_the_distance_from_the_world_origin() {
        let near = biased(0.0, [1.0, 2.0, 3.0], [0.0, 0.0, 1.0], 100.0, B);
        let far = biased(0.0, [4000.0, -10.0, 3.0], [0.0, 0.0, 1.0], 100.0, B);
        assert!((near - (3e-6 + 0.002)).abs() < 1e-7, "{near}");
        assert!((far - (0.004 + 0.002)).abs() < 1e-6, "{far}");
    }

    #[test]
    fn the_bias_is_in_the_rays_units() {
        // A direction twice as long walks twice as far per unit of t.
        let t = biased(0.0, [0.0; 3], [0.0, 2.0, 0.0], 100.0, B);
        assert!((t - 0.001).abs() < 1e-7, "{t}");
    }

    #[test]
    fn a_larger_tmin_is_kept_and_tmax_bounds_it() {
        assert_eq!(biased(0.5, [0.0; 3], [1.0, 0.0, 0.0], 100.0, B), 0.5);
        assert_eq!(biased(0.0, [1e9, 0.0, 0.0], [1.0, 0.0, 0.0], 3.0, B), 3.0);
    }

    #[test]
    fn a_nan_ray_keeps_its_tmin() {
        let t = biased(0.25, [f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0, B);
        assert_eq!(t, 0.25);
    }

    #[test]
    fn the_switch_is_keyed() {
        assert!(env!("DILIH_SHADER_SWITCHES").split(',').any(|s| s == "DILIH_HW_RT_TMIN_BIAS"));
    }
}
