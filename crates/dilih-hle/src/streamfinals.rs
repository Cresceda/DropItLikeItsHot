//! (`DILIH_STREAM_FINALS=1`) The title's placement and releases of streamed
//! chunks, told to `dilih_gpu::finals`: a placed physical chunk is final until
//! its release, and host copies take it once.
//!
//! Ported from larp (a VIctory fork), apps/larp/src/hooks.rs:224-301 and
//! :349-415, with its table crates/larp-game/src/hooks.rs:1283-1305,
//! GPL-3.0-or-later (its vertex-copy fills, which only its pieces need, are
//! not ported).
//!
//! - `xmem_pager_writeback_ranges_if_unaliased_q(map)` (title+0x50f75c0), the
//!   end of every place function: replaced by [`chunks_placed`]. The title's
//!   does nothing on the PC but write cache lines back when the windows are one.
//! - `xmem_stream_free_single_chunk_q(address, size, is_physical)`
//!   (title+0x4f8eb60) and `xmem_resource_map_release_q(manager, map)`
//!   (title+0x4f8ea40): an entry hook each ends what is final before the
//!   function gives the memory back.
//!
//! Independent of `DILIH_PAGER_ARENA` (window A addresses are moved to window
//! B as the title's own conversions do; with the arena they are one). Retail
//! build only; every entry's bytes are compared first, and the releases are
//! hooked before the placement: without them nothing is made final.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use dilih_loader::callhook::{self, Regs};

/// `mov rax, [rip + disp]` (window A's base), then a compare with window B's.
const PLACE: usize = 0x050f_75c0;
const PLACE_PROLOGUE: [u8; 7] = [0x48, 0x8B, 0x05, 0xF9, 0x64, 0xD2, 0x04];
/// `sub rsp, 0x98`.
const RELEASE: usize = 0x04f8_eb60;
const RELEASE_PROLOGUE: [u8; 7] = [0x48, 0x81, 0xEC, 0x98, 0x00, 0x00, 0x00];
/// Five pushes (r15, r14, rsi, rdi, rbx).
const RELEASE_MAP: usize = 0x04f8_ea40;
const RELEASE_MAP_PROLOGUE: [u8; 7] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53];
/// The pager's window A base, the windows' size, window B's base (u64 each).
const WINDOW_A: usize = 0x09e1_dac0;
const WINDOW_SIZE: usize = 0x09e1_dac8;
const WINDOW_B: usize = 0x09e1_dad0;

static BASE: AtomicUsize = AtomicUsize::new(0);

/// The title's windows now, told to the registry.
fn windows() {
    let base = BASE.load(Relaxed);
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |rva: usize| unsafe { ((base + rva) as *const usize).read_volatile() };
    dilih_gpu::finals::windows(read(WINDOW_A), read(WINDOW_SIZE), read(WINDOW_B));
}

/// A resource map's physical chunks: (destination, size) of each.
///
/// # Safety
/// `map` is a resource map the title passed, alive for the call.
unsafe fn physical_chunks(map: *const u8) -> Vec<(usize, usize)> {
    // SAFETY: the header and the chunks it counts.
    unsafe {
        let (virtuals, physicals) = (usize::from(map.read()), usize::from(map.add(1).read()));
        (virtuals..virtuals + physicals)
            .map(|i| {
                let chunk = map.add(16 + 24 * i).cast::<u64>();
                (chunk.add(1).read_unaligned() as usize, chunk.add(2).read_unaligned() as usize)
            })
            .collect()
    }
}

/// In place of `xmem_pager_writeback_ranges_if_unaliased_q(map)`: the map's
/// physical chunks are final (at their window-B addresses).
extern "system" fn chunks_placed(map: *const u8) {
    if map.is_null() {
        return;
    }
    windows();
    // SAFETY: the map the title passed, alive for this call.
    for (at, size) in unsafe { physical_chunks(map) } {
        if at != 0 && size != 0 {
            let start = dilih_gpu::finals::bound(at);
            dilih_gpu::finals::placed(start, start.saturating_add(size));
        }
    }
}

/// `xmem_stream_free_single_chunk_q(address, size, is_physical)` is entered.
unsafe extern "C" fn chunk_released(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let (at, size, physical) = unsafe { ((*regs).rcx as usize, (*regs).rdx as usize, (*regs).r8 & 0xFF) };
    if physical != 0 {
        windows();
        dilih_gpu::finals::released(dilih_gpu::finals::bound(at), size.max(1));
    }
}

