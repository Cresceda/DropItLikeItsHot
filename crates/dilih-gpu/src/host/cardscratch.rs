//! List scratch in card memory the CPU maps (`DILIH_REBAR`, see
//! `crate::rebar`; Darner's `DARNER_SCRATCH_CARD`, its PR #198 by
//! Andreww2009, rewritten).
//!
//! A list's scratch chunks ([`HostList::scratch`]) hold what draws read at
//! every call: the root constant buffers filled from title memory
//! (`fill_scratch`), the constant buffers of rebuilt descriptor tables
//! (`scratch_held`), expanded rectangle vertices and the indirect clamp's
//! job tables. In upload memory the card reads them over the bus, every
//! draw that binds them; here they lie in its own memory and the CPU writes
//! them through the bus, as it wrote upload memory.
//!
//! The CPU never reads them. What writes them, one by one:
//! - fills (`Step::Fill`, at submission, one by one or `Batch::fill`'s wide
//!   pass): `copy_mapped` into the chunk, whose `read` is the kernel's copy
//!   or the guarded copy (`crate::safecopy`), both of which only store to
//!   the destination; a failed copy writes zeros, also stores only.
//! - rectangle vertices (`crate::primitive::expand_rects`): reads the title's
//!   vertices from its own copy and stores whole components into the chunk.
//! - the indirect clamp's job table (`crate::indirect::batch::Table`):
//!   volatile stores only; what it knows of the table it keeps beside it.
//! - descriptor tables' constants (`table_constants`): a fill as above, or,
//!   with `DILIH_CARD_STEPS`, the slot pointed at a buffer of the card's:
//!   the chunk is then not written at all.
//!
//! The other users of scratch chunks keep upload memory: the movie planes
//! (`plane_upload`, a copy source the card copies from once) and the upload
//! predicates (`upload_predicate`), which take chunks of their own.
//!
//! Card chunks have a pool of their own ([`SPARE_CARD`], at most
//! [`SPARE_MOST`]): they are the card's memory, not the PC's, so the PC's
//! memory pressure (`sparetrim`) and the PC's spare limits leave them alone,
//! and only [`HostList::scratch`] takes them. A new one is made only while
//! the card stays under 80 % of its budget (`crate::rebar::card_room`); else
//! the ask takes upload memory, as without the switch.
//!
//! The buffer is made in the common state and promoted by the card to what
//! a draw reads it as, as buffers are; upload memory was always readable.

use super::*;

/// Card chunks no list holds.
static SPARE_CARD: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// The most bytes of card chunks kept while no list holds them (Darner's
/// 192 MiB: a frame's lists take 40 to 60 chunks, most of them 256 KiB).
const SPARE_MOST: u64 = 192 << 20;

