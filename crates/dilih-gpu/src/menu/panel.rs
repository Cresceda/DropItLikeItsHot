//! The stats on the screen (F3 steps through hidden, compact and full; STATS
//! ON SCREEN on the F1 menu's SMOOTHNESS page; `DILIH_PANEL=1` starts with the
//! full view, `DILIH_OVERLAY=1` with the compact one), in every build: the
//! run's numbers in the top left corner of the picture, so that a screenshot
//! carries them. Compact ([`compact`]) is four lines for the player: frames
//! and frame time, the stutter figures, what limits the frame rate, and what
//! is on (or, while there is one, the problem). Full ([`lines`]) is every
//! figure, in groups.
//!
//! Colours: white a figure, grey what is off or idle, blue a heading, and
//! [`PROBLEM`] only what is wrong (with the word that says what): a screen
//! without it has nothing wrong.
//!
//! It computes nothing of its own. The lines the log writes anyway note
//! their figures here as they make them ([`note_second`] from the frame-rate
//! line and the card's clock once a second, [`note_framegen`] from
//! Streamline's line, [`note_smoothness`] and [`note_cpu`] every five
//! seconds, [`note_governor`] from the governor's once-a-second look); the
//! picture is painted again from them at most twice a second, with
//! the PC's free RAM, our commit and the card's memory read then. Hidden, it
//! costs those notes (a lock a second each) and the menu's atomic loads at a
//! present; nothing a frame.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use super::font::{ACCENT, AMBER, DIM, Line, PROBLEM, Rgba, WHITE, fit};

/// The characters a line of both views, and the lines of the full one and the compact one.
pub(crate) const COLUMNS: usize = 40;
pub(crate) const LINES: usize = 21;
pub(crate) const COMPACT_LINES: usize = 4;
/// The right-hand column.
const AT: usize = 21;
/// The compact view's figures' column, after a line's name.
const NAMED: usize = 9;
const GB: f64 = (1u64 << 30) as f64;

/// The views F3 steps through.
pub(crate) const HIDDEN: u8 = 0;
pub(crate) const COMPACT: u8 = 1;
pub(crate) const FULL: u8 = 2;

/// The view shown (`DILIH_PANEL=1`: the full one from the start, `DILIH_OVERLAY=1`: the compact
/// one; then F3 and the menu).
pub(crate) fn view() -> &'static AtomicU8 {
    static VIEW: OnceLock<AtomicU8> = OnceLock::new();
    VIEW.get_or_init(|| AtomicU8::new(first_view(crate::switch::on("DILIH_PANEL"), crate::switch::on("DILIH_OVERLAY"))))
}

fn first_view(panel: bool, overlay: bool) -> u8 {
    if panel {
        FULL
    } else if overlay {
        COMPACT
    } else {
        HIDDEN
    }
}

/// F3: hidden, compact, full, hidden.
pub(crate) fn next_view(view: u8) -> u8 {
    (view + 1) % 3
}

/// Of the frame-rate line's second (`crate::host`'s meter): per frame,
/// unless said otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Second {
    pub(crate) fps: f64,
    pub(crate) ms: f64,
    /// Preparing submissions, and waiting for the GPU (ms).
    pub(crate) prepare_ms: f64,
    pub(crate) gpu_wait_ms: f64,
    /// Copies of title memory for submissions (ms, MB).
    pub(crate) copy_ms: f64,
    pub(crate) copy_mb: f64,
    pub(crate) draws: f64,
    pub(crate) dropped: f64,
    /// The card's clock: the share of the frame it had work of ours (%).
    pub(crate) card_busy: f64,
}

/// Frame generation, as Streamline's line saw it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Framegen {
    #[default]
    Off,
    /// Asked for, no present counted yet.
    Waiting,
    /// DLSS: frames shown a present.
    Dlss(f64),
    /// FSR 3: the share of presents with it on (it shows two for those).
    Fsr(f64),
}

impl Framegen {
    /// DLSS's presents with it `on` and `off`, and the frames it said it showed for the first.
    pub(crate) fn dlss(on: u64, off: u64, shown: u64) -> Framegen {
        match on + off {
            0 => Framegen::Waiting,
            all => Framegen::Dlss((shown + off) as f64 / all as f64),
        }
    }

    /// FSR 3's presents with it `on` and `off`.
    pub(crate) fn fsr(on: u64, off: u64) -> Framegen {
        match on + off {
            0 => Framegen::Waiting,
            all => Framegen::Fsr(on as f64 / all as f64),
        }
    }
}

