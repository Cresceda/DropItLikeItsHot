use super::*;
use crate::cardmips::{COUNT, Core};

const LEN: usize = 0x2_0000;

fn ask(may_serve: bool, one_view: bool, cap: u64, now: u64) -> Ask {
    Ask { mode: FIRST, may_serve, one_view, cap, now }
}

fn saved(n: u32) -> impl FnOnce() -> Box<dyn std::any::Any + Send> {
    move || -> Box<dyn std::any::Any + Send> { Box::new(n) }
}

/// A read of 0x1000 bytes at `rel` into the unit at `at`.
fn route(c: &mut Core<u32>, at: usize, rel: usize, key: u64, a: &Ask) -> Route {
    c.route(&[(at + rel, 0x1000)], key, 0x1000, a, saved(key as u32)).0
}

fn into(r: Route) -> (Arc<Buffer>, usize) {
    match r {
        Route::Into { buffer, offset } => (buffer, offset),
        _ => panic!("into a buffer"),
    }
}

/// Writes `byte` over 0x1000 bytes at `offset` as a storage worker would, and says it landed.
fn write(b: &Buffer, offset: usize, byte: u8) {
    // SAFETY: inside the buffer.
    unsafe { b.ptr().add(offset).write_bytes(byte, 0x1000) };
    b.landed();
}

/// A read of title memory through the buffers; whether title memory was asked.
fn read(at: usize, out: &mut [u8]) -> bool {
    let mut asked = false;
    let ptr = out.as_mut_ptr();
    assert!(read_through(at, ptr, out.len(), || {
        asked = true;
        true
    }));
    asked
}

#[test]
fn a_first_pass_goes_into_a_buffer_is_read_from_there_and_is_taken() {
    let at = 0x71_0000_0000;
    let mut c = Core::<u32>::default();
    c.allocated(at, LEN);
    let a = ask(true, true, u64::MAX, 0);
    let (b, off) = into(route(&mut c, at, 0, 1, &a));
    assert_eq!((off, b.len()), (0, LEN));
    let (b2, off2) = into(route(&mut c, at, 0x8000, 2, &a));
    assert!(Arc::ptr_eq(&b, &b2));
    assert_eq!(off2, 0x8000);
    write(&b, 0, 0xAA);
    write(&b, 0x8000, 0xBB);
    assert!(buffered(at + 0x100));
    // A part read: from the buffer only.
    let mut out = vec![0u8; 0x10];
    assert!(!read(at + 0x8000, &mut out));
    assert!(out.iter().all(|&x| x == 0xBB));
    assert!(c.tick(10).is_empty(), "no whole read yet");
    // The whole read (an upload's detiling).
    let mut out = vec![0u8; 0x9000];
    assert!(!read(at, &mut out));
    assert_eq!((out[0], out[0x8fff]), (0xAA, 0xBB));
    let acts = c.tick(20);
    assert!(matches!(acts.as_slice(), [Act::Mark { at: a, .. }] if *a == at));
    let Act::Mark { h, .. } = acts[0] else { unreachable!() };
    assert!(!c.master(at));
    c.marked(h, true, 20);
    assert!(c.master(at), "its copy is the master now");
    assert!(c.tick(500).is_empty(), "the buffer stays a second");
    assert!(matches!(c.tick(1020).as_slice(), [Act::GiveBack { at: a, len: LEN }] if *a == at));
    assert!(!buffered(at));
    let mut out = vec![0u8; 0x10];
    assert!(read(at, &mut out), "title memory again");
    assert_eq!(c.counts[n::TAKEN], 1);
    // A read after it was taken goes to title memory, counted.
    assert!(matches!(route(&mut c, at, 0x8000, 2, &a), Route::Run));
    assert_eq!(c.counts[n::LATE], 1);
}

#[test]
fn a_write_after_the_whole_read_waits_for_another() {
    let at = 0x72_0000_0000;
    let mut c = Core::<u32>::default();
    c.allocated(at, LEN);
    let a = ask(true, true, u64::MAX, 0);
    let (b, _) = into(route(&mut c, at, 0, 1, &a));
    write(&b, 0, 1);
    let mut out = vec![0u8; 0x1000];
    read(at, &mut out);
    // Another read comes and lands after the whole read.
    let (b, _) = into(route(&mut c, at, 0x1000, 2, &a));
    assert!(c.tick(1).is_empty(), "a write runs");
    write(&b, 0x1000, 2);
    assert!(c.tick(2).is_empty(), "the whole read did not see it");
    let mut out = vec![0u8; 0x2000];
    read(at, &mut out);
    assert_eq!(out[0x1000], 2);
    assert_eq!(c.tick(3).len(), 1);
}

#[test]
fn not_buffered_unless_servable_one_view_room_and_two() {
    let at = 0x73_0000_0000;
    let mut c = Core::<u32>::default();
    for (i, a) in [ask(false, true, u64::MAX, 0), ask(true, false, u64::MAX, 0), ask(true, true, 1, 0)].iter().enumerate() {
        let u = at + i * 0x100_0000;
        c.allocated(u, LEN);
        assert!(matches!(route(&mut c, u, 0, 1, a), Route::Run));
        // Not the first read: never a buffer later.
        assert!(matches!(route(&mut c, u, 0x1000, 2, &ask(true, true, u64::MAX, 0)), Route::Run));
    }
    assert_eq!(c.counts[n::BUFFER_FULL], 1);
    let u = at + 0x800_0000;
    c.allocated(u, LEN);
    let one = Ask { mode: ON, ..ask(true, true, u64::MAX, 0) };
    assert!(matches!(route(&mut c, u, 0, 1, &one), Route::Run), "=1: repeats only");
    let u = at + 0x900_0000;
    c.allocated(u, LEN);
    let count = Ask { mode: COUNT, ..ask(true, true, u64::MAX, 0) };
    assert!(matches!(route(&mut c, u, 0, 1, &count), Route::Run));
    assert!(c.route(&[(0x1, 0x10)], 1, 0x10, &ask(true, true, u64::MAX, 0), saved(0)).0.is_run(), "no unit");
}

