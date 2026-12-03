//! (`DILIH_THIN_HEAP_FRAMES`, on unless `0`; with `DILIH_THIN_HEAP_ORDER`
//! and thin lists) The heap buffer pass's refreshes handed to submissions by
//! the frame of the pass, not by rounds of the gate (`crate::thinorder`).
//!
//! With the gate every submission closed a round and waited for every heap
//! buffer pass in it, and took every refresh handed over. With the line of
//! submissions half a frame behind the translation (`crate::queue::behind`),
//! the pass of frame N runs while the submissions of frame N-1 are prepared:
//! one of them waited for it about once a frame (AO16: 90 waits in 5 s, 447
//! ms: 4.1 ms a frame on the thread that prepares submissions, its busiest
//! cost after the lists' steps). It also took the pass's refreshes and did
//! them in front of its first list, though no list of it had left the pass
//! out; the pass's own list then did them again (AO16: 5,500 ranges a frame
//! refreshed twice).
//!
//! A list can only have left out the pass of the frame it was translated in
//! ([`Marks::left`]). So a submission waits only for passes of a frame no
//! later than the latest one its lists left out, and takes only those
//! passes' refreshes. A pass whose own list is in the submission ahead of
//! every list that left a pass out is done there, in that list's steps: its
//! refreshes are let go, not put in front. A list submitted again (the title
//! submits it once more without recording it again) waits for every pass
//! and takes every refresh, as with the gate.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the refreshes go by frame (`DILIH_THIN_HEAP_FRAMES`, on unless
/// `0`; only where `crate::thinorder::heap_on`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::default_on("DILIH_THIN_HEAP_FRAMES");
        tracing::info!(
            on,
            "thin lists: a submission waits only for heap buffer passes of the frames its lists left out, and \
             takes only their refreshes (DILIH_THIN_HEAP_FRAMES=0: every pass, every refresh, as before)"
        );
        on
    })
}

/// What a submission's list says of the heap buffer passes.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Marks {
    /// The list (its address), to know a pass's own list.
    pub(crate) list: usize,
    /// The frame of the pass this list ran (0: none).
    pub(crate) ran: u64,
    /// The frame of the pass this list left out because another list ran it (0: none).
    pub(crate) left: u64,
    /// Submitted before since it was recorded.
    pub(crate) again: bool,
}

impl Marks {
    /// The latest frame whose passes this list needs before it runs: every
    /// one for a list submitted again that takes part in the passes.
    fn needs(&self) -> u64 {
        if self.again && (self.ran | self.left) != 0 { u64::MAX } else { self.left }
    }
}

/// A pass's refreshes, with its frame and its own list.
struct Found<T> {
    frame: u64,
    list: usize,
    work: Vec<T>,
}

struct State<T> {
    /// The frames of passes still at work (one entry each).
    running: Vec<u64>,
    found: Vec<Found<T>>,
}

/// Passes at work and what they handed over, by frame.
pub(crate) struct Passes<T> {
    state: Mutex<State<T>>,
    rung: Condvar,
}

/// A pass at work in [`Passes`], until handed over or dropped.
pub(crate) struct Pass<'a, T> {
    passes: &'a Passes<T>,
    frame: u64,
    list: usize,
}

/// What [`Passes::drain`] gave.
pub(crate) struct Drained<T> {
    pub(crate) work: Vec<T>,
    pub(crate) waited: Duration,
    /// Passes the submission needed were still at work at the limit.
    pub(crate) late: bool,
    /// Passes found at work that the submission did not wait for (of later frames).
    pub(crate) passed_by: u64,
    /// Passes' refreshes let go: done by their own list in the submission.
    pub(crate) own: u64,
}

impl<T> Passes<T> {
    pub(crate) const fn new() -> Self {
        Self { state: Mutex::new(State { running: Vec::new(), found: Vec::new() }), rung: Condvar::new() }
    }