/// What the lines noted.
#[derive(Clone, Copy, Debug, Default)]
struct Figures {
    second: Option<Second>,
    /// The submitting thread's share of the wall clock at work (%), and
    /// what it had worked so far at the last note (us) and when.
    submit_busy: Option<f64>,
    worked: Option<(u64, Instant)>,
    framegen: Framegen,
    /// The smoothness line's 99th percentile and worst frame (ms) and 1 % low (fps).
    smooth: Option<[f64; 3]>,
    /// Processor time a frame (ms): the title's threads, ours.
    cpu: Option<[f64; 2]>,
    /// The governor's line (bytes), and whether it releases.
    governor: Option<(u64, bool)>,
}

static FIGURES: Mutex<Figures> = Mutex::new(Figures {
    second: None,
    submit_busy: None,
    worked: None,
    framegen: Framegen::Off,
    smooth: None,
    cpu: None,
    governor: None,
});
/// Bumped by every note: the picture is out of date.
static NOTES: AtomicU64 = AtomicU64::new(0);

fn figures() -> MutexGuard<'static, Figures> {
    FIGURES.lock().unwrap_or_else(|e| e.into_inner())
}

fn noted(f: impl FnOnce(&mut Figures)) {
    f(&mut figures());
    NOTES.fetch_add(1, Relaxed);
}

/// The notes so far (a picture painted after this many is up to date).
pub(super) fn notes() -> u64 {
    NOTES.load(Relaxed)
}

/// The frame-rate line's second (once a second), with the microseconds the
/// submitting thread has worked so far.
pub(crate) fn note_second(second: Second, worked_us: u64) {
    let now = Instant::now();
    noted(|f| {
        if let Some((before, at)) = f.worked.replace((worked_us, now)) {
            let wall_us = now.saturating_duration_since(at).as_secs_f64() * 1e6;
            if wall_us > 0.0 {
                f.submit_busy = Some((worked_us.saturating_sub(before) as f64 / wall_us * 100.0).clamp(0.0, 100.0));
            }
        }
        f.second = Some(second);
    });
}

/// Streamline's line: frame generation as it ran since the last one.
pub(crate) fn note_framegen(framegen: Framegen) {
    noted(|f| f.framegen = framegen);
}

/// The smoothness line (every 5 s): its 99th percentile and worst frame
/// (ms), and the 1 % low (fps).
pub(crate) fn note_smoothness(p99_ms: f64, worst_ms: f64, low1_fps: f64) {
    noted(|f| f.smooth = Some([p99_ms, worst_ms, low1_fps]));
}

/// The thread line (`DILIH_THREAD_CPU`, every 5 s): ms of processor time a
/// frame, the title's threads and ours.
pub(crate) fn note_cpu(title_ms: f64, ours_ms: f64) {
    noted(|f| f.cpu = Some([title_ms, ours_ms]));
}

/// The card-memory governor (once a second): its line and whether it
/// releases.
pub(crate) fn note_governor(line: u64, releasing: bool) {
    noted(|f| f.governor = Some((line, releasing)));
}

/// What the panel reads of the PC when it is painted.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Machine {
    pub(super) ram_free: Option<u64>,
    /// The process's commit (bytes).
    pub(super) commit: u64,
    /// The card's memory in use and its budget (bytes).
    pub(super) vram: Option<[u64; 2]>,
    /// The PC's memory shared with the card: in use and Windows' budget for it (bytes).
    pub(super) shared: Option<[u64; 2]>,
    /// What Windows can still commit (RAM and page file, bytes).
    pub(super) commit_left: Option<u64>,
    /// Host pipelines queued and not made yet.
    pub(super) making: u64,
    /// Desktop memory under the speed its sticks are made for: (running, made for) in MT/s
    /// (`crate::ramspeed`).
    pub(super) ram_slow: Option<(u32, u32)>,
    pub(super) on: On,
}

/// What this run has on, as it runs (not as it was asked for).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct On {
    /// Ray tracing: `Some(true)` native DXR, `Some(false)` the title's own ray casting, `None` off.
    pub(super) rt: Option<bool>,
    /// DLSS's mode where DLSS upscales, and whether Ray Reconstruction is loaded with it.
    pub(super) dlss: Option<(&'static str, bool)>,
    /// The output's lines (the swap chain's).
    pub(super) height: u32,
    pub(super) series_s: bool,
}

