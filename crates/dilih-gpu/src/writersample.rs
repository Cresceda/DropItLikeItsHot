//! (Diagnostics, `DILIH_WRITER_SAMPLE=1`, off by default) Which of the title's functions write the
//! title memory our tracking watches, to pick engine functions to hook (`crate::writehooks`).
//!
//! One write fault in N (`DILIH_WRITER_SAMPLE_EVERY`, default 16) on title memory is recorded in
//! the fault handler: the address, whether the guards held its block or a lock-meter probe had
//! made it read-only (write-watched memory: `DILIH_LOCK_METER=1` arms the busiest written runs
//! for a frame each second), and the code, unwound 8 frames. Nothing is allocated or waited for
//! there. Every 10 s a thread of ours folds the records by writer: the first frame in the title's
//! image, named by the start of its function (from the image's unwind table; a leaf function has
//! none and is named by the instruction, marked `leaf`), with the code it was in when that lay
//! outside the image (the runtime's `memcpy`, say) and its callers' return addresses. Line
//! "writers of tracked memory": the top 30 since the start by faults, each with faults this 10 s,
//! distinct 64 KiB blocks, the kinds of fault (guard, probe, other), the memory under them (a
//! placed texture's copy, a buffer's copy, the region) and an example address. Title addresses are
//! given at the preferred base 0x140000000, as `DILIH_WRITE_HOOKS` takes them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const DEPTH: usize = 8;
const ROOM: usize = 1 << 14;
const PREFERRED: u64 = 0x1_4000_0000;
const BLOCK: usize = crate::watch::PAGE;

/// Kinds of fault.
const GUARD: usize = 0;
const PROBE: usize = 1;
const OTHER: usize = 2;

/// The sampling interval: 0 off.
fn every() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| {
        if !std::env::var("DILIH_WRITER_SAMPLE").is_ok_and(|v| v.trim() == "1") {
            return 0;
        }
        std::env::var("DILIH_WRITER_SAMPLE_EVERY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(16u64).clamp(1, 1 << 16)
    })
}

/// `DILIH_WRITER_SAMPLE=1`.
pub fn on() -> bool {
    every() != 0
}

#[derive(Clone, Copy)]
struct Rec {
    at: usize,
    kind: u8,
    frames: [u64; DEPTH],
}

static RECORDS: Mutex<Vec<Rec>> = Mutex::new(Vec::new());
/// Faults seen, samples dropped (the records full or busy).
static SEEN: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The CONTEXT at the 16-byte alignment the unwind functions need.
#[repr(C, align(16))]
struct Aligned16(windows_sys::Win32::System::Diagnostics::Debug::CONTEXT);

/// The code addresses of the faulting thread, the faulting instruction first, unwound from
/// `context` within this thread's stack; the rest of `frames` is left 0.
///
/// # Safety
/// `context` is this thread's own, as the system passes it to an exception handler.
pub(crate) unsafe fn unwind(context: *const windows_sys::Win32::System::Diagnostics::Debug::CONTEXT, frames: &mut [u64]) {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
    if frames.is_empty() {
        return;
    }
    // SAFETY: the context copied; the unwind reads only this thread's stack within its limits.
    unsafe {
        let mut c = Aligned16(*context);
        let (mut low, mut high) = (0usize, 0usize);
        GetCurrentThreadStackLimits(&mut low, &mut high);
        frames[0] = c.0.Rip;
        for f in frames.iter_mut().skip(1) {
            let rsp = c.0.Rsp as usize;
            if rsp < low || rsp + 8 > high {
                break;
            }
            let mut image = 0;
            let entry = RtlLookupFunctionEntry(c.0.Rip, &mut image, std::ptr::null_mut());
            if entry.is_null() {
                c.0.Rip = (rsp as *const u64).read();
                c.0.Rsp += 8;
            } else {
                let (mut data, mut frame) = (std::ptr::null_mut(), 0);
                RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, c.0.Rip, entry, &mut c.0, &mut data, &mut frame, std::ptr::null_mut());
            }
            if c.0.Rip == 0 {
                break;
            }
            *f = c.0.Rip;
        }
    }
}

/// The fault handler: a write fault at `at` (`probe`: on a page a lock-meter probe armed).
/// Never waits, never allocates.
pub(crate) fn fault(at: usize, context: *const windows_sys::Win32::System::Diagnostics::Debug::CONTEXT, probe: bool) {
    let n = every();
    if n == 0 || !SEEN.fetch_add(1, Relaxed).is_multiple_of(n) {
        return;
    }
    let kind = if probe {
        PROBE
    } else if crate::watch::guarded_block(at / BLOCK) {
        GUARD
    } else {
        OTHER
    } as u8;
    let mut frames = [0u64; DEPTH];
    // SAFETY: the handler's own context.
    unsafe { unwind(context, &mut frames) };
    match RECORDS.try_lock() {
        Ok(mut r) if r.len() < r.capacity() => r.push(Rec { at, kind, frames }),
        _ => {
            DROPPED.fetch_add(1, Relaxed);
        }
    }
}

