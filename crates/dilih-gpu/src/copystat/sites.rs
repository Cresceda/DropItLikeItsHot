//! (`DILIH_HEAP_SITES=1`; diagnostics builds; off unless given) Our own allocations alive, by
//! the code that made them.
//!
//! The process heap is ours, the graphics runtime's and the driver's together, and it grows
//! through a run (run AO199: 859 MB at the menu, 1,933 MB in the world, 2,831 MB ten minutes
//! later). [`super::OWN`] says how much of it is ours (run AO125: blocks up to 1 MiB 406 MB
//! at the start, 904 MB six minutes later, 300,000 more small blocks in the last four), not
//! whose in our code. Here blocks are followed from where they were made to their release:
//! every block of [`WHOLE`] bytes and more, and one in [`EVERY`] of the smaller ones, counted
//! [`EVERY`] times. A line every 30 s names the sites holding the most, each by its callers
//! (`crate::lockmeter::writer_name`: symbols where the program's are found).
//!
//! All of it is fixed tables of atomics: the allocator may not allocate. A followed block
//! that finds no free place in its part of the table is not followed (counted, "lost").

use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// One smaller block in this many is followed.
const EVERY: u64 = 64;
/// Blocks from this size are all followed.
const WHOLE: usize = 64 << 10;
const BLOCKS: usize = 1 << 17;
const SITES: usize = 4096;
const FRAMES: usize = 8;
const PROBE: usize = 8;

/// Followed blocks: where each is (0: a free place), and its site with the bytes it counts
/// for (site in the top 12 bits).
static AT: [AtomicUsize; BLOCKS] = [const { AtomicUsize::new(0) }; BLOCKS];
static OF: [AtomicU64; BLOCKS] = [const { AtomicU64::new(0) }; BLOCKS];
/// Sites: the stack's hash (0: free), its frames, the bytes alive and the blocks followed.
static KEY: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
static STACK: [[AtomicUsize; FRAMES]; SITES] = [const { [const { AtomicUsize::new(0) }; FRAMES] }; SITES];
static LIVE: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
static HELD: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
/// Smaller blocks seen, and blocks not followed for want of a place.
static SEEN: AtomicU64 = AtomicU64::new(0);
static LOST: AtomicU64 = AtomicU64::new(0);

/// 0 not asked yet, 1 off, 2 on.
static ON: AtomicU8 = AtomicU8::new(0);

/// `DILIH_HEAP_SITES=1`, read without allocating (this runs inside the allocator).
fn on() -> bool {
    match ON.load(Relaxed) {
        0 => {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetEnvironmentVariableW(name: *const u16, buffer: *mut u16, size: u32) -> u32;
            }
            let name: [u16; 17] = std::array::from_fn(|i| b"DILIH_HEAP_SITES\0"[i] as u16);
            let mut value = [0u16; 4];
            // SAFETY: a NUL-terminated name and a buffer of the size given.
            let len = unsafe { GetEnvironmentVariableW(name.as_ptr(), value.as_mut_ptr(), 4) };
            let on = len == 1 && value[0] == u16::from(b'1');
            ON.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
        state => state == 2,
    }
}

fn place(at: usize) -> usize {
    ((at >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) & (BLOCKS - 1)
}

/// A block of `size` bytes was made at `at`, or released there.
#[inline]
pub(super) fn note(at: *mut u8, size: usize, made: bool) {
    if !on() {
        return;
    }
    if !made {
        return freed(at as usize);
    }
    let times = if size >= WHOLE {
        1
    } else if SEEN.fetch_add(1, Relaxed).is_multiple_of(EVERY) {
        EVERY
    } else {
        return;
    };
    let mut stack = [std::ptr::null_mut(); FRAMES];
    let mut hash = 0u32;
    // SAFETY: room for `FRAMES` frames; the call allocates nothing. The three frames skipped
    // are this function's and the allocator's.
    unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(3, FRAMES as u32, stack.as_mut_ptr(), &mut hash) };
    follow(at as usize, size as u64 * times, u64::from(hash) | 1 << 32, &stack.map(|f| f as usize));
}