impl On {
    fn now(height: u32) -> On {
        let rt = if crate::hwrt::active() {
            Some(true)
        } else if crate::switch::on("DILIH_BVH_BUILDER") {
            Some(false)
        } else {
            None
        };
        On {
            rt,
            dlss: crate::streamline::upscaling_as().map(|(mode, rr)| (mode.name(), rr)),
            height,
            series_s: crate::console::current() == crate::console::Console::SeriesS,
        }
    }

    fn words(&self) -> String {
        let rt = match self.rt {
            Some(true) => "RT DXR",
            Some(false) => "RT RAYCAST",
            None => "RT OFF",
        };
        let dlss = match self.dlss {
            Some((mode, true)) => format!("DLSS {mode}+RR"),
            Some((mode, false)) => format!("DLSS {mode}"),
            None => "DLSS OFF".to_owned(),
        };
        format!("{rt}  {dlss}  {}P", self.height).to_ascii_uppercase()
    }

    fn console(&self) -> &'static str {
        if self.series_s { "SERIES S" } else { "SERIES X" }
    }
}

impl Machine {
    /// `height`: the output's lines.
    pub(super) fn now(host: &crate::host::Host, height: u32) -> Machine {
        Machine {
            on: On::now(height),
            ram_free: crate::host::available_physical_ram(),
            commit: crate::memline::process_memory().1,
            vram: host.video_memory().map(|[budget, used, ..]| [used, budget]),
            shared: host.video_memory_groups().map(|[_, [budget, used, ..]]| [used, budget]),
            commit_left: Some(crate::residency::commit_left_now()).filter(|&left| left > 0),
            making: crate::pipeline::making(),
            ram_slow: crate::ramspeed::below_rating(),
        }
    }
}

/// (From Darner's F2 advisor, ddab7ca and 9b562ed.) Under this much left to commit, Windows is
/// near the point where an allocation fails ("Failed to allocate").
const COMMIT_LEFT_LOW: u64 = 2 << 30;
/// At this share of its budget the memory shared with the card is nearly full: on a 16 GB PC
/// Windows gives it about 8 GB, and Darner's buffers there failed from 7.4 GB on.
const SHARED_FULL: f64 = 0.9;

/// What limits the frame rate now, and by how much (Darner's advisor): host pipelines still
/// being made, the card (busy most of the frame, or waited on while busy half of it or more:
/// waits on an idle card are copies back, not a busy card), else the processor. One of them
/// always does: a figure, never a problem.
fn limit(s: Option<Second>, making: u64) -> (String, String) {
    if making > 0 {
        return ("SHADERS BEING MADE".to_owned(), format!("{making} TO GO"));
    }
    let Some(s) = s.filter(|s| s.ms > 0.0) else {
        return ("-".to_owned(), String::new());
    };
    let gpu_ms = s.ms * (s.card_busy / 100.0).clamp(0.0, 1.0);
    let card = gpu_ms >= s.ms * 0.85 || (s.gpu_wait_ms >= s.ms * 0.25 && gpu_ms >= s.ms * 0.5);
    if card {
        ("THE CARD".to_owned(), format!("BUSY {gpu_ms:.0} OF {:.0} MS", s.ms))
    } else {
        ("THE CPU".to_owned(), format!("CARD IDLE {:.0} OF {:.0}", (s.ms - gpu_ms).max(0.0), s.ms))
    }
}

/// Under this much free, the PC's memory is nearly full.
const RAM_FREE_LOW: u64 = 2 << 30;

/// What is wrong now, the most pressing first, in the compact view's words (Darner's advisor):
/// nothing when all is well.
fn problem(m: &Machine) -> Option<String> {
    let gb = |b: u64| b as f64 / GB;
    if let Some(left) = m.commit_left.filter(|&left| left < COMMIT_LEFT_LOW) {
        return Some(format!("COMMIT LOW, {:.1} GB LEFT", gb(left)));
    }
    if let Some(free) = m.ram_free.filter(|&free| free < RAM_FREE_LOW) {
        return Some(format!("RAM NEARLY FULL, {:.1} GB FREE", gb(free)));
    }
    if let Some([used, budget]) = m.shared.filter(|&[used, budget]| budget > 0 && used as f64 >= budget as f64 * SHARED_FULL) {
        return Some(format!("SHARED MEMORY {:.1}/{:.1} GB FULL", gb(used), gb(budget)));
    }
    if m.vram.is_some_and(|[used, budget]| budget > 0 && used >= budget) {
        return Some("CARD MEMORY OVER ITS BUDGET".to_owned());
    }
    None
}

