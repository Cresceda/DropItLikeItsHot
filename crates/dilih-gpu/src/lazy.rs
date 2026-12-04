//! (`DILIH_COMMIT_ON_TOUCH=1`, off by default) Title memory committed when
//! first touched, 64 KiB at a time, instead of all at once.
//!
//! After another fork's account: of 4.7 GB of big allocations the title asked
//! committed, it touched 2.7 GB in a run, so about 2 GB of commit charge was
//! never spent. Here a big allocation the title asks committed
//! (`dilih-hle` xmem, [`min_bytes`] and up, at an address of the runtime's
//! choice) is only reserved, and noted ([`reserve`]):
//! - the title's first access to a block faults into our vectored handler,
//!   which commits that block with the protection the title asked for, and
//!   the access runs again;
//! - a kernel write (file reads, DirectStorage) does not fault, it fails:
//!   `crate::watch::kernel_writing` commits its range first ([`commit`]), and
//!   so does our own writing into title memory (`crate::watch::writing`);
//! - reads of ours (the copies, through the kernel) see an uncommitted block
//!   as absent: zeros, which is what untouched memory holds.
//!
//! What it saves is commit charge (the system's promise of memory), not the
//! working set: Windows gives a committed page physical memory at its first
//! touch either way. It matters with a small paging file.

use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A block: the title's 64 KiB.
const BLOCK: usize = 64 << 10;

/// Whether the switch is on (`DILIH_COMMIT_ON_TOUCH=1`).
///
/// BREAKS THE PICTURE (run AO155, 2026-12-03, its first run with the title): shaded surfaces of the house
/// came out pitch black and window reflections blocky; with the switch off (AO156, same build) the picture
/// was fine. Do not use it until the cause is found; a warning is logged when it is given.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_COMMIT_ON_TOUCH").is_some_and(|v| v == "1");
        if on {
            tracing::warn!("DILIH_COMMIT_ON_TOUCH=1 is known to break the picture (run AO155: black shading); leave it off");
        }
        on
    })
}

