//! The once-a-second sweep a step a frame (`DILIH_SWEEP_SLICES=<ms>`; on by
//! default since 2026-12-03, 2 ms, tested in the pan bench AO113 and the live
//! A/B AO114; `=0` off: the whole sweep at once, as before).
//!
//! The sweep ([`super::sweep`]) runs on the submitting thread between two
//! submissions, all of it at once. In the pan bench (run AO107, 2026-12-03,
//! memory pressure on from 90 s) it took 15 to 27 ms a sweep on average and up
//! to 46 ms (one of 105 ms), nearly all of it in its first part: under memory
//! pressure every spare scratch chunk is let go ([`super::sparetrim`]), some
//! 125 chunks (80 MB) a sweep, about 0.15 ms each. The smoothness line put
//! "the once-a-second sweep" at 3 % of the time lost in frames over 100 ms.
//!
//! With the switch the sweep's steps ([`STEPS`], the same calls in the same
//! order) run one a frame (the title's presents; or 100 ms apart while it
//! presents none), a round of them at most once a second as before. The spare
//! chunks a round lets go are taken out of the pool and its counts at once, as
//! before, and dropped a few a frame: each slice drops them while it has run
//! for less than `<ms>`, and between rounds a slice does nothing else (one
//! chunk at least). With `DILIH_DROP_ASIDE=1` they go to that thread instead,
//! as before.
//!
//! Why this keeps what the sweep relies on: each step runs at a call of
//! [`super::sweep`], where nothing of ours is in the air and no list names what
//! is let go, as before; a chunk dropped some frames later than it was taken out
//! is named by no list (it was spare) and the card is done with it.
//!
//! A line every 10 s (`dilih_gpu::host::sweepslice`): rounds, slices, their
//! mean and longest time and the longest one's step, chunks dropped from the
//! carry and still carried.

use super::*;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

/// The sweep's steps.
pub(super) const STEPS: usize = 7;

/// What each step is called in the line.
const NAMES: [&str; STEPS] = [
    "the PC's memory and spare scratch chunks",
    "the card's scratch buffers",
    "texture and staging blocks",
    "the video memory book, the pipeline library, idle copies of title memory",
    "idle texture copies and staging buffers",
    "the governor and the memory lines",
    "idle lists and the housekeeping line",
];

/// A round starts at most this often.
const EVERY_MS: u64 = 1000;

/// While the title presents nothing, a slice runs at most this often.
const QUIET_MS: u64 = 100;

/// A slice's time with `DILIH_SWEEP_SLICES` unset.
const ON_BY_DEFAULT: Duration = Duration::from_millis(2);

/// The time a slice drops carried chunks for; `None`: off
/// (`DILIH_SWEEP_SLICES=<ms>`, 0.1 to 100; `=0` off). Unset, [`ON_BY_DEFAULT`];
/// in unit tests off, as before.
fn budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let default = (!cfg!(test)).then_some(ON_BY_DEFAULT);
        super::burypace::read_ms(std::env::var("DILIH_SWEEP_SLICES").ok().as_deref(), default)
    })
}

/// (`DILIH_ROOM_SLICE_MS=<ms>`, 0.1 to 100; unset or `0` off, as before) The
/// time a look of the room rule ([`crate::resource::let_go_idle`]) has; the
/// rest of its pass goes on at the next look, or between rounds a slice a
/// frame (the same copies in the same order). Read once.
pub(crate) fn room_slice() -> Option<Duration> {
    static SLICE: OnceLock<Option<Duration>> = OnceLock::new();
    *SLICE.get_or_init(|| super::burypace::read_ms(std::env::var("DILIH_ROOM_SLICE_MS").ok().as_deref(), None))
}

/// Whether the sweep runs a step a frame.
pub(super) fn on() -> bool {
    budget().is_some()
}

