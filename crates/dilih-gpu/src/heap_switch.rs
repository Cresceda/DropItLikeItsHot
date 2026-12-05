//! `DILIH_ALLOC=mimalloc`, in a build with the cargo feature `mimalloc`: our
//! own allocations (the Rust code of every crate in the process) come from
//! mimalloc (MIT) and not from the process heap.
//!
//! Off twice over. Without the feature (the default: `cargo build --release
//! -p dilih`) this module is not built, nothing of mimalloc is in the
//! program and its allocations are the system's heap's exactly as they
//! were; the switch does nothing there, and `dilih run` says so if it is
//! set. With the feature (`--features mimalloc`, or `scripts\build-fast.ps1
//! -Mimalloc`) the system's heap serves still, unless the switch says
//! `mimalloc`: one program runs either way, so the two can be compared
//! without a second build between them.
//!
//! Why it may pay: the process heap is one heap for our threads, the
//! graphics runtime and the driver (1.5 GB of it in a run's memory map), and
//! our threads make and free many small blocks a frame (lists, steps,
//! tables) on a dozen threads at once: the title's recording threads, those
//! that translate lists, the one that prepares submissions, the one that
//! copies back. mimalloc keeps free blocks per thread, so those threads meet
//! less often in the heap. Another fork measured it on its own code, matched
//! views: 44.6 -> 41.5 ms a frame at 8,500 to 12,000 draws, and at 6,500 to
//! 8,500 the median 34.9 -> 34.1 with the spikes gone (mean 50.0 -> 34.1).
//! In a game not measured here yet: hence a feature and a switch, both off.
//!
//! What a block costs on this PC (Ryzen 7 9800X3D; `what_a_block_costs`
//! below, in a debug test build: made and released, 64 held at a time, wall
//! time over all blocks), the Windows heap against mimalloc:
//!
//! | block          | 1 thread     | 6 threads     | 12 threads    |
//! |----------------|--------------|---------------|---------------|
//! | 16-512 bytes   | 40 / 24 ns   | 12 / 6 ns     | 7 / 4 ns      |
//! | 1-64 KiB       | 192 / 45 ns  | 246 / 12 ns   | 358 / 15 ns   |
//! | 128 KiB-1 MiB  | 1.9 / 0.15 us | 3.7 / 0.05 us | 4.9 / 0.04 us |
//!
//! Small blocks cost half; from a kibibyte up the Windows heap gets no
//! faster with more threads at it (six threads: 1.5 us of each thread's
//! time a block, they wait for one another), mimalloc does.
//!
//! The choice is made once, at the process's first allocation (before
//! `main`, while there is one thread of ours), from the environment, read
//! without allocating. Every block is then made and released by the same
//! allocator: nothing ever changes it afterwards.
//!
//! Diagnostics builds keep the system's heap, counted (`copystat`'s
//! `Counting`); the switch is not read there.
//!
//! In a build with the feature mimalloc is linked in, chosen or not. Not
//! chosen, what is left of it: its start-up before `main` (its settings
//! read, address space set aside for its page map; no memory of ours comes
//! from it) and a call at each thread's end that returns at once; an
//! allocation of ours costs one more load and branch than in a build
//! without the feature.
//!
//! mimalloc reads its own settings from the environment too (`MIMALLOC_*`,
//! see its readme): `MIMALLOC_PURGE_DELAY` (ms before freed memory goes back
//! to the system, 1000) and `MIMALLOC_SHOW_STATS=1` (a summary when the
//! process ends by itself, which a game run seldom does) are the ones of use
//! here.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

const UNSET: u8 = 0;
const SYSTEM: u8 = 1;
const MIMALLOC: u8 = 2;

/// Which allocator serves, once the first allocation has asked.
static WHICH: AtomicU8 = AtomicU8::new(UNSET);

/// The system's heap or mimalloc, by [`WHICH`].
pub struct Switched;

#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: Switched = Switched;

/// Whether the switch's text (UTF-16, as the system keeps the environment)
/// asks for mimalloc: `mimalloc`, `mi` or `1`, in either case, spaces around
/// it let go. Anything else (unset, `0`, `system`, a typo) is the system's
/// heap.
fn asks(value: &[u16]) -> bool {
    let space = |u: &u16| *u == u16::from(b' ') || *u == u16::from(b'\t');
    let start = value.iter().position(|u| !space(u)).unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|u| !space(u))
        .map_or(start, |at| at + 1);
    let text = &value[start..end];
    let is = |word: &str| {
        text.len() == word.len()
            && text
                .iter()
                .zip(word.bytes())
                .all(|(&u, b)| u8::try_from(u).is_ok_and(|u| u.eq_ignore_ascii_case(&b)))
    };
    is("mimalloc") || is("mi") || is("1")
}

