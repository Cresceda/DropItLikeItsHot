use super::*;

const K64: usize = 64 << 10;

#[test]
fn the_switch_reads_its_modes() {
    assert_eq!(read_mode(None), 0);
    assert_eq!(read_mode(Some("0")), 0);
    assert_eq!(read_mode(Some(" 1 ")), u64::from(ON));
    assert_eq!(read_mode(Some("verify")), u64::from(VERIFY));
    assert_eq!(read_mode(Some("count")), u64::from(COUNT));
    assert_eq!(read_mode(Some("yes")), 0);
}

#[test]
fn only_whole_pages_inside_a_copy_are_given_back() {
    assert_eq!(inside(0x10000, 0x20000), (0x10000, 0x20000));
    // The edge pages are shared with the neighbours: they stay.
    assert_eq!(inside(0x10010, 0x1fff0), (0x11000, 0x1f000));
    // Nothing whole inside.
    assert_eq!(inside(0x10010, 0x10ff0), (0x11000, 0x11000));
}

#[test]
fn ranges_merge_and_cover() {
    let mut r = Vec::new();
    add_range(&mut r, 0x3000, 0x4000);
    add_range(&mut r, 0x1000, 0x2000);
    assert_eq!(r, [(0x1000, 0x2000), (0x3000, 0x4000)]);
    assert!(!covers(&r, 0x1000, 0x4000));
    add_range(&mut r, 0x2000, 0x3000);
    assert_eq!(r, [(0x1000, 0x4000)]);
    assert!(covers(&r, 0x1000, 0x4000) && covers(&r, 0x1800, 0x2800) && !covers(&r, 0x800, 0x2000));
    add_range(&mut r, 0x5000, 0x5000);
    assert_eq!(r.len(), 1);
}

#[test]
fn a_copy_is_taken_once_and_not_over_another_or_too_small() {
    let mut b = Book::default();
    assert_eq!(b.take(0x10_0000, 0x14_0000, 1, K64), Some((0x10_0000, 0x14_0000)));
    // Over one taken: refused, whichever way it overlaps.
    assert_eq!(b.take(0x10_0000, 0x14_0000, 2, K64), None);
    assert_eq!(b.take(0x0f_0000, 0x10_1000, 3, PAGE), None);
    assert_eq!(b.take(0x13_f000, 0x15_0000, 4, PAGE), None);
    // Too few whole pages inside.
    assert_eq!(b.take(0x20_0000, 0x20_8000, 5, K64), None);
    // Beside it: taken.
    assert!(b.take(0x14_0000, 0x15_0000, 6, K64).is_some());
    assert_eq!(b.bytes(), 0x5_0000);
    assert_eq!(b.over(0x13_ffff, 0x14_0001), [0x10_0000, 0x14_0000]);
    assert!(b.over(0x15_0000, 0x16_0000).is_empty());
}

#[test]
fn only_a_copy_given_back_is_the_master() {
    let mut b = Book::default();
    b.take(0x10_0000, 0x14_0000, 1, K64);
    // =verify: taken in the books only: not kept, not spared.
    assert!(b.master(0x10_0000).is_none());
    b.held.get_mut(&0x10_0000).unwrap().gone = true;
    assert!(b.master(0x10_0000).is_some());
    assert!(b.master(0x10_1000).is_none());
}

#[test]
fn a_write_of_the_whole_copy_makes_title_memory_the_truth_again() {
    let mut b = Book::default();
    let t = Instant::now();
    b.take(0x10_0000, 0x14_0000, 1, K64);
    // In two halves: still taken after the first.
    assert!(b.event(0x10_0000, 0x2_0000, t).is_empty());
    assert!(b.held[&0x10_0000].partial.is_some());
    let left = b.event(0x12_0000, 0x2_0000, t);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].serial, 1);
    assert!(b.held.is_empty() && b.by_serial.is_empty());
}

