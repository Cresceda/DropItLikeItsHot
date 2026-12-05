//! The stats panel (F3, or STATS PANEL on the F1 menu's PERFORMANCE page;
//! `DILIH_PANEL=1` shows it from the start), in every build: the run's
//! numbers in the top left corner of the picture, so that a screenshot
//! carries them.
//!
//! It computes nothing of its own. The lines the log writes anyway note
//! their figures here as they make them ([`note_second`] from the frame-rate
//! line and the card's clock once a second, [`note_framegen`] from
//! Streamline's line, [`note_smoothness`] and [`note_cpu`] every five
//! seconds, [`note_governor`] from the governor's once-a-second look); the
//! panel's picture is painted again from them at most twice a second, with
//! the PC's free RAM, our commit and the card's memory read then. Hidden, it
//! costs those notes (a lock a second each) and the menu's atomic loads at a
//! present; nothing a frame.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use super::font::{ACCENT, AMBER, DIM, GREEN, Line, Rgba, WHITE, fit};

/// The panel's characters a line, and its lines.
pub(crate) const COLUMNS: usize = 40;
pub(crate) const LINES: usize = 14;
/// The right-hand column.
const AT: usize = 21;
const GB: f64 = (1u64 << 30) as f64;

/// Whether the panel is shown (`DILIH_PANEL=1` at the start, then F3 and
/// the menu).
pub(crate) fn shown() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(crate::switch::on("DILIH_PANEL")))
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
    /// Draws and dispatches not run for a fault (amber), and those left out on purpose (dim): the
    /// ray-tracing structure builder's while it is off, as with native DXR.
    pub(crate) dropped: f64,
    pub(crate) skipped: f64,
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
}

