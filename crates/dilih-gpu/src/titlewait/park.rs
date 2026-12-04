//! The title's spins: what a thread does that yields (`Sleep(0)`,
//! `SwitchToThread`) again and again.
//!
//! The title's thread that its present depends on waits for our fences by
//! reading their value from memory in a loop with `Sleep(0)` (the profile
//! that showed it: run RS5, 98 % of a processor, all of it in that loop). Its
//! processor time looks like work and is a wait for us.
//!
//! - Counted always ([`Spin::gap`]): the time between two yields no more than
//!   [`TIGHT`] apart is spinning.
//! - `DILIH_SPIN_PARK=1` (off unless asked for): a thread that has spun for
//!   [`PARK_AFTER`] sleeps until any fence of ours moves, at most a
//!   millisecond, in place of its next yield: its core, and the core's other
//!   thread, are free for who it waits for. No move of a fence is missed: the
//!   count of moves is read when a yield returns, before the title looks at
//!   the value again, and a park that finds it changed returns at once. A
//!   spin on something else (a lock, a word the card writes) would be held up
//!   to a millisecond (two when the timer is late), so a thread whose parks
//!   run out [`MISSES`] times in a row is left alone for [`REST`].
//! - `DILIH_SPIN_PAUSE=<microseconds>` (live; 0 or unset: off; at most 1000): a thread that has
//!   spun for [`PARK_AFTER`] stays in the processor's pause instruction for that long after each
//!   yield, before the title looks again. One title thread yields about 25,000 times a frame and
//!   spins 27 ms of it on nothing of ours (AO198, AO199: "fences 0.0"), so it cannot be parked on a
//!   fence; paused, it leaves its core's other thread the core and makes fewer calls into Windows.
//!   The title sees the same from its yield, later by the pause: whatever it spins for is seen up
//!   to that much later. A spin shorter than [`PARK_AFTER`] is never paused.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// Yields no further apart than this are one spin.
pub(super) const TIGHT: Duration = Duration::from_micros(50);
/// How long a thread spins before it is parked.
const PARK_AFTER: Duration = Duration::from_micros(150);
/// Parks that ran out, in a row, before the thread is left alone.
const MISSES: u32 = 4;
/// For how long it is left alone.
const REST: Duration = Duration::from_millis(250);

/// `DILIH_SPIN_PARK=1`.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_SPIN_PARK").is_ok_and(|v| v.trim() == "1"))
}

/// `DILIH_SPIN_PAUSE`: microseconds, read per yield (each yield stands alone).
static PAUSE: crate::live::Switch = crate::live::Switch::new("DILIH_SPIN_PAUSE", pause_of);

/// 5 us unless set, since AO215 (2026-12-04, arm C against B): median frame 48.4 -> 46.5 ms, frames over 50 ms
/// 240 -> 181; 30 us was less good (arm D). `=0` off.
fn pause_of(text: Option<&str>) -> u64 {
    text.map_or(5, |_| crate::live::number(text))
}

/// The longest pause after one yield.
const PAUSE_MOST: u64 = 1000;

/// Times a fence of ours moved.
static MOVES: AtomicU32 = AtomicU32::new(0);

/// A fence of ours moved (its value is stored already): parked threads look again.
pub(crate) fn fence_moved() {
    if on() {
        MOVES.fetch_add(1, SeqCst);
        // SAFETY: the address of a static.
        unsafe { windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const MOVES).cast()) };
    }
}

/// One thread's spin.
#[derive(Clone, Copy, Default)]
pub(super) struct Spin {
    /// When its last yield returned, and when this spin began.
    last: Option<Instant>,
    began: Option<Instant>,
    /// [`MOVES`] when its last yield returned.
    seen: u32,
    misses: u32,
    rest_until: Option<Instant>,
}

impl Spin {
    /// A yield at `now`: the time since the last one if that was spinning.
    pub(super) fn gap(&mut self, now: Instant) -> Option<Duration> {
        let gap = self.last.map(|last| now.saturating_duration_since(last)).filter(|gap| *gap <= TIGHT);
        if gap.is_none() {
            self.began = Some(now);
        }
        gap
    }

    /// Whether the thread yielding at `now` has spun for [`PARK_AFTER`].
    fn long(&self, now: Instant) -> bool {
        self.began.is_some_and(|began| now.saturating_duration_since(began) >= PARK_AFTER)
    }

    /// Whether the thread yielding at `now` has spun long enough to be parked.
    fn parks(&self, now: Instant) -> bool {
        self.long(now) && self.rest_until.is_none_or(|until| now >= until)
    }

    /// (`DILIH_SPIN_PAUSE=pause`) How long the thread whose yield began at `now` pauses after it.
    fn pause(&self, now: Instant, pause: u64) -> Option<Duration> {
        (pause != 0 && self.long(now)).then(|| Duration::from_micros(pause.min(PAUSE_MOST)))
    }

