//! (`DILIH_WIDE_SPIN`, `DILIH_WIDE_INLINE_US`, `DILIH_WIDE_MEASURE`; live, all off by default) How
//! work is handed to the refresh helpers (`dilih-wide-N`, [`super::wide`]) and taken back.
//!
//! **The cost.** The submitting thread spreads a submission's refreshes, fills and texture
//! refreshes over the helpers in a few dozen calls a frame (`wide_each`). Each call queues its
//! jobs, wakes helpers that sleep on the queue's condition variable, works with them and then
//! sleeps on its own until the last job is done. A sleeping thread is running again tens of
//! microseconds after it is woken; most calls are shorter than that. So the call's time is the
//! hand-off, not the work (`DILIH_COPY_FANOUT_WHERE`: 2.7 ms in 54 calls a frame for a longest
//! piece of 0.7 ms in all, in the submit bench).
//!
//! **What this counts** (always, a few clock reads a call): for the calls of threads that are
//! not helpers, the time handing out, the time before a helper began (woken or found awake),
//! the time the caller stood after its own share and of it after the last job was done (its
//! own wake-up), the calls no helper took part in, and the gaps between calls. With
//! `DILIH_WIDE_MEASURE=1` also the work of each call's numbers on all threads, by size.
//!
//! **The switches.**
//! - `DILIH_WIDE_SPIN=<us>` (at most 2,000): a helper that finishes a job stays awake (a pause
//!   loop that yields its processor to any thread ready on it every [`YIELD_NS`]) while a call
//!   began or ended less than `<us>` ago, taking the next call's jobs without a wake-up; the
//!   caller waits awake for its call's last job up to `<us>` before it sleeps. Was a read-once
//!   variable with the caller's part and a fixed wait for helpers; now live.
//!   `DILIH_WIDE_SPIN_HELPERS=<n>` (unset: 1) is how many helpers may be awake so at once: one
//!   awake taker starts a call's work at once, and each one awake costs a processor.
//! - `DILIH_WIDE_INLINE_US=<us>` (at most 2,000): a call's numbers (or jobs) are done on the
//!   calling thread alone, one after the other, until `<us>` have passed; only what is left then
//!   is handed out. A short call hands nothing out and wakes nobody.
//!
//! **Order and correctness.** `wide` and `wide_each` promise only that every job (number) is
//! done exactly once, and that all are done, with their writes visible, before the call returns.
//! Nothing orders the jobs among themselves or says which thread runs one. Both switches keep
//! that: the numbers are given out by the same counter (`fetch_add`), so the caller's numbers
//! before the hand-off and the helpers' after it are disjoint and together all; jobs done alone
//! are popped from the caller's own list before any is queued. A call's prefix done by the
//! caller alone is a schedule today's code already runs whenever the helpers wake late (the
//! caller takes the queued jobs itself). The return still waits for the call's `left` count to
//! reach 0 (`AcqRel` decrement after each job, `Acquire` load by the caller), awake or asleep,
//! so every job's writes are visible after it. Spinning changes only when a thread looks at the
//! queue: the queue is still taken under its mutex, `there` is only a hint to look. No thread
//! waits for another while holding a lock it took here.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

static SPIN: crate::live::Switch = crate::live::Switch::new("DILIH_WIDE_SPIN", spin_us_of);
static INLINE: crate::live::Switch = crate::live::Switch::new("DILIH_WIDE_INLINE_US", us_of);
static MEASURE: crate::live::Switch = crate::live::Switch::new("DILIH_WIDE_MEASURE", crate::live::one);
static SPIN_HELPERS: crate::live::Switch = crate::live::Switch::new("DILIH_WIDE_SPIN_HELPERS", crate::live::number);

/// (`DILIH_WIDE_SPIN_HELPERS=<n>`, unset or 0: 1) How many helpers may stay awake at once: the
/// first job of a call wants one awake taker; the others are woken as before. Each one awake
/// costs a processor for the window.
fn spin_helpers() -> usize {
    #[cfg(test)]
    if TEST[2].load(Relaxed) != u64::MAX {
        return TEST[2].load(Relaxed).max(1) as usize;
    }
    SPIN_HELPERS.get().max(1) as usize
}

