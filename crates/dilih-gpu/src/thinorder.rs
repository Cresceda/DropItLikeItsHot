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
//!
//! **`DILIH_HEAP_WAIT_NEED`** (live, on unless `=0` since AO184; [`WAIT_NEED`]): the
//! wait above is for the pass of the round, whichever frame it is of. The
//! line of submissions lies most of a frame behind the translation, so the
//! pass a submission finds at work is nearly always the next frame's, which
//! none of its lists can have left out; it waited all the same, about once a
//! frame and for most of the pass (AO183: 68 waits and 580 ms in 5 s, 6.1 ms
//! of every frame on the thread that sets the frame, counted there as
//! "waiting for the submission lock"). With the switch a submission waits
//! only for passes of a frame no later than the latest its lists left out
//! (`crate::thinframes::Marks`, every pass for a list submitted again), and
//! then takes everything handed over, as before. Unlike
//! `DILIH_THIN_HEAP_FRAMES=1` nothing is taken by frame or left to a pass's
//! own list: the same refreshes go in front of the same kind of submission,
//! those of a pass still at work with the first submission after its end,
//! not with the one that would have stood until then. A list that left a
//! pass out is still never prepared before that pass's refreshes.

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

    /// (`DILIH_HEAP_WAIT_NEED`) The work handed over so far, with no round closed and
    /// no wait: a pass inside stays in the round the next [`Gate::drain`] closes, so a
    /// drain after any number of these waits for all it would have without them.
    pub(crate) fn take(&self) -> Vec<T> {
        std::mem::take(&mut *held(&self.work))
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

/// (`DILIH_HEAP_WAIT_NEED`, live; on unless `=0`) A submission waits only for the heap
/// buffer passes its lists may have left out, by frame, and takes what the gate holds.
/// Its reader: once per submission ([`drain_refreshes`]). A change between two
/// submissions of a frame is no harm: passes are in the gate's round and among the
/// passes by frame whatever its value ([`heap_entry`]), every list is noted as submitted
/// whatever its value, and [`Gate::take`] closes no round, so either way of draining
/// finds what it waits for after any number of drains the other way.
/// On by default since run AO184 (2026-12-04, 1440p, DLSS Quality, live A/B, 6 rounds): the preparing
/// thread busy -2.25 ms (better in 6 of 6), fps 18.6 -> 19.2 (5 of 6), median frame -1.75 ms, frames over
/// 100 ms unchanged; picture clean. `=0` waits for every pass at work, as before.
pub(crate) static WAIT_NEED: crate::live::Switch = crate::live::Switch::new("DILIH_HEAP_WAIT_NEED", crate::live::unless_zero);

/// Since the last line, with [`WAIT_NEED`] on: submissions drained that way, and those
/// of them that found a pass of a later frame at work and went on.
static NEED_STATS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`WAIT_NEED`]'s drain: waits at most `limit` for the passes at work of a frame up
/// to `needs` (0: none), then takes everything handed to `gate`. Also the passes of
/// later frames found at work and not waited for.
fn drain_needed<T, W>(gate: &Gate<T>, passes: &crate::thinframes::Passes<W>, needs: u64, limit: Duration) -> (Drained<T>, u64) {
    let (waited, late, passed_by) = passes.wait(needs, limit);
    // (After the wait: a pass hands its work to the gate before it ends among the passes.)
    (Drained { work: gate.take(), waited, late }, passed_by)
}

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
            // (Among the passes by frame too, with no work kept there: `DILIH_HEAP_WAIT_NEED`
            // can come on at any submission and must find every pass at work.)
            crate::thinframes::Mode::Off => HeapEntry::Round(REFRESHES.enter(false), crate::thinframes::HEAP.enter(frame, list)),
        }
    })
}

/// A heap buffer pass inside the gate's round, or (`DILIH_THIN_HEAP_FRAMES`)
/// at work by its frame.
pub(crate) enum HeapEntry {
    /// In the gate's round, and at work by its frame for [`WAIT_NEED`]'s wait.
    Round(Entry<'static, Refreshes>, crate::thinframes::Pass<'static, crate::host::aside::Refresh>),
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
        HeapEntry::Round(entry, pass) => {
            if !found.is_empty() {
                REFRESHES.hand(found.to_vec());
            }
            drop(entry);
            // (Ends by frame only now, with its work in the gate; none is kept by frame.)
            drop(pass);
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
        crate::thinframes::Mode::Off => {
            // (Whatever the switch says: a list is noted as submitted, so one submitted
            // again is known as that when the switch comes on.)
            let marks: Vec<crate::thinframes::Marks> = runs.iter().map(|list| list.heap_marks()).collect();
            if WAIT_NEED.on() {
                let (drained, passed_by) = drain_needed(&REFRESHES, &crate::thinframes::HEAP, crate::thinframes::needs(&marks), wait_limit());
                NEED_STATS[0].fetch_add(1, Relaxed);
                NEED_STATS[1].fetch_add(u64::from(passed_by != 0), Relaxed);
                drained
            } else {
                REFRESHES.drain(wait_limit())
            }
        }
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
    crate::draw::pending_bits::line();
    crate::draw::memo_table::line();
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
            if crate::thinframes::on() {
                crate::thinframes::line_part()
            } else {
                let [drained, passed_by] = NEED_STATS.each_ref().map(|s| s.swap(0, Relaxed));
                need_text(WAIT_NEED.on(), drained, passed_by)
            }
        );
    }
}

