//! Huge colours: which programs write them, and a bound for the programs that do.
//!
//! - `DILIH_NAN_METER_HUGE=<threshold>` (with `DILIH_NAN_METER=1`; off when unset): every
//!   finite float a program exports to a float colour target, or stores through a typed view
//!   when a float operation made it, whose magnitude is past `threshold` counts itself in the
//!   program's two dwords after the NaN meter's origins ([`NAN_HUGE_FIRST`]): stores, then
//!   exports. The frame lines name the programs. For the white points at the half's largest
//!   (65504, held to 64512 by `DILIH_HDR_CLAMP`) indoors: the guard hides an infinity, not
//!   the pass that made it.
//! - `DILIH_HDR_MAX_OF=<name or hash>[:<max>],...` (none when unset): in the programs named
//!   (by a part of the name their container carries, or 8 to 16 hex digits of their hash as
//!   the log prints it), float colour exports and typed stores of values a float operation
//!   made are held to `[-max, max]` (4096 when not given) and a NaN made 0. For a pass the
//!   meter names, until its cause is mended.
//!
//! Part of the translation: the shader cache keys every `DILIH_*` name in this crate.

/// The first dword, in the NaN meter's buffer (`SLOT_NAN`), of the huge counts: after the
/// programs' four dwords and the origins. Two dwords a program (by its place): stores, exports.
pub const NAN_HUGE_FIRST: u32 = super::NAN_SLOTS * 4 + super::NAN_ORIGINS * super::NAN_ORIGIN_DWORDS;
/// Dwords of huge counts a program has.
pub const NAN_HUGE_DWORDS: u32 = 2;

/// The bound `DILIH_HDR_MAX_OF` gives a program named without one.
const DEFAULT_MAX: f32 = 4096.0;

/// `DILIH_NAN_METER_HUGE`'s threshold from its text: a finite number above 0; `None` else.
/// Pure, for testing.
fn parse_threshold(text: Option<&str>) -> Option<f32> {
    text?.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// The threshold of the huge meter, when it runs (`DILIH_NAN_METER=1` too).
pub fn huge_threshold() -> Option<f32> {
    static SET: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    let threshold = *SET.get_or_init(|| parse_threshold(std::env::var("DILIH_NAN_METER_HUGE").ok().as_deref()));
    threshold.filter(|_| super::nan_meter())
}

/// `DILIH_HDR_MAX_OF`'s entries: what names a program, and its bound. An entry without a
/// usable bound takes [`DEFAULT_MAX`]; an empty one is left out. Pure, for testing.
fn parse_list(text: &str) -> Vec<(String, f32)> {
    text.split(',')
        .filter_map(|entry| {
            let (who, max) = match entry.split_once(':') {
                Some((who, max)) => (who, max.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)),
                None => (entry, None),
            };
            let who = who.trim();
            (!who.is_empty()).then(|| (who.to_owned(), max.unwrap_or(DEFAULT_MAX)))
        })
        .collect()
}

fn list() -> &'static [(String, f32)] {
    static LIST: std::sync::OnceLock<Vec<(String, f32)>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| parse_list(&std::env::var("DILIH_HDR_MAX_OF").unwrap_or_default()))
}

/// The bound `list` gives the program called `name` (from its container) of `hash`: the
/// first entry naming it. An entry of 8 to 16 hex digits names by the start of the hash,
/// any other by a part of the name. Pure, for testing.
fn bound_in(list: &[(String, f32)], name: Option<&str>, hash: &str) -> Option<f32> {
    list.iter()
        .find(|(who, _)| {
            let by_hash = (8..=16).contains(&who.len()) && who.bytes().all(|b| b.is_ascii_hexdigit());
            if by_hash {
                !hash.is_empty() && hash.to_ascii_lowercase().starts_with(&who.to_ascii_lowercase())
            } else {
                name.is_some_and(|n| n.contains(who.as_str()))
            }
        })
        .map(|&(_, max)| max)
}

thread_local! {
    /// The bound of the program being translated on this thread ([`enter`]).
    static HERE: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
}

/// Sets the bound of the program being translated on this thread (its container's name
/// `name`, its hash `hash` when the caller named it), returning the one before for [`leave`].
pub(super) fn enter(name: Option<&str>, hash: &str) -> Option<f32> {
    let list = list();
    let bound = if list.is_empty() { None } else { bound_in(list, name, hash) };
    HERE.replace(bound)
}

/// Puts back the bound [`enter`] returned.
pub(super) fn leave(was: Option<f32>) {
    HERE.set(was);
}

