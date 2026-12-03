//! (`DILIH_CPU_SAMPLE=<times a second>`, off by default) Which functions the process's processor
//! time goes to, thread by thread, without a system profiler (which needs an administrator).
//!
//! # Switches
//!
//! - `DILIH_CPU_SAMPLE=250`: looks a second (10 to 2000; `1` is 250; `0` or unset: off).
//! - `DILIH_CPU_SAMPLE_FROM=120`: seconds after the process started the window begins.
//! - `DILIH_CPU_SAMPLE_SECONDS=60`: its length.
//! - `DILIH_CPU_SAMPLE_OUT=<file>`: where the file goes. Unset: `cpu-sample.txt` in the run's
//!   folder, if `DILIH_PRESS_FILE` (which the harness sets) lies in one, else
//!   `cpu-sample\cpu-sample-<unix time>.txt` in `DILIH_DATA_DIR` (or `%LOCALAPPDATA%\dilih\data`).
//!
//! One window a run. At its end a summary goes to the log and the counts to the file, which
//! `cargo xtask cpu-report` reads. (`DILIH_RIP_SAMPLE` is the older look at six threads, named
//! in the log; `DILIH_PROFILE`, in diagnostics builds, counts waiting threads too.)
//!
//! # What is sampled
//!
//! At each look every thread whose cycle count (`QueryThreadCycleTime`) moved since the last look
//! is asked twice in a row: if the count moves between the two questions it is on a processor now,
//! and only then it is sampled (measured on a loaded PC: in 3,500 trials the count never stood
//! still while the thread ran). So a thread that worked and now waits is not charged to its wait,
//! while work inside a system call is charged to the call. A thread's samples are spread over its
//! processor time of the window: cycles, turned into milliseconds by the rate all threads together
//! show against `GetThreadTimes`, so the numbers add up to the ones of `DILIH_THREAD_CPU`.
//!
//! Of a sample: the module, the place in it, and the first [`CALLERS`] functions of ours above it
//! (time in a library or the driver is thereby known by the function of ours that called it). The
//! walk reads a copy of the top [`COPIED`] bytes of the stack ([`unwind`]).
//!
//! **The title is one block**: a place in the title's images is recorded as "the title", without
//! its address; no byte of them is read (code, headers or unwind tables) and a walk ends there.
//!
//! # Why stopping threads cannot hang the process
//!
//! A stopped thread may hold any lock: a heap's, the loader's, one of ours, the driver's. The
//! sampler would wait for ever for one of them, so between `SuspendThread` and `ResumeThread`
//! ([`take`]) it does nothing but these:
//!
//! - **Four kinds of system call**: suspend, read the context, read memory, resume. Their
//!   `kernelbase` parts are thin: no heap, no loader, no lock; the last error is thread-local. The
//!   imports were bound when the executable was loaded, so no call resolves one.
//! - **No allocation, no logging, no formatting, no panic**: the buffers are made beforehand, the
//!   arithmetic wraps, nothing is indexed, the title's ranges are gone through by iterator.
//! - **No fault that a handler sees**: the stack and the thread's block are read with
//!   `ReadProcessMemory`, which fails where a plain read would fault; our vectored handlers (the
//!   write guards) take locks. The buffers are our own committed memory, which no guard covers.
//! - **No `RtlLookupFunctionEntry`**, which takes the lock of the loader's function table: the walk
//!   is done after the thread runs again, with tables read beforehand.
//!
//! In the kernel: a thread is suspended by an asynchronous procedure call, which is held back while
//! the thread holds the kernel's own locks, so a stopped thread holds none that the sampler's system
//! calls need. `GetThreadContext` waits for a call of that kind too, and gives the registers of user
//! mode: once it returns, the thread has stopped, or is in a system call it cannot leave without
//! stopping. Either way its user-mode code does not run while its stack is copied. (This is the
//! documented design of the two calls as we understand it, not something a test can show.)
//!
//! **Two threads that stop each other** could both stay stopped. The sampler never stops itself, and
//! it does not start beside the other samplers (`DILIH_RIP_SAMPLE`, `DILIH_PROFILE`, `DILIH_STACKS`,
//! `DILIH_TIMELINE`). The title has no reason to stop a thread it did not make. A thread stopped by
//! someone else as well stays stopped until both let go (the system counts).
//!
//! One thread is stopped at a time, for some tens of microseconds. If the process ends meanwhile,
//! everything ends.
//!
//! # What it costs and gets wrong
//!
//! The sampler runs above normal priority, so it gets a processor when all are busy (else it would
//! see only the moments when one is free). Its own time is in the file. A thread pushed off its
//! processor at the moment of the look is passed over for that look; a thread that lives less than a
//! second may be missed. Unnamed threads that began in a library (the driver's workers) get groups of
//! their own, where `DILIH_THREAD_CPU` counts them with the title's.
//!
//! # The file
//!
//! Text, a record a line: `exe <path>`; `symbols <id>` (the `.pdb`'s, with its age); `window from _
//! seconds _ frames _ hz _ rounds _ own_ms _`; `module <n> <kind> <base> <size> <stamp> <name>` (hex;
//! kind `o` this executable, `t` the title, `n` named system library, `p` plain, `c` closed);
//! `thread <n> <id> <ms> <samples> <group>|<name>`; `s <thread> <count> <module> <offset> <module
//! our function called> <end> <our functions...>` (module `-`: none; end `t` the title's code, `m`
//! enough, `x` lost). Offsets are from the module's base, so where the run's modules lay does not
//! matter.

