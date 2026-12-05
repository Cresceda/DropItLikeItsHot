//! (`DILIH_WC_HEAP_ON_DEMAND=1`) The write-combined heap's allocator entries
//! hooked, so that `dilih_gpu::wcdemand` commits what it hands out.
//!
//! Ported from larp (a VIctory fork), apps/larp/src/hooks.rs:50-74 and
//! :100-140, crates/larp-game/src/hooks.rs:1533-1541, GPL-3.0-or-later.
//! Build 1.0.2.1 only (`hook_entry` compares each entry's bytes first, and
//! nothing is armed unless both are placed).

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use dilih_loader::callhook::{self, Regs};

/// `g_mem_wc_heap_allocator`, the heap's allocator object.
const ALLOCATOR: usize = 0x071c_2808;
/// `xmem_extheap_alloc_vfn(allocator, size, align) -> address` (0: no room):
/// push r14; push rsi; push rdi; push rbx; sub rsp, 0x28.
const ALLOC: usize = 0x0221_a620;
const ALLOC_PROLOGUE: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28];
/// `xmem_extheap_free_vfn(allocator, address)`: push rsi; push rdi; push rbx;
/// sub rsp, 0x20.
const FREE: usize = 0x053e_a000;
const FREE_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];

static AFTER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Taken at the alloc's entry: the return address, the allocator, the size.
    static TAKEN: std::cell::RefCell<Vec<(u64, u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

unsafe extern "C" fn alloc_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers; `ret` is the return address.
    let regs = unsafe { &mut *regs };
    // (The heap keeps lengths in 32 bits.)
    TAKEN.with(|t| t.borrow_mut().push((regs.ret, regs.rcx, regs.rdx & 0xffff_ffff)));
    regs.ret = AFTER.load(Relaxed) as u64;
}

/// The alloc returned `rax`: its pages committed before its caller has it.
unsafe extern "C" fn alloc_returned(rax: u64, slot: *mut u64) {
    let Some((ret, allocator, size)) = TAKEN.with(|t| t.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the stub's slot for the return address.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(|| dilih_gpu::wcdemand::allocated(allocator as usize, rax as usize, size as usize));
}

/// The free is entered: the pages only this allocation holds go (later),
/// before the allocator hears of it.
unsafe extern "C" fn free_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let (allocator, at) = unsafe { ((*regs).rcx, (*regs).rdx) };
    let _ = std::panic::catch_unwind(|| dilih_gpu::wcdemand::freeing(allocator as usize, at as usize));
}

/// Hooks both entries when the switch is on, and arms the heap's on-demand
/// commit only if both are placed. The free goes first: alone it gives
/// nothing back that the alloc did not commit.
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub(crate) unsafe fn install(base: usize) {
    if !dilih_gpu::wcdemand::on() {
        return;
    }
    let Ok(after) = callhook::after_stub(alloc_returned) else {
        tracing::warn!("DILIH_WC_HEAP_ON_DEMAND: no stub; the heap stays the title's own commit");
        return;
    };
    AFTER.store(after, Relaxed);
    // SAFETY: the caller's promise; `hook_entry` checks the prologue and changes nothing if it differs.
    if let Err(e) = unsafe { callhook::hook_entry(base + FREE, &FREE_PROLOGUE, free_entered) } {
        tracing::warn!(error = %e, "DILIH_WC_HEAP_ON_DEMAND: xmem_extheap_free_vfn (title+0x53ea000) not hooked (another build?): the heap stays the title's own commit");
        return;
    }
    // SAFETY: as above.
    if let Err(e) = unsafe { callhook::hook_entry(base + ALLOC, &ALLOC_PROLOGUE, alloc_entered) } {
        // The free's hook alone finds no allocation it knows and does nothing.
        tracing::warn!(error = %e, "DILIH_WC_HEAP_ON_DEMAND: xmem_extheap_alloc_vfn (title+0x221a620) not hooked (another build?): the heap stays the title's own commit");
        return;
    }
    dilih_gpu::wcdemand::arm(base + ALLOCATOR);
    tracing::info!(
        allocator = format_args!("{:#x}", base + ALLOCATOR),
        "DILIH_WC_HEAP_ON_DEMAND: the write-combined heap's alloc and free hooked; it is reserved and committed as allocated"
    );
}
