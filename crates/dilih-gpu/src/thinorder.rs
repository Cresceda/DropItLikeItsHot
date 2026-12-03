//! Work of the once-a-frame passes brought to the submission that needs it,
//! with thin lists (`crate::list::thin`): `DILIH_THIN_UPLOAD_ORDER` and
//! `DILIH_THIN_HEAP_ORDER`, both on unless `0`.
//!
//! Thin lists are translated by several threads of ours, so a list can be
//! translated after a list that is submitted later than it. Two passes run in
//! whichever list of the frame is translated first, and what they record
//! lands with that list's submission:
//!
//! - the texture pass (`crate::draw::State::heap_textures`) takes slots out
//!   of the queue of due slots and points them at their host copies at once;
//!   the copies into those host copies are recorded in its own list;
//! - the heap buffer pass (`crate::draw::State::heap_buffers`) records the
//!   refreshes of the host copies the heap's buffer views show as steps of
//!   its own list, and every later list of the frame leaves the pass out.
//!
//! A list translated after such a pass and submitted before the pass's list
//! then reads host copies nobody has filled or brought up to date yet: a
//! texture of zeros for a frame (skin and clothes black, a poster with alpha
//! gone), or a buffer read by index with last frame's bytes.
//!
//! So each pass also hands what it records to a [`Gate`], and every
//! submission drains the gates first: the uploads are copied in the prelude
//! of its first title list (`HostList::prelude`), the refreshes go in front
//! of its first list's steps. A pass goes into its gate before it takes
//! anything out of a queue (or marks the frame's pass done) and leaves once
//! its work is handed over. A list can only leave out work after a pass took
//! it, and a list is translated whole before it is submitted, so when it is
//! submitted that pass is in a round the drain closes: the drain waits for it
//! (at most [`wait_limit`]) and gets its work. The pass's own list still does
//! its part, later: the work is done twice, the second time with what
//! changed since (an upload's own copy is left out when nothing changed:
//! `crate::thinonce`).
//!
//! The wait has a limit because a pass may stand at something only the
//! submitting thread lets go (room for staging, the texture pass's
//! admission): what such a pass hands over late goes with the next
//! submission, and the round is counted as late.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// An env switch that is on unless set to `0`.
fn on_unless_zero(name: &str) -> bool {
    std::env::var_os(name).is_none_or(|v| v != "0")
}

/// Whether the texture pass's uploads are claimed by the next submission
/// (`DILIH_THIN_UPLOAD_ORDER`, with thin lists).
pub(crate) fn uploads_on() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| on_unless_zero("DILIH_THIN_UPLOAD_ORDER")) && crate::list::thin::on() && {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            tracing::info!(
                wait_us = wait_limit().as_micros() as u64,
                "thin lists: the uploads of the texture pass are copied ahead by the next submission \
                 (DILIH_THIN_UPLOAD_ORDER=0: only by the pass's own list)"
            );
        });
        true
    }
}

/// Whether the heap buffer pass's refreshes are claimed by the next
/// submission (`DILIH_THIN_HEAP_ORDER`, with thin lists).
pub(crate) fn heap_on() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| on_unless_zero("DILIH_THIN_HEAP_ORDER")) && crate::list::thin::on() && {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            tracing::info!(
                wait_us = wait_limit().as_micros() as u64,
                "thin lists: the refreshes of the heap buffer pass go in front of the next submission \
                 (DILIH_THIN_HEAP_ORDER=0: only in the pass's own list)"
            );
        });
        true
    }
}

/// The longest a submission waits for the passes it may depend on
/// (`DILIH_THIN_UPLOAD_WAIT_US`, 50,000 when unset: 2,000 was found too
/// short, the passes outlasted it hundreds of times a run).
pub(crate) fn wait_limit() -> Duration {
    static US: OnceLock<u64> = OnceLock::new();
    Duration::from_micros(*US.get_or_init(|| {
        std::env::var("DILIH_THIN_UPLOAD_WAIT_US").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(50_000)
    }))
}

