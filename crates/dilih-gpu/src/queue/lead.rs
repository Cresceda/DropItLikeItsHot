//! Who waits for whom, frame by frame: the title at its present for our
//! thread, or our thread for the title's next call (the line "overlap, per
//! frame that drew", beside "our thread stood, per frame").
//!
//! Why a meter of its own. The lines of [`super::behind`] give sums of a
//! second, over all frames of it. A run's median of them mixes the menu and
//! the loads in: there the title presents every 16 ms with three
//! submissions, our thread has nothing to do, and "stood with nothing in it"
//! reads 16 ms a frame. (Run AO174: 68 such seconds at 15.9 ms, 164 seconds
//! of the game at 1.0 ms, median 0.4; read together the run's median said
//! our thread idles 15.6 ms a frame behind a title that waits 16 ms for it,
//! which no frame of the game did.) Here every frame is kept by itself, a
//! frame with few submissions is left out, and what is told is the median
//! frame of the rest.
//!
//! A frame here is what lies between two returns of the title's present
//! call: the wait in the present that ends it, and what our thread worked
//! and stood between the two. Our thread is up to a frame behind the title,
//! so its figures are those of the frame it prepared meanwhile, not of the
//! one the title recorded; over frames of the same kind that is the same.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A frame with fewer submissions than this did not draw the game (a menu,
/// a load, a video: 3 a frame; the game: 18 and more).
const DREW: u64 = 8;

/// Sums since the start, microseconds but for the last: our thread stood
/// with nothing in the line, stood at something else (lists still being
/// translated, a wait), worked; submissions the title made.
static TOTAL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const EMPTY: usize = 0;
const HELD: usize = 1;
const WORKED: usize = 2;
const RUNS: usize = 3;

/// One frame of the title's.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Frame {
    /// The title's present call waited this long for our thread, us.
    pub(super) wait: u64,
    /// Our thread stood with nothing in the line, us.
    pub(super) empty: u64,
    /// Our thread stood at lists being translated or at a wait, us.
    pub(super) held: u64,
    /// Our thread worked, us.
    pub(super) worked: u64,
    /// Submissions the title made.
    pub(super) runs: u64,
}

/// The frames since the last line, and the sums at the last present.
static FRAMES: Mutex<(Vec<Frame>, [u64; 4])> = Mutex::new((Vec::new(), [0; 4]));

/// Frames kept for one line at most (a line a second; more means nobody
/// asks for lines).
const KEPT: usize = 4096;

/// Our thread stood `us` microseconds, with nothing in the line (`empty`)
/// or at something in it.
pub(super) fn stood(empty: bool, us: u64) {
    TOTAL[if empty { EMPTY } else { HELD }].fetch_add(us, Relaxed);
}

/// Our thread worked `us` microseconds.
pub(super) fn worked(us: u64) {
    TOTAL[WORKED].fetch_add(us, Relaxed);
}

/// The title made a submission.
pub(super) fn submitted() {
    TOTAL[RUNS].fetch_add(1, Relaxed);
}

/// The title's present call returns after waiting `wait` microseconds: a
/// frame ends.
pub(super) fn presented(wait: u64) {
    let now: [u64; 4] = std::array::from_fn(|i| TOTAL[i].load(Relaxed));
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let last = std::mem::replace(&mut frames.1, now);
    if frames.0.len() < KEPT {
        frames.0.push(frame_of(wait, last, now));
    }
}

fn frame_of(wait: u64, last: [u64; 4], now: [u64; 4]) -> Frame {
    let since = |i: usize| now[i].saturating_sub(last[i]);
    Frame { wait, empty: since(EMPTY), held: since(HELD), worked: since(WORKED), runs: since(RUNS) }
}

/// Who a frame waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pace {
    /// The title waits at its present: our thread (or what it waits for)
    /// sets the pace, and the title has time to spare.
    Ours,
    /// Our thread waits for the title's next call: the title sets the pace.
    Titles,
    /// Neither waits a millisecond for the other.
    Neither,
    /// Both wait, each about as long: they take turns (in series).
    Turns,
}

impl Pace {
    fn text(self) -> &'static str {
        match self {
            Pace::Ours => "our thread sets the pace (the title waits for it; a longer line cannot help)",
            Pace::Titles => "the title sets the pace (our thread waits for its next call)",
            Pace::Neither => "neither waits for the other",
            Pace::Turns => "they take turns: each waits for the other (DILIH_SUBMIT_FRAMES=2 lets them overlap)",
        }
    }
}

/// What a line tells of the frames that drew: medians, in microseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Told {
    /// Frames that drew, and frames left out.
    pub(super) drew: usize,
    pub(super) left_out: usize,
    pub(super) wait: u64,
    pub(super) wait_p90: u64,
    pub(super) wait_most: u64,
    pub(super) empty: u64,
    pub(super) held: u64,
    pub(super) worked: u64,
    pub(super) pace: Pace,
}

/// The `share` quantile (0 to 1) of `values`; 0 of none.
fn quantile(values: &mut [u64], share: f64) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let at = ((values.len() - 1) as f64 * share).round() as usize;
    values[at.min(values.len() - 1)]
}

/// Who waits, from the median wait of the title and of our thread (us): a
/// wait under a millisecond is none; one over twice the other is the only
/// one.
pub(super) fn pace(wait: u64, empty: u64) -> Pace {
    const SOME: u64 = 1000;
    match (wait >= SOME, empty >= SOME) {
        (false, false) => Pace::Neither,
        (true, false) => Pace::Ours,
        (false, true) => Pace::Titles,
        (true, true) if wait > 2 * empty => Pace::Ours,
        (true, true) if empty > 2 * wait => Pace::Titles,
        (true, true) => Pace::Turns,
    }
}

