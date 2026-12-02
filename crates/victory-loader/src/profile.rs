//! Where the process's time goes: `VICTORY_PROFILE=<from>,<to>,<ms>,<file>`
//! samples the stacks of the busiest threads every `<ms>` milliseconds
//! between two times (seconds, as `VICTORY_STACKS`), and writes them counted
//! to `<file>` at the end (several of them, one after another, with `;`
//! between). A thread that waits is sampled like one that
//! runs: its top frame says which (`ntdll`'s system calls).
//!
//! The file: `thread <id> <start> <cpu ms> <samples> <name>`, then
//! `stack <thread> <phase> <count> <frame>;<frame>;...` (innermost first, as
//! `module+rva`), where the phase is what the caller's function says of the
//! frame at that moment.

use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetThreadTimes, OpenThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::locate;
use crate::stacks::{frames_and_registers_of, name_of, other_threads, start_of};

/// The threads sampled: those that ran most since they were last chosen.
const BUSIEST: usize = 28;
/// How often they are chosen anew.
const CHOOSE: Duration = Duration::from_secs(1);

/// What `VICTORY_PROFILE` says: from, to, every, the file.
fn asked(list: &str) -> Option<(Duration, Duration, Duration, String)> {
    let mut parts = list.splitn(4, ',');
    let mut seconds = || parts.next()?.trim().parse::<f64>().ok();
    let (from, to, ms) = (seconds()?, seconds()?, seconds()?);
    let of = |s: f64| Duration::try_from_secs_f64(s).ok();
    let file = parts.next()?.trim().to_string();
    Some((of(from)?, of(to)?, of(ms / 1000.0)?, file)).filter(|(a, b, ms, f)| a < b && !ms.is_zero() && !f.is_empty())
}

struct Thread {
    handle: HANDLE,
    start: String,
    name: String,
    /// Its processor time, 100 ns: at first, when last chosen, now.
    first: u64,
    last: u64,
    now: u64,
    samples: u64,
}

fn cpu(thread: HANDLE) -> u64 {
    // SAFETY: zeroed is a valid FILETIME, and the calls write them.
    let mut t: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    let [a, b, c, d] = &mut t;
    // SAFETY: an open thread; the pointers are to the structures above.
    unsafe { GetThreadTimes(thread, a, b, c, d) };
    let of = |f: &FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    of(&t[2]) + of(&t[3])
}

/// Reads `VICTORY_PROFILE` and, if set, starts the thread that samples.
/// `phase` is asked at each round.
pub fn profile_on_schedule(phase: fn() -> u32) {
    let Ok(list) = std::env::var("VICTORY_PROFILE") else {
        return;
    };
    let start = Instant::now();
    let all: Vec<_> = list.split(';').filter_map(asked).collect();
    std::thread::spawn(move || {
        for one in all {
            profile(one, start, phase);
        }
    });
}

fn profile((from, to, every, file): (Duration, Duration, Duration, String), start: Instant, phase: fn() -> u32) {
    std::thread::sleep(from.saturating_sub(start.elapsed()));
    eprintln!("VIctory: the profile begins");
    let mut threads: HashMap<u32, Thread> = HashMap::new();
    let mut chosen: Vec<u32> = Vec::new();
    let mut counts: HashMap<(u32, u32, Vec<u64>), u64> = HashMap::new();
    let mut phases: HashMap<u32, u64> = HashMap::new();
    let mut choose_at = Instant::now();
    let mut rounds = 0u64;
    let range = registers_range();
    let mut inside: HashMap<u64, bool> = HashMap::new();
    let mut registers: HashMap<(u8, u64, u64), u64> = HashMap::new();
    while start.elapsed() < to {
        let round = Instant::now();
        if round >= choose_at {
            choose_at = round + CHOOSE;
            choose(&mut threads, &mut chosen);
        }
        let phase = phase();
        *phases.entry(phase).or_default() += 1;
        for id in &chosen {
            if let Some(t) = threads.get_mut(id) {
                let mut regs = range.as_ref().map(|_| [0u64; 17]);
                let (frames, _) = frames_and_registers_of(t.handle, &mut regs);
                t.samples += 1;
                if let (Some(range), Some(regs), Some(&top)) = (&range, regs, frames.first()) {
                    let hit = *inside.entry(top).or_insert_with(|| in_range(&locate(top as usize), range));
                    if hit {
                        for (i, &v) in regs.iter().enumerate() {
                            *registers.entry((i as u8, v, read_u64(v))).or_default() += 1;
                        }
                    }
                }
                if !frames.is_empty() {
                    *counts.entry((*id, phase, frames)).or_default() += 1;
                }
            }
        }
        rounds += 1;
        std::thread::sleep(every.saturating_sub(round.elapsed()));
    }
    choose(&mut threads, &mut chosen);
    if range.is_some()
        && let Err(e) = write_registers(&format!("{file}.registers.txt"), &registers)
    {
        eprintln!("VIctory: the profile's registers were not written: {e}");
    }
    if let Err(e) = write(&file, &threads, &counts, &phases, rounds) {
        eprintln!("VIctory: the profile was not written: {e}");
    } else {
        eprintln!("VIctory: the profile is in {file}");
    }
}

/// `VICTORY_PROFILE_REGS=<module name part>+<from hex>-<to hex>` (diagnostics):
/// for samples whose innermost frame lies in that range of the module, the
/// general registers are counted by value, each with the 8 bytes it points
/// at (0 when it points at nothing readable), into `<file>.registers.txt`:
/// what a loop there reads or waits on, without reading its code.
fn registers_range() -> Option<(String, u64, u64)> {
    parse_range(&std::env::var("VICTORY_PROFILE_REGS").ok()?)
}

