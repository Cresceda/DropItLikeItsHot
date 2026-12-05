//! (`DILIH_RT_ARENA_RESERVE=count|1`, off by default; only with native ray tracing) The
//! title's ray-tracing structure memory, which nothing reads with native RT, not committed.
//!
//! After larp (a VIctory fork), crates/larp-gpu/src/bvh.rs:1-20 and :146-160, crates/larp-gpu/src/rt.rs:26-40
//! and :1431-1458, apps/larp/src/hooks.rs:1510-1580 and crates/larp-game/src/hooks.rs:1122-1140
//! and :1575-1579 (the two title functions and their entries), GPL-3.0-or-later. larp gives the
//! title a buffer of its own on the card for every block of structure memory; here the title's
//! blocks stay where they are (our structures stay named by their console addresses) and only
//! their pages are not committed.
//!
//! Every block of it comes from `xmem_alloc_wc_256_or_break(size)` (the arena's block, each top
//! level's, the cube's and the quad's) out of the write-combined heap, and goes back through
//! `xmem_free_bvh(at)`; `dilih-hle` hooks both entries (`rtarena.rs` there). With native RT the
//! console's builder never runs (`XboxBvhBuilder` is ours, `hwrt`): nothing writes a structure
//! there, the title's allocators keep their books beside the blocks, and our builds read the
//! title's geometry, transforms and instances where the title wrote them, not these blocks.
//! The heap is committed whole at start (unless `DILIH_WC_HEAP_ON_DEMAND=1`), so these pages
//! count against the PC's commit but are never touched: what this saves is commit (the page
//! file's room), not working set.
//!
//! - `=count`: blocks noted, nothing changed; every 5 s the line says what `=1` would leave
//!   uncommitted and how many of the blocks' 4 KiB pages are resident (touched by anyone since
//!   they were committed), and our own reads that fall in a block are counted ([`ours`]).
//! - `=1`: each block's whole 64 KiB pages are decommitted when the title has the block; a touch
//!   commits its 64 KiB page again, with a warning ([`fault`]); a kernel write commits first
//!   ([`commit_range`]); a free commits the block again before the title's heap has it back.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// A block: the title's 64 KiB page, the watch's block.
const BLOCK: usize = 64 << 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Count,
    Reserve,
}

fn mode_of(v: Option<&str>) -> Mode {
    match v.map(str::trim) {
        Some("count") => Mode::Count,
        Some("1") => Mode::Reserve,
        _ => Mode::Off,
    }
}

static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();

/// `DILIH_RT_ARENA_RESERVE`: `count`, `1`, or off; off without native ray tracing (the
/// console's builder and the software walk use the blocks then).
pub fn mode() -> Mode {
    *MODE.get_or_init(|| {
        let asked = mode_of(std::env::var("DILIH_RT_ARENA_RESERVE").ok().as_deref());
        if asked != Mode::Off && !crate::hwrt::requested() {
            tracing::warn!("DILIH_RT_ARENA_RESERVE without native ray tracing (DILIH_RT_NATIVE=1): off");
            return Mode::Off;
        }
        if asked != Mode::Off {
            install();
        }
        asked
    })
}

/// A block the title has: its length, the whole 64 KiB pages inside it (`aside`), the host
/// protection to commit them with, the caller's return address, and (`=1`) those committed
/// again by a touch or a kernel write.
struct Held {
    len: usize,
    aside: (usize, usize),
    protect: u32,
    caller: usize,
    back: BTreeSet<usize>,
}

static HELD: Mutex<BTreeMap<usize, Held>> = Mutex::new(BTreeMap::new());
/// The lowest start and highest end of any block seen: a fault outside skips the lock.
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];

/// 0 blocks, 1 frees, 2 touches (`=1`: pages committed by a fault), 3 of them by the title's
/// code, 4 pages committed for kernel writes, 5 our reads in a block, 6 decommits refused.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const BLOCKS: usize = 0;
const FREES: usize = 1;
const TOUCHES: usize = 2;
const BY_TITLE: usize = 3;
const BY_KERNEL: usize = 4;
const OURS: usize = 5;
const REFUSED: usize = 6;

