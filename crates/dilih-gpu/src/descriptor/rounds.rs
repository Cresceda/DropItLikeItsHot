//! The rounds of the heaps' records (`super::sync_heaps`, the `dilih-heap-sync` thread): what a
//! round costs and why the submitting thread waits for one, every 5 s, always; and two live
//! switches that change who runs a round, never what it does.
//!
//! "Waiting for the heaps' records" was 9.0 ms a frame of the submitting thread's turn (AO198),
//! 19 waits of 0.45 ms, though each round was asked for before its submission was prepared, and
//! the rounds' thread had only 5.0 ms a frame on a processor for some 16 rounds (AO187). No
//! release line said how long a round is, where its time goes, or how late it begins.
//!
//! The line (`the heaps' records' rounds per frame`):
//! - rounds: asked for and made by the rounds' thread, by the submitting thread itself, and
//!   early ones (nobody asked);
//! - a round asked for: its wall clock (mean, longest), the part of it its thread was on a
//!   processor (`QueryThreadCycleTime`), and its parts by the wall clock (asking what was
//!   written, reading and comparing, making). Wall clock less processor is the thread standing:
//!   at a lock, for the threads it shares the work with, or ready with no processor free. The
//!   thread's cycles do not tell those apart; a round that is all on its thread
//!   (`DILIH_SYNC_ALONE=1`) leaves only locks and the processor;
//! - how late a round begins: from the asking that found the thread idle to the round's start;
//! - the submitting thread's waits by what it found: its round done (no wait), running, asked
//!   for and not begun, or behind other rounds; and by why its round was asked for: at the
//!   title's submit or a wait met (`crate::heap_marks`), or anew at the preparing.
//!
//! `DILIH_HEAP_SYNC_SELF=1` (live; off unless `1`): where the submitting thread would wait for a
//! round that no thread has begun, it makes the round itself. Rounds stay one at a time and in
//! order (the claim is taken under the rounds' lock); a round made so begins after every call
//! that was given its number, as one begun by the rounds' thread at that moment would.
//!
//! `DILIH_SYNC_ALONE=1` (live; off unless `1`): a round's work is done on the thread that makes
//! it, not shared with the `dilih-records` threads: the same calls in order. A round is some
//! 0.3 ms of processor; shared, it ends when the last helper that was woken has had a
//! processor.
//!
//! Both are read once per round or wait; a frame half under each value is as either.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// On by default since AO214 (2026-12-04, live 4-way, arm C against A): median frame 51.1 -> 44.7 ms, frames over
/// 50 ms 292 -> 193, busy 41.4 -> 37.7 ms; picture clean. With SYNC_ALONE as well it was worse (arm D). `=0` off.
static SELF: crate::live::Switch = crate::live::Switch::new("DILIH_HEAP_SYNC_SELF", crate::live::unless_zero);
static ALONE: crate::live::Switch = crate::live::Switch::new("DILIH_SYNC_ALONE", crate::live::one);

/// Whether the submitting thread makes a round nobody has begun itself.
pub(super) fn self_on() -> bool {
    SELF.on()
}

/// Whether a round's work stays on the thread that makes it.
pub(super) fn alone_on() -> bool {
    ALONE.on()
}

/// [`crate::land::each_view`] for a round's work, or the same calls on this thread
/// (`DILIH_SYNC_ALONE=1`).
pub(super) fn each(count: usize, f: &(dyn Fn(usize) + Sync)) {
    if alone_on() {
        (0..count).for_each(f);
    } else {
        crate::land::each_view(true, count, f);
    }
}

// Since the last line.
const BY_THREAD: usize = 0; // rounds asked for, made by the rounds' thread
const BY_SELF: usize = 1; // by the submitting thread
const EARLY: usize = 2; // early rounds
const WALL_NS: usize = 3; // of rounds asked for
const CYCLES: usize = 4; // their thread's cycles
const LONGEST_NS: usize = 5;
const PARTS_NS: usize = 6; // ..9: asking, reading, making (rounds asked for)
const LATE_N: usize = 9; // rounds begun from idle
const LATE_NS: usize = 10;
const LATE_LONGEST_NS: usize = 11;
const FOUND_N: usize = 12; // ..16: waits by `Found`
const FOUND_NS: usize = 16; // ..20
const WHY_N: usize = 20; // ..23: waits by `Why`
const WHY_NS: usize = 23; // ..26
const WAIT_LONGEST_NS: usize = 26;
const EARLY_WALL_NS: usize = 27;
const FIELDS: usize = 28;
static N: [AtomicU64; FIELDS] = [const { AtomicU64::new(0) }; FIELDS];