#[test]
fn a_copy_covered_in_part_leaves_only_if_nothing_was_given_back() {
    let mut b = Book::default();
    let t = Instant::now();
    b.take(0x10_0000, 0x14_0000, 1, K64);
    b.take(0x20_0000, 0x24_0000, 2, K64);
    b.take(0x30_0000, 0x34_0000, 3, K64);
    b.held.get_mut(&0x20_0000).unwrap().gone = true;
    assert!(b.event(0x10_0000, 0x1000, t).is_empty());
    assert!(b.event(0x20_0000, 0x1000, t).is_empty());
    // While the rest may still come, the one given back is the master: its refresh reads nothing (the
    // pages beside the new bytes hold zeros).
    assert!(b.master(0x20_0000).is_some());
    let (left, kept) = b.overdue(t + Duration::from_secs(4), Duration::from_secs(5));
    assert!(left.is_empty() && kept.is_empty());
    let (left, kept) = b.overdue(t + Duration::from_secs(5), Duration::from_secs(5));
    // =verify's (nothing given back) leaves; =1's stays the master for good, found once.
    assert_eq!(left.iter().map(|e| e.serial).collect::<Vec<_>>(), [1]);
    assert_eq!(left[0].covered, [(0x10_0000, 0x10_1000)]);
    assert_eq!(kept, [(0x20_0000, 0x4_0000)]);
    assert!(b.held[&0x20_0000].poisoned && b.master(0x20_0000).is_some());
    let (left, kept) = b.overdue(t + Duration::from_secs(60), Duration::from_secs(5));
    assert!(left.is_empty() && kept.is_empty());
    // The one nothing wrote stays; the master kept for good still leaves when the title ends it whole.
    assert_eq!(b.held.len(), 2);
    assert_eq!(b.event(0x20_0000, 0x4_0000, t).len(), 1);
    assert!(b.held.contains_key(&0x30_0000) && b.held.len() == 1);
}

#[test]
fn a_write_beside_a_copy_does_not_touch_it() {
    let mut b = Book::default();
    let t = Instant::now();
    // A copy that does not start on a page: its edge pages stay in title memory.
    b.take(0x10_0800, 0x14_0800, 1, K64);
    assert_eq!(b.held[&0x10_0800].pages, (0x10_1000, 0x14_0000));
    // A neighbour in the same 64 KiB block, before and after.
    assert!(b.event(0x10_0000, 0x800, t).is_empty());
    assert!(b.event(0x14_0800, 0x800, t).is_empty());
    assert!(b.held[&0x10_0800].partial.is_none());
    // On its edge bytes alone: a write in part, nothing given back was covered.
    assert!(b.event(0x10_0800, 0x100, t).is_empty());
    assert!(b.held[&0x10_0800].partial.is_some());
    assert!(b.held[&0x10_0800].covered.is_empty());
}

#[test]
fn dead_bytes_and_a_copy_that_went_leave_the_book() {
    let mut b = Book::default();
    let t = Instant::now();
    b.take(0x10_0000, 0x14_0000, 1, K64);
    b.take(0x14_0000, 0x18_0000, 2, K64);
    b.take(0x30_0000, 0x34_0000, 3, K64);
    // A free or a mapping change over both, whole.
    let dead = b.event(0x10_0000, 0x8_0000, t);
    assert_eq!(dead.iter().map(|e| e.serial).collect::<Vec<_>>(), [1, 2]);
    assert!(b.copy_gone(7).is_none());
    assert_eq!(b.copy_gone(3).map(|e| e.end), Some(0x34_0000));
    assert!(b.held.is_empty() && b.by_serial.is_empty());
}

#[test]
fn only_one_whole_allocation_of_the_titles_is_a_unit() {
    let mut a = BTreeMap::new();
    a.insert(0x10_0000usize, 0x4_0000usize);
    a.insert(0x20_0000, 0x3_8000);
    // The copy is the allocation.
    assert!(one_allocation(&a, 0x10_0000, 0x14_0000));
    // The texture ends short of its allocation's last 64 KiB page, or the allocation short of the texture's.
    assert!(one_allocation(&a, 0x20_0000, 0x23_4000));
    assert!(one_allocation(&a, 0x20_0000, 0x24_0000));
    // A part of an allocation, more than one, or none.
    assert!(!one_allocation(&a, 0x10_0000, 0x12_0000));
    assert!(!one_allocation(&a, 0x10_0000, 0x18_0000));
    assert!(!one_allocation(&a, 0x10_1000, 0x14_0000));
    assert!(!one_allocation(&a, 0x30_0000, 0x34_0000));
}