/// The full view's memory warning: commit or shared memory short (a problem), else slow RAM
/// (advice, grey), else an empty line.
fn warning(m: &Machine) -> Line {
    let gb = |b: u64| b as f64 / GB;
    if let Some(left) = m.commit_left.filter(|&left| left < COMMIT_LEFT_LOW) {
        return row("COMMIT LOW", PROBLEM, format!("{:.1} GB LEFT", gb(left)), PROBLEM);
    }
    if let Some([used, budget]) = m.shared.filter(|&[used, budget]| budget > 0 && used as f64 >= budget as f64 * SHARED_FULL) {
        return row("SHARED MEMORY FULL", PROBLEM, format!("{:.1}/{:.1} GB", gb(used), gb(budget)), PROBLEM);
    }
    if let Some((running, made_for)) = m.ram_slow {
        return row(format!("RAM {running} MT/S"), DIM, format!("MADE FOR {made_for}: XMP"), DIM);
    }
    Line::blank()
}

/// The lines of `view` ([`COMPACT`] or [`FULL`]) now.
pub(super) fn lines_now(view: u8, machine: &Machine) -> Vec<Line> {
    let figures = *figures();
    if view == COMPACT { compact(&figures, machine) } else { lines(&figures, machine) }
}

/// The menu's STATUS page, its first two groups: what is on and how it runs now, as (name,
/// value) lines. A heading has no value; PROBLEM is there only while something is wrong.
pub(super) fn status(m: &Machine) -> Vec<(String, String)> {
    let f = *figures();
    let mut out: Vec<(&str, String)> = vec![("ON NOW", String::new())];
    out.push(("RAY TRACING", (match m.on.rt {
        Some(true) => "ON (DXR)",
        Some(false) => "ON (RAYCAST, EMULATION)",
        None => "OFF",
    }).to_owned()));
    out.push(("DLSS", match m.on.dlss {
        Some((mode, true)) => format!("{mode} + RAY RECONSTRUCTION"),
        Some((mode, false)) => mode.to_owned(),
        None => "OFF (THE GAME'S OWN UPSCALING)".to_owned(),
    }));
    out.push(("PICTURE", format!("{}P, {}", m.on.height, m.on.console())));
    out.push(("FRAME GEN", match f.framegen {
        Framegen::Off => "OFF".to_owned(),
        Framegen::Waiting => "ON, NO PRESENT YET".to_owned(),
        Framegen::Dlss(per) => format!("DLSS, {per:.1} FRAMES SHOWN A REAL ONE"),
        Framegen::Fsr(on) => format!("FSR 3, ON {:.0}% OF THE PRESENTS", on * 100.0),
    }));
    out.push(("RIGHT NOW", String::new()));
    let frames = f.second.map_or_else(|| "-".to_owned(), |s| format!("{:.0} FPS, {:.1} MS", s.fps, s.ms));
    let smooth = f.smooth.map_or_else(String::new, |[_, worst, low]| format!(", 1% LOW {low:.0}, WORST {worst:.0} MS"));
    out.push(("REAL FRAMES", frames + &smooth));
    let (what, detail) = limit(f.second, m.making);
    out.push(("LIMIT", if detail.is_empty() { what } else { format!("{what} ({detail})") }));
    if let Some(p) = problem(m) {
        out.push(("PROBLEM", p));
    }
    out.into_iter().map(|(name, value)| (name.to_owned(), value.to_ascii_uppercase())).collect()
}

/// A group's heading.
fn head(name: &str) -> Line {
    Line::text(format!(" {name}"), ACCENT)
}