mod modules;
mod tally;
#[cfg(test)]
mod tests;
mod unwind;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, GetProcessTimes, GetThreadTimes, OpenThread, ResumeThread,
    SetThreadPriority, SuspendThread, THREAD_GET_CONTEXT, THREAD_PRIORITY_HIGHEST, THREAD_QUERY_INFORMATION,
    THREAD_SUSPEND_RESUME,
};
use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;

use modules::{Kind, Modules, peek, peek_into};
use tally::{CALLERS, End, NOWHERE, Stack, Tally, ThreadLine};
use unwind::Place;

/// Bytes of the stack copied, at most.
const COPIED: usize = 32 << 10;
/// Frames walked, at most.
const FRAMES: usize = 48;

/// What was asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Asked {
    hz: f64,
    from: Duration,
    length: Duration,
}

fn asked(get: &dyn Fn(&str) -> Option<String>) -> Option<Asked> {
    let number =
        |name: &str| get(name).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0);
    let hz = number("DILIH_CPU_SAMPLE").filter(|hz| *hz > 0.0)?;
    let seconds = |name: &str, usual: f64| Duration::from_secs_f64(number(name).unwrap_or(usual).min(1e6));
    Some(Asked {
        hz: if hz == 1.0 { 250.0 } else { hz.clamp(10.0, 2000.0) },
        from: seconds("DILIH_CPU_SAMPLE_FROM", 120.0),
        length: seconds("DILIH_CPU_SAMPLE_SECONDS", 60.0).max(Duration::from_secs(1)),
    })
}

/// Called about once a second once frames are shown: the first call starts the sampler.
pub(crate) fn note_presenting_thread() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.load(Ordering::Relaxed) || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(asked) = asked(&|name| std::env::var(name).ok()) else { return };
    let others = ["DILIH_RIP_SAMPLE", "DILIH_PROFILE", "DILIH_STACKS", "DILIH_TIMELINE"];
    if let Some(other) = others.iter().find(|v| crate::switch::on(v)) {
        tracing::warn!("DILIH_CPU_SAMPLE: not started beside {other} (two samplers could stop each other)");
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("dilih-cpu-sample".into()).spawn(move || run(asked)) {
        tracing::warn!("DILIH_CPU_SAMPLE: the sampling thread could not start: {e}");
    }
}

fn run(asked: Asked) {
    std::thread::sleep(asked.from.saturating_sub(age()));
    let from = age().as_secs_f64();
    tracing::warn!(
        "DILIH_CPU_SAMPLE: sampling begins, {from:.0} s after the start, {} times a second for {:?}",
        asked.hz,
        asked.length
    );
    let (mut tally, modules) = collect(asked.hz, asked.length, &crate::frame::current);
    tally.from = from;
    let file = out();
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&file, tally.text(&modules.all)));
    tracing::warn!(
        "DILIH_CPU_SAMPLE: CPU ms a frame by thread group and module ({} frames in {:.1} s; {} samples in {} looks; the \
         sampler itself {:.0} ms a second): {}",
        tally.frames,
        tally.seconds,
        tally.threads.iter().map(|t| u64::from(t.samples)).sum::<u64>(),
        tally.rounds,
        tally.own_ms / tally.seconds.max(1e-3),
        tally.summary(&modules.all).join(" | ")
    );
    match written {
        Ok(()) => tracing::warn!("DILIH_CPU_SAMPLE: written to {}", file.display()),
        Err(e) => tracing::warn!("DILIH_CPU_SAMPLE: {} could not be written: {e}", file.display()),
    }
}

