//! (`DILIH_CHECK_SPLIT=1`, live; off unless set) Where the time of keeping the copies of title
//! memory current goes, apart from moving the bytes: one line every 5 s, per frame.
//!
//! **Why.** The frame line says "copies 10.6 ms 29.4 MB; copy-back 6.5 ms 1.73 MB" (AO146).
//! 29 MB is some 3 ms of copying and 1.7 MB a fraction of one: the rest is finding out what
//! changed. The lines that exist name parts of it on different clocks (a second, five, the
//! frame log's) and none says how long a write-watch call stands in the kernel without the
//! processor, which is what tells a wait for the address space's lock from a walk of pages.
//!
//! **What is counted** (all threads unless said):
//! - the kernel's write-watch calls (`watch::kernel_written`), by the thread that made them
//!   (the submitting thread, the graphics heap mirror's, the others): how many, their time on
//!   the wall clock, the part of it the thread was on a processor (`QueryThreadCycleTime`;
//!   the difference is standing behind a lock or off the processor), the 64 KiB pages walked,
//!   the 4 KiB pages found written (each is reset), and the calls of a millisecond and more;
//! - waits for the watch's own locks: another thread's asking of the same pages, the journal
//!   read and written, the guards;
//! - looks (`Shadow::nothing_new`): how many and their time;
//! - refreshes that go on to ask: the journal's answer, the walk over the copy's pages, and
//!   the bytes taken with their time (the only part that moves bytes);
//! - copy-back (the relay's thread and its helpers): choosing the pieces, the waits for the
//!   card's fetches, the merge (wall and all threads), its guards and lock, the bytes compared
//!   and the bytes put into title memory.
//!
//! **Who** (a second line, `check split, who`): the looks by the place that made them (in front
//! of a submission's steps or at a flush, by the submitting thread alone or handed to all the
//! refreshing threads, one copy before shaders get it) and by the kind of thread, with the
//! share that found nothing; how many looks were of a copy looked at before (the same range
//! earlier in the frame, the same range as its last look in an earlier frame, clean both
//! times: what a note of "clean since" could answer); and the waits for the watch's locks by
//! the kind of thread that stood.
//!
//! **Cost.** Off: one atomic load at each place. On: two clock reads at each, and two
//! `QueryThreadCycleTime` calls (well under a microsecond) per kernel write-watch call.
//! Nothing is moved, skipped or reordered.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

static S: crate::live::Switch = crate::live::Switch::new("DILIH_CHECK_SPLIT", crate::live::one);

/// Whether the split is counted.
#[inline]
pub(crate) fn on() -> bool {
    S.on()
}

/// Who asks the kernel.
const SUBMIT: usize = 0;
const HEAP: usize = 1;
const OTHER: usize = 2;
const ROLES: usize = 3;
const ROLE_NAMES: [&str; ROLES] = ["the submitting thread", "the heap mirror's thread", "other threads"];

/// Of a role's kernel calls: calls, wall ns, cycles, 64 KiB pages walked, 4 KiB pages found
/// written, calls of a millisecond and more, their ns.
const A_CALLS: usize = 0;
const A_NS: usize = 1;
const A_CYCLES: usize = 2;
const A_WALKED: usize = 3;
const A_FOUND: usize = 4;
const A_SLOW: usize = 5;
const A_SLOW_NS: usize = 6;
const A_N: usize = 7;
static ASKS: [[AtomicU64; A_N]; ROLES] = [const { [const { AtomicU64::new(0) }; A_N] }; ROLES];

/// The other pieces: a count, nanoseconds, bytes (or pages).
pub(crate) const HOLD: usize = 0;
pub(crate) const JOURNAL_READ: usize = 1;
pub(crate) const JOURNAL_WRITE: usize = 2;
pub(crate) const GUARDS: usize = 3;
pub(crate) const LOOK: usize = 4;
pub(crate) const ANSWER: usize = 5;
pub(crate) const WALK: usize = 6;
pub(crate) const TAKE: usize = 7;
pub(crate) const CARD_WAIT: usize = 8;
const P_N: usize = 9;
static PIECES: [[AtomicU64; 3]; P_N] = [const { [const { AtomicU64::new(0) }; 3] }; P_N];

