use super::*;

const LEN: usize = 0x2_0000;
const KEY: u64 = 0xD35C;

fn saved(n: u32) -> impl FnOnce() -> Box<dyn Any + Send> {
    move || -> Box<dyn Any + Send> { Box::new(n) }
}

fn numbers(saved: Vec<Box<dyn Any + Send>>) -> Vec<u32> {
    saved.into_iter().map(|b| *b.downcast::<u32>().expect("a number")).collect()
}

/// A read of content `key` at `rel` into the unit at `at` (`=1`, servable).
fn read(c: &mut Core<u32>, at: usize, rel: usize, key: u64, n: u32) -> Verdict {
    c.read(&[(at + rel, 0x1000)], key, 0x1000, ON, true, saved(n))
}

/// A unit at `at` read (0, 1) and (0x8000, 2), its texture released whole as copy `item`, then freed: kept.
fn kept(c: &mut Core<u32>, at: usize, item: u32) {
    assert!(c.allocated(at, LEN).is_empty());
    assert!(!read(c, at, 0, 1, 0).skip);
    assert!(!read(c, at, 0x8000, 2, 0).skip);
    assert!(c.released(at, KEY, Some(item), true, 4096, false).is_empty());
    assert!(c.freed(at, true, 0).is_empty());
}

#[test]
fn handles_name_their_record_until_released() {
    let mut h: Handles<&str> = Handles::default();
    let a = h.hand_out("a").unwrap();
    let b = h.hand_out("b").unwrap();
    assert_eq!(a & HANDLE, HANDLE);
    assert_eq!(h.get_mut(a).copied(), Some("a"));
    assert_eq!(h.release(a), Some("a"));
    assert!(h.get_mut(a).is_none(), "a released handle names no record");
    assert!(h.release(a).is_none());
    // The index goes to the back of the queue, with a new generation.
    let c = h.hand_out("c").unwrap();
    assert_eq!(parts(c).unwrap().0, parts(a).unwrap().0);
    assert_ne!(c, a);
    assert!(h.get_mut(a).is_none());
    assert_eq!(h.get_mut(c).copied(), Some("c"));
    assert_eq!(h.get_mut(b).copied(), Some("b"));
    // Values of another shape name nothing.
    assert!(parts(0x1234).is_none(), "no bit 62");
    assert!(parts(c | 1 << 50).is_none(), "bits between set");
    assert!(parts(HANDLE | 5).is_none(), "generation 0");
}

#[test]
fn a_generation_never_comes_back_to_zero() {
    let mut h: Handles<u8> = Handles::default();
    let a = h.hand_out(1).unwrap();
    h.slots[0].generation = u16::MAX;
    let a = handle_of(parts(a).unwrap().0, u16::MAX);
    assert_eq!(h.release(a), Some(1));
    assert_eq!(h.slots[0].generation, 1);
}

#[test]
fn a_kept_copy_serves_the_same_content_in_any_order_and_is_taken() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    assert_eq!(c.store.by_name.len(), 1);
    // Another unit, same size, same reads in another order.
    let at = 0x40_0000;
    c.allocated(at, LEN);
    assert!(read(&mut c, at, 0x8000, 2, 10).skip);
    assert!(c.store.by_name.is_empty(), "the copy left the store for the unit");
    assert!(read(&mut c, at, 0, 1, 11).skip);
    assert!(!c.master(at));
    match c.before_make(at, LEN, KEY) {
        Make::Adopt(item) => assert_eq!(item, 7),
        _ => panic!("adopted"),
    }
    assert!(c.master(at));
    // A second use (another thread) gets the same copy.
    assert!(matches!(c.before_make(at, LEN, KEY), Make::Adopt(7)));
    assert_eq!(c.counts[n::ADOPTED], 1);
    assert_eq!(c.counts[n::SKIPPED], 2);
}

#[test]
fn another_size_or_place_or_unservable_unit_is_not_served() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    c.allocated(0x40_0000, LEN * 2);
    assert!(!read(&mut c, 0x40_0000, 0x8000, 2, 0).skip, "another size");
    c.allocated(0x80_0000, LEN);
    assert!(!read(&mut c, 0x80_0000, 0x4000, 2, 0).skip, "another place in the unit");
    c.allocated(0xC0_0000, LEN);
    assert!(!c.read(&[(0xC0_0000, 0x1000)], 1, 0x1000, ON, false, saved(0)).skip, "not all GPU-only, or a copy already");
    assert!(!c.read(&[(0x1, 0x10)], 1, 0x10, ON, true, saved(0)).skip, "no unit");
    assert_eq!(c.counts[n::OUTSIDE], 1);
    assert_eq!(c.store.by_name.len(), 1);
}