/// The bound of the program being translated on this thread, if `DILIH_HDR_MAX_OF` names it.
pub(super) fn here() -> Option<f32> {
    HERE.get()
}

/// Whether `DILIH_HDR_MAX_OF` names any program by hash (the caller must then hash each).
pub(super) fn named_by_hash() -> bool {
    list().iter().any(|(who, _)| (8..=16).contains(&who.len()) && who.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What the bound makes of a float's bits: a NaN 0, a magnitude past `max` (an infinity
/// too) `max` with its sign. The reference the emitted code follows, for the tests.
#[cfg(test)]
fn bounded_bits(bits: u32, max: f32) -> u32 {
    let abs = bits & 0x7FFF_FFFF;
    if abs > 0x7F80_0000 {
        0
    } else if abs > max.to_bits() {
        (bits & 0x8000_0000) | max.to_bits()
    } else {
        bits
    }
}

/// Whether the huge meter counts a float's bits: finite and past the threshold. The
/// reference the emitted code follows, for the tests.
#[cfg(test)]
fn huge_bits(bits: u32, threshold: f32) -> bool {
    let abs = bits & 0x7FFF_FFFF;
    abs > threshold.to_bits() && abs < 0x7F80_0000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meter_threshold_is_a_positive_number() {
        assert_eq!(parse_threshold(Some(" 10000 ")), Some(10000.0));
        assert_eq!(parse_threshold(Some("1e4")), Some(10000.0));
        for off in [None, Some(""), Some("0"), Some("-5"), Some("x"), Some("inf")] {
            assert_eq!(parse_threshold(off), None, "{off:?}");
        }
    }

    #[test]
    fn programs_are_named_by_name_or_hash_with_a_bound_or_the_default() {
        let list = parse_list("CS_RaytracingResolve:2000, 34992f2b65a789a5, CS_ScreenProbes,, :5, x:junk");
        assert_eq!(
            list,
            [
                ("CS_RaytracingResolve".to_owned(), 2000.0),
                ("34992f2b65a789a5".to_owned(), DEFAULT_MAX),
                ("CS_ScreenProbes".to_owned(), DEFAULT_MAX),
                ("x".to_owned(), DEFAULT_MAX),
            ]
        );
        assert_eq!(bound_in(&list, Some("rt:CS_RaytracingResolve_a463d683"), ""), Some(2000.0));
        assert_eq!(bound_in(&list, None, "34992F2B65A789A5ffff"), Some(DEFAULT_MAX));
        assert_eq!(bound_in(&list, Some("g:CS_ScreenProbes_TemporalResolve"), "0000000000000000"), Some(DEFAULT_MAX));
        assert_eq!(bound_in(&list, Some("g:CS_TAA2_Resolve"), "0000000000000000"), None);
        assert_eq!(bound_in(&list, None, ""), None, "a hash entry needs the hash");
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn the_bound_holds_huge_values_and_zeroes_nans() {
        let b = |x: f32| f32::from_bits(bounded_bits(x.to_bits(), 4096.0));
        assert_eq!(b(1.5), 1.5);
        assert_eq!(b(4096.0), 4096.0);
        assert_eq!(b(65504.0), 4096.0);
        assert_eq!(b(-1e30), -4096.0);
        assert_eq!(b(f32::INFINITY), 4096.0);
        assert_eq!(b(f32::NEG_INFINITY), -4096.0);
        assert_eq!(bounded_bits(f32::NAN.to_bits(), 4096.0), 0);
        assert_eq!(bounded_bits(0xFFC0_0001, 4096.0), 0);
        assert_eq!(bounded_bits(0x8000_0000, 4096.0), 0x8000_0000, "-0 stays");
    }

    #[test]
    fn the_meter_counts_finite_values_past_the_threshold() {
        let h = |x: f32| huge_bits(x.to_bits(), 10000.0);
        assert!(h(65504.0));
        assert!(h(-20000.0));
        assert!(!h(10000.0));
        assert!(!h(5.0));
        assert!(!h(f32::INFINITY), "the NaN meter counts infinities");
        assert!(!h(f32::NAN));
    }

    #[test]
    fn the_counts_follow_the_origins() {
        assert_eq!(NAN_HUGE_FIRST, (1 << 14) * 4 + 4 * (1 << 14));
    }

    #[test]
    fn the_switches_are_keyed() {
        let keyed = env!("DILIH_SHADER_SWITCHES");
        for s in ["DILIH_NAN_METER_HUGE", "DILIH_HDR_MAX_OF"] {
            assert!(keyed.split(',').any(|k| k == s), "{s}");
        }
    }
}
