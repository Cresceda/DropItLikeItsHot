//! (`DILIH_PREP_SPLIT=1`, live; off unless set) The submitting thread's turn split per
//! frame, in the frame log's `usual frame` and `long frame` lines, with the part of each
//! piece spent on the processor.
//!
//! **Why.** The host's once-a-second line ("the submitting thread's turn per frame") splits
//! the turn into its parts, but over a second: in a pan (AO112) the long frames' "preparing"
//! (median 72 ms, against ~40 in the pan's usual frames and ~26 standing) could not be taken
//! apart from it, and of its pieces only the copies and the texture refresh are in the frame
//! log. The CPU sampler (AO97) gives the submit thread ~32 ms of processor time a frame while
//! its turn took ~55 ms of the wall clock: about 20 ms a frame of it stood off the processor
//! (kernel locks, page faults, other threads), in pieces nothing names.
//!
//! **What.** With the switch on, every piece the host's split counts ([`super::SPLIT`]: the
//! submission lock, the card steps planned, the flights waited for, the heaps' records and
//! the sweep, the write-watch asking, the title's bytes put under flights' writes, the
//! lists' steps, the snapshots, the copies in the card's memory, the wait for the heaps'
//! records, the sending) is also added to the frame log's running totals: its wall time,
//! and the thread's cycle count over it (`QueryThreadCycleTime`, read at each piece's end,
//! shown in ms at the time-stamp counter's rate). And the kernel write-watch askings the
//! submitting thread makes during its turn: how many, their time, the 64 KiB pages they
//! walked and the 4 KiB pages they found written.
//!
//! So a long frame says which piece grew, and whether the growth was work (processor) or a
//! wait (wall without processor): an asking that waits for the address space's lock, a copy
//! that waits on page faults or on other threads, or the sweep.
//!
//! **Cost.** Off: one atomic load per piece (the switch). On: one `QueryThreadCycleTime`
//! (a system call, well under a microsecond) per piece, about 12 a submission and some 250
//! a frame; and two clock reads per kernel asking of the submitting thread. Nothing else
//! changes: no work is moved, skipped or reordered.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Instant;

use crate::framelog::{self, T};

/// The switch (live: read at each piece; a piece begun before a change and ended after it
/// counts its wall time only).
static S: crate::live::Switch = crate::live::Switch::new("DILIH_PREP_SPLIT", crate::live::one);

/// Whether the split is counted.
pub(crate) fn on() -> bool {
    S.on()
}

/// The frame log's totals of a piece of [`super::SPLIT`] (by its index there): its wall
/// time (ns) and its cycles. `None`: a sub-piece counted inside another (the refreshes,
/// what the asking was of), not a piece of its own.
fn totals_of(i: usize) -> Option<(T, T)> {
    Some(match i {
        11 => (T::PrepLock, T::PrepLockCpu),
        12 => (T::PrepPlan, T::PrepPlanCpu),
        13 => (T::PrepFlights, T::PrepFlightsCpu),
        14 => (T::PrepSweep, T::PrepSweepCpu),
        0 => (T::PrepAsk, T::PrepAskCpu),
        1 => (T::PrepPut, T::PrepPutCpu),
        2 => (T::PrepSteps, T::PrepStepsCpu),
        3 => (T::PrepSnap, T::PrepSnapCpu),
        4 => (T::PrepCard, T::PrepCardCpu),
        15 => (T::PrepHeaps, T::PrepHeapsCpu),
        5 => (T::PrepSend, T::PrepSendCpu),
        _ => return None,
    })
}

/// This thread's cycle count so far (0 if it cannot be read).
fn thread_cycles() -> u64 {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    let mut n = 0u64;
    // SAFETY: our own thread's pseudo handle and a valid out pointer.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) };
    tsc_start();
    n
}

/// The time-stamp counter and the clock at the first cycle read: their rates give the
/// cycles' length (the thread's cycle count runs at the counter's rate).
fn tsc_start() -> (Instant, u64) {
    static START: OnceLock<(Instant, u64)> = OnceLock::new();
    // SAFETY: reading the time-stamp counter has no preconditions on x86-64.
    *START.get_or_init(|| (Instant::now(), unsafe { core::arch::x86_64::_rdtsc() }))
}

