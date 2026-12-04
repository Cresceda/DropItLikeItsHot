//! (`DILIH_COPY_FANOUT=<n>`, live; unset or `0`: off, as before) Large copies of title memory
//! cut in pieces and done by `n` threads of their own beside the thread that asks for them.
//!
//! **What it covers.** The two places every byte the submitting thread copies out of title memory
//! goes through: a copy's refresh takes its stale runs in [`Shadow::take_all`] (the runs of one
//! refresh, together), and [`crate::host::copy_mapped`] reads title memory for the title's own
//! buffer copies run on the CPU (`Step::Copy`), fills, whole refreshes of unwatched ranges and the
//! runs a refresh takes. A refresh of [`LEAST`] bytes or more is cut in pieces of [`PIECE`] (whole
//! 64 KiB pages); so is a single read of that size whose source and destination do not overlap.
//!
//! **Why threads of its own.** The refresh helpers (`crate::shadow::wide`, `dilih-wide-N`) share
//! one queue, and a thread that waits on them takes whatever is queued. With refreshes cut in
//! slices (`DILIH_FRONT_SPLIT`, on) a slice holding its copy's `copied` lock and waiting on the
//! helpers could take another slice of the same copy, which waits for that lock: so a refresh's
//! take is never spread there (`crate::shadow::alone`), and each slice of up to 4 MiB, or a whole
//! refresh before shaders get a range (`flush_one`), ran on one thread. Here the thread that asks
//! works only on the pieces of its own call, and the fan-out threads only on pieces: a piece reads
//! title memory and writes the copy (or the destination) and waits for nothing that a thread
//! waiting here could hold, so nothing can wait in a circle.
//!
//! **Order.** A call returns only when every piece of it is done, so what comes after it (the
//! copy's notes of what it took, the card's dirty ranges sent before the submission, snapshots,
//! the step that gives the range to shaders, the next step that writes title memory, copy-backs and
//! write-watch askings) sees exactly what the one-thread copy left. The pieces of a call lie apart:
//! the runs of a refresh do not overlap, and a read whose source and destination overlap is not
//! cut. Guard pages and pages not mapped behave per piece as per copy: a piece that meets one
//! fails as the whole read would (the caller then reads it again its usual way), and the fault
//! handler and the safe copy are per thread (the refresh helpers read title memory the same way).
//!
//! **Live.** The value is read at each copy; the threads are started the first time they are
//! wanted, up to the most asked for, and kept: `0` again leaves them asleep. `auto`: the PC's spare
//! fast cores by `dilih_core::cpu_budget` (fast cores less the submitting thread and the title's
//! reserve; 3 on 8 cores), 1 to 6.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use super::{PAGE, Shadow};

/// The bytes of a piece (whole pages).
pub(crate) const PIECE: usize = 256 << 10;
/// Copies of this many bytes and more are cut in pieces.
pub(crate) const LEAST: usize = 2 * PIECE;
/// Fan-out threads at most.
const MOST: usize = 8;

static S: crate::live::Switch = crate::live::Switch::new("DILIH_COPY_FANOUT", read_switch);

/// The switch's value: the fan-out threads (0: off).
fn read_switch(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        None | Some("" | "0" | "off") => 0,
        Some("auto" | "on") => auto() as u64,
        Some(n) => n.parse::<u64>().map_or(0, |n| n.min(MOST as u64)),
    }
}

/// `auto`: the spare fast cores of this PC (fast cores less the submitting thread's and the
/// title's), 1 to 6.
fn auto() -> usize {
    dilih_core::cpu_budget::Budget::of(dilih_core::cpu_budget::this_pc()).spare.clamp(1, 6)
}

/// The fan-out threads asked for now (0: off).
pub(crate) fn threads() -> usize {
    S.get() as usize
}

/// Where a copy came from, for the line.
#[derive(Clone, Copy)]
pub(crate) enum Site {
    /// A copy's refresh ([`Shadow::take_all`]).
    Refresh,
    /// A read of title memory (`crate::host::copy_mapped`).
    Read,
}

