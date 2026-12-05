//! (`DILIH_CARD_MIPS=count|1`, `dilih_gpu::cardmips`) The storage side of streamed levels kept on the card:
//! each file read is named by its content and told to the layer with where the title sees its destination;
//! a read of a level set served from the card is not made (the request completes at once, nothing written,
//! nothing told written), and kept here to be made later should the level set not fit after all. With `=2`
//! a level set's first pass is written into a buffer of the layer's at its place in the unit
//! ([`execute_into`]: nothing of title memory opened, noted or compared for it, `DILIH_DSTORAGE_SAME` left
//! out), then told written at the title's destination as any storage write is; the layer reads the buffer
//! where it would read that memory.
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/mips.rs:705 (`wants_reads`: no storage read for a
//! change answered from the store), :725 and :929-979 (`read_into`, `destination`, `landed`: a read's
//! destination is the layer's buffer) and apps/larp/src/mips.rs:31-52 (the title's CPU readers of texels),
//! GPL-3.0-or-later.
//!
//! **The CPU's texels.** Hooked at their entries (the bytes checked first; a mismatch leaves `=1` counting
//! only): `tex_hashed_texture_readback_once_q` 0x140123730, the one streamed texture the title's CPU reads
//! (larp's `cpu_read`; its texture from the title's global 0x1488d2b48), and as a net the level-0 block
//! reader `tex_bc_readback_sync_level0_q` 0x1456e1990 (rcx the texture) and the colour ramp's call of
//! `tex_cpu_address_of_q` at 0x14077a75d (rcx the memory). The unit under the texture's memory (+0x18) is
//! never named, and its reads not made are made first.

use std::any::Any;
use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use dilih_loader::callhook::{self, Regs};

use super::{BCPACK, File, HRESULT, Instance, MEMORY_SOURCE, PAGE_DESTINATION, Request, ZLIB};

/// A read not made: the request as the title made it, and the pages its list named then.
struct Saved {
    request: Request,
    pages: Vec<usize>,
}

// SAFETY: the request names the title's file object (open while the title reads from it) and pages of the
// pool; nothing in it is tied to a thread.
unsafe impl Send for Saved {}

thread_local! {
    /// This thread makes reads not made: they run.
    static MAKING: Cell<bool> = const { Cell::new(false) };
}

/// Where a request goes.
pub(super) enum Routed {
    Run,
    /// Not made: its level set is served from the card.
    Skip,
    /// (`=2`) Into a buffer of the layer's, not title memory ([`execute_into`]).
    Into(IntoBuffer),
}

pub(super) struct IntoBuffer {
    buffer: std::sync::Arc<dilih_gpu::cardmips::Buffer>,
    offset: usize,
    pages: Vec<usize>,
}

/// Where `request` goes: as always, not at all (served from the card), or into a buffer.
pub(super) fn route(request: &Request) -> Routed {
    if !dilih_gpu::cardmips::any() || MAKING.get() {
        return Routed::Run;
    }
    let options = request.options;
    if options & MEMORY_SOURCE != 0 || request.source.is_null() || request.destination.is_null() {
        return Routed::Run;
    }
    let size = if options & (ZLIB | BCPACK) == 0 { request.source_size } else { request.destination_size } as usize;
    let (shown, pages) = if options & PAGE_DESTINATION != 0 {
        let offset = (request.page_offset & 0xffff) as usize;
        let pages = super::read_list(request.destination.cast(), offset, size);
        (super::super::xmem::shown_at(&pages, offset, size), pages)
    } else {
        (vec![(request.destination as usize, size)], Vec::new())
    };
    // SAFETY: a file object we created; the title keeps it open.
    let file = unsafe { &*request.source.cast::<Instance<File>>() }.state.id;
    let key = dilih_gpu::cardmips::content_key(
        file,
        request.offset,
        request.source_size,
        options & (ZLIB | BCPACK),
        request.destination_size,
        request.intermediate_size,
    );
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| dilih_gpu::cardmips::set_materialize(make));
    let one_view = shown.len() == 1;
    let saved_request = *request;
    let saved_pages = pages.clone();
    let (route, earlier) = dilih_gpu::cardmips::read(&shown, key, size as u64, one_view, move || -> Box<dyn Any + Send> {
        Box::new(Saved { request: saved_request, pages: saved_pages })
    });
    make(earlier);
    match route {
        dilih_gpu::cardmips::Route::Run => Routed::Run,
        dilih_gpu::cardmips::Route::Skip => Routed::Skip,
        dilih_gpu::cardmips::Route::Into { buffer, offset } => Routed::Into(IntoBuffer { buffer, offset, pages }),
    }
}

