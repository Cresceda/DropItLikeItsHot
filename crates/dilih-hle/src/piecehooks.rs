//! (`DILIH_STREAM_PIECES=count|1`) The title's creation and release of buffer
//! objects, told to `dilih_gpu::pieces` for those whose memory lies in the
//! streaming pager's windows.
//!
//! After larp (a VIctory fork), apps/larp/src/pieces.rs:117-170 and its table
//! crates/larp-game/src/hooks.rs:1185-1191 and :1502-1507, GPL-3.0-or-later:
//! larp replaces `gbuf_create_resource` whole and rewrites 13 loads so the title
//! binds its pieces' addresses; here both functions only get an entry hook (the
//! title's code runs as it is) and the GPU side sizes its copies by them.
//!
//! - `gbuf_create_resource(buf, init) -> bool` (title+0x6dc20; push r15, r14,
//!   rsi): at its return, a success's object holds its memory at +0x18, its
//!   count at +8 and stride at +0xC (low 12 bits).
//! - `gbuf_release(buf)` (title+0x4fafdb0; push rsi; sub rsp, 0x40).
//!
//! Retail build only; both entries' bytes compared first, the release hooked
//! before the creation.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use dilih_loader::callhook::{self, Regs};

const CREATE: usize = 0x0006_dc20;
const CREATE_PROLOGUE: [u8; 5] = [0x41, 0x57, 0x41, 0x56, 0x56];
const RELEASE: usize = 0x04fa_fdb0;
const RELEASE_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 0x40];
const WINDOW_A: usize = 0x09e1_dac0;
const WINDOW_SIZE: usize = 0x09e1_dac8;
const WINDOW_B: usize = 0x09e1_dad0;

static BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Creations under way on this thread: the return address, the object.
    static TAKEN: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether `at` may be read as an object (canonical, aligned).
fn object_ok(at: u64) -> bool {
    at >= 0x1_0000 && at >> 47 == 0 && at & 7 == 0
}

/// The GPU range of a buffer object whose memory lies in the pager's windows.
///
/// # Safety
/// `object` is a live buffer object; `base` the title's image.
unsafe fn streamed_range(base: usize, object: usize) -> Option<(u64, u64)> {
    // SAFETY: the title's globals and the caller's object, at the offsets in the module's doc.
    let (a, size, b, memory, count, stride) = unsafe {
        let g = |rva: usize| ((base + rva) as *const usize).read_volatile();
        let o = object as *const u8;
        (
            g(WINDOW_A),
            g(WINDOW_SIZE),
            g(WINDOW_B),
            o.add(0x18).cast::<u64>().read_unaligned() as usize,
            o.add(8).cast::<u32>().read_unaligned(),
            o.add(0xC).cast::<u16>().read_unaligned() & 0xFFF,
        )
    };
    let len = u64::from(count) * u64::from(stride);
    let inside = |w: usize| w != 0 && memory >= w && memory - w < size;
    if len == 0 || !(inside(a) || inside(b)) {
        return None;
    }
    dilih_gpu::finals::windows(a, size, b);
    Some((dilih_gpu::finals::bound(memory) as u64, len))
}

unsafe extern "C" fn create_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers; `ret` is the return address.
    let regs = unsafe { &mut *regs };
    TAKEN.with(|t| t.borrow_mut().push((regs.ret, regs.rcx)));
    regs.ret = AFTER.load(Relaxed) as u64;
}

unsafe extern "C" fn create_returned(rax: u64, slot: *mut u64) {
    let Some((ret, object)) = TAKEN.with(|t| t.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the stub's slot for the return address.
    unsafe { *slot = ret };
    if rax & 0xFF == 0 || !object_ok(object) {
        return;
    }
    // SAFETY: the object the title passed, alive after its creation.
    if let Some((at, len)) = unsafe { streamed_range(BASE.load(Relaxed), object as usize) } {
        dilih_gpu::pieces::created(object as usize, at, len);
    }
}

unsafe extern "C" fn release_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    dilih_gpu::pieces::ended(unsafe { (*regs).rcx } as usize);
}

/// Places both hooks when `DILIH_STREAM_PIECES` is set. `retail`: the image is
/// the retail build the table is for.
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub unsafe fn install(base: usize, retail: bool) {
    if !dilih_gpu::pieces::on() {
        return;
    }
    if !retail {
        tracing::warn!("DILIH_STREAM_PIECES: not the retail build its table is for; nothing hooked, windows as before");
        return;
    }
    let Ok(after) = callhook::after_stub(create_returned) else {
        tracing::warn!("DILIH_STREAM_PIECES: no stub; nothing hooked, windows as before");
        return;
    };
    AFTER.store(after, Relaxed);
    BASE.store(base, Relaxed);
    // SAFETY: the caller's; `hook_entry` compares the bytes and changes nothing if they differ.
    if let Err(e) = unsafe { callhook::hook_entry(base + RELEASE, &RELEASE_PROLOGUE, release_entered) } {
        tracing::warn!(error = %e, "DILIH_STREAM_PIECES: gbuf_release (title+0x4fafdb0) not hooked; nothing hooked, windows as before");
        return;
    }
    // SAFETY: as above.
    if let Err(e) = unsafe { callhook::hook_entry(base + CREATE, &CREATE_PROLOGUE, create_entered) } {
        // The release's hook alone finds no piece and does nothing.
        tracing::warn!(error = %e, "DILIH_STREAM_PIECES: gbuf_create_resource (title+0x6dc20) not hooked; windows as before");
        return;
    }
    tracing::info!("DILIH_STREAM_PIECES: buffer objects in streamed memory followed from creation to release");
    let _ = std::thread::Builder::new().name("stream pieces line".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            dilih_gpu::pieces::line(5.0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_objects_in_the_windows_are_streamed() {
        // A stand-in image holding the three globals, and two objects.
        let mut image = vec![0u64; (WINDOW_B + 8) / 8];
        let base = image.as_mut_ptr() as usize;
        image[WINDOW_A / 8] = 0x1_0000_0000;
        image[WINDOW_SIZE / 8] = 0x1000_0000;
        image[WINDOW_B / 8] = 0x2_0000_0000;
        let mut object = [0u8; 0x40];
        object[8..12].copy_from_slice(&100u32.to_le_bytes());
        object[0xC..0xE].copy_from_slice(&(0x3000u16 | 16).to_le_bytes());
        object[0x18..0x20].copy_from_slice(&0x1_0000_1000u64.to_le_bytes());
        // SAFETY: our stand-ins, laid out as the title's.
        assert_eq!(unsafe { streamed_range(base, object.as_ptr() as usize) }, Some((0x2_0000_1000, 1600)));
        object[0x18..0x20].copy_from_slice(&0x5_0000_0000u64.to_le_bytes());
        // SAFETY: as above.
        assert_eq!(unsafe { streamed_range(base, object.as_ptr() as usize) }, None);
        assert!(CREATE_PROLOGUE.len() >= 5 && RELEASE_PROLOGUE.len() >= 5);
    }
}
