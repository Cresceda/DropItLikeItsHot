//! The layer's own heap allocations, counted in release builds, for the
//! `memory, last minute` line (`crate::memline`).
//!
//! N12-memfix-long: the process heaps grew 1.7 -> 6.0 GB in 40 minutes, in
//! steps that doubled (+344 MB at 33 min, +683 MB at 37: a table or vector
//! that doubles), while every other kind of memory stayed flat. The process
//! heaps are ours, the graphics runtime's and the driver's alike; this says
//! which part is ours, and where each of our blocks of [`BIG`] bytes and
//! more was allocated (the return addresses of the allocation, as module
//! and offset: `larp.exe+0x...` resolves against the build's `larp.pdb`
//! with `llvm-symbolizer --obj=larp.exe 0x...`).
//!
//! Costs: per allocation and release, one compare and one relaxed add on
//! one of 64 counters (by the stack's address, so threads seldom share
//! one); a block of [`BIG`] bytes or more also takes its stack (a few
//! microseconds, a few such blocks a minute). Diagnostics builds have their
//! own counting allocator (`crate::copystat`) and leave this one out.

use std::alloc::{GlobalAlloc, Layout};

/// The heap the counted allocator hands out from: the system's, or mimalloc with the
/// `mimalloc` feature (larpcity/larp #2100).
#[cfg(feature = "mimalloc")]
use mimalloc::MiMalloc as Base;
#[cfg(not(feature = "mimalloc"))]
use std::alloc::System as Base;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Blocks of this many bytes and more are kept with their stacks.
const BIG: usize = 16 << 20;
const SHARDS: usize = 64;
const SLOTS: usize = 64;
const FRAMES: usize = 20;

#[repr(align(64))]
struct Shard(AtomicU64);

/// Bytes alive, spread over shards (a sum mod 2^64 is exact even when a
/// block is freed on another shard than it was counted on).
static LIVE: [Shard; SHARDS] = [const { Shard(AtomicU64::new(0)) }; SHARDS];

/// Big blocks alive: address (0: a free slot), bytes, return addresses.
static AT: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static BYTES: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static STACKS: [[AtomicUsize; FRAMES]; SLOTS] = [const { [const { AtomicUsize::new(0) }; FRAMES] }; SLOTS];
/// Big blocks that found no free slot.
static UNKEPT: AtomicU64 = AtomicU64::new(0);

fn shard() -> &'static AtomicU64 {
    let probe = 0u8;
    let at = std::hint::black_box(&probe) as *const u8 as usize;
    &LIVE[(at >> 20) % SHARDS].0
}

fn made(at: *mut u8, size: usize) {
    shard().fetch_add(size as u64, Relaxed);
    if size >= BIG {
        keep(at as usize, size);
    }
}

fn gone(at: *mut u8, size: usize) {
    shard().fetch_sub(size as u64, Relaxed);
    if size >= BIG {
        forget(at as usize);
    }
}

fn keep(at: usize, size: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut(); FRAMES];
    // SAFETY: room for that many frames; takes no lock and allocates nothing.
    let n = unsafe { RtlCaptureStackBackTrace(2, FRAMES as u32, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    for (i, slot) in AT.iter().enumerate() {
        if slot.compare_exchange(0, at, Relaxed, Relaxed).is_ok() {
            BYTES[i].store(size as u64, Relaxed);
            for (f, &frame) in STACKS[i].iter().zip(frames.iter().take(n)) {
                f.store(frame as usize, Relaxed);
            }
            return;
        }
    }
    UNKEPT.fetch_add(1, Relaxed);
}

fn forget(at: usize) {
    for (i, slot) in AT.iter().enumerate() {
        if slot.load(Relaxed) == at {
            BYTES[i].store(0, Relaxed);
            for f in &STACKS[i] {
                f.store(0, Relaxed);
            }
            slot.store(0, Relaxed);
            return;
        }
    }
}

/// The system's allocator, counted.
struct Counted;

// SAFETY: every call goes to the system's allocator unchanged; only
// counters are kept beside it, and nothing here allocates.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { Base.alloc(layout) };
        if !at.is_null() {
            made(at, layout.size());
        }
        at
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { Base.alloc_zeroed(layout) };
        if !at.is_null() {
            made(at, layout.size());
        }
        at
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        gone(at, layout.size());
        // SAFETY: the caller's contract, passed on.
        unsafe { Base.dealloc(at, layout) };
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let moved = unsafe { Base.realloc(at, layout, size) };
        if !moved.is_null() {
            gone(at, layout.size());
            made(moved, size);
        }
        moved
    }
}

#[global_allocator]
static HEAP: Counted = Counted;

/// Bytes of the layer's own allocations alive.
pub(crate) fn live() -> u64 {
    LIVE.iter().fold(0u64, |sum, s| sum.wrapping_add(s.0.load(Relaxed)))
}

/// The big blocks alive, largest first: MB and where each was allocated.
pub(crate) fn big_blocks() -> String {
    let mut blocks: Vec<(u64, Vec<usize>)> = (0..SLOTS)
        .filter_map(|i| {
            let bytes = BYTES[i].load(Relaxed);
            (bytes != 0 && AT[i].load(Relaxed) != 0)
                .then(|| (bytes, STACKS[i].iter().map(|f| f.load(Relaxed)).filter(|&f| f != 0).collect()))
        })
        .collect();
    blocks.sort_by_key(|b| std::cmp::Reverse(b.0));
    let unkept = UNKEPT.load(Relaxed);
    if blocks.is_empty() {
        return format!("none{}", if unkept > 0 { format!(" ({unkept} not kept)") } else { String::new() });
    }
    let text: Vec<String> = blocks
        .iter()
        .take(8)
        .map(|(bytes, frames)| format!("{} MB at {}", bytes >> 20, frames.iter().map(|&f| place(f)).collect::<Vec<_>>().join(" < ")))
        .collect();
    format!("{} blocks {} MB{}: {}", blocks.len(), blocks.iter().map(|b| b.0).sum::<u64>() >> 20,
        if unkept > 0 { format!(" ({unkept} more not kept)") } else { String::new() }, text.join("; "))
}

/// `module+0xoffset` of a code address.
fn place(address: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: a lookup by address that takes no reference.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    let module = module as usize;
    if module == 0 {
        return format!("{address:#x}");
    }
    let mut name = [0u16; 260];
    // SAFETY: a module of the process and a buffer of that many characters.
    let n = unsafe { GetModuleFileNameW(module as _, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or("?");
    format!("{file}+{:#x}", address - module)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_big_block_is_kept_with_its_stack_and_forgotten() {
        let before = live();
        let held = vec![7u8; BIG + 4096];
        assert!(live().wrapping_sub(before) as i64 >= BIG as i64 - (8 << 20), "{before} -> {}", live());
        let text = big_blocks();
        assert!(text.contains(&format!("{} MB at ", (BIG + 4096) >> 20)), "{text}");
        assert!(text.contains(".exe+0x"), "{text}");
        let at = held.as_ptr() as usize;
        drop(held);
        assert!(AT.iter().all(|a| a.load(Relaxed) != at));
    }
}
