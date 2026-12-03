//! Instructions the console's CPU (Zen 2) has and an Intel PC's lacks, emulated: the title's
//! code raises STATUS_ILLEGAL_INSTRUCTION on them (the title zeroes memory with a `clzero` loop at
//! its first frames), and the vectored handler steps over them here: `console_insn_decode.rs`
//! names the faulting instruction, [`emulate`] carries it out and steps over it, and the
//! busiest ones are replaced in the title's code by instructions this CPU has.

#[path = "console_insn_decode.rs"]
mod decode;
#[cfg(test)]
#[path = "console_insn_tests.rs"]
mod recorded;

use decode::{Field, Gpr, Op};
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, M128A};

const CONTINUE_EXECUTION: i32 = -1;

/// Whether what Windows said about memory is remembered per thread (the regions it found
/// writable, the code bytes it found readable) and not asked again at every emulated
/// instruction. A query walks the pages of the region it answers for: asked from outside, it
/// took 2-9 ms in the title's heaps of 0.6-2.2 GB and 89 ms in its 6.2 GB page pool (run 30),
/// and the title zeroes blocks of them with `clzero` loops all through a frame: six of its
/// threads spent 25-78 % of their time inside that query (runs 29 and 30), about 27 s of
/// processor time in Windows per 9 s frame. On by default; `DILIH_CLZERO_ASK=1` asks every
/// time, as before.
fn remembers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_CLZERO_ASK").is_none_or(|v| v != "1"))
}

/// Answers a remembered region gives before Windows is asked about it again: one freed or
/// protected meanwhile is forgotten then.
const ANSWERS: u32 = 4096;

thread_local! {
    /// The regions Windows last said are committed and writable (start, end), newest first,
    /// and the answers they gave since they were emptied.
    static WRITABLE: Cell<([(usize, usize); 4], u32)> = const { Cell::new(([(0, 0); 4], 0)) };
    /// Faulting addresses and the code bytes found readable there, newest first.
    static CODE: Cell<[(usize, usize); 8]> = const { Cell::new([(0, 0); 8]) };
}

/// Instructions emulated, the times Windows was asked about memory for them, and the bytes
/// `clzero` loops zeroed, since the start.
static EMULATED: AtomicU64 = AtomicU64::new(0);
static ASKED: AtomicU64 = AtomicU64::new(0);
static ZEROED: AtomicU64 = AtomicU64::new(0);

/// Whether `monitorx` and `mwaitx` are replaced in the title's code the first time they fault
/// (`monitorx` by a 3-byte no-op, `mwaitx` by `pause` and a no-op), so that they never fault
/// again. Emulated, each pass of such a wait loop is two trips into Windows and back, through
/// every vectored handler, and no lighter a wait for it: the emulation does no more than
/// `pause` either, and the loop looks at its value again after it. On by default;
/// `DILIH_PATCH_WAITS=0` emulates each time, as before.
fn patches_waits() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_PATCH_WAITS").is_none_or(|v| v != "0"))
}

/// What replaces the 3 bytes of a wait instruction.
fn wait_patch(what: Op) -> Option<[u8; 3]> {
    match what {
        Op::MonitorX => Some([0x0f, 0x1f, 0x00]),
        Op::MWaitX => Some([0xf3, 0x90, 0x90]),
        _ => None,
    }
}

/// Whether a `clzero` loop ([`Op::ZeroLoop`]) is replaced the first time it faults
/// by a jump to the same loop with plain stores ([`clzero_stub`]). Run cpu-5 (the dorm): 25,000
/// exceptions a second, 2,100 a frame, at five such loops of one function of the title, for
/// some kilobytes each; ten times what the wait instructions raised. On by default;
/// `DILIH_PATCH_CLZERO=0` emulates each time, as before.
fn patches_clzero() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_PATCH_CLZERO").is_none_or(|v| v != "0"))
}

/// `jmp rel32` at `at` to `to`, if it reaches.
pub(crate) fn jump(at: usize, to: usize) -> Option<[u8; 5]> {
    let rel = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let [a, b, c, d] = rel.to_le_bytes();
    Some([0xe9, a, b, c, d])
}

