//! Small hooks in the title's code: a `call rel32` redirected to a thunk
//! (call-site redirect), or a function entry turned into a jump to one
//! (entry hook). Same mechanism as the static TLS redirect (`crate::tls`):
//! generated code on a page within `rel32` reach of the image, the title's
//! bytes rewritten while no title code runs, after checking them.
//!
//! The thunk saves every volatile register, rsi and rdi (a routine may
//! read the title's own; they are restored as saved), the flags and xmm0-5, calls a
//! routine of ours with a pointer to the saved general registers
//! ([`Regs`]), restores everything, runs the bytes it replaced (an entry
//! hook's prologue; nothing for a call site) and jumps on to the original
//! code: the title sees the same registers, flags and stack as without it.
//! The routine runs on a 16-byte aligned stack with its shadow space.
//!
//! A routine may replace [`Regs::ret`] (the return address of the call
//! being made) with an [`after_stub`]: the function then returns there,
//! the stub calls a second routine with the function's `rax` and a slot to
//! put the real return address in, and returns there with `rax` and xmm0
//! as the function left them.

use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Result, bail};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The general registers as the thunk saved them, lowest address first;
/// `ret` is the return address on the stack (writable: see the module).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Regs {
    pub rdi: u64,
    pub rsi: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
    pub flags: u64,
    pub ret: u64,
}

/// Called before the hooked code, with the saved registers.
pub type Before = unsafe extern "C" fn(*mut Regs);
/// Called when a function whose return an [`after_stub`] took returns:
/// its `rax`, and the slot to write the real return address into.
pub type After = unsafe extern "C" fn(u64, *mut u64);

/// Whether `code` (5 bytes at address `site`) is `call target`.
pub fn is_call_to(code: &[u8], site: usize, target: usize) -> bool {
    code.len() >= 5
        && code[0] == 0xE8
        && (site as i64 + 5 + i64::from(i32::from_le_bytes([code[1], code[2], code[3], code[4]]))) as usize == target
}

/// The thunk: saves, calls `before`, restores, runs `replaced`, jumps to
/// `resume`. Position independent.
fn before_thunk(before: usize, replaced: &[u8], resume: usize) -> Vec<u8> {
    // pushfq; push rax, rcx, rdx, r8-r11, rsi, rdi: ten pushes keep the stack's alignment.
    let mut c = vec![0x9C, 0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x56, 0x57];
    c.extend([0x48, 0x81, 0xEC, 0x88, 0, 0, 0]); // sub rsp, 0x88
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x7F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]); // movdqu [rsp+..], xmmN
    }
    c.extend([0x48, 0x8D, 0x8C, 0x24, 0x88, 0, 0, 0]); // lea rcx, [rsp+0x88]: the saved registers
    c.extend([0x48, 0xB8]);
    c.extend((before as u64).to_le_bytes()); // mov rax, before
    c.extend([0xFF, 0xD0]); // call rax
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x6F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]); // movdqu xmmN, [rsp+..]
    }
    c.extend([0x48, 0x81, 0xC4, 0x88, 0, 0, 0]); // add rsp, 0x88
    c.extend([0x5F, 0x5E, 0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58, 0x9D]);
    c.extend(replaced);
    c.extend([0xFF, 0x25, 0, 0, 0, 0]); // jmp [rip]
    c.extend((resume as u64).to_le_bytes());
    c
}

/// The stub a function returns to when a [`Before`] routine took its
/// return ([`after_stub`]).
fn after_code(after: usize) -> Vec<u8> {
    let mut c = vec![0x48, 0x83, 0xEC, 0x08, 0x50, 0x48, 0x83, 0xEC, 0x30]; // sub rsp,8; push rax; sub rsp,0x30
    c.extend([0xF3, 0x0F, 0x7F, 0x44, 0x24, 0x20]); // movdqu [rsp+0x20], xmm0
    c.extend([0x48, 0x89, 0xC1, 0x48, 0x8D, 0x54, 0x24, 0x38]); // mov rcx, rax; lea rdx, [rsp+0x38]
    c.extend([0x48, 0xB8]);
    c.extend((after as u64).to_le_bytes());
    c.extend([0xFF, 0xD0]); // call rax
    c.extend([0xF3, 0x0F, 0x6F, 0x44, 0x24, 0x20]); // movdqu xmm0, [rsp+0x20]
    c.extend([0x48, 0x83, 0xC4, 0x30, 0x58, 0xC3]); // add rsp,0x30; pop rax; ret
    c
}

