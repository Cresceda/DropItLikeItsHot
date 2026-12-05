//! Choices made for single programs: by the hash a run's log names a program by (the
//! first 16 hex digits of the BLAKE3 of its container, which the caller hands over with
//! [`super::with_program`]) or by the name its container carries (`..._Wrapped`).
//!
//! - `DILIH_SHADER_LOOP_LIMIT_OF`: loop limits of their own ([`program_loop_limits`]).
//! - `DILIH_UNFOLD`: console wave64 programs that take the paired form before the exact
//!   fold on a host of 32-lane waves ([`unfolded_here`]).
//! - `DILIH_EXACT_NOT_APPROX`: an exact form before an approximate one ([`exact_not_approx`]).

/// The switch of [`program_loop_limits`]. Not in [`super::switch_fingerprint`]: the shader
/// cache keys the programs it names apart instead (`dilih-gpu`'s `host_shader`), so the
/// other programs keep their entries whatever it says.
pub(super) const LOOP_LIMITS_SWITCH: &str = "DILIH_SHADER_LOOP_LIMIT_OF";

/// [`program_loop_limits`] when the switch is unset: `CS_ShadowTileBalanceRTCost`
/// (`7b2c3c1db2298f44`, title build 1.0.2.1) walks an index range in a loop that went on
/// toward the compute stage's limit (4,096 rounds) in a frame of the harbour; 1,024 is 4
/// times what that frame needed (256 drew the same). Measured on an RTX 2080 Ti: 0.9 ms
/// less of a replayed frame, picture unchanged.
const LOOP_LIMITS_BY_DEFAULT: &str = "7b2c3c1db2298f44:1024";

/// `DILIH_SHADER_LOOP_LIMIT_OF=<hash>:<limit>,...`: programs whose loops stop after
/// `<limit>` rounds (decimal or `0x` hex, at least 1) in place of their stage's limit
/// (`lower.rs`, the loop counters), each named by the 16 hex digits of its hash. For
/// programs whose loops go round long after what they compute is done. Unset:
/// [`LOOP_LIMITS_BY_DEFAULT`]; empty: none. Not with `DILIH_SHADER_LOOP_LIMIT`, which sets
/// every program's limit.
pub fn program_loop_limits() -> &'static [(String, u32)] {
    static LIMITS: std::sync::OnceLock<Vec<(String, u32)>> = std::sync::OnceLock::new();
    LIMITS.get_or_init(|| {
        let value = std::env::var(LOOP_LIMITS_SWITCH).ok();
        parse_loop_limits(value.as_deref().unwrap_or(LOOP_LIMITS_BY_DEFAULT))
    })
}

/// The switch's entries; one that is not 16 hex digits, a colon and a limit of at least 1
/// is left out. Pure, for testing.
fn parse_loop_limits(value: &str) -> Vec<(String, u32)> {
    value
        .split(',')
        .filter_map(|entry| {
            let (hash, limit) = entry.split_once(':')?;
            let hash = hash.trim().to_ascii_lowercase();
            let limit = super::parse_set(Some(limit), 0, u32::MAX);
            (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && limit > 0)
                .then_some((hash, limit))
        })
        .collect()
}

/// The loop limit [`program_loop_limits`] gives the program of `hash` (its first 16 hex
/// digits count), if any.
pub fn program_loop_limit(hash: &str) -> Option<u32> {
    limit_in(program_loop_limits(), hash)
}

/// [`program_loop_limit`] in `limits`. Pure, for testing.
fn limit_in(limits: &[(String, u32)], hash: &str) -> Option<u32> {
    let hash = hash.get(..16)?.to_ascii_lowercase();
    limits
        .iter()
        .find(|(h, _)| *h == hash)
        .map(|&(_, limit)| limit)
}

/// Whether the caller of [`super::translate`] must name each program by its hash
/// ([`super::with_program`]): a switch picks programs so.
pub fn programs_named_by_hash() -> bool {
    super::exact64_by_hash() || !program_loop_limits().is_empty() || super::hdr_max::named_by_hash()
}

