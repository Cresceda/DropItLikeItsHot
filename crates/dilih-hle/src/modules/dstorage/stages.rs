//! (`DILIH_DSTORAGE_STAGES=1`, off unless set; read once) Where the storage
//! workers' time goes: added to the `dstorage: last 5.0 s` line as worker-
//! seconds per second of each stage, next to `busy_workers` (wall time).
//! Each worker adds to its own counters and hands them on once per request;
//! with the switch off nothing reads a clock.
//!
//! `cpu`: the workers' processor time (`GetThreadTimes`, so counted in clock
//! ticks: right over many requests, not one), against `busy_workers` wall
//! time. `lock`: waiting for the scheduler's lock after a request.
//! `hit_read`, `hit_hash`: a disk-cache hit's read and BLAKE3 check;
//! `miss`: a lookup that found nothing usable. `put`: handing a result to
//! the disk cache (its copy included). `keep`: the memory cache's copy.
//! `read_raw`: an uncompressed read from a file into the destination;
//! `read_src`: a compressed source read into the worker's buffer. `fill`:
//! everything that writes the destination's bytes (a copy, a raw read, a
//! direct hit read, or decompressing when not staged: `read_raw` is inside
//! it). Its bookkeeping, apart: `open` (`kernel_writing` and its end),
//! `noted` (`kernel_will_write` / `title_memory_written`), `pool`
//! (`cardonly::pool_writing`, the card-only gate), `pages` (the page list
//! and window, read again after), `written` (`xmem::pages_written`).
//! `faults_in_fill`: the process's page faults while a fill ran, summed
//! over the fills (workers fill side by side and every thread's faults
//! count, so it reads high), against all of the process's `faults`.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) enum S {
    Cpu,
    Lock,
    HitRead,
    HitHash,
    Miss,
    Put,
    Keep,
    ReadRaw,
    ReadSrc,
    Fill,
    Open,
    Noted,
    Pool,
    Pages,
    Written,
    /// A count, not nanoseconds.
    Faults,
}

const N: usize = S::Faults as usize + 1;
const NAMES: [&str; N] = [
    "cpu",
    "lock",
    "hit_read",
    "hit_hash",
    "miss",
    "put",
    "keep",
    "read_raw",
    "read_src",
    "fill",
    "open",
    "noted",
    "pool",
    "pages",
    "written",
    "faults_in_fill",
];

static SUM: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

thread_local! {
    static MINE: [Cell<u64>; N] = const { [const { Cell::new(0) }; N] };
    /// This thread's processor time at its last request's end (100 ns units).
    static CPU_AT: Cell<u64> = const { Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Tests: stages counted on this thread.
    pub(super) static TEST_ON: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn on() -> bool {
    #[cfg(test)]
    if TEST_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_DSTORAGE_STAGES").is_ok_and(|v| v.trim() == "1"))
}

pub(super) fn add(s: S, n: u64) {
    MINE.with(|m| m[s as usize].set(m[s as usize].get() + n));
}

/// A stage's start (`None`, no clock read, with the switch off).
pub(super) fn start() -> Option<Instant> {
    on().then(Instant::now)
}

pub(super) fn end(s: S, started: Option<Instant>) {
    if let Some(t) = started {
        add(s, t.elapsed().as_nanos() as u64);
    }
}

/// `f`, timed as `s`.
pub(super) fn time<R>(s: S, f: impl FnOnce() -> R) -> R {
    let t = start();
    let r = f();
    end(s, t);
    r
}

/// `f`, a fill of the destination: timed, with the process's page faults meanwhile.
pub(super) fn fill<R>(f: impl FnOnce() -> R) -> R {
    if !on() {
        return f();
    }
    let (faults, t) = (page_faults(), Instant::now());
    let r = f();
    add(S::Fill, t.elapsed().as_nanos() as u64);
    add(S::Faults, page_faults().saturating_sub(faults));
    r
}

/// A worker's request is done: its processor time since the last, and its
/// counters handed on to the line.
pub(super) fn request_done() {
    if !on() {
        return;
    }
    let cpu = thread_cpu();
    let last = CPU_AT.replace(cpu);
    if last != 0 {
        add(S::Cpu, cpu.saturating_sub(last) * 100);
    }
    MINE.with(|m| {
        for (mine, sum) in m.iter().zip(&SUM) {
            let n = mine.take();
            if n != 0 {
                sum.fetch_add(n, Relaxed);
            }
        }
    });
}

/// This thread's counters, taken (tests).
#[cfg(test)]
pub(super) fn mine() -> [u64; N] {
    MINE.with(|m| std::array::from_fn(|i| m[i].take()))
}

/// The line's part: each stage in worker-seconds per second of `secs`, the
/// faults per second; `None` with the switch off.
pub(super) fn text(secs: f64) -> Option<String> {
    if !on() {
        return None;
    }
    static FAULTS_AT: AtomicU64 = AtomicU64::new(0);
    let faults = page_faults();
    let before = FAULTS_AT.swap(faults, Relaxed);
    Some(format(
        std::array::from_fn(|i| SUM[i].swap(0, Relaxed)),
        secs,
        (before != 0).then(|| faults.saturating_sub(before)),
    ))
}

fn format(sums: [u64; N], secs: f64, faults: Option<u64>) -> String {
    let mut out = String::new();
    for (i, (name, n)) in NAMES.iter().zip(sums).enumerate() {
        let per_s = n as f64 / secs;
        out += &if i == S::Faults as usize {
            format!("{name} {per_s:.0}/s")
        } else {
            format!("{name} {:.3}, ", per_s / 1e9)
        };
    }
    if let Some(f) = faults {
        out += &format!(", faults {:.0}/s", f as f64 / secs);
    }
    out
}

/// This thread's processor time (user + kernel), in 100 ns units.
fn thread_cpu() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own thread and four valid out pointers.
    unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let n = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    n(kernel) + n(user)
}

fn page_faults() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    u64::from(c.PageFaultCount)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_reads_worker_seconds_per_second() {
        let mut sums = [0; N];
        sums[S::Cpu as usize] = 2_500_000_000;
        sums[S::Faults as usize] = 1000;
        let text = format(sums, 5.0, Some(500));
        assert!(text.starts_with("cpu 0.500, lock 0.000, "), "{text}");
        assert!(
            text.ends_with("written 0.000, faults_in_fill 200/s, faults 100/s"),
            "{text}"
        );
    }

    /// Off: nothing counted, no clock.
    #[test]
    fn off_counts_nothing() {
        assert!(start().is_none());
        time(S::Fill, || {
            std::thread::sleep(std::time::Duration::from_millis(2))
        });
        fill(|| ());
        request_done();
        assert_eq!(mine(), [0; N]);
    }

    /// The overhead of a request's worth of stages with the switch on
    /// (`cargo test -- --ignored --nocapture stage_overhead`).
    #[test]
    #[ignore]
    fn stage_overhead() {
        TEST_ON.set(true);
        let n = 20_000;
        let t = Instant::now();
        for _ in 0..n {
            for s in [
                S::Lock,
                S::Miss,
                S::Keep,
                S::Put,
                S::Open,
                S::Noted,
                S::Pool,
                S::Pages,
                S::Written,
            ] {
                time(s, || ());
            }
            fill(|| ());
            request_done();
        }
        TEST_ON.set(false);
        println!(
            "stages: {:.2} us a request",
            t.elapsed().as_secs_f64() * 1e6 / f64::from(n)
        );
    }
}
