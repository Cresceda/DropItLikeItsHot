//! How smooth the run is: a `smoothness:` line at info every 5 s
//! (`DILIH_SMOOTH_LINE`, on by default; `=0` off).
//!
//! A run is judged by its hitches as much as by its average. The frame log
//! (`crate::framelog`) lists every frame and takes long ones apart, column by
//! column, for whoever reads it; a run compared with another needs a few
//! numbers instead. So of the title's frames (from one frame wait to the
//! next, as the frame log counts them) the line gives, for its 5 s:
//!
//! * the frame rate, the median, 90th and 99th percentile and the worst frame;
//! * how many frames fell in each band of length (the bands add up over
//!   lines, so a script has the run's histogram from them);
//! * the slow frames (half as long again as the median and 10 ms more), the
//!   time they lost over the median, and what held them up: each counted wait
//!   by how much more of it lay in them than in a usual frame, the rest as
//!   "in none of these" (the title's own work, paging, a busy processor);
//!   and the hard page faults of the whole PC in them;
//! * every counted wait's total over the window, slow frames or not (a cost
//!   that comes once a second in frames not slow enough to be listed, as the
//!   sweep's, shows there);
//! * the worst frame's own first cause, and the window's (*top stall*);
//!
//! and over the frames of the last minute ([`LOWS_OVER`]; since the world
//! showed, if that is less) the *1 % low* and *0.1 % low*: the frame rate of
//! the slowest hundredth and thousandth of those frames, taken together. (Of
//! the hundred frames of one line's five seconds both would be the one worst
//! frame.)
//!
//! The waits come from totals that run in every build: the frame log's
//! (waits for pipelines, the title's present calls and fence waits, our
//! submit thread's waits for the card, the title's mapping calls, write
//! faults on guarded memory) and three of our own ([`held`]: the
//! once-a-second sweep, buffers made by the thread that asked for one, and
//! the dropping of retired objects). A total that sums threads can pass the
//! frame's length; it is counted up to that length.
//!
//! Cost: nothing while the line is not logged; with it, a clock read, a
//! dozen loads, one system call and a push per frame.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// What can hold a frame up, in the line's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Stall {
    /// Waits for host pipelines being made (`pipeline::make`).
    Pipeline,
    /// The title's present calls: it waits there for our submit thread.
    Present,
    /// Our submit thread waiting for the card.
    Card,
    /// The title waiting on a fence of its submissions.
    Fence,
    /// The title's memory mapping calls (`watch::title_memory_remapping`).
    Remap,
    /// Writes taken by the guards on title memory.
    Guard,
    /// The once-a-second sweep on the submitting thread (`host::sweep`).
    Sweep,
    /// Buffers made by the thread that asked, none being ready (`host::standby`).
    Alloc,
    /// Retired objects dropped by the thread that finished a submission (`host::bury`).
    Drops,
}

const REASONS: usize = 9;

impl Stall {
    /// Every reason, in the order of the totals.
    const ALL: [Stall; REASONS] = [
        Stall::Pipeline,
        Stall::Present,
        Stall::Card,
        Stall::Fence,
        Stall::Remap,
        Stall::Guard,
        Stall::Sweep,
        Stall::Alloc,
        Stall::Drops,
    ];