/// What `frames` tell; `None` if none of them drew.
pub(super) fn tell(frames: &[Frame]) -> Option<Told> {
    let drew: Vec<&Frame> = frames.iter().filter(|f| f.runs >= DREW).collect();
    if drew.is_empty() {
        return None;
    }
    let of = |pick: fn(&Frame) -> u64, share: f64| {
        let mut values: Vec<u64> = drew.iter().map(|f| pick(f)).collect();
        quantile(&mut values, share)
    };
    let (wait, empty) = (of(|f| f.wait, 0.5), of(|f| f.empty, 0.5));
    Some(Told {
        drew: drew.len(),
        left_out: frames.len() - drew.len(),
        wait,
        wait_p90: of(|f| f.wait, 0.9),
        wait_most: of(|f| f.wait, 1.0),
        empty,
        held: of(|f| f.held, 0.5),
        worked: of(|f| f.worked, 0.5),
        pace: pace(wait, empty),
    })
}

/// The line, of the frames since the last one; with `frames_most` presents
/// allowed in the line (`DILIH_SUBMIT_FRAMES`) and room for `runs_most`
/// submissions.
pub(super) fn line(frames_most: usize, runs_most: usize) {
    let frames = std::mem::take(&mut FRAMES.lock().unwrap_or_else(|e| e.into_inner()).0);
    let Some(t) = tell(&frames) else {
        return;
    };
    let ms = |us: u64| us as f64 / 1000.0;
    tracing::info!(
        "overlap, per frame that drew (the median of {} frames; {} with under {DREW} submissions left out): the title \
         stood in its present call waiting for our thread {:.1} ms (p90 {:.1}, longest {:.1}); our thread stood {:.1} ms \
         with nothing from the title, {:.1} at lists being translated or a wait, and worked {:.1}; {} \
         (DILIH_SUBMIT_FRAMES={frames_most}, room for {runs_most} submissions)",
        t.drew,
        t.left_out,
        ms(t.wait),
        ms(t.wait_p90),
        ms(t.wait_most),
        ms(t.empty),
        ms(t.held),
        ms(t.worked),
        t.pace.text(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(wait: u64, empty: u64) -> Frame {
        Frame { wait, empty, held: 3000, worked: 38_000, runs: 18 }
    }

    #[test]
    fn a_frame_is_what_was_added_since_the_last_present() {
        let frame = frame_of(7000, [100, 200, 300, 4], [600, 200, 40_300, 22]);
        assert_eq!(frame, Frame { wait: 7000, empty: 500, held: 0, worked: 40_000, runs: 18 });
        // (A sum never read lower; if it were, nothing is counted.)
        assert_eq!(frame_of(0, [5, 0, 0, 0], [3, 0, 0, 0]).empty, 0);
    }

    #[test]
    fn menu_frames_are_left_out_of_the_medians() {
        // Run AO174's mix: frames of the menu, where our thread stands 16 ms
        // with nothing in the line, and frames of the game, where the title
        // waits 8 ms for it. All together the median stand would be 16 ms.
        let menu = Frame { wait: 0, empty: 16_000, held: 0, worked: 600, runs: 3 };
        let mut frames = vec![menu; 60];
        frames.extend([game(8000, 400); 40]);
        let told = tell(&frames).unwrap();
        assert_eq!((told.drew, told.left_out), (40, 60));
        assert_eq!((told.wait, told.empty, told.worked), (8000, 400, 38_000));
        assert_eq!(told.pace, Pace::Ours);
    }

    #[test]
    fn nothing_is_told_of_frames_that_did_not_draw() {
        assert_eq!(tell(&[]), None);
        assert_eq!(tell(&[Frame { runs: DREW - 1, ..game(1, 1) }]), None);
        assert!(tell(&[Frame { runs: DREW, ..game(1, 1) }]).is_some());
    }

    #[test]
    fn the_medians_and_the_longest_wait() {
        let frames: Vec<Frame> = (1..=11).map(|i| game(i * 1000, 0)).collect();
        let told = tell(&frames).unwrap();
        assert_eq!((told.wait, told.wait_p90, told.wait_most), (6000, 10_000, 11_000));
        let mut one = [5];
        assert_eq!(quantile(&mut one, 0.9), 5);
        assert_eq!(quantile(&mut [], 0.5), 0);
    }

    #[test]
    fn who_sets_the_pace() {
        // Under a millisecond is no wait.
        assert_eq!(pace(999, 999), Pace::Neither);
        assert_eq!(pace(8000, 400), Pace::Ours);
        assert_eq!(pace(300, 5000), Pace::Titles);
        // Both wait: the one that waits over twice as long is the one held.
        assert_eq!(pace(9000, 2000), Pace::Ours);
        assert_eq!(pace(2000, 9000), Pace::Titles);
        // About as long each: in series, what the briefing took AO174 for.
        assert_eq!(pace(16_300, 15_600), Pace::Turns);
    }

    #[test]
    fn the_sums_make_frames() {
        // (The only test that touches the statics.)
        presented(0);
        FRAMES.lock().unwrap().0.clear();
        stood(true, 250);
        stood(false, 1250);
        worked(30_000);
        (0..20).for_each(|_| submitted());
        presented(4000);
        let frames = std::mem::take(&mut FRAMES.lock().unwrap().0);
        assert_eq!(frames, [Frame { wait: 4000, empty: 250, held: 1250, worked: 30_000, runs: 20 }]);
    }
}