#[test]
fn a_known_event_moves_the_counters_of_its_blocks() {
    // Far from any other test's addresses.
    let at = 0x7000_0000_0000usize;
    let before = gens(at, at + 4 * K64);
    bump(at + K64, 1);
    assert_eq!(gens(at, at + 4 * K64), before + 1);
    // Another block: this range does not see it.
    bump(at + 8 * K64, K64);
    assert_eq!(gens(at, at + 4 * K64), before + 1);
    bump(at + K64 - 1, 2);
    assert_eq!(gens(at, at + 4 * K64), before + 3);
}

/// What the pool is: a section in the page file, reserved, committed page by page through a view, shown
/// through more than one view. Windows gives single pages of it back, through one view, for all.
#[cfg(windows)]
#[test]
fn windows_gives_single_pages_of_a_section_back() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEM_COMMIT, MapViewOfFile, PAGE_READWRITE, SEC_RESERVE, UnmapViewOfFile, VirtualAlloc,
    };
    const LEN: usize = 4 << 20;
    // SAFETY: a section of our own, two views of it, all released at the end.
    unsafe {
        let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_RESERVE, 0, LEN as u32, std::ptr::null());
        assert!(!section.is_null());
        let a = MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, LEN).Value as usize;
        let b = MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, LEN).Value as usize;
        assert!(a != 0 && b != 0);
        assert!(!VirtualAlloc(a as *mut _, LEN, MEM_COMMIT, PAGE_READWRITE).is_null());
        let (va, vb) = (std::slice::from_raw_parts_mut(a as *mut u8, LEN), std::slice::from_raw_parts(b as *const u8, LEN));
        va.fill(0xa5);
        assert!(vb.iter().all(|&x| x == 0xa5));
        let pages = |at: usize, len: usize| os::pages(at, at + len).collect::<Vec<_>>();
        assert!(os::valid(&pages(a, LEN)).unwrap().iter().all(|&v| v));

        // Out of the working set (=verify's watch): nothing lost, and a touch shows.
        let (first, n) = (a + K64, 8 * K64);
        os::out(first, n);
        assert!(os::valid(&pages(first, n)).unwrap().iter().all(|&v| !v));
        assert_eq!(va[K64 + 5], 0xa5);
        let v = os::valid(&pages(first, n)).unwrap();
        assert!(v[0] && v[1..].iter().all(|&x| !x));

        // Given back (=1) through one view, in whose working set the pages are (the taker has just read
        // them), while the other view still shows them: the bytes are gone for both, the views stay one
        // memory, the neighbours are untouched.
        let (first, n) = (a + 16 * K64, 8 * K64);
        let off = 16 * K64;
        assert!(os::valid(&pages(first, n)).unwrap().iter().all(|&v| v));
        assert_eq!(os::give_back(first, n), 1);
        assert!(os::valid(&pages(first, n)).unwrap().iter().all(|&v| !v));
        // (The other view keeps the pages, now zeros, in its working set until it is trimmed too: the
        // taker trims the pool's linear view.)
        os::out(b + off, n);
        assert!(os::valid(&pages(b + off, n)).unwrap().iter().all(|&v| !v));
        assert!(vb[off..off + n].iter().all(|&x| x == 0));
        assert!(va[off..off + n].iter().all(|&x| x == 0));
        assert!(va[off - K64..off].iter().all(|&x| x == 0xa5) && va[off + n..].iter().all(|&x| x == 0xa5));

        // Written again: ordinary memory, seen through both views.
        va[off..off + n].fill(0x3c);
        assert!(vb[off..off + n].iter().all(|&x| x == 0x3c));
        assert!(os::valid(&pages(first, n)).unwrap().iter().all(|&v| v));

        // Given back through a view in whose working set the pages are not: Windows takes the call and
        // the pages stay out of the working set (a touch still shows); their bytes are then zeros or
        // what they were, whichever Windows keeps (measured on this PC: kept until the RAM is wanted,
        // and not written to the page file).
        let (first, n) = (a + 32 * K64, 8 * K64);
        let off = 32 * K64;
        os::out(first, n);
        assert_eq!(os::give_back(first, n), 1);
        assert!(os::valid(&pages(first, n)).unwrap().iter().all(|&v| !v));
        assert!(va[off..off + n].iter().all(|&x| x == 0 || x == 0xa5));

        UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: a as *mut _ });
        UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: b as *mut _ });
        CloseHandle(section);
    }
}