/// The loop limit of the program being translated on this thread: `DILIH_SHADER_LOOP_LIMIT`
/// where that is set, else its own from [`program_loop_limits`], else
/// [`super::loop_limit`] (the lowering then takes its stage's).
pub(super) fn loop_limit_here() -> u32 {
    let every = super::loop_limit();
    if every != super::lower::LOOP_LIMIT {
        return every;
    }
    super::PROGRAM
        .with_borrow(|hash| program_loop_limit(hash))
        .unwrap_or(every)
}

/// [`unfolded_here`] when `DILIH_UNFOLD` is unset: the tiled shadow programs
/// (`CS_ShadowRenderTiled` and its kin) and the hair shadow masks
/// (`CS_GenerateShadowMasks_HairOnly`). Folded, a host lane holds two console lanes'
/// registers and does both halves' work at every step; the tiled shadows took 1.3 ms less
/// of a replayed frame unfolded on an RTX 2080 Ti (0.3 ms in game), the hair masks 0.5 ms,
/// picture unchanged. And the particle light atlas (`ptfx_CS_lightAtlas_*`): with the paired
/// form first off (`DILIH_WAVE_PAIRS_FIRST`, the default) a program only an approximate form
/// takes is folded (`DILIH_EXACT_NOT_APPROX`), and the atlas is one; folded it holds 2 x 129
/// registers a host lane and walks the 64-lane union of lights with both halves' work at each
/// step (Darner, `UNFOLDED_BY_DEFAULT`: 13 to 124 ms a frame indoors on an RTX 5070; credit
/// Darner). Paired it is exact too; where the paired form does not take it, the fold still does.
const UNFOLDED_BY_DEFAULT: &str = "CS_ShadowRenderTiled,CS_GenerateShadowMasks_HairOnly,lightAtlas";

/// `DILIH_UNFOLD=<name or hash>,...`: console wave64 compute programs that, on a host of
/// 32-lane waves, take the paired form (each console wave run by one host wave, exact)
/// where the exact fold (`DILIH_EXACT64`) would take them; the fold stays for one the
/// paired form does not take. An entry names the programs whose name holds it, or (8 to 16
/// hex digits) the program whose hash starts with it. Unset: [`UNFOLDED_BY_DEFAULT`];
/// empty or `0`: none. Part of the translation: the shader cache keys on it by name.
fn unfold_list() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| parse_unfold(std::env::var("DILIH_UNFOLD").ok().as_deref()))
}

/// `DILIH_UNFOLD`'s entries (`,` or `+` between them). Pure, for testing.
fn parse_unfold(value: Option<&str>) -> Vec<String> {
    match value.map(str::trim) {
        Some("0") => Vec::new(),
        v => v
            .unwrap_or(UNFOLDED_BY_DEFAULT)
            .split([',', '+'])
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect(),
    }
}

/// The program's name as its container carries it (`<group>:<name>_Wrapped`), if any.
pub(super) fn program_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let at = container.windows(END.len()).position(|w| w == END)?;
    let start = container[..at]
        .iter()
        .rposition(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b':'))
        .map_or(0, |i| i + 1);
    (at - start >= 4)
        .then(|| std::str::from_utf8(&container[start..at]).ok())
        .flatten()
}

/// Whether `list` names the program of `container` (by name) or of `hash` (by hash).
/// Pure, for testing.
fn named_in(list: &[String], container: &[u8], hash: &str) -> bool {
    if list.is_empty() {
        return false;
    }
    let name = program_name(container);
    list.iter().any(|entry| {
        let by_hash =
            (8..=16).contains(&entry.len()) && entry.bytes().all(|b| b.is_ascii_hexdigit());
        if by_hash {
            !hash.is_empty()
                && hash
                    .to_ascii_lowercase()
                    .starts_with(&entry.to_ascii_lowercase())
        } else {
            name.is_some_and(|n| n.contains(entry.as_str()))
        }
    })
}

