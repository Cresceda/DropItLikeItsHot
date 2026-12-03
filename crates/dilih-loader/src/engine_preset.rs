//! `DILIH_ENGINE_PRESET`: the title's own draw-distance settings, a set at a
//! time (off by default: the title's stock settings, as before).
//!
//! Why: where the processor is the limit, a frame costs by its draws. The
//! house, ray tracing off, on an RTX 5080 and a Ryzen 7 9800X3D (run AO16):
//! 41.5 ms a frame at 5,900 draws and 57.0 ms at 12,400, as the bench walks
//! about the one place; over its five-second windows 30.2 ms and 2.2 ms for
//! every 1,000 draws. The Series S profile, which has the shorter draw
//! distance, ran there at 33.8 fps against the Series X profile's 31.3 in
//! the lighter view and 24.2 against 22.9 in the busier one, with 5 to 8 %
//! fewer draws (runs G1 and RO2 of one commit; G1 with DLSS at a smaller
//! scene too). The title has settings for how far and how small it draws
//! ([`crate::engine`]), each a switch of its own and off unless asked;
//! nobody has to know four of them by heart to try them together.
//!
//! - `performance`: `DILIH_LOD_SCALE=0.5` (the title's own value on the
//!   Series S profile; 0.75 on Series X: 525 m in place of 762 m),
//!   `DILIH_SMALL_CULL=2.0`, `DILIH_VEHICLE_LOD_BIAS=0.5` and
//!   `DILIH_LOW_SHADOWS=1` (1,280 px, a tier of the title's own table).
//! - `low`: `DILIH_LOD_SCALE=0.35`, `DILIH_SMALL_CULL=2.5`,
//!   `DILIH_VEHICLE_LOD_BIAS=0.5` and `DILIH_LOW_SHADOWS=2` (1,024 px): the
//!   set of the session `engine` tells of, which drew hair, floors, walls,
//!   lights and shadows as they should be.
//!
//! Neither sets `DILIH_LOW_VOLUMETRIC`: the session that had it on drew
//! floors and walls black indoors, the one without it did not.
//!
//! A switch given by itself wins over the preset, whatever it says: with
//! `DILIH_ENGINE_PRESET=performance` and `DILIH_LOW_SHADOWS=0` the shadows
//! stay the title's.
//!
//! What it changes in the picture: things far away are drawn in their
//! simpler forms sooner, small things far away not at all, and shadows are
//! softer at their edges. Not measured here yet.

/// A set of the title's engine settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Performance,
    Low,
}

/// The switches a preset may set, in the order [`crate::engine`] applies them.
pub const SWITCHES: [&str; 4] = [
    "DILIH_LOW_SHADOWS",
    "DILIH_LOD_SCALE",
    "DILIH_SMALL_CULL",
    "DILIH_VEHICLE_LOD_BIAS",
];

impl Preset {
    /// `performance` (`perf`, `1`) or `low` (`2`); `None` for none asked
    /// (empty, `0`, `off`, `stock`) and for what is not a preset's name.
    pub fn parse(spec: &str) -> Option<Self> {
        match spec.trim().to_ascii_lowercase().as_str() {
            "performance" | "perf" | "1" => Some(Self::Performance),
            "low" | "lowest" | "2" => Some(Self::Low),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::Low => "low",
        }
    }

    /// What the preset gives the switch `name`; `None`: it leaves that one
    /// as the title has it.
    pub fn value(self, name: &str) -> Option<&'static str> {
        let values = match self {
            Self::Performance => ["1", "0.5", "2.0", "0.5"],
            Self::Low => ["2", "0.35", "2.5", "0.5"],
        };
        SWITCHES
            .iter()
            .position(|s| *s == name)
            .map(|at| values[at])
    }
}

/// Whether `spec` asks for no preset at all (as against a name not known).
fn none_asked(spec: &str) -> bool {
    let s = spec.trim();
    s.is_empty() || s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("stock")
}

/// The text of the switch `name`: the user's own if the switch is set
/// (whatever it says, `0` and `stock` too: they keep the title's setting
/// against the preset), else the preset's.
pub fn spec_of(name: &str, own: Option<String>, preset: Option<Preset>) -> Option<String> {
    own.or_else(|| preset.and_then(|p| p.value(name)).map(str::to_owned))
}

/// `DILIH_ENGINE_PRESET`, read once; a name that is no preset's is said
/// once, and nothing is set.
pub fn asked() -> Option<Preset> {
    static ASKED: std::sync::OnceLock<Option<Preset>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let spec = std::env::var("DILIH_ENGINE_PRESET").ok()?;
        let preset = Preset::parse(&spec);
        if preset.is_none() && !none_asked(&spec) {
            eprintln!(
                "DILIH: DILIH_ENGINE_PRESET={spec}: expected performance, low, or 0/off/stock"
            );
        }
        preset
    })
}

/// The switch `name` as [`crate::engine`] reads it: from the environment,
/// else from the preset asked for.
pub fn var(name: &str) -> Option<String> {
    spec_of(name, std::env::var(name).ok(), asked())
}