/// `DILIH_ALLOC`, read into the stack: this runs inside the first
/// allocation, where nothing may allocate.
fn asked() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetEnvironmentVariableW(name: *const u16, buffer: *mut u16, size: u32) -> u32;
    }
    const NAME: [u16; 12] = {
        let text = b"DILIH_ALLOC\0";
        let mut name = [0u16; 12];
        let mut i = 0;
        while i < text.len() {
            name[i] = text[i] as u16;
            i += 1;
        }
        name
    };
    let mut value = [0u16; 32];
    // SAFETY: a NUL-terminated name and a buffer of the size given.
    let len =
        unsafe { GetEnvironmentVariableW(NAME.as_ptr(), value.as_mut_ptr(), value.len() as u32) }
            as usize;
    // 0: not set (or empty). As long as the buffer or longer: it did not
    // fit, and no value that asks for mimalloc is that long.
    len > 0 && len < value.len() && asks(&value[..len])
}

/// Makes the choice, once.
#[cold]
#[inline(never)]
fn choose() -> bool {
    let which = if asked() { MIMALLOC } else { SYSTEM };
    // (Two threads here at once read the same environment and so store the
    // same answer; whoever stored first is taken all the same.)
    match WHICH.compare_exchange(UNSET, which, Relaxed, Relaxed) {
        Ok(_) => which == MIMALLOC,
        Err(chosen) => chosen == MIMALLOC,
    }
}

#[inline(always)]
fn mimalloc_serves() -> bool {
    match WHICH.load(Relaxed) {
        MIMALLOC => true,
        SYSTEM => false,
        _ => choose(),
    }
}

// SAFETY: every call goes to one of two allocators unchanged, and always to
// the same one: [`WHICH`] is set before the first block is handed out and
// never changes after.
unsafe impl GlobalAlloc for Switched {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe {
            if mimalloc_serves() {
                mimalloc::MiMalloc.alloc(layout)
            } else {
                System.alloc(layout)
            }
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe {
            if mimalloc_serves() {
                mimalloc::MiMalloc.alloc_zeroed(layout)
            } else {
                System.alloc_zeroed(layout)
            }
        }
    }

    #[inline]
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on; the block came from the
        // allocator that serves.
        unsafe {
            if mimalloc_serves() {
                mimalloc::MiMalloc.dealloc(at, layout)
            } else {
                System.dealloc(at, layout)
            }
        }
    }

    #[inline]
    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: as above.
        unsafe {
            if mimalloc_serves() {
                mimalloc::MiMalloc.realloc(at, layout, size)
            } else {
                System.realloc(at, layout, size)
            }
        }
    }
}

/// Which allocator our own blocks come from, for the run's first lines.
pub fn name() -> &'static str {
    if cfg!(feature = "diagnostics") {
        return "the system's heap, counted (a diagnostics build: DILIH_ALLOC is not read)";
    }
    if mimalloc_serves() {
        "mimalloc (DILIH_ALLOC=mimalloc)"
    } else {
        "the system's heap (this build has mimalloc in it: DILIH_ALLOC=mimalloc chooses it)"
    }
}