    /// What the line calls it.
    const fn name(self) -> &'static str {
        match self {
            Stall::Pipeline => "waits for pipelines",
            Stall::Present => "the title's present calls (waiting for our submit thread)",
            Stall::Card => "our submit thread waiting for the card",
            Stall::Fence => "the title's fence waits",
            Stall::Remap => "the title's memory mapping calls",
            Stall::Guard => "write faults on guarded memory",
            Stall::Sweep => "the once-a-second sweep",
            Stall::Alloc => "buffers made by the thread that asked",
            Stall::Drops => "dropping retired objects",
        }
    }

    /// Its name in the list of the window's totals.
    const fn short(self) -> &'static str {
        match self {
            Stall::Pipeline => "pipelines",
            Stall::Present => "present calls",
            Stall::Card => "card",
            Stall::Fence => "fences",
            Stall::Remap => "mapping calls",
            Stall::Guard => "guard faults",
            Stall::Sweep => "sweep",
            Stall::Alloc => "buffers made",
            Stall::Drops => "drops",
        }
    }

    /// Its place among the totals kept here ([`OWN`]), if it is one of them:
    /// the others are the frame log's.
    const fn own(self) -> Option<usize> {
        match self {
            Stall::Sweep => Some(0),
            Stall::Alloc => Some(1),
            Stall::Drops => Some(2),
            _ => None,
        }
    }
}

/// The totals of ours (microseconds since the start): sweep, buffers made, drops.
static OWN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `us` microseconds went to `why`, one of the three totals kept here
/// (the others are the frame log's and are fed there).
pub(crate) fn held(why: Stall, us: u64) {
    if let Some(i) = why.own() {
        OWN[i].fetch_add(us, Relaxed);
    }
}

/// Adds the time it lives to `why` ([`held`]).
pub(crate) struct Held(Instant, Stall);

impl Held {
    pub(crate) fn new(why: Stall) -> Held {
        Held(Instant::now(), why)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        held(self.1, self.0.elapsed().as_micros() as u64);
    }
}

/// Every reason's total now, in microseconds.
fn totals() -> [u64; REASONS] {
    use crate::framelog::{T, total};
    Stall::ALL.map(|why| match why {
        Stall::Pipeline => total(T::PipelineWaitUs),
        Stall::Present => total(T::PresentUs),
        Stall::Card => total(T::CardWaitUs),
        Stall::Fence => total(T::FenceWaitUs),
        Stall::Remap => total(T::RemapUs),
        Stall::Guard => total(T::GuardFaultNs) / 1000,
        Stall::Sweep | Stall::Alloc | Stall::Drops => why.own().map_or(0, |i| OWN[i].load(Relaxed)),
    })
}

/// How often a line is logged.
const EVERY: Duration = Duration::from_secs(5);
/// The lows are of the frames of this long: long enough for a thousandth of
/// them to be a frame or two, short enough to tell one stretch of a run from
/// the next.
const LOWS_OVER: Duration = Duration::from_secs(60);
/// Frames kept for the lows at most (a minute at 270 a second).
const RECENT: usize = 16_384;
/// The bands' upper edges, in milliseconds (the last band is open): one and
/// two refreshes of a 60 Hz screen, then 20, 15, 10, 5 and 2 frames a second.
const EDGES: [f32; 7] = [17.0, 34.0, 50.0, 67.0, 100.0, 200.0, 500.0];
const BANDS: usize = EDGES.len() + 1;

/// One frame: its length and how much of each wait lay in it (ms), and the
/// PC's hard page faults during it.
#[derive(Clone, Copy, Debug, Default)]
struct Frame {
    ms: f32,
    by: [f32; REASONS],
    hard: u32,
}

/// The `q` quantile of `sorted` (nearest rank; 0 of none).
fn quantile(sorted: &[f32], q: f64) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// The mean lengths of the slowest hundredth and of the slowest thousandth
/// of `lengths` (in any order; one frame each at least): what the "1 % low"
/// and the "0.1 % low" are the frame rates of. Zeros of none. Only the
/// slowest hundredth is put in order.
fn lows(mut lengths: Vec<f32>) -> (f32, f32) {
    let n = lengths.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let count = |share: f64| ((share * n as f64).ceil() as usize).clamp(1, n);
    let (hundredth, thousandth) = (count(0.01), count(0.001));
    lengths.select_nth_unstable_by(n - hundredth, f32::total_cmp);
    lengths[n - hundredth..].sort_unstable_by(f32::total_cmp);
    let slowest = &lengths[n - hundredth..];
    let mean = |of: &[f32]| (of.iter().map(|&ms| f64::from(ms)).sum::<f64>() / of.len() as f64) as f32;
    (mean(slowest), mean(&slowest[hundredth - thousandth..]))
}