/// Helpers awake now ([`helper_stay`]).
static SPINNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Microseconds of a switch's text: at most 2,000; 0 unset or not a number.
pub(super) fn us_of(text: Option<&str>) -> u64 {
    crate::live::number(text).min(2_000)
}

/// `DILIH_WIDE_SPIN`: 100 us unless given (`=0` off). Run AO149 (live A/B/C, 6 rounds): with one
/// helper awake, frames over 100 ms 10 -> 8, worst 197 -> 140 ms, p99 122 -> 109 ms, fps +0.3 (4 of 6
/// rounds), the title's threads not slowed (title other 227 -> 220 ms a frame); about 6 ms of a spare
/// core a frame.
pub(super) fn spin_us_of(text: Option<&str>) -> u64 {
    if text.is_none() { 100 } else { us_of(text) }
}

/// A spinning helper yields its processor this often (ns): a thread ready on that processor (the
/// title's, when the processor is full) runs then.
const YIELD_NS: u64 = 20_000;

/// (Tests) Values used instead of the switches' (`u64::MAX`: the switch's).
#[cfg(test)]
pub(super) static TEST: [AtomicU64; 3] = [const { AtomicU64::new(u64::MAX) }; 3];

/// (`DILIH_WIDE_SPIN`) Microseconds to stay awake (0: off).
pub(super) fn spin_us() -> u64 {
    #[cfg(test)]
    if TEST[0].load(Relaxed) != u64::MAX {
        return TEST[0].load(Relaxed);
    }
    SPIN.get()
}

/// (`DILIH_WIDE_INLINE_US`) Microseconds a call works alone first (0: off).
pub(super) fn inline_us() -> u64 {
    #[cfg(test)]
    if TEST[1].load(Relaxed) != u64::MAX {
        return TEST[1].load(Relaxed);
    }
    INLINE.get()
}

/// (`DILIH_WIDE_MEASURE`) Each number's work timed.
pub(super) fn measure() -> bool {
    MEASURE.on()
}

fn now_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

thread_local! {
    /// This thread is a refresh helper.
    static HELPER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// (A helper) Its last job was found after a sleep on the queue (not awake).
    static WOKEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The calling thread is a refresh helper (at its start).
pub(super) fn i_am_helper() {
    HELPER.set(true);
}

fn on_helper() -> bool {
    HELPER.get()
}

/// (A helper) It found its next job after a sleep (`true`) or awake.
pub(super) fn woken(yes: bool) {
    WOKEN.set(yes);
}

/// (`DILIH_WIDE_SPIN`) Until when (as [`now_ns`]) helpers stay awake.
static AWAKE_UNTIL: AtomicU64 = AtomicU64::new(0);

fn keep_awake(now: u64) {
    let us = spin_us();
    if us > 0 {
        AWAKE_UNTIL.fetch_max(now + us * 1_000, Relaxed);
    }
}

// The counters (since the last line).
const CALLS: usize = 0;
const NUMBERS: usize = 1;
const ALONE: usize = 2;
const NO_HELPER: usize = 3;
const WALL: usize = 4;
const HANDING: usize = 5;
/// Before the first helper began: sum, calls (woken), sum, calls (found awake).
const FIRST: usize = 6;
const IDLE: usize = 10;
const TAIL: usize = 11;
const SLEPT: usize = 12;
const SLEPT_TAIL: usize = 13;
const AWAKE_HIT: usize = 14;
const AWAKE_TAIL: usize = 15;
const CALLER_AWAKE_NS: usize = 16;
/// Helpers' stays: found work, ran out, ns awake.
const STAY: usize = 17;
/// Gaps between calls: under 25, 100, 250, 1,000 us, and more.
const GAPS: usize = 20;
const GAP_EDGES: [u64; 4] = [25_000, 100_000, 250_000, 1_000_000];
/// (`DILIH_WIDE_MEASURE`) By the call's work on all threads (under 25, 100, 400 us, more): calls,
/// wall, work.
const BY_WORK: usize = 25;
const WORK_EDGES: [u64; 3] = [25_000, 100_000, 400_000];
const N: usize = BY_WORK + 12;
static C: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    C[i].fetch_add(n, Relaxed);
}