/// The `clzero` loop of 12 bytes at `at` with plain stores, as code at `stub`: every register
/// and the flags come out as the loop leaves them. `cmp` is its `cmp rax, reg` (3 bytes, the
/// register not `rax`), `None` for another form. (The scratch register is saved on the stack
/// and back before the compare, whose register it may be.)
fn clzero_stub(at: usize, stub: usize, cmp: [u8; 3]) -> Option<Vec<u8>> {
    if !matches!(cmp[0], 0x48 | 0x4c) || cmp[1] != 0x39 || cmp[2] & 0xc7 != 0xc0 || (cmp[0] == 0x48 && cmp[2] == 0xc0) {
        return None;
    }
    let mut code = vec![
        0x51, // push rcx
        0x48, 0x89, 0xc1, // mov rcx, rax
        0x48, 0x83, 0xe1, 0xc0, // and rcx, -64
    ];
    for k in 0..8 {
        code.extend([0x48, 0xc7, 0x41, k * 8, 0, 0, 0, 0]); // mov qword [rcx + 8k], 0
    }
    code.push(0x59); // pop rcx
    code.extend([0x48, 0x83, 0xc0, 0x40]); // add rax, 0x40
    code.extend(cmp);
    let back = -(code.len() as i64 + 2);
    code.extend([0x72, i8::try_from(back).ok()? as u8]); // jb the start
    let end = stub + code.len();
    code.extend(jump(end, at + 12)?);
    Some(code)
}

/// Room for [`clzero_stub`]s near the title's code: where it is and the bytes used.
static STUBS: std::sync::Mutex<Option<(usize, usize)>> = std::sync::Mutex::new(None);
pub(crate) const STUBS_LEN: usize = 64 << 10;