/// The whole blocks inside `[at, at + len)` (empty: `from == to`).
fn inside(at: usize, len: usize) -> (usize, usize) {
    let from = at.next_multiple_of(BLOCK);
    let to = (at.saturating_add(len) / BLOCK * BLOCK).max(from);
    (from, to)
}

/// The held block whose aside holds `at`, under the lock.
fn holder(held: &mut BTreeMap<usize, Held>, at: usize) -> Option<&mut Held> {
    held.range_mut(..=at).next_back().map(|(_, h)| h).filter(|h| h.aside.0 <= at && at < h.aside.1)
}

/// The state and allocation protection of the page at `at`.
fn state(at: usize) -> Option<(u32, u32, u32)> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: queries the process's own address space into `info`.
    let known = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
    known.then_some((info.State, info.AllocationProtect, info.Protect))
}

/// Commits `[from, to)` (whole blocks of an aside) with `protect`; told to the watch as memory
/// given unless in a fault (`quiet`, as `wcdemand::fault`: no lock of the watch's there).
/// Whether it took.
fn commit(from: usize, to: usize, protect: u32, quiet: bool) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, VirtualAlloc};
    if from >= to {
        return true;
    }
    // SAFETY: whole blocks of a reservation the title's heap holds; a committed page stays as it is.
    let ok = !unsafe { VirtualAlloc(from as *const _, to - from, MEM_COMMIT, protect) }.is_null();
    if ok && !quiet {
        crate::watch::title_memory_allocated(from, to - from);
    }
    ok
}

/// `xmem_alloc_wc_256_or_break(len)` returned `at` to the code at `caller`.
pub fn allocated(at: usize, len: usize, caller: usize) {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualFree};
    let m = mode();
    if m == Mode::Off || at == 0 {
        return;
    }
    let aside = inside(at, len);
    let protect = state(at).map_or(0, |(_, allocation, _)| allocation);
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let n = COUNTS[BLOCKS].fetch_add(1, Relaxed) + 1;
    if m == Mode::Reserve && aside.0 < aside.1 {
        // Only blocks committed now, with a protection known to commit them with again.
        let committed = state(aside.0).is_some_and(|(s, ..)| s == MEM_COMMIT);
        // SAFETY: whole pages inside the block the title was just handed, which nothing has yet.
        if protect == 0 || !committed || unsafe { VirtualFree(aside.0 as *mut _, aside.1 - aside.0, MEM_DECOMMIT) } == 0 {
            COUNTS[REFUSED].fetch_add(1, Relaxed);
            return;
        }
    }
    if n <= 16 {
        tracing::info!(
            at = format_args!("{at:#x}"),
            mb = format_args!("{:.1}", len as f64 / (1 << 20) as f64),
            caller = format_args!("{caller:#x}"),
            title_offset = format_args!("{:#x}", caller.wrapping_sub(crate::loadmeter::title_range().0)),
            "RT structure memory (DILIH_RT_ARENA_RESERVE={}): a block, {} MB {}",
            if m == Mode::Reserve { "1" } else { "count" },
            (aside.1 - aside.0) >> 20,
            if m == Mode::Reserve { "not committed" } else { "would not be committed" },
        );
    }
    SPAN[0].fetch_min(at, Relaxed);
    SPAN[1].fetch_max(at.saturating_add(len), Relaxed);
    held.insert(at, Held { len, aside, protect, caller, back: BTreeSet::new() });
}

/// `xmem_free_bvh(at)` is entered: a block of ours is committed again before the heap has it.
pub fn freeing(at: usize) {
    if mode() == Mode::Off {
        return;
    }
    let Some(h) = HELD.lock().unwrap_or_else(|e| e.into_inner()).remove(&at) else { return };
    COUNTS[FREES].fetch_add(1, Relaxed);
    if mode() == Mode::Reserve && !commit(h.aside.0, h.aside.1, h.protect, false) {
        tracing::error!(at = format_args!("{at:#x}"), len = h.len, "RT structure memory (DILIH_RT_ARENA_RESERVE=1): a freed block not committed again");
    }
}

