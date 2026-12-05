//! What the menu holds: its pages, the settings on them and their choices,
//! the tools, and where the cursor is. Pure: presses in, effects out; the
//! caller applies and saves what an effect says.

use super::keys::{BACK, DOWN, LEFT, NEXT, OK, PREV, RIGHT, TOGGLE, UP};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Picture,
    Performance,
    /// The title's own detail settings, patched at the start (`dilih_loader::engine`'s detail
    /// switches, from JustCity): each STOCK unless picked.
    Detail,
    Controls,
    Info,
    Tools,
}

pub(crate) const PAGES: [Page; 6] = [Page::Picture, Page::Performance, Page::Detail, Page::Controls, Page::Info, Page::Tools];

impl Page {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Page::Picture => "PICTURE",
            Page::Performance => "PERFORMANCE",
            Page::Detail => "DETAIL",
            Page::Controls => "CONTROLS",
            Page::Info => "INFO",
            Page::Tools => "TOOLS",
        }
    }
}

/// When a change takes effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum When {
    /// At once, in this run.
    Live,
    /// At the next start.
    NextStart,
    /// At the next start, and the shaders are translated again for it.
    Restart,
}

impl When {
    pub(crate) fn tag(self) -> &'static str {
        match self {
            When::Live => "LIVE",
            When::NextStart => "NEXT START",
            When::Restart => "NEEDS RESTART",
        }
    }
}