/// One step of the sweep. `memory` is the card's, read by step 2 for the
/// steps after it. `carry`: where the spare chunks let go are put for
/// dropping later; `None`, dropped at once (or aside, `DILIH_DROP_ASIDE`).
pub(super) fn step(step: usize, memory: &mut Option<[u64; 4]>, carry: Option<&mut Vec<(Chunk, u64)>>) {
    match step {
        0 => {
            #[cfg(feature = "diagnostics")]
            crate::book::check();
            crate::residency::refresh();
            if crate::residency::pressured() {
                // (`DILIH_TRIM_WHILE_CARRIED=0`; on, as before) No trim while chunks the last
                // one let go are still carried: they are not dropped yet, and a trim now
                // would let go of chunks the frames since took back (AO291's loop).
                static TRIM_WHILE_CARRIED: OnceLock<bool> = OnceLock::new();
                let trim_while_carried = *TRIM_WHILE_CARRIED.get_or_init(|| crate::switch::default_on("DILIH_TRIM_WHILE_CARRIED"));
                match carry {
                    Some(carry) if !carry.is_empty() && !trim_while_carried => {}
                    Some(carry) if !crate::drops::on() => sparetrim::trim_with(|gone| carry.extend(gone)),
                    _ => trim_spare_chunks(),
                }
            }
        }
        1 => recycle::sweep(),
        2 => {
            *memory = host().and_then(|h| h.video_memory());
            crate::pool::room(*memory);
        }
        3 => {
            vidbook::tick();
            crate::pipeline::trim_library();
            crate::shadow::let_go_idle();
        }
        4 => {
            crate::texture::let_go_idle();
            crate::resource::let_go_idle();
        }
        5 => {
            // (`DILIH_VRAM_GOVERNOR`) Slots no draw has shown for a while released
            // while the card is over its line, and the governor's line.
            crate::governor::tick(*memory);
            // (#70) The VRAM census line every 10 s, and while past the card's
            // budget the likely cause (testers' logs).
            crate::lowvram::census::tick(*memory);
            // The commit guard, idle ray-tracing spares, the memory-by-owner line.
            crate::lowvram::tick(*memory);
        }
        _ => {
            // (`DILIH_LIST_POOL_IDLE_S`) Idle host lists and their allocators.
            crate::list::let_go_idle_lists();
            // (`DILIH_SPARE_IDLE_S`) Spare send buffers and scratch chunks nothing took for a while.
            spareidle::sweep();
            // (`DILIH_SCRATCH_HELD_KEEP`) Spare chunks past the cap that nothing else holds now.
            heldscratch::sweep();
            // The housekeeping line, every five seconds.
            crate::resource::housekeeping();
        }
    }
}

/// What a slice does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slice {
    /// Runs this step (and drops carried chunks with the time left).
    Step(usize),
    /// Between rounds: drops carried chunks only.
    Drain,
}

/// When the steps run: one a frame, a round at most once a second.
#[derive(Debug)]
struct Plan {
    /// The step next; [`STEPS`]: between rounds.
    step: usize,
    /// When the round last began (ms).
    began: Option<u64>,
    /// The frame and the time (ms) of the last slice.
    last: Option<(u64, u64)>,
}

impl Plan {
    const fn new() -> Plan {
        Plan { step: STEPS, began: None, last: None }
    }

    /// The slice to run at frame `frame` at `now` (ms), if one is due:
    /// none in a frame that had one (unless [`QUIET_MS`] passed without a
    /// present), a new round [`EVERY_MS`] after the last one began, and
    /// between rounds a drain only while chunks are `carried`.
    fn next(&mut self, frame: u64, now: u64, carried: bool) -> Option<Slice> {
        if self.last.is_some_and(|(at, when)| at == frame && now < when + QUIET_MS) {
            return None;
        }
        let slice = if self.step < STEPS {
            Slice::Step(self.step)
        } else if self.began.is_none_or(|began| now >= began + EVERY_MS) {
            self.step = 0;
            self.began = Some(now);
            Slice::Step(0)
        } else if carried {
            Slice::Drain
        } else {
            return None;
        };
        if let Slice::Step(step) = slice {
            self.step = step + 1;
        }
        self.last = Some((frame, now));
        Some(slice)
    }
}

/// Drops chunks off the end of `carry` until `began` is `budget` old (one at
/// least if `one`); how many.
fn drain<T>(carry: &mut Vec<T>, began: Instant, budget: Duration, one: bool) -> u64 {
    let mut dropped = 0;
    while !carry.is_empty() && (began.elapsed() < budget || (one && dropped == 0)) {
        drop(carry.pop());
        dropped += 1;
    }
    dropped
}

/// The rounds' state.
struct Round {
    plan: Plan,
    memory: Option<[u64; 4]>,
    carry: Vec<(Chunk, u64)>,
}