#[test]
fn a_buffer_no_whole_read_came_for_is_spilled() {
    let at = 0x74_0000_0000;
    let mut c = Core::<u32>::default();
    c.allocated(at, LEN);
    let (b, _) = into(route(&mut c, at, 0, 1, &ask(true, true, u64::MAX, 0)));
    write(&b, 0, 7);
    assert!(c.tick(SPILL_MS - 1).is_empty());
    let acts = c.tick(SPILL_MS);
    let [Act::Spill { at: a, len, h, .. }] = acts.as_slice() else { panic!("spilled") };
    assert_eq!((*a, *len), (at, 0x1000));
    c.spilled(*h);
    assert!(!buffered(at));
    // An ordinary unit: its next reads go to title memory, and it may be kept.
    assert!(matches!(route(&mut c, at, 0x1000, 2, &ask(true, true, u64::MAX, 0)), Route::Run));
    assert!(c.released(at, 9, Some(5), true, 4096, false).is_empty());
    assert!(c.freed(at, true, 0).is_empty());
    assert_eq!(c.store.by_name.len(), 1);
}

#[test]
fn the_cpu_reading_a_buffered_unit_spills_it_first() {
    let at = 0x75_0000_0000;
    let mut c = Core::<u32>::default();
    c.allocated(at, LEN);
    let (b, _) = into(route(&mut c, at, 0, 1, &ask(true, true, u64::MAX, 0)));
    write(&b, 0, 3);
    let Some(Act::Spill { at: a, h, .. }) = c.cpu_spill(at + 0x10) else { panic!("spill") };
    assert_eq!(a, at);
    c.spilled(h);
    assert!(c.cpu_spill(at).is_none());
    assert!(c.cpu_reads(at).is_empty(), "nothing not made");
    // Never kept: the CPU reads it.
    assert_eq!(c.released(at, 9, Some(5), true, 4096, false), vec![5]);
    assert!(c.cpu_spill(0x7F_0000_0000).is_none(), "outside any unit (a loaded texture)");
}

#[test]
fn a_taken_unit_is_kept_and_another_texture_over_it_gets_its_reads_made() {
    let at = 0x76_0000_0000;
    let mut c = Core::<u32>::default();
    c.allocated(at, LEN);
    let a = ask(true, true, u64::MAX, 0);
    let (b, _) = into(route(&mut c, at, 0, 11, &a));
    write(&b, 0, 1);
    let mut out = vec![0u8; 0x1000];
    read(at, &mut out);
    let Act::Mark { h, .. } = c.tick(1)[0] else { panic!("mark") };
    c.marked(h, true, 1);
    assert!(matches!(c.before_make(at, LEN, 1), Make::Normal), "the buffer still holds its bytes");
    c.tick(2000);
    match c.before_make(at + 0x1000, 0x1000, 1) {
        Make::Materialize(s) => assert_eq!(s.len(), 1),
        _ => panic!("made again"),
    }
    // Made again: title memory holds it, not kept.
    assert!(!c.master(at));

    // Another, kept at its free: its texture (written by the host) released whole.
    let at = 0x77_0000_0000;
    c.allocated(at, LEN);
    let (b, _) = into(route(&mut c, at, 0, 12, &a));
    write(&b, 0, 1);
    read(at, &mut out);
    let Act::Mark { h, .. } = c.tick(3)[0] else { panic!("mark") };
    c.marked(h, true, 3);
    assert!(c.released(at, 9, Some(6), true, 4096, true).is_empty());
    assert!(c.freed(at, true, 0).is_empty());
    assert!(!buffered(at), "its buffer went with it");
    assert_eq!(c.store.by_name.len(), 1);
    // Served from the store next time (=2 serves repeats as =1).
    let at = 0x78_0000_0000;
    c.allocated(at, LEN);
    assert!(matches!(route(&mut c, at, 0, 12, &a), Route::Skip));
}

#[test]
fn a_read_cut_into_pieces_is_whole_when_said_so() {
    let at = 0x7A_0000_0000;
    let mut c = Core::<u32>::default();
    c.allocated(at, LEN);
    let (b, _) = into(route(&mut c, at, 0, 1, &ask(true, true, u64::MAX, 0)));
    write(&b, 0, 1);
    let mut out = vec![0u8; 0x800];
    read(at, &mut out);
    read(at + 0x800, &mut out);
    assert!(c.tick(1).is_empty(), "pieces are not a whole read");
    whole_read(at, 0x1000);
    assert_eq!(c.tick(2).len(), 1);
    c.freed(at, true, 0);
}

#[test]
fn a_read_reaching_past_a_buffer_asks_title_memory_for_the_rest() {
    let at = 0x79_0000_0000;
    let mut c = Core::<u32>::default();
    c.allocated(at, LEN);
    let (b, _) = into(route(&mut c, at, 0, 1, &ask(true, true, u64::MAX, 0)));
    write(&b, LEN - 0x1000, 9);
    let mut out = vec![0u8; 0x2000];
    assert!(read(at + LEN - 0x1000, &mut out), "the rest from title memory");
    assert!(out[..0x1000].iter().all(|&x| x == 9));
    c.freed(at, true, 0);
}