/// Frames a second at `ms` a frame.
fn fps(ms: f32) -> f32 {
    if ms > 0.0 { 1000.0 / ms } else { 0.0 }
}

/// How many of `lengths` fall in each band ([`EDGES`]).
fn bands(lengths: impl Iterator<Item = f32>) -> [u32; BANDS] {
    let mut out = [0; BANDS];
    for ms in lengths {
        out[EDGES.iter().position(|&edge| ms < edge).unwrap_or(EDGES.len())] += 1;
    }
    out
}

/// Over how many milliseconds a frame is slow, the median being `median`:
/// half as long again, and 10 ms more at least.
fn slow_over(median: f32) -> f32 {
    (median * 1.5).max(median + 10.0)
}

/// What the slow frames of a window lost, and to what.
#[derive(Debug, Default, PartialEq)]
struct Blame {
    slow: u32,
    /// Their time over the median, ms.
    lost: f32,
    /// Per reason: its time in them over what a usual frame has of it, ms.
    by: [f32; REASONS],
    /// Of `lost`, what none of the reasons covers.
    other: f32,
    /// Hard faults in them, and in a usual frame.
    hard: u64,
    hard_usual: u32,
}

impl Blame {
    /// The reason that took most, with its ms; `None` if none took a millisecond.
    fn top(&self) -> Option<(usize, f32)> {
        let (i, ms) = self.by.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1))?;
        (ms >= 1.0).then_some((i, ms))
    }
}

/// The median of `values` (0 of none).
fn median_of(mut values: Vec<f32>) -> f32 {
    values.sort_unstable_by(f32::total_cmp);
    quantile(&values, 0.5)
}

/// A frame's waits over the usual frame's (`usual`), each counted up to the
/// frame's length.
fn excess(frame: &Frame, usual: &[f32; REASONS]) -> [f32; REASONS] {
    std::array::from_fn(|r| (frame.by[r].min(frame.ms) - usual[r]).max(0.0))
}

/// What a usual frame of `frames` has of each wait (the medians).
fn usual(frames: &[Frame]) -> [f32; REASONS] {
    std::array::from_fn(|r| median_of(frames.iter().map(|f| f.by[r].min(f.ms)).collect()))
}

/// The blame of `frames`' slow ones, the median length being `median` and
/// the usual frame's waits `usual` ([`usual`]).
fn blame(frames: &[Frame], median: f32, usual: &[f32; REASONS]) -> Blame {
    let over = slow_over(median);
    let mut out = Blame {
        hard_usual: median_of(frames.iter().map(|f| f.hard as f32).collect()) as u32,
        ..Blame::default()
    };
    for f in frames.iter().filter(|f| f.ms > over) {
        let lost = f.ms - median;
        let by = excess(f, usual);
        out.slow += 1;
        out.lost += lost;
        out.hard += u64::from(f.hard);
        // A frame's waits may overlap (two threads waiting at once): what
        // they cover of the frame's loss is at most that loss.
        let covered: f32 = by.iter().sum();
        let scale = if covered > lost && covered > 0.0 { lost / covered } else { 1.0 };
        for (sum, ms) in out.by.iter_mut().zip(by) {
            *sum += ms * scale;
        }
        out.other += (lost - covered).max(0.0);
    }
    out
}

