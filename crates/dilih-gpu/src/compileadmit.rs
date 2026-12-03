//! Driver shader compiles admitted by the PC's memory (`DILIH_COMPILE_ADMIT=1`, off by default:
//! with ray tracing on, a 32 GB PC runs within ~1 GB of its commit limit and admission then held
//! compiles to one at a time for minutes; meant for 16 GB PCs, where too many compiles at once can
//! run the driver out of memory).
//!
//! A pipeline the pipeline library does not hold is compiled by the driver
//! inside our process, on the thread that asks: the pipeline workers, a dozen
//! or more at once while a cold cache fills (`pipeline::make`). A big program
//! takes gigabytes for a moment, and a driver that then finds no memory does
//! not fail the call, it ends the process (NVIDIA's shader assembler with
//! eight compiles at once on PCs with 16 GB). Nothing can catch that, so a
//! compile must not start without the memory for it:
//! - with no other compile running one always starts: loading goes on;
//! - with others running, one more starts only while the commit left, less
//!   what the running ones are expected to take, stays above a floor
//!   (`DILIH_COMPILE_COMMIT_FLOOR_MB`, 1024), and free physical memory, less
//!   the same, above its own (`DILIH_COMPILE_RAM_FLOOR_MB`, 512);
//! - else it waits until a running one ends. A compile is never refused: past
//!   its patience (60 s on a pipeline worker, 1 s on any other thread, which
//!   the title may be waiting for) it starts all the same, counted, as it
//!   would have without the rule.
//!
//! What one compile takes is learned: while compiles run the process's
//! private bytes are looked at five times a second, and each compile's peak
//! above the higher of its start and end figures, shared among the compiles
//! that ran beside it, is one sample. A compile is expected to take the
//! largest of the last sixteen samples, at least 256 MB; 1 GB until four are
//! known.
//!
//! A line every ten seconds while compiles start (`dilih_gpu::compileadmit`,
//! info).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MB: u64 = 1 << 20;
const GB: u64 = 1 << 30;

/// Whether compiles are admitted by memory.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_COMPILE_ADMIT").is_some_and(|v| v == "1");
        let (commit, physical) = floors();
        tracing::info!(
            on,
            commit_floor_mb = commit / MB,
            ram_floor_mb = physical / MB,
            "compile admission: a driver compile starts beside others only while the commit left and the free memory, \
             less what the running compiles are expected to take, stay above their floors; one always runs \
             (DILIH_COMPILE_ADMIT=1 turns it on)"
        );
        on
    })
}

/// The floors: commit left and free physical memory, in bytes (0: not checked).
fn floors() -> (u64, u64) {
    static FLOORS: OnceLock<(u64, u64)> = OnceLock::new();
    *FLOORS.get_or_init(|| {
        let mb = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default) * MB
        };
        (mb("DILIH_COMPILE_COMMIT_FLOOR_MB", 1024), mb("DILIH_COMPILE_RAM_FLOOR_MB", 512))
    })
}

/// Whether one more compile may start beside `running` others, each expected
/// to take `expected` bytes the system's figures may not show yet, with
/// `free_commit` and `free_physical` left now (`None`: not known) and the
/// floors `(commit, physical)`.
fn admit(running: usize, expected: u64, free_commit: Option<u64>, free_physical: Option<u64>, floors: (u64, u64)) -> bool {
    if running == 0 {
        return true;
    }
    let ahead = (running as u64).saturating_mul(expected);
    let above = |free: Option<u64>, floor: u64| floor == 0 || free.is_none_or(|free| free.saturating_sub(ahead) >= floor);
    above(free_commit, floors.0) && above(free_physical, floors.1)
}

/// Samples kept of what compiles took.
const KEPT: usize = 16;
/// Samples known before they are trusted over the first guess.
const TRUSTED: u64 = 4;
const FIRST_GUESS: u64 = GB;
const LEAST: u64 = 256 * MB;
const MOST: u64 = 6 * GB;

/// What compiles took lately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Learned {
    recent: [u64; KEPT],
    known: u64,
}

impl Learned {
    fn record(&mut self, bytes: u64) {
        self.recent[(self.known % KEPT as u64) as usize] = bytes;
        self.known += 1;
    }