/// The compact view: always [`COMPACT_LINES`] lines. The last says what is on, or what is wrong
/// while something is.
fn compact(f: &Figures, m: &Machine) -> Vec<Line> {
    let s = f.second;
    let named = |name: &str| Line::text(format!(" {name}"), DIM);
    let frames = s.map_or_else(|| " - FPS  - MS".to_owned(), |s| format!(" {:.0} FPS  {:.1} MS", s.fps, s.ms));
    // Frame generation's frames are said apart, after the real ones.
    let beside = match (f.framegen, s) {
        (Framegen::Dlss(per), Some(s)) => format!("SHOWN {:.0} WITH FG", s.fps * per),
        (Framegen::Fsr(on), Some(s)) => format!("SHOWN {:.0} WITH FG", s.fps * (1.0 + on)),
        _ => format!("{:>w$}", "F3: MORE", w = COLUMNS - AT - 1),
    };
    let smooth = match f.smooth {
        Some([_, worst, low]) => named("SMOOTH").at(NAMED, format!("1% LOW {low:.0}"), WHITE).at(AT, format!(" WORST {worst:.0} MS"), WHITE),
        None => named("SMOOTH").at(NAMED, "1% LOW -", DIM).at(AT, " WORST -", DIM),
    };
    let (what, detail) = limit(s, m.making);
    let room = COLUMNS.saturating_sub((NAMED + what.len()).max(AT) + 1);
    let last = match problem(m) {
        Some(p) => Line::text(format!(" {}", fit(&format!("PROBLEM: {p}"), COLUMNS - 1)), PROBLEM),
        None => Line::text(format!(" {}", fit(&m.on.words(), COLUMNS - 1)), DIM),
    };
    let out = vec![
        Line::text(fit(&frames, AT - 1), WHITE).at(AT, format!(" {}", fit(&beside, COLUMNS - AT - 1)), DIM),
        smooth,
        named("LIMIT").at(NAMED, what, WHITE).at(AT, format!(" {}", fit(&detail, room)), DIM),
        last,
    ];
    debug_assert_eq!(out.len(), COMPACT_LINES);
    out
}

/// A line of two columns.
fn row(left: impl AsRef<str>, left_colour: Rgba, right: impl AsRef<str>, right_colour: Rgba) -> Line {
    Line::text(format!(" {}", fit(left.as_ref(), AT - 2)), left_colour).at(AT, fit(right.as_ref(), COLUMNS - AT), right_colour)
}

