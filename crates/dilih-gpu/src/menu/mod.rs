//! The in-game settings menu (F1, or View and Menu held a second on a pad),
//! the frame-rate overlay and the stats panel (F3, [`panel`]).
//!
//! - Input: the input module's poll thread hands every poll's keys and pad
//!   buttons to [`input`]; while the menu is open (and after it closed, until
//!   its keys are let go) the title is given no keys, no pad buttons and a
//!   still mouse. F1 never reaches the title.
//! - Drawing: at the end of each present, after the title's frame is in the
//!   swap chain's buffer, [`present`] blends the menu (and the overlay and
//!   the panel) over it ([`draw`]). With all hidden it costs three atomic
//!   loads.
//! - Settings: every change applied is written to the launcher's
//!   `launcher.ini` ([`ini`]), so the launcher and the next start agree.
//!   Sharpening, the overlay and the mouse change at once ([`live`]); the others are
//!   read once at the start and say "next start" (ray tracing "needs
//!   restart": it changes how the shaders are translated).

mod draw;
mod font;
mod ini;
mod keys;
/// The menu's language (`DILIH_LANG`, else Windows' display language; English fallback).
mod lang;
mod model;
pub(crate) mod panel;
mod tools;
mod view;
mod zip;

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

pub use keys::{PANEL_KEY, Still, TOGGLE_KEY};
use model::{Effect, Id, Kept, Menu, SETTINGS, When, choice_of};

use crate::host::Host;

/// The menu's state between polls.
struct State {
    reader: keys::Reader,
    gate: keys::Gate,
    /// Made when the menu is first opened (it reads `launcher.ini` then).
    menu: Option<Menu>,
    status: String,
    start: Instant,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// The menu is open.
static OPEN: AtomicBool = AtomicBool::new(false);
/// The title's input is held back ([`input`]'s last answer).
static HELD_BACK: AtomicBool = AtomicBool::new(false);
/// The menu's picture is out of date.
static CHANGED: AtomicBool = AtomicBool::new(true);
/// The commit the binary was built from ([`set_build`]).
static BUILD: OnceLock<&'static str> = OnceLock::new();

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the menu which commit the binary was built from (its INFO page).
pub fn set_build(commit: &'static str) {
    let _ = BUILD.set(commit);
}

/// Whether the frame-rate overlay is shown (`DILIH_OVERLAY=1` at the start,
/// then the menu's choice).
fn overlay() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(crate::switch::on("DILIH_OVERLAY")))
}

/// Settings that change while the title runs.
pub mod live {
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

    use crate::nis::Sharpen;

    /// The sharpening the menu chose: 0 none (the switches' own), else the
    /// kind (1 off, 2 CAS, 3 NIS) above a strength's bits.
    static SHARPEN: AtomicU64 = AtomicU64::new(0);

    /// The sharpening the menu chose, if it chose one.
    pub(crate) fn sharpen() -> Option<Sharpen> {
        let v = SHARPEN.load(Relaxed);
        let amount = f32::from_bits(v as u32);
        match v >> 32 {
            1 => Some(Sharpen::Off),
            2 => Some(Sharpen::Cas(amount)),
            3 => Some(Sharpen::Nis(amount)),
            _ => None,
        }
    }

    /// Back to the switches' own choice.
    #[cfg(test)]
    pub(crate) fn forget_sharpen() {
        SHARPEN.store(0, Relaxed);
    }

    /// Takes a `DILIH_SHARPEN` value into use: the one-plane pass
    /// (`crate::sharpen`) and the two-plane compose (`crate::nis`) both ask.
    pub(crate) fn set_sharpen(value: &str) {
        let (kind, amount) = match crate::nis::choose(Some(value), None, None) {
            Sharpen::Off => (1, 0.0f32),
            Sharpen::Cas(v) => (2, v),
            Sharpen::Nis(v) => (3, v),
        };
        SHARPEN.store((kind << 32) | u64::from(amount.to_bits()), Relaxed);
    }

    /// Mouse look's sensitivity the menu chose, as f32 bits; 0: none (the
    /// input module's `DILIH_MOUSE_LOOK`).
    static MOUSE_LOOK: AtomicU32 = AtomicU32::new(0);
    /// Mouse look's inverted y the menu chose: 0 none, 1 off, 2 on.
    static INVERT_Y: AtomicU8 = AtomicU8::new(0);