thread_local! {
    /// The entries this thread holds that also end on it, by gate and side:
    /// a drain on this thread does not wait for them (it would wait for
    /// itself).
    static OWN: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// Work handed over by passes, and the passes still at it, in rounds.
///
/// A pass goes into the round that is current ([`Gate::enter`]); a drain
/// closes that round, so later passes go into the next one, and waits until
/// every pass of the closed round has left ([`Gate::drain`]). Two counters
/// take turns, one for each of the last two rounds.
pub(crate) struct Gate<T> {
    work: Mutex<Vec<T>>,
    round: AtomicU64,
    inside: [AtomicU64; 2],
    /// Drains waiting for a counter to come to their mark.
    sleepers: AtomicU64,
    bell: Mutex<()>,
    rung: Condvar,
}

/// A pass inside a [`Gate`]'s round, until dropped.
pub(crate) struct Entry<'a, T> {
    gate: &'a Gate<T>,
    side: usize,
    /// Ends on the thread it began on (listed in [`OWN`]).
    own: bool,
}

/// What [`Gate::drain`] got.
pub(crate) struct Drained<T> {
    pub(crate) work: Vec<T>,
    pub(crate) waited: Duration,
    /// Passes of the closed round were still inside at the limit.
    pub(crate) late: bool,
}

impl<T> Gate<T> {
    pub(crate) const fn new() -> Self {
        Self {
            work: Mutex::new(Vec::new()),
            round: AtomicU64::new(0),
            inside: [AtomicU64::new(0), AtomicU64::new(0)],
            sleepers: AtomicU64::new(0),
            bell: Mutex::new(()),
            rung: Condvar::new(),
        }
    }

    fn key(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    /// Goes into the current round. `own`: the entry is dropped on this
    /// thread; otherwise it may end on another one (a pass done aside,
    /// `crate::host::aside`), and a drain here waits for it as for any.
    pub(crate) fn enter(&self, own: bool) -> Entry<'_, T> {
        loop {
            let round = self.round.load(SeqCst);
            let side = (round & 1) as usize;
            self.inside[side].fetch_add(1, SeqCst);
            if self.round.load(SeqCst) == round {
                if own {
                    OWN.with_borrow_mut(|list| list.push((self.key(), side)));
                }
                return Entry { gate: self, side, own };
            }
            // A drain closed that round meanwhile; this pass has taken
            // nothing yet, so it belongs to the next one.
            self.leave(side);
        }
    }

    fn leave(&self, side: usize) {
        // (Told at every leave, not only the last: a drain on a thread with
        // passes of its own waits for the count to come down to those.)
        self.inside[side].fetch_sub(1, SeqCst);
        if self.sleepers.load(SeqCst) > 0 {
            let _bell = held(&self.bell);
            self.rung.notify_all();
        }
    }

    pub(crate) fn hand(&self, item: T) {
        held(&self.work).push(item);
    }