/// The full view: always [`LINES`] of them, every figure under its group's heading.
fn lines(f: &Figures, m: &Machine) -> Vec<Line> {
    let mut out = Vec::with_capacity(LINES);
    out.push(row("DILIH STATS", ACCENT, format!("{:>w$}", "F3: HIDE", w = COLUMNS - AT - 1), DIM));
    out.push(head("FRAME"));
    let s = f.second;
    let fps = s.map(|s| s.fps);
    out.push(match s {
        Some(s) => row(format!("FPS {:.1}", s.fps), WHITE, format!("FRAME {:.1} MS", s.ms), WHITE),
        None => row("FPS -", DIM, "FRAME - MS", DIM),
    });
    let shown = |per: f64| fps.map_or_else(|| "SHOWN - FPS".to_owned(), |fps| format!("SHOWN {:.1} FPS", fps * per));
    out.push(match f.framegen {
        Framegen::Off => row("FRAME GEN OFF", DIM, "", DIM),
        Framegen::Waiting => row("FRAME GEN ON", WHITE, "NO PRESENT YET", DIM),
        Framegen::Dlss(per) => row(shown(per), WHITE, format!("DLSS FG {per:.1}X"), WHITE),
        Framegen::Fsr(on) => row(shown(1.0 + on), WHITE, format!("FSR 3 FG {:.0}%", on * 100.0), WHITE),
    });
    out.push(match f.smooth {
        Some([p99, worst, low]) => row(format!("1% LOW {low:.1} FPS"), WHITE, format!("P99 {p99:.0} WORST {worst:.0}"), WHITE),
        None => row("1% LOW -", DIM, "P99 - WORST -", DIM),
    });
    let (what, detail) = limit(s, m.making);
    out.push(head("WHAT LIMITS THE FRAME RATE"));
    out.push(row(what, WHITE, detail, WHITE));
    out.push(head("CARD"));
    out.push(match s {
        Some(s) => row(
            format!("DRAWS {:.0}", s.draws),
            WHITE,
            format!("DROPPED {:.1}", s.dropped),
            if s.dropped >= 0.5 { AMBER } else { WHITE },
        ),
        None => row("DRAWS -", DIM, "DROPPED -", DIM),
    });
    out.push(match s {
        Some(s) => row(format!("GPU BUSY {:.0}%", s.card_busy), WHITE, format!("GPU WAIT {:.1} MS", s.gpu_wait_ms), WHITE),
        None => row("GPU BUSY -", DIM, "GPU WAIT -", DIM),
    });
    let gb = |b: u64| b as f64 / GB;
    out.push(match m.vram {
        Some([used, budget]) => {
            let pct = (used * 100).checked_div(budget).unwrap_or(0);
            let colour = if pct >= 100 { PROBLEM } else { WHITE };
            row(format!("VRAM {:.1}/{:.1} GB", gb(used), gb(budget)), colour, format!("{pct}% OF BUDGET"), colour)
        }
        None => row("VRAM -", DIM, "", DIM),
    });
    // (The card-memory governor: freeing is its work, not a fault.)
    out.push(match f.governor {
        Some((line, releasing)) => row(format!("VRAM SAVER {:.1} GB", gb(line)), DIM, if releasing { "FREEING" } else { "IDLE" }, DIM),
        None => row("VRAM SAVER OFF", DIM, "", DIM),
    });
    out.push(head("PROCESSOR"));
    let busy = f.submit_busy.map_or_else(|| "SUBMIT BUSY -".to_owned(), |b| format!("SUBMIT BUSY {b:.0}%"));
    let prepare = s.map_or_else(|| "PREPARING -".to_owned(), |s| format!("PREPARING {:.1} MS", s.prepare_ms));
    out.push(row(busy, WHITE, prepare, WHITE));
    out.push(match s {
        Some(s) => row(format!("COPIES {:.1} MB", s.copy_mb), WHITE, format!("IN {:.2} MS A FRAME", s.copy_ms), WHITE),
        None => row("COPIES -", DIM, "", DIM),
    });
    // (Processor time of all threads added up: more than the frame's own time on many cores.)
    out.push(match f.cpu {
        Some([title, ours]) => row(format!("GAME THREADS {title:.0} MS"), WHITE, format!("OURS {ours:.0} MS"), WHITE),
        None => row("GAME THREADS -", DIM, "OURS -", DIM),
    });
    out.push(head("PC MEMORY"));
    out.push(match m.ram_free {
        Some(free) => row(
            format!("RAM FREE {:.1} GB", gb(free)),
            if free < RAM_FREE_LOW { PROBLEM } else { WHITE },
            format!("OURS {:.1} GB", gb(m.commit)),
            WHITE,
        ),
        None => row("RAM FREE -", DIM, format!("OURS {:.1} GB", gb(m.commit)), WHITE),
    });
    out.push(warning(m));
    out.push(row("ON NOW", ACCENT, m.on.console(), DIM));
    out.push(Line::text(format!(" {}", fit(&m.on.words(), COLUMNS - 1)), WHITE));
    debug_assert_eq!(out.len(), LINES);
    out
}