impl Machine {
    pub(super) fn now(host: &crate::host::Host) -> Machine {
        Machine {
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

/// What limits the frame rate now (Darner's advisor): host pipelines still being made, the card
/// (busy most of the frame, or waited on while busy half of it or more: waits on an idle card
/// are copies back, not a busy card), else the processor.
fn limit(s: Option<Second>, making: u64) -> Line {
    if making > 0 {
        return row(format!("LIMIT: {making} BUILDS"), AMBER, "SHADERS BEING MADE", AMBER);
    }
    let Some(s) = s.filter(|s| s.ms > 0.0) else {
        return row("LIMIT -", DIM, "", DIM);
    };
    let gpu_ms = s.ms * (s.card_busy / 100.0).clamp(0.0, 1.0);
    let card = gpu_ms >= s.ms * 0.85 || (s.gpu_wait_ms >= s.ms * 0.25 && gpu_ms >= s.ms * 0.5);
    if card {
        row("LIMIT: THE CARD", AMBER, format!("BUSY {gpu_ms:.0} OF {:.0} MS", s.ms), WHITE)
    } else {
        row("LIMIT: THE CPU", AMBER, format!("CARD IDLE {:.0} OF {:.0}", (s.ms - gpu_ms).max(0.0), s.ms), WHITE)
    }
}

/// The most pressing memory warning, or a note on slow RAM (Darner's advisor and RAM check).
fn warning(m: &Machine) -> Line {
    let gb = |b: u64| b as f64 / GB;
    if let Some(left) = m.commit_left.filter(|&left| left < COMMIT_LEFT_LOW) {
        return row("WARN: COMMIT LOW", AMBER, format!("{:.1} GB LEFT", gb(left)), AMBER);
    }
    if let Some([used, budget]) = m.shared.filter(|&[used, budget]| budget > 0 && used as f64 >= budget as f64 * SHARED_FULL) {
        return row("WARN: SHARED MEMORY", AMBER, format!("{:.1}/{:.1} GB FULL", gb(used), gb(budget)), AMBER);
    }
    if let Some((running, made_for)) = m.ram_slow {
        return row(format!("RAM {running} MT/S"), AMBER, format!("MADE FOR {made_for}: XMP"), AMBER);
    }
    row("NO MEMORY WARNINGS", DIM, "", DIM)
}

/// The panel's lines now.
pub(super) fn lines_now(machine: &Machine) -> Vec<Line> {
    let figures = *figures();
    lines(&figures, machine)
}

/// A line of two columns.
fn row(left: impl AsRef<str>, left_colour: Rgba, right: impl AsRef<str>, right_colour: Rgba) -> Line {
    Line::text(format!(" {}", fit(left.as_ref(), AT - 2)), left_colour).at(AT, fit(right.as_ref(), COLUMNS - AT), right_colour)
}

/// The panel's lines: always [`LINES`] of them.
fn lines(f: &Figures, m: &Machine) -> Vec<Line> {
    let mut out = Vec::with_capacity(LINES);
    out.push(row("DILIH STATS", ACCENT, format!("{:>w$}", "F3: HIDE", w = COLUMNS - AT - 1), DIM));
    let s = f.second;
    let fps = s.map(|s| s.fps);
    out.push(match s {
        Some(s) => row(format!("FPS {:.1}", s.fps), WHITE, format!("FRAME {:.1} MS", s.ms), ACCENT),
        None => row("FPS -", WHITE, "FRAME - MS", ACCENT),
    });
    let shown = |per: f64| fps.map_or_else(|| "SHOWN - FPS".to_owned(), |fps| format!("SHOWN {:.1} FPS", fps * per));
    out.push(match f.framegen {
        Framegen::Off => row("FRAME GENERATION OFF", DIM, "", DIM),
        Framegen::Waiting => row("FRAME GENERATION ON", WHITE, "NO PRESENT YET", AMBER),
        Framegen::Dlss(per) => row(shown(per), GREEN, format!("DLSS FG {per:.1}X"), GREEN),
        Framegen::Fsr(on) => row(shown(1.0 + on), GREEN, format!("FSR 3 FG {:.0}%", on * 100.0), GREEN),
    });
    out.push(match f.smooth {
        Some([p99, worst, low]) => row(format!("1% LOW {low:.1} FPS"), WHITE, format!("P99 {p99:.0} WORST {worst:.0}"), WHITE),
        None => row("1% LOW -", DIM, "P99 - WORST -", DIM),
    });
    out.push(match s {
        Some(s) => {
            let dropped = format!("DROPPED {:.1}", s.dropped);
            let line = row(format!("DRAWS {:.0}", s.draws), WHITE, &dropped, if s.dropped >= 0.5 { AMBER } else { WHITE });
            let at = (AT + dropped.len() + 1).min(COLUMNS);
            if s.skipped >= 0.5 { line.at(at, fit(&format!("SKIP {:.0}", s.skipped), COLUMNS - at), DIM) } else { line }
        }
        None => row("DRAWS -", DIM, "DROPPED -", DIM),
    });
    out.push(match s {
        Some(s) => row(format!("GPU BUSY {:.0}%", s.card_busy), WHITE, format!("GPU WAIT {:.1} MS", s.gpu_wait_ms), WHITE),
        None => row("GPU BUSY -", DIM, "GPU WAIT -", DIM),
    });
    let busy = f.submit_busy.map_or_else(|| "SUBMIT BUSY -".to_owned(), |b| format!("SUBMIT BUSY {b:.0}%"));
    let prepare = s.map_or_else(|| "PREPARING -".to_owned(), |s| format!("PREPARING {:.1} MS", s.prepare_ms));
    out.push(row(busy, WHITE, prepare, WHITE));
    out.push(match f.cpu {
        Some([title, ours]) => row(format!("CPU TITLE {title:.1} MS"), WHITE, format!("OURS {ours:.1} MS"), WHITE),
        None => row("CPU TITLE -", DIM, "OURS -", DIM),
    });
    out.push(match s {
        Some(s) => row(format!("COPIES {:.1} MB", s.copy_mb), WHITE, format!("IN {:.2} MS A FRAME", s.copy_ms), WHITE),
        None => row("COPIES -", DIM, "", DIM),
    });
    let gb = |b: u64| b as f64 / GB;
    out.push(match m.ram_free {
        Some(free) => row(
            format!("RAM FREE {:.1} GB", gb(free)),
            if free < 2 << 30 { AMBER } else { WHITE },
            format!("OURS {:.1} GB", gb(m.commit)),
            WHITE,
        ),
        None => row("RAM FREE -", DIM, format!("OURS {:.1} GB", gb(m.commit)), WHITE),
    });
    out.push(match m.vram {
        Some([used, budget]) => {
            let pct = (used * 100).checked_div(budget).unwrap_or(0);
            let colour = if pct >= 100 { AMBER } else { WHITE };
            row(format!("VRAM {:.1}/{:.1} GB", gb(used), gb(budget)), colour, format!("{pct}% OF BUDGET"), colour)
        }
        None => row("VRAM -", DIM, "", DIM),
    });
    out.push(match f.governor {
        Some((line, releasing)) => row(
            format!("GOVERNOR {:.1} GB", gb(line)),
            DIM,
            if releasing { "RELEASING" } else { "UNDER ITS LINE" },
            if releasing { AMBER } else { DIM },
        ),
        None => row("GOVERNOR OFF", DIM, "", DIM),
    });
    out.push(limit(s, m.making));
    out.push(warning(m));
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
        assert_eq!(lines.len(), LINES);
        for line in text(lines) {
            assert!(line.chars().count() <= COLUMNS, "too long: {line:?}");
            assert!(line.chars().all(drawable), "a character without a picture: {line:?}");
        }
    }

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
            skipped: 1.0,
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
        let m = Machine { ram_free: Some(9 << 30), commit: 14 << 30, vram: Some([9 << 30, 11 << 30]), ..Machine::default() };
        (f, m)
    }

    #[test]
    fn the_panel_fits_with_and_without_its_figures() {
        check(&lines(&Figures::default(), &Machine::default()));
        let (f, m) = busy();
        let t = text(&lines(&f, &m));
        check(&lines(&f, &m));
        assert_eq!(t[1], " FPS 58.3            FRAME 17.1 MS");
        assert_eq!(t[2], " SHOWN 116.7 FPS     DLSS FG 2.0X");
        // Skipped on purpose shown apart and dim; amber only for real drops.
        assert_eq!(t[4], " DRAWS 5123          DROPPED 3.0 SKIP 1");
        assert_eq!(lines(&f, &m)[4].spans.last().map(|s| s.1), Some(DIM));
        assert_eq!(t[10], " VRAM 9.0/11.0 GB    81% OF BUDGET");
        // the largest numbers are cut, never past the edge
        let huge = Second { fps: 99999.0, ms: 99999.0, prepare_ms: 99999.0, gpu_wait_ms: 99999.0, copy_ms: 99999.0, copy_mb: 99999.0, draws: 1e9, dropped: 1e9, skipped: 1e9, card_busy: 100.0 };
        let f = Figures { second: Some(huge), smooth: Some([99999.0; 3]), cpu: Some([99999.0; 2]), framegen: Framegen::Dlss(4.0), ..f };
        let m = Machine {
            ram_free: Some(1 << 50),
            commit: 1 << 50,
            vram: Some([1 << 50, 1 << 30]),
            shared: Some([1 << 50, 1 << 30]),
            commit_left: Some(1),
            making: u64::MAX,
            ram_slow: Some((u32::MAX, u32::MAX)),
        };
        check(&lines(&f, &m));
        for framegen in [Framegen::Off, Framegen::Waiting, Framegen::fsr(30, 30), Framegen::fsr(0, 0)] {
            check(&lines(&Figures { framegen, ..f }, &m));
        }
    }

    /// (Darner's advisor) The limit line names shader builds, the card or the processor; the
    /// warning line the most pressing memory trouble, then slow RAM.
    #[test]
    fn the_limit_and_the_warning_name_what_holds_the_frame_rate() {
        let text = |l: Line| l.spans.iter().map(|(t, _)| t.as_str()).collect::<String>();
        let second = |ms: f64, card_busy: f64, gpu_wait_ms: f64| Some(Second { ms, card_busy, gpu_wait_ms, ..Second::default() });
        assert!(text(limit(second(33.0, 95.0, 0.0), 12)).starts_with(" LIMIT: 12 BUILDS"));
        assert!(text(limit(second(33.0, 95.0, 0.0), 0)).starts_with(" LIMIT: THE CARD"));
        // Waits on an idle card (copying back) are not a busy card.
        assert!(text(limit(second(61.0, 30.0, 16.0), 0)).starts_with(" LIMIT: THE CPU"));
        assert!(text(limit(second(30.0, 60.0, 10.0), 0)).starts_with(" LIMIT: THE CARD"));
        assert!(text(limit(None, 0)).starts_with(" LIMIT -"));
        let calm = Machine { commit_left: Some(20 << 30), shared: Some([1 << 30, 8 << 30]), ..Machine::default() };
        assert!(text(warning(&calm)).starts_with(" NO MEMORY WARNINGS"));
        let slow = Machine { ram_slow: Some((4800, 6000)), ..calm };
        assert!(text(warning(&slow)).contains("MADE FOR 6000"));
        let shared = Machine { shared: Some([(74 << 30) / 10, (79 << 30) / 10]), ..slow };
        assert!(text(warning(&shared)).starts_with(" WARN: SHARED MEMORY"));
        let commit = Machine { commit_left: Some(1 << 30), ..shared };
        assert!(text(warning(&commit)).starts_with(" WARN: COMMIT LOW"));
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