/// [`WAIT_NEED`]'s part of the heap order's line.
fn need_text(on: bool, drained: u64, passed_by: u64) -> String {
    if !on && drained == 0 {
        return "; every submission waits for the pass at work, of whichever frame (DILIH_HEAP_WAIT_NEED=1: only for \
                passes its lists left out)"
            .to_string();
    }
    format!(
        "; waiting only for passes a submission's lists left out (DILIH_HEAP_WAIT_NEED={}): {drained} submissions, \
         {passed_by} of them went on past a pass of a later frame at work",
        u8::from(on)
    )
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

    /// A pass as `heap_entry` enters it and `hand_refreshes` ends it.
    fn pass_at_work(gate: &'static Gate<u8>, passes: &'static crate::thinframes::Passes<u8>, frame: u64) -> impl FnOnce(Option<u8>) + Send {
        let (entry, pass) = (gate.enter(false), passes.enter(frame, 0xB0));
        move |found| {
            if let Some(found) = found {
                gate.hand(found);
            }
            drop(entry);
            drop(pass);
        }
    }

    #[test]
    fn wait_need_goes_past_a_later_frames_pass_and_takes_what_is_there() {
        let gate: &'static Gate<u8> = Box::leak(Box::new(Gate::new()));
        let passes: &'static crate::thinframes::Passes<u8> = Box::leak(Box::new(crate::thinframes::Passes::new()));
        // Frame 10's pass is done; frame 11's is at work.
        pass_at_work(gate, passes, 10)(Some(1));
        let end = pass_at_work(gate, passes, 11);
        // A submission of frame 10's lists: no wait, frame 10's refreshes in front.
        let (d, passed_by) = drain_needed(gate, passes, 10, Duration::from_secs(5));
        assert_eq!((d.work, d.late, passed_by), (vec![1], false, 1));
        assert!(d.waited < Duration::from_secs(1));
        // Lists that took no part in any pass: no wait either.
        let (d, passed_by) = drain_needed(gate, passes, 0, Duration::from_secs(5));
        assert_eq!((d.work, d.waited, d.late, passed_by), (vec![], Duration::ZERO, false, 1));
        // The pass ends: the next submission, of whichever frame, takes its refreshes.
        end(Some(2));
        let (d, passed_by) = drain_needed(gate, passes, 10, Duration::from_secs(5));
        assert_eq!((d.work, d.late, passed_by), (vec![2], false, 0));
    }

    #[test]
    fn wait_need_waits_for_the_pass_a_list_left_out_and_gets_its_refreshes() {
        let gate: &'static Gate<u8> = Box::leak(Box::new(Gate::new()));
        let passes: &'static crate::thinframes::Passes<u8> = Box::leak(Box::new(crate::thinframes::Passes::new()));
        let end = pass_at_work(gate, passes, 11);
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            end(Some(7));
        });
        let (d, passed_by) = drain_needed(gate, passes, 11, Duration::from_secs(10));
        assert!(!d.late);
        assert!(d.waited >= Duration::from_millis(20));
        assert_eq!((d.work, passed_by), (vec![7], 0));
        worker.join().unwrap();
        // A list submitted again needs every pass (`u64::MAX`); one stuck is late at the limit.
        let end = pass_at_work(gate, passes, 12);
        let (d, _) = drain_needed(gate, passes, u64::MAX, Duration::from_millis(15));
        assert!(d.late);
        assert!(d.work.is_empty());
        // A pass that finds nothing ends too, and holds nobody up.
        end(None);
        assert!(!drain_needed(gate, passes, 12, Duration::from_millis(15)).0.late);
    }

    #[test]
    fn the_gates_drain_after_wait_need_waits_for_every_pass_still_inside() {
        // The switch turned off in the middle of a frame: the passes gone past are still
        // in the round the first drain of the old way closes.
        let gate: &'static Gate<u8> = Box::leak(Box::new(Gate::new()));
        let passes: &'static crate::thinframes::Passes<u8> = Box::leak(Box::new(crate::thinframes::Passes::new()));
        let end = pass_at_work(gate, passes, 11);
        for _ in 0..3 {
            let (d, passed_by) = drain_needed(gate, passes, 10, Duration::from_secs(5));
            assert_eq!((d.late, passed_by), (false, 1));
        }
        assert!(gate.drain(Duration::from_millis(15)).late);
        let end = {
            end(None);
            pass_at_work(gate, passes, 12)
        };
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            end(Some(3));
        });
        // (Odd and even rounds: the pass entered after the late drain is in the next round.)
        let drained = gate.drain(Duration::from_secs(10));
        assert!(!drained.late);
        assert_eq!(drained.work, vec![3]);
        assert!(drained.waited >= Duration::from_millis(20));
        worker.join().unwrap();
        // And the other way round: a pass entered while the gate's way ran is found by frame.
        let end = pass_at_work(gate, passes, 13);
        assert!(drain_needed(gate, passes, 13, Duration::from_millis(15)).0.late);
        end(None);
    }

    #[test]
    fn the_switch_and_its_line() {
        assert_eq!(crate::live::one(None), 0);
        assert_eq!(crate::live::one(Some("0")), 0);
        assert_eq!(crate::live::one(Some("1")), 1);
        assert_eq!(
            need_text(false, 0, 0),
            "; every submission waits for the pass at work, of whichever frame (DILIH_HEAP_WAIT_NEED=1: only for passes its lists left out)"
        );
        assert_eq!(
            need_text(true, 3800, 71),
            "; waiting only for passes a submission's lists left out (DILIH_HEAP_WAIT_NEED=1): 3800 submissions, 71 of them went on \
             past a pass of a later frame at work"
        );
        // The stretch in which it was turned off still shows what ran under it.
        assert!(need_text(false, 12, 1).contains("DILIH_HEAP_WAIT_NEED=0): 12 submissions"));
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