/// For the run's first lines: the preset and what it sets, with the
/// switches the user gave by themselves marked as theirs.
pub fn line(preset: Preset, own: impl Fn(&str) -> Option<String>) -> String {
    let parts: Vec<String> = SWITCHES
        .iter()
        .filter_map(|name| {
            let short = name.trim_start_matches("DILIH_");
            match (own(name), preset.value(name)) {
                (Some(theirs), _) => Some(format!("{short}={} (given by itself)", theirs.trim())),
                (None, Some(value)) => Some(format!("{short}={value}")),
                (None, None) => None,
            }
        })
        .collect();
    format!(
        "preset {} (DILIH_ENGINE_PRESET): {}",
        preset.name(),
        parts.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{ShadowPreset, parse_lod_scale, parse_small_cull, parse_vehicle_lod_bias};

    #[test]
    fn names_of_presets() {
        for (spec, preset) in [
            ("performance", Some(Preset::Performance)),
            (" Performance ", Some(Preset::Performance)),
            ("perf", Some(Preset::Performance)),
            ("1", Some(Preset::Performance)),
            ("low", Some(Preset::Low)),
            ("LOW", Some(Preset::Low)),
            ("2", Some(Preset::Low)),
            ("", None),
            ("0", None),
            ("off", None),
            ("stock", None),
            ("ultra", None),
            ("performance2", None),
        ] {
            assert_eq!(Preset::parse(spec), preset, "{spec:?}");
        }
        assert!(none_asked("") && none_asked(" 0 ") && none_asked("OFF") && none_asked("stock"));
        assert!(!none_asked("ultra") && !none_asked("performance"));
        assert_eq!(
            Preset::parse(Preset::Performance.name()),
            Some(Preset::Performance)
        );
        assert_eq!(Preset::parse(Preset::Low.name()), Some(Preset::Low));
    }

    /// Every value a preset gives is one its switch's own parser takes, and
    /// is what the module's text says: the Series S profile's draw distance
    /// for `performance`, the other session's set for `low`.
    #[test]
    fn every_value_is_one_its_switch_takes() {
        for preset in [Preset::Performance, Preset::Low] {
            for name in SWITCHES {
                assert!(preset.value(name).is_some(), "{preset:?} {name}");
            }
            assert_eq!(
                preset.value("DILIH_LOW_VOLUMETRIC"),
                None,
                "never the volumetrics"
            );
            assert_eq!(preset.value("DILIH_THIN"), None);
        }
        let p = Preset::Performance;
        assert_eq!(
            ShadowPreset::parse(p.value("DILIH_LOW_SHADOWS").unwrap()),
            Some(ShadowPreset::Low1280)
        );
        assert_eq!(
            parse_lod_scale(p.value("DILIH_LOD_SCALE").unwrap()),
            Some(0.5)
        );
        assert_eq!(
            parse_small_cull(p.value("DILIH_SMALL_CULL").unwrap()),
            Some(2.0)
        );
        assert_eq!(
            parse_vehicle_lod_bias(p.value("DILIH_VEHICLE_LOD_BIAS").unwrap()),
            Some(0.5)
        );
        let l = Preset::Low;
        assert_eq!(
            ShadowPreset::parse(l.value("DILIH_LOW_SHADOWS").unwrap()),
            Some(ShadowPreset::UltraLow1024)
        );
        assert_eq!(
            parse_lod_scale(l.value("DILIH_LOD_SCALE").unwrap()),
            Some(0.35)
        );
        assert_eq!(
            parse_small_cull(l.value("DILIH_SMALL_CULL").unwrap()),
            Some(2.5)
        );
        assert_eq!(
            parse_vehicle_lod_bias(l.value("DILIH_VEHICLE_LOD_BIAS").unwrap()),
            Some(0.5)
        );
        // `low` draws no further and no smaller than `performance`.
        assert!(
            parse_lod_scale(l.value("DILIH_LOD_SCALE").unwrap())
                < parse_lod_scale(p.value("DILIH_LOD_SCALE").unwrap())
        );
        assert!(
            parse_small_cull(l.value("DILIH_SMALL_CULL").unwrap())
                > parse_small_cull(p.value("DILIH_SMALL_CULL").unwrap())
        );
    }

    /// A switch given by itself wins, `0` and `stock` included (they keep
    /// the title's setting); without a preset nothing is added.
    #[test]
    fn a_switch_given_by_itself_wins() {
        let p = Some(Preset::Performance);
        assert_eq!(spec_of("DILIH_LOD_SCALE", None, p).as_deref(), Some("0.5"));
        assert_eq!(
            spec_of("DILIH_LOD_SCALE", Some("0.9".into()), p).as_deref(),
            Some("0.9")
        );
        assert_eq!(
            spec_of("DILIH_LOD_SCALE", Some("0".into()), p).as_deref(),
            Some("0")
        );
        assert_eq!(
            parse_lod_scale(&spec_of("DILIH_LOD_SCALE", Some("stock".into()), p).unwrap()),
            None
        );
        assert_eq!(
            spec_of("DILIH_LOW_SHADOWS", Some("0".into()), p).as_deref(),
            Some("0")
        );
        assert_eq!(
            ShadowPreset::parse(&spec_of("DILIH_LOW_SHADOWS", Some("0".into()), p).unwrap()),
            None
        );
        assert_eq!(spec_of("DILIH_LOW_VOLUMETRIC", None, p), None);
        assert_eq!(spec_of("DILIH_LOD_SCALE", None, None), None);
        assert_eq!(
            spec_of("DILIH_LOD_SCALE", Some("0.4".into()), None).as_deref(),
            Some("0.4")
        );
    }

    #[test]
    fn the_line_says_what_is_set_and_by_whom() {
        let none = |_: &str| None;
        assert_eq!(
            line(Preset::Performance, none),
            "preset performance (DILIH_ENGINE_PRESET): LOW_SHADOWS=1, LOD_SCALE=0.5, SMALL_CULL=2.0, VEHICLE_LOD_BIAS=0.5"
        );
        let own = |name: &str| (name == "DILIH_LOW_SHADOWS").then(|| " 0 ".to_owned());
        assert_eq!(
            line(Preset::Low, own),
            "preset low (DILIH_ENGINE_PRESET): LOW_SHADOWS=0 (given by itself), LOD_SCALE=0.35, SMALL_CULL=2.5, VEHICLE_LOD_BIAS=0.5"
        );
    }
}
