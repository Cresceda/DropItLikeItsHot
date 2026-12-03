//! More from the lighting stand-in, as taste options (both off unless set). The estimate's
//! light has no shape of its own: every point of a room gets the room's mean light from the
//! side it faces, shaded only in creases of half a metre. Traced light is darker under and
//! behind things and comes from where the room is open; that is most of why the stand-in looks
//! flat beside it.
//!
//! - `DILIH_AMBIENT_OCCLUSION=<strength>[,<metres>]` (strength 0 to 1.5, off when unset or 0;
//!   metres 0.5 to 8, 2 when not given): what stands around a point out to that distance
//!   shades it. Along eight directions on the screen, in four steps that double, the highest
//!   thing above the point's own plane is that side's horizon; the light of the sky's dome
//!   under a horizon does not arrive, and what does arrive comes from the arc left open, so
//!   the estimate is read along the mean of the open arcs instead of along the normal (a wall
//!   beside a cupboard is lit from the room, not from the cupboard). With the creases, the
//!   darker of the two counts, not both. Cost on the card: 32 depth reads a pixel more in the
//!   pass that raises the light, about 0.4 to 0.8 ms at 2560x1440 on an RTX 5080-class card.
//! - `DILIH_AMBIENT_STEADY=<share>` (0 to 0.95, off when unset or 0): each of the 64x36 cells
//!   the screen's light is averaged in keeps that share of what it held the frame before. A
//!   cell reads 25 places of the picture: a lamp or a glint that crosses them switched the
//!   cell, and with it the light of the room, from one frame to the next; now it fades in and
//!   out over a few frames (at 0.75, four). No cost. The light then follows a cut or a lamp
//!   switched on that much later.
//!
//! Both act wherever the estimate is made: with native ray tracing and `DILIH_AMBIENT_RT` (or
//! `DILIH_RT_DARK_LIFT`) the band's estimate is shaded and steadied the same way.
//!
//! Both are text of the stand-in's own passes (`super::SOURCE`, under `REACH` and `STEADY`):
//! no shader of the title is translated differently, so the shader cache is not keyed by them.

use std::sync::OnceLock;

/// `DILIH_AMBIENT_OCCLUSION` as written: the strength and the reach in metres. `None`: off.
/// Pure, for testing.
pub(super) fn parse_occlusion(text: &str) -> Option<(f32, f32)> {
    let mut parts = text.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let strength = parts.next().flatten().filter(|v| *v > 0.0)?.min(1.5);
    let metres = parts.next().flatten().filter(|v| *v > 0.0).map_or(2.0, |m| m.clamp(0.5, 8.0));
    Some((strength, metres))
}

/// `DILIH_AMBIENT_STEADY` as written: the share a cell keeps, 0 (off) to 0.95. Pure, for
/// testing.
pub(super) fn parse_steady(text: &str) -> f32 {
    text.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).map_or(0.0, |v| v.min(0.95))
}

/// The lines put in front of the passes' text for what the two switches ask (none: nothing).
/// Pure, for testing.
pub(super) fn defines_for(occlusion: Option<(f32, f32)>, steady: f32) -> String {
    let mut text = String::new();
    if let Some((strength, metres)) = occlusion {
        text.push_str(&format!("#define REACH {metres:?}\n#define REACH_STRENGTH {strength:?}\n"));
    }
    if steady > 0.0 {
        text.push_str(&format!("#define STEADY {steady:?}\n"));
    }
    text
}

/// [`defines_for`] the switches as set, read once (and said once when they ask anything).
pub(super) fn defines() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let occlusion = parse_occlusion(&var("DILIH_AMBIENT_OCCLUSION"));
        let steady = parse_steady(&var("DILIH_AMBIENT_STEADY"));
        if let Some((strength, metres)) = occlusion {
            tracing::info!(
                strength,
                metres,
                "ambient stand-in: what stands around a point shades it, and its light comes from the open side (DILIH_AMBIENT_OCCLUSION)"
            );
        }
        if steady > 0.0 {
            tracing::info!(share = steady, "ambient stand-in: each cell keeps a share of the light it held (DILIH_AMBIENT_STEADY)");
        }
        defines_for(occlusion, steady)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_read() {
        assert_eq!(parse_occlusion(""), None);
        assert_eq!(parse_occlusion("0"), None);
        assert_eq!(parse_occlusion("off"), None);
        assert_eq!(parse_occlusion("-1"), None);
        assert_eq!(parse_occlusion("nan"), None);
        assert_eq!(parse_occlusion("0.6"), Some((0.6, 2.0)));
        assert_eq!(parse_occlusion(" 0.6 , 3 "), Some((0.6, 3.0)));
        assert_eq!(parse_occlusion("1"), Some((1.0, 2.0)));
        // Held to what the pass is made for.
        assert_eq!(parse_occlusion("9,0.1"), Some((1.5, 0.5)));
        assert_eq!(parse_occlusion("0.6,100"), Some((0.6, 8.0)));
        assert_eq!(parse_occlusion("0.6,x"), Some((0.6, 2.0)));
        assert_eq!(parse_occlusion("0.6,0"), Some((0.6, 2.0)));

        assert_eq!(parse_steady(""), 0.0);
        assert_eq!(parse_steady("0"), 0.0);
        assert_eq!(parse_steady("x"), 0.0);
        assert_eq!(parse_steady("-0.5"), 0.0);
        assert_eq!(parse_steady(" 0.75 "), 0.75);
        assert_eq!(parse_steady("1"), 0.95);
    }

    #[test]
    fn nothing_is_defined_without_the_switches() {
        assert_eq!(defines_for(None, 0.0), "");
        assert_eq!(defines_for(Some((0.6, 2.0)), 0.0), "#define REACH 2.0\n#define REACH_STRENGTH 0.6\n");
        assert_eq!(defines_for(None, 0.75), "#define STEADY 0.75\n");
        assert_eq!(defines_for(Some((1.0, 3.5)), 0.5), "#define REACH 3.5\n#define REACH_STRENGTH 1.0\n#define STEADY 0.5\n");
    }

    /// The passes' text has both parts, each under its own name, so a text without the
    /// switches is the text as it was.
    #[test]
    fn the_text_has_both_parts_under_their_names() {
        let text = super::super::SOURCE;
        for name in ["#ifdef REACH\n", "#ifdef STEADY\n"] {
            assert!(text.contains(name), "{name:?}");
        }
        assert!(text.contains("REACH_STRENGTH") && text.contains("lerp(now, held.rgb, STEADY)"));
        // Nothing of either outside its block: without the names the compiler sees neither.
        let mut inside = 0;
        for line in text.lines() {
            let line = line.trim();
            if line == "#ifdef REACH" || line == "#ifdef STEADY" {
                inside += 1;
            } else if inside > 0 && (line == "#endif" || line == "#else") {
                inside -= 1;
            } else if inside == 0 {
                assert!(!line.contains("REACH") && !line.contains("STEADY"), "outside its block: {line}");
            }
        }
        assert_eq!(inside, 0);
    }

    /// Every pass compiles with both switches on (the system's compiler; no device needed).
    #[test]
    fn the_passes_compile_with_both_switches() {
        use windows::core::s;
        let defines = defines_for(Some((0.6, 2.0)), 0.75);
        for (part, entry) in [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
        ] {
            let text = format!("#define {part}\n{defines}#define FLOOR 0.035\n#define HOLD 0.0\n{}", super::super::SOURCE);
            crate::host::compile(&text, entry, s!("cs_5_1")).unwrap_or_else(|e| panic!("{part} with both switches: {e}"));
        }
    }
}
