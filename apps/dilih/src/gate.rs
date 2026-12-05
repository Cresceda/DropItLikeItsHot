//! (From Darner's preload gate, 50ed5a9; GPL-3.0; rewritten.) The launcher's CPU-load presets
//! and pause for the steps before a start (`dilih shaders`, `dilih warm`): the launcher names a
//! file in `DILIH_PRELOAD_GATE` and writes into it `pause` or a percent of the step's threads
//! that may work (`100`, or no file or switch: all, as before).
//!
//! A step asks before it takes new work ([`wait_turn`]): with a limit of p % the first
//! `max(1, ceil(p x threads / 100))` of its threads work and the others wait; paused, all wait.
//! Work under way always finishes. A process `dilih warm` started holds before its next pipeline
//! while paused ([`hold_while_paused`]) and says so every second, so that the warm-up's watch over
//! silent processes does not take it for hung.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What the file says: paused, or the percent of threads that may work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Paused,
    Percent(u32),
}

/// The file's text read as a [`Gate`]; anything else is no limit.
fn parse(text: &str) -> Gate {
    let t = text.trim();
    if t.eq_ignore_ascii_case("pause") {
        return Gate::Paused;
    }
    Gate::Percent(t.trim_end_matches('%').trim().parse::<u32>().map_or(100, |p| p.clamp(1, 100)))
}

/// How many of `threads` may work under a limit of `percent`.
fn allowed(percent: u32, threads: usize) -> usize {
    (threads * percent as usize).div_ceil(100).clamp(1, threads.max(1))
}

/// The gate now: the file is read again at most every quarter second.
fn now() -> Gate {
    static LAST: Mutex<Option<(Instant, Gate)>> = Mutex::new(None);
    let Some(file) = std::env::var_os("DILIH_PRELOAD_GATE").filter(|f| !f.is_empty()) else {
        return Gate::Percent(100);
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, gate)) = *last
        && at.elapsed() < Duration::from_millis(250)
    {
        return gate;
    }
    let gate = std::fs::read_to_string(file).map_or(Gate::Percent(100), |t| parse(&t));
    *last = Some((Instant::now(), gate));
    gate
}

/// Waits until thread `slot` of `threads` may take new work.
pub(crate) fn wait_turn(slot: usize, threads: usize) {
    loop {
        match now() {
            Gate::Percent(p) if slot < allowed(p, threads) => return,
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Waits while the gate says pause, calling `alive` every second meanwhile.
pub(crate) fn hold_while_paused(mut alive: impl FnMut()) {
    let mut said = Instant::now();
    while now() == Gate::Paused {
        std::thread::sleep(Duration::from_millis(200));
        if said.elapsed() >= Duration::from_secs(1) {
            alive();
            said = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Gate, allowed, parse};

    #[test]
    fn the_file_says_pause_or_a_percent() {
        assert_eq!(parse("pause\r\n"), Gate::Paused);
        assert_eq!(parse("PAUSE"), Gate::Paused);
        assert_eq!(parse("50"), Gate::Percent(50));
        assert_eq!(parse(" 25% "), Gate::Percent(25));
        assert_eq!(parse("0"), Gate::Percent(1));
        assert_eq!(parse("400"), Gate::Percent(100));
        assert_eq!(parse(""), Gate::Percent(100));
        assert_eq!(parse("go"), Gate::Percent(100));
    }

    #[test]
    fn a_limit_lets_a_share_of_the_threads_work_and_never_none() {
        assert_eq!(allowed(100, 14), 14);
        assert_eq!(allowed(50, 14), 7);
        assert_eq!(allowed(25, 14), 4);
        assert_eq!(allowed(10, 14), 2);
        assert_eq!(allowed(1, 14), 1);
        assert_eq!(allowed(80, 1), 1);
        assert_eq!(allowed(50, 0), 1);
    }
}
