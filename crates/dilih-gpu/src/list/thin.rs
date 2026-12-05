//! List calls that only write down their arguments (`DILIH_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// (`DILIH_THIN_DIRECT`) Pieces translated holding the list's draw state.
pub(crate) mod direct;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;

/// Whether list calls are only written down (`DILIH_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_THIN").is_some_and(|v| v == "1"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        self.recording = Some(Arc::new(Recording::new(kind)));
        self.closed = false;
        self.submitted = false;
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            // (Only ever set with `DILIH_THIN_URGENT=1`: else at the end, as
            // before.)
            let urgent = recording.urgent.load(Relaxed);
            held(&READY).push(recording.clone(), urgent);
            if urgent {
                URGENT_STATS[0].fetch_add(1, Relaxed);
            }
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate.
static READY: Mutex<Ready<Arc<Recording>>> = Mutex::new(Ready::new());

/// (From another DILIH fork's `DILIH_THIN_URGENT`, GPL-3.0.) The line of
/// recordings with words to translate: first come, first served, but for
/// those a submission waits for (`DILIH_THIN_URGENT=1`), which go ahead of
/// the others, first come, first served among themselves.
///
/// Why: a recording is put in the line when its first words are handed over,
/// while the title still records it, and the thread that prepares
/// submissions stands at the oldest submission until all its recordings are
/// translated (`crate::queue::behind`). Behind it in the line could be the
/// recordings of lists the title began later and will submit later: with
/// every translating thread busy, the submission everything else waits for
/// (and the card, idle 13-17 ms a frame at the house) waited for those too.
struct Ready<T> {
    line: VecDeque<T>,
    /// How many of the first in `line` are urgent.
    urgent: usize,
}

impl<T> Ready<T> {
    const fn new() -> Self {
        Ready { line: VecDeque::new(), urgent: 0 }
    }

    /// Puts `item` at the end of the line, or of its urgent part.
    fn push(&mut self, item: T, urgent: bool) {
        if urgent {
            self.line.insert(self.urgent, item);
            self.urgent += 1;
        } else {
            self.line.push_back(item);
        }
    }

    /// Moves the first item `is` names that is not urgent yet to the end of
    /// the urgent part: whether there was one.
    fn hurry(&mut self, is: impl Fn(&T) -> bool) -> bool {
        let Some(at) = self.line.iter().skip(self.urgent).position(is) else {
            return false;
        };
        let Some(item) = self.line.remove(self.urgent + at) else {
            return false;
        };
        self.push(item, true);
        true
    }

    /// Moves the first item `is` names to the very front of the line (urgent from then on),
    /// ahead of the other urgent ones: whether it moved.
    fn rush(&mut self, is: impl Fn(&T) -> bool) -> bool {
        let Some(at) = self.line.iter().position(is) else {
            return false;
        };
        if at == 0 {
            return false;
        }
        let Some(item) = self.line.remove(at) else {
            return false;
        };
        if at >= self.urgent {
            self.urgent += 1;
        }
        self.line.push_front(item);
        true
    }

    fn pop(&mut self) -> Option<T> {
        let item = self.line.pop_front()?;
        self.urgent = self.urgent.saturating_sub(1);
        Some(item)
    }
}

/// Whether the recordings of submitted lists go ahead of the others in the
/// line (`DILIH_THIN_URGENT`; on by default since AO178, `=0`: first come, first served).
///
/// Live (`crate::live`): read once per submission, by the thread that
/// submits. It only chooses where a recording stands in the translating
/// threads' line; every recording in the line is translated whatever the
/// switch says, and one marked urgent before a change keeps its place at
/// the front ([`Ready`] counts those itself). So a frame half under each
/// value has some of its lists translated in the other order, no more.
fn urgent_on() -> bool {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_THIN_URGENT", crate::live::unless_zero);
    let on = ON.on();
    if on {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            tracing::info!("recordings of submitted lists go ahead of the others in the translating threads' line (DILIH_THIN_URGENT=1)");
        });
    }
    on
}