    /// Closes the current round, waits at most `limit` for its passes to
    /// leave (not for those of this thread), and takes the work handed over.
    pub(crate) fn drain(&self, limit: Duration) -> Drained<T> {
        let began = Instant::now();
        let mut late = false;
        {
            let mut bell = held(&self.bell);
            let side = (self.round.fetch_add(1, SeqCst) & 1) as usize;
            let mine = OWN.with_borrow(|list| list.iter().filter(|&&e| e == (self.key(), side)).count()) as u64;
            self.sleepers.fetch_add(1, SeqCst);
            while self.inside[side].load(SeqCst) > mine {
                let left = limit.saturating_sub(began.elapsed());
                if left.is_zero() {
                    late = true;
                    break;
                }
                bell = self.rung.wait_timeout(bell, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            self.sleepers.fetch_sub(1, SeqCst);
        }
        let waited = began.elapsed();
        let work = std::mem::take(&mut *held(&self.work));
        Drained { work, waited, late }
    }

    /// The work handed over so far, with no round closed and nothing waited for
    /// ([`heap_need_on`]: the wait is by the passes a submission's own lists named).
    pub(crate) fn take(&self) -> Vec<T> {
        std::mem::take(&mut *held(&self.work))
    }
}

/// What is under way, by a key, for those that wait for some of it and not the rest
/// ([`heap_need_on`]): counted in at [`UnderWay::enter`], out at [`UnderWay::leave`].
pub(crate) struct UnderWay<K> {
    inside: Mutex<Vec<(K, u32)>>,
    left: Condvar,
}

impl<K: PartialEq + Copy> UnderWay<K> {
    pub(crate) const fn new() -> Self {
        Self { inside: Mutex::new(Vec::new()), left: Condvar::new() }
    }

    pub(crate) fn enter(&self, key: K) {
        let mut inside = held(&self.inside);
        match inside.iter_mut().find(|e| e.0 == key) {
            Some(e) => e.1 += 1,
            None => inside.push((key, 1)),
        }
    }

    pub(crate) fn leave(&self, key: K) {
        let mut inside = held(&self.inside);
        if let Some(at) = inside.iter().position(|e| e.0 == key) {
            inside[at].1 -= 1;
            if inside[at].1 == 0 {
                inside.swap_remove(at);
                // (Under the lock: a waiter is either before its look or asleep.)
                self.left.notify_all();
            }
        }
    }

    /// Waits until nothing of `keys` is under way, at most `limit`: how long that took, and
    /// whether something of them still was at the limit. With no keys, or none of them under
    /// way, not at all.
    pub(crate) fn wait(&self, keys: &[K], limit: Duration) -> (Duration, bool) {
        if keys.is_empty() {
            return (Duration::ZERO, false);
        }
        let began = Instant::now();
        let mut inside = held(&self.inside);
        let busy = |inside: &Vec<(K, u32)>| inside.iter().any(|e| keys.contains(&e.0));
        if !busy(&inside) {
            return (Duration::ZERO, false);
        }
        loop {
            let left = limit.saturating_sub(began.elapsed());
            if left.is_zero() {
                return (began.elapsed(), true);
            }
            inside = self.left.wait_timeout(inside, left).unwrap_or_else(|e| e.into_inner()).0;
            if !busy(&inside) {
                return (began.elapsed(), false);
            }
        }
    }
}

impl<T> Drop for Entry<'_, T> {
    fn drop(&mut self) {
        if self.own {
            let key = (self.gate.key(), self.side);
            OWN.with_borrow_mut(|list| {
                if let Some(at) = list.iter().rposition(|&e| e == key) {
                    list.swap_remove(at);
                }
            });
        }
        self.gate.leave(self.side);
    }
}

/// A drain's wait into `stats` at `[waits, wait us, longest us, late]`.
fn count_wait<T>(drained: &Drained<T>, stats: &[AtomicU64]) {
    let us = drained.waited.as_micros() as u64;
    if us > 0 {
        stats[0].fetch_add(1, Relaxed);
        stats[1].fetch_add(us, Relaxed);
        stats[2].fetch_max(us, Relaxed);
    }
    stats[3].fetch_add(u64::from(drained.late), Relaxed);
}

// --- The texture pass's uploads ---

/// An upload the texture pass recorded in its list: the staging buffer, the
/// host copy it goes into, and the title's texture.
pub(crate) struct Upload {
    pub(crate) staging: Arc<crate::texture::Staging>,
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    pub(crate) resource: usize,
}

static UPLOADS: Gate<Upload> = Gate::new();

/// Since the last line: handed over, claimed by a submission, left out
/// (the host wrote the texture since), then the waits: drains that waited,
/// us, longest us, late rounds.
static UPLOAD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

thread_local! {
    /// Inside the texture pass ([`UploadPass`]): uploads recorded now are
    /// handed over.
    static IN_PASS: Cell<bool> = const { Cell::new(false) };
}

/// The texture pass, inside the uploads' gate until dropped.
pub(crate) struct UploadPass {
    _entry: Entry<'static, Upload>,
    was: bool,
}

/// Taken by the texture pass before it takes slots out of the queue, held
/// until it ends (None when off).
pub(crate) fn upload_pass() -> Option<UploadPass> {
    uploads_on().then(|| UploadPass { _entry: UPLOADS.enter(true), was: IN_PASS.replace(true) })
}

impl Drop for UploadPass {
    fn drop(&mut self) {
        IN_PASS.set(self.was);
    }
}

/// Whether this thread is inside the texture pass with the switch on.
pub(crate) fn in_upload_pass() -> bool {
    IN_PASS.get()
}

/// An upload the texture pass recorded, for the next submission too.
pub(crate) fn hand_upload(upload: Upload) {
    UPLOAD_STATS[0].fetch_add(1, Relaxed);
    UPLOADS.hand(upload);
}

/// At a submission, before its first title list: the uploads of the passes
/// that may have taken out a slot one of its lists reads.
pub(crate) fn drain_uploads() -> Vec<Upload> {
    let drained = UPLOADS.drain(wait_limit());
    count_wait(&drained, &UPLOAD_STATS[3..]);
    drained.work
}

/// Of the uploads a drain gave, `claimed` were copied ahead and `left` not.
pub(crate) fn uploads_claimed(claimed: usize, left: usize) {
    UPLOAD_STATS[1].fetch_add(claimed as u64, Relaxed);
    UPLOAD_STATS[2].fetch_add(left as u64, Relaxed);
}

// --- The heap buffer pass's refreshes ---

/// What one heap buffer pass found.
pub(crate) type Refreshes = Vec<crate::host::aside::Refresh>;

static REFRESHES: Gate<Refreshes> = Gate::new();

/// Since the last line: passes that handed refreshes over, their ranges,
/// ranges claimed by a submission, bytes of them, then the waits as above;
/// then, with [`heap_need_on`], submissions one of whose lists named a heap,
/// and submissions none of whose lists did (which waited for none).
static HEAP_STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// What a heap buffer pass is of: the host heap, by address.
pub(crate) type PassKey = usize;

/// The lists inside `crate::draw::State::heap_buffers` for a pass, by the
/// heap: the one that does a pass until its refreshes are handed over, one
/// that leaves it to that one only for the moment it takes to find that out.
static PASSES: UnderWay<PassKey> = UnderWay::new();

/// Whether a submission waits for the heap buffer passes under way only if
/// one of its own lists picks buffers from that heap by index, having done a
/// pass over it or left one to the list that does (`DILIH_THIN_HEAP_NEED=1`;
/// off by default: every submission waits for every pass under way, as
/// before).
///
/// Why: the pass takes 11 to 18 ms beside the recording, once a frame, begun
/// by the first list of the frame translated that picks buffers by index. The
/// first submission prepared after that waited for it, whatever its lists
/// were: 70 to 107 times in five seconds, 320 to 540 ms of them (runs AO15a,
/// AO16: most of the frame line's "waiting for the submission lock", 3.7 to
/// 5.5 ms a frame). How many of a frame's submissions hold a list that picks
/// buffers by index, and so still wait, is not measured: the line says how
/// many did and what they waited.
///
/// What holds as before: a submission with such a list (each names the heap,
/// `HostList::need_heap_pass`) waits for every pass over that heap under way,
/// the one a list of its left out among them, and finds what the passes
/// handed over in front of itself or of a submission before it. A pass is
/// counted under way from before the frame is marked as having one, so a
/// list that finds the mark finds the pass counted or handed over already.
///
/// What differs, and why it is off until a run has shown the picture: a
/// submission none of whose lists picks buffers by index goes to the card
/// while a pass still makes the heap's buffer views and before the pass's
/// refreshes are done (before, only what was sent before the pass began ran
/// beside it). Such a list reads no slot by index. A slot of one of its
/// tables would have to be written again by the title before the list has
/// run for the pass to make it again under the list, with a host copy the
/// pass's refreshes have not brought up to date yet; a title keeps what a
/// list reads until the list has run (`crate::list::thin` relies on it), so
/// none should be.
pub(crate) fn heap_need_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_THIN_HEAP_NEED").is_some_and(|v| v == "1"))
}