// Counters since the last line.
/// Calls cut in pieces, their bytes (refreshes, reads), pieces, pieces the fan-out threads did.
const F_CALLS: usize = 0;
const F_REFRESH_BYTES: usize = 1;
const F_READ_BYTES: usize = 2;
const F_PIECES: usize = 3;
const F_HELPED: usize = 4;
/// Nanoseconds of pieces on all threads, of them on the fan-out threads.
const F_WORK_NS: usize = 5;
const F_HELPER_NS: usize = 6;
/// Nanoseconds the asking threads stood in the calls (wall); of the calls not made by the
/// refresh helpers (the submitting thread's): wall, and their pieces' work on all threads.
const F_WALL_NS: usize = 7;
const F_OWN_WALL_NS: usize = 8;
const F_OWN_WORK_NS: usize = 9;
/// Copies of [`LEAST`] and more done on one thread (off, or source and destination overlap):
/// count, bytes (refreshes, reads), nanoseconds, of them not on the refresh helpers.
const S_CALLS: usize = 10;
const S_REFRESH_BYTES: usize = 11;
const S_READ_BYTES: usize = 12;
const S_NS: usize = 13;
const S_OWN_NS: usize = 14;
const N: usize = 15;
static C: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

/// (`DILIH_COPY_FANOUT_WHERE=1`, read once; a measurement) Where the submitting thread's copy time
/// goes, every size: its refreshes (asking, walking and taking: count, ns, bytes), of them the
/// bytes taken by size class ([`class`]: ns, bytes), its reads of title memory outside refreshes
/// (the title's buffer copies, fills) by size class, and its wall in the refresh helpers' calls
/// (`crate::shadow::wide`: count, ns). The refresh helpers' and fan-out threads' own are not counted.
const W_REFRESH: usize = 0;
const W_TAKE: usize = 3;
const W_READ: usize = 11;
const W_WIDE: usize = 19;
/// Of the submitting thread's `wide_each` calls: numbers, their ns summed, the longest's ns summed
/// over the calls, and the wall of those calls.
const W_ITEMS: usize = 21;
const WN: usize = 25;
static W: [AtomicU64; WN] = [const { AtomicU64::new(0) }; WN];
/// The size classes: under 64 KiB, 256 KiB, [`LEAST`], and the rest.
const CLASSES: [&str; 4] = ["< 64 KiB", "64-256 KiB", "256-512 KiB", ">= 512 KiB"];

fn class(bytes: usize) -> usize {
    match bytes {
        b if b < 64 << 10 => 0,
        b if b < 256 << 10 => 1,
        b if b < LEAST => 2,
        _ => 3,
    }
}

/// Whether the breakdown is counted.
fn where_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_COPY_FANOUT_WHERE").is_ok_and(|v| v.trim() == "1"))
}

/// A refresh (`crate::host`'s `Batch::update`) begins on this thread: its time, if counted.
pub(crate) fn refresh_begin() -> Option<Instant> {
    (where_on() && !on_helper()).then(|| {
        IN_REFRESH.set(true);
        Instant::now()
    })
}