thread_local! {
    /// This thread writes a request into a buffer of the layer's: nothing of title memory is opened, noted
    /// or compared for it.
    static INTO: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread writes into a buffer of the layer's ([`execute_into`]).
pub(super) fn into_buffer() -> bool {
    INTO.get()
}

/// Runs `request` into its unit's buffer, then tells the write as one to the title's destination.
pub(super) fn execute_into(request: &Request, into: &IntoBuffer) -> Result<(), HRESULT> {
    let size = if request.options & (ZLIB | BCPACK) == 0 { request.source_size } else { request.destination_size } as usize;
    let mut r = *request;
    // SAFETY: the layer checked `offset + size` lies in the buffer.
    r.destination = unsafe { into.buffer.ptr().add(into.offset) }.cast();
    r.options &= !PAGE_DESTINATION;
    r.page_offset = 0;
    INTO.set(true);
    let result = super::execute_inner(&r);
    INTO.set(false);
    into.buffer.landed();
    if result.is_ok() {
        if request.options & PAGE_DESTINATION != 0 {
            super::super::xmem::pages_written(&into.pages, (request.page_offset & 0xffff) as usize, size);
        } else if super::super::xmem::stream_notice() {
            dilih_gpu::kernel_will_write(request.destination as usize, size);
        } else {
            dilih_gpu::title_memory_written(request.destination as usize, size, false);
        }
    }
    result
}

/// Makes reads not made, here and now, as the workers would have (written and told written).
fn make(saved: Vec<Box<dyn Any + Send>>) {
    for s in saved {
        let Ok(s) = s.downcast::<Saved>() else { continue };
        let mut r = s.request;
        if r.options & PAGE_DESTINATION != 0 {
            r.destination = s.pages.as_ptr().cast_mut().cast();
        }
        r.name = std::ptr::null();
        MAKING.set(true);
        let result = super::execute(&r);
        MAKING.set(false);
        if let Err(hr) = result {
            tracing::warn!(
                hr = format_args!("{:#010x}", hr as u32),
                offset = r.offset,
                size = r.destination_size,
                "DILIH_CARD_MIPS: a read not made failed when made later: that level set shows what its memory held"
            );
        }
    }
}

// ---- The title's CPU readers of texels ----

/// RVAs (preferred base 0x140000000) and what must be there (larp crates/larp-game/src/mips.rs:319-375).
const READBACK_ONCE: usize = 0x12_3730;
/// push r15, r14, r12, rsi, rdi, rbp, rbx.
const READBACK_ONCE_PROLOGUE: [u8; 10] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
/// The title's global that holds the texture the reader found.
const READBACK_TEXTURE: usize = 0x8D4_2B48;
const LEVEL0: usize = 0x56E_1990;
/// push rsi, rdi; sub rsp, 28h.
const LEVEL0_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
const RAMP_SITE: usize = 0x77_A75D;
const CPU_ADDRESS_OF: usize = 0x4FD_2940;
/// A title texture's memory field.
const MEMORY: usize = 0x18;

static BASE: AtomicUsize = AtomicUsize::new(0);

/// The memory of the title texture at `texture` (0: none).
fn memory_of(texture: usize) -> usize {
    if texture == 0 {
        return 0;
    }
    // SAFETY: a live title texture, which the hooked function reads itself.
    unsafe { ((texture + MEMORY) as *const usize).read_unaligned() }
}

unsafe extern "C" fn readback_entered(_: *mut Regs) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the title's global, in its image.
        let texture = unsafe { ((BASE.load(Relaxed) + READBACK_TEXTURE) as *const usize).read() };
        dilih_gpu::cardmips::cpu_reads(memory_of(texture));
    });
}

unsafe extern "C" fn level0_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let texture = unsafe { (*regs).rcx } as usize;
    let _ = std::panic::catch_unwind(|| dilih_gpu::cardmips::cpu_reads(memory_of(texture)));
}

unsafe extern "C" fn ramp_entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let memory = unsafe { (*regs).rcx } as usize;
    let _ = std::panic::catch_unwind(|| dilih_gpu::cardmips::cpu_reads(memory));
}

/// Hooks the CPU readers when the switch is set; any that does not go in leaves `=1` counting only.
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub(crate) unsafe fn install(base: usize) {
    if !dilih_gpu::cardmips::any() {
        return;
    }
    BASE.store(base, Relaxed);
    let hooked = [
        // SAFETY: the caller's promise; `hook_entry` checks the prologue.
        ("readback_once 0x140123730", unsafe { callhook::hook_entry(base + READBACK_ONCE, &READBACK_ONCE_PROLOGUE, readback_entered) }),
        // SAFETY: as above.
        ("bc_readback_sync_level0 0x1456e1990", unsafe { callhook::hook_entry(base + LEVEL0, &LEVEL0_PROLOGUE, level0_entered) }),
        // SAFETY: as above; `redirect_call` checks the call.
        ("colour ramp's cpu_address_of call 0x14077a75d", unsafe { callhook::redirect_call(base + RAMP_SITE, base + CPU_ADDRESS_OF, ramp_entered) }),
    ];
    for (what, result) in hooked {
        match result {
            Ok(()) => tracing::info!("DILIH_CARD_MIPS: CPU texel reader {what} hooked"),
            Err(e) => {
                tracing::warn!(error = %e, "DILIH_CARD_MIPS: CPU texel reader {what} not hooked: the bytes differ (another build?)");
                dilih_gpu::cardmips::disarm(what);
            }
        }
    }
}