    /// Bytes one compile is expected to take.
    fn expected(&self) -> u64 {
        let largest = self.recent.iter().copied().max().unwrap_or(0);
        let least = if self.known < TRUSTED { FIRST_GUESS } else { LEAST };
        largest.max(least).min(MOST)
    }
}

/// What a compile took: its peak private bytes above the higher of its start
/// and end figures (what stays committed after it is not its own), shared
/// among the `overlap` compiles that ran together with it.
fn took(start: u64, peak: u64, end: u64, overlap: u64) -> u64 {
    peak.saturating_sub(start.max(end)) / overlap.max(1)
}

/// One compile running.
struct Running {
    id: u64,
    start: u64,
    peak: u64,
    /// The most compiles that ran at once while it ran, itself included.
    overlap: u64,
}

#[derive(Default)]
struct State {
    running: Vec<Running>,
    next: u64,
    learned: Learned,
    /// Since the start: compiles started, the most at once, compiles that
    /// waited and their milliseconds, compiles started past their patience,
    /// the largest one measured.
    started: u64,
    most: u64,
    waited: u64,
    waited_ms: u64,
    overran: u64,
    largest: u64,
    /// Compiles started since the last line.
    since_line: u64,
}

impl State {
    fn start(&mut self, private: u64) -> u64 {
        let id = self.next;
        self.next += 1;
        self.started += 1;
        self.since_line += 1;
        self.running.push(Running { id, start: private, peak: private, overlap: 1 });
        let n = self.running.len() as u64;
        self.most = self.most.max(n);
        for r in &mut self.running {
            r.overlap = r.overlap.max(n);
        }
        id
    }

    fn end(&mut self, id: u64, private: u64) {
        let Some(at) = self.running.iter().position(|r| r.id == id) else {
            return;
        };
        let r = self.running.swap_remove(at);
        let bytes = took(r.start, r.peak.max(private), private, r.overlap);
        self.learned.record(bytes);
        self.largest = self.largest.max(bytes);
    }

    fn sample(&mut self, private: u64) {
        for r in &mut self.running {
            r.peak = r.peak.max(private);
        }
    }
}

struct Gate {
    state: Mutex<State>,
    ended: Condvar,
}

fn gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    static WATCHER: std::sync::Once = std::sync::Once::new();
    let gate = GATE.get_or_init(|| Gate { state: Mutex::new(State::default()), ended: Condvar::new() });
    WATCHER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("dilih-compile-memory".into()).spawn(watch) {
            tracing::warn!(error = %e, "compile admission: no thread to measure compiles");
        }
    });
    gate
}

fn lock(gate: &Gate) -> std::sync::MutexGuard<'_, State> {
    gate.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// The process's private bytes now.
fn private_bytes() -> u64 {
    crate::memline::process_memory().1
}

/// A compile that may run: held for the compile's length; dropping it
/// measures the compile and lets one that waits start.
pub(crate) struct Permit {
    id: u64,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let gate = gate();
        let private = private_bytes();
        lock(gate).end(self.id, private);
        gate.ended.notify_all();
    }
}