/// The line of a window of `frames` that took `secs`, with the lengths of
/// the last minute's frames (`recent`, in any order).
fn line(frames: &[Frame], secs: f64, recent: Vec<f32>) -> String {
    let mut sorted: Vec<f32> = frames.iter().map(|f| f.ms).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    let median = quantile(&sorted, 0.5);
    let worst = frames.iter().copied().max_by(|a, b| a.ms.total_cmp(&b.ms)).unwrap_or_default();
    let counts = bands(sorted.iter().copied());
    let mut band_text = Vec::with_capacity(BANDS);
    for (i, n) in counts.iter().enumerate() {
        band_text.push(match i {
            0 => format!("under {:.0} ms {n}", EDGES[0]),
            i if i == EDGES.len() => format!("over {:.0} {n}", EDGES[i - 1]),
            i => format!("{:.0}-{:.0} {n}", EDGES[i - 1], EDGES[i]),
        });
    }
    let recent_frames = recent.len();
    let (low1, low01) = lows(recent);
    let usual = usual(frames);
    let blame = blame(frames, median, &usual);
    let mut causes: Vec<(usize, f32)> = blame.by.iter().copied().enumerate().filter(|c| c.1 >= 1.0).collect();
    causes.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut held: Vec<String> = causes.iter().map(|&(r, ms)| format!("{} {ms:.0} ms", Stall::ALL[r].name())).collect();
    if blame.other >= 1.0 {
        held.push(format!("in none of these (the title's own work, paging, a busy processor) {:.0} ms", blame.other));
    }
    let worst_by = excess(&worst, &usual);
    let worst_cause = worst_by.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1)).filter(|c| c.1 >= 1.0);
    let slow_text = if blame.slow == 0 {
        format!("no slow frames (over {:.0} ms)", slow_over(median))
    } else {
        format!(
            "{} slow frames (over {:.0} ms) lost {:.0} ms over the median, held up by: {}; hard page faults of the whole PC in them {} \
             ({} in a usual frame)",
            blame.slow,
            slow_over(median),
            blame.lost,
            if held.is_empty() { "nothing counted".to_owned() } else { held.join(", ") },
            blame.hard,
            blame.hard_usual,
        )
    };
    // Every counted wait over the whole window, slow frames or not: a cost
    // that comes once a second in frames that are not slow shows here.
    let sums: Vec<String> = Stall::ALL
        .iter()
        .enumerate()
        .map(|(r, why)| format!("{} {:.0}", why.short(), frames.iter().map(|f| f64::from(f.by[r])).sum::<f64>()))
        .collect();
    format!(
        "smoothness: {} frames in {secs:.1} s, {:.1} fps; frame ms: median {median:.0}, p90 {:.0}, p99 {:.0}, worst {:.0}{}; \
         1% low {:.1} fps ({low1:.0} ms), 0.1% low {:.1} fps ({low01:.0} ms) over the last minute's {recent_frames} frames; \
         by length: {}; {slow_text}; all counted waits in the window, ms (summed over threads): {}; top stall: {}",
        frames.len(),
        if secs > 0.0 { frames.len() as f64 / secs } else { 0.0 },
        quantile(&sorted, 0.9),
        quantile(&sorted, 0.99),
        worst.ms,
        match worst_cause {
            Some((r, ms)) => format!(" ({} {ms:.0} ms of it)", Stall::ALL[r].name()),
            None => String::new(),
        },
        fps(low1),
        fps(low01),
        band_text.join(", "),
        sums.join(", "),
        match blame.top() {
            Some((r, ms)) if ms >= blame.other => Stall::ALL[r].name().to_owned(),
            _ if blame.other >= 1.0 => "none of the counted waits".to_owned(),
            _ => "none".to_owned(),
        },
    )
}

struct State {
    /// The last frame's end, the totals and the PC's hard faults then.
    last: Option<(Instant, [u64; REASONS], u64)>,
    since: Instant,
    frames: Vec<Frame>,
    /// The last minute's frames ([`LOWS_OVER`]): when each ended, and its length (ms).
    recent: VecDeque<(Instant, f32)>,
    /// Whether the world had shown at the last frame.
    world: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Whether the line is made: the switch is on and info is logged here.
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_SMOOTH_LINE") && tracing::enabled!(tracing::Level::INFO))
}