/// Since the last line of the log, with [`urgent_on`]: recordings put in the
/// line at the front of it, and recordings in it moved ahead (submitted).
/// And recordings moved to its very front for a wait standing on them ([`rush`]).
static URGENT_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// (`DILIH_THIN_RUSH=1`; off by default; live, read each time the line stands) The thread that
/// takes the title's submissions out of the line stands at a wait (a fence or a memory value)
/// while another queue's submission, which may be what meets it, still has lists being
/// translated (`crate::queue::behind`): those recordings go to the very front of the translating
/// threads' line, ahead of the other submitted ones, which come later in the title's order and
/// may themselves stand behind the wait. Only the order of translation changes. AO245: the
/// thread stood 10.3 ms a frame at memory values, all of it with another queue's lists still
/// being translated; the lists were 18 ms after their submission (6 threads, 82-86 % busy).
pub(crate) fn rush_on() -> bool {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_THIN_RUSH", crate::live::one);
    ON.on()
}

/// [`rush_on`]: `recording` goes to the front of the line, if it is in it and not there.
pub(crate) fn rush(recording: &Arc<Recording>) {
    if !recording.done() && held(&READY).rush(|r| Arc::ptr_eq(r, recording)) {
        URGENT_STATS[2].fetch_add(1, Relaxed);
    }
}

/// `recording` goes ahead of the recordings not urgent, if it is in the line.
fn hurry(recording: &Arc<Recording>) {
    if held(&READY).hurry(|r| Arc::ptr_eq(r, recording)) {
        URGENT_STATS[1].fetch_add(1, Relaxed);
    }
}
static WORK: Condvar = Condvar::new();
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Since the last line: processor cycles the translating threads used inside
/// translation (`QueryThreadCycleTime` around each piece).
static ON_CPU: AtomicU64 = AtomicU64::new(0);

