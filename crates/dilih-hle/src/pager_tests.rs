use super::*;
use std::cell::Cell;
use std::sync::atomic::AtomicBool;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualQuery,
};

struct Fake {
    used: Cell<u64>,
    budget: Cell<u64>,
    starved: Cell<bool>,
    peak: Cell<u64>,
}

impl Fake {
    fn new(budget: u64) -> Fake {
        Fake { used: Cell::new(0), budget: Cell::new(budget), starved: Cell::new(false), peak: Cell::new(0) }
    }
}

impl Ledger for Fake {
    fn used(&self) -> u64 {
        self.used.get()
    }
    fn set_used(&self, v: u64) {
        self.used.set(v)
    }
    fn budget(&self) -> u64 {
        self.budget.get()
    }
    fn starve(&self) {
        self.starved.set(true)
    }
    fn peak(&self) {
        self.peak.set(self.peak.get().max(self.used.get()))
    }
}

/// A reservation of `pages` arena pages of ours, released on drop.
struct Arena(usize);

impl Arena {
    fn new(pages: u32) -> Arena {
        // SAFETY: a fresh reservation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), pages as usize * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        Arena(at)
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        // SAFETY: ours.
        unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

fn committed(at: usize) -> bool {
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of our own address.
    unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    info.State == MEM_COMMIT
}

/// A resource map: `virtuals` and `physicals` counts, a page count, chunk sizes.
fn map(virtuals: u8, physicals: u8, kept: u16, sizes: &[u64]) -> Vec<u64> {
    assert_eq!(sizes.len(), usize::from(virtuals + physicals));
    let mut m = vec![0u64; 2 + 3 * sizes.len()];
    m[0] = u64::from(virtuals) | u64::from(physicals) << 8 | u64::from(kept) << 16;
    for (i, &s) in sizes.iter().enumerate() {
        m[2 + 3 * i + 2] = s;
    }
    m
}

fn dest(m: &[u64], i: usize) -> usize {
    m[2 + 3 * i + 1] as usize
}

fn set_kept(m: &mut [u64], kept: u16) {
    m[0] = m[0] & 0xFFFF | u64::from(kept) << 16;
}

#[test]
fn hands_out_blocks_and_slots_apart_and_takes_them_back() {
    let arena = Arena::new(64);
    let mut st = State::new(arena.0, 64, false, None);
    let t = Fake::new(u64::MAX);
    // A CPU block of 100 KiB, two CPU slots, one GPU slot.
    let mut m = map(2, 1, 0, &[100 << 10, 5000, 3000]);
    // SAFETY: a map of ours, laid out as the title's.
    assert!(unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) });
    let (block, cpu, gpu) = (dest(&m, 0), dest(&m, 1), dest(&m, 2));
    assert_eq!((block - arena.0) % (128 << 10), 0, "a block is aligned to its size");
    assert_ne!(cpu / PAGE, gpu / PAGE, "CPU and GPU slots never share a page");
    assert_eq!(m[1] as usize, block, "the map's base is its first chunk's");
    // The block's chunk rounded to 64 KiB, and two new small pages.
    assert_eq!(t.used(), (128 << 10) + 2 * PAGE as u64);
    assert_eq!(t.peak.get(), t.used());
    // Every byte handed out is committed: written without a fault.
    // SAFETY: committed by the hand-out.
    unsafe {
        std::ptr::write_bytes(block as *mut u8, 1, 100 << 10);
        std::ptr::write_bytes(cpu as *mut u8, 2, 5000);
        std::ptr::write_bytes(gpu as *mut u8, 3, 3000);
    }
    assert!(st.handed_out(block, 100 << 10) && st.handed_out(cpu, 5000));
    // SAFETY: as above.
    unsafe { free_map_in(&mut st, &t, m.as_mut_ptr().cast()) };
    assert_eq!(t.used(), 0);
    assert_eq!(st.counted, 0);
    assert!(!committed(block) && !committed(cpu) && !committed(gpu), "what went back is decommitted");
    assert!(!st.handed_out(block, 1));
    // All of it free again: the whole arena as one block.
    assert_eq!(st.buddy.take(6), Some(0));
}

#[test]
fn a_map_over_the_budget_is_refused_and_starves() {
    let arena = Arena::new(16);
    let mut st = State::new(arena.0, 16, false, None);
    let t = Fake::new(4 * PAGE as u64);
    let mut m = map(1, 0, 0, &[5 * PAGE as u64]);
    // SAFETY: as above.
    assert!(!unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) });
    assert!(t.starved.get());
    assert_eq!((t.used(), st.counted), (0, 0));
}

#[test]
fn a_map_that_does_not_fit_the_arena_gives_back_what_it_took() {
    let arena = Arena::new(8);
    let mut st = State::new(arena.0, 8, false, None);
    let t = Fake::new(u64::MAX);
    let mut m = map(2, 0, 0, &[4 * PAGE as u64, 8 * PAGE as u64]);
    // SAFETY: as above.
    assert!(!unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) });
    assert_eq!((t.used(), st.counted), (0, 0));
    assert!(!committed(arena.0));
    assert_eq!(st.buddy.take(3), Some(0), "the first block went back");
}

