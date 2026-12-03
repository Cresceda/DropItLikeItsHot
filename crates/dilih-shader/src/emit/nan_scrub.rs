//! `DILIH_NAN_SCRUB`: in the programs it names, a NaN is stopped where a float operation
//! makes it, before the program spreads it.
//!
//! Why: `CS_ScreenSpaceBentConesCheckerboard_d66945e6` (code tag `3649a39b3480b6a4`) wrote
//! about 16,800 NaNs a frame in the house (AO103, `DILIH_NAN_METER`). The pass sums its 8x8
//! neighbours' bent vectors from LDS, each as `fma(weight * v, rsq(|v|^2), sum)`. A neighbour
//! that skipped the main body (no depth, or masked) left a zero vector, so `rsq(0)` is
//! infinite and `0 * inf` in the fused multiply-add is NaN, which poisons the whole sum. The
//! IEEE operations give that NaN on the console too: this is a choice past the console,
//! not a translation fault. The stored NaN reaches a UNORM target as 0, which decodes to a
//! vector of -1, a dark smudge where the neighbour gather and the checkerboard fill-in carry it.
//!
//! What the scrub does, in a named program only, and to NaN results only (every number,
//! infinities included, is left exactly as it was):
//! - a multiply-add (`v_fma*`, `v_fmac`, `v_mac*`, `v_mad*`) whose result is NaN gives its
//!   addend instead: the product that was `0 * inf` (or had a NaN factor) adds nothing, as
//!   the legacy product would have it. A NaN addend gives 0;
//! - every other operation that can make a NaN from numbers ([`makes_nan`]: products,
//!   sums and differences, `v_rsq`, `v_sqrt`, `v_log`, `v_sin`, `v_cos`, `v_fract`, the
//!   division steps) gives 0 for a NaN;
//! - (`DILIH_NAN_SCRUB_NEUTRAL`, on with the scrub; `=0` off) a float-made value the
//!   program still stores to a typed image as NaN is stored as [`NEUTRAL`].
//!
//! The tests are on the bits, so a host compiler that takes floats as never NaN cannot fold
//! them away.

use super::{Lower, V};

/// [`scrub_list`] when `DILIH_NAN_SCRUB` is unset: the bent cones pass (by its code tag) and
/// the trail decals' pixel program (by name), whose colour exports were NaN 15-45 times a
/// frame (zeroed by the colour guard, so black specks): it normalizes a vector that can be
/// zero, the same `0 * inf` in a multiply-add.
const SCRUB_BY_DEFAULT: &str = "3649a39b3480b6a4,PS_Trail_Static_Geo_1f38d2c5";

/// What a float-made image store of a scrubbed program holds where the value is still NaN
/// (`DILIH_NAN_SCRUB_NEUTRAL`). The bent cones pass stores its vectors as `0.5 * v + 0.5`,
/// and for a pixel it has nothing for (sky, masked tiles) it stores the zero vector: 0.5 in
/// each channel. A NaN stored to its UNORM target was 0 instead, a vector of -1 (a cone
/// turned fully away, dark). 0.5 is also what the scrubbed `fma(v, 0.5, 0.5)` gives for a
/// NaN `v`, so the store agrees with the arithmetic.
pub(super) const NEUTRAL: f32 = 0.5;

/// `DILIH_NAN_SCRUB=<code tag or name>[,...]`: an entry of 16 hex digits names the program
/// with that code tag (FNV-1a of its console code, as `DILIH_NAN_ORIGIN` takes it); another
/// entry names the programs whose name (`..._Wrapped` in the container) holds it. Unset:
/// [`SCRUB_BY_DEFAULT`]; `0` or empty: none. Part of the translation: the shader cache keys
/// on it, and only the named programs translate differently.
fn scrub_list() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| parse_list(std::env::var("DILIH_NAN_SCRUB").ok().as_deref()))
}

/// The switch's entries. Pure, for testing.
fn parse_list(value: Option<&str>) -> Vec<String> {
    match value.map(str::trim) {
        Some("0") => Vec::new(),
        v => v
            .unwrap_or(SCRUB_BY_DEFAULT)
            .split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect(),
    }
}