/// Follows the block at `at`, counting for `bytes`, made by the stack `frames` of hash `key`.
fn follow(at: usize, bytes: u64, key: u64, frames: &[usize; FRAMES]) {
    let Some(site) = (0..PROBE).map(|i| (key as usize + i) % SITES).find(|&s| {
        KEY[s].load(Relaxed) == key
            || KEY[s].compare_exchange(0, key, Relaxed, Relaxed).is_ok_and(|_| {
                for (kept, frame) in STACK[s].iter().zip(frames) {
                    kept.store(*frame, Relaxed);
                }
                true
            })
            || KEY[s].load(Relaxed) == key
    }) else {
        LOST.fetch_add(1, Relaxed);
        return;
    };
    let first = place(at);
    for i in 0..PROBE {
        let slot = (first + i) & (BLOCKS - 1);
        if AT[slot].compare_exchange(0, usize::MAX, Relaxed, Relaxed).is_ok() {
            OF[slot].store((site as u64) << 52 | bytes.min((1 << 52) - 1), Relaxed);
            AT[slot].store(at, Relaxed);
            LIVE[site].fetch_add(bytes, Relaxed);
            HELD[site].fetch_add(1, Relaxed);
            return;
        }
    }
    LOST.fetch_add(1, Relaxed);
}

fn freed(at: usize) {
    let first = place(at);
    for i in 0..PROBE {
        let slot = (first + i) & (BLOCKS - 1);
        if AT[slot].load(Relaxed) == at {
            let of = OF[slot].load(Relaxed);
            AT[slot].store(0, Relaxed);
            let site = (of >> 52) as usize;
            LIVE[site].fetch_sub(of & ((1 << 52) - 1), Relaxed);
            HELD[site].fetch_sub(1, Relaxed);
            return;
        }
    }
}

/// The `n` sites holding the most: bytes alive, blocks followed, frames.
fn top(n: usize) -> (Vec<(u64, u64, [usize; FRAMES])>, usize) {
    let mut sites: Vec<(u64, u64, usize)> =
        (0..SITES).filter(|&s| KEY[s].load(Relaxed) != 0).map(|s| (LIVE[s].load(Relaxed), HELD[s].load(Relaxed), s)).collect();
    let known = sites.len();
    sites.sort_unstable_by(|a, b| b.cmp(a));
    (sites.into_iter().take(n).map(|(bytes, held, s)| (bytes, held, std::array::from_fn(|f| STACK[s][f].load(Relaxed)))).collect(), known)
}

/// The line, every 30 s with the memory lines.
pub(super) fn line() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if !on() || now < LAST.load(Relaxed) + 30_000 {
        return;
    }
    LAST.store(now, Relaxed);
    let (sites, known) = top(16);
    let text: Vec<String> = sites
        .iter()
        .map(|(bytes, held, frames)| {
            let callers: Vec<String> = frames
                .iter()
                .take_while(|f| **f != 0)
                .map(|&f| {
                    let name = crate::lockmeter::writer_name(f as u64);
                    name.split_once(" = ").map_or(name.clone(), |(_, n)| n.to_owned())
                })
                .collect();
            format!("{} MB in {held} followed: {}", bytes >> 20, callers.join(" < "))
        })
        .collect();
    tracing::info!(
        "our own allocations by where they were made (DILIH_HEAP_SITES; every block of {} KiB and more, one in {EVERY} of the smaller \
         counted {EVERY} times), the {} holding the most of {known} sites, {} blocks not followed for want of room: {}",
        WHOLE >> 10,
        text.len(),
        LOST.load(Relaxed),
        text.join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blocks are counted for their site while they live. (Addresses and keys no real block
    /// or stack has, so the allocator's own notes, if the switch is on, do not meet them.)
    #[test]
    fn a_site_holds_its_blocks_until_they_are_released() {
        let (a, b) = (0xA11C_0000_0000_0001u64, 0xA11C_0000_0000_0002u64);
        let frames = |n: usize| std::array::from_fn::<usize, FRAMES, _>(|i| if i < 2 { n + i } else { 0 });
        follow(0xF000_0000_0010, 3 << 20, a, &frames(100));
        follow(0xF000_0000_0020, 5 << 20, a, &frames(100));
        follow(0xF000_0000_0030, 64 << 20, b, &frames(200));
        let of = |key: u64| {
            let s = (0..SITES).find(|&s| KEY[s].load(Relaxed) == key).expect("the site is kept");
            (LIVE[s].load(Relaxed), HELD[s].load(Relaxed), STACK[s][0].load(Relaxed), STACK[s][2].load(Relaxed))
        };
        assert_eq!(of(a), (8 << 20, 2, 100, 0));
        assert_eq!(of(b), (64 << 20, 1, 200, 0));
        let (sites, known) = top(1);
        assert!(known >= 2);
        assert_eq!(sites[0].0, 64 << 20);
        freed(0xF000_0000_0020);
        freed(0xF000_0000_0040); // never followed: nothing changes
        assert_eq!(of(a), (3 << 20, 1, 100, 0));
        freed(0xF000_0000_0010);
        freed(0xF000_0000_0030);
        assert_eq!((of(a).0, of(b).0), (0, 0));
    }
}
