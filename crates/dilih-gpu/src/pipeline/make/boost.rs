//! Pipelines a draw waits for (both off by default; read once):
//!
//! - `DILIH_PIPE_BOOST=1`: while a draw waits for its pipeline, the worker
//!   making it runs at normal priority (the workers run at the lowest, below
//!   the title's threads, so a waited-for compile shared the processors with
//!   the whole frame), and workers beside the others, up to all logical
//!   processors, make only pipelines a draw asked for, only while one waits.
//!   With a worker per logical processor already (the PC's RAM allowing,
//!   [`super::worker_count_for`]) there are no such extra workers: the raise
//!   is what is left.
//! - `DILIH_PIPE_NO_WAIT_SLOW_MS=<ms>`: a draw does not wait for a pipeline
//!   whose making took at least that long before (the slow list,
//!   `slow-pipelines.txt`); it is dropped until the pipeline is made, instead
//!   of every frame spending its wait budget on a compile of 20-40 s that no
//!   frame's wait could see finish. Passes over the screen still wait.
//!
//! From OP-lite (`VICTORY_PIPE_BOOST`, `VICTORY_PIPE_NO_WAIT_SLOW_MS`, and its
//! merge's `VICTORY_PIPELINE_BOOST` for the raise); GPL-3.0-or-later.
//! Rewritten for DILIH's queue.

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::{AVAILABLE, MAKING, Pending, QUEUE, Queue};

/// Whether `DILIH_PIPE_BOOST` is on.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_PIPE_BOOST").is_some_and(|v| v == "1"))
}

/// Extra workers beside `workers`, up to `processors` (none when off).
pub(super) fn extra(on: bool, workers: usize, processors: usize) -> usize {
    if on { processors.saturating_sub(workers) } else { 0 }
}

/// `DILIH_PIPE_NO_WAIT_SLOW_MS`: unset or 0 is none.
fn no_wait_slow_ms() -> Option<u64> {
    static MS: OnceLock<Option<u64>> = OnceLock::new();
    *MS.get_or_init(|| parse_ms(std::env::var("DILIH_PIPE_NO_WAIT_SLOW_MS").ok().as_deref()))
}

fn parse_ms(v: Option<&str>) -> Option<u64> {
    v.and_then(|v| v.trim().parse().ok()).filter(|&ms| ms > 0)
}

/// Draws waiting for a pipeline this moment; pipelines the extra workers made;
/// makers raised; draws not waited for as known slow.
static DRAWS_WAITING: AtomicU64 = AtomicU64::new(0);
pub(super) static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const MADE: usize = 0;
const RAISED: usize = 1;
const NOT_WAITED: usize = 2;

/// Whether a draw leaves `p` unwaited for (`DILIH_PIPE_NO_WAIT_SLOW_MS`):
/// not a pass over the screen, and slow enough before.
pub(super) fn skip_slow(p: &Pending, screen: bool) -> bool {
    let skip = !screen && no_wait_slow_ms().is_some_and(|ms| super::super::library::slow_ms(&p.key) >= ms);
    if skip {
        COUNTS[NOT_WAITED].fetch_add(1, Ordering::Relaxed);
    }
    skip
}

/// The next pipeline a draw asked for (or a pass over the screen), taken by an
/// extra worker only while a draw waits.
pub(super) fn next() -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if DRAWS_WAITING.load(Ordering::Relaxed) > 0
            && let Some(p) = take(&mut queue)
        {
            COUNTS[MADE].fetch_add(1, Ordering::Relaxed);
            return p;
        }
        // (Timed: a wait that begins between the check and this sleep is seen
        // within the period.)
        queue = AVAILABLE.wait_timeout(queue, Duration::from_millis(20)).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// A pass over the screen or a pipeline a draw asked for, never an early one.
fn take(queue: &mut Queue) -> Option<Arc<Pending>> {
    let p = queue.screen.pop_front().or_else(|| queue.requested.pop_front())?;
    p.queue_state.store(MAKING, Ordering::Relaxed);
    Some(p)
}

/// A draw waiting for `p`, while it lives (`DILIH_PIPE_BOOST`).
pub(super) struct Waiting;

impl Waiting {
    pub(super) fn new(p: &Pending) -> Option<Waiting> {
        if !on() {
            return None;
        }
        if DRAWS_WAITING.fetch_add(1, Ordering::Relaxed) == 0 {
            // (The queue's lock: an extra worker checks the count under it.)
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            AVAILABLE.notify_all();
        }
        raise(p.maker.load(Ordering::Relaxed));
        Some(Waiting)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        DRAWS_WAITING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The worker thread `id` (0: none) at normal priority. One that moved on
/// meanwhile takes its own again after its pipeline ([`after`]).
fn raise(id: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenThread, SetThreadPriority, THREAD_PRIORITY_NORMAL, THREAD_SET_LIMITED_INFORMATION};
    if id == 0 {
        return;
    }
    // SAFETY: a thread of this process by id; the handle is closed here.
    unsafe {
        let thread = OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, id);
        if thread.is_null() {
            return;
        }
        if SetThreadPriority(thread, THREAD_PRIORITY_NORMAL) != 0 {
            COUNTS[RAISED].fetch_add(1, Ordering::Relaxed);
        }
        CloseHandle(thread);
    }
}

/// A worker about to make `p` (`making`) or done with it: notes its thread as
/// the maker, and afterwards takes its own `priority` again (a waiting draw
/// may have raised it).
pub(super) fn making(p: &Pending, making: bool, priority: i32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority};
    if !on() {
        return;
    }
    if making {
        // SAFETY: a plain call.
        p.maker.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
    } else {
        p.maker.store(0, Ordering::Relaxed);
        // SAFETY: a plain call on our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    }
}

/// For the pipelines line: empty with both off.
#[cfg(feature = "diagnostics")]
pub(super) fn line() -> String {
    if !on() && no_wait_slow_ms().is_none() {
        return String::new();
    }
    format!(
        "; DILIH_PIPE_BOOST: extra workers made {}, makers raised {}; DILIH_PIPE_NO_WAIT_SLOW_MS={}: draws not waited for as known slow {}",
        COUNTS[MADE].load(Ordering::Relaxed),
        COUNTS[RAISED].load(Ordering::Relaxed),
        no_wait_slow_ms().unwrap_or(0),
        COUNTS[NOT_WAITED].load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_workers_only_when_on_and_short_of_processors() {
        assert_eq!(extra(false, 12, 16), 0);
        assert_eq!(extra(true, 12, 16), 4);
        assert_eq!(extra(true, 18, 16), 0);
    }

    #[test]
    fn no_wait_ms_is_a_positive_number() {
        assert_eq!(parse_ms(None), None);
        assert_eq!(parse_ms(Some("0")), None);
        assert_eq!(parse_ms(Some(" 5000 ")), Some(5000));
        assert_eq!(parse_ms(Some("x")), None);
    }

    /// An extra worker takes only what a draw asked for, never an early one.
    #[test]
    fn extra_worker_takes_asked_ones_only() {
        let early = Arc::new(Pending::new(Vec::new(), None));
        let asked = Arc::new(Pending::new(Vec::new(), None));
        let mut q = Queue::new();
        q.push_as(&early, super::super::EARLY, false);
        q.push_as(&asked, super::super::REQUESTED, false);
        assert!(Arc::ptr_eq(&take(&mut q).unwrap(), &asked));
        assert!(take(&mut q).is_none(), "the early one is left");
        assert_eq!(q.early.len(), 1);
    }
}
