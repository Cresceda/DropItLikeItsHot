//! Instructions the console's CPU has and the host's may not.
//!
//! Titles are built for the console's Zen 2, and a host CPU can lack an
//! instruction it has. Intel desktop parts without CLWB are one example
//! (11th generation Core among them). Where such an instruction only hints
//! at caching, a vectored handler rewrites it in place, the first time it
//! faults, into a multi-byte NOP of the same length. Execution then resumes
//! at the same address, so each site faults once. Rewriting only where code
//! actually faults touches no bytes that merely look like an instruction.
//!
//! Handled:
//!
//! * `CLWB m8` (`66 [REX] 0F AE /6`, memory operand) writes a cache line
//!   back to memory and may keep it cached. Without persistent memory it
//!   changes nothing a program can observe: the host's caches are coherent,
//!   and title memory reaches the GPU through copies made by our own code.
//!   It becomes `NOP m16` (`66 [REX] 0F 1F /0`), with the same prefixes,
//!   ModRM addressing, SIB and displacement, so the length is unchanged.
//! * `CLZERO` (`0F 01 FC`, AMD only) zeroes the 64-byte line holding the
//!   address in rAX. It has no same-length stand-in, so the handler does
//!   it, every time. When it is the head of the usual loop (`clzero; add
//!   rax, step; cmp rax, end; jb` back to it), the handler runs the whole
//!   loop, so a range costs one fault, not one per line.
//! * `MONITORX` (`0F 01 FA`, AMD only) arms an address monitor for a later
//!   `MWAITX`. It becomes `0F 1F FA`, a NOP, by one byte. `MWAITX` (`0F 01
//!   FB`) waits until the monitored line is written or a timer runs out, and
//!   may wake early for any reason, so callers check and loop. The handler
//!   yields the thread in its place, every time: the fault and the yield
//!   are the wait, and a spin loop around it backs off rather than burning
//!   its core.
//! * `INSERTQ xmm, xmm, len, index` (`F2 [REX] 0F 78 /r ib ib`, SSE4a,
//!   AMD only) inserts the low `len` bits of the source's low quadword into
//!   the destination's at bit `index`. It is six or seven bytes, room for a
//!   `jmp rel32` to a stub near it that does the same with SSE2 and SSE4.1
//!   moves and general registers, saved on the stack with the flags, and
//!   jumps back. The jump is written the way live patching does it: an
//!   `int3` over the first byte, then the rest, then the opcode, with every
//!   processor's write buffers flushed between the steps. A thread reaching
//!   the site meanwhile takes the `int3`, waits for the patch, and goes on
//!   through the jump. (The register form, `F2 0F 79`, doesn't occur.)

use std::sync::Mutex;

use windows_sys::Win32::Foundation::{EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, FlushInstructionCache,
};
use windows_sys::Win32::System::Memory::{
    PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect,
};
use windows_sys::Win32::System::Threading::{FlushProcessWriteBuffers, GetCurrentProcess};

const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

/// A rewrite: the first `len` of `bytes`, stored at `offset` from the
/// instruction's start, the opcode byte first.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Rewrite {
    pub offset: usize,
    pub bytes: [u8; 2],
    pub len: usize,
}

/// `MONITORX` and `MWAITX`.
const MONITORX: [u8; 3] = [0x0F, 0x01, 0xFA];
const MWAITX: [u8; 3] = [0x0F, 0x01, 0xFB];

/// Where the `0F` escape of `code`'s instruction starts, after its legacy
/// prefixes and REX, with whether an operand-size prefix (66) was among
/// them and whether a repeat prefix (F2/F3) was.
fn escape(code: &[u8]) -> Option<(usize, bool, bool)> {
    let (mut at, mut size, mut repeat) = (0, false, false);
    while let Some(&b) = code.get(at) {
        match b {
            0x66 => size = true,
            0xF2 | 0xF3 => repeat = true,
            0x2E | 0x36 | 0x3E | 0x26 | 0x64 | 0x65 | 0x67 => {}
            _ => break,
        }
        at += 1;
    }
    if code.get(at).is_some_and(|b| b & 0xF0 == 0x40) {
        at += 1;
    }
    (code.get(at) == Some(&0x0F)).then_some((at, size, repeat))
}

