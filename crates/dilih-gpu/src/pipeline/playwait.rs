//! In play a frame need not stand still for a host pipeline being made:
//! `DILIH_PLAY_WAIT_MS=<ms>` holds a wait to that long once the world plays
//! (30 is the value meant), and `DILIH_WAIT_ONCE=1` does not wait a second
//! time for a pipeline that outlasted a wait. Both are off unless given:
//! unset, every wait is as it was. Both are live (`DILIH_LIVE_FILE`). They
//! have not run in the title yet. Run AO218 (owner driving): four frames of
//! 1.9 to 4.2 s, each a compute pipeline no earlier run had used, its
//! dispatch waiting its ten seconds while compiles waited for memory.
//!
//! A first use waits for its pipeline within a budget per frame
//! ([`super::make`]): half a second, 20 ms as the launcher sets it, and ten
//! seconds for passes over the screen, among which the launcher counts every
//! compute pipeline and every colour draw over a depth pass
//! (`DILIH_COMPUTE_FIRST`, `DILIH_COLOUR_FIRST`). Those budgets are for the
//! world's first frames, where a pass that runs once must not be lost. In
//! play they are hitches:
//!
//! * run AO15a (2026-12-02), 390 s in: three compute pipelines no earlier run
//!   had used, compiled one after the other (memory was short, so compiles
//!   were admitted one at a time, some 2.2 s each), and the frame that first
//!   used them waited 4.7 s of its ten: one frame of 4,788 ms, the worst of
//!   the run by a factor of twelve;
//! * the same run, 226 to 241 s in: one pipeline took fifteen seconds to
//!   come, and every frame of those fifteen seconds waited for it again,
//!   9 to 12 ms of each (2.8 s in all), though the first wait had shown it
//!   would not be there in time.
//!
//! With the switches, once the world plays ([`in_play`]: the gameplay clock
//! has run for [`PLAY_AFTER_MS`], the last frame presented was one of the
//! world's, not a menu or a loading screen, and no more than [`PENDING_MOST`]
//! pipelines are waiting to be made):
//!
//! * `DILIH_PLAY_WAIT_MS`: a wait takes the play budget at most. A pipeline
//!   the library holds loads in a few milliseconds and is still there in
//!   time; one that has to be compiled has its draws left out until it is
//!   made, as any pipeline past its budget always had;
//! * `DILIH_WAIT_ONCE`: a pipeline that was waited for and did not come in
//!   time is not waited for in later frames; its draws are left out until it
//!   is made.
//!
//! What a draw left out looks like, which is why both are off until a run
//! has shown them: the draw is not sent to the host at all. A colour draw
//! over a depth pass (the `DILIH_COLOUR_FIRST` kind) leaves its object in
//! depth with nothing written to the colour targets: a black silhouette. Any
//! other draw is geometry missing from its pass. A compute dispatch (the
//! `DILIH_COMPUTE_FIRST` kind) does not run: what it writes stays as it was,
//! and if it is a skinning pass its characters stay unposed. Each lasts
//! until the pipeline is made: some frames for a driver compile, seconds
//! when compiles wait for memory. Without the switches the frame stands
//! still for that time instead.
//!
//! True passes over the screen (no vertex input, no depth) and the confirmed
//! bake producers keep their long budget in play too: the title runs them
//! once, and one lost is lost for good. The first frame after a loading
//! screen is not "in play" for any pipeline, for the same reason. And while
//! a cache fills (a first run after a change of the translator or the
//! driver: hundreds of pipelines waiting, the caption counting them down)
//! nothing changes either: there the launcher's waits are what fills the
//! picture, and a frame is slow whichever way.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// How long the gameplay clock has run before waits are held to the play
/// budget: the world's first seconds draw with pipelines no frame has asked
/// for yet, and what they fill once (lighting tables, bakes) must be there.
const PLAY_AFTER_MS: u64 = 10_000;
/// Draws between two presents from which the frame presented was the world's.
const WORLD_DRAWS: u64 = 500;
/// Pipelines waiting to be made up to which the world plays: the stragglers
/// met while playing (run AO15a: one to four at a time) and a new part of
/// town (some tens). More is a cache being filled (the world's first frame
/// on an empty one wants over 1,200), which keeps the budgets of loading.
const PENDING_MOST: u64 = 64;

/// The play budget of what `DILIH_PLAY_WAIT_MS` holds (`None`: unset):
/// milliseconds (0: no wait at all in play); unset, `off`, or anything that
/// is not a number: none, the budgets stay as they are.
fn parse(set: Option<&str>) -> Option<Duration> {
    set?.trim().parse::<u64>().ok().map(Duration::from_millis)
}

/// `DILIH_PLAY_WAIT_MS` as its live value: the milliseconds, or `u64::MAX` for none.
fn read_play(text: Option<&str>) -> u64 {
    parse(text).map_or(u64::MAX, |b| b.as_millis() as u64)
}

