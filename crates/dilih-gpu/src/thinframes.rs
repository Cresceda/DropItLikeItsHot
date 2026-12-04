//! (`DILIH_THIN_HEAP_FRAMES=1`, off unless given; `=verify` keeps the gate's
//! way and logs what this one would have left out; with `DILIH_THIN_HEAP_ORDER`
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
//!
//! Off by default: not shown to draw the same picture. AO19b (on) ended with
//! the house front black in a wide shot and AO20 (off) did not, but the
//! scenes differ, so that is weak evidence either way. A difference that
//! could matter (not shown to): with the gate a submission of frame N-1 also
//! took frame N's refreshes, so its lists could read newer bytes than their
//! own frame's pass found. The submission-lock stage read 0.2 ms in AO19b
//! and 4.9 in AO20; no gain in frame rate was shown. No pass was let go to
//! its own list in the AO19b lines looked at (0 of about 100 each 5 s), and
//! why is not known. `=verify` counts, per submission, the ranges the gate
//! put in front that this way would not have at that submission (it may
//! have taken some of them at a later one).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `DILIH_THIN_HEAP_FRAMES`: off (unset or `0`), on (`1`), or `verify`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    On,
    Verify,
}

fn mode_of(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("1" | "on") => Mode::On,
        Some("verify") => Mode::Verify,
        _ => Mode::Off,
    }
}

/// The mode, read once (only where `crate::thinorder::heap_on`).
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("DILIH_THIN_HEAP_FRAMES").ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                "thin lists: a submission waits only for heap buffer passes of the frames its lists left out, and \
                 takes only their refreshes (DILIH_THIN_HEAP_FRAMES=verify: the gate's way stays, what this way would \
                 have left out is logged)"
            );
        }
        mode
    })
}