static ROUND: Mutex<Round> = Mutex::new(Round { plan: Plan::new(), memory: None, carry: Vec::new() });

/// Since the last line: rounds, slices, their microseconds, the longest
/// one's, its step (+1; 0 a drain), chunks dropped, the most carried; when
/// the line was last said (ms).
static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// The sweep's turn ([`super::sweep`], with the switch): a slice if one is due.
pub(super) fn turn() {
    let Some(budget) = budget() else { return };
    let mut round = ROUND.lock().unwrap_or_else(|e| e.into_inner());
    // (`DILIH_ROOM_SLICE_MS`) A room-rule pass cut short goes on between rounds too.
    let carried = !round.carry.is_empty() || crate::resource::room_left();
    let Some(slice) = round.plan.next(crate::queue::presents_so_far(), now_ms(), carried) else {
        return;
    };
    let _held = crate::smooth::Held::new(crate::smooth::Stall::Sweep);
    let began = Instant::now();
    let Round { memory, carry, .. } = &mut *round;
    match slice {
        Slice::Step(at) => {
            step(at, memory, Some(carry));
            STATS[0].fetch_add(u64::from(at == 0), Ordering::Relaxed);
        }
        Slice::Drain => crate::resource::let_go_left(),
    }
    let most = carry.len() as u64;
    let dropped = drain(carry, began, budget, slice == Slice::Drain);
    let us = began.elapsed().as_micros() as u64;
    STATS[1].fetch_add(1, Ordering::Relaxed);
    STATS[2].fetch_add(us, Ordering::Relaxed);
    if us > STATS[3].fetch_max(us, Ordering::Relaxed) {
        STATS[4].store(match slice { Slice::Step(at) => at as u64 + 1, Slice::Drain => 0 }, Ordering::Relaxed);
    }
    STATS[5].fetch_add(dropped, Ordering::Relaxed);
    STATS[6].fetch_max(most, Ordering::Relaxed);
    let left = carry.len() as u64;
    drop(round);
    let now = now_ms();
    let last = STATS[7].load(Ordering::Relaxed);
    if now >= last + 10_000 && STATS[7].compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let taken: [u64; 7] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed));
        let room = room_slice().map(|slice| {
            let [cut, longest] = [0, 1].map(|i| crate::resource::ROOM_CUT[i].swap(0, Ordering::Relaxed));
            (slice, cut, longest)
        });
        tracing::info!("{}", line(budget, taken, left, room));
    }
}