/// The heap buffer pass's place in its gate and, with [`heap_need_on`], among
/// the passes under way.
pub(crate) struct HeapEntry {
    _entry: Entry<'static, Refreshes>,
    pass: Option<PassKey>,
}

impl Drop for HeapEntry {
    fn drop(&mut self) {
        if let Some(pass) = self.pass {
            PASSES.leave(pass);
        }
    }
}

/// Taken by a heap buffer pass over the heap `pass` before it marks the
/// frame's pass done, held until its refreshes are handed over
/// ([`hand_refreshes`]), on whatever thread does the pass (None when off).
pub(crate) fn heap_entry(pass: PassKey) -> Option<HeapEntry> {
    heap_on().then(|| {
        let pass = heap_need_on().then(|| {
            PASSES.enter(pass);
            pass
        });
        HeapEntry { _entry: REFRESHES.enter(false), pass }
    })
}

/// What a heap buffer pass found, for the next submission too; its entry
/// ends here.
pub(crate) fn hand_refreshes(entry: HeapEntry, found: &[crate::host::aside::Refresh]) {
    if !found.is_empty() {
        HEAP_STATS[0].fetch_add(1, Relaxed);
        HEAP_STATS[1].fetch_add(found.len() as u64, Relaxed);
        REFRESHES.hand(found.to_vec());
    }
    drop(entry);
}