    /// The mouse look sensitivity the menu chose, if it chose one.
    pub fn mouse_look() -> Option<f32> {
        let bits = MOUSE_LOOK.load(Relaxed);
        (bits != 0).then(|| f32::from_bits(bits))
    }

    /// Whether the menu chose mouse look's y inverted, if it chose.
    pub fn invert_y() -> Option<bool> {
        match INVERT_Y.load(Relaxed) {
            0 => None,
            v => Some(v == 2),
        }
    }

    /// Takes a sensitivity step's value into use (a value that is no
    /// positive number is ignored: mouse look stays on).
    pub(crate) fn set_mouse_look(value: &str) {
        if let Some(v) = value.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0) {
            MOUSE_LOOK.store(v.to_bits(), Relaxed);
        }
    }

    pub(crate) fn set_invert_y(on: bool) {
        INVERT_Y.store(if on { 2 } else { 1 }, Relaxed);
    }
}

/// The poll of the title's input: `keys` are the virtual keys held (our
/// window in front), `pad` the host pads' buttons together (the input
/// module's gamepad bits). Whether the title must see none of it.
pub fn input(keys: &[u8], pad: u32) -> bool {
    let mut guard = state();
    let state = guard.get_or_insert_with(|| State {
        reader: keys::Reader::default(),
        gate: keys::Gate::default(),
        menu: None,
        status: String::new(),
        start: Instant::now(),
    });
    let now = state.start.elapsed().as_millis() as u64;
    let presses = state.reader.step(keys, pad, now);
    if presses & keys::PANEL != 0 {
        let on = !panel::shown().fetch_xor(true, Relaxed);
        tracing::info!("stats panel {} (F3)", if on { "shown" } else { "hidden" });
        if let Some(menu) = state.menu.as_mut() {
            sync_panel(menu);
        }
        CHANGED.store(true, Relaxed);
    }
    let presses = presses & !keys::PANEL;
    let was_open = state.menu.as_ref().is_some_and(|m| m.open);
    if presses & keys::TOGGLE != 0 || (was_open && presses != 0) {
        let menu = state.menu.get_or_insert_with(first_menu);
        for effect in menu.press(presses) {
            match effect {
                Effect::Opened => {
                    sync_panel(menu);
                    tracing::info!("settings menu opened");
                }
                Effect::Closed => tracing::info!("settings menu closed"),
                Effect::Apply(changes) => {
                    let (status, lowered) = apply(&changes);
                    state.status = status;
                    if lowered {
                        menu.set_saved(model::index(Id::Dlss), "balanced");
                    }
                }
                Effect::Run(tool) => state.status = tools::run(tool),
            }
        }
        OPEN.store(menu.open, Relaxed);
        CHANGED.store(true, Relaxed);
    }
    let open = state.menu.as_ref().is_some_and(|m| m.open);
    let swallow = state.gate.swallow(open, keys::any_held(keys, pad), now);
    HELD_BACK.store(swallow, Relaxed);
    swallow
}

/// The menu's STATS PANEL line follows the panel's state (F3 changes it
/// without the menu).
fn sync_panel(menu: &mut Menu) {
    menu.set_saved(model::index(Id::Panel), if panel::shown().load(Relaxed) { "1" } else { "" });
}

/// Whether the title's input is held back now: mouse look lets the cursor
/// go meanwhile, and does not take the menu's Esc for the pause menu's.
pub fn holds_input() -> bool {
    HELD_BACK.load(Relaxed)
}

/// Says `text` on the menu's status line (a tool that finished).
fn set_status(text: String) {
    if let Some(state) = state().as_mut() {
        state.status = text;
    }
    CHANGED.store(true, Relaxed);
}

/// The `DILIH_SHARPEN` value of a sharpening choice's: the launcher keeps a
/// CAS strength as a number alone.
fn sharpen_switch(value: &str) -> String {
    if value.parse::<f32>().is_ok() { format!("cas:{value}") } else { value.to_owned() }
}

/// A `DILIH_SHARPEN` value for what three switch values ask.
fn sharpen_value(sharpen: Option<&str>, strength: Option<&str>, cas: Option<&str>) -> String {
    match crate::nis::choose(sharpen, strength, cas) {
        crate::nis::Sharpen::Off => "off".to_owned(),
        crate::nis::Sharpen::Cas(v) => format!("cas:{v}"),
        crate::nis::Sharpen::Nis(v) => format!("nis:{v}"),
    }
}