/// What a translated call cost: microseconds of the wall clock and of a
/// processor, from a frame's calls, the microseconds all threads were inside
/// translation and the cycles they used there.
fn call_cost(calls: f64, inside_us: f64, cycles: f64, cycles_per_ns: f64) -> (f64, f64) {
    let on_cpu_us = cycles / cycles_per_ns.max(1e-9) / 1000.0;
    (inside_us / calls.max(1.0), on_cpu_us.min(inside_us) / calls.max(1.0))
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// The recording this thread is translating ([`Recording::serial`]; 0:
    /// none).
    static TRANSLATING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The number of the recording this thread is translating a call of, if it
/// is ([`Recording::serial`]): for `crate::baketrace`, which finds the
/// title's submission of a draw's list by it.
pub(crate) fn translating() -> Option<u64> {
    Some(TRANSLATING.get()).filter(|&serial| serial != 0)
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    /// The title's presents when it was begun (`crate::listrepeat`: the
    /// frame it is counted in).
    frame: u64,
    /// Its number among the recordings made (`DILIH_BAKE_TRACE`: what tells
    /// a draw being translated which submission is its list's).
    serial: u64,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// Submitted, with [`urgent_on`]: its words go ahead in the line.
    urgent: AtomicBool,
    /// For the line of the log: 0 until it is submitted or translated to its
    /// end; then [`now_us`] at its submission if that came first, or
    /// [`TRANSLATED_FIRST`].
    submitted_at: AtomicU64,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// (`DILIH_LIST_REPEAT_COUNT`) Its words' hashes so far.
    repeat: crate::listrepeat::Running,
    /// (`DILIH_QUERIES=1`) The query heaps its calls name, held until it is dropped.
    query_heaps: std::collections::HashMap<usize, crate::query::Reference>,
}

impl Recording {
    pub(crate) fn new(kind: u32) -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        Recording {
            kind,
            frame: crate::queue::presents_so_far(),
            serial: SERIAL.fetch_add(1, Relaxed) + 1,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            urgent: AtomicBool::new(false),
            submitted_at: AtomicU64::new(0),
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Its number among the recordings made; never 0.
    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }

    /// It is submitted, at `now` ([`now_us`]).
    fn note_submitted(&self, now: u64) {
        // (Translated to its end already: it says so itself.)
        let _ = self.submitted_at.compare_exchange(0, now, Relaxed, Relaxed);
    }

    /// It is translated to its end, at `now`: the microseconds since its
    /// submission, if that came first.
    fn note_translated(&self, now: u64) -> Option<u64> {
        let at = self.submitted_at.swap(TRANSLATED_FIRST, Relaxed);
        (at != 0 && at != TRANSLATED_FIRST).then(|| now.saturating_sub(at))
    }

    /// Translates what there is.
    fn run(&self) {
        loop {
            let (chunk, back, mut repeat) = {
                let mut inner = held(&self.inner);
                let Some(chunk) = inner.chunks.pop_front() else {
                    inner.scheduled = false;
                    return;
                };
                if inner.back == 0 {
                    inner.back = back_list(self.kind) as usize;
                }
                (chunk, inner.back as This, inner.repeat)
            };
            // (`DILIH_LIST_REPEAT_COUNT`, live: the piece's words hashed, outside the time
            // and cycles of translation below. Off: a read of the switch.)
            crate::listrepeat::piece(&mut repeat, self.kind, self.frame, &chunk, repeat_class);
            // (The thread's own cycles beside the clock: what of a piece's time it was
            // on a processor. Two reads a piece, some 460 pieces a frame.)
            let (began, cycles) = (std::time::Instant::now(), crate::checklean::thread_cycles());
            TRANSLATING.set(self.serial);
            crate::listrepeat::translating(&repeat);
            let left = || self.abandoned.load(Acquire);
            let (calls, closed) = if direct::on() { direct::translate(back, &chunk, left) } else { translate(back, &chunk, left) };
            crate::listrepeat::translated(&mut repeat);
            TRANSLATING.set(0);
            STATS[0].fetch_add(calls, Relaxed);
            STATS[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
            ON_CPU.fetch_add(crate::checklean::thread_cycles().wrapping_sub(cycles), Relaxed);
            if closed {
                crate::listrepeat::closed(&mut repeat, self.kind, self.frame);
            }
            let mut inner = held(&self.inner);
            inner.repeat = repeat;
            inner.kept.push(chunk);
            if closed {
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                self.done.store(true, Release);
                self.moved.notify_all();
                drop(inner);
                // Submitted before it was translated: how long after.
                if let Some(late) = self.note_translated(now_us()) {
                    LATE[0].fetch_add(1, Relaxed);
                    LATE[1].fetch_add(late, Relaxed);
                    LATE[2].fetch_max(late, Relaxed);
                }
                give_back(kept);
                STATS[2].fetch_add(1, Relaxed);
                crate::queue::line_moved();
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            held(&BACKS).push(inner.back);
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// A list of ours, closed.
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    super::close(list);
    list
}

fn start() {
    let threads = std::env::var("DILIH_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or_else(|| dilih_core::cpu_budget::pick(dilih_core::cpu_budget::Pool::List, 8)).clamp(1, 32);
    for i in 0..threads {
        if let Err(e) = std::thread::Builder::new().name(format!("dilih-list-{i}")).spawn(move || worker(None)) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    THREADS.store(threads, Relaxed);
    // (The cycle counter's rate is measured from here on, for the line.)
    let _ = crate::checklean::cycles_per_ns();
    tracing::info!(threads, "list calls are written down and translated by threads of ours (DILIH_THIN=1)");
}

/// A translating thread. `spare`: its number among those of
/// `DILIH_THIN_MORE` ([`more`]), which translate only while the switch
/// counts them in.
fn worker(spare: Option<usize>) {
    crate::cores::keep_list_worker("dilih-list");
    crate::queue::no_drain_here();
    loop {
        if let Some(i) = spare {
            // Left out now: it looks again 20 times a second and takes
            // nothing meanwhile.
            while i >= more() {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        let recording = {
            let mut ready = held(&READY);
            loop {
                match ready.pop() {
                    Some(r) => break r,
                    None => ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let _zone = crate::timeline::span("list translation: a recording");
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
            crate::host::fail(format_args!("a thread that translates lists panicked"));
        }
    }
}

/// The translating threads started at the start ([`start`]), and those of
/// `DILIH_THIN_MORE` started since ([`start_more`]).
static THREADS: AtomicUsize = AtomicUsize::new(0);
static SPARES: AtomicUsize = AtomicUsize::new(0);
/// A thread of `DILIH_THIN_MORE` could not be started.
static NO_MORE: AtomicBool = AtomicBool::new(false);
/// The most threads `DILIH_THIN_MORE` adds.
const MORE_MOST: usize = 12;

/// How many translating threads work beside those of the start
/// (`DILIH_THIN_MORE=N`, 0 to 12; unset: [`MORE_DEFAULT`]; `=0` none).
///
/// Why: the title records a frame's lists in a burst, far faster than they
/// are translated (a call is a few words written against 3.5 us of
/// translation), so the whole frame's translation stands in the threads'
/// line early in the frame and the frame cannot be shorter than that work
/// over the threads there are. At 1440p with DLSS Quality (AO178, AO179)
/// the four threads were inside translation 216-221 ms of a 57-60 ms frame
/// (about 90-95 % of the wall clock), every recording was still in their line
/// when the title submitted it ("moved ahead in it" as many as lists), and
/// the thread that prepares submissions stood 12 ms a frame at lists or at
/// a wait behind them. More threads work the burst off sooner. (Eight at
/// the start once cost the preparing thread 6 ms, the launcher's note; that
/// was before it stood for them. Hence a number, and off.)
///
/// Live (`crate::live`): read once per submission, by the thread that
/// submits ([`submitted`], which starts the threads the first time they are
/// asked for), and by each of those threads before it takes a recording. It
/// only says how many threads take recordings from the line. One that is
/// counted out while it translates a recording finishes it (a recording is
/// one thread's from its first words in the line to the last there are,
/// whatever the switch says), and one that waited for work when the count
/// fell translates at most one more. Every recording is translated either
/// way, by one thread at a time and in its order.
fn more() -> usize {
    static N: crate::live::Switch = crate::live::Switch::new("DILIH_THIN_MORE", more_of);
    (N.get() as usize).min(MORE_MOST)
}

/// Threads [`more`] adds when `DILIH_THIN_MORE` is unset. Run AO183 (2026-12-04, 1440p, DLSS
/// Quality, live 3-way A/B, 4 rounds): 2 more gave fps 17.1 -> 18.3 (better in 4 of 4), the
/// preparing thread's stand 11.2 -> 4.6 ms; 4 more gave fps 18.6 but frames over 100 ms 1 -> 4
/// and a worst frame 103 -> 138 ms (stutter first), so 2. Picture clean.
const MORE_DEFAULT: u64 = 2;

/// `DILIH_THIN_MORE`'s text: a number, [`MORE_DEFAULT`] when unset or not a number.
fn more_of(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse().ok()).unwrap_or(MORE_DEFAULT)
}

/// Starts the threads of `DILIH_THIN_MORE` there are not yet, up to `wanted`.
#[cold]
fn start_more(wanted: usize) {
    // (Threads of the title that submit come here, perhaps several at once.)
    static STARTING: Mutex<()> = Mutex::new(());
    let _one = held(&STARTING);
    let base = THREADS.load(Relaxed);
    let have = SPARES.load(Relaxed);
    if have >= wanted {
        return;
    }
    for i in have..wanted.min(MORE_MOST) {
        if let Err(e) = std::thread::Builder::new().name(format!("dilih-list-{}", base + i)).spawn(move || worker(Some(i))) {
            // (Not asked for again: the threads there are go on.)
            tracing::warn!(error = %e, "a thread less to translate lists (DILIH_THIN_MORE)");
            NO_MORE.store(true, Relaxed);
            break;
        }
        SPARES.store(i + 1, Relaxed);
    }
    tracing::info!(
        threads = base,
        more = SPARES.load(Relaxed),
        "more threads translate lists (DILIH_THIN_MORE={wanted}; live: those past its number take nothing from the line)"
    );
}

/// Microseconds since the first call, never 0.
fn now_us() -> u64 {
    static BEGAN: OnceLock<std::time::Instant> = OnceLock::new();
    BEGAN.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64 + 1
}

/// [`Recording::submitted_at`] of one translated to its end before it was
/// submitted (or counted already).
const TRANSLATED_FIRST: u64 = u64::MAX;
/// Since the last line of the log: recordings submitted before they were
/// translated to their end, the microseconds from their submission to that
/// end (all of them, and the longest), and recordings submitted.
static LATE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    let urgent = urgent_on();
    let more = more();
    if more > SPARES.load(Relaxed) && !NO_MORE.load(Relaxed) {
        start_more(more);
    }
    let now = now_us();
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            if urgent && let Some(recording) = &front.recording {
                // Its last words go in at the front (`Front::hand_over`);
                // words in the line already are moved there.
                recording.urgent.store(true, Relaxed);
            }
            front.close();
            front.submitted = true;
            if urgent && let Some(recording) = &front.recording {
                hurry(recording);
            }
            if let Some(recording) = &front.recording {
                LATE[3].fetch_add(1, Relaxed);
                recording.note_submitted(now);
            }
            front.recording.clone()
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "list calls translated by threads of ours per frame (DILIH_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3]
    );
    let [first, moved, rushed] = [0, 1, 2].map(|i| URGENT_STATS[i].swap(0, Relaxed) as f64 / frames);
    if rush_on() || rushed > 0.0 {
        tracing::info!(
            "recordings rushed to the very front of the translating threads' line for a wait standing on them, per frame (DILIH_THIN_RUSH={}): {rushed:.1}",
            u8::from(rush_on())
        );
    }
    if urgent_on() || first + moved > 0.0 {
        tracing::info!(
            "recordings a submission waits for, per frame (DILIH_THIN_URGENT=1): {first:.1} put in the translating threads' line at its front, \
             {moved:.1} moved ahead in it"
        );
    }
    let [late, late_us, longest, of] = [0, 1, 2, 3].map(|i| LATE[i].swap(0, Relaxed) as f64);
    static SINCE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let wall_ms = held(&SINCE).replace(std::time::Instant::now()).map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
    let (threads, more) = (THREADS.load(Relaxed), more().min(SPARES.load(Relaxed)));
    if wall_ms > 0.0 {
        tracing::info!(
            "the translating threads' line, per frame: {:.1} of the {:.1} lists submitted were not translated to their end yet,              and were {:.1} ms after their submission on average (the longest {:.1}); the {} threads were inside translation              {:.0} % of the wall clock ({threads} and {more} more, DILIH_THIN_MORE={more}: live, 0 to {MORE_MOST})",
            late / frames,
            of / frames,
            late_us / late.max(1.0) / 1000.0,
            longest / 1000.0,
            threads + more,
            s[1] / 1000.0 * frames / wall_ms / (threads + more).max(1) as f64 * 100.0,
        );
    }
    // What one call costs: the figure a cut in translation should move.
    let cycles = ON_CPU.swap(0, Relaxed) as f64 / frames;
    let (wall, on_cpu) = call_cost(s[0], s[1], cycles, crate::checklean::cycles_per_ns());
    tracing::info!(
        "a translated list call cost {wall:.2} us of the wall clock, {on_cpu:.2} us of it on a processor ({:.0} calls a frame: {:.1} ms inside          translation on all threads, {:.1} ms of them on a processor, {:.1} ms blocked or pushed off it)",
        s[0],
        s[1] / 1000.0,
        on_cpu * s[0] / 1000.0,
        (wall - on_cpu) * s[0] / 1000.0,
    );
    direct::line(frames);
    crate::listreuse::line(frames);
    crate::listrepeat::line(frames);
    crate::tablerepeat::line(frames);
    crate::descriptor::host::view_reuse::line(frames);
    crate::descriptor::host::placed_offset::line(frames);
    crate::shadow::find_span_line(frames);
    crate::descriptor::host::list_keep::line(frames);
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES record_resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u64);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
    BEGIN_QUERY record_begin_query = crate::query::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY record_end_query = crate::query::end_query, (heap: This, kind: u32, index: u32);
    SAMPLE_MASK sample_mask = state::sample_mask, (mask: u64);
}

/// (`DILIH_QUERIES=1`) Whether a query call of `kind` is measured; if so the
/// recording holds `heap` until it is dropped: it is read when translated.
fn hold_query_heap(this: This, heap: This, kind: u32) -> bool {
    if kind > 1 || !crate::query::enabled() {
        return false;
    }
    if !heap.is_null()
        && let Some(recording) = &front(this).recording
    {
        held(&recording.inner).query_heaps.entry(heap as usize).or_insert_with(|| crate::query::Reference::heap(heap));
    }
    true
}

/// Recorded only when measured: otherwise they do nothing.
extern "system" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    if hold_query_heap(this, heap, kind) {
        record_begin_query(this, heap, kind, index);
    }
}

extern "system" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    if hold_query_heap(this, heap, kind) {
        record_end_query(this, heap, kind, index);
    }
}

extern "system" fn resolve_queries(this: This, heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64) {
    hold_query_heap(this, heap, kind);
    record_resolve_queries(this, heap, kind, first, count, buffer, offset);
}

/// 0x470 `OMSetSampleMaskX`: written down only with `DILIH_SAMPLE_MASK=1` (the draws then
/// pick their pipeline by it); nothing otherwise, as before.
extern "system" fn sample_mask_x(this: This, mask: u64) {
    if crate::pipeline::sample_mask_on() {
        sample_mask(this, mask);
    }
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
/// Work of ours (`super::external`), boxed.
const EXTERNAL: u64 = after(17);

/// Writes down work of ours at this place of a title list's stream
/// ([`super::external`]); gives it back if the list is not written down.
pub(super) fn put_external(this: This, work: super::External) -> Result<(), super::External> {
    if !wanted() || !on() {
        return Err(work);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(work);
    }
    front.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
    Ok(())
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    // What the groups ask is read here: their arrays are the title's, gone when this is translated.
    let [sync, access, info] = crate::barscope::Groups::read(count, groups).words();
    let words = [u64::from(count), sync, access, info];
    // (`DILIH_POOL_SHARE=1`) And the alias pool's members they take into use, after those.
    let taken = crate::poolshare::takes(count, groups);
    if taken.is_empty() {
        front(this).put(BARRIER_GROUPS, &words);
    } else {
        front(this).put(BARRIER_GROUPS, &[&words[..], &taken].concat());
    }
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Makes the calls of a stream on `list`: how many, and whether the last one
/// closed it. Once `left` says so only what must not be lost is done.
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        if op == EXTERNAL {
            // SAFETY: made by `put_external`, named once.
            let work = *unsafe { Box::from_raw(w[0] as *mut super::External) };
            // (A recording let go of drops it unrun.)
            if !skip {
                super::run_external(list, work);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => super::barrier_groups_as(
                list,
                n as u32,
                crate::barscope::Groups::of_words(w.get(1..).unwrap_or(&[])),
                w.get(4..).unwrap_or(&[]),
            ),
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed)
}

/// (`DILIH_LIST_REPEAT_COUNT`) What of a call's words only says where
/// something lies, or what memory held, and moves from frame to frame while
/// the call does the same; and which calls end a draw group.
fn repeat_class(op: u64) -> crate::listrepeat::Class {
    use crate::listrepeat::Class;
    const fn plain(op: Plain) -> u64 {
        op as u64
    }
    const COMPUTE_TABLE: u64 = plain(Plain::COMPUTE_TABLE);
    const GRAPHICS_TABLE: u64 = plain(Plain::GRAPHICS_TABLE);
    const COMPUTE_VIEW: u64 = plain(Plain::COMPUTE_VIEW);
    const GRAPHICS_VIEW: u64 = plain(Plain::GRAPHICS_VIEW);
    const DRAW: u64 = plain(Plain::DRAW);
    const DRAW_INDEXED: u64 = plain(Plain::DRAW_INDEXED);
    const DISPATCH: u64 = plain(Plain::DISPATCH);
    const DISPATCH_X: u64 = plain(Plain::DISPATCH_X);
    const DISPATCH_MESH: u64 = plain(Plain::DISPATCH_MESH);
    const DISPATCH_MESH_X: u64 = plain(Plain::DISPATCH_MESH_X);
    const EXECUTE_INDIRECT: u64 = plain(Plain::EXECUTE_INDIRECT);
    const COPY_BUFFER: u64 = plain(Plain::COPY_BUFFER);
    const COPY_MEMORY: u64 = plain(Plain::COPY_MEMORY);
    const RESOLVE_QUERIES: u64 = plain(Plain::RESOLVE_QUERIES);
    const WRITE32: u64 = plain(Plain::WRITE32);
    const WRITE64: u64 = plain(Plain::WRITE64);
    const WAIT_VALUE: u64 = plain(Plain::WAIT_VALUE);
    const WAIT_VALUE64: u64 = plain(Plain::WAIT_VALUE64);
    const SYNC: u64 = plain(Plain::SYNC);
    match op {
        // (slot, handle) and (slot, address).
        COMPUTE_TABLE | GRAPHICS_TABLE | COMPUTE_VIEW | GRAPHICS_VIEW => Class::places(0b10),
        DRAW | DRAW_INDEXED | DISPATCH | DISPATCH_X | DISPATCH_MESH => Class::DRAW,
        // (x, flags, indirect, payload).
        DISPATCH_MESH_X => Class::places(0b1100).draw(),
        // (signature, max, arguments, offset, count, count offset).
        EXECUTE_INDIRECT => Class::places(0b10_1000).draw(),
        // (dst, dst offset, src, src offset, len).
        COPY_BUFFER => Class::places(0b0_1010),
        // (dst, src, ..); (address, value, ..).
        COPY_MEMORY | WRITE32 | WRITE64 => Class::places(0b11),
        // (heap, kind, first, count, buffer, offset).
        RESOLVE_QUERIES => Class::places(0b10_0000),
        // (address, comparison, reference).
        WAIT_VALUE | WAIT_VALUE64 => Class::places(0b101),
        // (flags, control, address, size).
        SYNC => Class::places(0b100),
        // (given, address, size and format).
        INDEX_BUFFER => Class::places(0b10),
        // (start and count, given, then per view: address, size and stride).
        VERTEX_BUFFERS => Class::every(2, 2),
        // A box of ours.
        UPLOAD | EXTERNAL => Class::OURS,
        _ => Class::PLAIN,
    }
}

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = sample_mask_x as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 52] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
mod tests {
    /// Without urgent items the line is first come, first served; urgent
    /// items go ahead of the others, in their own order (from the fork's test).
    /// A call's cost is the frame's time inside translation over its calls,
    /// and its processor part never more than that.
    #[test]
    fn a_calls_cost_is_the_frames_over_its_calls() {
        // 60,000 calls in 210 ms, 150 ms of them on a processor at 3 cycles a nanosecond.
        let (wall, on_cpu) = call_cost(60_000.0, 210_000.0, 150e6 * 3.0, 3.0);
        assert!((wall - 3.5).abs() < 1e-9 && (on_cpu - 2.5).abs() < 1e-9, "{wall} {on_cpu}");
        // (A counter a little fast does not give more processor than clock.)
        assert_eq!(call_cost(1000.0, 2000.0, 9e9, 3.0), (2.0, 2.0));
        assert_eq!(call_cost(0.0, 0.0, 0.0, 3.0), (0.0, 0.0));
    }

    #[test]
    fn more_is_two_unless_given() {
        assert_eq!(super::more_of(None), 2);
        assert_eq!(super::more_of(Some("0")), 0);
        assert_eq!(super::more_of(Some(" 4 ")), 4);
        assert_eq!(super::more_of(Some("x")), 2);
    }

    #[test]
    fn urgent_recordings_go_ahead_in_their_own_order() {
        let mut line = super::Ready::new();
        for n in 1..=5 {
            line.push(n, false);
        }
        line.push(10, true);
        line.push(11, true);
        // 3 is in the line and not urgent: it goes behind 10 and 11.
        assert!(line.hurry(|&n| n == 3));
        // Urgent already, or not there: nothing moves.
        assert!(!line.hurry(|&n| n == 10));
        assert!(!line.hurry(|&n| n == 99));
        let order: Vec<i32> = std::iter::from_fn(|| line.pop()).collect();
        assert_eq!(order, vec![10, 11, 3, 1, 2, 4, 5]);
        assert_eq!(line.urgent, 0);
        // Rushed: to the very front, ahead of the urgent ones, from either part; urgent from then on.
        for n in 1..=4 {
            line.push(n, false);
        }
        line.push(10, true);
        line.push(11, true);
        assert!(line.rush(|&n| n == 3));
        assert!(line.rush(|&n| n == 11));
        assert!(!line.rush(|&n| n == 11));
        assert!(!line.rush(|&n| n == 99));
        assert_eq!(line.urgent, 3);
        let order: Vec<i32> = std::iter::from_fn(|| line.pop()).collect();
        assert_eq!(order, vec![11, 3, 10, 1, 2, 4]);
        assert_eq!(line.urgent, 0);
        // Off (nothing urgent): exactly as a plain queue.
        for n in 1..=3 {
            line.push(n, false);
        }
        let order: Vec<i32> = std::iter::from_fn(|| line.pop()).collect();
        assert_eq!(order, vec![1, 2, 3]);
    }

    use super::*;

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn a_recording_tells_how_long_after_its_submission_it_was_translated() {
        // Submitted first: the time between the two, once.
        let late = Recording::new(0);
        late.note_submitted(1_000);
        assert_eq!(late.note_translated(4_500), Some(3_500));
        assert_eq!(late.note_translated(9_000), None);
        // Translated first: not late, whenever it is submitted.
        let early = Recording::new(0);
        assert_eq!(early.note_translated(2_000), None);
        early.note_submitted(3_000);
        assert_eq!(early.note_translated(5_000), None);
        // Never submitted (reset by the title): nothing to tell.
        assert_eq!(Recording::new(0).note_translated(7), None);
        assert!(now_us() > 0);
    }

    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 14] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// (`DILIH_LIST_REPEAT_COUNT`) The words the count leaves out are the
    /// ones the calls write as places: per call as its method takes them.
    #[test]
    fn the_repeat_count_knows_each_calls_places() {
        use crate::listrepeat::Class;
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        let (index, vertex) = (IndexView::default(), [VertexView::default(); 3]);
        f.put_with(INDEX_BUFFER, &[1], &[bytes_of(&index, 1)]);
        f.put_with(VERTEX_BUFFERS, &[3 << 32, 1], &[bytes_of(vertex.as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        // An index view is its address and a word of size and format; a vertex view
        // likewise: the places are the words the class names.
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (INDEX_BUFFER, 3));
        assert_eq!(repeat_class(INDEX_BUFFER), Class::places(0b10));
        assert_eq!((s[4] & 0xffff, s[4] >> 16), (VERTEX_BUFFERS, 2 + 3 * 2));
        assert_eq!(repeat_class(VERTEX_BUFFERS), Class::every(2, 2));
        assert_eq!((size_of::<IndexView>(), size_of::<VertexView>()), (16, 16));
        // Tables and root views: the handle or address, not the slot.
        for op in [Plain::COMPUTE_TABLE, Plain::GRAPHICS_TABLE, Plain::COMPUTE_VIEW, Plain::GRAPHICS_VIEW] {
            assert_eq!(repeat_class(op as u64), Class::places(0b10));
        }
        // Draws end a group and have no place; an indirect execution's offsets are places.
        for op in [Plain::DRAW, Plain::DRAW_INDEXED, Plain::DISPATCH, Plain::DISPATCH_X, Plain::DISPATCH_MESH] {
            assert_eq!(repeat_class(op as u64), Class::DRAW);
        }
        assert_eq!(repeat_class(Plain::EXECUTE_INDIRECT as u64), Class::places(0b10_1000).draw());
        // Our boxes are in no hash; state calls are whole.
        assert_eq!(repeat_class(UPLOAD), Class::OURS);
        assert_eq!(repeat_class(EXTERNAL), Class::OURS);
        for op in [Plain::SET_PIPELINE as u64, Plain::TOPOLOGY as u64, RESET, CLOSE, TARGETS, BARRIER, GRAPHICS_CONSTANTS, HEAPS] {
            assert_eq!(repeat_class(op), Class::PLAIN);
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    #[allow(unused_assignments)] // `record` read `slot` through its pointer
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }
}