/// A frame of the title ends (its frame wait began the next one): counted,
/// and every 5 s the line.
pub(crate) fn frame() {
    if !on() {
        return;
    }
    let now = Instant::now();
    let totals = totals();
    let hard = crate::framelog::hard_faults();
    let world = crate::frame::gameplay_ms().is_some();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = state.get_or_insert_with(|| State { last: None, since: now, frames: Vec::new(), recent: VecDeque::new(), world });
    if world && !state.world {
        // The lows are the world's: the frames of the menus and the loading
        // screens before it are not counted in them.
        state.recent.clear();
    }
    state.world = world;
    if let Some((then, before, hard_before)) = state.last.replace((now, totals, hard)) {
        // (Every gap is a frame, however long: a freeze of seconds is the
        // worst frame of all, not a break in the count.)
        let ms = now.saturating_duration_since(then).as_secs_f32() * 1e3;
        state.frames.push(Frame {
            ms,
            by: std::array::from_fn(|r| totals[r].saturating_sub(before[r]) as f32 / 1e3),
            hard: hard.saturating_sub(hard_before).min(u64::from(u32::MAX)) as u32,
        });
        state.recent.push_back((now, ms));
        while state.recent.len() > RECENT
            || state.recent.front().is_some_and(|&(at, _)| now.saturating_duration_since(at) > LOWS_OVER)
        {
            state.recent.pop_front();
        }
    }
    let elapsed = now.saturating_duration_since(state.since);
    if elapsed < EVERY {
        return;
    }
    state.since = now;
    let frames = std::mem::take(&mut state.frames);
    if frames.is_empty() {
        return;
    }
    let recent: Vec<f32> = state.recent.iter().map(|&(_, ms)| ms).collect();
    // (The stats panel's figures, F3: `crate::menu::panel`.)
    let mut sorted: Vec<f32> = frames.iter().map(|f| f.ms).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    let (low1, _) = lows(recent.clone());
    crate::menu::panel::note_smoothness(
        f64::from(quantile(&sorted, 0.99)),
        f64::from(sorted.last().copied().unwrap_or_default()),
        f64::from(fps(low1)),
    );
    tracing::info!("{}", line(&frames, elapsed.as_secs_f64(), recent));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ms: f32) -> Frame {
        Frame { ms, ..Frame::default() }
    }

    fn held_by(ms: f32, why: Stall, wait: f32) -> Frame {
        let mut f = frame(ms);
        f.by[why as usize] = wait;
        f
    }

    #[test]
    fn the_lows_are_the_slowest_frames_together() {
        // A thousand frames of 1 to 1,000 ms, in no order.
        let lengths: Vec<f32> = (1..=1000u32).map(|v| (v * 617 % 1000 + 1) as f32).collect();
        // The slowest hundredth (991 to 1,000) and the slowest thousandth (the one worst frame).
        assert_eq!(lows(lengths), (995.5, 1000.0));
        // A minute at 20 frames a second: the slowest twelve, and the slowest two.
        let minute: Vec<f32> = (1..=1200u32).map(|v| (v * 617 % 1200 + 1) as f32).collect();
        assert_eq!(lows(minute), (1194.5, 1199.5));
        // Fewer frames than a share takes one of: the worst still counts.
        assert_eq!(lows(vec![20.0, 40.0]), (40.0, 40.0));
        assert_eq!(lows(Vec::new()), (0.0, 0.0));
        assert_eq!(fps(50.0), 20.0);
        assert_eq!(fps(0.0), 0.0);
    }

    #[test]
    fn quantiles_take_the_nearest_rank() {
        let sorted: Vec<f32> = (1..=100).map(|v| v as f32).collect();
        assert_eq!(quantile(&sorted, 0.5), 50.0);
        assert_eq!(quantile(&sorted, 0.99), 99.0);
        assert_eq!(quantile(&sorted, 1.0), 100.0);
        assert_eq!(quantile(&[], 0.5), 0.0);
    }

    #[test]
    fn frames_fall_in_their_bands() {
        let counts = bands([5.0, 16.9, 17.0, 33.3, 48.0, 66.9, 99.0, 150.0, 499.0, 500.0, 4788.0].into_iter());
        assert_eq!(counts, [2, 2, 1, 1, 1, 1, 1, 2]);
        assert_eq!(counts.iter().sum::<u32>(), 11);
    }

    #[test]
    fn slow_is_half_as_long_again_and_10_ms_more_at_least() {
        assert_eq!(slow_over(48.0), 72.0);
        assert_eq!(slow_over(10.0), 20.0);
    }

    #[test]
    fn a_slow_frame_is_blamed_on_the_wait_that_grew_in_it() {
        // A usual frame has 5 ms of present calls; the slow one 5 ms of them
        // and 250 ms waiting for a pipeline.
        let mut frames: Vec<Frame> = (0..20).map(|_| held_by(48.0, Stall::Present, 5.0)).collect();
        let mut slow = held_by(300.0, Stall::Pipeline, 250.0);
        slow.by[Stall::Present as usize] = 5.0;
        slow.hard = 900;
        frames.push(slow);
        let b = blame(&frames, 48.0, &usual(&frames));
        assert_eq!(b.slow, 1);
        assert_eq!(b.lost, 252.0);
        assert_eq!(b.by[Stall::Pipeline as usize], 250.0);
        assert_eq!(b.by[Stall::Present as usize], 0.0, "no more of it than in a usual frame");
        assert_eq!(b.other, 2.0);
        assert_eq!(b.hard, 900);
        assert_eq!(b.top(), Some((Stall::Pipeline as usize, 250.0)));
    }

    #[test]
    fn waits_summed_over_threads_cover_no_more_than_the_frame_lost() {
        // Two threads waited 4.7 s each for one pipeline in a 4.8 s frame.
        let mut frames: Vec<Frame> = (0..10).map(|_| frame(50.0)).collect();
        let mut slow = held_by(4800.0, Stall::Pipeline, 9400.0);
        slow.by[Stall::Present as usize] = 4700.0;
        frames.push(slow);
        let b = blame(&frames, 50.0, &usual(&frames));
        assert_eq!(b.lost, 4750.0);
        let covered: f32 = b.by.iter().sum();
        assert!((covered - 4750.0).abs() < 0.5, "{covered}");
        assert_eq!(b.other, 0.0);
        // The pipeline's wait, counted up to the frame's length, is the larger share.
        assert!(b.by[Stall::Pipeline as usize] > b.by[Stall::Present as usize]);
    }

    #[test]
    fn a_window_with_no_slow_frame_blames_nothing() {
        let frames: Vec<Frame> = [46.0, 50.0, 48.0, 52.0, 47.0].map(frame).to_vec();
        let b = blame(&frames, 48.0, &usual(&frames));
        assert_eq!((b.slow, b.lost, b.top()), (0, 0.0, None));
        let text = line(&frames, 5.0, vec![46.0, 50.0, 48.0, 52.0, 47.0]);
        assert!(text.contains("no slow frames (over 72 ms)"), "{text}");
        assert!(text.ends_with("top stall: none"), "{text}");
    }

    #[test]
    fn the_line_names_the_worst_frame_and_the_top_stall() {
        let mut frames: Vec<Frame> = (0..99).map(|_| held_by(48.0, Stall::Present, 5.0)).collect();
        let mut slow = held_by(381.0, Stall::Remap, 60.0);
        slow.by[Stall::Pipeline as usize] = 250.0;
        frames.push(slow);
        let recent: Vec<f32> = frames.iter().map(|f| f.ms).collect();
        let text = line(&frames, 5.0, recent);
        assert!(text.starts_with("smoothness: 100 frames in 5.0 s, 20.0 fps; frame ms: median 48, p90 48, p99 48, worst 381 (waits for pipelines 250 ms of it);"), "{text}");
        // The slowest hundredth of 100 frames is the one worst frame.
        assert!(text.contains("1% low 2.6 fps (381 ms), 0.1% low 2.6 fps (381 ms) over the last minute's 100 frames"), "{text}");
        assert!(text.contains("by length: under 17 ms 0, 17-34 0, 34-50 99, 50-67 0, 67-100 0, 100-200 0, 200-500 1, over 500 0"), "{text}");
        assert!(
            text.contains(
                "1 slow frames (over 72 ms) lost 333 ms over the median, held up by: waits for pipelines 250 ms, the title's memory \
                 mapping calls 60 ms, in none of these (the title's own work, paging, a busy processor) 23 ms; hard page faults"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "all counted waits in the window, ms (summed over threads): pipelines 250, present calls 495, card 0, fences 0, \
                 mapping calls 60, guard faults 0, sweep 0, buffers made 0, drops 0; top stall:"
            ),
            "{text}"
        );
        assert!(text.ends_with("top stall: waits for pipelines"), "{text}");
    }

    #[test]
    fn time_in_no_counted_wait_is_said_so() {
        let mut frames: Vec<Frame> = (0..50).map(|_| frame(48.0)).collect();
        frames.push(frame(400.0));
        let text = line(&frames, 5.0, vec![48.0; 8]);
        assert!(text.contains("held up by: in none of these (the title's own work, paging, a busy processor) 352 ms"), "{text}");
        assert!(text.ends_with("top stall: none of the counted waits"), "{text}");
    }

    #[test]
    fn only_the_three_totals_kept_here_are_fed_here() {
        let before: [u64; 3] = std::array::from_fn(|i| OWN[i].load(Relaxed));
        held(Stall::Sweep, 7);
        held(Stall::Alloc, 11);
        held(Stall::Drops, 13);
        held(Stall::Pipeline, 1_000);
        let after: [u64; 3] = std::array::from_fn(|i| OWN[i].load(Relaxed));
        assert!(after[0] >= before[0] + 7 && after[1] >= before[1] + 11 && after[2] >= before[2] + 13);
        drop(Held::new(Stall::Sweep));
    }

    /// What the line costs the title's frame thread, which is why it may stay
    /// on: what is read at every frame, and a line with a full minute of
    /// frames behind it. (Said with `--nocapture`; the bounds are loose, for
    /// a busy PC and a build that is not optimised.)
    #[test]
    fn the_line_costs_little() {
        let began = Instant::now();
        let mut read = 0u64;
        for _ in 0..10_000 {
            read = read.wrapping_add(totals().iter().sum::<u64>()).wrapping_add(crate::framelog::hard_faults());
            read = read.wrapping_add(u64::from(Instant::now().elapsed().subsec_nanos()));
        }
        let a_frame_us = began.elapsed().as_secs_f64() * 1e6 / 10_000.0;
        let frames: Vec<Frame> = (0..300u32).map(|i| held_by(30.0 + (i % 37) as f32, Stall::Present, 4.0)).collect();
        let recent: Vec<f32> = (0..RECENT as u32).map(|i| 30.0 + (i * 617 % 97) as f32).collect();
        let mut a_line_ms = f64::MAX;
        for _ in 0..5 {
            let began = Instant::now();
            let text = line(&frames, 5.0, recent.clone());
            a_line_ms = a_line_ms.min(began.elapsed().as_secs_f64() * 1e3);
            assert!(text.contains("over the last minute's 16384 frames"), "{text}");
        }
        eprintln!("the smoothness line costs {a_frame_us:.2} us a frame and {a_line_ms:.2} ms a line here ({read})");
        assert!(a_frame_us < 200.0, "{a_frame_us} us a frame");
        assert!(a_line_ms < 250.0, "{a_line_ms} ms a line");
    }
}
