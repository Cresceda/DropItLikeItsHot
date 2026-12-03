//! Presents at an even beat (`DILIH_PRESENT_PACE`, on by default; `=0` turns it off): a
//! present that is ready early is held back, on a thread of its own, until
//! most of the usual time between presents has passed since the last one.
//!
//! Why. The title's own presents come at an even beat, but how much of the
//! next frame's work it submits ahead of our present differs from one frame
//! to the next, and our present is called when the submissions reach it: it
//! comes early after a frame with little in front of it and late after one
//! with much. The average frame rate is fine; the frames are not even. (A
//! measurement in another tree, a Ryzen 7 9800X3D with an RTX 4090 at
//! 1440p, driving: 76 % of frames 10 ms or more off the one before, the
//! 95th percentile interval 64 ms against a mean of 37 ms. Held back like
//! this: 16 %, 47 ms, the mean unchanged.) A frame-rate cap does not help:
//! it paces the title, which is paced already.
//!
//! What it does. The copy into the back buffer is sent where it always was,
//! among the submissions; only the Present call waits. The thread that
//! called it goes on meanwhile, so nothing is taken from the frame rate. A
//! present that comes while the one before it is still held shows that one
//! first, at once: at most one is ever held, and the back buffers keep
//! their turn.
//!
//! What it leaves alone: presents with frame generation or through either
//! upscaler's swap chain (they read the frame's tagged textures when
//! Present is called, and later submissions would have written them), and
//! `DILIH_PRESENT_SKIP`. Those are shown as they come.
//!
//! What it costs: a held frame reaches the screen up to three fifths of a
//! frame later than it could have.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Whether presents are paced (`DILIH_PRESENT_PACE`, on by default; `=0` turns it off; with `DILIH_AB`
/// naming it, on and off in turn).
pub(super) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_PRESENT_PACE") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_PRESENT_PACE"))
}

/// An interval longer than this is a break (a load, a menu), not a frame:
/// the beat starts again.
const BREAK_NS: f64 = 250e6;
/// The weight of each new interval in the beat.
const BLEND: f64 = 1.0 / 8.0;
/// A present is shown once this share of the beat has passed since the last
/// one: a little under all of it, so holds never add up.
const AIM: f64 = 0.97;
/// The longest hold, as a share of the beat.
const LONGEST: f64 = 0.6;
/// A shorter hold is not worth waking a thread for.
const SHORTEST_NS: f64 = 1e6;

/// The beat (ns, 0: none) after an interval of `interval` ns between two
/// presents being ready (`None`: the first).
fn next_beat(beat: f64, interval: Option<f64>) -> f64 {
    match interval {
        Some(i) if i > 0.0 && i < BREAK_NS => {
            if beat == 0.0 {
                i
            } else {
                beat + (i - beat) * BLEND
            }
        }
        _ => 0.0,
    }
}

/// How long (ns, 0: not at all) a present ready now is held, at `beat`, when
/// the last one was shown `since_shown` ns ago.
fn hold_ns(beat: f64, since_shown: Option<f64>) -> f64 {
    let Some(since) = since_shown else { return 0.0 };
    if beat <= 0.0 {
        return 0.0;
    }
    let hold = (beat * AIM - since).min(beat * LONGEST);
    if hold < SHORTEST_NS { 0.0 } else { hold }
}

/// A present held back: its title frame, and when it is to be shown.
#[derive(Clone, Copy)]
pub(super) struct Held {
    pub(super) frame: u64,
    pub(super) due: Instant,
}

/// One swap chain's pace.
#[derive(Default)]
pub(super) struct Pacer {
    /// When the last present was ready, and when one was last shown.
    ready_at: Option<Instant>,
    shown_at: Option<Instant>,
    /// The smoothed time between presents being ready, ns.
    beat: f64,
    held: Option<Held>,
    /// Since the last line: presents, held, ns held, held ones shown early
    /// because the next came.
    counts: [u64; 4],
    told: Option<Instant>,
}

impl Pacer {
    /// A present is ready at `now`: when it should be shown, if later.
    pub(super) fn ready(&mut self, now: Instant) -> Option<Instant> {
        let ns = |at: Option<Instant>| at.map(|at| now.saturating_duration_since(at).as_nanos() as f64);
        self.beat = next_beat(self.beat, ns(self.ready_at.replace(now)));
        self.counts[0] += 1;
        let hold = hold_ns(self.beat, ns(self.shown_at));
        (hold > 0.0).then(|| now + Duration::from_nanos(hold as u64))
    }

    /// Title frame `frame`'s present is held until `due`.
    pub(super) fn hold(&mut self, frame: u64, due: Instant, now: Instant) {
        self.held = Some(Held { frame, due });
        self.counts[1] += 1;
        self.counts[2] += due.saturating_duration_since(now).as_nanos() as u64;
    }

    /// The held present, if any.
    pub(super) fn held(&self) -> Option<Held> {
        self.held
    }

    /// The held present's frame, to be shown now (`early`: before it was due,
    /// because the next one came).
    pub(super) fn take(&mut self, early: bool) -> Option<u64> {
        let held = self.held.take()?;
        self.counts[3] += u64::from(early);
        Some(held.frame)
    }