    /// A pass of `frame` begins, in the list at `list`. Taken before the pass
    /// marks the frame's pass done, so a list that finds it done finds it here.
    pub(crate) fn enter(&self, frame: u64, list: usize) -> Pass<'_, T> {
        held(&self.state).running.push(frame);
        Pass { passes: self, frame, list }
    }

    fn leave(&self, frame: u64, work: Option<(usize, Vec<T>)>) {
        let mut state = held(&self.state);
        if let Some(at) = state.running.iter().position(|&f| f == frame) {
            state.running.swap_remove(at);
        }
        if let Some((list, work)) = work
            && !work.is_empty()
        {
            state.found.push(Found { frame, list, work });
        }
        drop(state);
        self.rung.notify_all();
    }

    /// For a submission of lists with `marks`, in order: waits at most `limit`
    /// for the passes they may have left out, and takes their refreshes.
    /// `now`: the frame now; what nobody took eight frames on is let go.
    pub(crate) fn drain(&self, marks: &[Marks], limit: Duration, now: u64) -> Drained<T> {
        let began = Instant::now();
        let needs = marks.iter().map(Marks::needs).max().unwrap_or(0);
        // The first list that may read what a pass of another list refreshes.
        let first_reader = marks.iter().position(|m| m.needs() != 0).unwrap_or(usize::MAX);
        let mut state = held(&self.state);
        let mut late = false;
        if needs != 0 {
            while state.running.iter().any(|&f| f <= needs) {
                let left = limit.saturating_sub(began.elapsed());
                if left.is_zero() {
                    late = true;
                    break;
                }
                state = self.rung.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
        let passed_by = state.running.iter().filter(|&&f| f > needs).count() as u64;
        let mut work = Vec::new();
        let mut own = 0;
        let found = std::mem::take(&mut state.found);
        for f in found {
            let at = marks.iter().position(|m| m.list == f.list && m.ran == f.frame);
            match at {
                // Its own list is here: the pass is done in its steps. Needed
                // in front only for a list ahead of it that may read it.
                Some(at) if first_reader >= at || f.frame > needs => own += 1,
                Some(_) => work.extend(f.work),
                None if f.frame <= needs => work.extend(f.work),
                None if f.frame.saturating_add(8) < now => {}
                None => state.found.push(f),
            }
        }
        drop(state);
        Drained { work, waited: if needs != 0 { began.elapsed() } else { Duration::ZERO }, late, passed_by, own }
    }
}

impl<T> Pass<'_, T> {
    /// The pass's refreshes, for the submissions that need them; it ends here.
    pub(crate) fn hand(self, work: Vec<T>) {
        let this = std::mem::ManuallyDrop::new(self);
        this.passes.leave(this.frame, Some((this.list, work)));
    }
}

impl<T> Drop for Pass<'_, T> {
    fn drop(&mut self) {
        self.passes.leave(self.frame, None);
    }
}

/// The heap buffer passes' refreshes.
pub(crate) static HEAP: Passes<crate::host::aside::Refresh> = Passes::new();

/// Since the last line: submissions that found passes of later frames at
/// work and went on, passes let go as their own list did them.
pub(crate) static STATS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A drain's counts for the line.
pub(crate) fn count<T>(drained: &Drained<T>) {
    STATS[0].fetch_add(drained.passed_by, Relaxed);
    STATS[1].fetch_add(drained.own, Relaxed);
}