/// Memory for code within reach of a `jmp rel32` at `at`.
pub(crate) fn near(at: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
    let at = at & !0xffff;
    (0x10_0000..0x7000_0000).step_by(0x10_0000).flat_map(|d| [at.checked_sub(d), at.checked_add(d)]).flatten().find_map(|place| {
        // SAFETY: reserves free memory at that address or fails.
        let got = unsafe { VirtualAlloc(place as *const _, STUBS_LEN, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        (got != 0).then_some(got)
    })
}

/// Replaces the `clzero` loop at `at`, whose 12 bytes are `code`: whether it did.
///
/// No thread is ever inside the loop's other instructions (the emulation does the whole loop
/// in one), so the five bytes of the jump may take the place of two of them.
///
/// # Safety
/// `at` is in the title's code, which stays mapped.
unsafe fn patch_clzero(at: usize, code: &[u8]) -> bool {
    let &[a, b, c, d, e, _, _, x, y, z, 0x72, 0xf4] = code else {
        return false;
    };
    let mut stubs = STUBS.lock().unwrap_or_else(|e| e.into_inner());
    if stubs.is_none() {
        *stubs = near(at).map(|place| (place, 0));
    }
    let Some((place, used)) = stubs.as_mut() else {
        return false;
    };
    let stub = *place + *used;
    let (Some(body), Some(jump)) = (clzero_stub(at, stub, [x, y, z]), jump(at, stub)) else {
        return false;
    };
    if *used + body.len() > STUBS_LEN || (at & 15) + 5 > 16 {
        return false;
    }
    // SAFETY: inside the memory made for it, which nothing runs yet; then the title's code.
    unsafe {
        std::ptr::copy_nonoverlapping(body.as_ptr(), stub as *mut u8, body.len());
        *used += body.len().next_multiple_of(16);
        patch(at, [a, b, c, d, e], jump)
    }
}

/// The aligned 16 bytes `word` around address `at` with the bytes at `at` replaced; `None`
/// where they do not all lie in those 16. (16 and not 8: the title's busiest one lies over the
/// end of its 8 and took 28,000 exceptions a second, run cpu-6.)
fn with_patch(word: u128, at: usize, patch: &[u8]) -> Option<u128> {
    let offset = at & 15;
    if offset + patch.len() > 16 {
        return None;
    }
    let mut bytes = word.to_le_bytes();
    bytes[offset..offset + patch.len()].copy_from_slice(patch);
    Some(u128::from_le_bytes(bytes))
}

/// One thread at a time changes code: a second one would take the first one's loosened
/// protection for the page's own.
static PATCHING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Replaces the bytes at `at`, which are `was`, by `patch`, in one store that other threads
/// see whole: whether they are replaced now (not where they cross 16 aligned bytes, or the page
/// cannot be written).
///
/// # Safety
/// `at` is in code that stays mapped, and `patch` does for it what `was` does.
unsafe fn patch<const N: usize>(at: usize, was: [u8; N], patch: [u8; N]) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if (at & 15) + N > 16 || !std::is_x86_feature_detected!("cmpxchg16b") {
        return false;
    }
    let _one = PATCHING.lock().unwrap_or_else(|e| e.into_inner());
    let word = (at & !15) as *mut u128;
    let here = (at & 15)..(at & 15) + N;
    let mut old = 0u32;
    // SAFETY: the aligned 16 bytes around the instruction lie in one page of mapped code, made
    // writable for the store and put back; the processor has the instruction (asked above).
    unsafe {
        if VirtualProtect(word.cast(), 16, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        // What is there (zeros are replaced by zeros).
        let mut now = std::arch::x86_64::cmpxchg16b(word, 0, 0, SeqCst, SeqCst);
        let done = loop {
            let bytes = &now.to_le_bytes()[here.clone()];
            if bytes == patch {
                // (Another thread's fault at the same place: done already.)
                break true;
            }
            let Some(new) = (bytes == was).then(|| with_patch(now, at, &patch)).flatten() else {
                break false;
            };
            let there = std::arch::x86_64::cmpxchg16b(word, now, new, SeqCst, SeqCst);
            if there == now {
                break true;
            }
            now = there;
        };
        VirtualProtect(word.cast(), 16, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), word.cast(), 16);
        done
    }
}

/// Diagnostics: how often each place in the title's code raises one of these exceptions, the
/// busiest logged every five seconds.
#[cfg(feature = "diagnostics")]
mod sites {
    use super::{AtomicU64, Relaxed};
    use std::sync::atomic::AtomicUsize;

    /// Address, what is there (an index into [`NAMES`]), exceptions since the last line.
    static SITES: [(AtomicUsize, AtomicUsize, AtomicU64); 512] =
        [const { (AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0)) }; 512];
    const NAMES: [&str; 8] = ["other", "clwb", "monitorx", "mwaitx", "clzero", "clzero loop", "rdpru", "extrq/insertq"];
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    static PATCHED: AtomicU64 = AtomicU64::new(0);

    pub(super) fn patched() {
        PATCHED.fetch_add(1, Relaxed);
    }

    pub(super) fn count(at: usize, what: super::Op) {
        use super::Op;
        let kind = match what {
            Op::WriteBack => 1,
            Op::MonitorX => 2,
            Op::MWaitX => 3,
            Op::ZeroLine { .. } => 4,
            Op::ZeroLoop { .. } => 5,
            Op::ReadPerfCounter => 6,
            Op::Extract { .. } | Op::Insert { .. } => 7,
            Op::ReadProcessorId(_) | Op::Trap => 0,
        };
        let mut i = (at ^ at >> 9) % SITES.len();
        for _ in 0..8 {
            let s = &SITES[i];
            let there = s.0.compare_exchange(0, at, Relaxed, Relaxed).unwrap_or_else(|there| there);
            if there == 0 || there == at {
                s.1.store(kind, Relaxed);
                s.2.fetch_add(1, Relaxed);
                break;
            }
            i = (i + 1) % SITES.len();
        }
        // Now and then: is a line due? Never waited for.
        if let Ok(mut last) = LAST.try_lock() {
            let since = *last.get_or_insert_with(std::time::Instant::now);
            if since.elapsed().as_secs() >= 5 {
                let s = since.elapsed().as_secs_f64();
                *last = Some(std::time::Instant::now());
                drop(last);
                line(s);
            }
        }
    }

    fn line(seconds: f64) {
        let mut all: Vec<(u64, usize, usize)> =
            SITES.iter().map(|s| (s.2.swap(0, Relaxed), s.0.load(Relaxed), s.1.load(Relaxed))).filter(|s| s.0 > 0).collect();
        all.sort_unstable_by_key(|s| std::cmp::Reverse(s.0));
        let mut kinds = [0u64; NAMES.len()];
        for s in &all {
            kinds[s.2] += s.0;
        }
        let kinds: Vec<String> = NAMES
            .iter()
            .zip(kinds)
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("{name} {:.0}", n as f64 / seconds))
            .collect();
        let top: Vec<String> =
            all.iter().take(8).map(|s| format!("{:#x} {} {:.0}", s.1, NAMES[s.2], s.0 as f64 / seconds)).collect();
        tracing::info!(
            "console CPU instructions that fault, a second: {}; places replaced so far: {}; the busiest places: {}",
            kinds.join(", "),
            PATCHED.load(Relaxed),
            top.join(", ")
        );
    }
}