    /// A present was handed to the swap chain at `now`; a line every 5 s
    /// while pacing is on or something was held.
    pub(super) fn shown(&mut self, now: Instant) {
        self.shown_at = Some(now);
        let told = *self.told.get_or_insert(now);
        if now.saturating_duration_since(told) < Duration::from_secs(5) || self.counts[0] == 0 {
            return;
        }
        self.told = Some(now);
        let [presents, held, ns, early] = std::mem::take(&mut self.counts);
        if held == 0 && !on() {
            return;
        }
        tracing::info!(
            "present pace (DILIH_PRESENT_PACE): {held} of {presents} presents held back in the last 5 s, {:.1} ms each on average, \
             {early} of them shown early when the next came; beat {:.1} ms",
            if held == 0 { 0.0 } else { ns as f64 / held as f64 / 1e6 },
            self.beat / 1e6,
        );
    }
}

/// When the pacing thread is next to look (`None`: when told).
static NEXT: (Mutex<Option<Instant>>, Condvar) = (Mutex::new(None), Condvar::new());

/// Has the pacing thread look at `due`; `false` if there is no such thread
/// (the present is then shown at once).
pub(super) fn wake_at(due: Instant) -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    let running = *RUNNING.get_or_init(|| std::thread::Builder::new().name("dilih-pace".into()).spawn(serve).is_ok());
    if running {
        *NEXT.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(due);
        NEXT.1.notify_one();
    }
    running
}

/// The pacing thread: shows each held present when it is due.
fn serve() {
    let (next, told) = &NEXT;
    loop {
        let due = {
            let mut next = next.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(due) = next.take() {
                    break due;
                }
                next = told.wait(next).unwrap_or_else(|e| e.into_inner());
            }
        };
        // (A plain sleep: on Windows it uses a high-resolution timer, where a
        // condition's time-out waits for the system timer's next tick.)
        let left = due.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            std::thread::sleep(left);
        }
        // Another was held meanwhile, for later: looked at again then (unless
        // a newer time was given already).
        if let Some(later) = super::made_host().and_then(|host| host.show_held()) {
            let mut next = next.lock().unwrap_or_else(|e| e.into_inner());
            if next.is_none() {
                *next = Some(later);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: f64 = 1e6;

    #[test]
    fn the_beat_starts_with_the_first_interval_and_forgets_breaks() {
        assert_eq!(next_beat(0.0, None), 0.0);
        assert_eq!(next_beat(0.0, Some(30.0 * MS)), 30.0 * MS);
        assert_eq!(next_beat(30.0 * MS, Some(38.0 * MS)), 31.0 * MS);
        assert_eq!(next_beat(30.0 * MS, Some(400.0 * MS)), 0.0);
        assert_eq!(next_beat(30.0 * MS, Some(0.0)), 0.0);
    }

    #[test]
    fn early_presents_are_held_and_late_ones_are_not() {
        let beat = 40.0 * MS;
        // No beat or nothing shown yet: at once.
        assert_eq!(hold_ns(0.0, Some(10.0 * MS)), 0.0);
        assert_eq!(hold_ns(beat, None), 0.0);
        // Ready 20 ms after the last was shown: up to 97 % of the beat.
        assert!((hold_ns(beat, Some(20.0 * MS)) - 18.8 * MS).abs() < 1e-3 * MS);
        // Past the beat, or within a millisecond of the aim: at once.
        assert_eq!(hold_ns(beat, Some(41.0 * MS)), 0.0);
        assert_eq!(hold_ns(beat, Some(38.5 * MS)), 0.0);
        // Never more than three fifths of the beat.
        assert_eq!(hold_ns(beat, Some(2.0 * MS)), 24.0 * MS);
    }

    /// Presents ready 25 and 50 ms apart in turn come out some 37.5 ms apart.
    #[test]
    fn alternating_frames_come_out_even() {
        let (mut beat, mut now, mut ready, mut shown) = (0.0, 0.0, None::<f64>, None::<f64>);
        let mut intervals = Vec::new();
        for n in 0..200 {
            now += if n % 2 == 0 { 25.0 * MS } else { 50.0 * MS };
            beat = next_beat(beat, ready.map(|at| now - at));
            ready = Some(now);
            let hold = hold_ns(beat, shown.map(|at| now - at));
            assert!(hold <= LONGEST * beat + 1.0, "{hold} {beat}");
            let at = now + hold;
            if n >= 40
                && let Some(before) = shown
            {
                intervals.push(at - before);
            }
            shown = Some(at);
        }
        let least = intervals.iter().copied().fold(f64::MAX, f64::min);
        let most = intervals.iter().copied().fold(0.0, f64::max);
        assert!(least > 35.0 * MS && most < 40.0 * MS, "{least} {most}");
    }

    #[test]
    fn a_pacer_holds_takes_and_counts() {
        let mut pacer = Pacer::default();
        let t0 = Instant::now();
        assert!(pacer.ready(t0).is_none());
        pacer.shown(t0);
        let t1 = t0 + Duration::from_millis(40);
        assert!(pacer.ready(t1).is_none(), "late against the beat it set");
        pacer.shown(t1);
        // 10 ms after: held to some 97 % of 40 ms after the last shown.
        let t2 = t1 + Duration::from_millis(10);
        let due = pacer.ready(t2).expect("held");
        assert!(due > t2 && due <= t2 + Duration::from_millis(29), "{:?}", due - t2);
        pacer.hold(7, due, t2);
        assert_eq!(pacer.held().map(|h| h.frame), Some(7));
        assert_eq!(pacer.take(true), Some(7));
        assert!(pacer.take(false).is_none());
        assert_eq!(pacer.counts[..2], [3, 1]);
        assert_eq!(pacer.counts[3], 1);
    }
}