/// The rewrite that turns the instruction at the start of `code` into a NOP
/// of the same length, if it is one this module stands in for.
pub(crate) fn rewrite(code: &[u8]) -> Option<Rewrite> {
    if code.starts_with(&MONITORX) {
        return Some(Rewrite {
            offset: 1,
            bytes: [0x1F, 0],
            len: 1,
        });
    }
    let (at, size, repeat) = escape(code)?;
    let (opcode, modrm) = (*code.get(at + 1)?, *code.get(at + 2)?);
    let memory = modrm >> 6 != 3;
    let reg = (modrm >> 3) & 7;
    // CLWB: 66 0F AE /6 with a memory operand (F3 0F AE /6 is UMONITOR,
    // the register form is TPAUSE or UMWAIT).
    (opcode == 0xAE && size && !repeat && memory && reg == 6).then(|| Rewrite {
        offset: at + 1,
        bytes: [0x1F, modrm & !0x38],
        len: 2,
    })
}

/// Whether `code` starts with a NOP this module may have written (another
/// thread may have, between our fault and our look): `0F 1F` is a NOP with
/// any prefixes and ModRM.
fn rewritten(code: &[u8]) -> bool {
    escape(code).is_some_and(|(at, _, _)| code.get(at + 1) == Some(&0x1F))
}

/// `CLZERO`. With a 67 prefix it would use eAX; titles don't, and only the
/// plain form is taken.
const CLZERO: [u8; 3] = [0x0F, 0x01, 0xFC];
/// The cache line size CLZERO clears on Zen 2.
const LINE: u64 = 64;

/// A loop that zeroes lines: `clzero; add rax, step; cmp rax, r64; jb` back
/// to the `clzero`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ZeroLoop {
    /// What rAX advances by each time.
    pub step: u64,
    /// The register rAX is compared with (0 = rax ... 15 = r15).
    pub end: usize,
    /// Bytes from the `clzero` to the instruction after the `jb`.
    pub len: usize,
}

/// The loop starting at `code`, if `code` starts with one of the form
/// `ZeroLoop` describes.
pub(crate) fn zero_loop(code: &[u8]) -> Option<ZeroLoop> {
    const LEN: usize = 12;
    let c = code.get(..LEN)?;
    // add rax, imm8 (REX.W 83 /0 ib) with a positive step; cmp rax, r64
    // (REX.W [R] 39 /r, register form, rax as r/m); jb rel8 to the clzero.
    let step = c[6] as i8;
    let (rex, modrm) = (c[7], c[9]);
    let looped = c[..3] == CLZERO
        && c[3..6] == [0x48, 0x83, 0xC0]
        && step > 0
        && rex & !0x04 == 0x48
        && c[8] == 0x39
        && modrm & 0xC7 == 0xC0
        && c[10] == 0x72
        && c[11] as i8 == -(LEN as i8);
    looped.then_some(ZeroLoop {
        step: step as u64,
        end: ((modrm >> 3) & 7) as usize | if rex & 0x04 != 0 { 8 } else { 0 },
        len: LEN,
    })
}

/// The arithmetic flags `cmp a, b` leaves (CF, PF, AF, ZF, SF, OF).
pub(crate) fn compare_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let mut flags = 0;
    if a < b {
        flags |= 0x1;
    }
    if (r as u8).count_ones().is_multiple_of(2) {
        flags |= 0x4;
    }
    if (a ^ b ^ r) & 0x10 != 0 {
        flags |= 0x10;
    }
    if r == 0 {
        flags |= 0x40;
    }
    if r >> 63 != 0 {
        flags |= 0x80;
    }
    if ((a ^ b) & (a ^ r)) >> 63 != 0 {
        flags |= 0x800;
    }
    flags
}
const ARITHMETIC_FLAGS: u32 = 0x8D5;

fn register(c: &CONTEXT, index: usize) -> u64 {
    [
        c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12,
        c.R13, c.R14, c.R15,
    ][index]
}