/// Where the file goes (the module's doc).
fn out() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(file) = var("DILIH_CPU_SAMPLE_OUT") {
        return file;
    }
    if let Some(run) = var("DILIH_PRESS_FILE").and_then(|f| f.parent().map(PathBuf::from))
        && run.join("meta.json").is_file()
    {
        return run.join("cpu-sample.txt");
    }
    let data = var("DILIH_DATA_DIR")
        .or_else(|| var("LOCALAPPDATA").map(|l| l.join("dilih").join("data")))
        .unwrap_or_else(std::env::temp_dir);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    data.join("cpu-sample").join(format!("cpu-sample-{now}.txt"))
}

fn ticks(t: FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

const NO_TIME: FILETIME = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };

/// Since this process started.
fn age() -> Duration {
    let [mut created, mut exited, mut kernel, mut user] = [NO_TIME; 4];
    let mut now = NO_TIME;
    // SAFETY: five out pointers.
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user);
        windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime(&mut now);
    }
    Duration::from_micros(ticks(now).saturating_sub(ticks(created)) / 10)
}

/// A thread's processor time (100 ns).
fn cpu(handle: HANDLE) -> u64 {
    let [mut created, mut exited, mut kernel, mut user] = [NO_TIME; 4];
    // SAFETY: a thread's handle and four out pointers.
    unsafe { GetThreadTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    ticks(kernel) + ticks(user)
}

fn cycles(handle: HANDLE) -> u64 {
    let mut n = 0;
    // SAFETY: a thread's handle and an out pointer.
    unsafe { QueryThreadCycleTime(handle, &mut n) };
    n
}

/// A thread's block in memory (its stack's ends are in it), and where it began.
fn block_and_start(handle: HANDLE) -> (u64, u64) {
    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
    };
    // THREAD_BASIC_INFORMATION: the second of its six words is the block's address.
    let (mut basic, mut start) = ([0u64; 6], 0u64);
    let none = std::ptr::null_mut;
    // SAFETY: buffers of the sizes given.
    unsafe {
        NtQueryInformationThread(handle, ThreadBasicInformation, basic.as_mut_ptr().cast(), 48, none());
        NtQueryInformationThread(handle, ThreadQuerySetWin32StartAddress, (&raw mut start).cast(), 8, none());
    }
    (basic[1], start)
}

/// A thread that is looked at.
struct Known {
    id: u32,
    handle: HANDLE,
    name: String,
    block: u64,
    /// The module it began in.
    start: Option<usize>,
    /// Its cycles and processor time when the window began (0 for a thread begun later).
    first: u64,
    first_cpu: u64,
    last: u64,
    samples: u32,
}

impl Drop for Known {
    fn drop(&mut self) {
        // SAFETY: opened by `look_for_threads`.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Opens the threads that are new (`first`: the window begins, so what they used is not its).
fn look_for_threads(known: &mut Vec<Known>, modules: &Modules, first: bool) {
    // SAFETY: a plain query.
    let me = unsafe { GetCurrentThreadId() };
    let have: HashSet<u32> = known.iter().map(|k| k.id).collect();
    for k in known.iter_mut().filter(|k| k.name.is_empty()) {
        // (A thread names itself once it runs.)
        k.name = crate::prof::threads::name(k.handle);
    }
    for id in crate::prof::threads::thread_ids() {
        if id == me || have.contains(&id) || known.len() >= usize::from(u16::MAX) {
            continue;
        }
        // SAFETY: a thread of this process; the handle is closed with the entry. It stays open
        // for the window, so the id is not given to another thread.
        let handle =
            unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) };
        if handle.is_null() {
            continue;
        }
        let (block, start) = block_and_start(handle);
        let now = cycles(handle);
        known.push(Known {
            id,
            handle,
            name: crate::prof::threads::name(handle),
            block,
            start: modules.find(start),
            first: if first { now } else { 0 },
            first_cpu: if first { cpu(handle) } else { 0 },
            last: now,
            samples: 0,
        });
    }
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// What is read of a stopped thread. Made once, before anything is stopped.
struct Shot {
    context: Aligned,
    /// The stack from `rsp` on, `copied` bytes of it.
    stack: [u64; COPIED / 8],
    copied: usize,
}

impl Shot {
    fn new() -> Box<Shot> {
        // SAFETY: plain data, for which zero is a value.
        unsafe { Box::new(std::mem::zeroed()) }
    }

