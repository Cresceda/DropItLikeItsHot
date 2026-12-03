//! Past the card's budget (`DILIH_VRAM_EVICT`, on by default; `=0` turns it
//! off): the layer gives memory back instead of leaving the driver to page.
//!
//! Once a second (the host's sweep, through `crate::pool::room`) the card's
//! use is compared with the budget the system gives (`QueryVideoMemoryInfo`:
//! CurrentUsage against Budget). When the use passes the budget the card is
//! "over" until it is back under 95 % of it ([`next`]); while over:
//! - the texture and page pools keep only their two empty blocks, parked
//!   blocks none, staging blocks one (`crate::pool::room`), as under the
//!   PC's memory pressure;
//! - the native-RT BLAS budget is cut to four fifths of the BLASes alive at
//!   each step ([`squeezed`]); the least recently named that no instance
//!   named in the last 120 frames go through the BLAS LRU (`crate::hwrt`),
//!   and are built again when named;
//! - the governor's slot release (`crate::governor`) already runs: the card
//!   is past its line.
//!
//! Each further 5 s over is a step deeper (at most [`DEEPEST`]): the BLAS cut
//! is taken again from what is alive then. Each change (over, deeper, under
//! again) is said once.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

const MB: u64 = 1 << 20;

/// Over again only under this share (percent) of the budget.
pub(crate) const UNDER_PERCENT: u64 = 95;
/// Milliseconds over before the next step.
pub(crate) const STEP_MS: u64 = 5_000;
/// The deepest step.
pub(crate) const DEEPEST: u32 = 3;

/// Where the card is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct State {
    /// 0: under the budget; else the step, from 1.
    pub(crate) level: u32,
    /// When the last step began (ms).
    pub(crate) since: u64,
}

/// A change of [`State`], to say and act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Over,
    Deeper(u32),
    Under,
}

/// The state after a look at `used` bytes of a `budget` at `now` (ms).
pub(crate) fn next(state: State, budget: u64, used: u64, now: u64) -> (State, Option<Change>) {
    if budget == 0 {
        return (state, None);
    }
    if state.level == 0 {
        return if used > budget { (State { level: 1, since: now }, Some(Change::Over)) } else { (state, None) };
    }
    if used < budget / 100 * UNDER_PERCENT {
        return (State::default(), Some(Change::Under));
    }
    if state.level < DEEPEST && now >= state.since + STEP_MS && used > budget {
        let level = state.level + 1;
        return (State { level, since: now }, Some(Change::Deeper(level)));
    }
    (state, None)
}

/// The BLAS budget at a step: four fifths of the BLAS bytes alive then, no
/// more than the budget without a step (`base`), no less than `floor`
/// (itself no more than `base`).
pub(crate) fn squeezed(base: u64, alive: u64, floor: u64) -> u64 {
    base.min(alive / 5 * 4).max(floor.min(base))
}

static STATE: Mutex<State> = Mutex::new(State { level: 0, since: 0 });
static OVER: AtomicBool = AtomicBool::new(false);
static LEVEL: AtomicU32 = AtomicU32::new(0);
/// Bumped at every change: a BLAS budget taken at a step is taken again.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Since the start: times over, deeper steps, the most past the budget (bytes).
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether the card is over its budget now (and the reaction is on).
pub(crate) fn over() -> bool {
    OVER.load(Relaxed)
}

/// The step (0: under).
pub(crate) fn level() -> u32 {
    LEVEL.load(Relaxed)
}

/// Bumped at every change.
pub(crate) fn generation() -> u64 {
    GENERATION.load(Relaxed)
}