fn add(what: usize, n: u64) {
    N[what].fetch_add(n, Relaxed);
}

/// Nanoseconds since the first call (never 0).
fn now_ns() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

/// When a round was asked for with none asked for and not done (0: none such waits to begin).
static IDLE_ASKED: AtomicU64 = AtomicU64::new(0);

/// A round is asked for; `idle`: every round asked for before was done.
pub(super) fn asked(idle: bool) {
    if idle {
        IDLE_ASKED.store(now_ns(), Relaxed);
    }
}

thread_local! {
    /// The parts of the round this thread is making (asking, reading, making; ns).
    static PARTS: std::cell::Cell<[u64; 3]> = const { std::cell::Cell::new([0; 3]) };
}

/// [`super::sync_heaps`]'s parts, from inside a round.
pub(super) fn parts(ns: [u64; 3]) {
    PARTS.set(ns);
}

/// A round being made by this thread: counted when dropped.
pub(super) struct Round {
    asked: bool,
    by_self: bool,
    began: Instant,
    cycles: u64,
}

impl Round {
    pub(super) fn begin(asked: bool, by_self: bool) -> Round {
        if asked {
            let at = IDLE_ASKED.swap(0, Relaxed);
            if at != 0 {
                let late = now_ns().saturating_sub(at);
                add(LATE_N, 1);
                add(LATE_NS, late);
                N[LATE_LONGEST_NS].fetch_max(late, Relaxed);
            }
        }
        PARTS.set([0; 3]);
        Round { asked, by_self, began: Instant::now(), cycles: crate::checklean::thread_cycles() }
    }
}

impl Drop for Round {
    fn drop(&mut self) {
        let wall = self.began.elapsed().as_nanos() as u64;
        if !self.asked {
            add(EARLY, 1);
            add(EARLY_WALL_NS, wall);
            return;
        }
        add(if self.by_self { BY_SELF } else { BY_THREAD }, 1);
        add(WALL_NS, wall);
        add(CYCLES, crate::checklean::thread_cycles().wrapping_sub(self.cycles));
        N[LONGEST_NS].fetch_max(wall, Relaxed);
        for (i, ns) in PARTS.get().into_iter().enumerate() {
            add(PARTS_NS + i, ns);
        }
    }
}

/// What the submitting thread found of the round it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Found {
    Done = 0,
    Running = 1,
    NotBegun = 2,
    Behind = 3,
}

/// With `done` rounds done and one `running` or not: the state of round `mine`.
pub(super) fn found(mine: u64, done: u64, running: bool) -> Found {
    if done >= mine {
        Found::Done
    } else if mine > done + 1 {
        Found::Behind
    } else if running {
        Found::Running
    } else {
        Found::NotBegun
    }
}

/// Why the round a submission waits for was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// Its mark's round (`crate::heap_marks`), asked for before the preparing.
    Marked = 0,
    /// Its mark's round, asked for at the preparing.
    MarkedNow = 1,
    /// A round of its own, begun at the preparing (no mark, or flights were waited for).
    Anew = 2,
}

/// The submitting thread waited `ns` for its round.
pub(super) fn waited(found: Found, why: Why, ns: u64) {
    add(FOUND_N + found as usize, 1);
    add(FOUND_NS + found as usize, ns);
    add(WHY_N + why as usize, 1);
    add(WHY_NS + why as usize, ns);
    N[WAIT_LONGEST_NS].fetch_max(ns, Relaxed);
}

/// The line, per frame over `frames`; nothing while no round was made.
pub(super) fn line(frames: f64) {
    let n: [u64; FIELDS] = std::array::from_fn(|i| N[i].swap(0, Relaxed));
    if let Some(text) = line_text(frames, &n, crate::checklean::cycles_per_ns(), self_on(), alone_on()) {
        tracing::info!("{text}");
    }
}