#[test]
fn releases_that_do_not_match_are_refused_as_breaches() {
    let arena = Arena::new(16);
    let mut st = State::new(arena.0, 16, false, None);
    let t = Fake::new(u64::MAX);
    let mut m = map(1, 1, 0, &[2 * PAGE as u64, 4096]);
    // SAFETY: as above.
    assert!(unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) });
    let used = t.used();
    // The block given back as a GPU chunk: refused.
    let before = breaches();
    assert!(st.unblock(dest(&m, 0), 2 * PAGE as u64, Kind::Gpu, "test").is_none());
    // Slots never handed out: refused.
    st.unslot(&t, dest(&m, 1) + 4096, 1, "test");
    // An address inside a block, not its start: refused.
    assert!(st.unblock(dest(&m, 0) + PAGE, PAGE as u64, Kind::Cpu, "test").is_none());
    assert!(breaches() >= before + 3);
    assert_eq!(t.used(), used);
    assert!(committed(dest(&m, 0)), "nothing refused was decommitted");
    // SAFETY: as above.
    unsafe { free_map_in(&mut st, &t, m.as_mut_ptr().cast()) };
    assert_eq!(t.used(), 0);
    // The same map again: every chunk is a breach, nothing changes.
    let before = breaches();
    // SAFETY: as above.
    unsafe { free_map_in(&mut st, &t, m.as_mut_ptr().cast()) };
    assert!(breaches() >= before + 2);
    assert_eq!(t.used(), 0);
}

#[test]
fn a_trimmed_chunk_keeps_its_first_slots_as_a_small_page() {
    let arena = Arena::new(16);
    let mut st = State::new(arena.0, 16, false, None);
    let t = Fake::new(u64::MAX);
    let mut m = map(1, 0, 0, &[PAGE as u64]);
    // SAFETY: as above.
    assert!(unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) });
    let at = dest(&m, 0);
    set_kept(&mut m, 3);
    // SAFETY: as above.
    unsafe { free_map_in(&mut st, &t, m.as_mut_ptr().cast()) };
    // Its 64 KiB stay counted, as the small page's; the first 3 slots stay out.
    assert_eq!(t.used(), PAGE as u64);
    assert!(committed(at));
    let mut small = map(1, 0, 0, &[4096]);
    // SAFETY: as above.
    assert!(unsafe { alloc_map_in(&mut st, &t, small.as_mut_ptr().cast()) });
    assert_eq!(dest(&small, 0), at + 3 * 4096, "the next small chunk takes the first free slot");
    // The kept slots and the new one back: the page empties and goes.
    st.unslot(&t, at, 3, "test");
    // SAFETY: as above.
    unsafe { free_map_in(&mut st, &t, small.as_mut_ptr().cast()) };
    assert_eq!(t.used(), 0);
    assert!(!committed(at));
}

static WRITING: AtomicBool = AtomicBool::new(false);

fn writing(_: usize, _: usize) -> bool {
    WRITING.load(Relaxed)
}

#[test]
fn a_block_a_read_still_writes_rests_until_it_is_done() {
    let arena = Arena::new(4);
    let mut st = State::new(arena.0, 4, false, Some(writing));
    let t = Fake::new(u64::MAX);
    let mut m = map(1, 0, 0, &[4 * PAGE as u64]);
    // SAFETY: as above.
    assert!(unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) });
    WRITING.store(true, Relaxed);
    // SAFETY: as above.
    unsafe { free_map_in(&mut st, &t, m.as_mut_ptr().cast()) };
    assert_eq!(t.used(), 0, "the title's count leaves at the release");
    assert!(committed(arena.0), "still written: it rests, committed");
    assert!(st.handed_out(arena.0, PAGE), "a read into it may still land");
    // SAFETY: as above.
    assert!(!unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) }, "no room while it rests");
    WRITING.store(false, Relaxed);
    // SAFETY: as above.
    assert!(unsafe { alloc_map_in(&mut st, &t, m.as_mut_ptr().cast()) }, "settled before the next block is taken");
    assert_eq!(dest(&m, 0), arena.0);
}

#[test]
fn the_buddy_allocator_splits_and_joins() {
    let mut b = Buddy::new(8);
    assert_eq!(b.take(0), Some(0));
    assert_eq!(b.take(1), Some(2));
    assert_eq!(b.take(2), Some(4));
    assert_eq!(b.take(0), Some(1));
    assert_eq!(b.take(0), None);
    for (at, order) in [(1, 0), (0, 0), (2, 1), (4, 2)] {
        b.give(at, order);
    }
    assert_eq!(b.take(3), Some(0), "all joined into one block again");
}

#[test]
fn small_page_bitmaps() {
    assert_eq!(longest_free(0), (0, 16));
    assert_eq!(longest_free(0b0000_0000_0001_1001), (5, 11));
    assert_eq!(first_fit(0b0111, 2), Some(3));
    assert_eq!(first_fit(0xFFFE, 1), Some(0));
    assert_eq!(first_fit(0xFFFF, 1), None);
    assert_eq!((slots_for(0), slots_for(4096), slots_for(4097), slots_for(61441)), (1, 1, 2, 16));
    assert_eq!((order_for(1), order_for(PAGE as u64), order_for(PAGE as u64 + 1), order_for(5 * PAGE as u64)), (0, 0, 1, 3));
}