#[cfg(test)]
mod tests {
    use super::super::font::drawable;
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|(t, _)| t.as_str()).collect()).collect()
    }

    fn check(lines: &[Line]) {
        assert!(lines.len() == LINES || lines.len() == COMPACT_LINES);
        for line in text(lines) {
            assert!(line.chars().count() <= COLUMNS, "too long: {line:?}");
            assert!(line.chars().all(drawable), "a character without a picture: {line:?}");
        }
    }

    /// The lines with something in [`PROBLEM`]'s colour.
    fn problems(lines: &[Line]) -> Vec<String> {
        let wrong = |l: &&Line| l.spans.iter().any(|(_, c)| *c == PROBLEM);
        lines.iter().filter(wrong).map(|l| l.spans.iter().map(|(t, _)| t.as_str()).collect()).collect()
    }

    const ON: On = On { rt: Some(true), dlss: Some(("quality", true)), height: 1440, series_s: false };

    fn busy() -> (Figures, Machine) {
        let second = Second {
            fps: 58.34,
            ms: 17.14,
            prepare_ms: 9.81,
            gpu_wait_ms: 4.12,
            copy_ms: 1.83,
            copy_mb: 12.34,
            draws: 5123.0,
            dropped: 3.0,
            card_busy: 92.4,
        };
        let f = Figures {
            second: Some(second),
            submit_busy: Some(71.2),
            worked: None,
            framegen: Framegen::dlss(60, 0, 120),
            smooth: Some([24.2, 41.0, 38.24]),
            cpu: Some([22.1, 31.0]),
            governor: Some((10 << 30, true)),
        };
        let m = Machine { ram_free: Some(9 << 30), commit: 14 << 30, vram: Some([9 << 30, 11 << 30]), on: ON, ..Machine::default() };
        (f, m)
    }

    #[test]
    fn both_views_fit_with_and_without_their_figures() {
        check(&lines(&Figures::default(), &Machine::default()));
        check(&compact(&Figures::default(), &Machine::default()));
        let (f, m) = busy();
        let t = text(&lines(&f, &m));
        check(&lines(&f, &m));
        assert_eq!(t[2], " FPS 58.3            FRAME 17.1 MS");
        assert_eq!(t[3], " SHOWN 116.7 FPS     DLSS FG 2.0X");
        assert_eq!(t[10], " VRAM 9.0/11.0 GB    81% OF BUDGET");
        assert_eq!(t[19], " ON NOW              SERIES X");
        assert_eq!(t[20], " RT DXR  DLSS QUALITY+RR  1440P");
        let c = text(&compact(&f, &m));
        check(&compact(&f, &m));
        assert_eq!(c[0], " 58 FPS  17.1 MS      SHOWN 117 WITH FG");
        assert_eq!(c[1], " SMOOTH  1% LOW 38    WORST 41 MS");
        assert_eq!(c[2], " LIMIT   THE CARD     BUSY 16 OF 17 MS");
        assert_eq!(c[3], " RT DXR  DLSS QUALITY+RR  1440P");
        let c = text(&compact(&Figures { framegen: Framegen::Off, ..f }, &m));
        assert_eq!(c[0], " 58 FPS  17.1 MS                F3: MORE");
        // the largest numbers are cut, never past the edge
        let huge = Second { fps: 99999.0, ms: 99999.0, prepare_ms: 99999.0, gpu_wait_ms: 99999.0, copy_ms: 99999.0, copy_mb: 99999.0, draws: 1e9, dropped: 1e9, card_busy: 100.0 };
        let f = Figures { second: Some(huge), smooth: Some([99999.0; 3]), cpu: Some([99999.0; 2]), framegen: Framegen::Dlss(4.0), ..f };
        let m = Machine {
            ram_free: Some(1 << 50),
            commit: 1 << 50,
            vram: Some([1 << 50, 1 << 30]),
            shared: Some([1 << 50, 1 << 30]),
            commit_left: Some(1),
            making: u64::MAX,
            ram_slow: Some((u32::MAX, u32::MAX)),
            on: On { rt: Some(false), dlss: Some(("ultraperformance", true)), height: u32::MAX, series_s: true },
        };
        check(&lines(&f, &m));
        check(&compact(&f, &m));
        for framegen in [Framegen::Off, Framegen::Waiting, Framegen::fsr(30, 30), Framegen::fsr(0, 0)] {
            check(&lines(&Figures { framegen, ..f }, &m));
            check(&compact(&Figures { framegen, ..f }, &m));
        }
    }

    /// The colour rule: nothing is in the problem colour while nothing is wrong, whatever limits
    /// the frame rate and whatever the governor does; each real problem is, with its words.
    #[test]
    fn only_a_real_problem_is_in_the_problem_colour() {
        let (mut f, m) = busy();
        // (The DROPPED figure has a colour of its own, not this rule's.)
        f.second = f.second.map(|s| Second { dropped: 0.0, ..s });
        let calm = Machine { commit_left: Some(20 << 30), shared: Some([1 << 30, 8 << 30]), ram_slow: Some((4800, 6000)), ..m };
        assert_eq!(problems(&lines(&f, &calm)), Vec::<String>::new(), "the card limits, the governor frees, the RAM is slow: no problem");
        assert_eq!(problems(&compact(&f, &calm)), Vec::<String>::new());
        assert_eq!(problems(&lines(&f, &Machine { making: 12, ..calm })), Vec::<String>::new(), "shaders being made");
        let cases: [(Machine, &str, &str); 4] = [
            (Machine { ram_free: Some((16 << 30) / 10), ..calm }, " PROBLEM: RAM NEARLY FULL, 1.6 GB FREE", " RAM FREE 1.6 GB"),
            (Machine { vram: Some([12 << 30, 11 << 30]), ..calm }, " PROBLEM: CARD MEMORY OVER ITS BUDGET", " VRAM 12.0/11.0 GB"),
            (Machine { shared: Some([(74 << 30) / 10, (79 << 30) / 10]), ..calm }, " PROBLEM: SHARED MEMORY 7.4/7.9 GB FULL", " SHARED MEMORY FULL"),
            (Machine { commit_left: Some(1 << 30), ..calm }, " PROBLEM: COMMIT LOW, 1.0 GB LEFT", " COMMIT LOW"),
        ];
        for (machine, said, row) in cases {
            assert_eq!(problems(&compact(&f, &machine)), [said]);
            let full = problems(&lines(&f, &machine));
            assert_eq!(full.len(), 1, "{full:?}");
            assert!(full[0].starts_with(row), "{full:?}");
        }
        // The most pressing one first.
        let all = Machine { commit_left: Some(1 << 30), ram_free: Some(1 << 30), ..calm };
        assert_eq!(problems(&compact(&f, &all)), [" PROBLEM: COMMIT LOW, 1.0 GB LEFT"]);
    }

    /// (Darner's advisor) What limits the frame rate: shader builds, the card or the processor.
    #[test]
    fn the_limit_names_what_holds_the_frame_rate() {
        let second = |ms: f64, card_busy: f64, gpu_wait_ms: f64| Some(Second { ms, card_busy, gpu_wait_ms, ..Second::default() });
        assert_eq!(limit(second(33.0, 95.0, 0.0), 12), ("SHADERS BEING MADE".to_owned(), "12 TO GO".to_owned()));
        assert_eq!(limit(second(33.0, 95.0, 0.0), 0).0, "THE CARD");
        // Waits on an idle card (copying back) are not a busy card.
        assert_eq!(limit(second(61.0, 30.0, 16.0), 0), ("THE CPU".to_owned(), "CARD IDLE 43 OF 61".to_owned()));
        assert_eq!(limit(second(30.0, 60.0, 10.0), 0).0, "THE CARD");
        assert_eq!(limit(None, 0).0, "-");
        // Slow RAM is advice in the full view, in grey.
        let slow = Machine { ram_slow: Some((4800, 6000)), ..Machine::default() };
        let said: String = warning(&slow).spans.iter().map(|(t, _)| t.as_str()).collect();
        assert!(said.contains("MADE FOR 6000"), "{said}");
        assert_eq!(warning(&Machine::default()), Line::blank());
    }

    #[test]
    fn the_status_page_says_what_is_on_and_only_then_a_problem() {
        let (_, m) = busy();
        let said = |m: &Machine| status(m).into_iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>();
        let well = said(&m);
        assert_eq!(&well[..4], ["ON NOW=", "RAY TRACING=ON (DXR)", "DLSS=QUALITY + RAY RECONSTRUCTION", "PICTURE=1440P, SERIES X"]);
        assert!(well.iter().all(|l| !l.starts_with("PROBLEM")), "{well:?}");
        let short = said(&Machine { ram_free: Some(1 << 30), on: On::default(), ..m });
        assert_eq!(short.last().unwrap(), "PROBLEM=RAM NEARLY FULL, 1.0 GB FREE");
        assert_eq!(&short[1..3], ["RAY TRACING=OFF", "DLSS=OFF (THE GAME'S OWN UPSCALING)"]);
    }

    #[test]
    fn f3_steps_through_the_views_and_the_switches_pick_the_first() {
        assert_eq!([HIDDEN, COMPACT, FULL].map(next_view), [COMPACT, FULL, HIDDEN]);
        assert_eq!(first_view(false, false), HIDDEN);
        assert_eq!(first_view(false, true), COMPACT, "DILIH_OVERLAY=1");
        assert_eq!(first_view(true, false), FULL, "DILIH_PANEL=1");
        assert_eq!(first_view(true, true), FULL);
    }

    #[test]
    fn frames_shown_count_the_presents_without_frame_generation_once() {
        assert_eq!(Framegen::dlss(0, 0, 0), Framegen::Waiting);
        assert_eq!(Framegen::dlss(30, 0, 60), Framegen::Dlss(2.0));
        assert_eq!(Framegen::dlss(30, 30, 90), Framegen::Dlss(2.0), "30 presents of 3 and 30 of 1");
        assert_eq!(Framegen::fsr(10, 30), Framegen::Fsr(0.25));
    }

    #[test]
    fn the_submitting_threads_share_comes_from_two_notes() {
        let s = Second::default();
        note_second(s, 1_000_000);
        std::thread::sleep(std::time::Duration::from_millis(20));
        note_second(s, 1_000_000 + 10_000);
        let busy = figures().submit_busy.unwrap();
        assert!(busy > 5.0 && busy <= 50.0, "{busy}");
    }
}