/// What Windows says about the memory at `va`; None when it says nothing.
fn query(va: usize) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data, filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    ASKED.fetch_add(1, Relaxed);
    // SAFETY: an out pointer of the right size.
    let answered = unsafe { VirtualQuery(va as *const _, &mut m, size_of_val(&m)) } != 0;
    answered.then_some(m)
}

/// How many bytes from `va` on can be read before its region ends; None when `va` itself
/// cannot be.
fn readable_room(va: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS};
    let m = query(va)?;
    let open = m.State == MEM_COMMIT && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0;
    let end = m.BaseAddress as usize + m.RegionSize;
    (open && end > va).then(|| end - va)
}

/// Whether all `bytes` from `va` are committed and writable.
fn writable(va: usize, bytes: usize) -> bool {
    writable_to(va, va + bytes) == Some(va + bytes)
}

/// Where the committed, writable memory around `va` ends, at most at `end`; None when `va` is
/// not in such memory.
///
/// A region found is remembered ([`remembers`]) and answers for itself, whatever became of it
/// meanwhile, until [`ANSWERS`] answers have been given: a write into one freed or protected
/// since then faults inside the handler, which the guard on view memory opens like any other
/// write (and which ends the process otherwise, as an unchecked emulation would).
fn writable_to(va: usize, end: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_EXECUTE_READWRITE, PAGE_READWRITE};
    if let Some(to) = remembered_writable(va) {
        return Some(to.min(end));
    }
    let m = query(va)?;
    if m.State != MEM_COMMIT || m.Protect & (PAGE_READWRITE | PAGE_EXECUTE_READWRITE) == 0 {
        return None;
    }
    let (from, to) = (m.BaseAddress as usize, m.BaseAddress as usize + m.RegionSize);
    if remembers() {
        WRITABLE.with(|w| {
            let (mut regions, answers) = w.get();
            regions.rotate_right(1);
            regions[0] = (from, to);
            w.set((regions, answers));
        });
    }
    Some(to.min(end))
}

/// The end of a remembered writable region `va` lies in. Every [`ANSWERS`] answers, all of
/// them are forgotten (the one answer given then still counts).
fn remembered_writable(va: usize) -> Option<usize> {
    if !remembers() {
        return None;
    }
    WRITABLE.with(|w| {
        let (regions, answers) = w.get();
        let &(_, to) = regions.iter().find(|&&(from, to)| (from..to).contains(&va))?;
        w.set(if answers >= ANSWERS { ([(0, 0); 4], 0) } else { (regions, answers + 1) });
        Some(to)
    })
}