#[test]
fn a_read_not_in_the_content_makes_the_reads_not_made() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    let at = 0x40_0000;
    c.allocated(at, LEN);
    assert!(read(&mut c, at, 0, 1, 10).skip);
    let v = read(&mut c, at, 0x4000, 9, 11);
    assert!(!v.skip);
    assert_eq!(numbers(v.materialize), vec![10]);
    assert_eq!(c.store.by_name.len(), 1, "unused: back in the store");
    assert!(matches!(c.before_make(at, LEN, KEY), Make::Normal));
    // Never kept: it went another way.
    assert!(c.released(at, KEY, Some(8), true, 4096, false) == vec![8]);
    c.freed(at, true, 0);
    assert_eq!(c.store.by_name.len(), 1);
}

#[test]
fn a_texture_that_does_not_fit_makes_the_reads_not_made() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    let at = 0x40_0000;
    // Made before every read came.
    c.allocated(at, LEN);
    assert!(read(&mut c, at, 0, 1, 10).skip);
    match c.before_make(at, LEN, KEY) {
        Make::Materialize(s) => assert_eq!(numbers(s), vec![10]),
        _ => panic!("materialized"),
    }
    assert_eq!(c.counts[n::INCOMPLETE], 1);
    // Another description (the copy is back in the store).
    let at = 0x80_0000;
    c.allocated(at, LEN);
    assert!(read(&mut c, at, 0, 1, 20).skip);
    assert!(read(&mut c, at, 0x8000, 2, 21).skip);
    match c.before_make(at, LEN, KEY + 1) {
        Make::Materialize(s) => assert_eq!(numbers(s), vec![20, 21]),
        _ => panic!("materialized"),
    }
    // A texture over the unit not at its start.
    let at = 0xC0_0000;
    c.allocated(at, LEN);
    assert!(read(&mut c, at, 0, 1, 30).skip);
    assert!(read(&mut c, at, 0x8000, 2, 31).skip);
    assert!(matches!(c.before_make(at + 0x8000, 0x1000, KEY), Make::Materialize(s) if s.len() == 2));
    assert_eq!(c.counts[n::OTHER_TEXTURE], 2);
}

#[test]
fn count_mode_takes_nothing_and_counts() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    let at = 0x40_0000;
    c.allocated(at, LEN);
    assert!(!c.read(&[(at, 0x1000)], 1, 0x1000, COUNT, true, saved(0)).skip);
    assert!(!c.read(&[(at + 0x8000, 0x1000)], 2, 0x1000, COUNT, true, saved(0)).skip);
    assert_eq!(c.counts[n::SERVED], 1);
    assert_eq!(c.counts[n::SKIPPED], 2);
    assert_eq!(c.store.by_name.len(), 1, "the model's entry stays");
    assert!(matches!(c.before_make(at, LEN, KEY), Make::Normal));
}

#[test]
fn a_name_the_model_kept_serves_nothing_at_one() {
    let mut c = Core::<u32>::default();
    c.allocated(0x10_0000, LEN);
    read(&mut c, 0x10_0000, 0, 1, 0);
    c.released(0x10_0000, KEY, None, true, 4096, false);
    c.freed(0x10_0000, true, 0);
    assert_eq!(c.store.by_name.len(), 1);
    c.allocated(0x40_0000, LEN);
    assert!(!read(&mut c, 0x40_0000, 0, 1, 0).skip);
}

#[test]
fn what_is_kept_and_what_not() {
    let mut c = Core::<u32>::default();
    // Not whole: back to be retired.
    c.allocated(0x10_0000, LEN);
    read(&mut c, 0x10_0000, 0, 1, 0);
    assert_eq!(c.released(0x10_0000, KEY, Some(1), false, 4096, false), vec![1]);
    assert_eq!(c.counts[n::NOT_WHOLE], 1);
    // Written by the host.
    assert_eq!(c.released(0x10_0000, KEY, Some(2), true, 4096, true), vec![2]);
    // Not GPU-only by the table.
    c.released(0x10_0000, KEY, Some(3), true, 4096, false);
    assert_eq!(c.freed(0x10_0000, false, 0), vec![3]);
    assert!(c.store.by_name.is_empty());
    // The texture outlives the free: kept at its release, within the time allowed.
    c.allocated(0x20_0000, LEN);
    read(&mut c, 0x20_0000, 0, 1, 0);
    assert!(c.freed(0x20_0000, true, 100).is_empty());
    assert!(c.released(0x20_0000, KEY, Some(4), true, 4096, false).is_empty());
    assert_eq!(c.store.by_name.len(), 1);
    // ... not past it.
    c.allocated(0x30_0000, LEN);
    read(&mut c, 0x30_0000, 0, 5, 0);
    c.freed(0x30_0000, true, 100);
    c.trim(u64::MAX, 0, 100 + PENDING_SECONDS);
    assert_eq!(c.released(0x30_0000, KEY, Some(5), true, 4096, false), vec![5]);
    // A new level at the address: the old one's name does not wait for it.
    c.allocated(0x50_0000, LEN);
    read(&mut c, 0x50_0000, 0, 6, 0);
    c.freed(0x50_0000, true, 0);
    c.allocated(0x50_0000, LEN);
    c.freed(0x50_0000, true, 0);
    assert_eq!(c.released(0x50_0000, KEY, Some(6), true, 4096, false), vec![6]);
}