/// Whether `list` names the program with code tag `tag` and name `name`. Pure, for testing.
fn named(list: &[String], tag: u64, name: Option<&str>) -> bool {
    list.iter().any(|e| {
        if e.len() == 16 && e.bytes().all(|b| b.is_ascii_hexdigit()) {
            u64::from_str_radix(e, 16).is_ok_and(|t| t == tag)
        } else {
            name.is_some_and(|n| n.contains(e.as_str()))
        }
    })
}

/// `DILIH_NAN_SCRUB_NEUTRAL` (on unless `0`): see [`NEUTRAL`].
fn neutral_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_NAN_SCRUB_NEUTRAL").is_none_or(|v| v != "0"))
}

thread_local! {
    /// The name of the program being translated on this thread ([`enter`]).
    static NAME: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The last answer of [`Lower::scrub_here`]: the code's address and length, and the answer.
    static HERE: std::cell::Cell<(usize, usize, bool)> = const { std::cell::Cell::new((0, 0, false)) };
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`Lower::scrub_here`], for its thread only.
    pub(in crate::emit) static TEST_SCRUB: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Notes the name of the program about to be translated on this thread (`levers::with_container`);
/// returns what to give [`leave`].
pub(in crate::emit) fn enter(name: Option<&str>) -> Option<String> {
    HERE.set((0, 0, false));
    NAME.replace(name.map(str::to_owned))
}

/// Undoes [`enter`].
pub(in crate::emit) fn leave(was: Option<String>) {
    HERE.set((0, 0, false));
    NAME.replace(was);
}

/// Whether the VALU instruction `name`, writing an f32, can make a NaN from numbers (and is
/// scrubbed): `0 * inf` in a product or multiply-add, `inf - inf`, the root or logarithm of
/// a negative number, the sine, cosine or fraction of an infinity, the division steps. Not
/// the legacy product (0 times anything is 0), the reciprocal (never NaN of a number),
/// moves, selects, maximums, minimums, medians, roundings or conversions from integers:
/// those only pass on a NaN they are given, and every NaN a scrubbed program makes is
/// stopped where it is made (one read from memory is stopped at the first of these it
/// meets). Each scrubbed result costs a compare and a select.
fn makes_nan(name: &str) -> bool {
    const MAKERS: [&str; 14] = [
        "v_mul_f32", "v_mad", "v_mac", "v_fma", "v_add_f32", "v_sub_f32", "v_subrev_f32", "v_rsq_", "v_sqrt_", "v_log_",
        "v_sin_", "v_cos_", "v_fract_", "v_div_",
    ];
    MAKERS.iter().any(|m| name.starts_with(m))
}

/// What the scrub makes of a result's bits `r`: the reference the emitted code follows,
/// for the tests. `addend`: a multiply-add's addend (its bits), if the result is one.
#[cfg(test)]
fn scrubbed_bits(r: u32, addend: Option<u32>) -> u32 {
    let nan = |b: u32| b & 0x7FFF_FFFF > 0x7F80_0000;
    if !nan(r) {
        return r;
    }
    match addend {
        Some(c) if !nan(c) => c,
        _ => 0,
    }
}