/// Once a second: the card's budget and use (`memory`, `Host::video_memory`).
pub(crate) fn tick(memory: Option<[u64; 4]>) {
    let caps = super::caps();
    let Some([budget, used, ..]) = memory else { return };
    if !caps.evict {
        return;
    }
    let now = crate::host::now_ms();
    let change = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let (after, change) = next(*state, budget, used, now);
        *state = after;
        OVER.store(after.level > 0, Relaxed);
        LEVEL.store(after.level, Relaxed);
        change
    };
    if after_over(used, budget) {
        COUNTS[2].fetch_max(used - budget, Relaxed);
    }
    let Some(change) = change else { return };
    GENERATION.fetch_add(1, Relaxed);
    match change {
        Change::Over => {
            let n = COUNTS[0].fetch_add(1, Relaxed) + 1;
            tracing::warn!(
                "card memory over its budget: {} MB in use of {} MB (time {n} since the start; {} tier): empty texture, page and \
                 staging blocks let go, the BLAS budget cut to four fifths of the BLASes alive (the least recently named go), \
                 idle texture slots released; until under {UNDER_PERCENT} % (DILIH_VRAM_EVICT=0: none of it)",
                used / MB,
                budget / MB,
                caps.tier.name(),
            );
        }
        Change::Deeper(level) => {
            COUNTS[1].fetch_add(1, Relaxed);
            tracing::info!(
                "card memory still over its budget after {} s: {} MB in use of {} MB; step {level} of {DEEPEST}: the BLAS budget cut \
                 again to four fifths of what is alive",
                STEP_MS / 1000,
                used / MB,
                budget / MB,
            );
        }
        Change::Under => {
            tracing::info!(
                "card memory under {UNDER_PERCENT} % of its budget again: {} MB in use of {} MB; pools and the BLAS budget as \
                 before (since the start: over {} times, {} deeper steps, at most {} MB past the budget)",
                used / MB,
                budget / MB,
                COUNTS[0].load(Relaxed),
                COUNTS[1].load(Relaxed),
                COUNTS[2].load(Relaxed) / MB,
            );
        }
    }
}

fn after_over(used: u64, budget: u64) -> bool {
    budget > 0 && used > budget
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn over_once_past_the_budget_and_under_again_below_ninety_five_percent() {
        let budget = 7 * GB;
        let s = State::default();
        // Under: nothing.
        assert_eq!(next(s, budget, 6 * GB, 0), (s, None));
        assert_eq!(next(s, budget, budget, 0), (s, None), "at the budget is not past it");
        // Past it: over, step 1.
        let (s, c) = next(s, budget, budget + MB, 1_000);
        assert_eq!((s, c), (State { level: 1, since: 1_000 }, Some(Change::Over)));
        // Between 95 % and the budget: still over, no change (no flapping).
        assert_eq!(next(s, budget, budget / 100 * 96, 2_000), (s, None));
        // Under 95 %: under.
        assert_eq!(next(s, budget, budget / 100 * 94, 3_000), (State::default(), Some(Change::Under)));
    }

    #[test]
    fn five_seconds_over_is_a_step_deeper_up_to_the_deepest() {
        let budget = 7 * GB;
        let used = budget + GB;
        let (mut s, _) = next(State::default(), budget, used, 0);
        assert_eq!(next(s, budget, used, STEP_MS - 1), (s, None));
        for level in 2..=DEEPEST {
            let now = s.since + STEP_MS;
            let (after, c) = next(s, budget, used, now);
            assert_eq!(c, Some(Change::Deeper(level)));
            assert_eq!(after, State { level, since: now });
            s = after;
        }
        assert_eq!(next(s, budget, used, s.since + 10 * STEP_MS), (s, None), "no step past the deepest");
        // Over but back at the budget or under it: no step deeper.
        let (s, _) = next(State::default(), budget, used, 0);
        assert_eq!(next(s, budget, budget, STEP_MS), (s, None));
    }

    #[test]
    fn no_budget_known_changes_nothing() {
        let s = State { level: 2, since: 5 };
        assert_eq!(next(s, 0, GB, 100_000), (s, None));
    }

    #[test]
    fn the_blas_cut_is_four_fifths_of_what_is_alive_within_its_bounds() {
        // 8 GB card: budget 448 MB, 400 MB alive: 320 MB.
        assert_eq!(squeezed(448 * MB, 400 * MB, 128 * MB), 320 * MB);
        // Little alive: no less than the floor.
        assert_eq!(squeezed(448 * MB, 100 * MB, 128 * MB), 128 * MB);
        // More alive than the budget: no more than the budget.
        assert_eq!(squeezed(448 * MB, 1000 * MB, 128 * MB), 448 * MB);
        // A floor over the budget is the budget.
        assert_eq!(squeezed(100 * MB, 50 * MB, 128 * MB), 100 * MB);
    }
}