/// Zeroes the line holding `address`, as CLZERO does.
///
/// # Safety
/// The line is writable (CLZERO would fault otherwise too).
unsafe fn zero_line(address: u64) {
    // SAFETY: per the contract.
    unsafe { std::ptr::write_bytes((address & !(LINE - 1)) as *mut u8, 0, LINE as usize) };
}

/// Does the CLZERO at `context.Rip`, or its whole loop, and moves past it.
/// False if the instruction there isn't CLZERO.
///
/// # Safety
/// `context` is a thread's state at an illegal-instruction fault.
unsafe fn clzero(context: &mut CONTEXT) -> bool {
    let at = context.Rip as usize;
    // SAFETY: the faulting instruction was fetched from `at`.
    let head = unsafe { std::slice::from_raw_parts(at as *const u8, CLZERO.len()) };
    if head != CLZERO {
        return false;
    }
    static SEEN: std::sync::Once = std::sync::Once::new();
    SEEN.call_once(|| tracing::info!("the host CPU lacks CLZERO; doing it for the title"));
    // SAFETY: a CLZERO is never the last bytes of a code section, so a
    // loop's length past it is readable.
    let code = unsafe { std::slice::from_raw_parts(at as *const u8, 12) };
    let mut rax = context.Rax;
    match zero_loop(code) {
        Some(l) => {
            loop {
                // SAFETY: the title's own target, which the CPU would write.
                unsafe { zero_line(rax) };
                rax = rax.wrapping_add(l.step);
                let end = if l.end == 0 {
                    rax
                } else {
                    register(context, l.end)
                };
                if rax >= end {
                    context.EFlags = (context.EFlags & !ARITHMETIC_FLAGS) | compare_flags(rax, end);
                    break;
                }
            }
            context.Rax = rax;
            context.Rip += l.len as u64;
        }
        None => {
            // SAFETY: as above.
            unsafe { zero_line(rax) };
            context.Rip += CLZERO.len() as u64;
        }
    }
    true
}

/// An `INSERTQ xmm, xmm, imm8, imm8`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Insertq {
    /// Destination and source registers (0 = xmm0 ... 15 = xmm15).
    pub dest: u8,
    pub source: u8,
    /// Field length in bits, 1 to 64 (an encoded 0 means 64).
    pub length: u32,
    /// Where the field goes in the destination, 0 to 63.
    pub index: u32,
    /// The instruction's length in bytes.
    pub len: usize,
}

/// The `INSERTQ` with immediates at the start of `code`, if it is one.
pub(crate) fn insertq(code: &[u8]) -> Option<Insertq> {
    if code.first() != Some(&0xF2) {
        return None;
    }
    let mut at = 1;
    let rex = match code.get(at) {
        Some(&b) if b & 0xF0 == 0x40 => {
            at += 1;
            b
        }
        _ => 0,
    };
    let c = code.get(at..at + 5)?;
    if c[..2] != [0x0F, 0x78] || c[2] >> 6 != 3 {
        return None;
    }
    let length = u32::from(c[3] & 63);
    Some(Insertq {
        dest: ((c[2] >> 3) & 7) | (rex & 4) << 1,
        source: (c[2] & 7) | (rex & 1) << 3,
        length: if length == 0 { 64 } else { length },
        index: u32::from(c[4] & 63),
        len: at + 5,
    })
}

/// The masks of an insert: the field's low bits and where they land.
fn insert_masks(i: &Insertq) -> (u64, u64) {
    let low = if i.length >= 64 {
        !0
    } else {
        (1u64 << i.length) - 1
    };
    (low, low << i.index)
}

/// What `INSERTQ` leaves in the destination's low quadword.
#[cfg(test)]
pub(crate) fn insert(i: &Insertq, dest: u64, source: u64) -> u64 {
    let (low, mask) = insert_masks(i);
    (dest & !mask) | ((source & low) << i.index)
}

