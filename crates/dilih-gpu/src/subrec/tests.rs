//! Tests of the recording's format and the replay's plan of title memory
//! (`super`); a recording made and played is in `crate::host::bench`.

use super::play::{Kind, Region, plan};
use super::wire::{self, Event, Get, Step, Submission};

#[test]
fn events_read_back_as_written() {
    let sub = Submission {
        number: 7,
        parts: vec![0, 3],
        lists: vec![
            vec![Step::Refresh(9, 0x1000, 64), Step::Write(9, 0x2000, 8), Step::Copy(1, 2, 3), Step::Fill(4, 5)],
            vec![Step::Run, Step::Host(6, 7), Step::Texture, Step::Plane, Step::Placed(8), Step::Taken],
        ],
    };
    let page = [0xabu8; wire::PAGE];
    let mut raw = Vec::new();
    sub.put(&mut raw);
    {
        use wire::Put;
        raw.u8(wire::E_PAGES);
        raw.u32(2);
        raw.u64(0x4000);
        raw.u8(wire::P_BYTES);
        raw.extend_from_slice(&page);
        raw.u64(0x5000);
        raw.u8(wire::P_TOUCH);
        raw.u8(wire::E_LANDED);
        raw.u64(0x6000);
        raw.u32(3);
        raw.extend_from_slice(&[1, 2, 3]);
        raw.u8(wire::E_PRESENT);
        raw.u64(99);
    }
    wire::put_live(&mut raw, 12.5, &[1, 2, 3]);

    // Through a chunk, as the writer and the replay have it.
    let mut file = wire::MAGIC.to_vec();
    file.extend(wire::pack(&raw));
    let mut chunks = wire::Chunks::new(std::io::Cursor::new(file)).unwrap();
    let mut back = Vec::new();
    assert!(chunks.next(&mut back).unwrap());
    assert_eq!(back, raw);
    assert!(!chunks.next(&mut back).unwrap(), "one chunk only");

    let mut g = Get::new(&back);
    let events: Vec<Event<'_>> = std::iter::from_fn(|| Event::next(&mut g)).map(Result::unwrap).collect();
    assert_eq!(
        events,
        vec![
            Event::Submit(sub),
            Event::Pages(vec![(0x4000, Some(&page[..])), (0x5000, None)]),
            Event::Landed(0x6000, &[1, 2, 3]),
            Event::Present(99),
            Event::Live(12.5, vec![1, 2, 3]),
        ]
    );
}

#[test]
fn a_cut_event_is_an_error_and_a_cut_chunk_ends_the_recording() {
    let mut raw = Vec::new();
    Submission { number: 1, parts: vec![], lists: vec![vec![Step::Run]] }.put(&mut raw);
    raw.pop();
    let mut g = Get::new(&raw);
    assert_eq!(Event::next(&mut g), Some(Err(())));

    let mut file = wire::MAGIC.to_vec();
    let packed = wire::pack(&[wire::E_PRESENT, 0, 0, 0, 0, 0, 0, 0, 0]);
    file.extend(&packed[..packed.len() - 2]);
    let mut chunks = wire::Chunks::new(std::io::Cursor::new(file)).unwrap();
    assert!(!chunks.next(&mut Vec::new()).unwrap());
    assert!(wire::Chunks::new(std::io::Cursor::new(b"NOTARECO".to_vec())).is_err());
}

#[test]
fn the_table_keeps_first_and_last_flags_and_drops_a_cut_record() {
    let mut data = Vec::new();
    wire::put_copy(&mut data, 5, 0x10000, 0x20000, wire::F_CARD);
    wire::put_extra(&mut data, 0x90000, 16);
    wire::put_copy(&mut data, 5, 0x10000, 0x20000, wire::F_CARD | wire::F_GUARDED);
    wire::put_copy(&mut data, 6, 0x40000, 0x100, 0);
    data.truncate(data.len() - 3);
    let t = wire::Table::read(&data);
    assert_eq!(t.copies.len(), 1);
    let c = t.copies[&5];
    assert_eq!((c.start, c.len, c.first, c.last), (0x10000, 0x20000, wire::F_CARD, wire::F_CARD | wire::F_GUARDED));
    assert_eq!(t.extras, vec![(0x90000, 16)]);
}

#[test]
fn title_memory_is_planned_in_blocks_by_what_the_copies_found() {
    const B: usize = 64 << 10;
    let mut t = wire::Table::default();
    let copy = |start, len, flags| wire::CopyInfo { start, len, first: flags, last: flags };
    // Two watched copies that overlap, a guarded one beside them, a plain one
    // over part of a watched one, one in place (left out), an extra range.
    t.copies.insert(1, copy(10 * B + 100, 2 * B, 0));
    t.copies.insert(2, copy(11 * B, 2 * B, 0));
    t.copies.insert(3, copy(13 * B, B, wire::F_GUARDED));
    t.copies.insert(4, copy(12 * B, 10, wire::F_UNWATCHED));
    t.copies.insert(5, copy(40 * B, 8 * B, wire::F_IN_PLACE));
    t.extras.push((20 * B + 5, 3 * B));
    assert_eq!(
        plan(&t),
        vec![
            Region { start: 10 * B, len: 3 * B, kind: Kind::Watched },
            Region { start: 13 * B, len: B, kind: Kind::View },
            Region { start: 20 * B, len: 4 * B, kind: Kind::Plain },
        ]
    );
}

#[test]
fn recordings_are_refused_on_d_and_in_repositories() {
    assert!(super::refused(std::path::Path::new(r"D:\recordings")).is_some_and(|w| w.contains("drive D:")));
    // This crate's own folder is in its repository.
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target-recordings");
    assert!(super::refused(&here).is_some_and(|w| w.contains("repository")));
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(super::refused(temp.path()), None);
}

#[test]
fn page_hashes_tell_pages_apart() {
    let a = [0u8; wire::PAGE];
    let mut b = a;
    b[4095] = 1;
    let mut c = a;
    c[0] = 1;
    let hashes = [super::page_hash(&a), super::page_hash(&b), super::page_hash(&c)];
    assert!(hashes[0] != hashes[1] && hashes[1] != hashes[2] && hashes[0] != hashes[2]);
}