/// Before a kernel write (or one of ours) into `[at, at + len)`: `=1`, the blocks of an aside
/// there are committed (a kernel write does not fault, it fails).
pub fn commit_range(at: usize, len: usize) {
    if MODE.get() != Some(&Mode::Reserve) || len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let mut b = at / BLOCK * BLOCK;
    while b < end {
        if let Some(h) = holder(&mut held, b)
            && h.back.insert(b)
        {
            commit(b, b + BLOCK, h.protect, false);
            COUNTS[BY_KERNEL].fetch_add(1, Relaxed);
        }
        b += BLOCK;
    }
}

/// An access violation at `at` by code at `code`: `=1`, if it is in an aside, its 64 KiB page is
/// committed and the access may run again.
pub fn fault(at: usize, code: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE};
    if MODE.get() != Some(&Mode::Reserve) || at < SPAN[0].load(Relaxed) || at >= SPAN[1].load(Relaxed) {
        return false;
    }
    let block = at & !(BLOCK - 1);
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let Some(h) = holder(&mut held, at) else { return false };
    match state(block) {
        Some((MEM_RESERVE, ..)) => {}
        // Another thread's touch committed it between this fault and the look: run again.
        Some((MEM_COMMIT, _, p)) if p == h.protect => return true,
        _ => return false,
    }
    if !commit(block, block + BLOCK, h.protect, true) {
        return false;
    }
    h.back.insert(block);
    let caller = h.caller;
    drop(held);
    let title = crate::loadmeter::title_range();
    let by_title = (title.0..title.1).contains(&code);
    if by_title {
        COUNTS[BY_TITLE].fetch_add(1, Relaxed);
    }
    let n = COUNTS[TOUCHES].fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(
            n,
            at = format_args!("{at:#x}"),
            code = format_args!("{code:#x}"),
            by_title,
            write,
            block_caller = format_args!("{caller:#x}"),
            "RT structure memory (DILIH_RT_ARENA_RESERVE=1): a touch, its 64 KiB page committed"
        );
    }
    true
}

/// Our own read of title memory `[at, at + len)` for `what` (a structure build's input): counted
/// and said when it falls in a held block (it should not: the blocks hold no input).
pub fn ours(at: u64, len: u64, what: &'static str) {
    if MODE.get().is_none_or(|m| *m == Mode::Off) || at == 0 {
        return;
    }
    let (at, end) = (at as usize, at.saturating_add(len.max(1)) as usize);
    let hit = HELD.lock().unwrap_or_else(|e| e.into_inner()).range(..end).next_back().is_some_and(|(&s, h)| s + h.len > at);
    if !hit {
        return;
    }
    let n = COUNTS[OURS].fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(n, at = format_args!("{at:#x}"), len, what, "RT structure memory (DILIH_RT_ARENA_RESERVE): our read of a block");
    }
}