/// The ray tracing this run uses: a `raytracing` value of the launcher, or
/// `None` for the title's own ray casting (no such choice).
fn running_ray_tracing() -> Option<&'static str> {
    if crate::hwrt::rt_native_switch() {
        Some("on")
    } else if crate::switch::on("DILIH_BVH_BUILDER") {
        None
    } else {
        Some("off")
    }
}

/// The value of `setting` this run started with, as its choices name it.
fn running_value(setting: &model::Setting) -> Option<String> {
    let var = |name: &str| std::env::var(name).ok();
    let on = crate::switch::on;
    Some(match setting.id {
        Id::RayTracing => running_ray_tracing()?.to_owned(),
        Id::Dlss if on("DILIH_DLSS") => var("DILIH_DLSS_MODE").unwrap_or_else(|| "quality".to_owned()),
        Id::Dlss => "off".to_owned(),
        Id::RayReconstruction => (if on("DILIH_DLSS") && on("DILIH_DLSS_RR") { "on" } else { "off" }).to_owned(),
        Id::FrameGeneration if on("DILIH_FRAMEGEN") => var("DILIH_FRAMEGEN_FRAMES").filter(|f| f == "3" || f == "4").unwrap_or_else(|| "1".to_owned()),
        Id::FrameGeneration if on("DILIH_FSR_FRAMEGEN") => "fsr".to_owned(),
        Id::FrameGeneration => "0".to_owned(),
        // (`DILIH_CAS` alone, which the start script always sets, acts on the Series S profile's two planes only.)
        Id::Sharpening => {
            let two_planes = crate::console::current() == crate::console::Console::SeriesS;
            let cas = var("DILIH_CAS").filter(|_| two_planes);
            sharpen_value(var("DILIH_SHARPEN").as_deref(), var("DILIH_SHARPEN_STRENGTH").as_deref(), cas.as_deref())
        }
        Id::Aniso => var("DILIH_ANISO").unwrap_or_else(|| "title".to_owned()),
        Id::LodBias => var("DILIH_LOD_BIAS").unwrap_or_else(|| "0".to_owned()),
        Id::Window => var("DILIH_DISPLAY").unwrap_or_else(|| "window".to_owned()),
        Id::Overlay => (if on("DILIH_OVERLAY") { "on" } else { "off" }).to_owned(),
        Id::Panel => (if on("DILIH_PANEL") { "1" } else { "" }).to_owned(),
        Id::MouseLook => var("DILIH_MOUSE_LOOK").unwrap_or_default(),
        Id::InvertY => (if var("DILIH_MOUSE_INVERT_Y").is_some_and(|v| v.trim() == "1") { "on" } else { "off" }).to_owned(),
        Id::LodScale | Id::LowVram | Id::MotionBlur | Id::Detail(_) => match setting.kept {
            Kept::Switch(name) => var(name).unwrap_or_default(),
            Kept::Key(_) => return None,
        },
    })
}

/// The value of `setting` the launcher keeps, if it keeps one: a further
/// switch line for it wins over the launcher's own key, as at the start.
/// No `screen` key is the launcher's default, fullscreen borderless.
fn saved_value(setting: &model::Setting, ini: &ini::Ini) -> Option<String> {
    match setting.kept {
        Kept::Key(key) => setting
            .clears
            .first()
            .and_then(|name| ini.switch(name))
            .or_else(|| ini.get(key).map(str::to_owned))
            .or_else(|| (setting.id == Id::Window).then(|| "borderless".to_owned())),
        Kept::Switch(name) => ini.switch(name),
    }
}

/// The menu as it first opens: each setting's choice saved in
/// `launcher.ini`, else the one this run uses; for a live setting the one
/// this run uses (the start script does not read `launcher.ini`, so the two
/// can differ, and a change must start from what is on the screen).
fn first_menu() -> Menu {
    let ini = ini::path().and_then(|p| ini::load(&p).ok()).unwrap_or_default();
    let running: Vec<Option<usize>> =
        SETTINGS.iter().map(|s| running_value(s).and_then(|v| choice_of(s, &v))).collect();
    let saved = SETTINGS
        .iter()
        .zip(&running)
        .map(|(s, now)| {
            let saved = saved_value(s, &ini).and_then(|v| choice_of(s, &v));
            if s.when == When::Live { now.or(saved) } else { saved.or(*now) }.unwrap_or(0)
        })
        .collect();
    Menu::new(saved, running)
}

