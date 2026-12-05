//! (`DILIH_RT_ARENA_RESERVE=count|1`) The two title functions every block of ray-tracing
//! structure memory comes from and goes back through, hooked at their entries, so that
//! `dilih_gpu::rtarena` sees each block.
//!
//! After larp (a VIctory fork), apps/larp/src/hooks.rs:1510-1580 and
//! crates/larp-game/src/hooks.rs:1122-1140 and :1575-1577 (the functions, their addresses
//! and entry bytes in this build), GPL-3.0-or-later. Build 1.0.2.1 only (`hook_entry`
//! compares each entry's bytes first, and nothing is armed unless both are placed).

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use dilih_loader::callhook::{self, Regs};

/// `xmem_alloc_wc_256_or_break(size) -> address`: sub rsp, 0x28; mov dl, 1 (then a call that
/// cannot be displaced).
const ALLOC: usize = 0x056a_bf90;
const ALLOC_PROLOGUE: [u8; 6] = [0x48, 0x83, 0xEC, 0x28, 0xB2, 0x01];
/// `xmem_free_bvh(address)`: push rsi; sub rsp, 0x20.
const FREE: usize = 0x00bf_afb0;
const FREE_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 0x20];

static AFTER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Taken at the alloc's entry: the return address, the size.
    static TAKEN: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

unsafe extern "C" fn alloc_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers; `ret` is the return address.
    let regs = unsafe { &mut *regs };
    TAKEN.with(|t| t.borrow_mut().push((regs.ret, regs.rcx)));
    regs.ret = AFTER.load(Relaxed) as u64;
}

/// The alloc returned `rax`: the block noted (`=1`: its pages decommitted) before its caller has it.
unsafe extern "C" fn alloc_returned(rax: u64, slot: *mut u64) {
    let Some((ret, size)) = TAKEN.with(|t| t.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the stub's slot for the return address.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(|| dilih_gpu::rtarena::allocated(rax as usize, size as usize, ret as usize));
}

/// The free is entered: a block of ours is committed again before the heap has it back.
unsafe extern "C" fn free_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let at = unsafe { (*regs).rcx };
    let _ = std::panic::catch_unwind(|| dilih_gpu::rtarena::freeing(at as usize));
}

/// Hooks both entries when the switch is on. The free goes first: alone it finds no block it
/// knows and does nothing.
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub(crate) unsafe fn install(base: usize) {
    if dilih_gpu::rtarena::mode() == dilih_gpu::rtarena::Mode::Off {
        return;
    }
    let Ok(after) = callhook::after_stub(alloc_returned) else {
        tracing::warn!("DILIH_RT_ARENA_RESERVE: no stub; the structure memory stays committed");
        return;
    };
    AFTER.store(after, Relaxed);
    // SAFETY: the caller's promise; `hook_entry` checks the prologue and changes nothing if it differs.
    if let Err(e) = unsafe { callhook::hook_entry(base + FREE, &FREE_PROLOGUE, free_entered) } {
        tracing::warn!(error = %e, "DILIH_RT_ARENA_RESERVE: xmem_free_bvh (title+0xbfafb0) not hooked (another build?): off");
        return;
    }
    // SAFETY: as above.
    if let Err(e) = unsafe { callhook::hook_entry(base + ALLOC, &ALLOC_PROLOGUE, alloc_entered) } {
        tracing::warn!(error = %e, "DILIH_RT_ARENA_RESERVE: xmem_alloc_wc_256_or_break (title+0x56abf90) not hooked (another build?): off");
        return;
    }
    tracing::info!(mode = ?dilih_gpu::rtarena::mode(), "DILIH_RT_ARENA_RESERVE: the RT structure memory's alloc and free hooked");
}