    fn place(&self) -> Place {
        let c = &self.context.0;
        Place {
            rip: c.Rip,
            regs: [
                c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14,
                c.R15,
            ],
        }
    }

    /// The 8 bytes of the stack at an address, if they were copied.
    fn word(&self, address: u64) -> Option<u64> {
        let at = address.checked_sub(self.context.0.Rsp)? as usize;
        if !at.is_multiple_of(8) || at.checked_add(8)? > self.copied {
            return None;
        }
        self.stack.get(at / 8).copied()
    }
}

/// Stops a thread, copies its registers and the top of its stack, and lets it go on. In the title's
/// own code (`title`: its images' ranges) the stack is not read. False: nothing was read.
///
/// While the thread is stopped nothing may allocate, lock, log, fault or panic: the module's doc.
fn take(thread: HANDLE, block: u64, title: &[(u64, u64)], shot: &mut Shot) -> bool {
    shot.copied = 0;
    shot.context.0.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
    let mut ends = [0u64; 2];
    // SAFETY: a handle opened for this; the buffers are of the sizes given; every suspend that
    // worked is followed by its resume, and nothing between them can leave the function.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return false;
        }
        let known = GetThreadContext(thread, &mut shot.context.0) != 0;
        if known {
            let (rip, rsp) = (shot.context.0.Rip, shot.context.0.Rsp);
            if !title.iter().any(|t| t.0 <= rip && rip < t.1) {
                // The stack's ends: 8 and 16 bytes into the thread's block.
                let got = peek(block.wrapping_add(8), ends.as_mut_ptr().cast(), 16);
                let [top, bottom] = ends;
                let inside = got == 16 && bottom <= rsp && rsp < top;
                // (On a stack of its own making, a fiber's say: to the end of the page.)
                let end = if inside { top } else { (rsp | 0xfff).wrapping_add(1) };
                let bytes = (end.wrapping_sub(rsp) as usize).min(COPIED) & !7;
                shot.copied = peek(rsp, shot.stack.as_mut_ptr().cast(), bytes);
            }
        }
        ResumeThread(thread);
        known
    }
}

/// A shot as it is counted.
fn stack_of(shot: &Shot, modules: &mut Modules) -> Stack {
    let mut place = shot.place();
    let mut out = Stack { module: NOWHERE, called: NOWHERE, end: End::Lost, ..Stack::default() };
    let word = |a: u64| shot.word(a);
    let mut callers = 0;
    let mut outside = true;
    let mut below = NOWHERE;
    for frame in 0..FRAMES {
        // A return address may be the first byte of the next function: the call is before it.
        let at = if frame == 0 { place.rip } else { place.rip.wrapping_sub(1) };
        let index = modules.find(at);
        let Some(module) = index.and_then(|i| modules.all.get_mut(i)) else {
            // Code without a module, a small jump to a function of ours most likely: the caller is
            // on top of the stack. Further out, the walk is lost.
            if frame > 0 || !unwind::step(&mut place, None, 0, &word) {
                return out;
            }
            continue;
        };
        if matches!(module.kind, Kind::Title | Kind::Closed) {
            if frame == 0 {
                out.module = index.map_or(NOWHERE, |m| m as u16);
            }
            if module.kind == Kind::Title {
                out.end = End::Title;
            }
            return out;
        }
        let index = index.map_or(NOWHERE, |m| m as u16);
        let rva = (at - module.base) as u32;
        let function = module.function(rva);
        let start = function.map_or(rva, |f| f[0]);
        if frame == 0 {
            outside = module.kind != Kind::Ours;
            out.module = index;
            out.rva = match module.kind {
                Kind::Ours => rva,
                Kind::Named => start,
                _ => 0,
            };
        } else if module.kind == Kind::Ours {
            let innermost = callers == 0 && outside;
            if innermost {
                out.called = below;
            }
            if let Some(c) = out.callers.get_mut(callers) {
                *c = if innermost { rva } else { start };
            }
            callers += 1;
            if callers == CALLERS {
                out.end = End::Enough;
                return out;
            }
        }
        below = index;
        let Some([begin, end, information]) = function else {
            // A function that leaves the stack alone.
            if !unwind::step(&mut place, None, 0, &word) {
                return out;
            }
            continue;
        };
        if frame == 0 {
            let mut code = [0u8; 48];
            let range = module.base + u64::from(begin)..module.base + u64::from(end);
            let leaves = |by: i64| !range.contains(&at.wrapping_add_signed(by));
            if peek_into(at, &mut code) && unwind::epilogue(&mut place, &code, &word, &leaves) {
                continue;
            }
        }
        // How far into the function (its prologue may not be done).
        let offset = rva - begin + u32::from(frame > 0);
        let Some(steps) = module.unwind(information) else { return out };
        if !unwind::step(&mut place, Some(&steps), offset, &word) {
            return out;
        }
    }
    out
}