/// The bytes at `rip` that can be read: at most 16 (an instruction has at most 15), none past
/// the end of its region. None when not even the first can be.
///
/// The same few instructions fault again and again: what Windows said about each is
/// remembered ([`remembers`]).
///
/// # Safety
/// `rip` is where an instruction of the title's code just faulted; that code stays mapped.
unsafe fn code_at(rip: usize) -> Option<&'static [u8]> {
    let recent = if remembers() { CODE.with(Cell::get) } else { [(0, 0); 8] };
    let n = match recent.iter().find(|&&(at, n)| at == rip && n > 0) {
        Some(&(_, n)) => n,
        None => {
            let n = readable_room(rip)?.min(16);
            if remembers() {
                let mut recent = recent;
                recent.rotate_right(1);
                recent[0] = (rip, n);
                CODE.with(|c| c.set(recent));
            }
            n
        }
    };
    // SAFETY: the `n` bytes from `rip` are committed, readable code.
    Some(unsafe { std::slice::from_raw_parts(rip as *const u8, n) })
}

/// What became of an instruction the handler took on.
enum Outcome {
    /// Done: the thread goes on after it.
    Done,
    /// Done in part: the thread runs it again from where it got to (a zeroing loop that
    /// reached memory it may not write, where the real one faults as well).
    Again,
    /// Not done: the next handler sees the exception (the real instruction faults there too,
    /// or it is the title's own trap).
    Refused,
}

/// What [`emulate`] returns for an exception it leaves to the next handler.
const NOT_OURS: i32 = 0;

/// An illegal instruction at `ctx.Rip`: a console-only one is emulated and stepped over
/// (`CONTINUE_EXECUTION`); anything else returns 0, and the crash report and the title's
/// handlers see it.
///
/// # Safety
/// `ctx` is the faulting thread's context, from the exception being dispatched.
pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip as usize;
    // SAFETY: `rip` is where the instruction being dispatched faulted.
    let Some(code) = (unsafe { code_at(rip) }) else { return NOT_OURS };
    let Some((op, len)) = decode::decode(code) else { return NOT_OURS };
    if op == Op::Trap {
        return NOT_OURS;
    }
    log_first(op, rip);
    #[cfg(feature = "diagnostics")]
    sites::count(rip, op);
    // SAFETY: the faulting thread's context, and the instruction's own bytes at `rip`.
    match unsafe { perform(op, rip, &code[..len], ctx) } {
        Outcome::Refused => NOT_OURS,
        Outcome::Again => CONTINUE_EXECUTION,
        Outcome::Done => {
            ctx.Rip += len as u64;
            count_emulated();
            CONTINUE_EXECUTION
        }
    }
}

/// Logs the first instruction of each kind that is emulated.
fn log_first(op: Op, rip: usize) {
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    let bit: u32 = match op {
        Op::WriteBack => 1,
        Op::ZeroLine { .. } => 1 << 1,
        Op::ZeroLoop { .. } => 1 << 2,
        Op::ReadPerfCounter => 1 << 3,
        Op::MonitorX => 1 << 4,
        Op::MWaitX => 1 << 5,
        Op::ReadProcessorId(_) => 1 << 6,
        Op::Extract { .. } => 1 << 7,
        Op::Insert { .. } => 1 << 8,
        Op::Trap => 1 << 9,
    };
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::warn!(instruction = ?op, at = format_args!("{rip:#x}"), "a console CPU instruction this CPU lacks: emulated (logged once)");
    }
}

/// Counts an emulated instruction (each is an exception: a trip into Windows and back), with a
/// line now and then.
fn count_emulated() {
    let emulated = EMULATED.fetch_add(1, Relaxed) + 1;
    if emulated >= 1 << 16 && emulated.is_power_of_two() {
        tracing::info!(
            emulated,
            asked = ASKED.load(Relaxed),
            zeroed_mb = ZEROED.load(Relaxed) >> 20,
            "console CPU instructions emulated so far, the times Windows was asked about memory for them, and what clzero loops zeroed"
        );
    }
}

/// The thread's saved XMM registers.
fn xmm(ctx: &mut CONTEXT) -> &mut [M128A; 16] {
    // SAFETY: plain data in either view of the union; an exception's context holds the
    // floating-point state (CONTEXT_FLOATING_POINT).
    unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters }
}

