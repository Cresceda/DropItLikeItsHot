//! Submissions prepared and sent by a thread of ours, in order, instead of by
//! the thread of the title that submits them (`DILIH_ASYNC_SUBMIT=1`).
//!
//! (Here, at 77-79 ms a frame: 58 ms of it in the submit calls, the card idle
//! for 37 ms behind them.) What differs from that commit: one line for all
//! queues, kept in the order of the title's calls; the present stands in it
//! too; nobody but our thread runs what is in it.
//!
//! With the switch a submission's lists are taken from the title's lists (as
//! they are for every flight, `crate::list::detach`) and put in the [`Lane`],
//! with what they wait for, the queues' fence waits and signals, and the
//! presents. [`Lane::serve`], on a thread of ours, takes from it whatever is
//! free to run, the oldest first; within a queue the order is the title's,
//! always. What tells the title that work is done (fence values,
//! bottom-of-pipe writes) is told by the flights as before, when the card has
//! run them: later than the title's call by more than before, never earlier.
//!
//! What the title may do between its submit call and the moment our thread
//! prepares the lists, and why that is all right:
//!
//! - Reset or release the lists and allocators: their host sides, upload
//!   memory and draw state were taken out of them.
//! - Write upload memory, descriptors, constants for later lists: those of
//!   lists submitted are the card's to read until a fence behind them is
//!   reached, on the console as here; no fence behind them is reached before
//!   the lists have run ([`signal`] goes into the line behind them).
//! - Signal, wait, present on the queue: in the line behind them.
//! - Write a fence or a value in memory by the CPU: at once; our thread looks
//!   at what it stands at again ([`wake`], and every millisecond).
//! - Map pages (`CopyPageMappingsBatchX`): at once, as before, where the lists
//!   on the card may be reading them too; the bytes of uploads were read when
//!   the lists were recorded.
//! - Ask for something that has to see earlier submissions done (a read-back,
//!   a fence waited for without an event): [`drain`] first.
//! - Release a texture or a view's memory: what is retired waits for what is
//!   in the line too ([`queued`]).
//!
//! The line is bounded: a present returns when the one before it was shown
//! ([`frames_most`]), and a submission when at most [`runs_most`] are in the
//! line.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::This;
use super::lead;
use crate::host::async_compute;

/// One thing in the line: what it stands at, if it does, and what it does.
pub(super) trait Work: Send {
    /// What has to be met before it goes.
    type Ask;
    fn ask(&self) -> Option<Self::Ask>;
    fn met(ask: &Self::Ask) -> bool;
    /// Whether it is a present: everything before it goes first, met or not.
    fn shows(&self) -> bool;
    /// Whether it is a submission.
    fn runs(&self) -> bool;
    /// Whether it stands for other work, which takes its place in the line
    /// once it is free to go ([`Work::unfold`]).
    fn folded(&self) -> bool {
        false
    }
    fn unfold(self) -> Vec<Self>
    where
        Self: Sized,
    {
        vec![self]
    }
    /// Waits until a folded one is free to go.
    fn settle(_: &Self::Ask) {}
    /// The line stands at another queue's wait, which this (lists still being translated) may
    /// meet: what it is waiting for is hurried (`DILIH_THIN_RUSH`).
    fn rush(_: &Self::Ask) {}
    /// Takes `next`, what its queue was given behind it, along to be done with
    /// it; or gives it back. Whether it is a submission that was taken.
    fn take_along(&mut self, next: Self) -> Result<bool, Self>
    where
        Self: Sized,
    {
        Err(next)
    }
    /// Does it. `forced`: its wait was not met.
    fn go(self, forced: bool);
    /// A mark taken when an entry that runs is put in the line (by the thread
    /// that puts it, before the line's lock): the round of the heaps' records
    /// begun after that (`crate::heap_marks`). 0: none.
    fn mark_now() -> u64 {
        0
    }
    /// A mark taken when a wait goes or is taken along (on our thread): a
    /// round that begins after.
    fn mark_later() -> u64 {
        0
    }
    /// Whether what its queue has behind this wait may have been written
    /// only just before the wait was met (by the CPU, which writes, then
    /// meets the wait): it was met in memory. A wait met by a bottom-of-pipe
    /// write of a flight or of the submission it is taken along with is the
    /// card's order, not the CPU's.
    fn raises(&self) -> bool {
        true
    }
    /// Told just before [`Work::go`] of a submission: the highest mark of
    /// what it is made of and of the waits its queue went past.
    fn marked(&mut self, _mark: u64) {}
    /// What the line stands at when the oldest entry asks `ask` and nothing
    /// is free to go: one of the `STAND_` kinds, for the meter of the time
    /// our thread stands ([`Lane::take_stands`]).
    fn stands_at(_ask: &Self::Ask) -> usize {
        STAND_OTHER
    }
    /// Whether `queue` is the title's compute queue (`DILIH_CARD_IDLE`).
    fn compute(_queue: usize) -> bool {
        false
    }
    /// Whether submissions are counted by whether the other queue had one
    /// free to go too (`DILIH_CARD_IDLE`; it asks [`Work::met`] again).
    fn counts_overlap() -> bool {
        false
    }
    /// (`DILIH_ASYNC_COMPUTE`) It goes now, from `queue`, met (not forced).
    fn passes(&self, _queue: usize) {}
}

/// What our thread stood at while the line had nothing free to go, for its
/// line: nothing in the line (the title's next call); the oldest entry's
/// lists still being translated; a fence wait whose signal waits behind
/// flights sent already (met in the card's order: `DILIH_WAIT_SENT=1` lets it
/// go); another fence wait (the card has not reached the signal, or the
/// title's CPU signals it); a wait for a memory value; something else.
const STAND_EMPTY: usize = 0;
const STAND_LISTS: usize = 1;
const STAND_FENCE_SENT: usize = 2;
const STAND_FENCE: usize = 3;
const STAND_VALUE: usize = 4;
const STAND_OTHER: usize = 5;
const STANDS: usize = 6;

struct Entry<W> {
    number: u64,
    queue: usize,
    what: W,
    /// [`Work::mark_now`] when it was put in the line.
    mark: u64,
}

struct State<W> {
    /// In the order of the title's calls, whatever queue they were made on.
    items: VecDeque<Entry<W>>,
    /// The number the next entry gets.
    next: u64,
    /// The queue whose entry is being done now (it is no longer in `items`;
    /// what that queue is given stays behind it all the same).
    running: Option<usize>,
    /// Times a look at the line was asked for, and the last of them that a
    /// whole look has followed.
    asked: u64,
    served: u64,
    /// Presents and submissions in the line or being done.
    presents: usize,
    runs: usize,
    /// Per queue, the highest [`Work::mark_later`] of the waits it went past:
    /// what is behind a wait may have been written only before the wait was
    /// met, not before it was put in the line.
    floors: Vec<(usize, u64)>,
}

impl<W> State<W> {
    fn floor(&self, queue: usize) -> u64 {
        self.floors.iter().find(|f| f.0 == queue).map_or(0, |f| f.1)
    }

    fn raise(&mut self, queue: usize, mark: u64) {
        match self.floors.iter_mut().find(|f| f.0 == queue) {
            Some(f) => f.1 = f.1.max(mark),
            None => self.floors.push((queue, mark)),
        }
    }
}

/// See the module's text.
pub(super) struct Lane<W: Work> {
    state: Mutex<State<W>>,
    /// Something to look at.
    work: Condvar,
    /// Something was done, or a look at the line ended.
    moved: Condvar,
    /// What the last look found the line standing at (`STAND_`), and the
    /// microseconds our thread stood at each since [`Lane::take_stands`].
    stood: AtomicUsize,
    stand_us: [AtomicU64; STANDS],
    /// Whether, at that look, the oldest entry stood at a wait while another
    /// queue's first entry was a submission whose lists were still being
    /// translated (what meets the wait may be in those lists); and the
    /// microseconds our thread stood so since [`Lane::take_behind_lists`].
    behind_lists: AtomicBool,
    behind_lists_us: AtomicU64,
    /// (`DILIH_CARD_IDLE`) Whether the oldest entry stood at is the compute
    /// queue's; microseconds stood at a fence wait by the graphics queue and
    /// by the compute queue; submissions that went alone, and while the other
    /// queue had one free to go too ([`Work::counts_overlap`]).
    compute_waits: AtomicBool,
    queue_wait_us: [AtomicU64; 2],
    went: [AtomicU64; 2],
}