/// Takes the live ones of `changes` into use and saves all of them; what
/// the status line says, and whether DLSS was lowered ([`write`]).
fn apply(changes: &[(usize, usize)]) -> (String, bool) {
    let (mut now, mut later) = (Vec::new(), Vec::new());
    for &(i, choice) in changes {
        let s = &SETTINGS[i];
        let value = s.choices[choice].value;
        match s.id {
            Id::Overlay => overlay().store(value == "on", Relaxed),
            Id::Panel => panel::shown().store(value == "1", Relaxed),
            Id::Sharpening => live::set_sharpen(&sharpen_switch(value)),
            Id::MouseLook => live::set_mouse_look(value),
            Id::InvertY => live::set_invert_y(value == "on"),
            _ => {}
        }
        tracing::info!(setting = s.label, value, when = s.when.tag(), "settings menu: changed");
        if s.when == When::Live { now.push(s.label) } else { later.push(s.label) }
    }
    let said = |what: &str, names: &[&str]| if names.is_empty() { String::new() } else { format!(" {what}: {}.", names.join(", ")) };
    match save(changes) {
        Ok(lowered) => {
            let dlss = if lowered { " DLSS SET TO BALANCED." } else { "" };
            (format!("SAVED.{dlss}{}{}", said("NOW", &now), said("NEXT START", &later)), lowered)
        }
        Err(e) => {
            tracing::warn!(error = %e, "settings menu: launcher.ini not written");
            (format!("NOT SAVED TO LAUNCHER.INI ({e}).{}", said("NOW", &now)), false)
        }
    }
}

/// Writes `changes` into `launcher.ini`; whether DLSS was lowered.
fn save(changes: &[(usize, usize)]) -> std::io::Result<bool> {
    let path = ini::path().ok_or_else(|| std::io::Error::other("LOCALAPPDATA not set"))?;
    let mut ini = ini::load(&path)?;
    let lowered = write(&mut ini, changes);
    ini::save(&path, &ini)?;
    Ok(lowered)
}

/// Puts `changes` into `ini`. FSR 3 frame generation or Lossless Scaling
/// with DLSS Quality or DLAA froze a whole PC, with Balanced it did not: the
/// launcher then sets DLSS to Balanced, and so does this (true: it did).
fn write(ini: &mut ini::Ini, changes: &[(usize, usize)]) -> bool {
    for &(i, choice) in changes {
        let s = &SETTINGS[i];
        let value = s.choices[choice].value;
        for other in s.clears {
            ini.set_switch(other, None);
        }
        match s.kept {
            // The launcher's Sharpening list has CAS strengths only: NIS is a further switch. Off must
            // also turn off `DILIH_CAS`, which the start script sets for the Series S profile.
            Kept::Key(key) if s.id == Id::Sharpening && value.starts_with("nis") => {
                ini.set(key, "off");
                ini.set_switch("DILIH_SHARPEN", Some(value));
            }
            Kept::Key(key) => {
                ini.set(key, value);
                if s.id == Id::Sharpening && value == "off" {
                    ini.set_switch("DILIH_CAS", Some("0"));
                }
            }
            Kept::Switch(name) => ini.set_switch(name, (!value.is_empty()).then_some(value)),
        }
    }
    let touched = changes.iter().any(|&(i, _)| matches!(SETTINGS[i].id, Id::Dlss | Id::FrameGeneration));
    let lower = touched
        && matches!(ini.get("framegen"), Some("fsr" | "lossless"))
        && matches!(ini.get("dlss"), Some("quality" | "dlaa"));
    if lower {
        ini.set("dlss", "balanced");
    }
    lower
}