/// The part of the five-second line (when on).
pub(crate) fn line_part() -> String {
    let [passed_by, own] = STATS.each_ref().map(|s| s.swap(0, Relaxed));
    format!(
        "; by frame (DILIH_THIN_HEAP_FRAMES): passes of later frames not waited for {passed_by}, passes done by their own \
         list in the submission and not again in front {own}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn marks(list: usize, ran: u64, left: u64) -> Marks {
        Marks { list, ran, left, again: false }
    }

    #[test]
    fn a_submission_of_an_earlier_frame_does_not_wait_for_a_later_pass() {
        let passes = Passes::<u8>::new();
        let pass = passes.enter(11, 0xB0);
        let d = passes.drain(&[marks(0xA0, 0, 10), marks(0xA8, 0, 0)], Duration::from_secs(5), 11);
        assert!(!d.late);
        assert!(d.waited < Duration::from_secs(1));
        assert_eq!(d.passed_by, 1);
        assert!(d.work.is_empty());
        pass.hand(vec![7]);
        // A list of frame 11 that left the pass out gets its refreshes.
        let d = passes.drain(&[marks(0xC0, 0, 11)], Duration::from_secs(5), 11);
        assert_eq!(d.work, vec![7]);
    }

    #[test]
    fn a_submission_waits_for_the_pass_its_list_left_out() {
        let passes = Arc::new(Passes::<u8>::new());
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = {
            let passes = passes.clone();
            std::thread::spawn(move || {
                let pass = passes.enter(5, 0xB0);
                tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(40));
                pass.hand(vec![1, 2]);
            })
        };
        rx.recv().unwrap();
        let d = passes.drain(&[marks(0xA0, 0, 5)], Duration::from_secs(10), 5);
        assert!(!d.late);
        assert!(d.waited >= Duration::from_millis(20));
        assert_eq!(d.work, vec![1, 2]);
        worker.join().unwrap();
    }

    #[test]
    fn the_pass_of_a_list_ahead_of_its_readers_is_not_done_again_in_front() {
        let passes = Passes::<u8>::new();
        passes.enter(3, 0xB0).hand(vec![9]);
        let d = passes.drain(&[marks(0xB0, 3, 0), marks(0xA0, 0, 3)], Duration::from_secs(5), 3);
        assert!(d.work.is_empty());
        assert_eq!(d.own, 1);
        // And nothing is left for later.
        assert!(passes.drain(&[marks(0xC0, 0, 3)], Duration::from_secs(5), 3).work.is_empty());
    }

    #[test]
    fn a_reader_ahead_of_the_passing_list_gets_the_refreshes_in_front() {
        let passes = Passes::<u8>::new();
        passes.enter(3, 0xB0).hand(vec![9]);
        let d = passes.drain(&[marks(0xA0, 0, 3), marks(0xB0, 3, 0)], Duration::from_secs(5), 3);
        assert_eq!(d.work, vec![9]);
        assert_eq!(d.own, 0);
    }

    #[test]
    fn a_pass_nobody_needs_yet_is_kept_then_let_go_when_old() {
        let passes = Passes::<u8>::new();
        passes.enter(4, 0xB0).hand(vec![1]);
        assert!(passes.drain(&[marks(0xA0, 0, 0)], Duration::from_secs(5), 4).work.is_empty());
        assert_eq!(passes.drain(&[marks(0xA0, 0, 4)], Duration::from_secs(5), 5).work, vec![1]);
        passes.enter(4, 0xB8).hand(vec![2]);
        assert!(passes.drain(&[marks(0xA0, 0, 0)], Duration::from_secs(5), 20).work.is_empty());
        assert!(passes.drain(&[marks(0xA0, 0, 30)], Duration::from_secs(5), 20).work.is_empty());
    }

    #[test]
    fn a_list_submitted_again_waits_for_every_pass_and_takes_every_refresh() {
        let passes = Passes::<u8>::new();
        passes.enter(8, 0xB0).hand(vec![3]);
        let pass = passes.enter(9, 0xB8);
        let again = Marks { list: 0xA0, ran: 0, left: 2, again: true };
        let d = passes.drain(&[again], Duration::from_millis(15), 9);
        assert!(d.late);
        assert_eq!(d.work, vec![3]);
        drop(pass);
        // A list submitted again that takes no part in the passes needs none.
        passes.enter(9, 0xB8).hand(vec![4]);
        let d = passes.drain(&[Marks { list: 0xA0, ran: 0, left: 0, again: true }], Duration::from_millis(15), 9);
        assert!(!d.late);
        assert!(d.work.is_empty());
    }

    #[test]
    fn a_dropped_pass_holds_nobody_up() {
        let passes = Passes::<u8>::new();
        drop(passes.enter(2, 0xB0));
        let d = passes.drain(&[marks(0xA0, 0, 2)], Duration::from_secs(5), 2);
        assert!(!d.late);
        assert!(d.waited < Duration::from_secs(1));
    }
}