/// Whether passes are kept by frame (on or verify).
pub(crate) fn on() -> bool {
    mode() != Mode::Off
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

/// The latest frame whose passes a submission of lists with `marks` needs before it runs
/// (0: none; `u64::MAX`: every one).
pub(crate) fn needs(marks: &[Marks]) -> u64 {
    marks.iter().map(Marks::needs).max().unwrap_or(0)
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
    /// Their refreshes (for `verify`).
    pub(crate) own_work: Vec<T>,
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

    /// (`DILIH_HEAP_WAIT_NEED`, `crate::thinorder`) Only the wait of [`Passes::drain`]: at
    /// most `limit` for the passes at work of a frame up to `needs` (0: none). Nothing
    /// handed over is taken. Gives the time waited, whether passes needed were still at
    /// work at the limit, and the passes of later frames found at work and not waited for.
    pub(crate) fn wait(&self, needs: u64, limit: Duration) -> (Duration, bool, u64) {
        let began = Instant::now();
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
        drop(state);
        (if needs != 0 { began.elapsed() } else { Duration::ZERO }, late, passed_by)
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
        let mut own_work = Vec::new();
        let found = std::mem::take(&mut state.found);
        for f in found {
            let at = marks.iter().position(|m| m.list == f.list && m.ran == f.frame);
            match at {
                // Its own list is here: the pass is done in its steps. Needed
                // in front only for a list ahead of it that may read it.
                Some(at) if first_reader >= at || f.frame > needs => {
                    own += 1;
                    own_work.extend(f.work);
                }
                Some(_) => work.extend(f.work),
                None if f.frame <= needs => work.extend(f.work),
                None if f.frame.saturating_add(8) < now => {}
                None => state.found.push(f),
            }
        }
        drop(state);
        Drained { work, waited: if needs != 0 { began.elapsed() } else { Duration::ZERO }, late, passed_by, own, own_work }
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
/// work and went on, passes let go as their own list did them; (`verify`)
/// ranges the gate put in front, of them also by this way, left to their
/// pass's own list, and left out (later or never), submissions with some left out.
pub(crate) static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Of `gate`: how many are in `taken`, how many (else) in `own`, and the rest.
fn classify<K: Eq + std::hash::Hash + Copy>(gate: &[K], taken: &[K], own: &[K]) -> (u64, u64, Vec<K>) {
    let taken: std::collections::HashSet<K> = taken.iter().copied().collect();
    let own: std::collections::HashSet<K> = own.iter().copied().collect();
    let (mut same, mut by_own, mut left) = (0, 0, Vec::new());
    for k in gate {
        if taken.contains(k) {
            same += 1;
        } else if own.contains(k) {
            by_own += 1;
        } else {
            left.push(*k);
        }
    }
    (same, by_own, left)
}

/// (`verify`) Of the ranges `gate` (the gate's way, which is used) put in
/// front of a submission of lists with `marks`: what `new` (this way) would
/// have done with each. Logs a few left out.
pub(crate) fn verify(gate: &[crate::host::aside::Refresh], new: &Drained<crate::host::aside::Refresh>, marks: &[Marks], now: u64) {
    let key = |r: &crate::host::aside::Refresh| (std::sync::Arc::as_ptr(&r.0) as usize, r.1, r.2);
    let keys = |v: &[crate::host::aside::Refresh]| v.iter().filter(|r| r.2 > r.1).map(key).collect::<Vec<_>>();
    let (same, by_own, left) = classify(&keys(gate), &keys(&new.work), &keys(&new.own_work));
    let gate = keys(gate);
    for (s, n) in STATS[2..6].iter().zip([gate.len() as u64, same, by_own, left.len() as u64]) {
        s.fetch_add(n, Relaxed);
    }
    if left.is_empty() {
        return;
    }
    // A few a run, with what the submission's lists said.
    static TOLD: AtomicU64 = AtomicU64::new(0);
    STATS[6].fetch_add(1, Relaxed);
    if TOLD.fetch_add(1, Relaxed) < 40 {
        let needs = marks.iter().map(Marks::needs).max().unwrap_or(0);
        let lists: Vec<String> = marks.iter().map(|m| format!("ran {} left {}{}", m.ran, m.left, if m.again { " again" } else { "" })).collect();
        tracing::warn!(
            "DILIH_THIN_HEAP_FRAMES=verify: {} of {} ranges the gate put in front would have been left out (frame now {now}, \
             the lists need passes up to {}; first: copy {:#x} bytes {:#x}..{:#x}); the lists: {}",
            left.len(),
            gate.len(),
            if needs == u64::MAX { "every one".to_string() } else { needs.to_string() },
            left[0].0,
            left[0].1,
            left[0].2,
            lists.join(", ")
        );
    }
}

/// A drain's counts for the line.
pub(crate) fn count<T>(drained: &Drained<T>) {
    STATS[0].fetch_add(drained.passed_by, Relaxed);
    STATS[1].fetch_add(drained.own, Relaxed);
}

/// The part of the five-second line (when on).
pub(crate) fn line_part() -> String {
    let [passed_by, own, gate, same, by_own, left, missed] = STATS.each_ref().map(|s| s.swap(0, Relaxed));
    let verify = if mode() == Mode::Verify {
        format!(
            "; verify: of {gate} ranges the gate put in front, {same} by frame too, {by_own} left to their pass's own list, \
             {left} left out (in {missed} submissions)"
        )
    } else {
        String::new()
    };
    format!(
        "; by frame (DILIH_THIN_HEAP_FRAMES): passes of later frames not waited for {passed_by}, passes done by their own \
         list in the submission and not again in front {own}{verify}"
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
    fn the_wait_alone_is_for_the_frames_needed_and_takes_nothing() {
        let passes: &'static Passes<u8> = Box::leak(Box::new(Passes::new()));
        // A pass of a later frame at work: gone past, not waited for.
        let later = passes.enter(11, 0xB0);
        let (waited, late, passed_by) = passes.wait(needs(&[marks(0xA0, 0, 10), marks(0xA8, 0, 0)]), Duration::from_secs(5));
        assert!(!late);
        assert!(waited < Duration::from_secs(1));
        assert_eq!(passed_by, 1);
        // Lists that left no pass out wait for none.
        let (waited, late, _) = passes.wait(needs(&[marks(0xA0, 0, 0)]), Duration::from_secs(5));
        assert_eq!((waited, late), (Duration::ZERO, false));
        // The pass its list left out is waited for, to its end.
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(40));
            later.hand(vec![5]);
        });
        rx.recv().unwrap();
        let (waited, late, passed_by) = passes.wait(needs(&[marks(0xC0, 0, 11)]), Duration::from_secs(10));
        assert!(!late);
        assert!(waited >= Duration::from_millis(20));
        assert_eq!(passed_by, 0);
        worker.join().unwrap();
        // What the pass handed over is still there for a drain.
        assert_eq!(passes.drain(&[marks(0xC0, 0, 11)], Duration::from_secs(5), 11).work, vec![5]);
        // A pass that never ends: late at the limit. A list submitted again needs every one.
        let stuck = passes.enter(12, 0xB8);
        let again = Marks { list: 0xA0, ran: 0, left: 2, again: true };
        let (_, late, _) = passes.wait(needs(&[again]), Duration::from_millis(15));
        assert!(late);
        // Dropped without work, it is no longer waited for and leaves nothing behind.
        drop(stuck);
        let (_, late, _) = passes.wait(needs(&[again]), Duration::from_millis(15));
        assert!(!late);
        assert!(passes.drain(&[marks(0xC0, 0, 12)], Duration::from_secs(5), 12).work.is_empty());
    }

    #[test]
    fn the_switch_is_off_unless_given() {
        assert_eq!(mode_of(None), Mode::Off);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("1")), Mode::On);
        assert_eq!(mode_of(Some(" verify")), Mode::Verify);
    }

    #[test]
    fn verify_sorts_the_gates_ranges_by_what_the_new_way_did() {
        let gate = [(1, 0, 16), (1, 32, 48), (2, 0, 8)];
        let (same, by_own, left) = classify(&gate, &[(1, 0, 16)], &[(2, 0, 8)]);
        assert_eq!((same, by_own), (1, 1));
        assert_eq!(left, vec![(1, 32, 48)]);
    }

    #[test]
    fn a_pass_let_go_to_its_own_list_comes_back_for_verify() {
        let passes = Passes::<u8>::new();
        passes.enter(3, 0xB0).hand(vec![9]);
        let d = passes.drain(&[marks(0xB0, 3, 0)], Duration::from_secs(5), 3);
        assert_eq!(d.own_work, vec![9]);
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