/// A scratch chunk of `size` bytes in card memory the CPU maps: a spare one
/// or a new one. `None` without the switch or the host's support, or with no
/// room on the card: the caller takes upload memory then.
pub(super) fn take(host: &Host, size: u64) -> Option<Chunk> {
    use crate::rebar::{S_ALIVE, S_ALIVE_BYTES, S_FELL_BACK, S_MADE, S_MADE_NS, S_SPARE_BYTES, SCRATCH};
    if !crate::rebar::scratch(host) {
        return None;
    }
    if scratch_pool()
        && let Some(chunk) = SPARE_CARD.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        SCRATCH[S_SPARE_BYTES].fetch_sub(size, Ordering::Relaxed);
        return Some(chunk);
    }
    if !crate::rebar::card_room(host.video_memory(), size) {
        SCRATCH[S_FELL_BACK].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let started = std::time::Instant::now();
    let Some(chunk) = made(host, size) else {
        SCRATCH[S_FELL_BACK].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    SCRATCH[S_MADE].fetch_add(1, Ordering::Relaxed);
    SCRATCH[S_MADE_NS].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    SCRATCH[S_ALIVE].fetch_add(1, Ordering::Relaxed);
    SCRATCH[S_ALIVE_BYTES].fetch_add(size, Ordering::Relaxed);
    Some(chunk)
}

/// A new chunk of `size` bytes in card memory the CPU maps, shaders reading
/// it only.
fn made(host: &Host, size: u64) -> Option<Chunk> {
    let (buffer, data) = host.mapped_card_buffer(size, false)?;
    name(&buffer, || "list scratch in card memory".into());
    Some(Chunk { buffer, data: data as usize, card: true })
}

/// `len` bytes of a card chunk handed out (the CPU writes them before the
/// list runs).
pub(super) fn handed(len: u64) {
    crate::rebar::SCRATCH[crate::rebar::S_BYTES].fetch_add(len, Ordering::Relaxed);
}

/// A list gives `chunks` back: the card's are kept in [`SPARE_CARD`] (freed
/// past [`SPARE_MOST`] or without the pool); the others are returned for
/// [`give_chunks`]' pool.
pub(super) fn give(chunks: Vec<(Chunk, u64)>) -> Vec<(Chunk, u64)> {
    use crate::rebar::{S_ALIVE, S_ALIVE_BYTES, S_SPARE_BYTES, SCRATCH};
    if !chunks.iter().any(|(chunk, _)| chunk.card) {
        return chunks;
    }
    let (card, rest): (Vec<_>, Vec<_>) = chunks.into_iter().partition(|(chunk, _)| chunk.card);
    let mut freed = Vec::new();
    {
        let mut spare = SPARE_CARD.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in card {
            let back = if scratch_pool() { spare.give(chunk, size, SPARE_MOST) } else { Some(chunk) };
            match back {
                None => {
                    SCRATCH[S_SPARE_BYTES].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    SCRATCH[S_ALIVE].fetch_sub(1, Ordering::Relaxed);
                    SCRATCH[S_ALIVE_BYTES].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pool keeps chunks up to its bytes and hands back the last given
    /// of a size first (as the PC's pool does).
    #[test]
    fn the_card_pool_keeps_up_to_its_bytes() {
        let mut spare: Spare<u32> = Spare::new();
        let chunk = 4 << 20;
        let mut given = 0;
        for i in 0..64u32 {
            if spare.give(i, chunk, SPARE_MOST).is_none() {
                given += 1;
            }
        }
        assert_eq!(given, SPARE_MOST / chunk);
        assert_eq!(spare.bytes, SPARE_MOST);
        assert_eq!(spare.take(chunk), Some(given as u32 - 1));
        assert_eq!(spare.take(256 << 10), None);
    }

    /// What a fill puts into a chunk in card memory the CPU maps (the same
    /// `copy_mapped` the submission's fills and the copies' refreshes use)
    /// is what the card reads from it. Without card memory the CPU maps
    /// (no Resizable BAR, or no card in the test): nothing to check.
    #[test]
    fn a_fill_into_card_memory_is_what_the_card_reads() {
        let Some(host) = crate::host::host() else {
            return;
        };
        const N: usize = 64 << 10;
        let Some(chunk) = made(host, N as u64) else {
            return;
        };
        assert!(chunk.card);
        // An odd length and offset, as fills of constants are.
        let title: Vec<u8> = (0..N).map(|i| (i * 13 + i / 509) as u8).collect();
        let (from, len) = (52, N - 52 - 7);
        copy_mapped((chunk.data + from) as *mut u8, title[from..].as_ptr(), len, false);
        let (seen, back) = host.shared_buffer(N as u64).expect("a buffer the card copies into");
        // SAFETY: a list, a queue and a fence of the test's own; the mapping
        // of `seen` is read after the copy has run.
        let read = unsafe {
            let device = &host.device;
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("a queue");
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            list.CopyBufferRegion(&seen, 0, &chunk.buffer, 0, N as u64);
            list.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("signalled");
            // No event: returns when the fence is there.
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).expect("waited");
            std::slice::from_raw_parts(back, N).to_vec()
        };
        assert_eq!(&read[from..from + len], &title[from..from + len]);
    }
}