/// Samples this process's threads, but the caller's, for `length`.
fn collect(hz: f64, length: Duration, frames: &dyn Fn() -> u64) -> (Tally, Modules) {
    // SAFETY: this thread's own priority (the module's doc says why).
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let mut modules = Modules::new();
    let mut known: Vec<Known> = Vec::new();
    let mut shot = Shot::new();
    let mut tally = Tally { hz, ..Tally::default() };
    // SAFETY: this thread's own handle.
    let own = cpu(unsafe { GetCurrentThread() });
    look_for_threads(&mut known, &modules, true);
    let (began, first_frame) = (Instant::now(), frames());
    let mut looked = began;
    // A plain generator of numbers: looks at even times could keep step with the frame.
    let mut random = 0x9e37_79b9_7f4a_7c15u64;
    while began.elapsed() < length {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        // From three quarters to five quarters of the interval.
        std::thread::sleep(Duration::from_secs_f64((0.75 + (random >> 48) as f64 / 131_072.0) / hz));
        if looked.elapsed() >= Duration::from_secs(1) {
            modules.refresh();
            look_for_threads(&mut known, &modules, false);
            looked = Instant::now();
        }
        tally.rounds += 1;
        // Beginning with another thread each time: the last ones are seen a little later.
        let n = known.len().max(1);
        let turn = random as usize % n;
        for i in 0..known.len() {
            let index = (i + turn) % n;
            let k = &mut known[index];
            let before = cycles(k.handle);
            if before == k.last {
                continue;
            }
            k.last = cycles(k.handle);
            if k.last == before || !take(k.handle, k.block, &modules.title, &mut shot) {
                continue;
            }
            k.samples += 1;
            *tally.counts.entry((index as u16, stack_of(&shot, &mut modules))).or_default() += 1;
        }
    }
    tally.seconds = began.elapsed().as_secs_f64();
    tally.frames = frames().saturating_sub(first_frame);
    // SAFETY: this thread's own handle.
    tally.own_ms = cpu(unsafe { GetCurrentThread() }).saturating_sub(own) as f64 / 1e4;
    look_for_threads(&mut known, &modules, false);
    let used: Vec<u64> = known.iter().map(|k| cycles(k.handle).saturating_sub(k.first)).collect();
    let times: u64 = known.iter().map(|k| cpu(k.handle).saturating_sub(k.first_cpu)).sum();
    // Milliseconds a cycle, by all threads together: one thread's time moves in steps of 15.6 ms.
    let rate = times as f64 / 1e4 / used.iter().sum::<u64>().max(1) as f64;
    tally.threads = known
        .iter()
        .zip(&used)
        .map(|(k, cycles)| {
            let library =
                k.start.and_then(|m| modules.all.get(m)).filter(|m| !matches!(m.kind, Kind::Ours | Kind::Title));
            let group = match library {
                Some(m) if k.name.is_empty() => format!("unnamed, begun in {}", m.name),
                _ => crate::threadcpu::group_label(&k.name, k.id).to_owned(),
            };
            ThreadLine { id: k.id, name: k.name.clone(), group, ms: *cycles as f64 * rate, samples: k.samples }
        })
        .collect();
    tally.exe = std::env::current_exe().map(|e| e.display().to_string()).unwrap_or_default();
    let ours = modules.all.iter().find(|m| m.kind == Kind::Ours);
    tally.symbols = ours.and_then(|m| modules::symbol_id(m.base)).unwrap_or_default();
    (tally, modules)
}