/// `xmem_resource_map_release_q(manager, map)` is entered: its physical chunks
/// that go back other than chunk by chunk (under 0x801 bytes; all of a map
/// with a page count) stop being final.
unsafe extern "C" fn map_released(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let map = unsafe { (*regs).rdx } as *const u8;
    if map.is_null() {
        return;
    }
    windows();
    // SAFETY: the map the title passed, alive for this call.
    let (whole, chunks) = unsafe { (map.add(2).cast::<u16>().read_unaligned() != 0, physical_chunks(map)) };
    for (at, size) in chunks {
        if at != 0 && (whole || size < 0x801) {
            dilih_gpu::finals::released(dilih_gpu::finals::bound(at), size.max(1));
        }
    }
}

/// Places the three hooks when `DILIH_STREAM_FINALS=1`. `retail`: the image is
/// the retail build the table is for.
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub unsafe fn install(base: usize, retail: bool) {
    if !dilih_gpu::finals::on() {
        return;
    }
    if !retail {
        tracing::warn!("DILIH_STREAM_FINALS: not the retail build its table is for; nothing hooked, no chunk is final");
        return;
    }
    let found = |rva: usize, n: usize| -> &'static [u8] {
        // SAFETY: inside the caller's mapped image (.text).
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }
    };
    for (name, rva, prologue) in [
        ("xmem_pager_writeback_ranges_if_unaliased_q", PLACE, &PLACE_PROLOGUE),
        ("xmem_stream_free_single_chunk_q", RELEASE, &RELEASE_PROLOGUE),
        ("xmem_resource_map_release_q", RELEASE_MAP, &RELEASE_MAP_PROLOGUE),
    ] {
        if found(rva, prologue.len()) != prologue {
            tracing::warn!("DILIH_STREAM_FINALS: {name} at title+{rva:#x} is not the table's bytes; nothing hooked, no chunk is final");
            return;
        }
    }
    BASE.store(base, Relaxed);
    // The releases first: a placement told without them would leave ranges final after their release.
    for (name, rva, prologue, before) in [
        ("xmem_stream_free_single_chunk_q", RELEASE, &RELEASE_PROLOGUE, chunk_released as callhook::Before),
        ("xmem_resource_map_release_q", RELEASE_MAP, &RELEASE_MAP_PROLOGUE, map_released as callhook::Before),
    ] {
        // SAFETY: the caller's; the bytes were compared.
        if let Err(e) = unsafe { callhook::hook_entry(base + rva, prologue, before) } {
            tracing::warn!(error = %e, "DILIH_STREAM_FINALS: {name} not hooked; no chunk is final (a release hooked alone ends nothing)");
            return;
        }
    }
    // SAFETY: as above.
    if let Err(e) = unsafe { callhook::replace_entry(base + PLACE, &PLACE_PROLOGUE, chunks_placed as *const () as usize) } {
        tracing::warn!(error = %e, "DILIH_STREAM_FINALS: the placement not replaced; no chunk is final");
        return;
    }
    tracing::info!("DILIH_STREAM_FINALS=1: streamed chunks final from their placement to their release; host copies take them once");
    let _ = std::thread::Builder::new().name("stream finals line".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            dilih_gpu::finals::line(5.0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maps_physical_chunks_follow_its_virtual_ones() {
        let mut m = [0u64; 2 + 3 * 3];
        m[0] = 1 | 2 << 8;
        for i in 0..3 {
            m[2 + 3 * i + 1] = 0x1000 * (i as u64 + 1);
            m[2 + 3 * i + 2] = 0x100 * (i as u64 + 1);
        }
        // SAFETY: a map of ours, laid out as the title's.
        assert_eq!(unsafe { physical_chunks(m.as_ptr().cast()) }, [(0x2000, 0x200), (0x3000, 0x300)]);
    }

    #[test]
    fn the_prologues_have_room_for_a_jump() {
        assert!(PLACE_PROLOGUE.len() >= 5 && RELEASE_PROLOGUE.len() >= 5 && RELEASE_MAP_PROLOGUE.len() >= 5);
    }
}