/// The INFO page: this build, the card and its memory, the PC's memory,
/// the switches this run uses.
fn info(host: &Host, menu: &Menu) -> Vec<(String, String)> {
    const GB: f64 = (1u64 << 30) as f64;
    let gb = |b: u64| b as f64 / GB;
    let mut out = vec![(
        "DILIH".to_owned(),
        format!("{} (COMMIT {})", env!("CARGO_PKG_VERSION"), BUILD.get().copied().unwrap_or("UNKNOWN")),
    )];
    if let Some(card) = host.card() {
        out.push(("GPU".to_owned(), format!("{} (DRIVER {})", card.name, crate::host::driver_text(card.driver))));
    }
    if let Some([budget, used, _, shared]) = host.video_memory() {
        let pct = (used * 100).checked_div(budget).unwrap_or(0);
        out.push(("VRAM".to_owned(), format!("{:.1} OF {:.1} GB BUDGET ({pct}%), SHARED {:.1} GB", gb(used), gb(budget), gb(shared))));
    }
    if let Some([all, blas, blas_budget, _]) = crate::hwrt::memory_figures() {
        out.push(("RT STRUCTURES".to_owned(), format!("{} MB (BLAS {} OF {} MB)", all >> 20, blas >> 20, blas_budget >> 20)));
    }
    let profile = crate::lowvram::profile();
    out.push(("LOW-VRAM".to_owned(), format!("{:?} TIER ({:?})", profile.caps.tier, profile.mode)));
    // (`crate::meshfall`, `crate::hostcaps`) How the title's mesh draws are drawn.
    let mesh = if crate::meshfall::active() {
        "MESH FALLBACK (COMPUTE, THEN A DRAW)"
    } else if host.mesh_shaders() {
        "MESH SHADERS"
    } else {
        "DROPPED (NO MESH SHADERS, FALLBACK OFF)"
    };
    out.push(("MESH DRAWS".to_owned(), mesh.to_owned()));
    if crate::hostcaps::pretend_pascal() {
        out.push(("PRETEND GPU".to_owned(), "GTX 1080 TI (DILIH_PRETEND_GPU=PASCAL)".to_owned()));
    }
    let (working, private) = crate::memline::process_memory();
    out.push(("RAM COMMIT".to_owned(), format!("{:.1} GB ({:.1} GB IN MEMORY)", gb(private), gb(working))));
    let running: Vec<String> = SETTINGS
        .iter()
        .enumerate()
        // (detail rows only where this run does not use the title's own)
        .filter(|&(i, s)| {
            s.page != model::Page::Controls
                && !matches!(s.id, Id::Overlay | Id::Panel)
                && !(matches!(s.id, Id::Detail(_)) && menu.running(i) == Some(0))
        })
        .map(|(i, s)| {
            let label = match (s.id, menu.running(i)) {
                (Id::RayTracing, None) => "RAYCAST (EMULATION)",
                (_, Some(c)) => s.choices[c].label,
                (_, None) => "?",
            };
            format!("{} {label}", s.label)
        })
        .collect();
    out.push(("THIS RUN".to_owned(), running.join(", ")));
    let switches = std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("DILIH_")).count();
    out.push(("SWITCHES".to_owned(), format!("{switches} DILIH_ SWITCHES SET (ALL IN THE REPORT BUNDLE)")));
    out.into_iter().map(|(k, v)| (k, v.to_ascii_uppercase())).collect()
}

/// What this run uses, per setting, in words: where it is no choice or
/// differs from the one saved (shown with the setting's help).
fn running_words(menu: &Menu) -> Vec<Option<String>> {
    SETTINGS
        .iter()
        .enumerate()
        .map(|(i, s)| match menu.running(i) {
            _ if s.when == When::Live => None,
            None if s.id == Id::RayTracing => Some("RAYCAST (EMULATION)".to_owned()),
            Some(c) if c != menu.saved(i) => Some(s.choices[c].label.to_owned()),
            _ => None,
        })
        .collect()
}

/// Frames counted for the overlay.
struct Frames {
    since: Instant,
    frames: u32,
    prepare_us: u64,
    wait_us: u64,
}

impl Frames {
    fn new() -> Frames {
        use crate::framelog::{T, total};
        Frames { since: Instant::now(), frames: 0, prepare_us: total(T::PrepareUs), wait_us: total(T::CardWaitUs) }
    }

    /// Counts a frame; every half second the overlay's numbers.
    fn frame(&mut self) -> Option<Vec<font::Line>> {
        use crate::framelog::{T, total};
        self.frames += 1;
        let elapsed = self.since.elapsed();
        if elapsed < Duration::from_millis(500) {
            return None;
        }
        let (prepare, wait) = (total(T::PrepareUs), total(T::CardWaitUs));
        let n = f64::from(self.frames);
        let ms = elapsed.as_secs_f64() * 1e3 / n;
        let per = |now: u64, then: u64| now.saturating_sub(then) as f64 / 1e3 / n;
        let lines = view::overlay_lines(1e3 / ms, ms, per(prepare, self.prepare_us), per(wait, self.wait_us));
        *self = Frames { since: Instant::now(), frames: 0, prepare_us: prepare, wait_us: wait };
        Some(lines)
    }
}