/// Copy-back, from `crate::land`'s own counts (its `stat` indices), kept apart so that its
/// line and this one each take their own.
static LAND: [AtomicU64; crate::land::stat::COUNT] = [const { AtomicU64::new(0) }; crate::land::stat::COUNT];

thread_local! {
    /// This thread's role (`usize::MAX`: not looked up yet).
    static ROLE: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The role a thread of this name has.
fn role_of(name: Option<&str>) -> usize {
    match name {
        Some(n) if n.contains("submit") => SUBMIT,
        Some(n) if n.contains("heap-mirror") => HEAP,
        _ => OTHER,
    }
}

fn role() -> usize {
    ROLE.with(|r| {
        if r.get() == usize::MAX {
            r.set(role_of(std::thread::current().name()));
        }
        r.get()
    })
}

/// This thread's cycle count so far (0 if it cannot be read).
pub(crate) fn thread_cycles() -> u64 {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    let mut n = 0u64;
    // SAFETY: our own thread's pseudo handle and a valid out pointer.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) };
    n
}

/// The time-stamp counter and the clock at the first use: their rates give a cycle's length.
fn tsc_start() -> (Instant, u64) {
    static START: OnceLock<(Instant, u64)> = OnceLock::new();
    // SAFETY: reading the time-stamp counter has no preconditions on x86-64.
    *START.get_or_init(|| (Instant::now(), unsafe { core::arch::x86_64::_rdtsc() }))
}

/// Counter cycles a nanosecond (3 until a tenth of a second has gone by to measure them).
pub(crate) fn cycles_per_ns() -> f64 {
    let (at, tsc) = tsc_start();
    let ns = at.elapsed().as_nanos() as f64;
    // SAFETY: as in `tsc_start`.
    let now = unsafe { core::arch::x86_64::_rdtsc() };
    if ns < 1e8 { 3.0 } else { now.wrapping_sub(tsc) as f64 / ns }
}

/// Before a kernel write-watch call: the clock and the thread's cycles (`None`: off).
#[inline]
pub(crate) fn ask_begin() -> Option<(Instant, u64)> {
    if !on() {
        return None;
    }
    tsc_start();
    Some((Instant::now(), thread_cycles()))
}

/// After it: `walked` 64 KiB pages, `found` 4 KiB pages written.
pub(crate) fn ask_end(began: Option<(Instant, u64)>, walked: u64, found: u64) {
    let Some((at, cycles)) = began else {
        return;
    };
    let ns = at.elapsed().as_nanos() as u64;
    let a = &ASKS[role()];
    a[A_CALLS].fetch_add(1, Relaxed);
    a[A_NS].fetch_add(ns, Relaxed);
    a[A_CYCLES].fetch_add(thread_cycles().saturating_sub(cycles), Relaxed);
    a[A_WALKED].fetch_add(walked, Relaxed);
    a[A_FOUND].fetch_add(found, Relaxed);
    if ns >= 1_000_000 {
        a[A_SLOW].fetch_add(1, Relaxed);
        a[A_SLOW_NS].fetch_add(ns, Relaxed);
    }
    line_if_due();
}

/// The clock, if the split is on (for [`spent`]).
#[inline]
pub(crate) fn begin() -> Option<Instant> {
    on().then(Instant::now)
}

/// Piece `i` took the time since `at`, over `bytes`.
#[inline]
pub(crate) fn spent(i: usize, at: Option<Instant>, bytes: usize) {
    if let Some(at) = at {
        add(i, at.elapsed().as_nanos() as u64, bytes as u64);
    }
}

/// Piece `i`: once, `ns`, `bytes`.
pub(crate) fn add(i: usize, ns: u64, bytes: u64) {
    PIECES[i][0].fetch_add(1, Relaxed);
    PIECES[i][1].fetch_add(ns, Relaxed);
    PIECES[i][2].fetch_add(bytes, Relaxed);
}

/// A look (`Shadow::nothing_new`), timed until dropped; [`Look::says`] tells what it found.
pub(crate) struct Look(Option<Instant>, bool);

#[inline]
pub(crate) fn look() -> Look {
    Look(begin(), false)
}

impl Look {
    /// What the look answers: `true` if nothing is new.
    #[inline]
    pub(crate) fn says(&mut self, clean: bool) -> bool {
        self.1 = clean;
        clean
    }
}

impl Drop for Look {
    #[inline]
    fn drop(&mut self) {
        if let Some(at) = self.0 {
            let ns = at.elapsed().as_nanos() as u64;
            add(LOOK, ns, 0);
            who::looked(ns, self.1);
        }
    }
}

/// A wait for one of the watch's locks (`watch::waited`'s `what`), run and timed.
#[inline]
pub(crate) fn lock_wait<T>(what: usize, f: impl FnOnce() -> T) -> T {
    let at = begin();
    let got = f();
    if let Some(at) = at {
        let ns = at.elapsed().as_nanos() as u64;
        add(what.min(GUARDS), ns, 0);
        who::waited(what.min(GUARDS), ns);
    }
    got
}

/// `crate::land`'s count `which` grew by `n`.
#[inline]
pub(crate) fn land(which: usize, n: u64) {
    if on() {
        LAND[which].fetch_add(n, Relaxed);
    }
}

/// The relay waited `us` for a fetch of card copies' pieces.
#[inline]
pub(crate) fn card_wait(us: u64) {
    if on() {
        add(CARD_WAIT, us * 1000, 0);
    }
}

/// The line, when 5 s have gone by since the last.
fn line_if_due() {
    static DUE: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<Instant> = OnceLock::new();
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let due = DUE.load(Relaxed);
    if ms < due || DUE.compare_exchange(due, ms + 5000, Relaxed, Relaxed).is_err() {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed));
    if due == 0 || frames == 0 {
        // (The first window is not a whole one.)
        take();
        who::take();
        return;
    }
    let (asks, pieces, land) = take();
    tracing::info!("{}", text(&asks, &pieces, &land, frames as f64, cycles_per_ns()));
    tracing::info!("{}", who::text(&who::take(), frames as f64));
}