/// Counter cycles a nanosecond (3 until a tenth of a second has gone by to measure them).
fn cycles_per_ns() -> f64 {
    let (at, tsc) = tsc_start();
    let ns = at.elapsed().as_nanos() as f64;
    // SAFETY: as in `tsc_start`.
    let now = unsafe { core::arch::x86_64::_rdtsc() };
    if ns < 1e8 { 3.0 } else { now.wrapping_sub(tsc) as f64 / ns }
}

/// For a split's start ([`super::Split`]): the cycles now, or 0 with the switch off.
pub(super) fn cycles() -> u64 {
    if on() { thread_cycles() } else { 0 }
}

/// Piece `i` of the split ended: `ns` of wall time since the last; `mark` holds the cycles at
/// the last piece's end (0: not read, the switch was off) and takes the cycles now.
pub(super) fn part(i: usize, ns: u64, mark: &Cell<u64>) {
    if !on() {
        mark.set(0);
        return;
    }
    let now = thread_cycles();
    let before = mark.replace(now);
    record(i, ns, (before != 0).then(|| now.saturating_sub(before)));
}

/// Adds a piece to the frame log's totals (the cycles when known).
fn record(i: usize, ns: u64, cycles: Option<u64>) {
    let Some((wall, cpu)) = totals_of(i) else {
        return;
    };
    framelog::add(wall, ns);
    if let Some(c) = cycles {
        framelog::add(cpu, c);
    }
}

thread_local! {
    /// Whether this thread is in a submission's turn ([`Turn`]).
    static IN_TURN: Cell<bool> = const { Cell::new(false) };
}

/// A submission's turn on this thread, from the call on (before the submission lock is
/// asked for): the lock's wait is counted from it, and the thread's kernel askings while it
/// lasts are the submitting thread's.
pub(super) struct Turn {
    called: Instant,
    cycles: u64,
    was: bool,
}

impl Turn {
    pub(super) fn begin() -> Turn {
        Turn::begin_if(on())
    }

    fn begin_if(on: bool) -> Turn {
        let was = IN_TURN.with(|t| t.replace(true));
        Turn { called: Instant::now(), cycles: if on { thread_cycles() } else { 0 }, was }
    }

    /// The submission lock is held: its wait, as piece 11.
    pub(super) fn locked(&self) {
        if !on() {
            return;
        }
        self.locked_if(true);
    }

    fn locked_if(&self, on: bool) {
        if !on {
            return;
        }
        let ns = self.called.elapsed().as_nanos() as u64;
        let cycles = (self.cycles != 0).then(|| thread_cycles().saturating_sub(self.cycles));
        record(11, ns, cycles);
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let was = self.was;
        IN_TURN.with(|t| t.set(was));
    }
}

/// Before a kernel write-watch asking (`crate::watch`): the time, if the split is on and this
/// thread is in a submission's turn.
pub(crate) fn ask_begin() -> Option<Instant> {
    ask_begin_if(on())
}

fn ask_begin_if(on: bool) -> Option<Instant> {
    (on && IN_TURN.with(Cell::get)).then(Instant::now)
}

/// After it: `walked` 64 KiB pages asked about, `found` 4 KiB pages found written.
pub(crate) fn ask_end(began: Option<Instant>, walked: u64, found: u64) {
    let Some(began) = began else {
        return;
    };
    framelog::add(T::PrepAsks, 1);
    framelog::add(T::PrepAskNs, began.elapsed().as_nanos() as u64);
    framelog::add(T::PrepAskPages, walked);
    framelog::add(T::PrepAskFound, found);
}

/// The frame log's part of a frame (`t`: the frame's differences of the totals, or a mean of
/// frames'): empty when nothing was counted (the switch off).
pub(crate) fn text(t: &dyn Fn(T) -> f64) -> String {
    text_at(t, cycles_per_ns())
}