/// When the last call ended (gaps).
static LAST_END: AtomicU64 = AtomicU64::new(0);

/// One call of a thread that is not a helper: what it measures.
pub(super) struct Call {
    t0: u64,
    numbers: u64,
    /// Before the first helper began, ns, shifted left once; bit 0: that helper was woken.
    first: AtomicU64,
    /// When the last job ended.
    last_done: AtomicU64,
    /// (`DILIH_WIDE_MEASURE`) The numbers' work, ns.
    pub(super) work: AtomicU64,
    handing: AtomicU64,
}

/// A call of `numbers` begins: measured unless this is a helper.
pub(super) fn begin(numbers: usize) -> Option<Arc<Call>> {
    if on_helper() {
        return None;
    }
    let t0 = now_ns();
    keep_awake(t0);
    let last = LAST_END.load(Relaxed);
    if last != 0 {
        let gap = t0.saturating_sub(last);
        add(GAPS + GAP_EDGES.iter().take_while(|&&e| gap >= e).count(), 1);
    }
    Some(Arc::new(Call {
        t0,
        numbers: numbers as u64,
        first: AtomicU64::new(u64::MAX),
        last_done: AtomicU64::new(0),
        work: AtomicU64::new(0),
        handing: AtomicU64::new(0),
    }))
}

impl Call {
    /// A job of the call begins (on whichever thread).
    pub(super) fn started(&self) {
        if on_helper() {
            let dt = now_ns().saturating_sub(self.t0);
            self.first.fetch_min((dt << 1) | u64::from(WOKEN.get()), Relaxed);
        }
    }

    /// A job of the call ended.
    pub(super) fn ended(&self) {
        self.last_done.fetch_max(now_ns(), Relaxed);
    }

    /// The jobs were queued and helpers told, from `from` (as [`Call::now`]).
    pub(super) fn handed(&self, from: u64) {
        self.handing.store(now_ns().saturating_sub(from), Relaxed);
    }

    pub(super) fn now() -> u64 {
        now_ns()
    }
}

/// A call done by its caller alone ([`inline_us`]), nothing handed out.
pub(super) fn end_alone(call: Option<Arc<Call>>) {
    let Some(call) = call else { return };
    let end = now_ns();
    add(CALLS, 1);
    add(NUMBERS, call.numbers);
    add(ALONE, 1);
    add(WALL, end - call.t0);
    by_work(&call, end);
    LAST_END.store(end, Relaxed);
    keep_awake(end);
}

/// A call handed out ends: `own_done` when its caller found nothing more to take, `slept` whether
/// it slept for the last job, `awake_ns` the time it waited awake.
pub(super) fn end(call: Option<Arc<Call>>, own_done: u64, slept: bool, awake_ns: u64) {
    let Some(call) = call else { return };
    let end = now_ns();
    add(CALLS, 1);
    add(NUMBERS, call.numbers);
    add(WALL, end - call.t0);
    add(HANDING, call.handing.load(Relaxed));
    let first = call.first.load(Relaxed);
    if first == u64::MAX {
        add(NO_HELPER, 1);
    } else {
        let at = if first & 1 == 1 { FIRST } else { FIRST + 2 };
        add(at, first >> 1);
        add(at + 1, 1);
    }
    add(IDLE, end.saturating_sub(own_done));
    let last = call.last_done.load(Relaxed);
    // The caller's own wake-up: from the last job's end to its return, when it stood for one.
    let tail = if last > own_done { end.saturating_sub(last) } else { 0 };
    add(TAIL, tail);
    if slept {
        add(SLEPT, 1);
        add(SLEPT_TAIL, tail);
    } else if last > own_done {
        add(AWAKE_HIT, 1);
        add(AWAKE_TAIL, tail);
    }
    add(CALLER_AWAKE_NS, awake_ns);
    by_work(&call, end);
    LAST_END.store(end, Relaxed);
    keep_awake(end);
}