/// Where a setting is kept in `launcher.ini`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    /// A launcher setting of its own (`dlss=balanced`).
    Key(&'static str),
    /// A line of the launcher's further switches (`extra`): `NAME=value`,
    /// no line for the choice whose value is empty.
    Switch(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Id {
    RayTracing,
    Dlss,
    RayReconstruction,
    FrameGeneration,
    Sharpening,
    Aniso,
    LodBias,
    Window,
    LodScale,
    Overlay,
    Panel,
    LowVram,
    MotionBlur,
    /// One of the title's detail switches ([`Page::Detail`]), by its name.
    Detail(&'static str),
    MouseLook,
    InvertY,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Choice {
    pub(crate) value: &'static str,
    pub(crate) label: &'static str,
}

const fn c(value: &'static str, label: &'static str) -> Choice {
    Choice { value, label }
}

#[derive(Debug)]
pub(crate) struct Setting {
    pub(crate) id: Id,
    pub(crate) page: Page,
    pub(crate) label: &'static str,
    pub(crate) when: When,
    pub(crate) kept: Kept,
    pub(crate) choices: &'static [Choice],
    /// Further switch lines taken out when this one is written: they would
    /// override it. The first holds the setting's value where it is there.
    pub(crate) clears: &'static [&'static str],
    pub(crate) hint: &'static str,
}

pub(crate) const SETTINGS: &[Setting] = &[
    Setting {
        id: Id::RayTracing,
        page: Page::Picture,
        label: "RAY TRACING",
        when: When::Restart,
        kept: Kept::Key("raytracing"),
        choices: &[c("off", "OFF"), c("on", "NATIVE DXR")],
        clears: &[],
        hint: "NATIVE DXR: THE CARD'S RAY TRACING HARDWARE ON STRUCTURES BUILT FROM THE TITLE'S GEOMETRY. \
               CHANGES HOW SHADERS ARE TRANSLATED: TAKES EFFECT AFTER A RESTART.",
    },
    Setting {
        id: Id::Dlss,
        page: Page::Picture,
        label: "DLSS",
        when: When::NextStart,
        kept: Kept::Key("dlss"),
        choices: &[
            c("off", "OFF"),
            c("dlaa", "DLAA"),
            c("quality", "QUALITY"),
            c("balanced", "BALANCED"),
            c("performance", "PERFORMANCE"),
        ],
        clears: &[],
        hint: "NVIDIA DLSS IN PLACE OF THE TITLE'S OWN UPSCALING. NEEDS AN RTX CARD AND THE STREAMLINE FOLDER SET IN THE LAUNCHER.",
    },
    Setting {
        id: Id::RayReconstruction,
        page: Page::Picture,
        label: "RAY RECONSTRUCTION",
        when: When::NextStart,
        kept: Kept::Key("rr"),
        choices: &[c("off", "OFF"), c("on", "ON")],
        clears: &[],
        hint: "DLSS RAY RECONSTRUCTION IN PLACE OF SUPER RESOLUTION. ONLY WITH DLSS AND RAY TRACING ON; EXPERIMENTAL.",
    },
    Setting {
        id: Id::FrameGeneration,
        page: Page::Picture,
        label: "FRAME GENERATION",
        when: When::NextStart,
        kept: Kept::Key("framegen"),
        choices: &[
            c("0", "OFF"),
            c("1", "DLSS 2X"),
            c("3", "DLSS 3X"),
            c("4", "DLSS 4X"),
            c("fsr", "FSR 3"),
            c("lossless", "LOSSLESS SCALING"),
        ],
        clears: &[],
        hint: "DLSS FRAME GENERATION NEEDS DLSS ON AND AN RTX 40 OR LATER (3X AND 4X: RTX 50). FSR 3 NEEDS AMD'S FIDELITYFX FILES. \
               FSR 3 AND LOSSLESS SCALING SET DLSS QUALITY AND DLAA TO BALANCED.",
    },
    Setting {
        id: Id::Sharpening,
        page: Page::Picture,
        label: "SHARPENING",
        when: When::Live,
        kept: Kept::Key("sharpen"),
        choices: &[
            c("off", "OFF"),
            c("0.3", "CAS LIGHT"),
            c("0.5", "CAS MEDIUM"),
            c("0.8", "CAS STRONG"),
            c("nis:0.3", "NIS LIGHT"),
            c("nis:0.5", "NIS MEDIUM"),
            c("nis:0.8", "NIS STRONG"),
        ],
        clears: &["DILIH_SHARPEN", "DILIH_SHARPEN_STRENGTH", "DILIH_CAS"],
        hint: "SHARPENS THE FINISHED PICTURE (DILIH_SHARPEN): THE SCENE IN FRONT OF THE INTERFACE, ON SERIES X AND SERIES S. \
               CAS: CONTRAST ADAPTIVE; NIS: NVIDIA'S. THE PASS IS COMPILED WHEN FIRST CHOSEN (A MOMENT).",
    },
    Setting {
        id: Id::Aniso,
        page: Page::Picture,
        label: "ANISOTROPIC FILTER",
        when: When::NextStart,
        kept: Kept::Key("aniso"),
        choices: &[c("title", "TITLE'S OWN"), c("8", "8X"), c("16", "16X"), c("16t", "16X, TILING TOO")],
        clears: &["DILIH_ANISO"],
        hint: "THE SAMPLES SURFACES SEEN AT A SLANT TAKE AT LEAST (DILIH_ANISO; THE TITLE ASKS FOR 4 TO 8). \
               TILING TOO: ALSO THE REPEATING TEXTURES IT ONLY BLENDS. THE PIPELINES IT CHANGES ARE COMPILED AT THE NEXT START.",
    },
    Setting {
        id: Id::LodBias,
        page: Page::Picture,
        label: "TEXTURE LOD BIAS",
        when: When::NextStart,
        kept: Kept::Key("lodbias"),
        choices: &[c("0", "TITLE'S OWN"), c("-0.5", "FINER (-0.5)"), c("-1", "FINEST (-1.0)")],
        clears: &["DILIH_LOD_BIAS"],
        hint: "A FINER LEVEL OF THE SAME TEXTURES (DILIH_LOD_BIAS): SHARPER SURFACES; FINEST CAN SHIMMER WHILE MOVING.",
    },
    Setting {
        id: Id::Window,
        page: Page::Picture,
        label: "WINDOW",
        when: When::NextStart,
        kept: Kept::Key("screen"),
        choices: &[c("window", "WITH A CAPTION"), c("borderless", "FULLSCREEN BORDERLESS")],
        clears: &["DILIH_DISPLAY"],
        hint: "FULLSCREEN BORDERLESS (DILIH_DISPLAY), THE DEFAULT: OVER THE WHOLE MAIN MONITOR, A PICTURE OF ITS SIZE SHOWN PIXEL \
               FOR PIXEL, NOT SCALED AND COMPOSED BY WINDOWS EVERY FRAME. ALT+F4 CLOSES THE GAME.",
    },
    Setting {
        id: Id::LodScale,
        page: Page::Picture,
        label: "LOD SCALE",
        when: When::NextStart,
        kept: Kept::Switch("DILIH_LOD_SCALE"),
        choices: &[c("", "STOCK"), c("0.5", "0.50"), c("0.35", "0.35"), c("0.25", "0.25")],
        clears: &[],
        hint: "THE TITLE'S DETAIL DISTANCE SCALE (DILIH_LOD_SCALE; STOCK IS 0.50 ON SERIES S, 0.75 ON SERIES X). \
               LOWER: LESS DETAIL FAR AWAY, LESS WORK.",
    },
    Setting {
        id: Id::Overlay,
        page: Page::Performance,
        label: "FPS OVERLAY",
        when: When::Live,
        kept: Kept::Key("overlay"),
        choices: &[c("off", "OFF"), c("on", "ON")],
        clears: &[],
        hint: "FRAMES A SECOND, MS A FRAME, THE CPU'S TIME PREPARING SUBMISSIONS AND ITS WAIT FOR THE GPU, \
               IN THE TOP LEFT CORNER (DILIH_OVERLAY=1 AT THE START).",
    },
    Setting {
        id: Id::Panel,
        page: Page::Performance,
        label: "STATS PANEL (F3)",
        when: When::Live,
        kept: Kept::Switch("DILIH_PANEL"),
        choices: &[c("", "OFF"), c("1", "ON")],
        clears: &[],
        hint: "THE RUN'S NUMBERS IN THE TOP LEFT CORNER: FPS, FRAMES SHOWN WITH FRAME GENERATION, DRAWS, HOW BUSY THE GPU                AND THE SUBMIT THREAD ARE, COPIES, RAM AND VRAM. F3 SHOWS AND HIDES IT TOO (DILIH_PANEL=1 AT THE START).",
    },
    Setting {
        id: Id::LowVram,
        page: Page::Performance,
        label: "LOW-VRAM PROFILE",
        when: When::NextStart,
        kept: Kept::Switch("DILIH_LOW_VRAM"),
        choices: &[c("", "AUTO"), c("0", "OFF"), c("1", "ON"), c("tight", "TIGHT"), c("min", "MINIMAL")],
        clears: &[],
        hint: "SMALLER TEXTURE POOLS AND RAY TRACING STRUCTURES, MEMORY GIVEN BACK PAST THE CARD'S BUDGET \
               (DILIH_LOW_VRAM). AUTO: CHOSEN BY THE CARD'S MEMORY (MINIMAL: 6 GB CARDS AND LESS).",
    },
    Setting {
        id: Id::MotionBlur,
        page: Page::Performance,
        label: "MOTION BLUR",
        when: When::NextStart,
        kept: Kept::Switch("DILIH_MOTION_BLUR"),
        choices: &[c("", "ON"), c("0", "OFF")],
        clears: &[],
        hint: "OFF LEAVES THE TITLE'S MOTION BLUR PASSES OUT (DILIH_MOTION_BLUR=0): A TASTE, AND A LITTLE LESS GPU WORK.",
    },
    detail("SHADOW CASCADES", "DILIH_SHADOW_CASCADES", &[c("", "STOCK (4)"), c("3", "3"), c("2", "2"), c("1", "1")],
        "SHADOW CASCADES THE SUN DRAWS (DILIH_SHADOW_CASCADES). FEWER: FEWER SHADOW DRAWS, SHADOWS END NEARER."),
    detail("SHADOW DISTANCE", "DILIH_SHADOW_DIST", &[c("", "STOCK"), c("min", "MINIMUM")],
        "THE SHADOW DISTANCE SETTINGS AT THEIR LEAST (DILIH_SHADOW_DIST=MIN): FEWER SHADOW DRAWS FAR AWAY."),
    detail("GRASS SHADOWS", "DILIH_GRASS_SHADOWS", &[c("", "STOCK"), c("0", "OFF")],
        "GRASS CASTS NO SHADOWS (DILIH_GRASS_SHADOWS=0): FEWER SHADOW DRAWS IN PARKS AND FIELDS."),
    detail("SHADOW EXTRAS", "DILIH_SHADOW_EXTRAS", &[c("", "STOCK"), c("0", "OFF")],
        "NO SHADOWS OF TINTED GLASS AND PARTICLES (DILIH_SHADOW_EXTRAS=0)."),
    detail("VOLUMETRICS", "DILIH_VOLUMETRIC_QUALITY", &[c("", "STOCK"), c("0", "LOW"), c("1", "MEDIUM"), c("2", "HIGH"), c("3", "ULTRA")],
        "THE QUALITY OF FOG AND LIGHT SHAFTS, RAY MARCHING AND LIGHTING (DILIH_VOLUMETRIC_QUALITY)."),
    detail("TREE TESSELLATION", "DILIH_TREE_TESS", &[c("", "STOCK"), c("0", "OFF")],
        "TREES WITHOUT TESSELLATION (DILIH_TREE_TESS=0): FLATTER BARK UP CLOSE, LESS WORK."),
    detail("TREE QUALITY", "DILIH_TREE_QUALITY", &[c("", "STOCK"), c("0", "LOW"), c("1", "MEDIUM"), c("2", "HIGH"), c("3", "ULTRA")],
        "THE QUALITY TIER OF TREES (DILIH_TREE_QUALITY). LOWER: SIMPLER TREES, FEWER DRAWS."),
    detail("FOLIAGE DISTANCE", "DILIH_FOLIAGE_TIER", &[c("", "STOCK"), c("0", "LOWEST")],
        "THE DISTANCE TIER OF FOLIAGE AT ITS LOWEST (DILIH_FOLIAGE_TIER=0): PLANTS END NEARER."),
    detail("TESSELLATION", "DILIH_TESS_LOW", &[c("", "STOCK"), c("1", "LOW")],
        "TESSELLATION AND DEEP SURFACES (SNOW, MUD, SAND) AT THEIR LOWEST (DILIH_TESS_LOW=1)."),
    detail("ITERATION TIER", "DILIH_ITER_TIER", &[c("", "STOCK"), c("0", "LOWEST")],
        "A SUBSYSTEM'S ITERATION COUNTS AT THEIR LOWEST TIER (DILIH_ITER_TIER=0). EXPERIMENTAL."),
    detail("WORLD LOD DISTANCE", "DILIH_WORLD_DIST_SCALE", &[c("", "STOCK"), c("0.85", "0.85"), c("0.7", "0.70"), c("0.5", "0.50")],
        "THE DISTANCES THE WORLD'S DETAIL LEVELS CHANGE AT, SCALED (DILIH_WORLD_DIST_SCALE): LOWER POPS NEARER, LESS WORK."),
    Setting {
        id: Id::MouseLook,
        page: Page::Controls,
        label: "MOUSE SENSITIVITY",
        when: When::Live,
        kept: Kept::Key("mouse_sens"),
        choices: &MOUSE_STEPS,
        clears: &["DILIH_MOUSE_LOOK"],
        hint: "HOW FAR THE CAMERA TURNS FOR THE MOUSE MOVED (DILIH_MOUSE_LOOK: STICK TRAVEL A PIXEL). \
               5 IS THE DEFAULT (0.075); 1 ABOUT 0.4 OF IT, 10 ABOUT 2.5 TIMES.",
    },
    Setting {
        id: Id::InvertY,
        page: Page::Controls,
        label: "INVERT MOUSE Y",
        when: When::Live,
        kept: Kept::Key("mouse_invert"),
        choices: &[c("off", "OFF"), c("on", "ON")],
        clears: &["DILIH_MOUSE_INVERT_Y"],
        hint: "ON: THE MOUSE MOVED UP TURNS THE CAMERA DOWN (DILIH_MOUSE_INVERT_Y=1).",
    },
];

/// Mouse look's ten steps (`DILIH_MOUSE_LOOK` values): 5 is the default,
/// about 0.4x to 2.5x of it. None is off: mouse look stays on.
pub(crate) const MOUSE_STEPS: [Choice; 10] = [
    c("0.03", "1"),
    c("0.04", "2"),
    c("0.05", "3"),
    c("0.06", "4"),
    c("0.075", "5 (DEFAULT)"),
    c("0.09", "6"),
    c("0.11", "7"),
    c("0.13", "8"),
    c("0.16", "9"),
    c("0.2", "10"),
];

/// A row of [`Page::Detail`]: a switch line of its own, read at the next start.
const fn detail(label: &'static str, switch: &'static str, choices: &'static [Choice], hint: &'static str) -> Setting {
    Setting {
        id: Id::Detail(switch),
        page: Page::Detail,
        label,
        when: When::NextStart,
        kept: Kept::Switch(switch),
        choices,
        clears: &[],
        hint,
    }
}

/// The index of the setting `id` in [`SETTINGS`].
pub(crate) fn index(id: Id) -> usize {
    SETTINGS.iter().position(|s| s.id == id).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    OpenLogs,
    OpenCache,
    Report,
}

pub(crate) const TOOLS: [(Tool, &str, &str); 3] = [
    (Tool::OpenLogs, "OPEN LOGS FOLDER", "OPENS THE FOLDER WITH THE NEWEST RUN LOG IN EXPLORER."),
    (Tool::OpenCache, "OPEN CACHE FOLDER", "OPENS THE SHADER AND PIPELINE CACHE FOLDER IN EXPLORER."),
    (
        Tool::Report,
        "WRITE REPORT BUNDLE",
        "WRITES A ZIP TO THE DESKTOP WITH THE NEWEST LOG, LAUNCHER.INI AND THIS PC'S SUMMARY, FOR A BUG REPORT.",
    ),
];

/// A line of a page the cursor can be on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// The pages' names: left and right change the page.
    Tabs,
    Setting(usize),
    Tool(Tool),
}

/// The lines of `page` the cursor can be on, the tabs first.
pub(crate) fn rows(page: Page) -> Vec<Row> {
    let mut rows = vec![Row::Tabs];
    match page {
        Page::Tools => rows.extend(TOOLS.iter().map(|(t, _, _)| Row::Tool(*t))),
        _ => rows.extend((0..SETTINGS.len()).filter(|&i| SETTINGS[i].page == page).map(Row::Setting)),
    }
    rows
}

/// What the caller has to do after presses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Opened,
    Closed,
    /// These (setting, choice) pairs were applied: take the live ones into
    /// use and save all of them.
    Apply(Vec<(usize, usize)>),
    Run(Tool),
}

/// The menu's state.
#[derive(Clone, Debug)]
pub(crate) struct Menu {
    pub(crate) open: bool,
    page: usize,
    row: usize,
    /// Per setting: the choice saved (what the next start uses, and for a
    /// live setting what runs now).
    saved: Vec<usize>,
    /// Per setting: the choice this run started with, where it is one.
    running: Vec<Option<usize>>,
    /// Per setting: a choice picked but not applied yet.
    pending: Vec<Option<usize>>,
}

impl Menu {
    pub(crate) fn new(saved: Vec<usize>, running: Vec<Option<usize>>) -> Menu {
        debug_assert_eq!(saved.len(), SETTINGS.len());
        debug_assert_eq!(running.len(), SETTINGS.len());
        Menu { open: false, page: 0, row: 0, saved, running, pending: vec![None; SETTINGS.len()] }
    }

    pub(crate) fn page(&self) -> Page {
        PAGES[self.page]
    }

    pub(crate) fn row(&self) -> Row {
        rows(self.page())[self.row]
    }

    pub(crate) fn saved(&self, setting: usize) -> usize {
        self.saved[setting]
    }

    /// Takes over a choice the saving changed on its own.
    pub(crate) fn set_saved(&mut self, setting: usize, value: &str) {
        if let Some(choice) = choice_of(&SETTINGS[setting], value) {
            self.saved[setting] = choice;
        }
    }

    pub(crate) fn running(&self, setting: usize) -> Option<usize> {
        self.running[setting]
    }

    /// The choice shown for `setting`: the one picked, else the one saved.
    pub(crate) fn shown(&self, setting: usize) -> usize {
        self.pending[setting].unwrap_or(self.saved[setting])
    }

    pub(crate) fn is_pending(&self, setting: usize) -> bool {
        self.pending[setting].is_some()
    }

    /// How many changes wait for Enter.
    pub(crate) fn pending_count(&self) -> usize {
        self.pending.iter().flatten().count()
    }

    fn turn_page(&mut self, forward: bool) {
        let n = PAGES.len();
        self.page = if forward { (self.page + 1) % n } else { (self.page + n - 1) % n };
        self.row = 0;
    }

    /// Acts on `presses` (bits of [`super::keys`]).
    pub(crate) fn press(&mut self, presses: u16) -> Vec<Effect> {
        let mut effects = Vec::new();
        if presses == 0 {
            return effects;
        }
        if !self.open {
            if presses & TOGGLE != 0 {
                self.open = true;
                effects.push(Effect::Opened);
            }
            return effects;
        }
        if presses & (TOGGLE | BACK) != 0 {
            self.open = false;
            self.pending.iter_mut().for_each(|p| *p = None);
            effects.push(Effect::Closed);
            return effects;
        }
        if presses & PREV != 0 {
            self.turn_page(false);
        }
        if presses & NEXT != 0 {
            self.turn_page(true);
        }
        let count = rows(self.page()).len();
        if presses & UP != 0 {
            self.row = (self.row + count - 1) % count;
        }
        if presses & DOWN != 0 {
            self.row = (self.row + 1) % count;
        }
        let step = i32::from(presses & RIGHT != 0) - i32::from(presses & LEFT != 0);
        if step != 0 {
            match self.row() {
                Row::Tabs => self.turn_page(step > 0),
                Row::Setting(i) => {
                    let last = SETTINGS[i].choices.len() - 1;
                    let to = self.shown(i).saturating_add_signed(step as isize).min(last);
                    self.pending[i] = (to != self.saved[i]).then_some(to);
                }
                Row::Tool(_) => {}
            }
        }
        if presses & OK != 0 {
            let applied: Vec<(usize, usize)> =
                self.pending.iter().enumerate().filter_map(|(i, p)| p.map(|c| (i, c))).collect();
            for &(i, choice) in &applied {
                self.saved[i] = choice;
                self.pending[i] = None;
            }
            if !applied.is_empty() {
                effects.push(Effect::Apply(applied));
            }
            if let Row::Tool(tool) = self.row() {
                effects.push(Effect::Run(tool));
            }
        }
        effects
    }
}

/// The strength in a sharpening value (`0.5`, `nis:0.5`).
fn strength_of(value: &str) -> &str {
    value.split_once(':').map_or(value, |(_, strength)| strength)
}

/// The choice of `setting` whose value is `value` (exactly, or by the
/// setting's own reading of it); `None` when no choice is meant.
pub(crate) fn choice_of(setting: &Setting, value: &str) -> Option<usize> {
    let v = value.trim().to_ascii_lowercase();
    let exact = setting.choices.iter().position(|c| c.value == v);
    let number = |v: &str| v.parse::<f32>().ok().filter(|n| n.is_finite());
    let nearest = |range: std::ops::Range<usize>, n: f32| {
        range.min_by(|&a, &b| {
            let d = |i: usize| (number(strength_of(setting.choices[i].value)).unwrap_or(0.0) - n).abs();
            d(a).total_cmp(&d(b))
        })
    };
    exact.or_else(|| match setting.id {
        // values earlier launchers saved (auto, native, emulated, legacy): every one but off is on
        Id::RayTracing => Some(if v == "off" { 0 } else { 1 }),
        Id::Sharpening => {
            let (kind, amount) = match (v.split_once(':'), number(&v)) {
                (Some((kind, a)), _) => (kind, number(a).unwrap_or(0.5)),
                // (the launcher's own form: a CAS strength)
                (None, Some(n)) if n > 0.0 => ("cas", n),
                (None, _) => (v.as_str(), 0.5),
            };
            match kind {
                "off" | "none" | "0" => Some(0),
                "cas" if amount > 0.0 => nearest(1..4, amount),
                "nis" if amount > 0.0 => nearest(4..7, amount),
                _ => None,
            }
        }
        Id::Aniso => {
            let (n, tiled) = v.split_once(',').map_or((v.as_str(), false), |(n, t)| (n, t.trim() == "tiled"));
            match n.trim().parse::<u32>() {
                Ok(0 | 1) | Err(_) => Some(0),
                Ok(_) if tiled => Some(3),
                Ok(n) => Some(if n < 12 { 1 } else { 2 }),
            }
        }
        Id::LodBias => number(&v).and_then(|n| {
            (0..setting.choices.len()).min_by(|&a, &b| {
                let d = |i: usize| (number(setting.choices[i].value).unwrap_or(0.0) - n).abs();
                d(a).total_cmp(&d(b))
            })
        }),
        Id::Window => Some(usize::from(v == "borderless" || v == "fullscreen")),
        Id::LodScale => match v.as_str() {
            "" | "0" | "off" | "stock" => Some(0),
            "high" => Some(1),
            "med" | "medium" => Some(2),
            "low" => Some(3),
            other => number(other).map(|n| {
                (1..4).min_by(|&a, &b| {
                    let d = |i: usize| (number(setting.choices[i].value).unwrap_or(0.0) - n).abs();
                    d(a).total_cmp(&d(b))
                })
                .unwrap_or(0)
            }),
        },
        Id::LowVram => Some(match v.as_str() {
            "0" | "off" | "no" => 1,
            "1" | "on" | "yes" | "low" => 2,
            "2" | "tight" => 3,
            "3" | "min" | "minimal" => 4,
            _ => 0,
        }),
        Id::MotionBlur => Some(usize::from(v == "0")),
        // (`DILIH_MOUSE_LOOK`: unset, 1 or on is the default; 0 or off no step)
        Id::MouseLook => match v.as_str() {
            "" | "1" | "on" => Some(4),
            other => number(other).filter(|n| *n > 0.0).and_then(|n| nearest(0..setting.choices.len(), n)),
        },
        Id::Overlay | Id::Panel | Id::RayReconstruction | Id::InvertY => Some(usize::from(v == "1" || v == "on")),
        Id::Dlss => (v == "ultraperformance").then_some(4),
        Id::FrameGeneration => None,
        // (the loader's own words for the title's own value)
        Id::Detail(_) => matches!(v.as_str(), "stock" | "default").then_some(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Menu {
        Menu::new(vec![0; SETTINGS.len()], vec![Some(0); SETTINGS.len()])
    }

    #[test]
    fn every_page_but_info_has_rows_and_every_setting_a_page() {
        for page in PAGES {
            let rows = rows(page);
            assert_eq!(rows[0], Row::Tabs);
            assert_eq!(rows.len() > 1, page != Page::Info, "{page:?}");
        }
        let shown: usize = PAGES.iter().map(|p| rows(*p).iter().filter(|r| matches!(r, Row::Setting(_))).count()).sum();
        assert_eq!(shown, SETTINGS.len());
        for s in SETTINGS {
            assert!(s.choices.len() >= 2, "{}", s.label);
            assert_eq!(index(s.id), SETTINGS.iter().position(|o| o.id == s.id).unwrap());
            for (i, c) in s.choices.iter().enumerate() {
                assert_eq!(choice_of(s, c.value), Some(i), "{} {}", s.label, c.value);
                assert!(s.choices[..i].iter().all(|o| o.value != c.value && o.label != c.label), "{}", s.label);
            }
            if let Kept::Switch(name) = s.kept {
                assert!(name.starts_with("DILIH_"));
            }
        }
    }

    #[test]
    fn f1_opens_and_esc_closes_dropping_what_was_not_applied() {
        let mut m = menu();
        assert_eq!(m.press(DOWN), vec![], "closed: only the toggle counts");
        assert_eq!(m.press(TOGGLE), vec![Effect::Opened]);
        assert!(m.open);
        m.press(DOWN);
        m.press(RIGHT);
        assert_eq!(m.pending_count(), 1);
        assert_eq!(m.press(BACK), vec![Effect::Closed]);
        assert_eq!(m.pending_count(), 0);
        assert_eq!(m.saved(0), 0);
        m.press(TOGGLE);
        assert_eq!(m.press(TOGGLE), vec![Effect::Closed]);
    }

    #[test]
    fn the_cursor_moves_round_and_pages_turn() {
        let mut m = menu();
        m.press(TOGGLE);
        assert_eq!((m.page(), m.row()), (Page::Picture, Row::Tabs));
        m.press(UP);
        assert_eq!(m.row(), *rows(Page::Picture).last().unwrap(), "up from the tabs: the last row");
        m.press(DOWN);
        assert_eq!(m.row(), Row::Tabs);
        m.press(RIGHT);
        assert_eq!(m.page(), Page::Performance, "right on the tabs turns the page");
        m.press(LEFT);
        m.press(LEFT);
        assert_eq!(m.page(), Page::Tools, "and round");
        m.press(DOWN);
        assert_eq!(m.row(), Row::Tool(Tool::OpenLogs));
        m.press(NEXT);
        assert_eq!((m.page(), m.row()), (Page::Picture, Row::Tabs), "a page turn goes to its tabs");
        m.press(PREV);
        assert_eq!(m.page(), Page::Tools);
    }

    #[test]
    fn left_and_right_pick_and_enter_applies() {
        let mut m = menu();
        m.press(TOGGLE);
        m.press(DOWN);
        assert_eq!(m.row(), Row::Setting(index(Id::RayTracing)));
        m.press(LEFT);
        assert_eq!(m.pending_count(), 0, "the first choice stays the first");
        m.press(RIGHT);
        m.press(RIGHT);
        let rt = index(Id::RayTracing);
        assert_eq!(m.shown(rt), 1, "the last choice stays the last");
        assert!(m.is_pending(rt));
        m.press(DOWN);
        m.press(RIGHT);
        m.press(LEFT);
        assert_eq!(m.pending_count(), 1, "back to the saved choice: nothing waits");
        assert_eq!(m.press(OK), vec![Effect::Apply(vec![(rt, 1)])]);
        assert_eq!((m.saved(rt), m.pending_count()), (1, 0));
        assert_eq!(m.press(OK), vec![], "nothing more to apply");
    }

    #[test]
    fn enter_on_a_tool_runs_it() {
        let mut m = menu();
        m.press(TOGGLE);
        m.press(PREV);
        m.press(DOWN | DOWN);
        m.press(DOWN);
        m.press(DOWN);
        assert_eq!(m.row(), Row::Tool(Tool::Report));
        assert_eq!(m.press(OK), vec![Effect::Run(Tool::Report)]);
        m.press(RIGHT);
        assert_eq!(m.row(), Row::Tool(Tool::Report), "left and right do nothing on a tool");
    }

    #[test]
    fn saved_values_are_read_back() {
        let s = |id| &SETTINGS[index(id)];
        assert_eq!(choice_of(s(Id::RayTracing), "auto"), Some(1));
        assert_eq!(choice_of(s(Id::RayTracing), "native"), Some(1));
        assert_eq!(choice_of(s(Id::RayTracing), "legacy"), Some(1), "legacy DXR is no choice now: native");
        assert_eq!(choice_of(s(Id::Dlss), "Quality"), Some(2));
        assert_eq!(choice_of(s(Id::FrameGeneration), "2"), None);
        assert_eq!(choice_of(s(Id::Sharpening), "cas:0.6"), Some(2));
        assert_eq!(choice_of(s(Id::Sharpening), "NIS"), Some(5), "no strength: 0.5");
        assert_eq!(choice_of(s(Id::Sharpening), "cas:0.5"), Some(2));
        assert_eq!(choice_of(s(Id::Sharpening), "0.35"), Some(1), "the launcher's form");
        assert_eq!(choice_of(s(Id::Aniso), "16,tiled"), Some(3));
        assert_eq!(choice_of(s(Id::Aniso), "12"), Some(2));
        assert_eq!(choice_of(s(Id::Aniso), "0"), Some(0));
        assert_eq!(choice_of(s(Id::LodBias), "-0.8"), Some(2));
        assert_eq!(choice_of(s(Id::Window), "fullscreen"), Some(1));
        assert_eq!(choice_of(s(Id::Sharpening), "cas:0"), None);
        assert_eq!(choice_of(s(Id::Sharpening), "none"), Some(0));
        assert_eq!(choice_of(s(Id::LodScale), "med"), Some(2));
        assert_eq!(choice_of(s(Id::LodScale), "0.27"), Some(3));
        assert_eq!(choice_of(s(Id::LodScale), "stock"), Some(0));
        assert_eq!(choice_of(s(Id::LowVram), "TIGHT"), Some(3));
        assert_eq!(choice_of(s(Id::LowVram), "min"), Some(4));
        assert_eq!(choice_of(s(Id::LowVram), "whatever"), Some(0));
        assert_eq!(choice_of(s(Id::MotionBlur), "1"), Some(0));
        assert_eq!(choice_of(s(Id::Overlay), "1"), Some(1));
        assert_eq!(choice_of(s(Id::MouseLook), ""), Some(4), "unset: step 5, 0.075");
        assert_eq!(choice_of(s(Id::MouseLook), "on"), Some(4));
        assert_eq!(choice_of(s(Id::MouseLook), "0.12"), Some(6), "a number of its own: the nearest step");
        assert_eq!(choice_of(s(Id::MouseLook), "3"), Some(9));
        assert_eq!(choice_of(s(Id::MouseLook), "0"), None, "off is no step");
        assert_eq!(choice_of(s(Id::InvertY), "1"), Some(1));
    }

    #[test]
    fn mouse_steps_run_from_slow_to_fast_round_the_default() {
        let v: Vec<f32> = MOUSE_STEPS.iter().map(|c| c.value.parse().unwrap()).collect();
        assert_eq!(v.len(), 10);
        assert!(v.windows(2).all(|w| w[0] < w[1]) && v[0] > 0.0, "{v:?}");
        assert_eq!(v[4], 0.075, "step 5 is mouse look's own default");
        assert!(v[0] / v[4] > 0.35 && v[9] / v[4] < 2.7);
    }
}