impl Lower<'_> {
    /// Whether `DILIH_NAN_SCRUB` names the program being lowered.
    fn scrub_here(&mut self) -> bool {
        #[cfg(test)]
        if let Some(on) = TEST_SCRUB.get() {
            return on;
        }
        let list = scrub_list();
        if list.is_empty() {
            return false;
        }
        let code = &self.x.native.code;
        let key = (code.as_ptr() as usize, code.len());
        let (p, n, on) = HERE.get();
        if (p, n) == key {
            return on;
        }
        let tag = super::super::code_tag(code);
        let on = NAME.with_borrow(|name| named(list, tag, name.as_deref()));
        HERE.set((key.0, key.1, on));
        on
    }

    /// (`DILIH_NAN_SCRUB`) A multiply-add's result `r` with its addend `addend` where `r`
    /// is NaN ([`scrubbed_bits`]); `r` itself elsewhere, and in programs not named.
    pub(super) fn scrub_sum(&mut self, r: V, addend: V) -> V {
        if !self.scrub_here() {
            return r;
        }
        let c = self.cur;
        let (nan_r, nan_c) = (self.is_nan_f32(r), self.is_nan_f32(addend));
        let zero = self.s.m.f32(0);
        let fallback = self.s.m.select(c, nan_c, zero, addend);
        self.s.m.select(c, nan_r, fallback, r)
    }

    /// (`DILIH_NAN_SCRUB`) The f32 result `f` of the VALU instruction `name` with a NaN made
    /// 0 ([`makes_nan`]); `f` itself elsewhere, and in programs not named.
    pub(super) fn scrub_result(&mut self, name: &str, f: V) -> V {
        if !makes_nan(name) || !self.scrub_here() {
            return f;
        }
        if self.s.m.float_k(f).is_some_and(|k| !k.is_nan()) {
            return f;
        }
        let c = self.cur;
        let nan = self.is_nan_f32(f);
        let zero = self.s.m.f32(0);
        self.s.m.select(c, nan, zero, f)
    }

    /// (`DILIH_NAN_SCRUB_NEUTRAL`) A float-made value `f` a scrubbed program stores to a typed
    /// image, [`NEUTRAL`] where it is NaN.
    pub(super) fn scrub_store(&mut self, f: V, float_made: bool) -> V {
        if !float_made || !neutral_on() || !self.scrub_here() {
            return f;
        }
        let c = self.cur;
        let nan = self.is_nan_f32(f);
        let k = self.s.m.f32(NEUTRAL.to_bits());
        self.s.m.select(c, nan, k, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_programs_by_code_tag_or_name() {
        let default = parse_list(None);
        assert!(named(&default, 0x3649_a39b_3480_b6a4, None));
        assert!(named(&default, 1, Some("PS_Trail_Static_Geo_1f38d2c5")));
        assert!(!named(&default, 1, Some("VS_Trail_Static_Geo_1f38d2c5")));
        assert!(!named(&default, 1, Some("CS_ScreenSpaceBentCones_d66945e6")));
        assert!(parse_list(Some(" 0 ")).is_empty());
        assert!(parse_list(Some("")).is_empty());
        let list = parse_list(Some(" CS_Foo , 00000000000000FF,"));
        assert_eq!(list, ["CS_Foo", "00000000000000FF"]);
        assert!(named(&list, 0xFF, None));
        assert!(named(&list, 7, Some("grp:CS_Foo_1234")));
        assert!(!named(&list, 7, Some("CS_Bar")));
    }

    #[test]
    fn only_a_nan_is_scrubbed() {
        let f = f32::to_bits;
        // Numbers and infinities stay, to the bit.
        for r in [f(1.5), f(-0.0), 1, f(f32::INFINITY), f(f32::NEG_INFINITY), f(f32::MAX)] {
            assert_eq!(scrubbed_bits(r, None), r);
            assert_eq!(scrubbed_bits(r, Some(f(2.0))), r);
        }
        // Every NaN, the card's (0x7FFFFFFF) among them.
        for r in [0x7FFF_FFFFu32, 0xFFFF_FFFF, 0x7FC0_0000, 0xFFC0_0000, 0x7F80_0001] {
            assert_eq!(scrubbed_bits(r, None), 0, "{r:#x}");
            // A multiply-add: its addend, as if the product added nothing; 0 for a NaN one.
            assert_eq!(scrubbed_bits(r, Some(f(2.0))), f(2.0), "{r:#x}");
            assert_eq!(scrubbed_bits(r, Some(0x7FFF_FFFF)), 0, "{r:#x}");
        }
    }

    #[test]
    fn the_makers_are_the_operations_that_make_a_nan() {
        for n in ["v_mul_f32", "v_fmac_f32", "v_mad_legacy_f32", "v_mac_legacy_f32", "v_rsq_f32", "v_sqrt_f32", "v_sub_f32"] {
            assert!(makes_nan(n), "{n}");
        }
        for n in ["v_max_f32", "v_med3_f32", "v_mov_b32", "v_cvt_f32_u32", "v_trunc_f32", "v_cndmask_b32", "v_rcp_f32", "v_mul_legacy_f32"] {
            assert!(!makes_nan(n), "{n}");
        }
    }
}