/// Starts the 10 s lines (the sampler's, `DILIH_WRITE_HOOKS`'s), once; before any title code runs.
pub fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !(on() || crate::writehooks::on()) || STARTED.swap(true, Relaxed) {
        return;
    }
    if on() {
        RECORDS.lock().unwrap_or_else(|e| e.into_inner()).reserve(ROOM);
        // The handler that takes the faults.
        crate::watch::install();
        tracing::info!(every = every(), "DILIH_WRITER_SAMPLE: one write fault on title memory in N recorded, its writers said every 10 s");
    }
    let _ = std::thread::Builder::new().name("dilih-writers".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(10));
            if on() {
                let _ = std::panic::catch_unwind(line);
            }
            let _ = std::panic::catch_unwind(crate::writehooks::line);
        }
    });
}

/// A writer's tally.
#[derive(Default)]
struct Writer {
    faults: u64,
    window: u64,
    leaf: bool,
    blocks: std::collections::HashSet<usize>,
    kinds: [u64; 3],
    /// Placed texture copy, buffer copy, neither.
    memory: [u64; 3],
    regions: HashMap<&'static str, u64>,
    /// Code outside the image the fault was in (function start), and callers (return addresses).
    via: HashMap<u64, u64>,
    callers: HashMap<u64, u64>,
    example: usize,
}

/// What a record says of its writer: the writer's key (function start or instruction, at the
/// preferred base; 0 no frame in the image), whether it is a leaf, the code outside the image it
/// was in (function start, absolute; 0 none), its caller's return address (preferred; 0 none).
fn writer_of(frames: &[u64], image: (u64, u64), start_of: &dyn Fn(u64) -> Option<u64>) -> (u64, bool, u64, u64) {
    let inside = |f: u64| f >= image.0 && f < image.1;
    let Some(k) = frames.iter().take_while(|&&f| f != 0).position(|&f| inside(f)) else {
        return (0, false, 0, 0);
    };
    // A return address is looked up a byte back: the call may be its function's last instruction.
    let look = |i: usize| if i == 0 { frames[0] } else { frames[i] - 1 };
    let (key, leaf) = match start_of(look(k)) {
        Some(s) => (s, false),
        None => (frames[k], true),
    };
    let via = if k == 0 { 0 } else { start_of(look(0)).unwrap_or(frames[0]) };
    let caller = frames.get(k + 1).copied().filter(|&f| inside(f)).unwrap_or(0);
    let pref = |a: u64| if a == 0 { 0 } else { a - image.0 + PREFERRED };
    (pref(key), leaf, via, pref(caller))
}

/// The start of the function holding `pc`, from the unwind tables (None: a leaf, or no table).
fn function_start(pc: u64) -> Option<u64> {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
    let mut base = 0;
    // SAFETY: a plain lookup in the process's registered tables.
    let entry = unsafe { RtlLookupFunctionEntry(pc, &mut base, std::ptr::null_mut()) };
    // SAFETY: the system's entry, while the image stays mapped.
    (!entry.is_null()).then(|| base + u64::from(unsafe { (*entry).BeginAddress }))
}

fn book() -> std::sync::MutexGuard<'static, HashMap<u64, Writer>> {
    static B: OnceLock<Mutex<HashMap<u64, Writer>>> = OnceLock::new();
    B.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// What memory a block holds a copy of: placed texture (0), buffer (1), neither (2).
fn memory_of(at: usize) -> usize {
    #[cfg(windows)]
    if crate::resource::texture_copy_over(at as u64) {
        return 0;
    }
    if crate::shadow::copy_over(at as u64) { 1 } else { 2 }
}

fn top<K: Copy, const N: usize>(m: &HashMap<K, u64>) -> Vec<(K, u64)> {
    let mut v: Vec<(K, u64)> = m.iter().map(|(&k, &n)| (k, n)).collect();
    v.sort_unstable_by_key(|x| std::cmp::Reverse(x.1));
    v.truncate(N);
    v
}