/// At a submission, before anything looks at its steps: the refreshes the
/// passes found, in the order found, empty ranges left out. `needs`: the
/// heaps its lists named; with [`heap_need_on`] it waits for the passes over
/// those (without it for every pass under way, as before).
pub(crate) fn drain_refreshes(needs: &[PassKey]) -> Refreshes {
    let drained = if heap_need_on() {
        HEAP_STATS[if needs.is_empty() { 9 } else { 8 }].fetch_add(1, Relaxed);
        let (waited, late) = PASSES.wait(needs, wait_limit());
        Drained { work: REFRESHES.take(), waited, late }
    } else {
        REFRESHES.drain(wait_limit())
    };
    count_wait(&drained, &HEAP_STATS[4..8]);
    let found: Refreshes = drained.work.into_iter().flatten().filter(|(_, from, to)| to > from).collect();
    HEAP_STATS[2].fetch_add(found.len() as u64, Relaxed);
    HEAP_STATS[3].fetch_add(found.iter().map(|(_, from, to)| to - from).sum(), Relaxed);
    found
}

/// The five-second lines (when on).
pub(crate) fn line() {
    crate::thinonce::line();
    if uploads_on() {
        let [handed, claimed, left, waits, wait_us, longest, late] = UPLOAD_STATS.each_ref().map(|s| s.swap(0, Relaxed));
        tracing::info!(
            "thin upload order: {handed} uploads of the texture pass handed over, {claimed} copied ahead by a submission \
             ({left} left out: the host wrote the texture); submissions waited for passes {waits} times, {wait_us} us in \
             all, longest {longest} us, {late} late rounds"
        );
    }
    if heap_on() {
        let [passes, ranges, claimed, bytes, waits, wait_us, longest, late, named, free] = HEAP_STATS.each_ref().map(|s| s.swap(0, Relaxed));
        // (As it was without the switch.)
        let need = if heap_need_on() {
            format!("; {named} submissions had a list that picks buffers by index, {free} had none and waited for none (DILIH_THIN_HEAP_NEED=1)")
        } else {
            String::new()
        };
        tracing::info!(
            "thin heap order: {passes} heap buffer passes handed over {ranges} ranges, {claimed} refreshed ahead by a \
             submission ({:.1} MB); submissions waited for passes {waits} times, {wait_us} us in all, longest {longest} us, \
             {late} late rounds{need}",
            bytes as f64 / 1e6
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;

    #[test]
    fn a_drain_with_no_pass_inside_takes_all_at_once() {
        let gate = Gate::<u8>::new();
        gate.hand(4);
        gate.hand(5);
        let drained = gate.drain(Duration::from_secs(5));
        assert_eq!(drained.work, vec![4, 5]);
        assert!(!drained.late);
        assert!(drained.waited < Duration::from_secs(1));
        assert!(gate.drain(Duration::ZERO).work.is_empty());
    }

    #[test]
    fn a_drain_waits_for_a_pass_of_the_round_it_closes() {
        let gate = Arc::new(Gate::<u8>::new());
        let (inside_tx, inside_rx) = channel();
        let pass = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                let entry = gate.enter(true);
                inside_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(40));
                gate.hand(1);
                drop(entry);
            })
        };
        inside_rx.recv().unwrap();
        let drained = gate.drain(Duration::from_secs(10));
        assert!(!drained.late);
        assert_eq!(drained.work, vec![1]);
        assert!(drained.waited >= Duration::from_millis(20));
        pass.join().unwrap();
    }

    #[test]
    fn a_late_pass_goes_with_the_next_drain() {
        let gate = Arc::new(Gate::<u8>::new());
        let go = Arc::new(AtomicBool::new(false));
        let (inside_tx, inside_rx) = channel();
        let pass = {
            let (gate, go) = (gate.clone(), go.clone());
            std::thread::spawn(move || {
                let entry = gate.enter(true);
                inside_tx.send(()).unwrap();
                while !go.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                gate.hand(2);
                drop(entry);
            })
        };
        inside_rx.recv().unwrap();
        let drained = gate.drain(Duration::from_millis(15));
        assert!(drained.late);
        assert!(drained.work.is_empty());
        assert!(drained.waited >= Duration::from_millis(15));
        go.store(true, SeqCst);
        pass.join().unwrap();
        assert_eq!(gate.drain(Duration::from_secs(5)).work, vec![2]);
    }

    #[test]
    fn a_drain_on_the_passing_thread_does_not_wait_for_itself() {
        let gate = Gate::<u8>::new();
        let entry = gate.enter(true);
        let drained = gate.drain(Duration::from_secs(5));
        assert!(!drained.late);
        assert!(drained.waited < Duration::from_secs(1));
        drop(entry);
        assert!(OWN.with_borrow(|list| list.is_empty()));
    }

    #[test]
    fn a_drain_on_the_passing_thread_still_waits_for_others() {
        let gate = Arc::new(Gate::<u8>::new());
        let mine = gate.enter(true);
        let (inside_tx, inside_rx) = channel();
        let (end_tx, end_rx) = channel::<()>();
        let other = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                let entry = gate.enter(true);
                inside_tx.send(()).unwrap();
                end_rx.recv().unwrap();
                drop(entry);
            })
        };
        inside_rx.recv().unwrap();
        assert!(gate.drain(Duration::from_millis(15)).late);
        end_tx.send(()).unwrap();
        other.join().unwrap();
        drop(mine);
    }

    #[test]
    fn an_entry_that_ends_elsewhere_is_waited_for_here_too() {
        let gate: &'static Gate<u8> = Box::leak(Box::new(Gate::new()));
        let entry = gate.enter(false);
        assert!(OWN.with_borrow(|list| list.is_empty()));
        assert!(gate.drain(Duration::from_millis(10)).late);
        drop(entry);
        let entry = gate.enter(false);
        let pass = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            gate.hand(3);
            drop(entry);
        });
        let drained = gate.drain(Duration::from_secs(10));
        assert!(!drained.late);
        assert_eq!(drained.work, vec![3]);
        pass.join().unwrap();
    }

    /// (`DILIH_THIN_HEAP_NEED`) What is waited for is what is named: not what
    /// else is under way, and all of what is named, however often it came in.
    #[test]
    fn a_wait_is_for_what_is_named_of_what_is_under_way() {
        let under = Arc::new(UnderWay::<(usize, u64)>::new());
        under.enter((1, 7));
        assert_eq!(under.wait(&[], Duration::from_secs(10)), (Duration::ZERO, false));
        assert_eq!(under.wait(&[(2, 7), (1, 8)], Duration::from_secs(10)), (Duration::ZERO, false));
        let (waited, late) = under.wait(&[(1, 7)], Duration::from_millis(15));
        assert!(late && waited >= Duration::from_millis(15));
        // In twice, out twice: over at the second.
        under.enter((1, 7));
        let other = {
            let under = under.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                under.leave((1, 7));
                std::thread::sleep(Duration::from_millis(20));
                under.leave((1, 7));
            })
        };
        let (waited, late) = under.wait(&[(9, 9), (1, 7)], Duration::from_secs(10));
        assert!(!late && waited >= Duration::from_millis(30), "{waited:?}");
        other.join().unwrap();
        assert_eq!(under.wait(&[(1, 7)], Duration::from_secs(10)), (Duration::ZERO, false));
        // (One that leaves and was never in changes nothing.)
        under.leave((5, 5));
        assert!(held(&under.inside).is_empty());
    }

    /// (`DILIH_THIN_HEAP_NEED`) A submission none of whose lists named the
    /// pass's heap goes on with what is handed over; one with a list that
    /// named it waits until the pass has handed its work over, and takes it.
    #[test]
    fn only_a_submission_that_named_the_pass_waits_for_it() {
        let gate: &'static Gate<u8> = Box::leak(Box::new(Gate::new()));
        let passes: &'static UnderWay<PassKey> = Box::leak(Box::new(UnderWay::new()));
        let pass: PassKey = 0x1000;
        // (As `heap_entry`: counted under way before anything says there is a pass.)
        passes.enter(pass);
        let entry = gate.enter(false);
        let began = Instant::now();
        assert_eq!(passes.wait(&[], Duration::from_secs(10)), (Duration::ZERO, false));
        assert_eq!(passes.wait(&[0x2000], Duration::from_secs(10)), (Duration::ZERO, false));
        assert!(gate.take().is_empty());
        assert!(began.elapsed() < Duration::from_secs(5));
        // (As `hand_refreshes`: the work first, then out.)
        let doing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            gate.hand(9);
            drop(entry);
            passes.leave(pass);
        });
        let (waited, late) = passes.wait(&[pass], Duration::from_secs(10));
        assert!(!late && waited >= Duration::from_millis(20), "{waited:?}");
        assert_eq!(gate.take(), vec![9]);
        doing.join().unwrap();
        // A list that names the heap when no pass over it is under way waits for nothing.
        assert_eq!(passes.wait(&[pass], Duration::from_secs(10)), (Duration::ZERO, false));
    }

    #[test]
    fn a_pass_entered_after_a_drain_does_not_hold_it_up() {
        let gate = Arc::new(Gate::<u8>::new());
        let (inside_tx, inside_rx) = channel();
        let (end_tx, end_rx) = channel::<()>();
        let pass = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                let entry = gate.enter(true);
                inside_tx.send(()).unwrap();
                end_rx.recv().unwrap();
                drop(entry);
            })
        };
        inside_rx.recv().unwrap();
        // Its round is closed by this drain, which gives up.
        assert!(gate.drain(Duration::from_millis(10)).late);
        // The next round has nobody in it.
        let drained = gate.drain(Duration::from_secs(5));
        assert!(!drained.late);
        assert!(drained.waited < Duration::from_secs(1));
        end_tx.send(()).unwrap();
        pass.join().unwrap();
        assert!(!gate.drain(Duration::from_millis(10)).late);
        assert!(!gate.drain(Duration::from_millis(10)).late);
    }
}