    /// How a park ended at `now`: a fence had moved, or its time ran out.
    fn parked(&mut self, moved: bool, now: Instant) {
        self.misses = if moved { 0 } else { self.misses + 1 };
        if self.misses >= MISSES {
            self.misses = 0;
            self.rest_until = Some(now + REST);
        }
    }

    /// The yield returns at `now`.
    fn returns(&mut self, now: Instant) {
        self.last = Some(now);
        self.seen = MOVES.load(SeqCst);
    }
}

thread_local! {
    static SPIN: Cell<Spin> = const {
        Cell::new(Spin { last: None, began: None, seen: 0, misses: 0, rest_until: None })
    };
}

/// A yield of the title's: `real`, or a park in its place. `None`: parked.
pub(super) fn yielding<T>(real: impl FnOnce() -> T) -> Option<T> {
    let mut spin = SPIN.get();
    let now = Instant::now();
    if let Some(gap) = spin.gap(now) {
        super::add(super::Kind::Spin, gap.as_nanos() as u64);
    }
    let result = if on() && spin.parks(now) {
        let seen = spin.seen;
        // SAFETY: a static and a local of its size; returns at once if a fence moved since `seen`.
        // (A wait that runs out sets the last error, which a yield does not.)
        unsafe {
            use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
            let error = GetLastError();
            windows_sys::Win32::System::Threading::WaitOnAddress((&raw const MOVES).cast(), (&raw const seen).cast(), 4, 1);
            SetLastError(error);
        }
        let moved = MOVES.load(SeqCst) != seen;
        let after = Instant::now();
        spin.parked(moved, after);
        super::add(if moved { super::Kind::Fence } else { super::Kind::Wait }, (after - now).as_nanos() as u64);
        spin.returns(after);
        None
    } else {
        let result = real();
        let mut after = Instant::now();
        if let Some(pause) = spin.pause(now, PAUSE.get()) {
            let until = after + pause;
            while after < until {
                for _ in 0..8 {
                    std::hint::spin_loop();
                }
                after = Instant::now();
            }
        }
        super::add(super::Kind::Yield, (after - now).as_nanos() as u64);
        spin.returns(after);
        Some(result)
    };
    SPIN.set(spin);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: Duration = Duration::from_micros(1);

    #[test]
    fn close_yields_are_one_spin_and_a_pause_ends_it() {
        let t = Instant::now();
        let mut s = Spin::default();
        assert_eq!(s.gap(t), None);
        s.returns(t);
        assert_eq!(s.gap(t + 10 * US), Some(10 * US));
        assert!(!s.parks(t + 10 * US));
        s.returns(t + 10 * US);
        assert!(s.parks(t + 160 * US));
        // A longer pause: work between two yields, a new spin.
        assert_eq!(s.gap(t + 500 * US), None);
        assert!(!s.parks(t + 500 * US));
    }

    #[test]
    fn only_a_long_spin_is_paused_and_never_for_more_than_a_millisecond() {
        let t = Instant::now();
        let mut s = Spin::default();
        assert_eq!(s.gap(t), None);
        s.returns(t);
        // A short spin, and the switch off.
        assert_eq!(s.pause(t + 100 * US, 20), None);
        assert_eq!(s.pause(t + 200 * US, 0), None);
        assert_eq!(s.pause(t + 200 * US, 20), Some(20 * US));
        assert_eq!(s.pause(t + 200 * US, 50_000), Some(1000 * US));
        // Work between two yields: a new spin, not paused. (Unlike a park, a rest does not stop it.)
        assert_eq!(s.gap(t + 900 * US), None);
        assert_eq!(s.pause(t + 900 * US, 20), None);
        s.rest_until = Some(t + REST);
        assert_eq!(s.pause(t + 1100 * US, 20), Some(20 * US));
    }

    #[test]
    fn a_paused_yield_still_calls_the_titles_and_returns_its_result() {
        // On a thread of its own: the spin is the thread's.
        std::thread::spawn(|| {
            crate::live::set_for_test("DILIH_SPIN_PAUSE", Some("300"));
            let began = Instant::now();
            let (mut calls, mut longest) = (0, Duration::ZERO);
            // Yields close together: once the spin is long, each takes the pause.
            while began.elapsed() < Duration::from_millis(3) {
                calls += 1;
                let before = Instant::now();
                assert_eq!(yielding(|| calls), Some(calls));
                longest = longest.max(before.elapsed());
            }
            crate::live::set_for_test("DILIH_SPIN_PAUSE", None);
            assert!(longest >= 300 * US, "{longest:?}");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_thread_whose_parks_run_out_is_left_alone_for_a_while() {
        let t = Instant::now();
        let mut s = Spin { began: Some(t), ..Spin::default() };
        let now = t + 200 * US;
        for _ in 0..MISSES - 1 {
            s.parked(false, now);
        }
        // One that a fence ended starts the count again.
        s.parked(true, now);
        for _ in 0..MISSES - 1 {
            s.parked(false, now);
        }
        assert!(s.parks(now));
        s.parked(false, now);
        assert!(!s.parks(now));
        assert!(s.parks(now + REST));
    }
}