fn line_text(frames: f64, n: &[u64; FIELDS], cycles_per_ns: f64, self_on: bool, alone_on: bool) -> Option<String> {
    let made = n[BY_THREAD] + n[BY_SELF];
    if made + n[EARLY] == 0 {
        return None;
    }
    let f = frames.max(1.0);
    let per = |v: u64| v as f64 / f;
    let ms = |ns: u64| ns as f64 / 1e6 / f;
    // Milliseconds each, of `count`.
    let each = |ns: u64, count: u64| if count == 0 { 0.0 } else { ns as f64 / 1e6 / count as f64 };
    let cpu_ns = (n[CYCLES] as f64 / cycles_per_ns.max(0.001)) as u64;
    let state = |i: usize| format!("{:.1} ({:.2} ms)", per(n[FOUND_N + i]), ms(n[FOUND_NS + i]));
    let why = |i: usize| format!("{:.1} ({:.2} ms)", per(n[WHY_N + i]), ms(n[WHY_NS + i]));
    Some(format!(
        "the heaps' records' rounds per frame: {:.1} asked for and made by their thread, {:.1} by the submitting thread itself \
         (DILIH_HEAP_SYNC_SELF={}), {:.1} early ({:.2} ms each); a round asked for: {:.2} ms of the wall clock (longest {:.2}), \
         {:.2} of them its thread on a processor, {:.2} standing (locks, the threads it shares with, no processor free; \
         DILIH_SYNC_ALONE={}: 1 shares with none); by the wall clock {:.2} asking what was written, {:.2} reading and comparing, \
         {:.2} making; rounds a frame {:.2} ms of the wall clock, {:.2} on a processor; begun from idle {:.1}, {:.3} ms after \
         the asking (longest {:.2}); the submitting thread's waits by what it found: its round done {}, running {}, asked for \
         and not begun {}, behind other rounds {}; by why the round was asked: marked before the preparing {}, marked at the \
         preparing {}, anew at the preparing {}; longest wait {:.2} ms",
        per(n[BY_THREAD]),
        per(n[BY_SELF]),
        u8::from(self_on),
        per(n[EARLY]),
        each(n[EARLY_WALL_NS], n[EARLY]),
        each(n[WALL_NS], made),
        n[LONGEST_NS] as f64 / 1e6,
        each(cpu_ns, made),
        each(n[WALL_NS].saturating_sub(cpu_ns), made),
        u8::from(alone_on),
        each(n[PARTS_NS], made),
        each(n[PARTS_NS + 1], made),
        each(n[PARTS_NS + 2], made),
        ms(n[WALL_NS]),
        ms(cpu_ns),
        per(n[LATE_N]),
        each(n[LATE_NS], n[LATE_N]),
        n[LATE_LONGEST_NS] as f64 / 1e6,
        state(0),
        state(1),
        state(2),
        state(3),
        why(0),
        why(1),
        why(2),
        n[WAIT_LONGEST_NS] as f64 / 1e6,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_wait_found_follows_the_rounds_done_and_running() {
        assert_eq!(found(5, 5, false), Found::Done);
        assert_eq!(found(5, 7, true), Found::Done);
        assert_eq!(found(5, 4, true), Found::Running);
        assert_eq!(found(5, 4, false), Found::NotBegun);
        assert_eq!(found(5, 3, true), Found::Behind);
        assert_eq!(found(5, 3, false), Found::Behind);
    }

    #[test]
    fn the_switches_default_as_measured() {
        crate::live::set_for_test("DILIH_HEAP_SYNC_SELF", None);
        assert!(self_on(), "HEAP_SYNC_SELF on unless 0 (AO214)");
        for (name, on) in [("DILIH_HEAP_SYNC_SELF", self_on as fn() -> bool), ("DILIH_SYNC_ALONE", alone_on)] {
            crate::live::set_for_test(name, None);
            assert_eq!(on(), name == "DILIH_HEAP_SYNC_SELF", "{name} unset");
            crate::live::set_for_test(name, Some("0"));
            assert!(!on(), "{name}=0");
            crate::live::set_for_test(name, Some("1"));
            assert!(on(), "{name}=1");
            crate::live::set_for_test(name, None);
        }
    }

    /// Alone, the calls are the same, in order, on this thread.
    #[test]
    fn alone_makes_the_same_calls_in_order_on_this_thread() {
        crate::live::set_for_test("DILIH_SYNC_ALONE", Some("1"));
        let here = std::thread::current().id();
        let seen = std::sync::Mutex::new(Vec::new());
        each(5, &|i| {
            assert_eq!(std::thread::current().id(), here);
            seen.lock().unwrap().push(i);
        });
        assert_eq!(*seen.lock().unwrap(), vec![0, 1, 2, 3, 4]);
        crate::live::set_for_test("DILIH_SYNC_ALONE", None);
        // Shared: every number once, whichever thread.
        let seen = std::sync::Mutex::new(Vec::new());
        each(5, &|i| seen.lock().unwrap().push(i));
        let mut all = seen.into_inner().unwrap();
        all.sort_unstable();
        assert_eq!(all, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn the_line_is_per_frame_and_per_round_and_quiet_with_no_round() {
        assert_eq!(line_text(10.0, &[0; FIELDS], 3.0, false, false), None);
        let mut n = [0u64; FIELDS];
        n[BY_THREAD] = 150;
        n[BY_SELF] = 50;
        n[EARLY] = 20;
        n[EARLY_WALL_NS] = 10_000_000;
        n[WALL_NS] = 400_000_000;
        n[CYCLES] = 300_000_000; // 100 ms at 3 cycles a ns
        n[LONGEST_NS] = 9_000_000;
        n[PARTS_NS..PARTS_NS + 3].copy_from_slice(&[100_000_000, 200_000_000, 60_000_000]);
        n[LATE_N] = 40;
        n[LATE_NS] = 4_000_000;
        n[LATE_LONGEST_NS] = 1_500_000;
        n[FOUND_N + 1] = 100;
        n[FOUND_NS + 1] = 50_000_000;
        n[WHY_N] = 100;
        n[WHY_NS] = 50_000_000;
        n[WAIT_LONGEST_NS] = 7_000_000;
        let text = line_text(10.0, &n, 3.0, true, false).expect("a line");
        assert!(text.contains("15.0 asked for and made by their thread, 5.0 by the submitting thread itself (DILIH_HEAP_SYNC_SELF=1), 2.0 early (0.50 ms each)"), "{text}");
        assert!(text.contains("a round asked for: 2.00 ms of the wall clock (longest 9.00), 0.50 of them its thread on a processor, 1.50 standing"), "{text}");
        assert!(text.contains("DILIH_SYNC_ALONE=0: 1 shares with none); by the wall clock 0.50 asking what was written, 1.00 reading and comparing, 0.30 making"), "{text}");
        assert!(text.contains("rounds a frame 40.00 ms of the wall clock, 10.00 on a processor; begun from idle 4.0, 0.100 ms after the asking (longest 1.50)"), "{text}");
        assert!(text.contains("its round done 0.0 (0.00 ms), running 10.0 (5.00 ms), asked for and not begun 0.0 (0.00 ms)"), "{text}");
        assert!(text.contains("marked before the preparing 10.0 (5.00 ms)"), "{text}");
        assert!(text.ends_with("longest wait 7.00 ms"), "{text}");
    }

    /// A round counts itself when it ends: asked or early, by whom, with the parts told inside.
    #[test]
    fn a_round_counts_itself_with_its_parts() {
        let before: [u64; FIELDS] = std::array::from_fn(|i| N[i].load(Relaxed));
        asked(true);
        {
            let _round = Round::begin(true, true);
            parts([10, 20, 30]);
        }
        drop(Round::begin(false, false));
        let after: [u64; FIELDS] = std::array::from_fn(|i| N[i].load(Relaxed));
        let d = |i: usize| after[i] - before[i];
        assert_eq!((d(BY_SELF), d(BY_THREAD), d(EARLY), d(LATE_N)), (1, 0, 1, 1));
        assert_eq!((d(PARTS_NS), d(PARTS_NS + 1), d(PARTS_NS + 2)), (10, 20, 30));
        waited(Found::NotBegun, Why::Anew, 500);
        assert_eq!(N[FOUND_NS + 2].load(Relaxed) - before[FOUND_NS + 2], 500);
        assert_eq!(N[WHY_N + 2].load(Relaxed) - before[WHY_N + 2], 1);
    }
}
