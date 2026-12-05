//! (`DILIH_WC_HEAP_ON_DEMAND=1`, off by default) The title's write-combined
//! heap, committed as its allocator hands it out.
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/wcdemand.rs:1-30,
//! :64, :94, :120 and apps/larp/src/hooks.rs:100-140,
//! crates/larp-hle/src/modules/xmem.rs:115-121, :166, GPL-3.0-or-later.
//!
//! The title commits the whole heap at start (`xmem_init_memtype_heaps`:
//! 2,199 MB on Series X) and its allocator (`g_mem_wc_heap_allocator`) hands
//! out ranges of it through two entries of its class,
//! `xmem_extheap_alloc_vfn` and `xmem_extheap_free_vfn`; it keeps its books
//! beside the heap, not in it. With the switch `dilih-hle` hooks both entries
//! ([`arm`]), `XMemVirtualAlloc` only reserves the heap ([`on_demand`],
//! [`reserved`]), an allocation's 64 KiB blocks are committed before the
//! allocator's caller has the address ([`allocated`]) and a free's blocks that
//! no live allocation touches are decommitted a second later ([`freeing`]).
//!
//! Why this does not break as `DILIH_COMMIT_ON_TOUCH` did (run AO155: black
//! shading): that one left memory the title uses uncommitted until a fault,
//! and only the title's own CPU accesses fault. Kernel writes (file reads,
//! DirectStorage), reads through the kernel and the driver's accesses do not
//! fault, they fail or read nothing. Here every byte of a live allocation is
//! committed before anyone has its address, so all of them find memory; only
//! the space between live allocations is given back.
//!
//! Our own reads of a range just freed (a refresh of a copy whose buffer was
//! released this frame) stay safe: the decommit waits [`DELAY_MS`], a fault
//! in the heap (ours through `crate::safecopy`, or the title's) commits its
//! block and the access runs again ([`fault`], first in `crate::watch`'s
//! handler and in a handler of its own), a kernel write commits its blocks
//! first ([`commit_range`]), and a read through the kernel of a block given
//! back fails as one of memory unmapped does, which every such copy takes.
//! Blocks are whole 64 KiB, the watch's block, so its guards and holes never
//! see a block half committed; a newly committed run is told to it as
//! memory given ([`crate::watch::title_memory_allocated`]).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// A block: the title's 64 KiB page, the watch's block.
const BLOCK: usize = 64 << 10;
/// How long a freed range stays committed.
pub(crate) const DELAY_MS: u64 = 1000;

/// `XMemVirtualAlloc`'s allocation type, flags and protection for the heap
/// (`xmem_init_memtype_heaps`, its only call with these three).
const WC_HEAP: (u32, u64, u32) = (0x2000_3000, 0x283, 0x2404);

/// The allocator object whose entries are hooked; 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The heap's reservation: start, end; zeros until [`reserved`].
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// The host protection the heap's pages are committed with.
static PROTECT: AtomicU32 = AtomicU32::new(0);
/// A bit per block of the reservation: committed.
static BITS: std::sync::OnceLock<Box<[AtomicU64]>> = std::sync::OnceLock::new();

/// Live allocations (start: bytes), and freed ranges waiting for their
/// decommit (when freed, start, end).
#[derive(Default)]
struct Books {
    live: BTreeMap<usize, usize>,
    waiting: Vec<(std::time::Instant, usize, usize)>,
}

static BOOKS: Mutex<Books> = Mutex::new(Books { live: BTreeMap::new(), waiting: Vec::new() });

/// Bytes committed now and at most, blocks committed by a fault, blocks
/// committed for a kernel write, commits refused, allocations, frees,
/// blocks decommitted.
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const NOW: usize = 0;
const MOST: usize = 1;
const BY_FAULT: usize = 2;
const BY_KERNEL: usize = 3;
const REFUSED: usize = 4;
const ALLOCS: usize = 5;
const FREES: usize = 6;
const GIVEN_BACK: usize = 7;

/// Whether the switch is on (`DILIH_WC_HEAP_ON_DEMAND=1`).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_WC_HEAP_ON_DEMAND").is_some_and(|v| v == "1"))
}