fn by_work(call: &Call, end: u64) {
    if !measure() {
        return;
    }
    let work = call.work.load(Relaxed);
    let at = BY_WORK + 3 * WORK_EDGES.iter().take_while(|&&e| work >= e).count();
    add(at, 1);
    add(at + 1, end - call.t0);
    add(at + 2, work);
}

/// (`DILIH_WIDE_SPIN`, a helper after a job) Awake while the window is open and `there` is not
/// true; whether it found work so.
pub(super) fn helper_stay(there: impl Fn() -> bool) -> bool {
    if spin_us() == 0 {
        return false;
    }
    if SPINNING.fetch_add(1, Relaxed) >= spin_helpers() {
        SPINNING.fetch_sub(1, Relaxed);
        return false;
    }
    let began = now_ns();
    keep_awake(began);
    let mut yielded = began;
    let mut found = false;
    loop {
        if there() {
            found = true;
            break;
        }
        let now = now_ns();
        if now >= AWAKE_UNTIL.load(Relaxed) {
            break;
        }
        if now - yielded >= YIELD_NS {
            std::thread::yield_now();
            yielded = now;
        }
        for _ in 0..16 {
            std::hint::spin_loop();
        }
    }
    SPINNING.fetch_sub(1, Relaxed);
    add(STAY + usize::from(!found), 1);
    add(STAY + 2, now_ns() - began);
    found
}

/// (`DILIH_WIDE_SPIN`, a caller) Awake until `done` or the time is over; whether it is done, and
/// the ns it waited.
pub(super) fn caller_stay(done: impl Fn() -> bool) -> (bool, u64) {
    if done() {
        return (true, 0);
    }
    let us = spin_us();
    if us == 0 {
        return (false, 0);
    }
    let began = now_ns();
    let until = began + us * 1_000;
    let mut yielded = began;
    loop {
        if done() {
            return (true, now_ns() - began);
        }
        let now = now_ns();
        if now >= until {
            return (false, now - began);
        }
        if now - yielded >= YIELD_NS {
            std::thread::yield_now();
            yielded = now;
        }
        for _ in 0..16 {
            std::hint::spin_loop();
        }
    }
}

/// The counters since the last call, taken.
pub(crate) fn take() -> [u64; N] {
    std::array::from_fn(|i| C[i].swap(0, Relaxed))
}