fn text_at(t: &dyn Fn(T) -> f64, per_ns: f64) -> String {
    const PIECES: [(T, T); 11] = [
        (T::PrepAsk, T::PrepAskCpu),
        (T::PrepPut, T::PrepPutCpu),
        (T::PrepSteps, T::PrepStepsCpu),
        (T::PrepSnap, T::PrepSnapCpu),
        (T::PrepCard, T::PrepCardCpu),
        (T::PrepHeaps, T::PrepHeapsCpu),
        (T::PrepLock, T::PrepLockCpu),
        (T::PrepPlan, T::PrepPlanCpu),
        (T::PrepFlights, T::PrepFlightsCpu),
        (T::PrepSweep, T::PrepSweepCpu),
        (T::PrepSend, T::PrepSendCpu),
    ];
    if PIECES.iter().all(|&(w, _)| t(w) == 0.0) && t(T::PrepAsks) == 0.0 {
        return String::new();
    }
    let ms = |x: T| t(x) / 1e6;
    let cpu = |x: T| t(x) / per_ns.max(1e-3) / 1e6;
    let piece = |(w, c): (T, T)| format!("{:.1} (cpu {:.1})", ms(w), cpu(c));
    // Preparing as the frame-rate line counts it: from the asking to the heaps' records.
    let prep: f64 = PIECES[..6].iter().map(|&(w, _)| ms(w)).sum();
    let prep_cpu: f64 = PIECES[..6].iter().map(|&(_, c)| cpu(c)).sum();
    let turn: f64 = PIECES.iter().map(|&(w, _)| ms(w)).sum();
    let turn_cpu: f64 = PIECES.iter().map(|&(_, c)| cpu(c)).sum();
    let subs = t(T::Submissions).max(1.0);
    format!(
        " | preparing split (DILIH_PREP_SPLIT), the submitting thread, ms (cpu: on the processor): asking the write watch {} \
         ({:.0} kernel askings {:.1} ms, {:.0} MB walked, {:.0} pages found written), title bytes under flights' writes {}, the lists' \
         steps {}, snapshots {}, copies in the card's memory {}, waiting for the heaps' records {}; preparing {prep:.1} (cpu \
         {prep_cpu:.1}, off the processor {:.1}), {:.2} a submission; ahead of it: the submission lock {}, card steps planned {}, \
         flights waited for {}, the heaps' records and the sweep {}; sending {}; the whole turn {turn:.1} (cpu {turn_cpu:.1})",
        piece(PIECES[0]),
        t(T::PrepAsks),
        ms(T::PrepAskNs),
        t(T::PrepAskPages) / 16.0,
        t(T::PrepAskFound),
        piece(PIECES[1]),
        piece(PIECES[2]),
        piece(PIECES[3]),
        piece(PIECES[4]),
        piece(PIECES[5]),
        (prep - prep_cpu).max(0.0),
        prep / subs,
        piece(PIECES[6]),
        piece(PIECES[7]),
        piece(PIECES[8]),
        piece(PIECES[9]),
        piece(PIECES[10]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame log's totals of `xs` now, for differences (only totals this module alone
    /// feeds are compared: other tests may add to the rest meanwhile).
    fn now(xs: &[T]) -> Vec<u64> {
        xs.iter().map(|&x| framelog::total(x)).collect()
    }

    fn diff(before: &[u64], after: &[u64]) -> Vec<u64> {
        before.iter().zip(after).map(|(a, b)| b - a).collect()
    }

    #[test]
    fn every_counted_piece_has_totals_and_sub_pieces_have_none() {
        for i in [0, 1, 2, 3, 4, 5, 11, 12, 13, 14, 15] {
            assert!(totals_of(i).is_some(), "piece {i}");
        }
        for i in [6, 7, 8, 9, 10] {
            assert!(totals_of(i).is_none(), "sub-piece {i}");
        }
        // No two pieces share a total.
        let mut seen: Vec<usize> = Vec::new();
        for i in 0..16 {
            if let Some((w, c)) = totals_of(i) {
                for x in [w as usize, c as usize] {
                    assert!(!seen.contains(&x));
                    seen.push(x);
                }
            }
        }
    }

    #[test]
    fn a_piece_adds_its_wall_time_and_cycles() {
        let xs = [T::PrepAsk, T::PrepAskCpu, T::PrepSteps, T::PrepStepsCpu];
        let before = now(&xs);
        record(0, 5_000_000, Some(7_000));
        record(2, 1_000_000, None);
        record(8, 9_999, Some(1));
        assert_eq!(diff(&before, &now(&xs)), [5_000_000, 7_000, 1_000_000, 0]);
    }

    #[test]
    fn askings_count_only_inside_a_turn_and_with_the_switch_on() {
        assert!(ask_begin_if(true).is_none(), "outside a turn");
        {
            let _turn = Turn::begin_if(false);
            assert!(ask_begin_if(false).is_none(), "switch off");
            let began = ask_begin_if(true).expect("inside a turn, switch on");
            let xs = [T::PrepAsks, T::PrepAskPages, T::PrepAskFound];
            let before = now(&xs);
            ask_end(Some(began), 32, 5);
            ask_end(None, 1000, 1000);
            assert_eq!(diff(&before, &now(&xs)), [1, 32, 5]);
            {
                // A turn inside a turn (a submission made by the thread in its own turn).
                let _inner = Turn::begin_if(false);
            }
            assert!(ask_begin_if(true).is_some(), "the outer turn goes on");
        }
        assert!(ask_begin_if(true).is_none(), "the turn ended");
    }

    #[test]
    fn the_lock_wait_is_counted_from_the_call() {
        let turn = Turn::begin_if(true);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let xs = [T::PrepLock, T::PrepLockCpu];
        let before = now(&xs);
        turn.locked_if(true);
        turn.locked_if(false);
        let d = diff(&before, &now(&xs));
        let (wall, cpu) = (d[0], d[1]);
        assert!(wall >= 5_000_000, "{wall}");
        // The thread slept: few cycles, if any were read.
        assert!((cpu as f64) < wall as f64 * 6.0 * 0.5, "{cpu} cycles in {wall} ns asleep");
    }

    #[test]
    fn off_clears_the_mark_and_the_cycle_count_moves_with_work() {
        // Off: the mark is cleared and nothing is read.
        let mark = Cell::new(123);
        if !on() {
            part(0, 1, &mark);
            assert_eq!(mark.get(), 0);
        }
        // The thread's cycle count moves while it works.
        let a = thread_cycles();
        let mut x = 0u64;
        for i in 0..2_000_000u64 {
            x = x.wrapping_mul(31).wrapping_add(i);
        }
        std::hint::black_box(x);
        assert!(thread_cycles() > a);
    }

    #[test]
    fn the_text_is_empty_when_nothing_was_counted_and_names_every_piece() {
        assert_eq!(text_at(&|_| 0.0, 3.0), "");
        // A frame: asking 12 ms of which 3 on the processor, steps 30 ms (20), heaps 2 ms.
        let t = |x: T| match x {
            T::PrepAsk => 12e6,
            T::PrepAskCpu => 3e6 * 3.0,
            T::PrepSteps => 30e6,
            T::PrepStepsCpu => 20e6 * 3.0,
            T::PrepHeaps => 2e6,
            T::PrepLock => 6e6,
            T::PrepAsks => 600.0,
            T::PrepAskNs => 9e6,
            T::PrepAskPages => 1600.0,
            T::PrepAskFound => 4000.0,
            T::Submissions => 20.0,
            _ => 0.0,
        };
        let s = text_at(&t, 3.0);
        assert!(s.starts_with(" | preparing split (DILIH_PREP_SPLIT)"), "{s}");
        assert!(s.contains("asking the write watch 12.0 (cpu 3.0) (600 kernel askings 9.0 ms, 100 MB walked, 4000 pages"), "{s}");
        assert!(s.contains("the lists' steps 30.0 (cpu 20.0)"), "{s}");
        assert!(s.contains("waiting for the heaps' records 2.0 (cpu 0.0)"), "{s}");
        assert!(s.contains("preparing 44.0 (cpu 23.0, off the processor 21.0), 2.20 a submission"), "{s}");
        assert!(s.contains("the submission lock 6.0 (cpu 0.0)"), "{s}");
        assert!(s.contains("the whole turn 50.0 (cpu 23.0)"), "{s}");
    }

    #[test]
    fn the_counter_rate_is_sane() {
        let r = cycles_per_ns();
        assert!(r > 0.1 && r < 20.0, "{r}");
    }
}