/// Our code on a fresh page near `near_to`, made executable.
fn place(near_to: usize, code: &[u8]) -> Result<usize> {
    if code.len() > 4096 {
        bail!("hook thunk too large");
    }
    let page = crate::tls::near(near_to, 0)?;
    // SAFETY: a fresh writable page of ours, 4096 bytes.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len()) };
    let mut old = 0;
    // SAFETY: our page.
    if unsafe { VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!("VirtualProtect(hook thunk) failed: {}", std::io::Error::last_os_error());
    }
    Ok(page as usize)
}

/// Writes `bytes` over the code at `at`.
///
/// # Safety
/// `at..at + bytes.len()` is mapped code no thread is running.
unsafe fn write_code(at: usize, bytes: &[u8]) -> Result<()> {
    let mut old = 0;
    // SAFETY: the caller's range.
    if unsafe { VirtualProtect(at as _, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        bail!("VirtualProtect(code) failed: {}", std::io::Error::last_os_error());
    }
    // SAFETY: writable now; see the caller's promise.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        VirtualProtect(at as _, bytes.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as _, bytes.len());
    }
    Ok(())
}

fn rel32(from_end: usize, to: usize) -> Result<[u8; 4]> {
    let rel = to as i64 - from_end as i64;
    match i32::try_from(rel) {
        Ok(r) => Ok(r.to_le_bytes()),
        Err(_) => bail!("hook thunk out of rel32 reach"),
    }
}

/// Redirects the `call target` at `site` to a thunk that runs `before`,
/// then `target`. Refuses (and changes nothing) unless the 5 bytes there
/// are that call.
///
/// # Safety
/// `site` is mapped title code that no thread runs yet.
pub unsafe fn redirect_call(site: usize, target: usize, before: Before) -> Result<()> {
    // SAFETY: the caller's mapped code.
    let found = unsafe { std::slice::from_raw_parts(site as *const u8, 5) };
    if !is_call_to(found, site, target) {
        bail!("bytes at {site:#x} are {found:02x?}, not a call to {target:#x}");
    }
    let thunk = place(site, &before_thunk(before as usize, &[], target))?;
    let mut call = vec![0xE8];
    call.extend(rel32(site + 5, thunk)?);
    // SAFETY: the caller's promise.
    unsafe { write_code(site, &call) }
}

/// Turns the function entry at `entry`, whose first bytes must be
/// `prologue` (whole instructions, position independent, at least 5
/// bytes), into a jump to a thunk that runs `before`, then the prologue,
/// then the function from `entry + prologue.len()`. Refuses (and changes
/// nothing) if the bytes differ.
///
/// # Safety
/// `entry` is mapped title code that no thread runs yet, and no code jumps
/// into the middle of the prologue.
pub unsafe fn hook_entry(entry: usize, prologue: &[u8], before: Before) -> Result<()> {
    if prologue.len() < 5 {
        bail!("a prologue of {} bytes has no room for a jump", prologue.len());
    }
    // SAFETY: the caller's mapped code.
    let found = unsafe { std::slice::from_raw_parts(entry as *const u8, prologue.len()) };
    if found != prologue {
        bail!("bytes at {entry:#x} are {found:02x?}, expected {prologue:02x?}");
    }
    let thunk = place(entry, &before_thunk(before as usize, prologue, entry + prologue.len()))?;
    let mut jump = vec![0xE9];
    jump.extend(rel32(entry + 5, thunk)?);
    jump.resize(prologue.len(), 0x90);
    // SAFETY: the caller's promise.
    unsafe { write_code(entry, &jump) }
}

/// The length of the whole instructions at the start of `code` that first make at least the 5
/// bytes of a jump, if each runs the same from a thunk ([`hook_entry`]'s prologue): pushes,
/// moves, `lea`s, arithmetic, compares and tests of registers and memory, `sub rsp`, SSE moves,
/// no-ops; nothing addressed from the instruction pointer, no branch. `None` otherwise.
pub fn prologue_len(code: &[u8]) -> Option<usize> {
    let mut at = 0;
    while at < 5 {
        at += insn_len(code.get(at..)?)?;
    }
    Some(at)
}