#[test]
fn a_texture_that_took_a_copy_keeps_it_again() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    let at = 0x40_0000;
    c.allocated(at, LEN);
    read(&mut c, at, 0, 1, 0);
    read(&mut c, at, 0x8000, 2, 0);
    assert!(matches!(c.before_make(at, LEN, KEY), Make::Adopt(7)));
    // Written by the host (it took the copy), released whole, then freed: kept again, the unit's own
    // reference retired.
    assert!(c.released(at, KEY, Some(7), true, 4096, true).is_empty());
    assert_eq!(c.freed(at, true, 0), vec![7]);
    assert_eq!(c.store.by_name.len(), 1);
    // The same when the texture outlives the free.
    c.allocated(at, LEN);
    read(&mut c, at, 0, 1, 0);
    read(&mut c, at, 0x8000, 2, 0);
    assert!(matches!(c.before_make(at, LEN, KEY), Make::Adopt(7)));
    assert_eq!(c.freed(at, true, 0), vec![7]);
    assert!(c.released(at, KEY, Some(7), true, 4096, true).is_empty());
    assert_eq!(c.store.by_name.len(), 1);
}

#[test]
fn the_store_trims_oldest_first() {
    let mut s: Store<u32> = Store::default();
    for (i, bytes) in [(1u32, 100u64), (2, 200), (3, 300)] {
        let e = Entry { item: Some(i), key: 0, reads: vec![(0, u64::from(i))], len: LEN, bytes, tick: 0 };
        assert!(s.keep(e).is_empty());
    }
    assert_eq!(s.bytes, 600);
    assert_eq!(s.trim(450, 0), vec![1, 2]);
    assert_eq!(s.bytes, 300);
    assert!(s.find(LEN, (0, 1)).is_none(), "out of the index too");
    assert_eq!(s.trim(u64::MAX, 1), vec![3], "room asked: oldest out besides");
    assert_eq!(s.bytes, 0);
    assert!(s.index.is_empty());
    // A name kept again replaces the old copy.
    let e = |i| Entry { item: Some(i), key: 0, reads: vec![(0, 9)], len: LEN, bytes: 10, tick: 0 };
    assert!(s.keep(e(4)).is_empty());
    assert_eq!(s.keep(e(5)), vec![4]);
    assert_eq!(s.bytes, 10);
}

#[test]
fn core_trim_counts() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    assert_eq!(c.trim(u64::MAX, 0, 0), Vec::<u32>::new());
    assert_eq!(c.trim(0, 0, 0), vec![7]);
    assert_eq!(c.counts[n::TRIMMED], 1);
    assert_eq!(c.counts[n::TRIMMED_BYTES], 4096);
}

#[test]
fn the_cpu_reading_a_served_unit_makes_its_reads_and_it_is_never_kept() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    let at = 0x40_0000;
    c.allocated(at, LEN);
    assert!(read(&mut c, at, 0, 1, 10).skip);
    assert!(read(&mut c, at, 0x8000, 2, 11).skip);
    assert!(matches!(c.before_make(at, LEN, KEY), Make::Adopt(7)));
    assert_eq!(numbers(c.cpu_reads(at + 0x100)), vec![10, 11]);
    assert!(c.cpu_reads(at + 0x100).is_empty(), "once");
    assert!(!c.master(at), "title memory holds it again");
    assert_eq!(c.counts[n::CPU_READ], 1);
    assert_eq!(c.counts[n::CPU_UNITS], 1);
    // Never kept again, the copy it was served from not either.
    assert_eq!(c.released(at, KEY, Some(7), true, 4096, true), vec![7]);
    assert_eq!(c.freed(at, true, 0), vec![7]);
    assert!(c.store.by_name.is_empty());
    // Outside any unit (a loaded texture: title memory as always).
    assert!(c.cpu_reads(0x7000_0000).is_empty());
}

#[test]
fn a_unit_the_cpu_read_is_not_served() {
    let mut c = Core::<u32>::default();
    kept(&mut c, 0x10_0000, 7);
    let at = 0x40_0000;
    c.allocated(at, LEN);
    assert!(c.cpu_reads(at).is_empty());
    assert!(!read(&mut c, at, 0, 1, 0).skip);
    assert_eq!(c.store.by_name.len(), 1);
}

#[test]
fn content_keys_and_names() {
    let a = content_key(1, 0x1000, 10, 3, 20, 0);
    assert_ne!(a, content_key(2, 0x1000, 10, 3, 20, 0));
    assert_ne!(a, content_key(1, 0x1000, 10, 3, 21, 0));
    assert_ne!(a, 0);
    assert_eq!(name_of(LEN, &sorted(&[(8, 2), (0, 1), (8, 2)])), name_of(LEN, &[(0, 1), (8, 2)]));
    assert_ne!(name_of(LEN, &[(0, 1)]), name_of(LEN * 2, &[(0, 1)]));
}