/// Whether mimalloc serves (never in a diagnostics build).
pub fn mimalloc_on() -> bool {
    !cfg!(feature = "diagnostics") && mimalloc_serves()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    /// `mimalloc`, `mi` and `1` ask for it, whatever their case and with
    /// spaces around; everything else leaves the system's heap.
    #[test]
    fn only_its_own_names_ask_for_mimalloc() {
        for yes in [
            "mimalloc",
            "MiMalloc",
            "MIMALLOC",
            "mi",
            "MI",
            "1",
            " mimalloc ",
            "\t1 ",
        ] {
            assert!(asks(&wide(yes)), "{yes:?}");
        }
        for no in [
            "",
            " ",
            "0",
            "system",
            "heap",
            "mimalloc2",
            "mim",
            "11",
            "m i",
            "mimallo",
            "on",
            "true",
            "\u{ff4d}\u{ff49}",
        ] {
            assert!(!asks(&wide(no)), "{no:?}");
        }
    }

    /// Once made, the choice is never made again: every later look gives
    /// the same allocator.
    #[test]
    fn the_choice_is_made_and_stays() {
        // (The test program's own first allocation chose long ago.)
        let first = mimalloc_serves();
        assert_ne!(WHICH.load(Relaxed), UNSET);
        for _ in 0..3 {
            assert_eq!(mimalloc_serves(), first);
        }
        assert_eq!(mimalloc_on(), first && !cfg!(feature = "diagnostics"));
        assert!(!name().is_empty());
    }

    /// The choice is what the switch said when the test program started:
    /// with `DILIH_ALLOC=mimalloc` in its environment this whole program,
    /// every test of the crate in it, runs on mimalloc.
    #[test]
    fn the_choice_follows_the_switch() {
        let switch = std::env::var("DILIH_ALLOC").is_ok_and(|v| asks(&wide(&v)));
        assert_eq!(mimalloc_serves(), switch);
        assert_eq!(
            name().starts_with("mimalloc"),
            switch && !cfg!(feature = "diagnostics")
        );
    }

    /// What every allocator behind the switch must do, on `heap`: blocks of
    /// every size and alignment the layer asks for come aligned, zeroed
    /// where asked, hold their bytes across a growth and a shrink, and can
    /// be released by another thread than the one that made them.
    fn serves(heap: &'static (dyn GlobalAlloc + Sync)) {
        let sizes = [
            1usize,
            7,
            16,
            24,
            100,
            1024,
            4096,
            65_536,
            300_000,
            1 << 20,
            (4 << 20) + 5,
        ];
        let aligns = [1usize, 8, 16, 64, 4096, 65_536];
        let mut kept: Vec<(usize, Layout)> = Vec::new();
        for &size in &sizes {
            for &align in &aligns {
                let layout = Layout::from_size_align(size, align).unwrap();
                // SAFETY: a non-zero size; the block is written within its
                // size and released with its layout.
                unsafe {
                    let at = heap.alloc_zeroed(layout);
                    assert!(!at.is_null(), "{size} bytes at {align}");
                    assert_eq!(at as usize % align, 0, "{size} bytes at {align}");
                    assert!(
                        std::slice::from_raw_parts(at, size).iter().all(|&b| b == 0),
                        "{size} bytes at {align} zeroed"
                    );
                    for i in (0..size).step_by(61) {
                        at.add(i).write((i % 251) as u8);
                    }
                    // Grown: the bytes written stay, the block stays aligned.
                    let grown = heap.realloc(at, layout, size * 2 + 3);
                    assert!(!grown.is_null());
                    assert_eq!(grown as usize % align, 0, "{size} bytes at {align}, grown");
                    for i in (0..size).step_by(61) {
                        assert_eq!(
                            grown.add(i).read(),
                            (i % 251) as u8,
                            "{size} bytes at {align}, grown, byte {i}"
                        );
                    }
                    // Shrunk again.
                    let layout = Layout::from_size_align(size * 2 + 3, align).unwrap();
                    let shrunk = heap.realloc(grown, layout, size);
                    assert!(!shrunk.is_null());
                    assert_eq!(
                        shrunk as usize % align,
                        0,
                        "{size} bytes at {align}, shrunk"
                    );
                    for i in (0..size).step_by(61) {
                        assert_eq!(
                            shrunk.add(i).read(),
                            (i % 251) as u8,
                            "{size} bytes at {align}, shrunk, byte {i}"
                        );
                    }
                    kept.push((
                        shrunk as usize,
                        Layout::from_size_align(size, align).unwrap(),
                    ));
                }
            }
        }
        // Released by another thread, as a list's memory is by the thread
        // that translates it.
        std::thread::spawn(move || {
            for (at, layout) in kept {
                // SAFETY: a block of this heap with the layout it has now.
                unsafe { heap.dealloc(at as *mut u8, layout) };
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_systems_heap_serves() {
        serves(&System);
    }

    #[test]
    fn mimalloc_serves_the_same() {
        serves(&mimalloc::MiMalloc);
    }

    /// For a report, not a check (`--ignored --nocapture`): what a pair of
    /// allocation and release costs on each allocator, on this PC, with as
    /// many threads at it as translate lists and prepare submissions
    /// together. Sizes as lists and steps have them.
    #[test]
    #[ignore = "a measurement: run with --ignored --nocapture"]
    fn what_a_block_costs() {
        fn round(
            heap: &'static (dyn GlobalAlloc + Sync),
            threads: usize,
            sizes: &'static [usize],
        ) -> f64 {
            const ROUNDS: usize = 200_000;
            let began = std::time::Instant::now();
            let workers: Vec<_> = (0..threads)
                .map(|t| {
                    std::thread::spawn(move || {
                        let mut held: Vec<(usize, Layout)> = Vec::with_capacity(64);
                        let mut seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(t as u64 + 1);
                        for _ in 0..ROUNDS {
                            seed = seed
                                .wrapping_mul(6_364_136_223_846_793_005)
                                .wrapping_add(1_442_695_040_888_963_407);
                            let size = sizes[(seed >> 33) as usize % sizes.len()];
                            let layout = Layout::from_size_align(size, 8).unwrap();
                            // SAFETY: a non-zero size, written within it, released with its layout.
                            unsafe {
                                let at = heap.alloc(layout);
                                at.write(1);
                                held.push((at as usize, layout));
                                if held.len() == 64 {
                                    for (at, layout) in held.drain(..) {
                                        heap.dealloc(at as *mut u8, layout);
                                    }
                                }
                            }
                        }
                        for (at, layout) in held {
                            // SAFETY: as above.
                            unsafe { heap.dealloc(at as *mut u8, layout) };
                        }
                    })
                })
                .collect();
            for w in workers {
                w.join().unwrap();
            }
            began.elapsed().as_nanos() as f64 / (ROUNDS * threads) as f64
        }
        const SMALL: &[usize] = &[16, 24, 32, 48, 64, 96, 128, 256, 512];
        const MIDDLE: &[usize] = &[1024, 4096, 8192, 16_384, 32_768, 65_536];
        const LARGE: &[usize] = &[131_072, 262_144, 524_288, 1 << 20];
        for (what, sizes) in [
            ("16-512 bytes", SMALL),
            ("1-64 KiB", MIDDLE),
            ("128 KiB-1 MiB", LARGE),
        ] {
            for threads in [1usize, 6, 12] {
                // (Each twice, the second taken: the first warms the heap.)
                let system = {
                    round(&System, threads, sizes);
                    round(&System, threads, sizes)
                };
                let mi = {
                    round(&mimalloc::MiMalloc, threads, sizes);
                    round(&mimalloc::MiMalloc, threads, sizes)
                };
                println!(
                    "{what}, {threads} threads: the system's heap {system:.0} ns a block, mimalloc {mi:.0} ns"
                );
            }
        }
    }
}

/// (`DILIH_MI_PURGE_MS=<ms>`, `DILIH_MI_COMMIT_ON_DEMAND=1`, live; unset: mimalloc's own) Two
/// of mimalloc's settings, set while the program runs (`mi_option_set`), when mimalloc serves:
/// how long freed memory waits before it goes back to the system (`purge_delay`: 1000 ms in
/// this mimalloc, v3.3; 0 at once) and whether a page of its blocks is committed only as it is
/// used (`page_commit_on_demand`: off, a whole page committed when it is taken). AO250 (mimalloc
/// on) had 4.5 GB more of "the driver's and other private memory" than AO232 (the system's heap)
/// against 1.55 GB less process heap, 1,538 MB of it committed and never touched: what of that
/// is mimalloc's held memory is what these trade, against more calls to the system for memory.
/// Read once a second (`crate::lowvram::tick`); said when changed.
pub(crate) fn tune() {
    use std::sync::atomic::AtomicU64;
    static PURGE: crate::live::Switch = crate::live::Switch::new("DILIH_MI_PURGE_MS", purge_ms);
    static ON_DEMAND: crate::live::Switch = crate::live::Switch::new("DILIH_MI_COMMIT_ON_DEMAND", crate::live::one);
    /// What was set last (`u64::MAX - 1`: nothing yet).
    static SET: [AtomicU64; 2] = [const { AtomicU64::new(u64::MAX - 1) }; 2];
    if WHICH.load(Relaxed) != MIMALLOC {
        return;
    }
    let now = [PURGE.get(), ON_DEMAND.get()];
    for (i, (&value, option)) in now.iter().zip([PURGE_DELAY, PAGE_COMMIT_ON_DEMAND]).enumerate() {
        // (`u64::MAX`: unset, left as mimalloc has it.)
        if SET[i].swap(value, Relaxed) == value || value == u64::MAX {
            continue;
        }
        mi_set(option, value);
        tracing::info!(option, value, "mimalloc setting set (DILIH_MI_PURGE_MS, DILIH_MI_COMMIT_ON_DEMAND)");
    }
}

/// `DILIH_MI_PURGE_MS`'s value: ms, at most a minute; `u64::MAX` unset or not a number.
fn purge_ms(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse::<u64>().ok()).map_or(u64::MAX, |ms| ms.min(60_000))
}

/// mimalloc v3.3's numbers of the settings (`mi_option_e` in its `mimalloc.h`).
const PURGE_DELAY: i32 = 15;
const PAGE_COMMIT_ON_DEMAND: i32 = 40;

fn mi_set(option: i32, value: u64) {
    unsafe extern "C" {
        fn mi_option_set(option: i32, value: std::ffi::c_long);
    }
    // SAFETY: mimalloc's own call, safe at any time; the option is one of its settings.
    unsafe { mi_option_set(option, value.min(i32::MAX as u64) as std::ffi::c_long) };
}