/// A stub at `stub` doing `i`, then jumping to `back`.
pub(crate) fn insertq_stub(i: &Insertq, stub: usize, back: usize) -> Option<Vec<u8>> {
    let (low, mask) = insert_masks(i);
    let rex = |xmm: u8| 0x48 | (xmm & 8) >> 1;
    let modrm = |xmm: u8, gpr: u8| 0xC0 | (xmm & 7) << 3 | gpr;
    let mut c = vec![0x9C, 0x50, 0x51, 0x52]; // pushfq; push rax, rcx, rdx
    c.extend([0x66, rex(i.source), 0x0F, 0x7E, modrm(i.source, 0)]); // movq rax, source
    c.extend([0x48, 0xB9]); // mov rcx, low
    c.extend(low.to_le_bytes());
    c.extend([0x48, 0x21, 0xC8]); // and rax, rcx
    if i.index != 0 {
        c.extend([0x48, 0xC1, 0xE0, i.index as u8]); // shl rax, index
    }
    c.extend([0x66, rex(i.dest), 0x0F, 0x7E, modrm(i.dest, 1)]); // movq rcx, dest
    c.extend([0x48, 0xBA]); // mov rdx, !mask
    c.extend((!mask).to_le_bytes());
    c.extend([0x48, 0x21, 0xD1, 0x48, 0x09, 0xC1]); // and rcx, rdx; or rcx, rax
    // pinsrq dest, rcx, 0 (the high quadword stays)
    c.extend([0x66, rex(i.dest), 0x0F, 0x3A, 0x22, modrm(i.dest, 1), 0]);
    c.extend([0x5A, 0x59, 0x58, 0x9D]); // pop rdx, rcx, rax; popfq
    let rel = i32::try_from(back as i64 - (stub + c.len() + 5) as i64).ok()?;
    c.push(0xE9);
    c.extend(rel.to_le_bytes());
    Some(c)
}

/// Writes a stub for `i` near `at` and turns the instruction at `at` into
/// a jump to it. False if no stub fits within reach.
///
/// # Safety
/// `at` is the start of that instruction, in mapped code; the caller holds
/// `SITES` and has listed `at` in it.
unsafe fn patch_insertq(at: usize, i: &Insertq) -> bool {
    let Ok(stub) = crate::tls::near(at, 0) else {
        return false;
    };
    let stub = stub as usize;
    let Some(code) = insertq_stub(i, stub, at + i.len) else {
        return false;
    };
    let Ok(rel) = i32::try_from(stub as i64 - (at + 5) as i64) else {
        return false;
    };
    let mut jump = vec![0xE9];
    jump.extend(rel.to_le_bytes());
    jump.resize(i.len, 0x90);
    let mut old = 0;
    // SAFETY: the stub is a fresh page of ours; the site is the faulting
    // instruction's own bytes. Steps as the module comment describes.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        VirtualProtect(stub as _, code.len(), PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), stub as _, code.len());
        let site = at as *mut u8;
        if VirtualProtect(site as _, i.len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        site.write_volatile(0xCC);
        FlushProcessWriteBuffers();
        for (k, &b) in jump.iter().enumerate().skip(1) {
            site.add(k).write_volatile(b);
        }
        FlushProcessWriteBuffers();
        site.write_volatile(jump[0]);
        FlushProcessWriteBuffers();
        VirtualProtect(site as _, i.len, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), site as _, i.len);
    }
    true
}