/// Both entries are hooked for the allocator object at `allocator`: from now
/// on the heap's reservation is not committed. Call before the title runs.
pub fn arm(allocator: usize) {
    ALLOCATOR.store(allocator, Relaxed);
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` (the
/// title's) is the heap's, to be made without its commit.
pub fn on_demand(kind: u32, flags: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && (kind, flags, protect) == WC_HEAP
}

/// The heap was reserved at `[base, base + len)`, its pages to be committed
/// with host protection `protect`.
pub fn reserved(base: usize, len: usize, protect: u32) {
    PROTECT.store(protect, Relaxed);
    let _ = BITS.set((0..len.div_ceil(BLOCK).div_ceil(64)).map(|_| AtomicU64::new(0)).collect());
    RANGE[1].store(base + len, Relaxed);
    RANGE[0].store(base, Relaxed);
    install();
    tracing::info!(
        at = format_args!("{base:#x}"),
        mb = len >> 20,
        "write-combined heap reserved, committed as the title allocates from it (DILIH_WC_HEAP_ON_DEMAND=1)"
    );
}

fn in_range(at: usize) -> bool {
    let base = RANGE[0].load(Relaxed);
    base != 0 && base <= at && at < RANGE[1].load(Relaxed)
}

/// The bit of the block at `at` (in range).
fn bit(at: usize) -> Option<(&'static AtomicU64, u64)> {
    let i = (at - RANGE[0].load(Relaxed)) / BLOCK;
    BITS.get()?.get(i / 64).map(|w| (w, 1u64 << (i % 64)))
}

fn committed(at: usize) -> bool {
    bit(at).is_some_and(|(w, b)| w.load(Relaxed) & b != 0)
}

/// Commits the blocks of `[from, to)` (whole blocks of the heap) not
/// committed yet; `how` counts them. The runs newly committed.
fn commit_blocks(from: usize, to: usize, how: Option<usize>) -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, VirtualAlloc};
    let mut runs = Vec::new();
    let mut at = from;
    while at < to {
        if committed(at) {
            at += BLOCK;
            continue;
        }
        let start = at;
        while at < to && !committed(at) {
            at += BLOCK;
        }
        // SAFETY: whole blocks of the heap's reservation; committing a
        // committed page leaves it as it is.
        if unsafe { VirtualAlloc(start as *const _, at - start, MEM_COMMIT, PROTECT.load(Relaxed)) }.is_null() {
            COUNTS[REFUSED].fetch_add(1, Relaxed);
            continue;
        }
        for b in (start..at).step_by(BLOCK) {
            if let Some((w, bit)) = bit(b) {
                w.fetch_or(bit, Relaxed);
            }
        }
        let n = (at - start) as u64;
        let now = COUNTS[NOW].fetch_add(n, Relaxed) + n;
        COUNTS[MOST].fetch_max(now, Relaxed);
        if let Some(how) = how {
            COUNTS[how].fetch_add(n / BLOCK as u64, Relaxed);
        }
        runs.push((start, at));
    }
    runs
}

/// `[at, at + len)` rounded out to whole blocks.
fn blocks_of(at: usize, len: usize) -> (usize, usize) {
    (at & !(BLOCK - 1), at.saturating_add(len.max(1)).next_multiple_of(BLOCK))
}

/// Of the blocks of `[from, to)` (whole blocks), the runs no allocation of
/// `live` touches.
fn untouched(live: &BTreeMap<usize, usize>, from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for b in (from..to).step_by(BLOCK) {
        // Allocations do not overlap: the last one starting before the block's end is the only one that may reach it.
        let touched = live.range(..b + BLOCK).next_back().is_some_and(|(&a, &n)| a + n.max(1) > b);
        if touched {
            continue;
        }
        match runs.last_mut() {
            Some((_, end)) if *end == b => *end = b + BLOCK,
            _ => runs.push((b, b + BLOCK)),
        }
    }
    runs
}

/// The allocator object `allocator` handed out `[at, at + len)`: its blocks
/// are committed before the caller has the address.
pub fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    COUNTS[ALLOCS].fetch_add(1, Relaxed);
    let (from, to) = blocks_of(at, len);
    let mut books = BOOKS.lock().unwrap_or_else(|e| e.into_inner());
    books.live.insert(at, len.max(1));
    let runs = commit_blocks(from, to.min(RANGE[1].load(Relaxed)), None);
    // Known holes there are memory now (under the books' lock: no decommit of these blocks in between).
    for (start, end) in runs {
        crate::watch::title_memory_allocated(start, end - start);
    }
    settle(&mut books, false);
}

/// The allocator object `allocator` is about to free the allocation at `at`:
/// its blocks no live allocation touches are given back [`DELAY_MS`] later.
pub fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let mut books = BOOKS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(len) = books.live.remove(&at) else { return };
    COUNTS[FREES].fetch_add(1, Relaxed);
    let (from, to) = blocks_of(at, len);
    books.waiting.push((std::time::Instant::now(), from, to));
    settle(&mut books, false);
}

/// Decommits the waiting ranges freed [`DELAY_MS`] ago or more (`all`: every
/// one), in their blocks no live allocation touches.
fn settle(books: &mut Books, all: bool) {
    use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
    let due = |when: &std::time::Instant| all || when.elapsed().as_millis() as u64 >= DELAY_MS;
    if !books.waiting.first().is_some_and(|(when, ..)| due(when)) {
        return;
    }
    let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut books.waiting).into_iter().partition(|(when, ..)| due(when));
    books.waiting = later;
    for (_, from, to) in now {
        for (start, end) in untouched(&books.live, from, to) {
            let mut b = start;
            while b < end {
                if !committed(b) {
                    b += BLOCK;
                    continue;
                }
                let run = b;
                while b < end && committed(b) {
                    if let Some((w, bit)) = bit(b) {
                        w.fetch_and(!bit, Relaxed);
                    }
                    b += BLOCK;
                }
                // SAFETY: whole blocks of the heap's reservation no live allocation reaches, under the books'
                // lock: no allocation is handed them meanwhile (the allocator has them as free only after
                // the free this came from, and an allocation commits under the same lock).
                unsafe { VirtualFree(run as *mut _, b - run, MEM_DECOMMIT) };
                COUNTS[NOW].fetch_sub((b - run) as u64, Relaxed);
                COUNTS[GIVEN_BACK].fetch_add(((b - run) / BLOCK) as u64, Relaxed);
            }
        }
    }
}

/// Before a kernel write (or one of ours) into `[at, at + len)`: its blocks in
/// the heap are committed (a kernel write does not fault, it fails).
pub(crate) fn commit_range(at: usize, len: usize) {
    let (base, end) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    if base == 0 || len == 0 || at >= end || at.saturating_add(len) <= base {
        return;
    }
    let (from, to) = blocks_of(at.max(base), at.saturating_add(len).min(end) - at.max(base));
    // Under the books' lock: not decommitted while the caller writes.
    let _books = BOOKS.lock().unwrap_or_else(|e| e.into_inner());
    for (start, end) in commit_blocks(from, to.min(end), Some(BY_KERNEL)) {
        crate::watch::title_memory_allocated(start, end - start);
    }
}

/// An access violation at `at`: if it is in the heap, its block is committed
/// and the access may run again. No lock: a decommit of the same block at this
/// moment leaves it to fault once more.
pub(crate) fn fault(at: usize, code: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, VirtualAlloc};
    if !in_range(at) {
        return false;
    }
    let block = at & !(BLOCK - 1);
    // Only a block not committed: a commit over committed pages would set their protection anew, and a
    // fault on a committed page (a guard of the watch) is not this one's.
    match state(block) {
        Some((MEM_RESERVE, _)) => {}
        // Another thread's fault committed it between this one and the look: the access runs again.
        Some((MEM_COMMIT, protect)) if protect == PROTECT.load(Relaxed) => return true,
        _ => return false,
    }
    // SAFETY: a block of the heap's reservation.
    if unsafe { VirtualAlloc(block as *const _, BLOCK, MEM_COMMIT, PROTECT.load(Relaxed)) }.is_null() {
        return false;
    }
    if let Some((w, bit)) = bit(block)
        && w.fetch_or(bit, Relaxed) & bit == 0
    {
        let now = COUNTS[NOW].fetch_add(BLOCK as u64, Relaxed) + BLOCK as u64;
        COUNTS[MOST].fetch_max(now, Relaxed);
    }
    // shortcut: a block committed here stays committed until a later free around it settles; give back on
    // a timer if the count grows.
    let n = COUNTS[BY_FAULT].fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        let title = crate::loadmeter::title_range();
        tracing::warn!(
            n,
            at = format_args!("{at:#x}"),
            code = format_args!("{code:#x}"),
            by_title = (title.0..title.1).contains(&code),
            write,
            "write-combined heap (DILIH_WC_HEAP_ON_DEMAND): an access outside a live allocation, its block committed"
        );
    }
    true
}

/// The state and protection of the page at `at`.
fn state(at: usize) -> Option<(u32, u32)> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: queries the process's own address space into `info`.
    let known = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
    known.then_some((info.State, info.Protect))
}

/// For a line: MB committed now and at most, blocks committed by faults and
/// for kernel writes, commits refused, allocations and frees seen, blocks
/// given back. `None` while the heap is the title's own commit.
pub fn figures() -> Option<[u64; 8]> {
    (RANGE[0].load(Relaxed) != 0).then(|| {
        let mut f: [u64; 8] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
        f[NOW] >>= 20;
        f[MOST] >>= 20;
        f
    })
}

/// A handler of its own for faults in the heap, for when `crate::watch`'s
/// (which asks [`fault`] first) is not installed yet.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && r.ExceptionInformation[0] <= 1
            && fault(r.ExceptionInformation[1], r.ExceptionAddress as usize, r.ExceptionInformation[0] == 1)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        EXCEPTION_CONTINUE_SEARCH
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a plain function that lives for the process.
        unsafe { AddVectoredExceptionHandler(1, Some(outside)) };
        // The line every 5 s.
        let _ = std::thread::Builder::new().name("dilih-wcdemand".into()).spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                if let Some(f) = figures() {
                    tracing::info!(
                        "write-combined heap (DILIH_WC_HEAP_ON_DEMAND): {} MB committed now, {} MB at most; {} allocations, {} frees, \
                         {} blocks given back; blocks committed by a fault {}, for a kernel write {}; commits refused {}",
                        f[NOW],
                        f[MOST],
                        f[ALLOCS],
                        f[FREES],
                        f[GIVEN_BACK],
                        f[BY_FAULT],
                        f[BY_KERNEL],
                        f[REFUSED]
                    );
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_round_out_and_untouched_skips_live_neighbours() {
        const B: usize = BLOCK;
        assert_eq!(blocks_of(B + 10, 20), (B, 2 * B));
        assert_eq!(blocks_of(B, B), (B, 2 * B));
        assert_eq!(blocks_of(B, 0), (B, 2 * B));
        let mut live = BTreeMap::new();
        // A live allocation ending inside block 2, one starting inside block 5.
        live.insert(B, B + 100);
        live.insert(5 * B + 4096, 4096);
        assert_eq!(untouched(&live, 0, 8 * B), vec![(0, B), (3 * B, 5 * B), (6 * B, 8 * B)]);
        // An allocation ending exactly on a block's start leaves that block free.
        let mut live = BTreeMap::new();
        live.insert(0, 2 * B);
        assert_eq!(untouched(&live, 0, 4 * B), vec![(2 * B, 4 * B)]);
    }

    #[test]
    fn heap_commits_on_allocation_and_gives_back_after_free() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualQuery,
        };
        let state = |at: usize| {
            // SAFETY: plain data filled by the query.
            let mut i: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a valid out pointer.
            unsafe { VirtualQuery(at as *const _, &mut i, size_of_val(&i)) };
            i.State
        };
        let len = 16 * BLOCK;
        // SAFETY: a fresh reservation of ours.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        reserved(base, len, PAGE_READWRITE);
        arm(0x1234);
        assert!(on_demand(0x2000_3000, 0x283, 0x2404));
        allocated(0x9999, base, BLOCK); // another allocator: nothing
        assert_ne!(state(base), MEM_COMMIT);
        allocated(0x1234, base + 100, 2 * BLOCK);
        assert_eq!(state(base + 2 * BLOCK), MEM_COMMIT);
        allocated(0x1234, base + 3 * BLOCK, 10);
        // SAFETY: committed above.
        unsafe { ((base + 2 * BLOCK + 50) as *mut u8).write_volatile(1) };
        freeing(0x1234, base + 100);
        // Not given back yet, and block 3 stays with its live allocation.
        assert_eq!(state(base), MEM_COMMIT);
        settle(&mut BOOKS.lock().unwrap(), true);
        assert_ne!(state(base), MEM_COMMIT);
        assert_eq!(state(base + 3 * BLOCK), MEM_COMMIT);
        // A stray access to a block given back faults, is committed and runs again.
        assert!(fault(base + BLOCK + 8, 0, true));
        // SAFETY: committed by the fault path.
        unsafe { ((base + BLOCK + 8) as *mut u8).write_volatile(1) };
        // A kernel write's blocks are committed first.
        commit_range(base + 6 * BLOCK + 5, BLOCK);
        assert_eq!(state(base + 7 * BLOCK), MEM_COMMIT);
        assert!(!fault(base + len, 0, false));
        // SAFETY: our own reservation.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
        RANGE[0].store(0, Relaxed);
    }
}