impl<W: Work> Lane<W> {
    pub(super) const fn new() -> Self {
        Lane {
            state: Mutex::new(State {
                items: VecDeque::new(),
                next: 0,
                running: None,
                asked: 0,
                served: 0,
                presents: 0,
                runs: 0,
                floors: Vec::new(),
            }),
            work: Condvar::new(),
            moved: Condvar::new(),
            stood: AtomicUsize::new(STAND_EMPTY),
            stand_us: [const { AtomicU64::new(0) }; STANDS],
            behind_lists: AtomicBool::new(false),
            behind_lists_us: AtomicU64::new(0),
            compute_waits: AtomicBool::new(false),
            queue_wait_us: [const { AtomicU64::new(0) }; 2],
            went: [const { AtomicU64::new(0) }; 2],
        }
    }

    /// Presents in the line or being done.
    pub(super) fn presents(&self) -> usize {
        self.lock().presents
    }

    /// The microseconds our thread stood, by `STAND_` kind, since the last
    /// call.
    pub(super) fn take_stands(&self) -> [u64; STANDS] {
        std::array::from_fn(|i| self.stand_us[i].swap(0, Relaxed))
    }

    /// Of the time stood at a wait (a fence, a memory value) since the last
    /// call: the microseconds during which another queue's lists were still
    /// being translated.
    pub(super) fn take_behind_lists(&self) -> u64 {
        self.behind_lists_us.swap(0, Relaxed)
    }

    /// Since the last call: microseconds stood at a fence wait of the
    /// graphics queue and of the compute queue; submissions that went alone
    /// and with the other queue's free to go too.
    pub(super) fn take_queue_waits(&self) -> [u64; 4] {
        [&self.queue_wait_us[0], &self.queue_wait_us[1], &self.went[0], &self.went[1]].map(|a| a.swap(0, Relaxed))
    }

    /// Notes what a look found the line standing at.
    fn stands(&self, kind: usize, behind_lists: bool) {
        self.stood.store(kind, Relaxed);
        self.behind_lists.store(behind_lists && kind != STAND_EMPTY && kind != STAND_LISTS, Relaxed);
    }

    fn stand(&self, kind: usize, since: Instant) {
        let us = since.elapsed().as_micros() as u64;
        self.stand_us[kind.min(STANDS - 1)].fetch_add(us, Relaxed);
        super::presentsplit::STOOD[kind.min(STANDS - 1)].fetch_add(us, Relaxed);
        if kind != STAND_EMPTY && self.behind_lists.load(Relaxed) {
            self.behind_lists_us.fetch_add(us, Relaxed);
        }
        if kind == STAND_FENCE || kind == STAND_FENCE_SENT {
            self.queue_wait_us[usize::from(self.compute_waits.load(Relaxed))].fetch_add(us, Relaxed);
        }
        lead::stood(kind == STAND_EMPTY, us);
    }