/// Does to the thread's registers and memory what `op`, whose bytes `insn` are at `rip`, does.
///
/// # Safety
/// `ctx` is the faulting thread's context, and `insn` the faulting instruction's bytes at
/// `rip`, in the title's code.
unsafe fn perform(op: Op, rip: usize, insn: &[u8], ctx: &mut CONTEXT) -> Outcome {
    match op {
        Op::Trap => Outcome::Refused,
        Op::WriteBack => {
            // SAFETY: the instruction's own bytes, in the title's code.
            unsafe { fill_with_nops(rip, insn.len()) };
            Outcome::Done
        }
        Op::MonitorX | Op::MWaitX => {
            // Without a prefix (3 bytes) the instruction is replaced by a wait for nothing, as
            // the emulation is, and its next pass does not fault.
            if let &[a, b, c] = insn
                && patches_waits()
                && let Some(new) = wait_patch(op)
                // SAFETY: the title's code, where the instruction just faulted.
                && unsafe { patch(rip, [a, b, c], new) }
            {
                #[cfg(feature = "diagnostics")]
                sites::patched();
            }
            std::hint::spin_loop();
            Outcome::Done
        }
        Op::ZeroLine { addr32 } => {
            let at = if addr32 { ctx.Rax as u32 as usize } else { ctx.Rax as usize };
            let line = at & !63;
            if !writable(line, 64) {
                return Outcome::Refused;
            }
            // SAFETY: the line is committed and writable.
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, 64) };
            Outcome::Done
        }
        // SAFETY: as this function's.
        Op::ZeroLoop { limit } => unsafe { zero_block(rip, insn, limit, ctx) },
        Op::ReadPerfCounter => {
            // MPERF and APERF both read as the performance counter (a core whose frequency
            // never changes), any other counter as 0; the flags stay as they are.
            let value = if ctx.Rcx as u32 <= 1 {
                let mut counter = 0i64;
                // SAFETY: a valid out pointer.
                unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut counter) };
                counter as u64
            } else {
                0
            };
            ctx.Rax = value & 0xFFFF_FFFF;
            ctx.Rdx = value >> 32;
            Outcome::Done
        }
        Op::ReadProcessorId(r) => {
            // SAFETY: no preconditions.
            let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() };
            *crate::crash::gpr(ctx, r) = u64::from(cpu);
            Outcome::Done
        }
        // The high quadword after EXTRQ / INSERTQ is undefined; it is zeroed, as a Zen 5 does.
        Op::Extract { dst, src, field } => {
            let x = xmm(ctx);
            let (len, start) = match field {
                Field::Fixed { len, start } => (len, start),
                Field::FromSource => decode::field_in(x[usize::from(src & 15)].Low),
            };
            let d = &mut x[usize::from(dst & 15)];
            d.Low = decode::extract_field(d.Low, len, start);
            d.High = 0;
            Outcome::Done
        }
        Op::Insert { dst, src, field } => {
            let x = xmm(ctx);
            let source = x[usize::from(src & 15)];
            let (len, start) = match field {
                Field::Fixed { len, start } => (len, start),
                Field::FromSource => decode::field_in(source.High as u64),
            };
            let d = &mut x[usize::from(dst & 15)];
            d.Low = decode::insert_field(d.Low, source.Low, len, start);
            d.High = 0;
            Outcome::Done
        }
    }
}

/// Fills the `len` bytes at `at` with NOPs: an instruction with nothing to do on the PC, which
/// then never faults again.
///
/// # Safety
/// `at` is in the title's code, which stays mapped.
unsafe fn fill_with_nops(at: usize, len: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    let _one = PATCHING.lock().unwrap_or_else(|e| e.into_inner());
    let mut was = 0u32;
    // SAFETY: the instruction's own bytes, writable for the moment of the store and then put
    // back as they were.
    unsafe {
        if VirtualProtect(at as *const _, len, PAGE_EXECUTE_READWRITE, &mut was) != 0 {
            std::ptr::write_bytes(at as *mut u8, 0x90, len);
            VirtualProtect(at as *const _, len, was, &mut was);
        }
    }
}

/// Most lines one exception zeroes (2 GiB); a longer loop takes another for the rest.
const MOST_LINES: usize = (2 << 30) / 64;