/// Live (`DILIH_LIVE_FILE`), read at each wait: a frame half under the old
/// budget and half under the new only waits one of them per pipeline.
static PLAY: crate::live::Switch = crate::live::Switch::new("DILIH_PLAY_WAIT_MS", read_play);
/// Live as [`PLAY`]: a pipeline marked outlasted under either value is only
/// skipped while the switch is on.
static ONCE: crate::live::Switch = crate::live::Switch::new("DILIH_WAIT_ONCE", crate::live::set_not_zero);

/// The most a wait takes of a frame in play (`DILIH_PLAY_WAIT_MS`); `None`: as before.
fn play_budget() -> Option<Duration> {
    static SAID: OnceLock<()> = OnceLock::new();
    let budget = match PLAY.get() {
        u64::MAX => None,
        ms => Some(Duration::from_millis(ms)),
    };
    SAID.get_or_init(|| {
        tracing::info!(
            millis = ?budget.map(|b| b.as_millis()),
            once = once(),
            "host pipeline waits in play: held to this long a frame (DILIH_PLAY_WAIT_MS=<ms>; unset: the budgets of loading), and a              pipeline that outlasted a wait not waited for again (DILIH_WAIT_ONCE=1; unset: waited for in every frame); both live"
        );
    });
    budget
}

/// Whether a pipeline that outlasted a wait in play is left alone after it
/// (`DILIH_WAIT_ONCE=1`; off unless given).
fn once() -> bool {
    ONCE.on()
}

/// Whether the world plays: its clock started `gameplay_ms` ago (`None`: it
/// has not shown yet), the frame last presented drew `frame_draws`, and
/// `pending` pipelines are waiting to be made.
fn playing(gameplay_ms: Option<u64>, frame_draws: u64, pending: u64) -> bool {
    gameplay_ms.is_some_and(|ms| ms >= PLAY_AFTER_MS) && frame_draws >= WORLD_DRAWS && pending <= PENDING_MOST
}

/// Whether waits are those of play now, with `pending` pipelines waiting to
/// be made: never with both switches off.
pub(super) fn in_play(pending: u64) -> bool {
    (play_budget().is_some() || once()) && playing(crate::frame::gameplay_ms(), crate::frame::last_frame_draws(), pending)
}

/// The budget of a wait whose budget is `normal` otherwise: in play, the
/// play budget if that is less (`play`: [`play_budget`]), unless the
/// pipeline keeps its long one (`kept_long`: a true pass over the screen or
/// a bake producer).
fn budget_of(normal: Duration, kept_long: bool, in_play: bool, play: Option<Duration>) -> Duration {
    match play {
        Some(play) if in_play && !kept_long => normal.min(play),
        _ => normal,
    }
}

/// [`budget_of`] with the switch's budget; counts a wait it shortened.
pub(super) fn budget(normal: Duration, kept_long: bool, in_play: bool) -> Duration {
    let budget = budget_of(normal, kept_long, in_play, play_budget());
    if budget < normal {
        COUNTS[SHORTENED].fetch_add(1, Relaxed);
    }
    budget
}

/// Whether a wait is left out: in play, with [`once`], for a pipeline that
/// outlasted a wait before (`outlasted`). A true pass over the screen
/// (`kept_long`) is waited for every time.
fn left_out(in_play: bool, once: bool, outlasted: bool, kept_long: bool) -> bool {
    in_play && once && outlasted && !kept_long
}

/// [`left_out`] with the switch; counts a wait left out.
pub(super) fn skip(in_play: bool, outlasted: bool, kept_long: bool) -> bool {
    let skip = left_out(in_play, once(), outlasted, kept_long);
    if skip {
        COUNTS[SKIPPED].fetch_add(1, Relaxed);
    }
    skip
}

/// A wait in play ended without its pipeline, for the first time for it.
pub(super) fn outlasted() {
    COUNTS[OUTLASTED].fetch_add(1, Relaxed);
}

const SHORTENED: usize = 0;
const SKIPPED: usize = 1;
const OUTLASTED: usize = 2;
/// Since the start: waits held to the play budget, waits left out, pipelines
/// that outlasted a wait in play; and what the last line said of them.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static SAID: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The line, when something was counted since the last one, every five
/// seconds at most: called by the host's sweep (`pipeline::trim_library`),
/// once a second.
pub(super) fn say() {
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    let at = crate::host::now_ms();
    if at < LAST_MS.load(Relaxed) + 5_000 {
        return;
    }
    let now: [u64; 3] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let before: [u64; 3] = std::array::from_fn(|i| SAID[i].load(Relaxed));
    if now == before {
        return;
    }
    LAST_MS.store(at, Relaxed);
    for (said, now) in SAID.iter().zip(now) {
        said.store(now, Relaxed);
    }
    tracing::info!("{}", line(now, std::array::from_fn(|i| now[i].saturating_sub(before[i]))));
}