/// The line's text over `frames` frames (empty with no call counted).
pub(crate) fn text(c: &[u64; N], frames: f64) -> String {
    if c[CALLS] == 0 {
        return String::new();
    }
    let frames = frames.max(1.0);
    let ms = |i: usize| c[i] as f64 / 1e6 / frames;
    let per = |i: usize| c[i] as f64 / frames;
    let us_mean = |sum: usize, n: usize| if c[n] == 0 { 0.0 } else { c[sum] as f64 / 1e3 / c[n] as f64 };
    let handed = c[CALLS] - c[ALONE];
    // Estimate: the caller's wake-ups avoided at the slept ones' mean, less what it then stood
    // awake; the helpers' starts found awake at the woken ones' mean less their own.
    let slept_mean = if c[SLEPT] > 0 { c[SLEPT_TAIL] as f64 / c[SLEPT] as f64 } else { *SLEPT_MEAN.lock().unwrap_or_else(|e| e.into_inner()) };
    if c[SLEPT] > 0 {
        *SLEPT_MEAN.lock().unwrap_or_else(|e| e.into_inner()) = slept_mean;
    }
    let woken_mean = if c[FIRST + 1] > 0 { c[FIRST] as f64 / c[FIRST + 1] as f64 } else { *WOKEN_MEAN.lock().unwrap_or_else(|e| e.into_inner()) };
    if c[FIRST + 1] > 0 {
        *WOKEN_MEAN.lock().unwrap_or_else(|e| e.into_inner()) = woken_mean;
    }
    let saved_tail = (c[AWAKE_HIT] as f64 * slept_mean - c[AWAKE_TAIL] as f64).max(0.0);
    let saved_start = (c[FIRST + 3] as f64 * woken_mean - c[FIRST + 2] as f64).max(0.0);
    let mut s = format!(
        "refresh helpers' hand-off (DILIH_WIDE_SPIN={} with {} helpers, DILIH_WIDE_INLINE_US={}) per frame: {:.1} calls of threads not helpers ({:.0} numbers), \
         {:.1} done alone, {:.1} handed out, {:.1} with no helper taking part; standing in them {:.2} ms: handing out {:.2}, \
         after its own share {:.2} (of it after the last job {:.2}: its wake-up); first helper at work {:.1} us after the call woken ({:.1} calls), \
         {:.1} us found awake ({:.1} calls); the caller waited awake for the last job {:.2} ms ({:.1} found it done, {:.1} slept: \
         wake-up {:.1} us mean); helpers awake for work {:.2} ms ({:.1} found a job, {:.1} ran out); gaps between calls under 25/100/250/1000 us \
         and more: {:.1}/{:.1}/{:.1}/{:.1}/{:.1}; ms saved (estimate: wake-ups avoided at the slept/woken means) {:.2}",
        spin_us(),
        spin_helpers(),
        inline_us(),
        per(CALLS),
        per(NUMBERS),
        per(ALONE),
        handed as f64 / frames,
        per(NO_HELPER),
        ms(WALL),
        ms(HANDING),
        ms(IDLE),
        ms(TAIL),
        us_mean(FIRST, FIRST + 1),
        per(FIRST + 1),
        us_mean(FIRST + 2, FIRST + 3),
        per(FIRST + 3),
        ms(CALLER_AWAKE_NS),
        per(AWAKE_HIT),
        per(SLEPT),
        us_mean(SLEPT_TAIL, SLEPT),
        ms(STAY + 2),
        per(STAY),
        per(STAY + 1),
        per(GAPS),
        per(GAPS + 1),
        per(GAPS + 2),
        per(GAPS + 3),
        per(GAPS + 4),
        (saved_tail + saved_start) / 1e6 / frames,
    );
    if c[BY_WORK..].iter().any(|&v| v != 0) {
        let names = ["< 25 us", "25-100 us", "100-400 us", ">= 400 us"];
        let parts: Vec<String> = names
            .iter()
            .enumerate()
            .map(|(k, name)| {
                let at = BY_WORK + 3 * k;
                format!("{name} {:.1} calls {:.2} ms wall {:.2} ms work", per(at), ms(at + 1), ms(at + 2))
            })
            .collect();
        s.push_str(&format!("; by the call's work on all threads (DILIH_WIDE_MEASURE): {}", parts.join(", ")));
    }
    s
}

/// The last window's means, for a window without such calls.
static SLEPT_MEAN: Mutex<f64> = Mutex::new(0.0);
static WOKEN_MEAN: Mutex<f64> = Mutex::new(0.0);

/// Every 5 s at the frame-rate line (target `dilih_gpu::host`).
pub(crate) fn line(frames: f64) {
    static WINDOW: Mutex<Option<(Instant, f64)>> = Mutex::new(None);
    let frames = {
        let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let (since, n) = w.get_or_insert((Instant::now(), 0.0));
        *n += frames;
        if since.elapsed().as_secs_f64() < 5.0 {
            return;
        }
        let n = n.max(1.0);
        *w = Some((Instant::now(), 0.0));
        n
    };
    let t = text(&take(), frames);
    if !t.is_empty() {
        tracing::info!(target: "dilih_gpu::host", "{t}");
    }
}

#[cfg(test)]
mod tests;