/// Every 10 s: the records folded in, the top 30 said.
fn line() {
    let records = {
        let mut r = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh = Vec::with_capacity(ROOM);
        std::mem::swap(&mut *r, &mut fresh);
        fresh
    };
    let (lo, hi) = crate::loadmeter::title_range();
    let image = (lo as u64, hi as u64);
    let n = every();
    let mut book = book();
    for w in book.values_mut() {
        w.window = 0;
    }
    let mut memory: HashMap<usize, (usize, &'static str)> = HashMap::new();
    for r in &records {
        let (key, leaf, via, caller) = writer_of(&r.frames, image, &function_start);
        let block = r.at / BLOCK;
        let &mut (mem, region) = memory.entry(block).or_insert_with(|| (memory_of(r.at), crate::lockmeter::region_of(r.at as u64).1));
        let w = book.entry(key).or_default();
        w.faults += n;
        w.window += n;
        w.leaf = leaf;
        if w.blocks.len() < 1 << 16 {
            w.blocks.insert(block);
        }
        w.kinds[usize::from(r.kind)] += n;
        w.memory[mem] += n;
        *w.regions.entry(region).or_default() += n;
        if via != 0 {
            *w.via.entry(via).or_default() += n;
        }
        if caller != 0 && (w.callers.len() < 256 || w.callers.contains_key(&caller)) {
            *w.callers.entry(caller).or_default() += n;
        }
        if w.example == 0 {
            w.example = r.at;
        }
    }
    let mut order: Vec<(&u64, &Writer)> = book.iter().collect();
    order.sort_unstable_by_key(|(_, w)| std::cmp::Reverse(w.faults));
    let all: u64 = book.values().map(|w| w.faults).sum();
    let list: Vec<String> = order
        .iter()
        .take(30)
        .enumerate()
        .map(|(i, &(&key, w))| {
            let name = if key == 0 { "no frame in the title's image".to_string() } else { format!("{}title {key:#x}", if w.leaf { "leaf " } else { "" }) };
            let via: Vec<String> = top::<u64, 2>(&w.via).iter().map(|&(a, k)| format!("{} x{k}", crate::lockmeter::writer_name(a))).collect();
            let callers: Vec<String> = top::<u64, 3>(&w.callers).iter().map(|&(a, k)| format!("{a:#x} x{k}")).collect();
            let regions: Vec<String> = top::<&str, 3>(&w.regions).iter().map(|&(r, k)| format!("{r} {k}")).collect();
            let described = crate::pagekinds::describe(w.example);
            format!(
                "#{} {name}: faults ~{} ({:.1}%), this 10 s ~{}, blocks {} ({} MiB); guard {} / probe {} / other {}; placed texture {} / buffer {} / neither {}; {}{}; called from {}; e.g. {:#x}{}",
                i + 1,
                w.faults,
                w.faults as f64 * 100.0 / all.max(1) as f64,
                w.window,
                w.blocks.len(),
                w.blocks.len() / 16,
                w.kinds[GUARD],
                w.kinds[PROBE],
                w.kinds[OTHER],
                w.memory[0],
                w.memory[1],
                w.memory[2],
                regions.join(", "),
                if via.is_empty() { String::new() } else { format!("; in {}", via.join(", ")) },
                if callers.is_empty() { "-".to_string() } else { callers.join(", ") },
                w.example,
                if described.is_empty() { String::new() } else { format!(" ({described})") },
            )
        })
        .collect();
    tracing::info!(
        "writers of tracked memory (DILIH_WRITER_SAMPLE=1, 1 fault in {n}; counts are estimates, samples x {n}): {} records this 10 s, {} faults seen in all, {} samples dropped; {} writers. {}",
        records.len(),
        SEEN.load(Relaxed),
        DROPPED.load(Relaxed),
        book.len(),
        list.join(" | ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The writer is the first frame in the image, by its function's start; the code outside the
    /// image it was in and the caller come with it; a leaf is named by its instruction.
    #[test]
    fn a_writer_is_the_first_function_in_the_image() {
        let image = (0x7ff0_0000_0000u64, 0x7ff0_1000_0000u64);
        let starts = |pc: u64| -> Option<u64> {
            match pc {
                0x7ff0_0000_1234 => Some(0x7ff0_0000_1200),
                // The return address a byte back.
                0x7ff0_0000_5677 => Some(0x7ff0_0000_5600),
                0x1_8000_0040 => Some(0x1_8000_0000),
                _ => None,
            }
        };
        // Faulted in the image.
        let w = writer_of(&[0x7ff0_0000_1234, 0x7ff0_0000_9999, 0], image, &starts);
        assert_eq!(w, (PREFERRED + 0x1200, false, 0, PREFERRED + 0x9999));
        // Faulted in a runtime's memcpy, called from the image.
        let w = writer_of(&[0x1_8000_0040, 0x7ff0_0000_5678, 0x7ff0_0000_0100], image, &starts);
        assert_eq!(w, (PREFERRED + 0x5600, false, 0x1_8000_0000, PREFERRED + 0x100));
        // A leaf in the image: no table entry.
        let w = writer_of(&[0x7ff0_0000_4444, 0], image, &starts);
        assert_eq!(w, (PREFERRED + 0x4444, true, 0, 0));
        // Nothing in the image.
        assert_eq!(writer_of(&[0x1_8000_0040, 0], image, &starts), (0, false, 0, 0));
    }
}