    fn lock(&self) -> MutexGuard<'_, State<W>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(state: &mut State<W>, queue: usize, what: W, mark: u64) {
        state.presents += usize::from(what.shows());
        state.runs += usize::from(what.runs());
        let number = state.next;
        state.next += 1;
        state.items.push_back(Entry { number, queue, what, mark });
    }

    /// Adds to the end of the line, and has it looked at.
    pub(super) fn push(&self, queue: usize, what: impl IntoIterator<Item = W>) {
        let what: Vec<W> = what.into_iter().collect();
        let mark = if what.iter().any(W::runs) { W::mark_now() } else { 0 };
        let mut state = self.lock();
        for what in what {
            Self::put(&mut state, queue, what, mark);
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Adds `what` if `queue` has anything in the line or being done (or
    /// `always`); else does `now`, with nothing of the queue's able to come
    /// in between.
    pub(super) fn push_behind(&self, queue: usize, always: bool, what: W, now: impl FnOnce()) {
        let mut state = self.lock();
        if always || state.running == Some(queue) || state.items.iter().any(|e| e.queue == queue) {
            Self::put(&mut state, queue, what, 0);
        } else {
            now();
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Has the line looked at: something an entry stands at may have moved.
    pub(super) fn wake(&self) {
        let mut state = self.lock();
        if state.items.is_empty() {
            return;
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Waits until everything in the line that is free to run has been done
    /// (what comes in after this call may not be).
    pub(super) fn drain(&self) {
        let folded: Vec<W::Ask> =
            self.lock().items.iter().filter(|e| e.what.folded()).filter_map(|e| e.what.ask()).collect();
        folded.iter().for_each(W::settle);
        let mut state = self.lock();
        if state.items.is_empty() && state.running.is_none() {
            return;
        }
        state.asked += 1;
        let ticket = state.asked;
        self.work.notify_one();
        while state.served < ticket {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until at most `most` presents are in the line.
    pub(super) fn wait_presents(&self, most: usize) {
        let mut state = self.lock();
        while state.presents > most {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until at most `most` submissions are in the line, or what is
    /// left of it stands at something.
    pub(super) fn wait_runs(&self, most: usize) {
        let mut state = self.lock();
        while state.runs > most && state.served < state.asked {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Looks at the line for as long as the process runs.
    fn serve(&self) -> ! {
        loop {
            let (asked, limit) = {
                let mut state = self.lock();
                while state.asked == state.served {
                    let began = Instant::now();
                    if state.items.is_empty() {
                        empty(true);
                        state = self.work.wait(state).unwrap_or_else(|e| e.into_inner());
                        empty(false);
                        self.stand(STAND_EMPTY, began);
                    } else {
                        // It stands at something the CPU may write without
                        // a call of ours.
                        let (back, out) =
                            self.work.wait_timeout(state, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner());
                        state = back;
                        self.stand(self.stood.load(Relaxed), began);
                        if out.timed_out() {
                            break;
                        }
                    }
                }
                (state.asked, state.next)
            };
            self.look(limit);
            let mut state = self.lock();
            state.served = state.served.max(asked);
            drop(state);
            self.moved.notify_all();
        }
    }

    /// Does what is free to run of the entries before number `limit`.
    pub(super) fn look(&self, limit: u64) {
        while self.step(limit) {}
    }

    /// The parts of `entry`, which stands for them, in place `at`.
    fn unfold(state: &mut State<W>, at: usize, entry: Entry<W>) {
        let began = Instant::now();
        let (number, queue, runs, mark) = (entry.number, entry.queue, usize::from(entry.what.runs()), entry.mark);
        let parts = entry.what.unfold();
        STATS[UNFOLDING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        state.runs -= runs;
        state.runs += parts.iter().filter(|p| p.runs()).count();
        for (i, what) in parts.into_iter().enumerate() {
            state.items.insert(at + i, Entry { number, queue, what, mark });
        }
    }

    /// Does one entry: the oldest that is the first of its queue and free to
    /// run. Whether there was one. Only one thread calls this.
    fn step(&self, limit: u64) -> bool {
        // Each queue's first entry, oldest first.
        let mut heads: Vec<(u64, usize, Option<W::Ask>, bool, bool)> = Vec::new();
        // Whether one of them stands for others not known yet.
        let mut folded = false;
        {
            let state = self.lock();
            for e in state.items.iter().take_while(|e| e.number < limit) {
                if !heads.iter().any(|h| h.1 == e.queue) {
                    heads.push((e.number, e.queue, e.what.ask(), e.what.shows(), e.what.runs()));
                    folded |= e.what.folded();
                }
            }
        }
        let Some(&(first, ..)) = heads.first() else {
            self.stands(STAND_EMPTY, false);
            return false;
        };
        let ready = heads.iter().find(|(number, _, ask, shows, _)| match ask {
            Some(ask) => W::met(ask),
            // A present comes behind everything given before it.
            None => !shows || *number == first || !super::forces(),
        });
        if let Some(head) = ready
            && head.4
            && W::counts_overlap()
        {
            let compute = W::compute(head.1);
            let both = heads.iter().any(|h| h.4 && W::compute(h.1) != compute && h.2.as_ref().is_none_or(W::met));
            self.went[usize::from(both)].fetch_add(1, Relaxed);
            FREE_BESIDE.store(both, Relaxed);
        }
        let (number, forced) = match ready {
            Some(head) => (head.0, false),
            None => {
                // Nothing is free to run. With a present in the line the
                // oldest goes on regardless: a wait is not kept across
                // frames (`super::present`). (Not while there is work whose
                // parts are not known: it may be what is waited for.)
                let oldest = heads[0].2.as_ref().map_or(STAND_OTHER, W::stands_at);
                self.compute_waits.store(W::compute(heads[0].1), Relaxed);
                // (For the meter: a wait with lists of another queue still
                // being translated behind it.)
                let behind_lists = heads[1..].iter().any(|h| h.2.as_ref().is_some_and(|ask| W::stands_at(ask) == STAND_LISTS));
                // (`DILIH_THIN_RUSH`) Those lists go first in the translating threads' line.
                if behind_lists && oldest != STAND_LISTS && crate::list::thin::rush_on() {
                    for ask in heads[1..].iter().filter_map(|h| h.2.as_ref()).filter(|ask| W::stands_at(ask) == STAND_LISTS) {
                        W::rush(ask);
                    }
                }
                if folded {
                    self.stands(oldest, behind_lists);
                    return false;
                }
                let state = self.lock();
                if !super::forces() || !state.items.iter().any(|e| e.number < limit && e.what.shows()) {
                    self.stands(oldest, behind_lists);
                    return false;
                }
                (first, true)
            }
        };
        let mut entry = {
            let mut state = self.lock();
            let Some(at) = state.items.iter().position(|e| e.number == number) else {
                return false;
            };
            let Some(entry) = state.items.remove(at) else {
                return false;
            };
            state.running = Some(entry.queue);
            entry
        };
        let (shows, mut runs) = (entry.what.shows(), usize::from(entry.what.runs()));
        // The highest mark of what it is made of (`crate::heap_marks`).
        let mut mark = entry.mark;
        if entry.what.ask().is_some() && !entry.what.folded() && entry.what.raises() {
            // A wait that goes: what its queue has behind it was written
            // before it was met, which is now at the latest.
            let later = W::mark_later();
            self.lock().raise(entry.queue, later);
        }
        if entry.what.folded() {
            // Its parts take its place: behind everything before it, before
            // everything after it (they share its number; the first of them
            // is found first).
            let mut state = self.lock();
            state.running = None;
            let at = state.items.iter().position(|e| e.number > entry.number).unwrap_or(state.items.len());
            Self::unfold(&mut state, at, entry);
            drop(state);
            self.moved.notify_all();
            return true;
        }
        // What follows it in its queue, if that can go with it. (Nobody else
        // takes anything out, and what comes in goes to the end.)
        while runs > 0 && !forced {
            let next = {
                let mut state = self.lock();
                let at = state.items.iter().position(|e| e.queue == entry.queue && e.number < limit);
                at.and_then(|at| Some((at, state.items.remove(at)?)))
            };
            let Some((at, next)) = next else {
                break;
            };
            // (Back where it was: parts of one submission share a number.)
            if next.what.folded() {
                let free = next.what.ask().is_none_or(|ask| W::met(&ask));
                let mut state = self.lock();
                if free {
                    Self::unfold(&mut state, at, next);
                    continue;
                }
                state.items.insert(at, next);
                break;
            }
            let Entry { number, queue, what, mark: theirs } = next;
            let waits = what.ask().is_some() && what.raises();
            match entry.what.take_along(what) {
                Ok(run) => {
                    runs += usize::from(run);
                    mark = mark.max(theirs);
                    if waits {
                        let later = W::mark_later();
                        self.lock().raise(queue, later);
                    }
                }
                Err(what) => {
                    self.lock().items.insert(at, Entry { number, queue, what, mark: theirs });
                    break;
                }
            }
        }
        if runs > 0 {
            let floor = self.lock().floor(entry.queue);
            entry.what.marked(mark.max(floor));
        }
        if !forced {
            entry.what.passes(entry.queue);
        }
        entry.what.go(forced);
        {
            let mut state = self.lock();
            state.running = None;
            state.presents -= usize::from(shows);
            state.runs -= runs;
        }
        self.moved.notify_all();
        true
    }
}

type Recordings = std::sync::Arc<[std::sync::Arc<crate::list::thin::Recording>]>;

/// `DILIH_LET_GO_ASIDE` (live, off; `=1` on; from Leila V2, tshadofr/Leila, GPL-3.0): a
/// submission's recordings, once unfolded, are freed on a thread of their own instead of under
/// the line's lock (their freeing is counted in the line's "unfolding" time).
static LET_GO_ASIDE: crate::live::Switch = crate::live::Switch::new("DILIH_LET_GO_ASIDE", crate::live::set_not_zero);

/// Frees `recordings` on the let-go thread; inline where it could not be started.
fn let_go(recordings: Recordings) {
    static TO: OnceLock<Option<std::sync::mpsc::Sender<Recordings>>> = OnceLock::new();
    let to = TO.get_or_init(|| {
        let (to, from) = std::sync::mpsc::channel::<Recordings>();
        std::thread::Builder::new().name("dilih-let-go".into()).spawn(move || from.into_iter().for_each(drop)).ok().map(|_| to)
    });
    if let Some(Err(back)) = to.as_ref().map(|to| to.send(recordings)) {
        drop(back.0);
    }
}

/// What the title's queues put in the line.
enum Job {
    /// The queue waits for the fence (its address) to reach the value.
    Wait(usize, u64),
    /// A part of a submission to a queue waits for a memory value.
    Value(crate::list::ValueWait),
    /// A submission, or a part of one: the lists' host sides and the order
    /// they run in.
    Run(usize, Vec<crate::list::Detached>, Vec<usize>),
    /// A submission whose lists are being translated ([`crate::list::thin`]):
    /// the parts of it are known when they are.
    Lists(usize, Recordings),
    /// Parts taken along with a submission ([`crate::host::joins`]): where they
    /// begin in the order, and the signals given behind them.
    Joined(usize, Vec<crate::list::Detached>, Vec<usize>, Vec<usize>, Vec<(usize, u64)>),
    /// A signal of the queue's.
    Signal(usize, u64),
    /// A frame is shown: the base texture (and optional overlay plane) and the states their lists leave them in.
    Present(
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        super::Shown,
    ),
}

// SAFETY: D3D12 objects are free-threaded; a job is touched by whoever put it
// in the line and then, once it is taken out, by our thread alone (the flights
// it becomes are handed to other threads the same way).
unsafe impl Send for Job {}

enum Ask {
    Wait(usize, u64),
    Value(crate::list::ValueWait),
    Lists(Recordings),
}

impl Work for Job {
    type Ask = Ask;

    fn ask(&self) -> Option<Ask> {
        match self {
            &Job::Wait(fence, value) => Some(Ask::Wait(fence, value)),
            Job::Value(wait) => Some(Ask::Value(*wait)),
            Job::Lists(_, lists) => Some(Ask::Lists(lists.clone())),
            _ => None,
        }
    }

    fn folded(&self) -> bool {
        matches!(self, Job::Lists(..))
    }

    fn unfold(self) -> Vec<Self> {
        let Job::Lists(queue, recordings) = self else {
            return vec![self];
        };
        let lists: Vec<This> = recordings.iter().map(|r| r.back()).collect();
        let jobs = jobs_of(queue as This, &lists);
        // It stood for one submission not begun.
        let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
        QUEUED.fetch_add(runs, Relaxed);
        QUEUED.fetch_sub(1, Relaxed);
        STATS[RUNS].fetch_add(runs, Relaxed);
        if LET_GO_ASIDE.on() {
            let_go(recordings);
        }
        jobs
    }

    fn settle(ask: &Ask) {
        if let Ask::Lists(recordings) = ask {
            recordings.iter().for_each(|r| r.wait());
        }
    }

    fn rush(ask: &Ask) {
        if let Ask::Lists(recordings) = ask {
            recordings.iter().for_each(crate::list::thin::rush);
        }
    }

    fn mark_now() -> u64 {
        // (Live: taken whatever the switch says, asked for only with it on.)
        crate::heap_marks::mark_at_submit()
    }

    fn mark_later() -> u64 {
        // (Asked for now, with the switch on: the round runs while the line
        // does what is before the part behind the wait.)
        crate::heap_marks::mark_at_submit()
    }

    fn raises(&self) -> bool {
        // (Without the switch the memory is not read: every wait raises its
        // queue's floor, which is the safe side.)
        if !crate::heap_marks::on() {
            return true;
        }
        match self {
            Job::Value(wait) => wait.met(),
            _ => true,
        }
    }

    fn marked(&mut self, mark: u64) {
        crate::heap_marks::set_mark(mark);
    }

    fn compute(queue: usize) -> bool {
        queue != 0 && COMPUTE_QUEUES.iter().any(|q| q.load(Relaxed) == queue)
    }

    fn counts_overlap() -> bool {
        card_idle_on() || async_compute::on()
    }

    fn passes(&self, queue: usize) {
        if !async_compute::on() {
            return;
        }
        let pass = match self {
            &Job::Wait(fence, value) => async_compute::Pass::Fence(fence, value),
            Job::Value(wait) => async_compute::Pass::Value(wait.met()),
            _ => return,
        };
        async_compute::passed(queue, Self::compute(queue), pass);
    }

    fn stands_at(ask: &Ask) -> usize {
        match ask {
            Ask::Lists(_) => STAND_LISTS,
            &Ask::Wait(fence, value) if crate::host::inair::signal_pending(fence, value) => STAND_FENCE_SENT,
            Ask::Wait(..) => STAND_FENCE,
            Ask::Value(_) => STAND_VALUE,
        }
    }

    fn met(ask: &Ask) -> bool {
        match ask {
            &Ask::Wait(fence, value) => fence_met(fence, value),
            Ask::Value(wait) => super::value_met(wait),
            Ask::Lists(recordings) => recordings.iter().all(|r| r.done()),
        }
    }

    fn shows(&self) -> bool {
        matches!(self, Job::Present(..))
    }

    fn runs(&self) -> bool {
        matches!(self, Job::Run(..) | Job::Joined(..) | Job::Lists(..))
    }

    fn take_along(&mut self, next: Job) -> Result<bool, Job> {
        let (most, most_lists) = crate::host::joins();
        if most < 2 {
            return Err(next);
        }
        // Nothing but waits and signals that a submission may follow.
        let (count, lists, signals) = match self {
            Job::Run(_, lists, order) => (1, (&*lists, &*order), &[][..]),
            Job::Joined(_, lists, order, parts, signals) => (1 + parts.len(), (&*lists, &*order), &signals[..]),
            _ => return Err(next),
        };
        let hosts = || lists.1.iter().map(|&i| lists.0[i].host());
        match &next {
            Job::Value(wait) => {
                let met = wait.met();
                let ahead = !met && crate::host::late_met_known(wait) == Some(true);
                if !met && !ahead && !hosts().any(|list| crate::host::will_meet(list, wait)) {
                    return Err(next);
                }
            }
            &Job::Wait(fence, value) => {
                if !signals.iter().any(|&(f, v)| f == fence && v >= value) {
                    if !fence_met(fence, value) {
                        return Err(next);
                    }
                    if crate::fence::completed(fence as This) < value {
                        STATS[WAIT_AHEAD].fetch_add(1, Relaxed);
                    }
                }
            }
            Job::Signal(..) => {}
            Job::Run(_, more, order) => {
                let runs: Vec<&crate::host::HostList> = order.iter().map(|&i| more[i].host()).collect();
                if count >= most || lists.1.len() + runs.len() > most_lists || !crate::host::joinable(hosts(), &runs) {
                    return Err(next);
                }
            }
            Job::Joined(..) | Job::Present(..) | Job::Lists(..) => return Err(next),
        }
        if let Job::Run(queue, ..) | Job::Joined(queue, ..) = *self {
            next.passes(queue);
        }
        let taken = std::mem::replace(self, Job::Wait(0, 0));
        let (queue, mut lists, mut order, mut parts, mut signals) = match taken {
            Job::Run(queue, lists, order) => (queue, lists, order, Vec::new(), Vec::new()),
            Job::Joined(queue, lists, order, parts, signals) => (queue, lists, order, parts, signals),
            other => {
                *self = other;
                return Err(next);
            }
        };
        let run = matches!(next, Job::Run(..));
        match next {
            Job::Run(_, more, then) => {
                parts.push(order.len());
                order.extend(then.into_iter().map(|i| i + lists.len()));
                lists.extend(more);
                STATS[JOINED].fetch_add(1, Relaxed);
            }
            Job::Signal(fence, value) => signals.push((fence, value)),
            _ => {}
        }
        *self = Job::Joined(queue, lists, order, parts, signals);
        Ok(run)
    }

    fn go(self, forced: bool) {
        let began = Instant::now();
        let _doing = crate::timeline::span(match self {
            Job::Run(..) => "the line: a submission",
            Job::Joined(..) => "the line: submissions joined",
            Job::Present(..) => "the line: a present",
            Job::Signal(..) => "the line: a signal",
            _ => "the line: a wait that is met",
        });
        if forced {
            STATS[FORCED].fetch_add(1, Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Forced, 1);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a queue still stood at a wait at a present: it was not met"));
        }
        match self {
            // (`DILIH_WAIT_SENT`) Gone before the relay set the fence: on the
            // card's order alone.
            Job::Wait(fence, value) => {
                if !forced && crate::fence::completed(fence as This) < value {
                    STATS[WAIT_AHEAD].fetch_add(1, Relaxed);
                }
            }
            // (A folded one is unfolded, never done.)
            Job::Lists(..) | Job::Value(..) => {}
            Job::Run(queue, lists, order) => {
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || format!("RUN submission of {} lists (its thread's)", order.len()));
                let _going = async_compute::on()
                    .then(|| async_compute::going(Self::compute(queue), FREE_BESIDE.load(Relaxed), order.iter().map(|&i| lists[i].host())));
                match crate::host::host() {
                    Some(host) => host.execute_late(lists, order),
                    None => drop(lists),
                }
                QUEUED.fetch_sub(1, Relaxed);
            }
            Job::Joined(queue, lists, order, parts, signals) => {
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || {
                    format!("RUN {} parts of submissions in one, {} lists (its thread's)", 1 + parts.len(), order.len())
                });
                let _going = async_compute::on()
                    .then(|| async_compute::going(Self::compute(queue), FREE_BESIDE.load(Relaxed), order.iter().map(|&i| lists[i].host())));
                match crate::host::host() {
                    Some(host) => host.execute_parts(lists, order, &parts),
                    None => drop(lists),
                }
                // (A part that had no list is one all the same.)
                QUEUED.fetch_sub(1 + parts.len() as u64, Relaxed);
                for (fence, value) in signals {
                    if !crate::host::late_signal(fence, value) {
                        crate::fence::set(fence as This, value);
                    }
                }
            }
            Job::Signal(fence, value) => {
                if !crate::host::late_signal(fence, value) {
                    crate::fence::set(fence as This, value);
                }
            }
            Job::Present(texture, overlay, shown) => {
                if let Some((texture, state)) = texture {
                    // (Where its lists were not translated when the title
                    // presented: the state they left it in.)
                    let state = if state == u32::MAX { texture.state.load(Relaxed) } else { state };
                    let over = overlay.as_ref().map(|(ov, ov_state)| {
                        let st = if *ov_state == u32::MAX { ov.state.load(Relaxed) } else { *ov_state };
                        (&ov.texture, st)
                    });
                    super::show_planes(&texture.texture, state, over, shown);
                }
                QUEUED.fetch_sub(1, Relaxed);
            }
        }
        // (The mark was this submission's alone.)
        crate::heap_marks::set_mark(0);
        let us = began.elapsed().as_micros() as u64;
        STATS[BUSY].fetch_add(us, Relaxed);
        lead::worked(us);
    }
}

static LANE: Lane<Job> = Lane::new();

/// `DILIH_CARD_IDLE=1` (off; a measurement): the card clock's line
/// (`crate::host`) splits the card's idle time by what our line stood at, and
/// a line says how the title's graphics and compute queues waited on each
/// other ([`queues_line`]).
pub(crate) fn card_idle_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_CARD_IDLE").is_ok_and(|v| v.trim() == "1"))
}

/// (`DILIH_CARD_IDLE`, `DILIH_ASYNC_COMPUTE`) The title's compute queues (list type 2), as seen
/// at their submissions; 0: none yet.
/// shortcut: four at most, more count as graphics; the title makes one.
static COMPUTE_QUEUES: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

/// (`DILIH_ASYNC_COMPUTE`) Whether, as the submission going now was taken, the other side had one
/// free to go in the line too (only our line's thread sets and reads it).
static FREE_BESIDE: AtomicBool = AtomicBool::new(false);

/// Our thread's time with nothing in the line (the title had not submitted
/// its next work): microseconds so far, and since when now
/// (`crate::host::now_us` plus one; 0: not now).
static EMPTY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The line becomes empty (`on`) or gets something again.
fn empty(on: bool) {
    let now = crate::host::now_us() + 1;
    let since = EMPTY[1].swap(if on { now } else { 0 }, Relaxed);
    if since != 0 {
        EMPTY[0].fetch_add(now.saturating_sub(since), Relaxed);
    }
}

/// [`EMPTY`] as of now: microseconds the line has had nothing in it so far.
pub(crate) fn empty_us() -> u64 {
    let since = EMPTY[1].load(Relaxed);
    let now = if since != 0 { (crate::host::now_us() + 1).saturating_sub(since) } else { 0 };
    EMPTY[0].load(Relaxed) + now
}

/// (`DILIH_CARD_IDLE`) How the title's two queues waited on each other, per frame.
pub(crate) fn queues_line(frames: f64) -> String {
    let [graphics, compute, alone, both] = LANE.take_queue_waits().map(|n| n as f64 / frames.max(1.0));
    format!(
        "our line stood at a fence wait of the title's compute queue {:.1} ms and of its graphics queue {:.1} ms (the other \
         queue's signal, or the title's CPU); submissions that went while the other queue had one free to go too {both:.1}, \
         alone {alone:.1} (both queues run on our one card queue: never at once on the card)",
        compute / 1000.0,
        graphics / 1000.0
    )
}

/// Submissions and presents in the line that have not been given to the host
/// yet.
static QUEUED: AtomicU64 = AtomicU64::new(0);

/// Since the last frame-rate line: submissions put in the line, presents, the
/// times they found things in it (the sum of their numbers) and the most; what
/// threads of the title waited, in microseconds, for room in the line, at a
/// present, and for a drain, and the drains; what our thread worked; waits
/// not met at a present; parts joined; what our thread spent taking the
/// lists of submissions whose translation was done out of the line; fence
/// waits that went before the relay set the fence ([`fence_met`]).
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
const RUNS: usize = 0;
const PRESENTS: usize = 1;
const DEPTH: usize = 2;
const DEEPEST: usize = 3;
const ROOM: usize = 4;
const AT_PRESENT: usize = 5;
const DRAINING: usize = 6;
const DRAINS: usize = 7;
const BUSY: usize = 8;
const FORCED: usize = 9;
/// Parts prepared together with the one before them.
const JOINED: usize = 10;
/// Microseconds of [`Lane::unfold`] (the lists detached, new host lists
/// given to the title's lists), under the line's lock and not in [`BUSY`].
const UNFOLDING: usize = 11;
/// Fence waits that went (or were taken along) before the fence was set.
const WAIT_AHEAD: usize = 12;

/// Whether a queue's wait for `fence` to reach `value` is met: the fence is
/// there, or (`DILIH_WAIT_SENT=1`) a signal of it waits behind flights sent
/// to our one queue already, so what goes now runs on the card after them
/// (`crate::host::inair`). Without the switch our thread stands until the
/// relay has landed those flights and set the fence, and the card may run
/// dry meanwhile.
fn fence_met(fence: usize, value: u64) -> bool {
    crate::fence::completed(fence as This) >= value || (wait_sent() && crate::host::inair::signal_pending(fence, value))
}

/// `DILIH_WAIT_SENT=1` (off): see [`fence_met`]. A line at the start says it
/// is on.
fn wait_sent() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_WAIT_SENT").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "a queue's fence wait goes once the signal stands behind flights sent to our queue, not when they have landed (DILIH_WAIT_SENT=1)"
            );
        }
        on
    })
}

/// How many submissions may be in the line when a submit call returns
/// (`DILIH_SUBMIT_DEPTH`; unset: 64 for each present that may be in the
/// line, [`frames_most`], so 64 as it always was at one).
///
/// It follows `DILIH_SUBMIT_FRAMES` where it is not set so that that switch
/// alone, changed while the title runs, lets the title a frame further
/// ahead: with 64 the wait for room took the present wait's place (a frame
/// is 18 submissions and about 37 parts, and two of them do not fit).
/// Read by each submit call for its own wait; nothing is sized by it.
fn runs_most() -> usize {
    static SET: OnceLock<Option<usize>> = OnceLock::new();
    room_for(*SET.get_or_init(|| number("DILIH_SUBMIT_DEPTH")), frames_most())
}

/// Room in the line: what was `set`, else 64 for each of the `frames`
/// presents that may wait in it (64 for none too).
fn room_for(set: Option<usize>, frames: usize) -> usize {
    set.unwrap_or(64 * frames.max(1)).max(1)
}

/// How many presents may be in the line when a present call returns
/// (`DILIH_SUBMIT_FRAMES`; 1: the frame before is sent, this one may not be;
/// 0: both are).
///
/// Live (`crate::live`): each present reads it once, for its own wait; it
/// only bounds that wait, nothing is sized by it. Lowered, the next present
/// waits until the line is down to the new number.
fn frames_most() -> usize {
    static MOST: crate::live::Switch =
        crate::live::Switch::new("DILIH_SUBMIT_FRAMES", |v| v.and_then(|v| v.trim().parse().ok()).unwrap_or(1));
    MOST.get() as usize
}

fn number(name: &str) -> Option<usize> {
    std::env::var(name).ok()?.trim().parse().ok()
}

thread_local! {
    /// This is the thread that does what is in the line.
    static OURS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether submissions are prepared by a thread of ours
/// (`DILIH_ASYNC_SUBMIT=1`; needs flights with the present sent ahead, as
/// the relay has them, and lists cut at their waits).
pub(super) fn on() -> bool {
    // Diagnostics: on and off while the title runs (`crate::ab`).
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_ASYNC_SUBMIT") {
        return on && started();
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        (std::env::var_os("DILIH_ASYNC_SUBMIT").is_some_and(|v| v == "1") || crate::list::thin::wanted()) && started()
    })
}

/// The line is about to be left for the way without it: everything in it is
/// done first. (At a present, by the title's thread that submits.)
#[cfg(feature = "diagnostics")]
pub(super) fn leave() {
    LANE.wait_presents(0);
    LANE.drain();
}

/// Starts the thread, once: whether there is one.
fn started() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !crate::host::late_free_present() || !super::cuts() {
            tracing::warn!("DILIH_ASYNC_SUBMIT=1 needs the relay and lists cut at their waits: submissions are prepared by the thread that makes them");
            return false;
        }
        let worker = || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            // SAFETY: this thread's own priority (above normal; highest with DILIH_HYBRID_OFFLOAD=1).
            unsafe { SetThreadPriority(GetCurrentThread(), crate::cores::submit_priority()) };
            crate::cores::keep_on_fast_cores("dilih-submit");
            OURS.set(true);
            LINE_THREAD.set(true);
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| LANE.serve()));
            if ended.is_err() {
                // Nothing would ever be sent again, and the title's thread
                // would stand at its next present for good.
                crate::host::fail(format_args!("the thread that prepares and sends submissions panicked"));
            }
        };
        match std::thread::Builder::new().name("dilih-submit".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!(
                    frames = frames_most(),
                    runs = runs_most(),
                    "submissions are prepared and sent by a thread of ours, not by the thread that submits (DILIH_ASYNC_SUBMIT=1)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "no thread to prepare submissions: the threads that make them do");
                false
            }
        }
    })
}