/// The zeroing loop at `rip` (`insn`: its bytes), all its passes at once: rax comes out past the
/// last line, the flags as its last `cmp rax, limit` leaves them.
///
/// # Safety
/// As [`perform`]'s.
unsafe fn zero_block(rip: usize, insn: &[u8], limit: Gpr, ctx: &mut CONTEXT) -> Outcome {
    // Replaced by plain stores, the loop does not fault again.
    if insn.len() == 12
        && patches_clzero()
        // SAFETY: the title's code, where the loop's CLZERO just faulted.
        && unsafe { patch_clzero(rip, insn) }
    {
        #[cfg(feature = "diagnostics")]
        sites::patched();
    }
    let limit = *crate::crash::gpr(ctx, limit) as usize;
    let start = ctx.Rax as usize;
    // A pass zeroes the whole line rax is in, wherever in it, and compares after: one pass for
    // a limit not above the start, else one for each 64 bytes up to it, a begun one counted.
    let passes = if limit > start { (limit - start).div_ceil(64) } else { 1 };
    let first = start & !63;
    let Some(stop) = first.checked_add(passes.min(MOST_LINES) * 64) else {
        return Outcome::Refused;
    };
    let lines = (zero_writable(first, stop) - first) / 64;
    if lines == 0 {
        return Outcome::Refused;
    }
    ZEROED.fetch_add((lines * 64) as u64, Relaxed);
    ctx.Rax = ctx.Rax.wrapping_add((lines * 64) as u64);
    if lines < passes {
        // what follows cannot be written (or the block is huge): the loop goes on from there
        return Outcome::Again;
    }
    ctx.EFlags = (ctx.EFlags & !crate::crash::CMP_FLAGS) | crate::crash::cmp_flags(ctx.Rax, limit as u64);
    Outcome::Done
}