type Taken = ([[u64; A_N]; ROLES], [[u64; 3]; P_N], Vec<u64>);

fn take() -> Taken {
    (
        std::array::from_fn(|r| std::array::from_fn(|i| ASKS[r][i].swap(0, Relaxed))),
        std::array::from_fn(|p| std::array::from_fn(|i| PIECES[p][i].swap(0, Relaxed))),
        LAND.iter().map(|l| l.swap(0, Relaxed)).collect(),
    )
}

/// The line's text: everything per frame.
fn text(asks: &[[u64; A_N]; ROLES], pieces: &[[u64; 3]; P_N], land: &[u64], frames: f64, per_ns: f64) -> String {
    use crate::land::stat;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let us_ms = |us: u64| us as f64 / 1e3 / frames;
    let mb = |b: u64| b as f64 / (1 << 20) as f64 / frames;
    let n = |v: u64| v as f64 / frames;
    let by: Vec<String> = (0..ROLES)
        .map(|r| {
            let a = &asks[r];
            let cpu = (a[A_CYCLES] as f64 / per_ns.max(0.1)) as u64;
            format!(
                "{} {:.0} calls {:.2} ms ({:.2} on a processor, {:.2} standing), {:.0} MB walked, {:.0} pages of 4 KiB reset, {:.2} calls of 1 ms and more ({:.2} ms)",
                ROLE_NAMES[r],
                n(a[A_CALLS]),
                ms(a[A_NS]),
                ms(cpu.min(a[A_NS])),
                ms(a[A_NS].saturating_sub(cpu)),
                n(a[A_WALKED]) * 64.0 / 1024.0,
                n(a[A_FOUND]),
                n(a[A_SLOW]),
                ms(a[A_SLOW_NS]),
            )
        })
        .collect();
    let p = |i: usize| format!("{:.0} in {:.2} ms", n(pieces[i][0]), ms(pieces[i][1]));
    let walk_only = pieces[WALK][1].saturating_sub(pieces[TAKE][1]);
    format!(
        "check split per frame (DILIH_CHECK_SPLIT=1, {frames:.0} frames): write-watch calls by {}; waits for the watch's locks: another thread's asking {}, \
         the journal read {}, the journal written {}, the guards {}; looks {}; refreshes that ask: the journal's answers {}, walking the copies' pages \
         {:.2} ms, bytes taken {:.1} MB in {:.2} ms | copy-back: choosing pieces {:.2} ms, waiting for the card's fetches {}, merging {:.2} ms \
         ({:.2} on all threads; {:.2} of it guards, {:.2} the lock against title bytes going in), {:.1} MB compared in pages of 4 KiB, {:.2} MB put \
         as dwords, ranges done with {:.2} ms, read-backs and lists {:.2}, the rest {:.2}",
        by.join("; by "),
        p(HOLD),
        p(JOURNAL_READ),
        p(JOURNAL_WRITE),
        p(GUARDS),
        p(LOOK),
        p(ANSWER),
        ms(walk_only),
        mb(pieces[TAKE][2]),
        ms(pieces[TAKE][1]),
        us_ms(land[stat::GATHER]),
        p(CARD_WAIT),
        us_ms(land[stat::CARD] + land[stat::BACK]),
        us_ms(land[stat::CARD_ALL] + land[stat::BACK_ALL]),
        us_ms(land[stat::NOTES]),
        us_ms(land[stat::LOCK]),
        mb(land[stat::PAGES] * 4096),
        mb(land[stat::DWORDS] * 4),
        us_ms(land[stat::DONE]),
        us_ms(land[stat::READ_BACKS]),
        us_ms(land[stat::REST]),
    )
}