thread_local! {
    /// The line's own thread (the one that takes entries out of it).
    static LINE_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// (`DILIH_ASK_AHEAD`, `crate::host::askahead`) The host lists of the first `most` submissions in
/// the line that are free to go now, in order: up to the first wait (for a fence or a memory
/// value) that is not met, a submission whose lists are still being translated, or a list that
/// waits for a memory value. Empty off the line's own thread.
///
/// The lists stay where they are until the line's thread takes their entries out, which is this
/// thread: they may be read until it does (title threads only add to the end of the line). Waits
/// for nothing (a memory value not known met stops the look).
pub(super) fn free_lists(most: usize) -> Vec<*const crate::host::HostList> {
    enum Peek {
        Lists(Vec<*const crate::host::HostList>, bool),
        Wait(usize, u64),
        Value(crate::list::ValueWait),
    }
    if !LINE_THREAD.get() {
        return Vec::new();
    }
    let mut seen = Vec::new();
    {
        let state = LANE.lock();
        let mut runs = 0;
        for e in &state.items {
            match &e.what {
                Job::Run(_, lists, order) | Job::Joined(_, lists, order, ..) => {
                    seen.push(Peek::Lists(order.iter().map(|&i| std::ptr::from_ref(lists[i].host())).collect(), false));
                    runs += 1;
                }
                Job::Lists(_, recordings) => {
                    if !recordings.iter().all(|r| r.done()) {
                        break;
                    }
                    // As `jobs_of` cuts them: the lists up to the first that waits for a value.
                    let mut cut = false;
                    let mut hosts = Vec::new();
                    for r in recordings.iter() {
                        let back = r.back();
                        if crate::list::cut_list(back) {
                            cut = true;
                            break;
                        }
                        hosts.extend(crate::list::host_list(back).map(std::ptr::from_ref));
                    }
                    seen.push(Peek::Lists(hosts, cut));
                    runs += 1;
                    if cut {
                        break;
                    }
                }
                &Job::Wait(fence, value) => seen.push(Peek::Wait(fence, value)),
                Job::Value(wait) => seen.push(Peek::Value(*wait)),
                Job::Signal(..) | Job::Present(..) => {}
            }
            if runs >= most {
                break;
            }
        }
    }
    // The waits looked at outside the line's lock, as the line does.
    let mut out = Vec::new();
    for peek in seen {
        match peek {
            Peek::Lists(hosts, cut) => {
                out.extend(hosts);
                if cut {
                    break;
                }
            }
            Peek::Wait(fence, value) => {
                if !fence_met(fence, value) {
                    break;
                }
            }
            Peek::Value(wait) => {
                // Met, or known to be by flights in the air, never waited for: the caller holds the
                // submission lock, which a settle takes.
                if !(wait.met() || crate::host::late() && crate::host::late_met_known(&wait) == Some(true)) {
                    break;
                }
            }
        }
    }
    out
}

/// Submissions in the line that the host has not begun
/// (`crate::host::retire` waits for them too).
pub(super) fn queued() -> u64 {
    QUEUED.load(Relaxed)
}

/// Something a queue may stand at moved.
pub(super) fn wake() {
    LANE.wake();
}

/// This thread does work the line waits for.
pub(super) fn no_drain_here() {
    OURS.set(true);
}

/// Before something that has to see the submissions made so far sent: they
/// are, as far as they are free to run. Not on our own thread, which is
/// inside one of them.
pub(super) fn drain() {
    if OURS.get() {
        return;
    }
    let began = Instant::now();
    LANE.drain();
    STATS[DRAINING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    STATS[DRAINS].fetch_add(1, Relaxed);
}

/// A submission of `lists` to queue `this`.
pub(super) fn submit(this: This, lists: &[This]) {
    let queue = this as usize;
    if (card_idle_on() || async_compute::on()) && super::queue(this).kind == 2 && !Job::compute(queue) {
        // (A slot taken meanwhile by another queue is passed over.)
        let _ = COMPUTE_QUEUES.iter().find(|q| q.compare_exchange(0, queue, Relaxed, Relaxed).is_ok());
    }
    if crate::list::thin::on() {
        let recordings = crate::list::thin::submitted(lists);
        if recordings.is_empty() {
            return;
        }
        // (`DILIH_BAKE_TRACE`) When the title submitted each recording: a bake
        // draw of one is read when a thread of ours translates it.
        if crate::baketrace::on() {
            for recording in recordings.iter() {
                crate::baketrace::title_submitted(queue, recording.serial());
            }
        }
        let before = QUEUED.fetch_add(1, Relaxed);
        STATS[DEPTH].fetch_add(before, Relaxed);
        STATS[DEEPEST].fetch_max(before + 1, Relaxed);
        lead::submitted();
        LANE.push(queue, [Job::Lists(queue, recordings)]);
        room(before + 1);
        return;
    }
    let jobs = jobs_of(this, lists);
    let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
    let before = QUEUED.fetch_add(runs, Relaxed);
    STATS[RUNS].fetch_add(runs, Relaxed);
    STATS[DEPTH].fetch_add(before, Relaxed);
    STATS[DEEPEST].fetch_max(before + runs, Relaxed);
    lead::submitted();
    LANE.push(queue, jobs);
    room(before + runs);
}

/// Waits for room in the line, with `queued` submissions in it.
fn room(queued: u64) {
    if queued > runs_most() as u64 {
        let began = Instant::now();
        let _waiting = crate::timeline::span("a submission waits for room in the line");
        LANE.wait_runs(runs_most());
        STATS[ROOM].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }
}

/// What a submission of `lists` is in the line.
fn jobs_of(this: This, lists: &[This]) -> Vec<Job> {
    let queue = this as usize;
    // In one piece up to the first list that waits for a memory value, as
    // `super::submit_cut` runs them; the rest part by part.
    let first = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
    #[cfg(feature = "diagnostics")]
    crate::capture::op(queue, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {} lists {named:?} to the line (the first {first} in one piece)",
            super::queue(this).kind
        )
    });
    let mut jobs: Vec<Job> = Vec::new();
    if first > 0 {
        let (taken, order) = crate::list::detach(&lists[..first]);
        jobs.push(Job::Run(queue, taken, order));
    }
    if first < lists.len() {
        for (waits, taken, order) in crate::list::detach_parts(&lists[first..]) {
            jobs.extend(waits.into_iter().map(Job::Value));
            jobs.push(Job::Run(queue, taken, order));
        }
    }
    jobs
}

