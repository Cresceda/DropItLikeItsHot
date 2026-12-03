//! Where a start's time goes, said in a line (`DILIH_LOAD_PHASES`, on by
//! default; `=0`: nothing said).
//!
//! Seconds since the process was created (the system's own figure, so the
//! reading, patching, mapping and binding of the executable before any of
//! this crate runs are in the first number), at the moments a start passes:
//! the title asks for its device, the host device is ready, the host pipeline
//! library is open, the first frame is presented, the pipeline workers last
//! ran out of work before the world, the world is drawn (the first second with
//! 1,000 draws a frame or more), and that with no pipeline left to make
//! ("warmed up").
//!
//! One line when the first frame is presented, one when the world is first
//! drawn, one when it is warmed up, each with all that is known by then: on
//! the standard output, beside the front end's own lines, whatever the log
//! shows, and in the log at info (`dilih_gpu::loadphase`) with its time.
//!
//! What the runs of 2026-12-02 gave, from their logs (AO17, a library that
//! held the pipelines; seconds since the harness started the process): first
//! log line 0.7, the title's device call 0.9, host device 2.8 (0.5 to 1.9 s in
//! its creation), library open 4.3, first frame 4.7, early pipelines made 16,
//! the title's own screens to 59 (the harness presses A every 4 s), its
//! loading screen to 76.5, one frame of 6.0 s, the world at 3 to 15 frames a
//! second to 97, a fade, playable at 101.

// (The marks the host sets are the Windows build's.)
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A moment of a start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Phase {
    /// The title asks for its device: the executable is read, patched,
    /// mapped and bound, and the title's own start-up has run.
    TitleDevice = 0,
    /// The host device and its queue are made.
    Device = 1,
    /// The host pipeline library of this translation is open.
    Library = 2,
    /// The title presents its first frame.
    FirstFrame = 3,
    /// The pipeline workers ran out of work, the last time before the world
    /// was drawn ([`pipelines_made`]): the pipelines started early are made.
    EarlyMade = 4,
    /// The first second with 1,000 draws a frame or more.
    World = 5,
    /// As [`Phase::World`], with no pipeline left to make.
    Warmed = 6,
}

const PHASES: usize = 7;

/// Draws a frame from which the world is taken to be drawn: menus and
/// loading screens draw a few hundred at most (as the caption's "WARMED UP").
const WORLD_DRAWS: f64 = 1000.0;

/// When each phase was passed: milliseconds since the process was created,
/// plus one (0: not yet).
struct Marks([AtomicU64; PHASES]);

impl Marks {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; PHASES])
    }

    fn passed(&self, phase: Phase) -> bool {
        self.0[phase as usize].load(Relaxed) != 0
    }

    /// `phase` is passed at `now`: noted the first time; whether this was it.
    fn first(&self, phase: Phase, now: u64) -> bool {
        self.0[phase as usize].compare_exchange(0, now + 1, Relaxed, Relaxed).is_ok()
    }

    /// The pipeline workers ran out of work at `now`: the last time before
    /// the world is drawn is kept.
    fn rest(&self, now: u64) {
        if !self.passed(Phase::World) {
            self.0[Phase::EarlyMade as usize].store(now + 1, Relaxed);
        }
    }

    /// Each phase's time, where it was passed.
    fn all(&self) -> [Option<u64>; PHASES] {
        std::array::from_fn(|i| self.0[i].load(Relaxed).checked_sub(1))
    }
}

static MARKS: Marks = Marks::new();

/// Whether the lines are said.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_LOAD_PHASES"))
}

/// A file time (100 ns since 1601) as the system's time; `None` before 1970.
fn from_file_time(ticks: u64) -> Option<SystemTime> {
    const TO_1970: u64 = 116_444_736_000_000_000;
    let since = ticks.checked_sub(TO_1970)?;
    Some(UNIX_EPOCH + Duration::new(since / 10_000_000, (since % 10_000_000) as u32 * 100))
}