thread_local! {
    /// Whether [`unfold_list`] names the program being translated on this thread
    /// ([`with_container`]).
    static UNFOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f`, which translates the program in `container` ([`super::translate`] does this
/// itself; a caller that runs the stages one by one, as `dilih translate` does, calls it),
/// with the choices made for that program by what it carries ([`unfolded_here`]). Choices
/// by hash need [`super::with_program`] around this.
pub fn with_container<R>(container: &[u8], f: impl FnOnce() -> R) -> R {
    let on = super::PROGRAM.with_borrow(|hash| named_in(unfold_list(), container, hash));
    let was = UNFOLD.replace(on);
    // (`DILIH_HDR_MAX_OF`) the program's bound for its colours, if named.
    let bound_was = super::PROGRAM.with_borrow(|hash| super::hdr_max::enter(program_name(container), hash));
    // (`DILIH_NAN_SCRUB`) the program's name, for the programs it names by name.
    let scrub_was = super::lower::nan_scrub::enter(program_name(container));
    // (`DILIH_SHADOW_RAYS_BLOCKED`) whether its rays are shadow rays.
    let shadow_was = super::shadow_rays::enter(container);
    let r = f();
    super::shadow_rays::leave(shadow_was);
    super::lower::nan_scrub::leave(scrub_was);
    super::hdr_max::leave(bound_was);
    UNFOLD.set(was);
    r
}

/// Whether the program being translated on this thread takes the paired form before the
/// exact fold (`DILIH_UNFOLD`, [`with_container`]).
pub(super) fn unfolded_here() -> bool {
    UNFOLD.get()
}

/// `DILIH_EXACT_NOT_APPROX` (on; `=0`, or `DILIH_EXACT64=0`, as before): a console wave64
/// compute program that on a host of 32-lane waves would take an approximate form (each
/// half-wave counting, ORing or electing over its own 32 lanes) takes an exact one first,
/// the paired form where [`unfolded_here`] names it, else the exact fold, whatever
/// `DILIH_EXACT64` names. Until `DILIH_EXACT64` named only two programs by default, it
/// folded every eligible one, and these were among them; since, 19 of the programs a run in
/// the house binds ran approximate: the irradiance cache's shading, its secondary shading and
/// its SH integration, the diffusion gather, the tiled shadow cascades and the hair shadow
/// masks among them (blotchy light on walls and ceilings, a lit patch on the beard). A
/// program with an exact form that costs group barriers keeps it, as `DILIH_EXACT64` wants.
/// Part of the translation: the shader cache keys on it by name.
pub(super) fn exact_not_approx() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_NOT_APPROX.get() {
        return on;
    }
    if cfg!(test) {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        not_approx_on(std::env::var("DILIH_EXACT_NOT_APPROX").ok().as_deref(), std::env::var("DILIH_EXACT64").ok().as_deref())
    })
}

/// [`exact_not_approx`] from the two switches' values. Pure, for testing.
fn not_approx_on(own: Option<&str>, exact64: Option<&str>) -> bool {
    own.is_none_or(|v| v.trim() != "0") && exact64.is_none_or(|v| v.trim() != "0")
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`exact_not_approx`], for its thread only (off unless a test asks,
    /// so the forms other tests check stay those they were written for).
    pub(super) static TEST_NOT_APPROX: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_before_approximate_unless_either_switch_is_0() {
        assert!(not_approx_on(None, None));
        assert!(not_approx_on(Some("1"), Some("71883e40620a567a")));
        assert!(not_approx_on(None, Some("1")));
        assert!(!not_approx_on(Some(" 0 "), None));
        assert!(!not_approx_on(None, Some("0")));
    }

    #[test]
    fn loop_limits_of_programs_are_found_by_their_hash() {
        let limits = parse_loop_limits(" 0123456789ABCDEF:32, fedcba9876543210:0x20,");
        assert_eq!(
            limits,
            [
                ("0123456789abcdef".to_owned(), 32),
                ("fedcba9876543210".to_owned(), 32)
            ]
        );
        assert_eq!(limit_in(&limits, "0123456789abcdef"), Some(32));
        assert_eq!(
            limit_in(&limits, "FEDCBA9876543210ffff"),
            Some(32),
            "the first 16 digits count"
        );
        assert_eq!(limit_in(&limits, "0000000000000000"), None);
        assert_eq!(limit_in(&limits, "0123"), None, "too short to name one");
        assert_eq!(limit_in(&[], "0123456789abcdef"), None);
        // 15 digits, a letter past f, a limit of 0, none, no colon: left out.
        for bad in [
            "0123456789abcde:32",
            "0123456789abcdeg:32",
            "0123456789abcdef:0",
            "0123456789abcdef:",
            "0123456789abcdef",
        ] {
            assert!(parse_loop_limits(bad).is_empty(), "{bad:?}");
        }
        assert!(parse_loop_limits("").is_empty(), "empty: none");
        assert_eq!(
            parse_loop_limits(LOOP_LIMITS_BY_DEFAULT),
            [("7b2c3c1db2298f44".to_owned(), 1024)]
        );
    }

    #[test]
    fn a_named_program_translates_with_its_own_loop_limit_on_its_thread() {
        // (As a run without the switches has it.)
        if std::env::var_os(LOOP_LIMITS_SWITCH).is_some()
            || super::super::loop_limit() != super::super::lower::LOOP_LIMIT
        {
            return;
        }
        assert_eq!(
            loop_limit_here(),
            super::super::lower::LOOP_LIMIT,
            "no program named"
        );
        super::super::with_program("7B2C3C1DB2298F44", || assert_eq!(loop_limit_here(), 1024));
        super::super::with_program("7b2c3c1db2298f45", || {
            assert_eq!(loop_limit_here(), super::super::lower::LOOP_LIMIT)
        });
        assert!(programs_named_by_hash());
    }

    #[test]
    fn programs_are_unfolded_by_name_or_hash() {
        let list = parse_unfold(None);
        assert_eq!(
            list,
            ["CS_ShadowRenderTiled", "CS_GenerateShadowMasks_HairOnly", "lightAtlas"]
        );
        let tiled = b"\x00\x01shadows:CS_ShadowRenderTiled_Soft_1a2b3c4d_Wrapped\x00";
        let hair = b"\x02hair:CS_GenerateShadowMasks_HairOnly_9f8e7d6c_Wrapped";
        let other = b"\x00lights:CS_LightAtlas_00ff00ff_Wrapped\x00";
        assert_eq!(
            program_name(tiled),
            Some("shadows:CS_ShadowRenderTiled_Soft_1a2b3c4d")
        );
        assert!(named_in(&list, tiled, ""));
        assert!(named_in(&list, hair, ""));
        assert!(named_in(&list, b"ptfx:ptfx_CS_lightAtlas_NonLocalLights_Sprite_7939318e_Wrapped", ""));
        assert!(!named_in(&list, other, ""));
        assert!(!named_in(&list, b"no name here", "0123456789abcdef"));
        let by_hash = parse_unfold(Some("0123ABCD + "));
        assert!(named_in(&by_hash, other, "0123abcd99999999"));
        assert!(!named_in(&by_hash, other, ""), "no hash handed over");
        assert!(parse_unfold(Some("")).is_empty());
        assert!(parse_unfold(Some(" 0 ")).is_empty());
    }

    #[test]
    fn the_choice_by_name_holds_on_its_thread_while_the_program_translates() {
        if std::env::var_os("DILIH_UNFOLD").is_some() {
            return;
        }
        assert!(!unfolded_here());
        with_container(b"x:CS_ShadowRenderTiled_ab12cd34_Wrapped", || {
            assert!(unfolded_here());
            with_container(b"nothing", || assert!(!unfolded_here()));
            assert!(unfolded_here());
        });
        assert!(!unfolded_here());
    }
}