/// ... and ends, having copied `bytes`.
pub(crate) fn refresh_end(began: Option<Instant>, bytes: usize) {
    if let Some(began) = began {
        IN_REFRESH.set(false);
        W[W_REFRESH].fetch_add(1, Ordering::Relaxed);
        W[W_REFRESH + 1].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        W[W_REFRESH + 2].fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// This thread's wall in a call of the refresh helpers, if counted.
pub(crate) fn wide_begin() -> Option<Instant> {
    (where_on() && !on_helper()).then(Instant::now)
}

pub(crate) fn wide_end(began: Option<Instant>) {
    if let Some(began) = began {
        W[W_WIDE].fetch_add(1, Ordering::Relaxed);
        W[W_WIDE + 1].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// (`DILIH_COPY_FANOUT_WHERE`) The items of one `wide_each` call of the submitting thread: when
/// it began, their ns summed, the longest.
pub(crate) type Items = Option<Arc<(Instant, AtomicU64, AtomicU64)>>;

/// A `wide_each` call of `n` numbers begins: timed if counted.
pub(crate) fn items_begin(n: usize) -> Items {
    (where_on() && !on_helper() && n > 1).then(|| Arc::new((Instant::now(), AtomicU64::new(0), AtomicU64::new(0))))
}

/// `work`, timed into `items` if there are any.
pub(crate) fn timed_items(items: Items, work: impl Fn(usize) + Send + Sync + 'static) -> impl Fn(usize) + Send + Sync + 'static {
    move |i| match &items {
        None => work(i),
        Some(t) => {
            let began = Instant::now();
            work(i);
            let ns = began.elapsed().as_nanos() as u64;
            t.1.fetch_add(ns, Ordering::Relaxed);
            t.2.fetch_max(ns, Ordering::Relaxed);
        }
    }
}

/// ... and the call ends.
pub(crate) fn items_end(items: Items) {
    if let Some(t) = items {
        W[W_ITEMS].fetch_add(1, Ordering::Relaxed);
        W[W_ITEMS + 1].fetch_add(t.1.load(Ordering::Relaxed), Ordering::Relaxed);
        W[W_ITEMS + 2].fetch_add(t.2.load(Ordering::Relaxed), Ordering::Relaxed);
        W[W_ITEMS + 3].fetch_add(t.0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// A copy of `bytes` at `at` ([`W_TAKE`] or [`W_READ`]) done on this thread since `began`.
fn where_copied(at: usize, began: Option<Instant>, bytes: usize) {
    if let Some(began) = began {
        let c = class(bytes);
        W[at + 2 * c].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        W[at + 2 * c + 1].fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// The breakdown since the last call, taken.
pub(crate) fn take_where() -> [u64; WN] {
    std::array::from_fn(|i| W[i].swap(0, Ordering::Relaxed))
}

/// The breakdown's text over `frames` frames (empty if nothing was counted).
pub(crate) fn where_text(w: &[u64; WN], frames: f64) -> String {
    if w.iter().all(|&v| v == 0) {
        return String::new();
    }
    let frames = frames.max(1.0);
    let ms = |i: usize| w[i] as f64 / 1e6 / frames;
    let mb = |i: usize| w[i] as f64 / 1e6 / frames;
    let classes = |at: usize| {
        CLASSES.iter().enumerate().map(|(c, name)| format!("{name} {:.2} ms {:.1} MB", ms(at + 2 * c), mb(at + 2 * c + 1))).collect::<Vec<_>>().join(", ")
    };
    format!(
        "the submitting thread's copies per frame (DILIH_COPY_FANOUT_WHERE): {:.0} refreshes of its own {:.2} ms, {:.1} MB; \
         bytes they took: {}; reads outside refreshes: {}; standing in the refresh helpers' calls {:.0} times, {:.2} ms; of them spread over numbers {:.0} calls, {:.2} ms wall for {:.2} ms of work on all threads, the longest number of each {:.2} ms in all",
        w[W_REFRESH] as f64 / frames,
        ms(W_REFRESH + 1),
        mb(W_REFRESH + 2),
        classes(W_TAKE),
        classes(W_READ),
        w[W_WIDE] as f64 / frames,
        ms(W_WIDE + 1),
        w[W_ITEMS] as f64 / frames,
        ms(W_ITEMS + 3),
        ms(W_ITEMS + 1),
        ms(W_ITEMS + 2),
    )
}

fn add(i: usize, n: u64) {
    C[i].fetch_add(n, Ordering::Relaxed);
}

thread_local! {
    /// Whether this thread is one of the refresh helpers (`dilih-wide-N`), known at its first copy.
    static HELPER: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Inside a copy counted as left on one thread: the reads it makes are not counted again.
    static COUNTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// (`DILIH_COPY_FANOUT_WHERE`) Inside a refresh counted on this thread.
    static IN_REFRESH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread is a refresh helper or a fan-out thread: its copies are not the submitting
/// thread's wait.
fn on_helper() -> bool {
    HELPER.with(|h| {
        *h.get().get_or_insert_with(|| {
            std::thread::current().name().is_some_and(|n| n.starts_with("dilih-wide") || n.starts_with("dilih-fanout"))
        })
    })
}

/// One call's pieces: given out by one counter, each done exactly once.
struct Task {
    n: usize,
    next: AtomicUsize,
    left: AtomicUsize,
    /// The work, its borrow's lifetime erased: [`fan`] does not return before `left` is 0, and a
    /// thread calls it only with a number it took below `n`.
    work: *const (dyn Fn(usize) + Sync),
    done: (Mutex<bool>, Condvar),
    helped: AtomicUsize,
    helper_ns: AtomicU64,
    work_ns: AtomicU64,
    panicked: AtomicBool,
}

// SAFETY: `work` is `Sync` and outlives every use of it (see the field).
unsafe impl Send for Task {}
// SAFETY: as above; the rest is atomics and a lock.
unsafe impl Sync for Task {}

impl Task {
    /// Takes pieces until none is left.
    fn run(&self, helper: bool) {
        loop {
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            if i >= self.n {
                self.next.store(self.n, Ordering::Relaxed);
                return;
            }
            let began = Instant::now();
            // SAFETY: `i < n`: the caller of `fan` is still waiting for this piece.
            let work = unsafe { &*self.work };
            if std::panic::catch_unwind(AssertUnwindSafe(|| work(i))).is_err() {
                self.panicked.store(true, Ordering::Relaxed);
            }
            let ns = began.elapsed().as_nanos() as u64;
            self.work_ns.fetch_add(ns, Ordering::Relaxed);
            if helper {
                self.helped.fetch_add(1, Ordering::Relaxed);
                self.helper_ns.fetch_add(ns, Ordering::Relaxed);
            }
            if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                *self.done.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                self.done.1.notify_all();
            }
        }
    }

    fn wait(&self) {
        // A piece takes some tens of microseconds: a short spin first.
        let began = Instant::now();
        while self.left.load(Ordering::Acquire) > 0 && began.elapsed().as_micros() < 20 {
            std::hint::spin_loop();
        }
        if self.left.load(Ordering::Acquire) > 0 {
            let mut finished = self.done.0.lock().unwrap_or_else(|e| e.into_inner());
            while !*finished {
                finished = self.done.1.wait(finished).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

/// The fan-out threads: the calls they may help with, and how many there are.
struct Pool {
    queue: Mutex<std::collections::VecDeque<Arc<Task>>>,
    more: Condvar,
    started: AtomicUsize,
    starting: Mutex<()>,
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool {
        queue: Mutex::new(std::collections::VecDeque::new()),
        more: Condvar::new(),
        started: AtomicUsize::new(0),
        starting: Mutex::new(()),
    })
}

/// At least `n` fan-out threads (at most [`MOST`]); how many there are.
fn start(n: usize) -> usize {
    let pool = self::pool();
    let n = n.min(MOST);
    if pool.started.load(Ordering::Acquire) >= n {
        return pool.started.load(Ordering::Acquire);
    }
    let _one = pool.starting.lock().unwrap_or_else(|e| e.into_inner());
    while pool.started.load(Ordering::Acquire) < n {
        let i = pool.started.load(Ordering::Acquire);
        let spawned = std::thread::Builder::new().name(format!("dilih-fanout-{i}")).spawn(|| {
            crate::cores::keep_helper_on_fast_cores("dilih-fanout");
            let mut priority = crate::cores::Priority::new();
            let pool = self::pool();
            loop {
                let task = {
                    let mut queue = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(task) = queue.pop_front() {
                            break task;
                        }
                        queue = pool.more.wait(queue).unwrap_or_else(|e| e.into_inner());
                    }
                };
                priority.keep();
                task.run(true);
            }
        });
        if spawned.is_err() {
            break;
        }
        pool.started.fetch_add(1, Ordering::AcqRel);
    }
    pool.started.load(Ordering::Acquire)
}

/// Runs `work` with every number under `n` on up to `threads` fan-out threads and this one, and
/// returns when every number is done. This thread works only on these numbers.
fn fan(n: usize, threads: usize, bytes: u64, site: Site, work: &(dyn Fn(usize) + Sync)) {
    let began = Instant::now();
    let helpers = start(threads).min(n.saturating_sub(1));
    // SAFETY: only the lifetime is erased; `fan` waits below for every piece, so no thread uses
    // `work` after it returns (a thread holding the task later finds no number left).
    let work: &'static (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), _>(work) };
    let task = Arc::new(Task {
        n,
        next: AtomicUsize::new(0),
        left: AtomicUsize::new(n),
        work,
        done: (Mutex::new(n == 0), Condvar::new()),
        helped: AtomicUsize::new(0),
        helper_ns: AtomicU64::new(0),
        work_ns: AtomicU64::new(0),
        panicked: AtomicBool::new(false),
    });
    if helpers > 0 {
        let pool = pool();
        {
            let mut queue = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
            for _ in 0..helpers {
                queue.push_back(task.clone());
            }
        }
        (0..helpers).for_each(|_| pool.more.notify_one());
    }
    task.run(false);
    task.wait();
    let wall = began.elapsed().as_nanos() as u64;
    let work_ns = task.work_ns.load(Ordering::Relaxed);
    add(F_CALLS, 1);
    add(if matches!(site, Site::Refresh) { F_REFRESH_BYTES } else { F_READ_BYTES }, bytes);
    add(F_PIECES, n as u64);
    add(F_HELPED, task.helped.load(Ordering::Relaxed) as u64);
    add(F_WORK_NS, work_ns);
    add(F_HELPER_NS, task.helper_ns.load(Ordering::Relaxed));
    add(F_WALL_NS, wall);
    if !on_helper() {
        add(F_OWN_WALL_NS, wall);
        add(F_OWN_WORK_NS, work_ns);
    }
    if task.panicked.load(Ordering::Relaxed) {
        panic!("a piece of a copy cut in pieces (DILIH_COPY_FANOUT) panicked");
    }
}

/// A copy of `bytes` on one thread that could have been cut: begun (`None` below [`LEAST`], or
/// inside one counted already).
fn alone_begin(bytes: usize) -> Option<Instant> {
    (bytes >= LEAST && !COUNTED.replace(true)).then(Instant::now)
}

/// ... and done.
fn alone_end(began: Option<Instant>, bytes: usize, site: Site) {
    let Some(began) = began else {
        return;
    };
    COUNTED.set(false);
    let ns = began.elapsed().as_nanos() as u64;
    add(S_CALLS, 1);
    add(if matches!(site, Site::Refresh) { S_REFRESH_BYTES } else { S_READ_BYTES }, bytes as u64);
    add(S_NS, ns);
    if !on_helper() {
        add(S_OWN_NS, ns);
    }
}

/// [`Shadow::take_all`] on one thread, counted when it could have been cut.
pub(super) fn take_alone(shadow: &Shadow, runs: Vec<(usize, usize, bool)>, bytes: usize) {
    let began = alone_begin(bytes);
    let counted = (where_on() && !on_helper()).then(Instant::now);
    for (from, to, known) in runs {
        shadow.take(from, to, known);
    }
    where_copied(W_TAKE, counted, bytes);
    alone_end(began, bytes, Site::Refresh);
}

/// [`Shadow::take_all`] in pieces if the switch is on and the runs are long enough (`true`: done).
pub(super) fn take_all(shadow: &Shadow, runs: &[(usize, usize, bool)], bytes: usize) -> bool {
    take_all_with(threads(), shadow, runs, bytes)
}

/// [`take_all`] with `threads` fan-out threads (0: not cut).
fn take_all_with(threads: usize, shadow: &Shadow, runs: &[(usize, usize, bool)], bytes: usize) -> bool {
    if bytes < LEAST || threads == 0 {
        return false;
    }
    let parts = pieces_of(runs);
    fan(parts.len(), threads, bytes as u64, Site::Refresh, &|i| {
        let (from, to, known) = parts[i];
        shadow.take(from, to, known);
    });
    true
}

/// The runs `(from, to, known)` cut in pieces of whole pages, [`PIECE`] at most.
fn pieces_of(runs: &[(usize, usize, bool)]) -> Vec<(usize, usize, bool)> {
    let mut parts = Vec::with_capacity(runs.iter().map(|r| (r.1 - r.0) / PIECE + 1).sum());
    for &(from, to, known) in runs {
        let mut at = from;
        while at < to {
            let next = ((at / PAGE) * PAGE + PIECE).min(to);
            parts.push((at, next, known));
            at = next;
        }
    }
    parts
}

/// `read(src, dst, len)` (`crate::host::copy_mapped`'s read of title memory), in pieces if the
/// switch is on, `len` is long enough and source and destination lie apart: `true` if every byte
/// was read (any piece failing fails it, as the whole read would).
pub(crate) fn read(src: *const u8, dst: *mut u8, len: usize, read: fn(*const u8, *mut u8, usize) -> bool) -> bool {
    read_with(threads(), src, dst, len, read)
}

/// [`read`] with `threads` fan-out threads (0: not cut).
fn read_with(threads: usize, src: *const u8, dst: *mut u8, len: usize, read: fn(*const u8, *mut u8, usize) -> bool) -> bool {
    let (s, d) = (src as usize, dst as usize);
    let apart = s.saturating_add(len) <= d || d.saturating_add(len) <= s;
    if !(apart && len >= LEAST && threads > 0) {
        let began = alone_begin(len);
        let counted = (where_on() && !on_helper() && !IN_REFRESH.get()).then(Instant::now);
        let done = read(src, dst, len);
        where_copied(W_READ, counted, len);
        alone_end(began, len, Site::Read);
        return done;
    }
    let failed = AtomicBool::new(false);
    fan(len.div_ceil(PIECE), threads, len as u64, Site::Read, &|i| {
        let at = i * PIECE;
        let n = PIECE.min(len - at);
        if !read((s + at) as *const u8, (d + at) as *mut u8, n) {
            failed.store(true, Ordering::Relaxed);
        }
    });
    !failed.load(Ordering::Relaxed)
}

/// The counters since the last call, taken (for the replay bench and the line).
pub(crate) fn take_counts() -> [u64; N] {
    std::array::from_fn(|i| C[i].swap(0, Ordering::Relaxed))
}

/// The counters' text over `frames` frames and `secs` seconds.
pub(crate) fn text(c: &[u64; N], frames: f64, secs: f64) -> String {
    let frames = frames.max(1.0);
    let ms = |i: usize| c[i] as f64 / 1e6 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let per = |i: usize| c[i] as f64 / frames;
    let helped = if c[F_PIECES] == 0 { 0.0 } else { 100.0 * c[F_HELPED] as f64 / c[F_PIECES] as f64 };
    let threads = threads();
    let busy = if threads == 0 || secs <= 0.0 { 0.0 } else { 100.0 * c[F_HELPER_NS] as f64 / 1e9 / (secs * threads as f64) };
    let switch = match threads {
        0 => "DILIH_COPY_FANOUT off".to_owned(),
        n => format!("DILIH_COPY_FANOUT={n}"),
    };
    format!(
        "copy fan-out ({switch}), per frame: {:.1} MB cut in pieces ({:.1} of refreshes, {:.1} of reads) in {:.1} copies, \
         {:.0} pieces ({helped:.0}% by the fan-out threads); the submitting thread stood {:.2} ms in them for {:.2} ms of work \
         (saved ~{:.2} ms; all callers {:.2} ms for {:.2}), fan-out threads busy {busy:.0}%; left on one thread: {:.1} copies \
         of 512 KiB and more, {:.1} MB ({:.1} of refreshes, {:.1} of reads), {:.2} ms ({:.2} on the submitting thread)",
        mb(F_REFRESH_BYTES) + mb(F_READ_BYTES),
        mb(F_REFRESH_BYTES),
        mb(F_READ_BYTES),
        per(F_CALLS),
        per(F_PIECES),
        ms(F_OWN_WALL_NS),
        ms(F_OWN_WORK_NS),
        (ms(F_OWN_WORK_NS) - ms(F_OWN_WALL_NS)).max(0.0),
        ms(F_WALL_NS),
        ms(F_WORK_NS),
        per(S_CALLS),
        mb(S_REFRESH_BYTES) + mb(S_READ_BYTES),
        mb(S_REFRESH_BYTES),
        mb(S_READ_BYTES),
        ms(S_NS),
        ms(S_OWN_NS),
    )
}

/// Every 5 s at the frame-rate line (target `dilih_gpu::host`): nothing while nothing was copied
/// at [`LEAST`] or more.
pub(crate) fn line(frames: f64) {
    static WINDOW: Mutex<Option<(Instant, f64)>> = Mutex::new(None);
    let (frames, secs) = {
        let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let (since, n) = w.get_or_insert((Instant::now(), 0.0));
        *n += frames;
        let secs = since.elapsed().as_secs_f64();
        if secs < 5.0 {
            return;
        }
        let n = n.max(1.0);
        *w = Some((Instant::now(), 0.0));
        (n, secs)
    };
    let w = where_text(&take_where(), frames);
    if !w.is_empty() {
        tracing::info!(target: "dilih_gpu::host", "{w}");
    }
    let c = take_counts();
    if c[F_CALLS] == 0 && c[S_CALLS] == 0 {
        return;
    }
    tracing::info!(target: "dilih_gpu::host", "{}", text(&c, frames, secs));
}

#[cfg(test)]
mod tests;
