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


/// Whether the texture pass's uploads are claimed by the next submission
/// (`DILIH_THIN_UPLOAD_ORDER=1`, with thin lists). Off by default: with it on,
/// arms, railings, trunks and wall panels stayed black in every run compared
/// (AO26 to AO33); with only this off, two runs of 480 s were clean (AO36, AO37).
pub(crate) fn uploads_on() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| crate::switch::on("DILIH_THIN_UPLOAD_ORDER")) && crate::list::thin::on() && {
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
/// submission (`DILIH_THIN_HEAP_ORDER=1`, with thin lists). Off by default:
/// with it on, submissions waited about 3.3 ms a frame for the heap pass
/// ("waiting for the submission lock"); with it off that was 0 and the
/// picture stayed clean in two 480 s runs (AO36, AO44).
pub(crate) fn heap_on() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| crate::switch::on("DILIH_THIN_HEAP_ORDER")) && crate::list::thin::on() && {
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
/// Since the last line: uploads a drain gave that were a staging buffer it
/// had already (a pass recorded it twice): copied once.
static UPLOADS_TWICE: AtomicU64 = AtomicU64::new(0);
/// Since the last line, of the uploads a submission claimed, what could
/// leave the texture wrong from this first copy on: those of a texture
/// mapped in part when the claim read it; those whose buffer the claim could
/// not fill (all it read was zeros, or nothing could be read); those into a
/// host copy that was no longer the texture's; those the prelude left out
/// because a twin's copy used the texture; those drained by a submission
/// with no title list to claim them.
static UPLOADS_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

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

/// Of the uploads a drain gave, `claimed` were copied ahead, `written` left
/// out because the host wrote their texture, and `twice` were buffers the
/// drain had already.
pub(crate) fn uploads_claimed(claimed: usize, written: usize, twice: usize) {
    UPLOAD_STATS[1].fetch_add(claimed as u64, Relaxed);
    UPLOAD_STATS[2].fetch_add(written as u64, Relaxed);
    UPLOADS_TWICE.fetch_add(twice as u64, Relaxed);
}

/// Of the uploads a submission claimed: `part` were of a texture mapped in
/// part when the claim read it, `unfilled` had a buffer the claim could not
/// fill, `replaced` went into a host copy no longer their texture's.
pub(crate) fn uploads_found(part: usize, unfilled: usize, replaced: usize) {
    for (stat, n) in UPLOADS_FOUND.iter().zip([part, unfilled, replaced]) {
        if n != 0 {
            stat.fetch_add(n as u64, Relaxed);
        }
    }
}

/// A prelude left a claimed upload out: a twin's copy used its texture.
pub(crate) fn upload_skipped() {
    UPLOADS_FOUND[3].fetch_add(1, Relaxed);
}

/// A submission drained `n` uploads and had no title list to claim them.
pub(crate) fn uploads_unclaimed(n: usize) {
    UPLOADS_FOUND[4].fetch_add(n as u64, Relaxed);
}

/// The uploads' line: the gate's counts, what the claims found
/// ([`UPLOADS_FOUND`]), then what became of the own copies
/// (`crate::thinstale::part`).
fn uploads_text(stats: [u64; 7], twice: u64, found: [u64; 5], own: &str) -> String {
    let [handed, claimed, left, waits, wait_us, longest, late] = stats;
    let [part, unfilled, replaced, skipped, unclaimed] = found;
    format!(
        "thin upload order: {handed} uploads of the texture pass handed over, {claimed} copied ahead by a submission \
         ({left} left out: the host wrote the texture; {twice} handed over twice); submissions waited for passes {waits} times, \
         {wait_us} us in all, longest {longest} us, {late} late rounds; of the claims {part} read a texture mapped in part, \
         {unfilled} could not fill their buffer (zeros or nothing read), {replaced} went into a host copy no longer the texture's, \
         {skipped} were left out for a twin's copy, {unclaimed} had no title list{own}"
    )
}

// --- The heap buffer pass's refreshes ---

/// What one heap buffer pass found.
pub(crate) type Refreshes = Vec<crate::host::aside::Refresh>;

static REFRESHES: Gate<Refreshes> = Gate::new();

/// Since the last line: passes that handed refreshes over, their ranges,
/// ranges claimed by a submission, bytes of them, then the waits as above.
static HEAP_STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Taken by the heap buffer pass before it marks the frame's pass done,
/// held until its refreshes are handed over ([`hand_refreshes`]), on
/// whatever thread does the pass (None when off).
/// `frame`: the frame whose pass this may be; `list`: the list it is done in
/// (with `DILIH_THIN_HEAP_FRAMES`, `crate::thinframes`).
pub(crate) fn heap_entry(frame: u64, list: usize) -> Option<HeapEntry> {
    heap_on().then(|| {
        match crate::thinframes::mode() {
            crate::thinframes::Mode::On => HeapEntry::Frame(crate::thinframes::HEAP.enter(frame, list)),
            crate::thinframes::Mode::Verify => {
                HeapEntry::Both(REFRESHES.enter(false), crate::thinframes::HEAP.enter(frame, list))
            }
            crate::thinframes::Mode::Off => HeapEntry::Round(REFRESHES.enter(false)),
        }
    })
}

/// A heap buffer pass inside the gate's round, or (`DILIH_THIN_HEAP_FRAMES`)
/// at work by its frame.
pub(crate) enum HeapEntry {
    Round(Entry<'static, Refreshes>),
    Frame(crate::thinframes::Pass<'static, crate::host::aside::Refresh>),
    /// (`DILIH_THIN_HEAP_FRAMES=verify`) In both: the gate's way is used.
    Both(Entry<'static, Refreshes>, crate::thinframes::Pass<'static, crate::host::aside::Refresh>),
}

/// What a heap buffer pass found, for the next submission too; its entry
/// ends here.
pub(crate) fn hand_refreshes(entry: HeapEntry, found: &[crate::host::aside::Refresh]) {
    if !found.is_empty() {
        HEAP_STATS[0].fetch_add(1, Relaxed);
        HEAP_STATS[1].fetch_add(found.len() as u64, Relaxed);
    }
    match entry {
        HeapEntry::Round(entry) => {
            if !found.is_empty() {
                REFRESHES.hand(found.to_vec());
            }
            drop(entry);
        }
        HeapEntry::Frame(pass) => pass.hand(found.to_vec()),
        HeapEntry::Both(entry, pass) => {
            if !found.is_empty() {
                REFRESHES.hand(found.to_vec());
            }
            drop(entry);
            pass.hand(found.to_vec());
        }
    }
}

/// At a submission of `runs`, before anything looks at its steps: the
/// refreshes the passes found (waiting for those its lists may have left
/// out), in the order found, empty ranges left out.
pub(crate) fn drain_refreshes(runs: &[&crate::host::HostList]) -> Refreshes {
    let drained = match crate::thinframes::mode() {
        crate::thinframes::Mode::On => {
            let marks: Vec<crate::thinframes::Marks> = runs.iter().map(|list| list.heap_marks()).collect();
            let d = crate::thinframes::HEAP.drain(&marks, wait_limit(), crate::frame::current());
            crate::thinframes::count(&d);
            Drained { work: vec![d.work], waited: d.waited, late: d.late }
        }
        crate::thinframes::Mode::Verify => {
            // The gate's way first (it waits for the round), then what the
            // frame's way would have taken, without a wait of its own.
            let marks: Vec<crate::thinframes::Marks> = runs.iter().map(|list| list.heap_marks()).collect();
            let gate = REFRESHES.drain(wait_limit());
            let now = crate::frame::current();
            let d = crate::thinframes::HEAP.drain(&marks, Duration::ZERO, now);
            crate::thinframes::count(&d);
            let flat: Refreshes = gate.work.iter().flatten().cloned().collect();
            crate::thinframes::verify(&flat, &d, &marks, now);
            gate
        }
        crate::thinframes::Mode::Off => REFRESHES.drain(wait_limit()),
    };
    count_wait(&drained, &HEAP_STATS[4..]);
    let found: Refreshes = drained.work.into_iter().flatten().filter(|(_, from, to)| to > from).collect();
    HEAP_STATS[2].fetch_add(found.len() as u64, Relaxed);
    HEAP_STATS[3].fetch_add(found.iter().map(|(_, from, to)| to - from).sum(), Relaxed);
    found
}

/// The five-second lines (when on).
pub(crate) fn line() {
    crate::thinonce::line();
    if uploads_on() {
        let stats = UPLOAD_STATS.each_ref().map(|s| s.swap(0, Relaxed));
        let found = UPLOADS_FOUND.each_ref().map(|s| s.swap(0, Relaxed));
        tracing::info!("{}", uploads_text(stats, UPLOADS_TWICE.swap(0, Relaxed), found, &crate::thinstale::line_part()));
    }
    if heap_on() {
        let [passes, ranges, claimed, bytes, waits, wait_us, longest, late] = HEAP_STATS.each_ref().map(|s| s.swap(0, Relaxed));
        tracing::info!(
            "thin heap order: {passes} heap buffer passes handed over {ranges} ranges, {claimed} refreshed ahead by a \
             submission ({:.1} MB); submissions waited for passes {waits} times, {wait_us} us in all, longest {longest} us, \
             {late} late rounds{}",
            bytes as f64 / 1e6,
            if crate::thinframes::on() { crate::thinframes::line_part() } else { String::new() }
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

    #[test]
    fn the_uploads_line_tells_host_writes_from_buffers_handed_over_twice() {
        // (Run AO30's "327 left out: the host wrote the texture" counted both.)
        assert_eq!(
            uploads_text([2114, 1787, 20, 59, 77580, 3794, 1], 307, [14, 3, 1, 0, 0], "; own copies: none"),
            "thin upload order: 2114 uploads of the texture pass handed over, 1787 copied ahead by a submission \
             (20 left out: the host wrote the texture; 307 handed over twice); submissions waited for passes 59 times, \
             77580 us in all, longest 3794 us, 1 late rounds; of the claims 14 read a texture mapped in part, \
             3 could not fill their buffer (zeros or nothing read), 1 went into a host copy no longer the texture's, \
             0 were left out for a twin's copy, 0 had no title list; own copies: none"
        );
        let before = [UPLOAD_STATS[1].load(Relaxed), UPLOAD_STATS[2].load(Relaxed), UPLOADS_TWICE.load(Relaxed)];
        uploads_claimed(5, 2, 3);
        let now = [UPLOAD_STATS[1].load(Relaxed), UPLOAD_STATS[2].load(Relaxed), UPLOADS_TWICE.load(Relaxed)];
        assert_eq!([now[0] - before[0], now[1] - before[1], now[2] - before[2]], [5, 2, 3]);
        // What the claims found, each under its own count.
        let before = UPLOADS_FOUND.each_ref().map(|s| s.load(Relaxed));
        uploads_found(4, 0, 1);
        upload_skipped();
        uploads_unclaimed(6);
        let now = UPLOADS_FOUND.each_ref().map(|s| s.load(Relaxed));
        let added: Vec<u64> = now.iter().zip(before).map(|(now, before)| now - before).collect();
        assert_eq!(added, vec![4, 0, 1, 1, 6]);
    }
}
