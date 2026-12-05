//! The entry hooks of `DILIH_WRITE_HOOKS` (`dilih_gpu::writehooks` keeps their books), and the
//! start of `DILIH_WRITER_SAMPLE`'s lines.
//!
//! Nothing of the title's code is known ahead: each entry's first instructions are read in the
//! mapped image at the start and measured (`callhook::prologue_len`); an entry whose prologue is
//! not of the kinds a thunk can run, or that the image's unwind table places inside a function
//! rather than at its start, is left alone, said so. The hook takes the function's return (as the
//! lock hook does), so its end is known too.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

use dilih_loader::callhook::{self, Regs};

const PREFERRED: usize = 0x1_4000_0000;

static AFTER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The real return addresses of hooked calls under way on this thread.
    static RETURNS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn entered<const I: usize>(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers; `ret` is the return address, which the stub takes.
    let regs = unsafe { &mut *regs };
    RETURNS.with(|r| r.borrow_mut().push(regs.ret));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
    let args = [regs.rcx, regs.rdx, regs.r8, regs.r9];
    let _ = std::panic::catch_unwind(|| dilih_gpu::writehooks::entered(I, args));
}

unsafe extern "C" fn returned(_rax: u64, slot: *mut u64) {
    let Some(ret) = RETURNS.with(|r| r.borrow_mut().pop()) else {
        // Nowhere to return to: cannot happen (each stub return was pushed).
        std::process::abort();
    };
    // SAFETY: the stub's slot for the return address.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(dilih_gpu::writehooks::returned);
}

const ENTERED: [callhook::Before; dilih_gpu::writehooks::MOST] = [
    entered::<0>,
    entered::<1>,
    entered::<2>,
    entered::<3>,
    entered::<4>,
    entered::<5>,
    entered::<6>,
    entered::<7>,
    entered::<8>,
    entered::<9>,
    entered::<10>,
    entered::<11>,
    entered::<12>,
    entered::<13>,
    entered::<14>,
    entered::<15>,
];

/// The image's size from its headers.
///
/// # Safety
/// `base` is a mapped PE image.
unsafe fn image_size(base: usize) -> usize {
    // SAFETY: the DOS header's e_lfanew, then SizeOfImage at +0x50 of the NT headers.
    unsafe {
        let lfanew = ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((base + lfanew + 0x50) as *const u32).read_unaligned() as usize
    }
}

/// Where the unwind table puts `at`: the start of its function if it has an entry there.
fn function_start(at: usize) -> Option<usize> {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
    let mut base = 0;
    // SAFETY: a plain lookup in the process's registered tables.
    let entry = unsafe { RtlLookupFunctionEntry(at as u64, &mut base, std::ptr::null_mut()) };
    // SAFETY: the system's entry, the image mapped.
    (!entry.is_null()).then(|| (base + u64::from(unsafe { (*entry).BeginAddress })) as usize)
}

/// Installs the hooks `DILIH_WRITE_HOOKS` names and starts the 10 s lines.
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub unsafe fn install(base: usize) {
    dilih_gpu::writersample::start();
    let specs = dilih_gpu::writehooks::specs();
    if specs.is_empty() {
        return;
    }
    let stub = match callhook::after_stub(returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "DILIH_WRITE_HOOKS: no return stub; no hooks");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    // SAFETY: the caller's mapped image.
    let size = unsafe { image_size(base) };
    for (i, spec) in specs.iter().enumerate() {
        let name = format!("{:#x}", spec.rva + PREFERRED);
        let entry = base + spec.rva;
        let refuse = |why: &str| {
            tracing::warn!(hook = %name, "DILIH_WRITE_HOOKS: not hooked: {why}");
            dilih_gpu::writehooks::installed(i, false);
        };
        if spec.rva + 16 > size {
            refuse("outside the image");
            continue;
        }
        match function_start(entry) {
            Some(start) if start != entry => {
                refuse(&format!("inside the function at {:#x}, not at a function's start", start - base + PREFERRED));
                continue;
            }
            _ => {}
        }
        // SAFETY: inside the mapped image (checked above).
        let code = unsafe { std::slice::from_raw_parts(entry as *const u8, 16) }.to_vec();
        let Some(n) = callhook::prologue_len(&code) else {
            refuse("its first instructions are not of the kinds a thunk can run (an address from the instruction pointer, a branch, or one not known)");
            continue;
        };
        // SAFETY: the caller's promise; `hook_entry` checks the prologue again.
        match unsafe { callhook::hook_entry(entry, &code[..n], ENTERED[i]) } {
            Ok(()) => {
                tracing::info!(hook = %name, prologue = n, mark = ?spec.mark, "DILIH_WRITE_HOOKS: hooked");
                dilih_gpu::writehooks::installed(i, true);
            }
            Err(e) => refuse(&format!("{e}")),
        }
    }
}