/// The line of `taken` ([`STATS`]'s first seven) with `left` chunks carried
/// now; with `DILIH_ROOM_SLICE_MS`, its time, the room rule's passes cut short
/// and its longest look (microseconds).
fn line(budget: Duration, taken: [u64; 7], left: u64, room: Option<(Duration, u64, u64)>) -> String {
    let [rounds, slices, us, longest, at, dropped, most] = taken;
    let step = match at {
        0 => "dropping carried chunks only",
        at => NAMES[(at as usize - 1).min(STEPS - 1)],
    };
    let room = room.map_or(String::new(), |(slice, cut, longest)| {
        format!(
            "; the room rule (DILIH_ROOM_SLICE_MS={} ms) cut short {cut} times, its longest look {:.1} ms",
            slice.as_secs_f64() * 1e3,
            longest as f64 / 1e3
        )
    });
    format!(
        "the sweep a step a frame (DILIH_SWEEP_SLICES={} ms): {rounds} rounds, {slices} slices since the last line, {:.2} ms each, \
         the longest {:.1} ms ({step}); spare scratch chunks dropped {dropped} (the most carried at a slice {most}, carried now {left}){room}",
        budget.as_secs_f64() * 1e3,
        us as f64 / 1e3 / slices.max(1) as f64,
        longest as f64 / 1e3,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unset, 2 ms; `0` turns it off; a value is read in milliseconds.
    #[test]
    fn the_slices_are_on_unless_turned_off() {
        let read = |value| super::super::burypace::read_ms(value, Some(ON_BY_DEFAULT));
        assert_eq!(read(None), Some(Duration::from_millis(2)));
        assert_eq!(read(Some("0")), None);
        assert_eq!(read(Some("1.5")), Some(Duration::from_micros(1500)));
    }

    #[test]
    fn a_round_is_a_step_a_frame() {
        let mut plan = Plan::new();
        let mut got = Vec::new();
        for frame in 0..10 {
            // Several calls a frame: the first only.
            for call in 0..3 {
                let slice = plan.next(frame, 10 * frame + call, false);
                if call > 0 {
                    assert_eq!(slice, None);
                }
                got.extend(slice);
            }
        }
        let steps: Vec<Slice> = (0..STEPS).map(Slice::Step).collect();
        assert_eq!(got, steps, "one round, then nothing within the second");
        assert_eq!(plan.next(10, 999, false), None);
        assert_eq!(plan.next(11, 1000, false), Some(Slice::Step(0)), "the next round a second after the last began");
    }

    #[test]
    fn without_presents_a_slice_runs_every_tenth_of_a_second() {
        let mut plan = Plan::new();
        assert_eq!(plan.next(5, 0, false), Some(Slice::Step(0)));
        assert_eq!(plan.next(5, QUIET_MS - 1, false), None);
        assert_eq!(plan.next(5, QUIET_MS, false), Some(Slice::Step(1)));
    }

    #[test]
    fn between_rounds_carried_chunks_are_drained() {
        let mut plan = Plan::new();
        for frame in 0..STEPS as u64 {
            assert_eq!(plan.next(frame, frame, true), Some(Slice::Step(frame as usize)));
        }
        assert_eq!(plan.next(100, 100, true), Some(Slice::Drain));
        assert_eq!(plan.next(101, 101, false), None);
        assert_eq!(plan.next(102, 1000, true), Some(Slice::Step(0)), "a new round wins over a drain");
    }

    #[test]
    fn a_drain_stops_at_its_budget_and_drops_one_when_asked() {
        let mut carry: Vec<u32> = (0..100).collect();
        // A budget long gone: nothing, or one if asked.
        let long_ago = Instant::now() - Duration::from_millis(50);
        assert_eq!(drain(&mut carry, long_ago, Duration::from_millis(1), false), 0);
        assert_eq!(drain(&mut carry, long_ago, Duration::from_millis(1), true), 1);
        assert_eq!(carry.len(), 99);
        // Time enough: all of them.
        assert_eq!(drain(&mut carry, Instant::now(), Duration::from_secs(60), false), 99);
        assert!(carry.is_empty());
        assert_eq!(drain(&mut carry, Instant::now(), Duration::from_secs(60), true), 0);
    }

    #[test]
    fn a_drain_of_slow_drops_keeps_to_its_budget() {
        struct Slow;
        impl Drop for Slow {
            fn drop(&mut self) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let mut carry: Vec<Slow> = (0..50).map(|_| Slow).collect();
        let began = Instant::now();
        let dropped = drain(&mut carry, began, Duration::from_millis(5), true);
        // 5 ms of 2 ms drops: three, give or take the timer.
        assert!((1..=6).contains(&dropped), "{dropped}");
        assert!(began.elapsed() < Duration::from_millis(40), "{:?}", began.elapsed());
        assert_eq!(carry.len() as u64, 50 - dropped);
    }

    #[test]
    fn the_line_names_the_longest_slices_step() {
        let text = line(Duration::from_millis(2), [10, 80, 96_000, 3_100, 1, 1_250, 130], 4, None);
        assert_eq!(
            text,
            "the sweep a step a frame (DILIH_SWEEP_SLICES=2 ms): 10 rounds, 80 slices since the last line, 1.20 ms each, the longest \
             3.1 ms (the PC's memory and spare scratch chunks); spare scratch chunks dropped 1250 (the most carried at a slice 130, \
             carried now 4)"
        );
        assert!(line(Duration::from_millis(2), [0, 1, 500, 500, 0, 1, 1], 0, None).contains("(dropping carried chunks only)"));
        assert!(line(Duration::from_millis(2), [1, 1, 500, 500, 7, 0, 0], 0, None).contains("(idle lists and the housekeeping line)"));
        assert!(
            line(Duration::from_millis(2), [1, 1, 500, 500, 5, 0, 0], 0, Some((Duration::from_millis(4), 3, 4_200)))
                .ends_with("carried now 0); the room rule (DILIH_ROOM_SLICE_MS=4 ms) cut short 3 times, its longest look 4.2 ms")
        );
    }
}