/// The presenting side: the GPU work and what was last drawn.
struct Shown {
    painter: draw::Painter,
    frames: Option<Frames>,
    menu_painted: Option<Instant>,
    /// When the panel was painted, and [`panel::notes`] then.
    panel_painted: Option<(Instant, u64)>,
}

static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

/// The panel's picture is painted again at most this often.
const PANEL_EVERY: Duration = Duration::from_millis(500);

/// Blends the menu, the overlay and the panel, when shown, over `back`, a
/// buffer of the swap chain of that size and format in the state to be
/// copied into, at the end of `list`; leaves it in that state.
pub(crate) fn present(host: &Host, list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, size: (u32, u32), format: DXGI_FORMAT) {
    let open = OPEN.load(Relaxed);
    let overlay_on = overlay().load(Relaxed);
    let panel_on = panel::shown().load(Relaxed);
    if !open && !overlay_on && !panel_on {
        return;
    }
    let mut guard = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let shown = guard.get_or_insert_with(|| Shown {
        painter: draw::Painter::default(),
        frames: None,
        menu_painted: None,
        panel_painted: None,
    });
    if overlay_on {
        let frames = shown.frames.get_or_insert_with(Frames::new);
        if let Some(lines) = frames.frame() {
            shown.painter.overlay(host, &font::paint(&lines, view::OVERLAY_COLUMNS as u32, None));
        }
    } else {
        shown.frames = None;
    }
    if panel_on {
        let notes = panel::notes();
        let due = shown.panel_painted.is_none_or(|(at, seen)| at.elapsed() >= PANEL_EVERY && seen != notes);
        if due {
            let lines = panel::lines_now(&panel::Machine::now(host));
            shown.painter.panel(host, &font::paint(&lines, panel::COLUMNS as u32, None));
            shown.panel_painted = Some((Instant::now(), notes));
        }
    } else {
        shown.panel_painted = None;
    }
    if open {
        // The INFO page's numbers change: painted again every second.
        let stale = shown.menu_painted.is_none_or(|at| at.elapsed() > Duration::from_secs(1));
        if CHANGED.swap(false, Relaxed) || stale {
            let taken = state().as_ref().and_then(|s| s.menu.clone().map(|m| (m, s.status.clone())));
            if let Some((menu, status)) = taken {
                let extra = view::Extra {
                    info: if menu.page() == model::Page::Info { info(host, &menu) } else { Vec::new() },
                    status,
                    running: running_words(&menu),
                };
                let lines = view::menu_lines(&menu, &extra);
                shown.painter.menu(host, &font::paint(&lines, view::COLUMNS as u32, Some(font::EDGE)));
                shown.menu_painted = Some(Instant::now());
            }
        }
    } else {
        shown.menu_painted = None;
    }
    shown.painter.draw(host, list, back, size, format, draw::Layers { menu: open, overlay: overlay_on, panel: panel_on });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The change of `id` to the choice whose value is `value`.
    fn change(id: Id, value: &str) -> (usize, usize) {
        let i = model::index(id);
        (i, SETTINGS[i].choices.iter().position(|c| c.value == value).unwrap())
    }

    #[test]
    fn changes_are_kept_where_the_launcher_reads_them() {
        let mut ini = ini::Ini::parse("dlss=balanced\nextra=AMBIENT=0.6\\nDILIH_ANISO=8\\nDILIH_CAS=0.5\\nDILIH_LOW_VRAM=1\nresolution=1440\n");
        let changes = [
            change(Id::RayTracing, "on"),
            change(Id::Sharpening, "nis:0.8"),
            change(Id::Aniso, "16t"),
            change(Id::LodBias, "-0.5"),
            change(Id::Window, "borderless"),
            change(Id::Overlay, "on"),
            change(Id::LowVram, ""),
            change(Id::MotionBlur, "0"),
            change(Id::MouseLook, "0.13"),
            change(Id::InvertY, "on"),
        ];
        assert!(!write(&mut ini, &changes));
        assert_eq!(ini.get("raytracing"), Some("on"));
        assert_eq!(ini.get("overlay"), Some("on"));
        assert_eq!((ini.get("mouse_sens"), ini.get("mouse_invert")), (Some("0.13"), Some("on")));
        assert_eq!(ini.get("resolution"), Some("1440"), "the rest stays");
        assert_eq!(ini.get("extra"), Some("AMBIENT=0.6\nDILIH_SHARPEN=nis:0.8\nDILIH_MOTION_BLUR=0"));
        assert_eq!(["sharpen", "aniso", "lodbias", "screen"].map(|k| ini.get(k).unwrap()), ["off", "16t", "-0.5", "borderless"]);
        // and are read back as the same choices
        for (i, choice) in changes {
            let s = &SETTINGS[i];
            assert_eq!(saved_value(s, &ini).and_then(|v| choice_of(s, &v)).unwrap_or(0), choice, "{}", s.label);
        }
    }

    #[test]
    fn mouse_sensitivity_round_trips_and_takes_over_a_further_switch() {
        let mut ini = ini::Ini::parse("extra=DILIH_MOUSE_LOOK=0.3\\nDILIH_MOUSE_INVERT_Y=1\n");
        let sens = &SETTINGS[model::index(Id::MouseLook)];
        assert_eq!(saved_value(sens, &ini).and_then(|v| choice_of(sens, &v)), Some(9), "a further switch line is read first");
        for (step, choice) in sens.choices.iter().enumerate() {
            write(&mut ini, &[(model::index(Id::MouseLook), step)]);
            assert_eq!(ini.get("mouse_sens"), Some(choice.value));
            assert_eq!(saved_value(sens, &ini).and_then(|v| choice_of(sens, &v)), Some(step));
        }
        assert_eq!(ini.get("extra"), Some("DILIH_MOUSE_INVERT_Y=1"), "the line that would override it is gone");
        write(&mut ini, &[change(Id::InvertY, "off")]);
        assert_eq!((ini.get("mouse_invert"), ini.get("extra")), (Some("off"), Some("")));
        assert_eq!(saved_value(sens, &ini::Ini::parse("")), None, "nothing saved: the run's own (0.075 unset)");
    }

    #[test]
    fn mouse_changes_are_live_and_never_turn_mouse_look_off() {
        live::set_mouse_look("0.13");
        assert_eq!(live::mouse_look(), Some(0.13));
        live::set_mouse_look("0");
        assert_eq!(live::mouse_look(), Some(0.13), "0 would be off: ignored");
        live::set_invert_y(true);
        assert_eq!(live::invert_y(), Some(true));
        live::set_invert_y(false);
        assert_eq!(live::invert_y(), Some(false));
    }

    #[test]
    fn the_window_is_fullscreen_borderless_unless_a_caption_was_chosen() {
        let window = &SETTINGS[model::index(Id::Window)];
        let read = |text: &str| saved_value(window, &ini::Ini::parse(text)).and_then(|v| choice_of(window, &v));
        assert_eq!(read(""), Some(1), "nothing saved: the launcher's default");
        assert_eq!(window.choices[1].value, "borderless");
        assert_eq!(read("screen=window\n"), Some(0), "a caption chosen stays");
        assert_eq!(read("screen=borderless\n"), Some(1));
    }

    #[test]
    fn sharpening_is_kept_in_the_launchers_list() {
        let mut ini = ini::Ini::parse("extra=DILIH_SHARPEN=nis:0.8\n");
        write(&mut ini, &[change(Id::Sharpening, "0.5")]);
        assert_eq!((ini.get("sharpen"), ini.get("extra")), (Some("0.5"), Some("")), "no line left to override it");
        write(&mut ini, &[change(Id::Sharpening, "off")]);
        assert_eq!((ini.get("sharpen"), ini.get("extra")), (Some("off"), Some("DILIH_CAS=0")));
        assert_eq!(["off", "0.5", "nis:0.8"].map(sharpen_switch), ["off", "cas:0.5", "nis:0.8"]);
    }

    #[test]
    fn dlss_is_lowered_beside_the_frame_generation_that_froze_a_pc() {
        let mut ini = ini::Ini::parse("dlss=quality\n");
        assert!(!write(&mut ini, &[change(Id::FrameGeneration, "1")]));
        assert_eq!(ini.get("dlss"), Some("quality"));
        assert!(write(&mut ini, &[change(Id::FrameGeneration, "fsr")]));
        assert_eq!(ini.get("dlss"), Some("balanced"));
        assert!(write(&mut ini, &[change(Id::Dlss, "dlaa")]));
        assert_eq!(ini.get("dlss"), Some("balanced"));
        assert!(!write(&mut ini, &[change(Id::Dlss, "performance")]));
    }
}