/// A signal of queue `this`: behind what it has in the line; if that is
/// nothing, behind the flights in the air, or now.
pub(super) fn signal(this: This, fence: This, value: u64) {
    let fence = fence as usize;
    if async_compute::on() {
        async_compute::signalled(fence, this as usize);
    }
    LANE.push_behind(this as usize, false, Job::Signal(fence, value), || {
        if !crate::host::late_signal(fence, value) {
            crate::fence::set(fence as This, value);
        }
    });
}

/// Queue `this` waits for `fence`: nothing if it has nothing in the line and
/// the fence is there already.
pub(super) fn wait(this: This, fence: This, value: u64) {
    let always = crate::fence::completed(fence) < value;
    LANE.push_behind(this as usize, always, Job::Wait(fence as usize, value), || {});
}

/// A present on queue `this` of `texture`, in the state the lists recorded so
/// far leave it in.
pub(super) fn present(
    this: This,
    texture: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    overlay: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    shown: super::Shown,
) {
    QUEUED.fetch_add(1, Relaxed);
    STATS[PRESENTS].fetch_add(1, Relaxed);
    LANE.push(this as usize, [Job::Present(texture, overlay, shown)]);
    // The frame log's "frames in the air at present": this one and those
    // before it not sent yet, and those sent whose copy has not landed.
    crate::framelog::add(
        crate::framelog::T::FramesInAir,
        LANE.presents() as u64 + crate::host::inair::presents_on_card(),
    );
    let began = Instant::now();
    let stood_before = super::presentsplit::now();
    let _waiting = crate::timeline::span("a present waits for the one before it to be sent");
    LANE.wait_presents(frames_most());
    let waited = began.elapsed().as_micros() as u64;
    super::presentsplit::waited(stood_before, waited);
    STATS[AT_PRESENT].fetch_add(waited, Relaxed);
    // (The frame ends here for the line "overlap, per frame that drew".)
    lead::presented(waited);
}