fn parse_range(s: &str) -> Option<(String, u64, u64)> {
    let (module, span) = s.rsplit_once('+')?;
    let (from, to) = span.split_once('-')?;
    let hex = |h: &str| u64::from_str_radix(h.trim().trim_start_matches("0x"), 16).ok();
    Some((module.to_ascii_lowercase(), hex(from)?, hex(to)?)).filter(|(m, a, b)| !m.is_empty() && a < b)
}

/// Whether a located frame (`module+0xoffset`) lies in the range.
fn in_range(located: &str, (module, from, to): &(String, u64, u64)) -> bool {
    let Some((m, off)) = located.rsplit_once('+') else {
        return false;
    };
    let Ok(off) = u64::from_str_radix(off.trim_start_matches("0x"), 16) else {
        return false;
    };
    m.to_ascii_lowercase().contains(module.as_str()) && (*from..*to).contains(&off)
}

/// The 8 bytes at `address` of this process, or 0 where nothing is readable.
fn read_u64(address: u64) -> u64 {
    if address < 0x10000 || !address.is_multiple_of(8) {
        return 0;
    }
    let mut value = 0u64;
    let mut read = 0usize;
    // SAFETY: a read of this process's own memory by the system, which
    // fails (rather than faults) where nothing is mapped.
    let ok = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            address as *const core::ffi::c_void,
            (&raw mut value).cast(),
            8,
            &mut read,
        )
    };
    if ok != 0 && read == 8 { value } else { 0 }
}

fn write_registers(file: &str, registers: &HashMap<(u8, u64, u64), u64>) -> std::io::Result<()> {
    const NAMES: [&str; 17] =
        ["rip", "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
    let mut all: Vec<_> = registers.iter().collect();
    all.sort_unstable_by(|a, b| b.1.cmp(a.1));
    let mut out = std::io::BufWriter::new(std::fs::File::create(file)?);
    for ((r, v, at), n) in all.into_iter().take(400) {
        writeln!(out, "{n} {} {v:#x} {at:#x}", NAMES[usize::from(*r)])?;
    }
    out.flush()
}

/// Opens the threads that are new, and chooses the ones to sample.
fn choose(threads: &mut HashMap<u32, Thread>, chosen: &mut Vec<u32>) {
    for id in other_threads() {
        threads.entry(id).or_insert_with(|| {
            // SAFETY: opens a thread of our own process; kept open for the
            // profile's life, so the id stays its own.
            let handle =
                unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) };
            let first = if handle.is_null() { 0 } else { cpu(handle) };
            Thread {
                handle,
                start: if handle.is_null() { String::new() } else { locate(start_of(handle)) },
                name: if handle.is_null() { String::new() } else { name_of(handle) },
                first,
                last: first,
                now: first,
                samples: 0,
            }
        });
    }
    let mut ran: Vec<(u64, u32)> = Vec::new();
    for (&id, t) in threads.iter_mut().filter(|(_, t)| !t.handle.is_null()) {
        t.now = cpu(t.handle);
        ran.push((t.now - t.last, id));
        t.last = t.now;
    }
    ran.sort_unstable_by(|a, b| b.cmp(a));
    *chosen = ran.into_iter().take(BUSIEST).map(|(_, id)| id).collect();
}

fn write(
    file: &str,
    threads: &HashMap<u32, Thread>,
    counts: &HashMap<(u32, u32, Vec<u64>), u64>,
    phases: &HashMap<u32, u64>,
    rounds: u64,
) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(file)?);
    writeln!(out, "rounds {rounds}")?;
    for (phase, n) in phases {
        writeln!(out, "phase {phase} {n}")?;
    }
    let mut names: HashMap<u64, String> = HashMap::new();
    for (id, t) in threads {
        writeln!(out, "thread {id} {} {} {} {}", t.start, (t.now - t.first) / 10_000, t.samples, t.name)?;
        if !t.handle.is_null() {
            // SAFETY: opened by `choose`.
            unsafe { CloseHandle(t.handle) };
        }
    }
    for ((id, phase, frames), n) in counts {
        write!(out, "stack {id} {phase} {n} ")?;
        for f in frames {
            let name = names.entry(*f).or_insert_with(|| locate(*f as usize));
            write!(out, "{name};")?;
        }
        writeln!(out)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registers_range_is_a_module_part_and_two_offsets() {
        let r = parse_range("victory-image+0x4fb0bc0-0x4fb0c40").unwrap();
        assert_eq!(r, ("victory-image".to_string(), 0x4fb0bc0, 0x4fb0c40));
        assert!(in_range("victory-image-b99f.dll+0x4fb0c03", &r));
        assert!(!in_range("victory-image-b99f.dll+0x4fb0c40", &r));
        assert!(!in_range("victory.exe+0x4fb0c03", &r));
        assert_eq!(parse_range("victory-image+0x10-0x10"), None);
        assert_eq!(parse_range("+0x10-0x20"), None);
        assert_eq!(parse_range("x+zz-0x20"), None);
    }

    #[test]
    fn what_is_asked_is_read_whole_or_not_at_all() {
        assert_eq!(
            asked("150, 160.5,5,D:\\a b,c.txt"),
            Some((
                Duration::from_secs(150),
                Duration::from_millis(160_500),
                Duration::from_millis(5),
                "D:\\a b,c.txt".to_string()
            ))
        );
        assert_eq!(asked("150,160,5"), None);
        assert_eq!(asked("160,150,5,x"), None);
        assert_eq!(asked("a,160,5,x"), None);
        assert_eq!(asked("-1,160,5,x"), None);
        assert_eq!(asked("1,160,0,x"), None);
    }
}