/// Waits until a driver compile may start ([`admit`]), and returns the permit
/// to hold while it runs. `None` with the admission off.
pub(crate) fn begin() -> Option<Permit> {
    if !on() {
        return None;
    }
    let gate = gate();
    let worker = std::thread::current().name().is_some_and(|n| n.starts_with("dilih-pipelines-"));
    let patience = if worker { Duration::from_secs(60) } else { Duration::from_secs(1) };
    let began = Instant::now();
    let mut waited = false;
    let mut state = lock(gate);
    loop {
        let free = crate::residency::system_free();
        let go = admit(state.running.len(), state.learned.expected(), free.map(|f| f.1), free.map(|f| f.0), floors());
        let overrun = !go && began.elapsed() >= patience;
        if go || overrun {
            if waited {
                state.waited += 1;
                state.waited_ms += began.elapsed().as_millis() as u64;
            }
            if overrun {
                state.overran += 1;
                let n = state.overran;
                if n == 1 || n.is_power_of_two() {
                    tracing::warn!(
                        overran_so_far = n,
                        running = state.running.len(),
                        free_commit_mb = free.map_or(0, |f| f.1 / MB),
                        "compile admission: a compile waited past its patience for memory and starts all the same"
                    );
                }
            }
            let id = state.start(private_bytes());
            return Some(Permit { id });
        }
        waited = true;
        // Woken when a compile ends; looked at again after a while in any
        // case (other programs on the PC come and go).
        state = gate.ended.wait_timeout(state, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The measuring thread: the process's private bytes while compiles run,
/// and the line.
fn watch() {
    static LINES: AtomicU64 = AtomicU64::new(0);
    let mut last_line = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let gate = gate();
        if !lock(gate).running.is_empty() {
            let private = private_bytes();
            lock(gate).sample(private);
        }
        if last_line.elapsed() < Duration::from_secs(10) {
            continue;
        }
        last_line = Instant::now();
        let text = {
            let mut s = lock(gate);
            if s.since_line == 0 && s.running.is_empty() {
                continue;
            }
            s.since_line = 0;
            format!(
                "{} running (at most {} at once), {} started, {} waited for memory ({} ms in all), {} started past their \
                 patience; one is expected to take {} MB (from {} measured, the largest {} MB)",
                s.running.len(),
                s.most,
                s.started,
                s.waited,
                s.waited_ms,
                s.overran,
                s.learned.expected() / MB,
                s.learned.known,
                s.largest / MB,
            )
        };
        let free = crate::residency::system_free();
        tracing::info!(
            n = LINES.fetch_add(1, Relaxed) + 1,
            "compile admission: process {} MB private; the PC has {} MB free and {} MB left to commit; compiles: {text}",
            private_bytes() / MB,
            free.map_or(0, |f| f.0 / MB),
            free.map_or(0, |f| f.1 / MB),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOORS: (u64, u64) = (4 * GB, GB);

    #[test]
    fn one_compile_always_starts() {
        assert!(admit(0, 6 * GB, Some(0), Some(0), FLOORS));
    }

    #[test]
    fn more_start_only_while_the_running_ones_leave_the_floors() {
        // Two running at 1 GB each: 7 GB of commit leaves 5 over a 4 GB floor.
        assert!(admit(2, GB, Some(7 * GB), Some(8 * GB), FLOORS));
        assert!(!admit(2, GB, Some(5 * GB), Some(8 * GB), FLOORS));
        // Free physical memory likewise.
        assert!(!admit(1, GB, Some(20 * GB), Some(GB + GB / 2), FLOORS));
        // Figures not known: nothing is known to be wrong.
        assert!(admit(8, GB, None, None, FLOORS));
        // A floor of 0 is not checked.
        assert!(admit(8, GB, Some(0), Some(0), (0, 0)));
    }

    #[test]
    fn the_guess_holds_until_four_are_measured_then_the_largest_of_the_last_sixteen() {
        let mut l = Learned::default();
        assert_eq!(l.expected(), GB);
        for _ in 0..3 {
            l.record(100 * MB);
        }
        assert_eq!(l.expected(), GB, "three small ones do not lower the guess");
        l.record(100 * MB);
        assert_eq!(l.expected(), LEAST, "measured, and not under the least");
        l.record(3 * GB);
        assert_eq!(l.expected(), 3 * GB, "a big one raises it at once");
        for _ in 0..KEPT {
            l.record(500 * MB);
        }
        assert_eq!(l.expected(), 500 * MB, "and is forgotten sixteen later");
        l.record(9 * GB);
        assert_eq!(l.expected(), MOST);
    }

    #[test]
    fn a_compile_takes_its_peak_above_what_stays_shared_among_those_beside_it() {
        assert_eq!(took(10 * GB, 13 * GB, 10 * GB + GB / 2, 2), 5 * GB / 4);
        assert_eq!(took(10 * GB, 13 * GB, 9 * GB, 1), 3 * GB);
        assert_eq!(took(10 * GB, 9 * GB, 9 * GB, 1), 0);
    }

    #[test]
    fn overlaps_are_counted_while_compiles_run_together() {
        let mut s = State::default();
        let a = s.start(10 * GB);
        let b = s.start(10 * GB);
        s.sample(12 * GB);
        assert_eq!(s.most, 2);
        s.end(a, 10 * GB);
        // 2 GB above the start, shared by two.
        assert_eq!(s.learned.recent[0], GB);
        s.end(b, 10 * GB);
        assert_eq!(s.learned.known, 2);
        assert!(s.running.is_empty());
    }
}