/// Of the 4 KiB pages `pages`, those in the working set; `None` if the question failed.
fn resident(pages: &[usize]) -> Option<usize> {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut info: Vec<PSAPI_WORKING_SET_EX_INFORMATION> =
        pages.iter().map(|&a| PSAPI_WORKING_SET_EX_INFORMATION { VirtualAddress: a as *mut _, ..Default::default() }).collect();
    if info.is_empty() {
        return Some(0);
    }
    // SAFETY: an array of entries of the stated size.
    let ok = unsafe {
        K32QueryWorkingSetEx(GetCurrentProcess(), info.as_mut_ptr().cast(), (info.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32)
    } != 0;
    // SAFETY: plain flags the call filled in.
    ok.then(|| info.iter().filter(|w| unsafe { w.VirtualAttributes.Flags } & 1 != 0).count())
}

/// The 5 s line.
fn line() {
    let m = MODE.get().copied().unwrap_or(Mode::Off);
    let (blocks, bytes, largest, aside, back, pages) = {
        let held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        let aside: usize = held.values().map(|h| h.aside.1 - h.aside.0).sum();
        let back: usize = held.values().map(|h| h.back.len() * BLOCK).sum();
        let pages: Vec<usize> =
            if m == Mode::Count { held.values().flat_map(|h| (h.aside.0..h.aside.1).step_by(4096)).collect() } else { Vec::new() };
        (held.len(), held.values().map(|h| h.len).sum::<usize>(), held.values().map(|h| h.len).max().unwrap_or(0), aside, back, pages)
    };
    let c = |i: usize| COUNTS[i].load(Relaxed);
    let resident = if m == Mode::Count { resident(&pages).map_or("unknown".to_string(), |n| format!("{} MB", (n * 4096) >> 20)) } else { "-".into() };
    tracing::info!(
        "RT structure memory (DILIH_RT_ARENA_RESERVE={}): {blocks} blocks alive of {} MB (largest {} MB), {} MB {} commit; \
         committed again by touches {} MB; of the blocks' pages resident now (count) {resident}; since the start: blocks {}, \
         frees {}, touches {} (by the title's code {}), 64 KiB pages for kernel writes {}, our reads of a block {}, refused {}",
        if m == Mode::Reserve { "1" } else { "count" },
        bytes >> 20,
        largest >> 20,
        (aside - back.min(aside)) >> 20,
        if m == Mode::Reserve { "left out of" } else { "would be left out of" },
        back >> 20,
        c(BLOCKS),
        c(FREES),
        c(TOUCHES),
        c(BY_TITLE),
        c(BY_KERNEL),
        c(OURS),
        c(REFUSED),
    );
}

/// The line's thread and (`=1`) a fault handler of its own for when `crate::watch`'s (which asks
/// [`fault`] first) is not installed.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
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
    // SAFETY: a plain function that lives for the process.
    unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    let _ = std::thread::Builder::new().name("dilih-rtarena".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            line();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_whole_blocks_inside() {
        assert_eq!(mode_of(Some("count")), Mode::Count);
        assert_eq!(mode_of(Some(" 1 ")), Mode::Reserve);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(None), Mode::Off);
        const B: usize = BLOCK;
        assert_eq!(inside(B, 3 * B), (B, 4 * B));
        assert_eq!(inside(B + 256, 3 * B), (2 * B, 4 * B), "a block shared with a neighbour stays");
        assert_eq!(inside(B + 256, B), (2 * B, 2 * B), "none whole inside");
        assert_eq!(inside(B + 256, 100), (2 * B, 2 * B));
    }

    /// `=1` on a block of our own: decommitted when handed out, a touch and a kernel write commit
    /// their 64 KiB page, a free commits it all again, and our reads of it are counted.
    #[test]
    fn a_block_is_uncommitted_until_touched_and_whole_again_at_its_free() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let _ = MODE.set(Mode::Reserve);
        let len = 8 * BLOCK;
        // SAFETY: a fresh allocation of ours.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        let at = base + 256;
        allocated(at, len - 256, 0x1234);
        let st = |a: usize| state(a).map(|s| s.0);
        assert_eq!(st(base), Some(MEM_COMMIT), "the first block holds 256 bytes not the block's");
        assert_eq!(st(base + BLOCK), Some(MEM_RESERVE));
        assert!(fault(base + 2 * BLOCK + 8, 0, true));
        // SAFETY: committed by the fault path.
        unsafe { ((base + 2 * BLOCK + 8) as *mut u8).write_volatile(7) };
        commit_range(base + 5 * BLOCK + 1, 10);
        assert_eq!(st(base + 5 * BLOCK), Some(MEM_COMMIT));
        assert_eq!(st(base + 4 * BLOCK), Some(MEM_RESERVE));
        assert!(!fault(base + len + BLOCK, 0, false), "outside: not ours");
        let before = COUNTS[OURS].load(Relaxed);
        ours((base + 3 * BLOCK) as u64, 16, "test");
        assert_eq!(COUNTS[OURS].load(Relaxed), before + 1);
        freeing(at);
        for b in (BLOCK..len).step_by(BLOCK) {
            assert_eq!(st(base + b), Some(MEM_COMMIT), "block {b:#x} whole again");
        }
        // SAFETY: what the fault path committed keeps its byte.
        assert_eq!(unsafe { ((base + 2 * BLOCK + 8) as *const u8).read_volatile() }, 7);
        assert!(!fault(base + 3 * BLOCK, 0, false), "freed: no longer ours");
        // SAFETY: our own allocation.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }
}