mod who;
pub(crate) use who::{AT_AHEAD, AT_FLUSH_FEW, AT_FLUSH_MANY, AT_FLUSH_ONE, AT_FRONT_FEW, AT_FRONT_MANY, AT_RUNS, at, repeat};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_are_told_apart_by_name() {
        assert_eq!(role_of(Some("dilih-submit")), SUBMIT);
        assert_eq!(role_of(Some("dilih-heap-mirror")), HEAP);
        assert_eq!(role_of(Some("dilih-relay")), OTHER);
        assert_eq!(role_of(None), OTHER);
    }

    #[test]
    fn the_line_says_wall_processor_and_standing_per_frame() {
        let mut asks = [[0u64; A_N]; ROLES];
        // 10 frames: 200 calls, 58 ms on the wall, 23 ms of cycles at 3 a ns, 100 GiB walked.
        asks[SUBMIT] = [200, 58_000_000, 69_000_000, 1_638_400, 8_000, 10, 20_000_000];
        let mut pieces = [[0u64; 3]; P_N];
        pieces[LOOK] = [150_000, 100_000_000, 0];
        pieces[WALK] = [10_000, 50_000_000, 0];
        pieces[TAKE] = [10_000, 30_000_000, 290 << 20];
        pieces[CARD_WAIT] = [110, 32_000_000, 0];
        let mut land = vec![0u64; crate::land::stat::COUNT];
        land[crate::land::stat::GATHER] = 4_400;
        land[crate::land::stat::CARD] = 25_000;
        land[crate::land::stat::PAGES] = 30_110;
        land[crate::land::stat::DWORDS] = 4_613_734;
        let line = text(&asks, &pieces, &land, 10.0, 3.0);
        assert!(line.contains("the submitting thread 20 calls 5.80 ms (2.30 on a processor, 3.50 standing), 10240 MB walked, 800 pages of 4 KiB reset, 1.00 calls of 1 ms and more (2.00 ms)"), "{line}");
        assert!(line.contains("looks 15000 in 10.00 ms"), "{line}");
        assert!(line.contains("walking the copies' pages 2.00 ms, bytes taken 29.0 MB in 3.00 ms"), "{line}");
        assert!(line.contains("choosing pieces 0.44 ms, waiting for the card's fetches 11 in 3.20 ms, merging 2.50 ms"), "{line}");
        assert!(line.contains("11.8 MB compared in pages of 4 KiB, 1.76 MB put as dwords"), "{line}");
    }

    #[test]
    fn off_nothing_is_counted() {
        crate::live::set_for_test("DILIH_CHECK_SPLIT", None);
        assert!(ask_begin().is_none());
        assert!(begin().is_none());
        let before = PIECES[CARD_WAIT][0].load(Relaxed);
        card_wait(5);
        spent(CARD_WAIT, begin(), 1);
        assert_eq!(PIECES[CARD_WAIT][0].load(Relaxed), before);
    }
}