/// When the system created this process.
#[cfg(windows)]
fn created() -> Option<SystemTime> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own process and four valid out pointers.
    let done = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    if done == 0 {
        return None;
    }
    from_file_time(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

#[cfg(not(windows))]
fn created() -> Option<SystemTime> {
    None
}

/// Milliseconds since the process was created (since the first call, where
/// the system does not say when that was).
fn since_start_ms() -> u64 {
    static START: OnceLock<SystemTime> = OnceLock::new();
    let start = *START.get_or_init(|| created().unwrap_or_else(SystemTime::now));
    SystemTime::now().duration_since(start).map_or(0, |d| d.as_millis() as u64)
}

/// The start passes `phase`: noted the first time; whether this was it.
pub(crate) fn mark(phase: Phase) -> bool {
    if MARKS.passed(phase) {
        return false;
    }
    let first = MARKS.first(phase, since_start_ms());
    if first && phase == Phase::FirstFrame {
        say(0);
    }
    first
}

/// The pipeline workers ran out of work after a batch. The last time before
/// the world is drawn is kept: the first is seconds into a start (the title's
/// first few pipelines), and what a start waits for is the early list.
pub(crate) fn pipelines_made() {
    MARKS.rest(since_start_ms());
}

/// Whether the world has been drawn in this run (the first second with 1,000
/// draws a frame or more).
pub(crate) fn world_drawn() -> bool {
    MARKS.passed(Phase::World)
}

/// The caption's second: `draws` a frame and `making` pipelines queued.
/// Notes when the world is first drawn and when it is first warmed up, and
/// says the line each time.
pub(crate) fn second(draws: f64, making: u64) {
    if MARKS.passed(Phase::Warmed) {
        return;
    }
    let mut new = false;
    for phase in reached(draws, making) {
        new |= mark(phase);
    }
    if new {
        say(making);
    }
}

/// The phases a second with `draws` a frame and `making` pipelines queued
/// has reached.
fn reached(draws: f64, making: u64) -> impl Iterator<Item = Phase> {
    let world = draws >= WORLD_DRAWS;
    [(world, Phase::World), (world && making == 0, Phase::Warmed)].into_iter().filter_map(|(there, phase)| there.then_some(phase))
}

fn say(making: u64) {
    if !on() {
        return;
    }
    let text = sentence(&MARKS.all(), making);
    // (Not `println!`: this runs on a thread of the title's, and a standard
    // output that is closed must not end it.)
    {
        use std::io::Write;
        let _ = writeln!(std::io::stdout().lock(), "load phases    {text}");
    }
    tracing::info!("load phases, seconds since the process started (DILIH_LOAD_PHASES): {text}");
}

/// The line for the phases passed at `at` (ms since the process started),
/// with `making` pipelines still queued.
fn sentence(at: &[Option<u64>; PHASES], making: u64) -> String {
    let s = |ms: u64| format!("{:.1}", ms as f64 / 1e3);
    let of = |phase: Phase| at[phase as usize];
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = of(Phase::TitleDevice) {
        parts.push(format!("executable loaded and the title at its device call {}", s(t)));
    }
    if let Some(t) = of(Phase::Device) {
        let took = of(Phase::TitleDevice).filter(|&before| before <= t).map(|before| format!(" ({} in its making)", s(t - before)));
        parts.push(format!("host device ready {}{}", s(t), took.unwrap_or_default()));
    }
    if let Some(t) = of(Phase::Library) {
        parts.push(format!("pipeline library open {}", s(t)));
    }
    if let Some(t) = of(Phase::FirstFrame) {
        parts.push(format!("first frame {}", s(t)));
    }
    if let Some(t) = of(Phase::EarlyMade) {
        parts.push(format!("pipelines last all made before the world {}", s(t)));
    }
    if let Some(t) = of(Phase::World) {
        let since = of(Phase::FirstFrame).filter(|&before| before <= t).map(|before| format!(" ({} after the first frame)", s(t - before)));
        parts.push(format!("world drawn {}{}", s(t), since.unwrap_or_default()));
    }
    match of(Phase::Warmed) {
        Some(t) => {
            let since = of(Phase::World).filter(|&before| before < t).map(|before| format!(" ({} after the world)", s(t - before)));
            parts.push(format!("warmed up {}{}", s(t), since.unwrap_or_default()));
        }
        None if of(Phase::World).is_some() && making > 0 => parts.push(format!("{making} pipelines still being made")),
        None => {}
    }
    if parts.is_empty() {
        return "nothing passed yet".to_owned();
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pairs: &[(Phase, u64)]) -> [Option<u64>; PHASES] {
        let mut at = [None; PHASES];
        for &(phase, ms) in pairs {
            at[phase as usize] = Some(ms);
        }
        at
    }

    #[test]
    fn the_first_frames_line_names_what_is_known() {
        let line = sentence(
            &at(&[(Phase::TitleDevice, 920), (Phase::Device, 2800), (Phase::Library, 4290), (Phase::FirstFrame, 4710)]),
            0,
        );
        assert_eq!(
            line,
            "executable loaded and the title at its device call 0.9, host device ready 2.8 (1.9 in its making), \
             pipeline library open 4.3, first frame 4.7"
        );
    }

    #[test]
    fn the_worlds_line_says_what_is_still_made() {
        let marks = [(Phase::Device, 2800), (Phase::FirstFrame, 4700), (Phase::EarlyMade, 15900), (Phase::World, 83100)];
        assert_eq!(
            sentence(&at(&marks), 411),
            "host device ready 2.8, first frame 4.7, pipelines last all made before the world 15.9, world drawn 83.1 \
             (78.4 after the first frame), 411 pipelines still being made"
        );
        // Nothing queued and not yet said to be warmed up: nothing about it.
        assert!(sentence(&at(&marks), 0).ends_with("(78.4 after the first frame)"));
    }

    #[test]
    fn warmed_up_is_said_with_its_distance_from_the_world() {
        let line = sentence(&at(&[(Phase::FirstFrame, 4700), (Phase::World, 83100), (Phase::Warmed, 291000)]), 0);
        assert_eq!(line, "first frame 4.7, world drawn 83.1 (78.4 after the first frame), warmed up 291.0 (207.9 after the world)");
        // In the same second: no distance.
        let line = sentence(&at(&[(Phase::World, 83100), (Phase::Warmed, 83100)]), 0);
        assert_eq!(line, "world drawn 83.1, warmed up 83.1");
    }

    #[test]
    fn nothing_passed_is_said_so() {
        assert_eq!(sentence(&[None; PHASES], 7), "nothing passed yet");
    }

    /// A phase out of order (a clock set back, a device made before the
    /// title's call was noted) gives no negative distance.
    #[test]
    fn distances_are_left_out_when_the_order_is_another() {
        let line = sentence(&at(&[(Phase::TitleDevice, 3000), (Phase::Device, 2800)]), 0);
        assert_eq!(line, "executable loaded and the title at its device call 3.0, host device ready 2.8");
    }

    #[test]
    fn the_world_is_a_thousand_draws_and_warm_with_nothing_queued() {
        let phases = |draws, making| reached(draws, making).collect::<Vec<_>>();
        assert!(phases(18.0, 0).is_empty());
        assert!(phases(999.9, 0).is_empty());
        assert_eq!(phases(1000.0, 5), [Phase::World]);
        assert_eq!(phases(5600.0, 0), [Phase::World, Phase::Warmed]);
    }

    #[test]
    fn file_times_are_counted_from_1601() {
        // 1970-01-01 and one second and a half after it.
        assert_eq!(from_file_time(116_444_736_000_000_000), Some(UNIX_EPOCH));
        assert_eq!(from_file_time(116_444_736_015_000_000), Some(UNIX_EPOCH + Duration::from_millis(1500)));
        assert_eq!(from_file_time(0), None);
    }

    /// A phase is noted the first time it is passed, and not again.
    #[test]
    fn a_phase_is_marked_once() {
        let marks = Marks::new();
        assert!(!marks.passed(Phase::Library));
        assert!(marks.first(Phase::Library, 4290));
        assert!(marks.passed(Phase::Library));
        assert!(!marks.first(Phase::Library, 9000));
        assert_eq!(marks.all()[Phase::Library as usize], Some(4290));
        // At the process's very first millisecond too.
        assert!(marks.first(Phase::TitleDevice, 0));
        assert!(marks.passed(Phase::TitleDevice));
        assert_eq!(marks.all()[Phase::TitleDevice as usize], Some(0));
        assert_eq!(marks.all()[Phase::World as usize], None);
    }

    /// The workers' last rest before the world is the one kept.
    #[test]
    fn the_last_rest_of_the_workers_before_the_world_is_kept() {
        let marks = Marks::new();
        marks.rest(4850);
        assert_eq!(marks.all()[Phase::EarlyMade as usize], Some(4850));
        marks.rest(15900);
        assert_eq!(marks.all()[Phase::EarlyMade as usize], Some(15900));
        // Once the world is drawn it stays.
        assert!(marks.first(Phase::World, 83100));
        marks.rest(291000);
        assert_eq!(marks.all()[Phase::EarlyMade as usize], Some(15900));
    }

    /// The system says when this process was created, and that was before now.
    #[cfg(windows)]
    #[test]
    fn the_process_was_created_before_now() {
        assert!(created().is_some_and(|t| t <= SystemTime::now()));
    }
}