/// One instruction of [`prologue_len`]'s kinds: its length.
fn insn_len(c: &[u8]) -> Option<usize> {
    let mut i = 0;
    let wide = *c.first()? == 0x66;
    i += usize::from(wide);
    i += usize::from(matches!(c.get(i)?, 0x40..=0x4f));
    let op = *c.get(i)?;
    i += 1;
    let n = match op {
        // push r64, nop
        0x50..=0x57 | 0x90 => i,
        // add/or/and/sub/xor/cmp r/m,r and r,r/m; test; mov r/m,r and r,r/m; lea
        0x00..=0x03 | 0x08..=0x0b | 0x20..=0x23 | 0x28..=0x2b | 0x30..=0x33 | 0x38..=0x3b | 0x84 | 0x85 | 0x88..=0x8b | 0x8d => modrm(c, i)?,
        // group 1 with imm8; mov r/m8, imm8
        0x83 | 0xc6 => modrm(c, i)? + 1,
        // group 1 with imm32 (imm16 with 66); mov r/m, imm32
        0x81 | 0xc7 => modrm(c, i)? + if wide { 2 } else { 4 },
        0x0f => match *c.get(i)? {
            // movups/movupd, movaps/movapd, xorps, nop r/m
            0x10 | 0x11 | 0x28 | 0x29 | 0x57 | 0x1f => modrm(c, i + 1)?,
            _ => return None,
        },
        _ => return None,
    };
    (n <= c.len()).then_some(n)
}

/// The end of a ModRM operand (with SIB and displacement) starting at `i`; `None` for an address
/// from the instruction pointer.
fn modrm(c: &[u8], i: usize) -> Option<usize> {
    let m = *c.get(i)?;
    let (mode, rm) = (m >> 6, m & 7);
    let mut n = i + 1;
    if mode == 3 {
        return Some(n);
    }
    if rm == 4 {
        let sib = *c.get(n)?;
        n += 1;
        if mode == 0 && sib & 7 == 5 {
            n += 4;
        }
    } else if mode == 0 && rm == 5 {
        return None;
    }
    Some(n + [0, 1, 4, 0][usize::from(mode)])
}

/// Writes `new` over the code at `at` if the bytes there are `expected`
/// (refuses, changing nothing, otherwise; the error names what is there).
///
/// # Safety
/// `at` is mapped title code that no thread runs yet.
pub unsafe fn patch_bytes(at: usize, expected: &[u8], new: &[u8]) -> Result<()> {
    // SAFETY: the caller's mapped code.
    let found = unsafe { std::slice::from_raw_parts(at as *const u8, expected.len()) };
    if found != expected {
        bail!("bytes at {at:#x} are {found:02x?}, expected {expected:02x?}");
    }
    // SAFETY: the caller's promise.
    unsafe { write_code(at, new) }
}