/// The least bytes of an allocation left to be committed on touch
/// (`DILIH_COMMIT_ON_TOUCH_MB`, 16 unless given).
pub fn min_bytes() -> usize {
    static MB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MB.get_or_init(|| std::env::var("DILIH_COMMIT_ON_TOUCH_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(16)) << 20
}

/// One reservation committed on touch: its range, the protection asked, and
/// which blocks are committed.
struct Lazy {
    start: usize,
    end: usize,
    protect: u32,
    committed: Vec<u64>,
}

impl Lazy {
    fn bit(&self, block: usize) -> (usize, u64) {
        let i = (block - self.start) / BLOCK;
        (i / 64, 1u64 << (i % 64))
    }
}

static LAZY: RwLock<Vec<Lazy>> = RwLock::new(Vec::new());

/// Since the start: bytes reserved this way, bytes committed on touch (by a
/// fault, by a kernel or our write), faults taken.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The title's allocation `[at, at + len)` is reserved, not committed; it is
/// committed block by block with `protect` when touched.
pub fn reserve(at: usize, len: usize, protect: u32) {
    if len == 0 {
        return;
    }
    install();
    let blocks = len.div_ceil(BLOCK);
    let mut lazy = LAZY.write().unwrap_or_else(|e| e.into_inner());
    lazy.retain(|l| l.end <= at || l.start >= at + len);
    lazy.push(Lazy { start: at, end: at + len, protect, committed: vec![0; blocks.div_ceil(64)] });
    STATS[0].fetch_add(len as u64, Relaxed);
}

/// The title freed or decommitted `[at, at + len)` (`len` 0: the reservation at `at`).
pub fn released(at: usize, len: usize) {
    if !on() {
        return;
    }
    let mut lazy = LAZY.write().unwrap_or_else(|e| e.into_inner());
    if len == 0 {
        lazy.retain(|l| l.start != at);
        return;
    }
    for l in lazy.iter_mut().filter(|l| l.start < at + len && at < l.end) {
        let (first, last) = (at.max(l.start) / BLOCK * BLOCK, (at + len).min(l.end));
        let mut b = first.max(l.start);
        while b < last {
            let (w, bit) = l.bit(b);
            l.committed[w] &= !bit;
            b += BLOCK;
        }
    }
}

/// Whether `address` lies in memory committed on touch (committed or not yet).
pub fn covers(address: usize) -> bool {
    on() && LAZY.read().unwrap_or_else(|e| e.into_inner()).iter().any(|l| (l.start..l.end).contains(&address))
}

/// Commits the blocks of `[at, at + len)` that lie in memory committed on
/// touch and are not committed yet. `how`: 1 a fault, 2 a write.
fn commit_blocks(at: usize, len: usize, how: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, VirtualAlloc};
    let mut any = false;
    // Which blocks to commit, under the read lock; committed under the write lock.
    let due: Vec<(usize, usize, u32)> = {
        let lazy = LAZY.read().unwrap_or_else(|e| e.into_inner());
        let mut due = Vec::new();
        for l in lazy.iter().filter(|l| l.start < at.saturating_add(len) && at < l.end) {
            let mut b = l.start + (at.max(l.start) - l.start) / BLOCK * BLOCK;
            let end = at.saturating_add(len).min(l.end);
            while b < end {
                let (w, bit) = l.bit(b);
                if l.committed[w] & bit == 0 {
                    due.push((b, BLOCK.min(l.end - b), l.protect));
                }
                b += BLOCK;
            }
        }
        due
    };
    if due.is_empty() {
        return false;
    }
    let mut lazy = LAZY.write().unwrap_or_else(|e| e.into_inner());
    for (b, n, protect) in due {
        let Some(l) = lazy.iter_mut().find(|l| (l.start..l.end).contains(&b)) else { continue };
        let (w, bit) = l.bit(b);
        if l.committed[w] & bit != 0 {
            any = true;
            continue;
        }
        // SAFETY: a block of a reservation of the title's, committed with the
        // protection it asked for the allocation.
        if !unsafe { VirtualAlloc(b as *const _, n, MEM_COMMIT, protect) }.is_null() {
            l.committed[w] |= bit;
            STATS[how].fetch_add(n as u64, Relaxed);
            any = true;
        }
    }
    any
}

/// Before the kernel or we write `[at, at + len)`: its blocks committed on
/// touch are committed now (a kernel write does not fault, it fails).
pub fn commit(at: usize, len: usize) {
    if on() && len > 0 {
        commit_blocks(at, len, 2);
    }
}

/// Whether `address` lies in memory committed on touch whose block is committed.
fn committed_lazy(address: usize) -> bool {
    let lazy = LAZY.read().unwrap_or_else(|e| e.into_inner());
    lazy.iter().find(|l| (l.start..l.end).contains(&address)).is_some_and(|l| {
        let (w, bit) = l.bit(l.start + (address - l.start) / BLOCK * BLOCK);
        l.committed[w] & bit != 0
    })
}

/// For the memory line: bytes reserved to be committed on touch, bytes
/// committed by faults and by writes, faults.
pub fn stats() -> [u64; 4] {
    std::array::from_fn(|i| STATS[i].load(Relaxed))
}

fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
        // SAFETY: a plain function that lives for the process; first in the chain.
        unsafe { AddVectoredExceptionHandler(1, Some(on_fault)) };
        tracing::info!(
            min_mb = min_bytes() >> 20,
            "title memory committed on touch, 64 KiB at a time (DILIH_COMMIT_ON_TOUCH=1)"
        );
    });
}

unsafe extern "system" fn on_fault(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH};
    // SAFETY: the system passes a valid record.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION || record.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let address = record.ExceptionInformation[1];
    if commit_blocks(address, 1, 1) {
        STATS[3].fetch_add(1, Relaxed);
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    // Two threads touched the same block at once: the other's fault
    // committed it between this fault and this look. The access runs again.
    if committed_lazy(address) {
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    EXCEPTION_CONTINUE_SEARCH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_touch_commits_the_block_and_a_write_commits_its_range() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let len = 8 * BLOCK;
        // SAFETY: a fresh reservation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        reserve(at, len, PAGE_READWRITE);
        let before = stats();
        // A touch of block 3 faults and is committed.
        // SAFETY: inside the reservation; the handler commits it.
        unsafe { ((at + 3 * BLOCK + 100) as *mut u8).write_volatile(7) };
        // SAFETY: as above, committed now.
        assert_eq!(unsafe { ((at + 3 * BLOCK + 100) as *const u8).read_volatile() }, 7);
        assert_eq!(stats()[1] - before[1], BLOCK as u64);
        // A second fault on a block already committed (two threads at once) is the lazy memory's.
        assert!(committed_lazy(at + 3 * BLOCK + 5000));
        assert!(!committed_lazy(at + 4 * BLOCK));
        // A write of ours over blocks 5 and 6 commits both first.
        commit_blocks(at + 5 * BLOCK + 10, BLOCK, 2);
        assert_eq!(stats()[2] - before[2], 2 * BLOCK as u64);
        released(at, 0);
        // SAFETY: our own reservation.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}