/// Sites turned into jumps (listed before patching starts), and the lock
/// every rewrite holds, so two threads faulting on one site agree.
static SITES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// The longest instruction x86-64 allows.
const MAX_INSTRUCTION: usize = 15;

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if record.ExceptionCode == EXCEPTION_BREAKPOINT {
        // A thread at a site being patched: once the patch is done (the
        // lock is free), carry on at the site, through the jump.
        let at = record.ExceptionAddress as usize;
        let sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        if sites.contains(&at) {
            context.Rip = at as u64;
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if record.ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: the context is the faulting thread's, its rip the fault's.
    if unsafe { clzero(context) } {
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    // SAFETY: the faulting instruction was fetched from rip.
    if unsafe { std::slice::from_raw_parts(context.Rip as *const u8, MWAITX.len()) } == MWAITX {
        static SEEN: std::sync::Once = std::sync::Once::new();
        SEEN.call_once(|| tracing::info!("the host CPU lacks MWAITX; yielding in its place"));
        std::thread::yield_now();
        context.Rip += MWAITX.len() as u64;
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    let at = context.Rip as usize;
    let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the faulting instruction was fetched from `at`, so its bytes
    // are readable; an instruction can't be longer than this.
    let code = unsafe { std::slice::from_raw_parts(at as *const u8, MAX_INSTRUCTION) };
    if rewritten(code) || sites.contains(&at) {
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    if let Some(i) = insertq(code) {
        sites.push(at);
        // SAFETY: `at` starts that instruction; we hold the lock and listed it.
        if unsafe { patch_insertq(at, &i) } {
            static SEEN: std::sync::Once = std::sync::Once::new();
            SEEN.call_once(|| tracing::info!("the host CPU lacks SSE4a; INSERTQ runs in stubs"));
            tracing::debug!(
                at = format_args!("{at:#x}"),
                ?i,
                "INSERTQ now jumps to a stub"
            );
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        sites.pop();
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let Some(Rewrite { offset, bytes, len }) = rewrite(code) else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let target = (at + offset) as *mut u8;
    let mut old = 0;
    // SAFETY: the bytes are inside the faulting instruction, in mapped code;
    // the protection is restored right after. The opcode goes first, since
    // `0F 1F` with any ModRM is a NOP while `0F AE /0` is not.
    unsafe {
        if VirtualProtect(target as _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        for (i, &b) in bytes[..len].iter().enumerate() {
            target.add(i).write_volatile(b);
        }
        VirtualProtect(target as _, len, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as _, MAX_INSTRUCTION);
    }
    tracing::debug!(
        at = format_args!("{at:#x}"),
        "rewrote an instruction the host CPU lacks (CLWB or MONITORX) as a NOP"
    );
    EXCEPTION_CONTINUE_EXECUTION
}

/// Installs the handler; call once before running title code. It runs ahead
/// of every other vectored handler, so the crash reporter never sees a
/// fault it fixes.
pub fn stand_in_for_missing_instructions() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: registers a handler that only touches the faulting
        // instruction's own bytes.
        unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, VirtualAlloc};

    #[test]
    fn clwb_becomes_a_nop_of_the_same_length() {
        // clwb [rax]
        assert_eq!(
            rewrite(&[0x0F, 0x01, 0xFA]),
            Some(Rewrite {
                offset: 1,
                bytes: [0x1F, 0],
                len: 1
            })
        );
        assert_eq!(
            rewrite(&[0x66, 0x0F, 0xAE, 0x30]),
            Some(Rewrite {
                offset: 2,
                bytes: [0x1F, 0x00],
                len: 2
            })
        );
        // clwb [r12+8]: REX.B, SIB and disp8 stay.
        assert_eq!(
            rewrite(&[0x66, 0x41, 0x0F, 0xAE, 0x74, 0x24, 0x08]),
            Some(Rewrite {
                offset: 3,
                bytes: [0x1F, 0x44],
                len: 2
            })
        );
        // clwb fs:[rip+disp32]
        assert_eq!(
            rewrite(&[0x64, 0x66, 0x0F, 0xAE, 0x35, 1, 2, 3, 4]),
            Some(Rewrite {
                offset: 3,
                bytes: [0x1F, 0x05],
                len: 2
            })
        );
    }

    #[test]
    fn other_instructions_stay() {
        for code in [
            &[0x0F, 0xAE, 0x30][..],   // xsaveopt [rax]: no 66
            &[0x66, 0x0F, 0xAE, 0x38], // clflushopt [rax]: /7
            &[0xF3, 0x0F, 0xAE, 0xF0], // umonitor rax
            &[0x66, 0x0F, 0xAE, 0xF0], // tpause eax: register form
            &[0x66, 0x0F, 0x1F, 0x00], // nop word [rax]
            &[0x66, 0x90],             // xchg ax, ax
            &[0x66, 0x0F],             // truncated
        ] {
            assert_eq!(rewrite(code), None, "{code:02x?}");
        }
    }

    #[test]
    fn insertq_is_decoded() {
        assert_eq!(
            insertq(&[0xF2, 0x0F, 0x78, 0xC1, 0x10, 0x10]),
            Some(Insertq {
                dest: 0,
                source: 1,
                length: 16,
                index: 16,
                len: 6
            })
        );
        assert_eq!(
            insertq(&[0xF2, 0x45, 0x0F, 0x78, 0xC1, 0x00, 0x04]),
            Some(Insertq {
                dest: 8,
                source: 9,
                length: 64,
                index: 4,
                len: 7
            })
        );
        assert_eq!(insertq(&[0xF2, 0x0F, 0x79, 0xC1]), None); // register form
        assert_eq!(insertq(&[0xF2, 0x0F, 0x78, 0x01, 0x10, 0x10]), None); // memory
        assert_eq!(insertq(&[0x66, 0x0F, 0x78, 0xC0, 0x10, 0x10]), None); // extrq
    }

    #[test]
    fn insert_puts_the_field_in_place() {
        let i = |length, index| Insertq {
            dest: 0,
            source: 1,
            length,
            index,
            len: 6,
        };
        assert_eq!(
            insert(&i(16, 16,), 0x1111_2222_3333_4444, 0xAAAA_BBBB),
            0x1111_2222_BBBB_4444
        );
        assert_eq!(insert(&i(64, 0), 1, u64::MAX), u64::MAX);
        assert_eq!(insert(&i(1, 63), 0, 3), 1 << 63);
        assert_eq!(insert(&i(8, 4), !0, 0), !0xFF0);
    }

    /// A page holding `insertq xmm0, xmm1` or `insertq xmm8, xmm9` (`high`)
    /// with the given field, then `ret`; `run_insertq` calls it on (dest,
    /// source) and returns both halves of the result.
    fn insertq_page(high: bool, length: u8, index: u8) -> *mut u8 {
        let mut code = if high { vec![0xF2, 0x45] } else { vec![0xF2] };
        code.extend([0x0F, 0x78, 0xC1, length, index, 0xC3]);
        executable(&code)
    }

    fn run_insertq(page: *mut u8, high: bool, dest: [u64; 2], source: u64) -> [u64; 2] {
        use std::arch::x86_64::{__m128i, _mm_set_epi64x, _mm_storeu_si128};
        let mut out = [0u64; 2];
        // SAFETY: the page holds the code above, which reads and writes the
        // named xmm registers only.
        unsafe {
            let d = _mm_set_epi64x(dest[1] as i64, dest[0] as i64);
            let s = _mm_set_epi64x(0x5555, source as i64);
            let r: __m128i;
            if high {
                std::arch::asm!("call {f}", f = in(reg) page, inout("xmm8") d => r, in("xmm9") s);
            } else {
                std::arch::asm!("call {f}", f = in(reg) page, inout("xmm0") d => r, in("xmm1") s);
            }
            _mm_storeu_si128(out.as_mut_ptr().cast(), r);
        }
        out
    }

    #[test]
    fn insertq_runs_on_any_host() {
        stand_in_for_missing_instructions();
        let dest = [0x1111_2222_3333_4444, 0x9999_8888_7777_6666];
        for (high, length, index) in [(false, 16, 16), (true, 0, 0), (false, 5, 59), (true, 32, 8)]
        {
            let source = 0xDEAD_BEEF_CAFE_F00D;
            let i = Insertq {
                dest: 0,
                source: 1,
                length: if length == 0 { 64 } else { u32::from(length) },
                index: u32::from(index),
                len: 6,
            };
            let page = insertq_page(high, length, index);
            let got = run_insertq(page, high, dest, source);
            assert_eq!(
                got[0],
                insert(&i, dest[0], source),
                "{high} {length} {index}"
            );
            // Undefined on AMD; the stub keeps it.
            if !std::arch::is_x86_feature_detected!("sse4a") {
                assert_eq!(got[1], dest[1]);
            }
            // Again, through the jump the first run left (or natively).
            assert_eq!(run_insertq(page, high, dest, source)[0], got[0]);
        }
    }

    #[test]
    fn zeroing_loops_are_recognised() {
        let mut code = vec![
            0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4,
        ];
        assert_eq!(
            zero_loop(&code),
            Some(ZeroLoop {
                step: 64,
                end: 2,
                len: 12
            })
        );
        code[7] = 0x4C; // cmp rax, r10
        assert_eq!(
            zero_loop(&code),
            Some(ZeroLoop {
                step: 64,
                end: 10,
                len: 12
            })
        );
        code[11] = 0xF0; // jb elsewhere
        assert_eq!(zero_loop(&code), None);
        code[11] = 0xF4;
        code[6] = 0xC0; // a negative step
        assert_eq!(zero_loop(&code), None);
        assert_eq!(zero_loop(&code[..11]), None);
    }

    #[test]
    fn compare_flags_match_the_cpu() {
        let pairs = [
            (0u64, 0u64),
            (1, 2),
            (2, 1),
            (64, 0x50),
            (u64::MAX, 1),
            (1 << 63, 1),
            (0x10, 0x01),
        ];
        for (a, b) in pairs {
            let flags: u64;
            // SAFETY: a compare and a flags read, stack balanced.
            unsafe {
                std::arch::asm!(
                    "cmp {a}, {b}",
                    "pushfq",
                    "pop {f}",
                    a = in(reg) a,
                    b = in(reg) b,
                    f = out(reg) flags,
                )
            };
            assert_eq!(
                compare_flags(a, b),
                flags as u32 & ARITHMETIC_FLAGS,
                "{a:#x} {b:#x}"
            );
        }
    }

    /// Copies `code` to a fresh executable page.
    fn executable(code: &[u8]) -> *mut u8 {
        // SAFETY: a fresh page, large enough.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8;
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            page
        }
    }

    #[repr(align(64))]
    struct Lines([u8; 256]);

    #[test]
    fn a_zeroing_loop_runs_on_any_host() {
        stand_in_for_missing_instructions();
        // mov rax, rcx; clzero; add rax, 64; cmp rax, rdx; jb; ret
        let code = [
            0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72,
            0xF4, 0xC3,
        ];
        let mut lines = Lines([0xAA; 256]);
        // SAFETY: the page holds the code above; it writes lines 0-2 only.
        unsafe {
            let run: extern "C" fn(*mut u8, *mut u8) = std::mem::transmute(executable(&code));
            let start = lines.0.as_mut_ptr();
            // Starting mid-line still clears that whole line.
            run(start.add(5), start.add(192));
        }
        assert!(lines.0[..192].iter().all(|&b| b == 0));
        assert!(lines.0[192..].iter().all(|&b| b == 0xAA));
    }

    #[test]
    fn a_lone_clzero_runs_on_any_host() {
        stand_in_for_missing_instructions();
        // mov rax, rcx; clzero; ret
        let code = [0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0xC3];
        let mut lines = Lines([0xAA; 256]);
        // SAFETY: the page holds the code above; it writes line 1 only.
        unsafe {
            let run: extern "C" fn(*mut u8) = std::mem::transmute(executable(&code));
            run(lines.0.as_mut_ptr().add(64 + 63));
        }
        assert!(lines.0[64..128].iter().all(|&b| b == 0));
        assert!(
            lines.0[..64]
                .iter()
                .chain(&lines.0[128..])
                .all(|&b| b == 0xAA)
        );
    }

    #[test]
    fn a_clwb_runs_on_any_host() {
        stand_in_for_missing_instructions();
        // SAFETY: a fresh executable page holding `clwb [rcx]; ret`, called
        // with rcx pointing at a readable value.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8;
            assert!(!page.is_null());
            let code = [0x66, 0x0F, 0xAE, 0x31, 0xC3];
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            let line = 7u64;
            // The first argument travels in rcx.
            let run: extern "C" fn(*const u64) = std::mem::transmute(page);
            run(&line);
            let after = std::slice::from_raw_parts(page, code.len());
            // Either the host ran CLWB as is, or it faulted and became a NOP.
            assert!(
                after == code || after == [0x66, 0x0F, 0x1F, 0x01, 0xC3],
                "{after:02x?}"
            );
        }
    }
}