/// The address of a stub that calls `after` (see the module); one per
/// routine, made once.
pub fn after_stub(after: After) -> Result<usize> {
    static MADE: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
    static NEAR: AtomicUsize = AtomicUsize::new(0);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, stub)) = made.iter().find(|m| m.0 == after as usize) {
        return Ok(stub);
    }
    // Anywhere does: the stub is reached by a return, not a rel32.
    let near_to = match NEAR.load(Ordering::Relaxed) {
        0 => after as usize,
        n => n,
    };
    let stub = place(near_to, &after_code(after as usize))?;
    NEAR.store(stub, Ordering::Relaxed);
    made.push((after as usize, stub));
    Ok(stub)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // One record per routine: the tests run in parallel and each clears its own.
    static SEEN: Mutex<Vec<Regs>> = Mutex::new(Vec::new());
    static TAKEN: Mutex<Vec<Regs>> = Mutex::new(Vec::new());
    static RETURNED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
    static STUB: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn target(a: u64, b: u64, c: u64, d: u64) -> u64 {
        a * 1000 + b * 100 + c * 10 + d
    }

    unsafe extern "C" fn record(regs: *mut Regs) {
        // SAFETY: the thunk's saved registers.
        let r = unsafe { *regs };
        SEEN.lock().unwrap().push(r);
    }

    thread_local! {
        static RETURNS: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn take_return(regs: *mut Regs) {
        // SAFETY: the thunk's saved registers.
        let r = unsafe { &mut *regs };
        TAKEN.lock().unwrap().push(*r);
        RETURNS.with(|s| s.borrow_mut().push(r.ret));
        r.ret = STUB.load(Ordering::Relaxed) as u64;
    }

    unsafe extern "C" fn returned(rax: u64, slot: *mut u64) {
        let ret = RETURNS.with(|s| s.borrow_mut().pop()).expect("a taken return");
        RETURNED.lock().unwrap().push((rax, ret));
        // SAFETY: the stub's slot.
        unsafe { *slot = ret };
    }

    /// Writable code of ours near `to`: `bytes` at its start.
    fn code_page(to: usize, bytes: &[u8]) -> usize {
        let page = crate::tls::near(to, 0).unwrap();
        // SAFETY: our fresh page.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), page, bytes.len()) };
        let mut old = 0;
        // SAFETY: our page.
        unsafe { VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut old) };
        page as usize
    }

    #[test]
    fn prologues_are_measured_by_whole_instructions() {
        // mov [rsp+8], rbx
        assert_eq!(prologue_len(&[0x48, 0x89, 0x5C, 0x24, 0x08, 0x57]), Some(5));
        // push rbx; sub rsp, 0x20
        assert_eq!(prologue_len(&[0x40, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xE8]), Some(6));
        // mov rax, rsp; mov [rax+8], rbx
        assert_eq!(prologue_len(&[0x48, 0x8B, 0xC4, 0x48, 0x89, 0x58, 0x08]), Some(7));
        // push r15..r12 (the lock hook's): three make 6
        assert_eq!(prologue_len(&[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]), Some(6));
        // mov r8, rcx; mov rcx, [rcx+0x10] (the unlock hook's)
        assert_eq!(prologue_len(&[0x49, 0x89, 0xC8, 0x48, 0x8B, 0x49, 0x10]), Some(7));
        // sub rsp, 0x1000 (imm32)
        assert_eq!(prologue_len(&[0x48, 0x81, 0xEC, 0, 0x10, 0, 0]), Some(7));
        // mov rax, rcx; cmp r8, 0x10
        assert_eq!(prologue_len(&[0x48, 0x8B, 0xC1, 0x49, 0x83, 0xF8, 0x10]), Some(7));
        // nop dword [rax+rax]
        assert_eq!(prologue_len(&[0x0F, 0x1F, 0x44, 0x00, 0x00]), Some(5));
        // lea rax, [rip+x]: from the instruction pointer
        assert_eq!(prologue_len(&[0x48, 0x8D, 0x05, 1, 2, 3, 4]), None);
        // sub rsp, 0x28; call: a branch within the 5 bytes
        assert_eq!(prologue_len(&[0x48, 0x83, 0xEC, 0x28, 0xE8, 0, 0, 0, 0]), None);
        // jmp
        assert_eq!(prologue_len(&[0xE9, 0, 0, 0, 0]), None);
        // cut short
        assert_eq!(prologue_len(&[0x48, 0x89, 0x5C, 0x24]), None);
    }

    #[test]
    fn a_call_is_recognised_by_its_bytes() {
        let site = 0x1_4000_1000usize;
        let target = 0x1_4000_1040usize;
        let mut code = vec![0xE8];
        code.extend(((target - site - 5) as i32).to_le_bytes());
        assert!(is_call_to(&code, site, target));
        assert!(!is_call_to(&code, site, target + 1));
        code[0] = 0xE9;
        assert!(!is_call_to(&code, site, target));
        assert!(!is_call_to(&code[..4], site, target));
    }

    #[test]
    fn a_redirected_call_runs_the_routine_then_the_target_with_the_same_registers() {
        let t = target as *const () as usize;
        // sub rsp,0x28; call target; add rsp,0x28; ret
        let mut code = vec![0x48, 0x83, 0xEC, 0x28, 0xE8, 0, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0xC3];
        let probe = crate::tls::near(t, 0).unwrap() as usize;
        code[5..9].copy_from_slice(&rel32(probe + 9, t).unwrap());
        // SAFETY: our fresh page.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), probe as *mut u8, code.len()) };
        let mut old = 0;
        // SAFETY: our page.
        unsafe { VirtualProtect(probe as _, 4096, PAGE_EXECUTE_READ, &mut old) };
        let site = probe + 4;
        let f: extern "C" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(probe) };
        // Wrong target: refused, nothing changed.
        // SAFETY: our page, not running.
        assert!(unsafe { redirect_call(site, t + 1, record) }.is_err());
        // SAFETY: our page, not running.
        unsafe { redirect_call(site, t, record) }.unwrap();
        SEEN.lock().unwrap().clear();
        assert_eq!(f(1, 2, 3, 4), 1234);
        assert_eq!(f(5, 6, 7, 8), 5678);
        let seen = SEEN.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert_eq!((seen[0].rcx, seen[0].rdx, seen[0].r8, seen[0].r9), (1, 2, 3, 4));
        assert_eq!(seen[0].ret as usize, site + 5);
        assert_eq!((seen[1].rcx, seen[1].r9), (5, 8));
    }

    #[test]
    fn a_routine_sees_the_callers_rsi_and_rsi_is_kept() {
        let t = target as *const () as usize;
        // push rsi; sub rsp,0x20; mov esi,0x5eed; call target; add eax,esi;
        // add rsp,0x20; pop rsi; ret
        let mut code = vec![0x56, 0x48, 0x83, 0xEC, 0x20, 0xBE, 0xED, 0x5E, 0, 0, 0xE8, 0, 0, 0, 0];
        code.extend([0x01, 0xF0, 0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3]);
        let probe = crate::tls::near(t, 0).unwrap() as usize;
        code[11..15].copy_from_slice(&rel32(probe + 15, t).unwrap());
        // SAFETY: our fresh page.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), probe as *mut u8, code.len()) };
        let mut old = 0;
        // SAFETY: our page.
        unsafe { VirtualProtect(probe as _, 4096, PAGE_EXECUTE_READ, &mut old) };
        // SAFETY: our page, not running.
        unsafe { redirect_call(probe + 10, t, record_rsi) }.unwrap();
        let f: extern "C" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(probe) };
        assert_eq!(f(1, 2, 3, 4), 1234 + 0x5eed);
        assert!(RSI.lock().unwrap().contains(&0x5eed));
    }

    static RSI: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    unsafe extern "C" fn record_rsi(regs: *mut Regs) {
        // SAFETY: the thunk's saved registers.
        RSI.lock().unwrap().push(unsafe { (*regs).rsi });
    }

    #[test]
    fn an_entry_hook_sees_the_arguments_and_the_return() {
        // push rsi; push rdi; push rbx; sub rsp,0x20 | lea rax,[rcx+rdx] |
        // add rsp,0x20; pop rbx; pop rdi; pop rsi; ret
        let prologue = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];
        let mut code = prologue.to_vec();
        code.extend([0x48, 0x8D, 0x04, 0x11, 0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E, 0xC3]);
        let entry = code_page(record as *const () as usize, &code);
        STUB.store(after_stub(returned).unwrap(), Ordering::Relaxed);
        // SAFETY: our page, not running.
        assert!(unsafe { hook_entry(entry, &[0x55, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20], take_return) }.is_err());
        // SAFETY: as above: refused, so the bytes are as they were.
        assert_eq!(unsafe { std::slice::from_raw_parts(entry as *const u8, 7) }, &prologue);
        // SAFETY: our page, not running.
        unsafe { hook_entry(entry, &prologue, take_return) }.unwrap();
        let f: extern "C" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(entry) };
        TAKEN.lock().unwrap().clear();
        RETURNED.lock().unwrap().clear();
        assert_eq!(f(40, 2), 42);
        assert_eq!(f(7, 8), 15);
        let seen = TAKEN.lock().unwrap().clone();
        assert_eq!((seen[0].rcx, seen[0].rdx), (40, 2));
        let back = RETURNED.lock().unwrap().clone();
        assert_eq!(back.iter().map(|b| b.0).collect::<Vec<_>>(), [42, 15]);
        assert_eq!(back[0].1, seen[0].ret);
    }
}