fn line([shortened, skipped, outlasted]: [u64; 3], [more_shortened, more_skipped, more_outlasted]: [u64; 3]) -> String {
    format!(
        "host pipeline waits in play, since the start: {shortened} held to the play budget (DILIH_PLAY_WAIT_MS; {more_shortened} since \
         the last line), {outlasted} pipelines outlasted a wait ({more_outlasted} new) and {skipped} waits for them were left out after \
         it (DILIH_WAIT_ONCE; {more_skipped} since the last line): their draws are dropped until they are made"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(non_snake_case)]
    fn MS(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn the_switch_is_off_unless_it_holds_milliseconds() {
        assert_eq!(parse(None), None, "unset: the budgets stay as they are");
        assert_eq!(parse(Some("30")), Some(MS(30)));
        assert_eq!(parse(Some(" 0 ")), Some(Duration::ZERO), "no wait in play");
        assert_eq!(parse(Some("off")), None);
        assert_eq!(parse(Some("-1")), None);
    }

    #[test]
    fn both_switches_change_while_the_title_runs() {
        let set = |name, text| crate::live::set_for_test(name, text);
        set("DILIH_PLAY_WAIT_MS", None);
        set("DILIH_WAIT_ONCE", None);
        assert_eq!(play_budget(), None, "unset: the budgets of loading");
        assert!(!once());
        set("DILIH_PLAY_WAIT_MS", Some("20"));
        set("DILIH_WAIT_ONCE", Some("1"));
        assert_eq!(play_budget(), Some(MS(20)));
        assert!(once());
        set("DILIH_PLAY_WAIT_MS", Some("0"));
        assert_eq!(play_budget(), Some(Duration::ZERO), "no wait at all in play");
        set("DILIH_PLAY_WAIT_MS", Some("off"));
        set("DILIH_WAIT_ONCE", Some("0"));
        assert_eq!(play_budget(), None);
        assert!(!once());
        set("DILIH_PLAY_WAIT_MS", None);
        set("DILIH_WAIT_ONCE", None);
    }

    #[test]
    fn the_world_plays_some_seconds_after_it_showed_with_few_pipelines_waiting() {
        assert!(!playing(None, 9_000, 0), "the world has not shown");
        assert!(!playing(Some(9_999), 9_000, 0), "its first seconds");
        assert!(playing(Some(10_000), 9_000, 0));
        assert!(!playing(Some(600_000), 3, 0), "a loading screen was the last frame presented");
        assert!(playing(Some(600_000), 500, 3), "a few stragglers");
        assert!(playing(Some(600_000), 500, 64));
        assert!(!playing(Some(600_000), 9_000, 65), "a cache being filled keeps the budgets of loading");
        assert!(!playing(Some(600_000), 9_000, 1_300));
    }

    #[test]
    fn waits_in_play_take_the_play_budget_at_most() {
        let play = Some(MS(30));
        // The launcher's compute and colour pipelines: ten seconds while loading, 30 ms in play.
        assert_eq!(budget_of(MS(10_000), false, false, play), MS(10_000));
        assert_eq!(budget_of(MS(10_000), false, true, play), MS(30));
        // An ordinary pipeline's 20 ms is under the play budget already; half a second is not.
        assert_eq!(budget_of(MS(20), false, true, play), MS(20));
        assert_eq!(budget_of(MS(500), false, true, play), MS(30));
        // A true pass over the screen keeps its budget.
        assert_eq!(budget_of(MS(10_000), true, true, play), MS(10_000));
        // Off: as before.
        assert_eq!(budget_of(MS(10_000), false, true, None), MS(10_000));
        // 0: no wait at all in play.
        assert_eq!(budget_of(MS(10_000), false, true, Some(Duration::ZERO)), Duration::ZERO);
    }

    #[test]
    fn a_pipeline_that_outlasted_a_wait_is_left_alone_in_play() {
        assert!(left_out(true, true, true, false));
        assert!(!left_out(true, true, false, false), "its first wait");
        assert!(!left_out(false, true, true, false), "while loading every frame waits");
        assert!(!left_out(true, false, true, false), "without DILIH_WAIT_ONCE=1");
        assert!(!left_out(true, true, true, true), "a pass that runs once is waited for");
    }

    #[test]
    fn the_line_counts_what_was_held_and_left_out() {
        let text = line([12, 340, 3], [2, 40, 1]);
        assert!(text.starts_with("host pipeline waits in play, since the start: 12 held to the play budget (DILIH_PLAY_WAIT_MS; 2 since"), "{text}");
        assert!(text.contains("3 pipelines outlasted a wait (1 new) and 340 waits for them were left out after it (DILIH_WAIT_ONCE; 40 since"), "{text}");
    }
}