/// Zeroes from `from` up to `to`, region by region, as far as the memory can be written:
/// where it stopped. (A block may lie across several regions: the title maps its pages one
/// view each, and one answer for a whole block was a refusal, after which every 64-byte line
/// took an exception of its own.)
fn zero_writable(from: usize, to: usize) -> usize {
    let mut at = from;
    while at < to {
        let Some(end) = writable_to(at, to) else { break };
        // SAFETY: committed and writable from `at` to `end`.
        unsafe { std::ptr::write_bytes(at as *mut u8, 0, end - at) };
        at = end;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_instructions_are_replaced_inside_sixteen_aligned_bytes() {
        let word = u128::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 0x0f, 0x01, 0xfb, 11, 12, 13, 14, 15, 16]);
        let new = with_patch(word, 0x1007, &[0xf3, 0x90, 0x90]).unwrap();
        assert_eq!(new.to_le_bytes(), [1, 2, 3, 4, 5, 6, 7, 0xf3, 0x90, 0x90, 11, 12, 13, 14, 15, 16]);
        assert!(with_patch(word, 0x100d, &[0; 3]).is_some());
        assert!(with_patch(word, 0x100e, &[0; 3]).is_none(), "crosses into the next sixteen");
    }

    /// `monitorx; mwaitx; ret` in a page of its own: each is replaced at its first fault,
    /// and the page is protected as before.
    #[test]
    fn a_wait_faults_once_and_the_page_keeps_its_protection() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect, VirtualQuery,
        };
        // SAFETY: memory of our own, read, written and run within its page.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
            assert!(!page.is_null());
            let code = [0x0f, 0x01, 0xfa, 0x0f, 0x01, 0xfb, 0xc3];
            // The first over the end of its aligned eight bytes, as the title's is; and one
            // over the end of its sixteen (at 46), which is left alone.
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.add(6), code.len());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.add(46), code.len());
            let mut old = 0;
            assert_ne!(VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old), 0);
            let at = page as usize;
            let mut context: CONTEXT = std::mem::zeroed();
            for rip in [at + 6, at + 9, at + 46] {
                context.Rip = rip as u64;
                assert_eq!(emulate(&mut context), CONTINUE_EXECUTION);
                assert_eq!(context.Rip, rip as u64 + 3);
            }
            if patches_waits() {
                let now = std::slice::from_raw_parts(page.add(6), 7);
                assert_eq!(now, [0x0f, 0x1f, 0x00, 0xf3, 0x90, 0x90, 0xc3]);
                // They run now.
                let run: extern "system" fn() = std::mem::transmute(page.add(6));
                run();
                // A second thread that faulted at the same place meanwhile.
                assert!(patch(at + 6, [0x0f, 0x01, 0xfa], [0x0f, 0x1f, 0x00]));
                assert!(!patch(at + 46, [0x0f, 0x01, 0xfa], [0x0f, 0x1f, 0x00]), "crosses its sixteen bytes");
            }
            assert_eq!(std::slice::from_raw_parts(page.add(46), 3), [0x0f, 0x01, 0xfa]);
            let mut m: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(page.cast(), &mut m, size_of_val(&m));
            assert_eq!(m.Protect, PAGE_EXECUTE_READ);
            VirtualFree(page.cast(), 0, MEM_RELEASE);
        }
    }

    /// `clzero` loops run as plain stores: the lines they name are zero and no other byte,
    /// and the pointer, the scratch register and the flags come out as from the loop.
    #[test]
    fn a_clzero_loop_becomes_plain_stores() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // Against rdx (rm rax, reg rdx) and against rcx, the scratch register.
        for (cmp, by) in [([0x48, 0x39, 0xd0], 2), ([0x48, 0x39, 0xc8], 1), ([0x4c, 0x39, 0xc0], 8)] {
            // SAFETY: memory of our own, written and run inside it.
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
                assert_ne!(page, 0);
                // A function of (start, end): the start in rax, the end in its register, the
                // loop at 16, and what rax became.
                let mut head = vec![0x48, 0x89, 0xc8]; // mov rax, rcx
                match by {
                    1 => head.extend([0x48, 0x89, 0xd1]),  // mov rcx, rdx
                    8 => head.extend([0x49, 0x89, 0xd0]),  // mov r8, rdx
                    _ => {}
                }
                head.resize(16, 0x90);
                let mut code = head;
                code.extend([0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40]);
                code.extend(cmp);
                code.extend([0x72, 0xf4]);
                code.push(0xc3);
                std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                let mut context: CONTEXT = std::mem::zeroed();
                let mut block = vec![0xaau8; 64 * 8 + 64];
                let base = block.as_mut_ptr() as usize;
                let first = base.next_multiple_of(64);
                // The fault itself: emulated whole, and replaced.
                context.Rip = page as u64 + 16;
                context.Rax = first as u64;
                context.Rdx = first as u64 + 128;
                context.Rcx = context.Rdx;
                context.R8 = context.Rdx;
                assert_eq!(emulate(&mut context), CONTINUE_EXECUTION);
                assert_eq!((context.Rip, context.Rax), (page as u64 + 28, first as u64 + 128));
                if patches_clzero() {
                    assert_eq!(*((page + 16) as *const u8), 0xe9, "a jump");
                    block.fill(0xaa);
                    let run: extern "system" fn(usize, usize) -> usize = std::mem::transmute(page);
                    // From inside a line to inside the third: whole lines, one past the end.
                    assert_eq!(run(first + 8, first + 130), first + 8 + 128);
                    let at = first - base;
                    assert!(block[at..at + 128].iter().all(|&b| b == 0));
                    assert!(block[..at].iter().chain(&block[at + 128..]).all(|&b| b == 0xaa));
                    // An end at the start: one line.
                    block.fill(0xaa);
                    assert_eq!(run(first, first), first + 64);
                    assert!(block[at..at + 64].iter().all(|&b| b == 0) && block[at + 64] == 0xaa);
                }
                VirtualFree(page as *mut _, 0, MEM_RELEASE);
            }
        }
        assert!(clzero_stub(0x1000, 0x2000, [0x48, 0x39, 0xc0]).is_none(), "against rax itself");
        assert!(jump(0x1000, 0x9000_0000_0000).is_none(), "out of reach");
    }
}