/// For the frame-rate line.
pub(super) fn line(frames: f64) {
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
    let ms = |i: usize| s[i] / 1000.0 / frames;
    tracing::info!(
        "submissions prepared by a thread of ours, per frame (DILIH_ASYNC_SUBMIT): {:.1} in {:.1} presents, {:.1} in the line \
         when one was added (at most {:.0}); that thread worked {:.1} ms, and {:.2} ms more taking translated lists out of the \
         line (under its lock); threads of the title waited {:.1} ms for room in the \
         line, {:.1} ms at presents, {:.1} ms in {:.1} drains; waits not met at a present {:.2}; {:.1} of the \
         submissions were prepared together with the one before them (DILIH_JOIN_PARTS)",
        s[RUNS] / frames,
        s[PRESENTS] / frames,
        s[DEPTH] / s[RUNS].max(1.0),
        s[DEEPEST],
        ms(BUSY),
        ms(UNFOLDING),
        ms(ROOM),
        ms(AT_PRESENT),
        ms(DRAINING),
        s[DRAINS] / frames,
        s[FORCED] / frames,
        s[JOINED] / frames
    );
    let stood = LANE.take_stands().map(|us| us as f64 / 1000.0 / frames);
    crate::live::submit_second(frames, ms(BUSY), stood.iter().sum::<f64>());
    tracing::info!(
        "our thread stood, per frame (the line had nothing free to go): {:.1} ms with nothing in it (the title's next call), \
         {:.1} at lists still being translated, {:.1} at a fence wait whose signal stands behind flights sent \
         (DILIH_WAIT_SENT=1 lets those go: {}), {:.1} at another fence wait, {:.1} at a memory value, {:.1} other; \
         fence waits gone before the fence was set {:.1} a frame",
        stood[STAND_EMPTY],
        stood[STAND_LISTS],
        stood[STAND_FENCE_SENT],
        if wait_sent() { "on" } else { "off" },
        stood[STAND_FENCE],
        stood[STAND_VALUE],
        stood[STAND_OTHER],
        s[WAIT_AHEAD] / frames
    );
    let behind_lists = LANE.take_behind_lists() as f64 / 1000.0 / frames;
    let at_waits = stood[STAND_FENCE_SENT] + stood[STAND_FENCE] + stood[STAND_VALUE] + stood[STAND_OTHER];
    if at_waits > 0.0 {
        tracing::info!(
            "of the {at_waits:.1} ms a frame our thread stood at a wait (a fence, a memory value): {behind_lists:.1} while another              queue's submission in the line had lists still being translated (what meets the wait may be in them:              DILIH_THIN_MORE), {:.1} with every submission in the line translated (the title has not submitted what meets              it, or its CPU writes it)",
            (at_waits - behind_lists).max(0.0)
        );
    }
    lead::line(frames_most(), runs_most());
    async_compute::line(frames);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn room_in_the_line_follows_the_presents_allowed_in_it() {
        // Unset: 64 as before at one present (and at none), two frames' worth at two.
        assert_eq!(room_for(None, 1), 64);
        assert_eq!(room_for(None, 0), 64);
        assert_eq!(room_for(None, 2), 128);
        // Set: that, whatever the frames; never none.
        assert_eq!(room_for(Some(96), 2), 96);
        assert_eq!(room_for(Some(0), 3), 1);
    }

    /// Recordings let go aside are freed by the let-go thread, not the caller.
    #[test]
    fn recordings_let_go_aside_are_freed_off_the_line() {
        let one = Arc::new(crate::list::thin::Recording::new(0));
        let recordings: Recordings = vec![one.clone()].into();
        let_go(recordings);
        let until = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&one) > 1 && Instant::now() < until {
            std::thread::yield_now();
        }
        assert_eq!(Arc::strong_count(&one), 1);
    }

    #[test]
    fn let_go_aside_is_off_unless_set() {
        crate::live::set_for_test("DILIH_LET_GO_ASIDE", None);
        assert!(!LET_GO_ASIDE.on());
        crate::live::set_for_test("DILIH_LET_GO_ASIDE", Some("1"));
        assert!(LET_GO_ASIDE.on());
        crate::live::set_for_test("DILIH_LET_GO_ASIDE", None);
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A job of a test: what it stands at, and what it does.
    enum T {
        /// Stands until the fence has the value.
        Wait(usize, u64),
        Run(&'static str, Log),
        /// Runs once the gate is open: a submission that takes long.
        Slow(&'static str, Log, Arc<(Mutex<bool>, Condvar)>),
        Signal(usize, u64, Log),
        Present(&'static str, Log),
        /// Takes others of its kind, waits that are met, and signals along.
        Group(Vec<&'static str>, Log, Vec<(usize, u64)>),
    }

    impl Work for T {
        type Ask = (usize, u64);
        fn ask(&self) -> Option<(usize, u64)> {
            match self {
                &T::Wait(fence, value) => Some((fence, value)),
                _ => None,
            }
        }
        fn met(ask: &(usize, u64)) -> bool {
            crate::fence::completed(ask.0 as This) >= ask.1
        }
        fn shows(&self) -> bool {
            matches!(self, T::Present(..))
        }
        fn runs(&self) -> bool {
            matches!(self, T::Run(..) | T::Slow(..) | T::Group(..))
        }
        fn take_along(&mut self, next: T) -> Result<bool, T> {
            let T::Group(names, _, signals) = self else {
                return Err(next);
            };
            match next {
                T::Group(more, ..) if names.len() < 3 => {
                    names.extend(more);
                    Ok(true)
                }
                T::Wait(f, v) if crate::fence::completed(f as This) >= v || signals.contains(&(f, v)) => Ok(false),
                T::Signal(f, v, _) => {
                    signals.push((f, v));
                    Ok(false)
                }
                other => Err(other),
            }
        }
        fn go(self, forced: bool) {
            match self {
                T::Wait(..) => {
                    if forced {
                        FORCED_HERE.with(|f| f.set(f.get() + 1));
                    }
                }
                T::Run(name, log) | T::Present(name, log) => log.lock().unwrap().push(name.into()),
                T::Slow(name, log, gate) => {
                    let mut open = gate.0.lock().unwrap();
                    while !*open {
                        open = gate.1.wait(open).unwrap();
                    }
                    log.lock().unwrap().push(name.into());
                }
                T::Signal(fence, value, log) => {
                    log.lock().unwrap().push(format!("signal {value}"));
                    crate::fence::set(fence as This, value);
                }
                T::Group(names, log, signals) => {
                    log.lock().unwrap().push(names.join("+"));
                    for (fence, value) in signals {
                        crate::fence::set(fence as This, value);
                    }
                }
            }
        }
        fn compute(queue: usize) -> bool {
            queue == 2
        }
        fn counts_overlap() -> bool {
            true
        }
        fn stands_at(ask: &(usize, u64)) -> usize {
            // (In a test: a wait for 1000 or more is a submission whose
            // lists are still being translated.)
            if ask.1 >= 1000 { STAND_LISTS } else { STAND_OTHER }
        }
        fn rush(ask: &(usize, u64)) {
            RUSHED.with(|r| r.borrow_mut().push(*ask));
        }
        fn mark_now() -> u64 {
            NOW.get()
        }
        fn mark_later() -> u64 {
            LATER.get()
        }
        fn marked(&mut self, mark: u64) {
            let name = match self {
                T::Run(name, _) | T::Slow(name, ..) => name.to_string(),
                T::Group(names, ..) => names.join("+"),
                _ => "?".into(),
            };
            MARKS.with(|m| m.borrow_mut().push((name, mark)));
        }
    }

    thread_local! {
        static FORCED_HERE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        /// What [`Work::mark_now`] and [`Work::mark_later`] give in a test.
        static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static LATER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        /// The marks submissions were done with, by name.
        static MARKS: std::cell::RefCell<Vec<(String, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        /// What [`Work::rush`] was given (`DILIH_THIN_RUSH`).
        static RUSHED: std::cell::RefCell<Vec<(usize, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A submission is done with the mark taken when it was put in the
    /// line, or, behind a wait of its queue, at least the one taken when
    /// that wait went (what is behind a wait may be written only before it
    /// is met); one taken along with others, the highest of all.
    #[test]
    fn a_submission_needs_what_was_written_before_it_and_its_queues_waits() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        NOW.set(5);
        lane.push(1, [run("a")]);
        NOW.set(6);
        lane.push(1, [T::Wait(f, 1), run("b")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("a".to_string(), 5)], "b stands at its wait");
        // The wait is met later; what b reads may have been written just
        // before that.
        LATER.set(9);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(MARKS.take(), [("b".to_string(), 9)]);
        // Another queue went past no wait; this one did, for good.
        NOW.set(7);
        lane.push(2, [run("c")]);
        NOW.set(3);
        lane.push(1, [run("d")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("c".to_string(), 7), ("d".to_string(), 9)]);
        // Taken along: a met wait between two parts raises them both.
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        NOW.set(10);
        LATER.set(12);
        lane.push(3, [part("x"), T::Wait(f, 1), part("y")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("x+y".to_string(), 12)]);
        // A present is no submission: it is told no mark.
        lane.push(3, [T::Present("present", log.clone())]);
        look(&lane);
        assert!(MARKS.take().is_empty());
        assert_eq!(*log.lock().unwrap(), ["a", "b", "c", "d", "x+y", "present"]);
    }

    fn fence() -> usize {
        let mut f = std::ptr::null();
        assert_eq!(crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f), super::super::S_OK);
        f as usize
    }

    fn value(f: usize) -> u64 {
        crate::fence::completed(f as This)
    }

    fn look(lane: &Lane<T>) {
        let limit = lane.lock().next;
        lane.look(limit);
    }

    /// Time stood at a wait is counted apart while another queue's first
    /// entry is a submission whose lists are still being translated; not
    /// when the oldest entry is such a submission itself, nor once those
    /// lists are translated.
    /// (`DILIH_THIN_RUSH`) Standing at a wait with another queue's submission still being
    /// translated, that submission's lists are rushed; standing at the lists themselves, or with
    /// the switch off, nothing is.
    #[test]
    fn lists_another_queue_waits_on_are_rushed() {
        let log: Log = Default::default();
        let rushed = || RUSHED.with(|r| std::mem::take(&mut *r.borrow_mut()));
        crate::live::set_for_test("DILIH_THIN_RUSH", None);
        let lane = Lane::new();
        let (wait, lists) = (fence(), fence());
        lane.push(1, [T::Wait(wait, 1), T::Run("waited", log.clone())]);
        lane.push(2, [T::Wait(lists, 1000), T::Run("translated", log.clone())]);
        look(&lane);
        assert!(rushed().is_empty());
        crate::live::set_for_test("DILIH_THIN_RUSH", Some("1"));
        look(&lane);
        assert_eq!(rushed(), [(lists, 1000)]);
        // The oldest is the submission being translated: nothing to rush past.
        let lane = Lane::new();
        let (wait, lists) = (fence(), fence());
        lane.push(2, [T::Wait(lists, 1000), T::Run("translated", log.clone())]);
        lane.push(1, [T::Wait(wait, 1), T::Run("waited", log.clone())]);
        look(&lane);
        assert!(rushed().is_empty());
        crate::live::set_for_test("DILIH_THIN_RUSH", None);
    }

    /// (`DILIH_CARD_IDLE`) A fence wait stood at counts for the queue of the
    /// oldest entry; a submission that goes, as alone or with the other
    /// queue's free to go too.
    #[test]
    fn queue_waits_and_overlap_are_counted_by_queue() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        lane.push(2, [T::Wait(f, 1), T::Run("compute", log.clone())]);
        look(&lane);
        lane.stand(STAND_FENCE, Instant::now() - Duration::from_millis(2));
        let [graphics, compute, alone, both] = lane.take_queue_waits();
        assert!(compute >= 2000);
        assert_eq!([graphics, alone, both], [0, 0, 0]);
        // Both free: the compute queue's goes with the graphics queue's free too, then that one alone.
        lane.push(1, [T::Run("draw", log.clone())]);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["compute", "draw"]);
        assert_eq!(lane.take_queue_waits(), [0, 0, 1, 1]);
    }

    #[test]
    fn a_wait_with_lists_being_translated_behind_it_is_counted_apart() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let (wait, lists) = (fence(), fence());
        lane.push(1, [T::Wait(wait, 1), T::Run("waited", log.clone())]);
        lane.push(2, [T::Wait(lists, 1000), T::Run("translated", log.clone())]);
        look(&lane);
        assert_eq!(lane.stood.load(Relaxed), STAND_OTHER);
        lane.stand(lane.stood.load(Relaxed), Instant::now() - Duration::from_millis(2));
        assert!(lane.take_behind_lists() >= 2000);
        assert_eq!(lane.take_behind_lists(), 0);
        // Translated: the wait stands alone.
        crate::fence::set(lists as This, 1000);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["translated"]);
        assert_eq!(lane.stood.load(Relaxed), STAND_OTHER);
        lane.stand(lane.stood.load(Relaxed), Instant::now() - Duration::from_millis(2));
        assert_eq!(lane.take_behind_lists(), 0);
        // The oldest entry is the submission being translated: time at lists, as before.
        let lane = Lane::new();
        let (wait, lists) = (fence(), fence());
        lane.push(2, [T::Wait(lists, 1000), T::Run("translated", log.clone())]);
        lane.push(1, [T::Wait(wait, 1), T::Run("waited", log.clone())]);
        look(&lane);
        assert_eq!(lane.stood.load(Relaxed), STAND_LISTS);
        lane.stand(lane.stood.load(Relaxed), Instant::now() - Duration::from_millis(2));
        assert_eq!(lane.take_behind_lists(), 0);
        assert!(lane.take_stands()[STAND_LISTS] >= 2000);
    }

    /// A look that finds nothing free notes what the oldest entry stands at
    /// (here the default kind), an empty line that nothing is in it; the
    /// times stood are kept by kind until taken.
    #[test]
    fn a_look_that_finds_nothing_free_says_what_it_stands_at() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        lane.push(1, [T::Wait(f, 1), T::Run("behind", log.clone())]);
        look(&lane);
        assert_eq!(lane.stood.load(Relaxed), STAND_OTHER);
        assert!(log.lock().unwrap().is_empty());
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["behind"]);
        assert_eq!(lane.stood.load(Relaxed), STAND_EMPTY);
        lane.stand(STAND_FENCE, Instant::now() - Duration::from_millis(3));
        lane.stand(STANDS + 4, Instant::now());
        let stands = lane.take_stands();
        assert!(stands[STAND_FENCE] >= 3000, "{stands:?}");
        assert_eq!(lane.take_stands(), [0; STANDS]);
    }

    /// The frame log's presents in the line: this one and those not done.
    #[test]
    fn presents_in_the_line_are_counted_until_done() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        lane.push(1, [T::Wait(f, 1), T::Present("one", log.clone())]);
        lane.push(1, [T::Present("two", log.clone())]);
        assert_eq!(lane.presents(), 2);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(lane.presents(), 0);
        assert_eq!(*log.lock().unwrap(), ["one", "two"]);
    }

    /// A queue's order is kept, a wait for another queue's signal holds only
    /// what is behind it on its own queue, and the oldest goes first.
    #[test]
    fn queues_keep_their_order_and_wait_for_each_others_fences() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        // The compute queue waits for what the graphics queue signals later.
        lane.push(2, [T::Wait(f, 1), run("compute")]);
        lane.push(1, [run("draw 1")]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("the queue is not empty"));
        lane.push(1, [run("draw 2")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw 1", "signal 1", "compute", "draw 2"]);
        assert_eq!(value(f), 1);
        // Nothing in the line: a signal is at once.
        let mut done = false;
        lane.push_behind(1, false, T::Signal(f, 2, log.clone()), || done = true);
        assert!(done);
    }

    /// A submission takes what follows it in its queue along, up to what it
    /// cannot take, which stays at its place; the counts come out even.
    #[test]
    fn submissions_take_those_behind_them_along() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        lane.push(1, [part("a"), T::Wait(f, 0), part("b")]);
        lane.push(2, [part("other queue"), T::Wait(f, 1), part("behind a's signal")]);
        lane.push(1, [T::Signal(f, 1, log.clone()), T::Wait(f, 1), part("c"), part("d")]);
        lane.push(1, [T::Wait(f, 9), part("held"), T::Present("present", log.clone()), part("next frame")]);
        // What came after the look was asked for is not touched.
        let limit = lane.lock().next;
        lane.push(1, [part("later")]);
        lane.look(limit);
        assert_eq!(
            *log.lock().unwrap(),
            ["a+b+c", "other queue+behind a's signal", "d", "held", "present", "next frame"],
            "{:?}",
            lane.lock().items.len()
        );
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "later");
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    /// A wait that nothing meets holds its queue until a present, which
    /// comes behind everything given before it and before what comes after.
    #[test]
    fn a_present_goes_behind_everything_before_it_met_or_not() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        lane.push(2, [T::Wait(f, 9), run("held")]);
        lane.push(1, [run("draw")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw"], "the wait holds its queue and no other");
        lane.push(1, [T::Present("present", log.clone())]);
        lane.push(1, [run("next frame")]);
        lane.push(2, [T::Wait(f, 10), run("held again")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw", "held", "present", "next frame"]);
        assert_eq!(FORCED_HERE.get(), 1);
        // The second wait is met by a signal of the CPU.
        crate::fence::set(f as This, 10);
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "held again");
        assert_eq!(FORCED_HERE.get(), 1);
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    /// With the thread: a fence behind a submission is not reached before the
    /// submission has been done, presents hold the title back a frame later,
    /// and a drain comes back when everything was done.
    #[test]
    fn the_title_goes_on_and_is_told_in_order() {
        let lane: &'static Lane<T> = Box::leak(Box::new(Lane::new()));
        std::thread::spawn(|| lane.serve());
        let log: Log = Default::default();
        let f = fence();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        lane.push(1, [T::Slow("slow", log.clone(), gate.clone())]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("behind the submission"));
        lane.push(1, [T::Present("present 1", log.clone())]);
        // One present may be in the line: this returns with it there.
        lane.wait_presents(1);
        assert_eq!(value(f), 0);
        assert!(log.lock().unwrap().is_empty());
        // A fence behind a submission being done (no longer in the line).
        while lane.lock().running.is_none() {
            std::thread::yield_now();
        }
        lane.push(1, [T::Run("second", log.clone())]);
        lane.push(1, [T::Present("present 2", log.clone())]);
        let opener = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                *gate.0.lock().unwrap() = true;
                gate.1.notify_all();
            })
        };
        lane.wait_presents(1);
        assert!(value(f) == 1, "the first frame was done");
        lane.drain();
        assert_eq!(*log.lock().unwrap(), ["slow", "signal 1", "present 1", "second", "present 2"]);
        opener.join().unwrap();
        // A wait the CPU meets without telling anybody; a drain does not
        // stand at it.
        lane.push(1, [T::Wait(f, 5), T::Run("after the wait", log.clone())]);
        lane.drain();
        assert_eq!(log.lock().unwrap().len(), 5);
        lane.wait_runs(0);
        crate::fence::set(f as This, 5);
        while log.lock().unwrap().len() < 6 {
            std::thread::yield_now();
        }
    }
}
