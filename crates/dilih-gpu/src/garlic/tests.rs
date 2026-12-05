//! The pure parts of `DILIH_GARLIC_CARD`: piece layout, tile mapping, decoy placement, the PE
//! check, window clipping and the region's range questions. Nothing here makes a heap.

use super::steer::{HIGH_ENTROPY_VA, decoy_places, decoy_sizes, dll_characteristics, first_fit, pieces};
use super::*;

const MB: usize = 1 << 20;
/// The engine's garlic commit in our runs: 0xd49400000 + 0x89700000 (2,199 MB).
const AT: usize = 0xd_4940_0000;
const LEN: usize = 0x8970_0000;

#[test]
fn off_by_default() {
    // The test process has no DILIH_GARLIC_CARD; no region is ever entered by a test.
    assert!(!on());
    assert!(!touches(AT, LEN) && !covers(AT, 1));
    assert_eq!(commit(LEN, 1 << 32, (1 << 40) - 1, GRAIN), None);
    assert_eq!(title_free(AT, 0, mem::MEM_RELEASE), None);
    assert_eq!(title_alloc(AT, 4096, mem::MEM_COMMIT), None);
    assert!(place_for(AT as u64, 64).is_none());
    assert_eq!(clip(AT as u64, AT as u64 + 1, (AT as u64, 4 * MB as u64)), Some((AT as u64, 4 * MB as u64)));
    let mut byte = [0u8; 1];
    assert!(!read(AT, &mut byte));
}

#[test]
fn pieces_cut_the_titles_heap_into_256_mb_heaps() {
    let bytes = LEN.next_multiple_of(GRAIN);
    let all = pieces(bytes, PIECE);
    // 2,200 MB: eight heaps of 256 MB and the last 152 MB (more than half a piece: its own heap).
    assert_eq!(all.len(), 9);
    assert!(all[..8].iter().all(|&(_, b)| b == PIECE));
    assert_eq!(all[8].1, bytes - 8 * PIECE);
    // Back to back from 0, covering every byte, every heap on the grain.
    let mut next = 0;
    for &(offset, b) in &all {
        assert_eq!(offset, next);
        assert_eq!(offset % GRAIN, 0);
        next += b;
    }
    assert_eq!(next, bytes);
}

#[test]
fn a_small_rest_goes_to_the_heap_before_it() {
    // 2.1 pieces: the 0.1 piece joins the second heap (1.1 pieces, below 1.5).
    let bytes = 2 * PIECE + PIECE / 10 / TILE * TILE;
    let all = pieces(bytes, PIECE);
    assert_eq!(all, vec![(0, PIECE), (PIECE, bytes - PIECE)]);
    assert!(all[1].1 < PIECE + PIECE / 2);
    // One heap for anything up to a piece; sizes round up to the tile.
    assert_eq!(pieces(1, PIECE), vec![(0, TILE)]);
    assert_eq!(pieces(PIECE, PIECE), vec![(0, PIECE)]);
    // A piece of usize::MAX (no tiled resources) is one heap of the whole.
    assert_eq!(pieces(LEN, usize::MAX).len(), 1);
}

#[test]
fn tiles_map_each_heap_at_its_offset() {
    let all = pieces(LEN.next_multiple_of(GRAIN), PIECE);
    let ranges = tile_ranges(&all);
    let per = (PIECE / TILE) as u32;
    assert_eq!(ranges[0], (0, per));
    assert_eq!(ranges[1], (per, per));
    // The ranges follow one another without a gap and end at the region's last tile.
    for pair in ranges.windows(2) {
        assert_eq!(pair[0].0 + pair[0].1, pair[1].0);
    }
    let last = ranges[ranges.len() - 1];
    assert_eq!((last.0 + last.1) as usize * TILE, LEN.next_multiple_of(GRAIN));
}

#[test]
fn decoys_keep_clear_of_the_target_and_of_each_other() {
    let sizes = decoy_sizes(PIECE);
    assert_eq!(sizes, [128 * MB, 64 * MB]);
    // Neither decoy can hold the heap's view.
    assert!(sizes[0] < PIECE && sizes[1] < PIECE && sizes[0].is_multiple_of(PAGE));
    let target = 0x10_0000_0000;
    // Parts: one low, one right below the target (touching it), one right above, one high.
    let parts = [(0x100_0000, 0x4000_0000), (0xf_0000_0000, target), (target + PIECE, target + PIECE + 0x4000_0000), (0x7000_0000_0000, 0x7100_0000_0000)];
    let [low, high] = decoy_places(parts, target, PIECE, sizes);
    assert_eq!(low, 0x100_0000);
    assert_eq!(high, 0x7100_0000_0000 - sizes[1]);
    // Only the parts beside the target: no decoy.
    assert_eq!(decoy_places([parts[1], parts[2]], target, PIECE, sizes), [0, 0]);
    // One part for both: the top one only clear of the low one.
    let [low, high] = decoy_places([(0x100_0000, 0x100_0000 + 2 * sizes[0])], target, PIECE, sizes);
    assert_eq!(low, 0x100_0000);
    assert!(high == 0 || high >= low + sizes[0]);
}

#[test]
fn the_pe_check_reads_high_entropy_va() {
    let mut page = vec![0u8; 0x400];
    page[..2].copy_from_slice(b"MZ");
    page[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    page[0x80..0x84].copy_from_slice(b"PE\0\0");
    page[0x80 + 24..0x80 + 26].copy_from_slice(&0x20bu16.to_le_bytes());
    page[0x80 + 94..0x80 + 96].copy_from_slice(&0x8160u16.to_le_bytes());
    // The run's exe: 0x8160, HIGH_ENTROPY_VA set.
    assert_eq!(dll_characteristics(&page), Some(0x8160));
    assert_ne!(0x8160 & HIGH_ENTROPY_VA, 0);
    page[0x80 + 24] = 0x0b;
    page[0x80 + 25] = 0x01;
    assert_eq!(dll_characteristics(&page), None, "PE32 is not ours");
    assert_eq!(dll_characteristics(&page[..0x40]), None, "short headers");
    assert_eq!(dll_characteristics(b"not an image"), None);
}

#[test]
fn the_test_process_carries_high_entropy_va() {
    // Cargo's test exes are linked with the MSVC default, as `dilih.exe` is: nothing is steered
    // from them (`steerable`).
    assert_eq!(steer::high_entropy_va(), Some(true));
}

#[test]
fn clip_keeps_windows_on_one_side() {
    // The run's edge: the heap ends at 0xdd2b00000, the 4 MiB cell [0xdd2800000, 0xdd2c00000).
    let region = [(AT as u64, LEN as u64)];
    let end = (AT + LEN) as u64;
    let cell = (0xd_d280_0000u64, 4 * MB as u64);
    assert_eq!(clip_by(region, end - 64, end, cell), Some((cell.0, end - cell.0)));
    assert_eq!(clip_by(region, end, end + 64, cell), Some((end, cell.0 + cell.1 - end)));
    assert_eq!(clip_by(region, end - 64, end + 64, cell), None, "an ask across the edge");
    // A cell no region reaches comes back as it is.
    assert_eq!(clip_by(region, 0x1000, 0x2000, (0, 4 * MB as u64)), Some((0, 4 * MB as u64)));
    // An ask inside the region keeps the whole cell where it lies inside.
    let inside = (AT as u64 + 8 * MB as u64, 4 * MB as u64);
    assert_eq!(clip_by(region, inside.0 + 4, inside.0 + 8, inside), Some(inside));
}

#[test]
fn range_questions_meet_the_regions_edges() {
    let (start, end) = (AT, AT + LEN);
    assert!(touches_in(start, end, start, 1));
    assert!(touches_in(start, end, end - 1, 1));
    assert!(!touches_in(start, end, end, 16));
    assert!(!touches_in(start, end, start - 16, 16));
    assert!(touches_in(start, end, start - 16, 17));
    // A length of 0 asks about one byte.
    assert!(touches_in(start, end, start, 0) && covers_in(start, end, end - 1, 0));
    assert!(covers_in(start, end, start, LEN));
    assert!(!covers_in(start, end, start, LEN + 1));
    assert!(!covers_in(start, end, start - 1, 2));
    // No overflow at the top of the address space.
    assert!(!covers_in(start, end, usize::MAX, 16));
}

#[test]
fn marks_tell_the_heaps_apart() {
    for i in 0..FIRST_READ {
        let all: Vec<u8> = (0..9).map(|k| mark(k, i)).collect();
        let mut sorted = all.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), all.len(), "byte {i}");
    }
    assert!((0..9).all(|k| (0..FIRST_READ).any(|i| mark(k, i) != 0)));
}

#[test]
fn the_place_is_the_first_aligned_room_in_the_window() {
    let (lowest, highest) = (1usize << 32, (1usize << 40) - 1);
    let bytes = LEN.next_multiple_of(GRAIN);
    // A free part too small, one off the grain, then the run's room after 0xd49400000.
    let parts = [(0x1_0000_0000, 0x1_0010_0000), (0xd_4930_0000, 0xe_0000_0000), (0xf_0000_0000, 0x100_0000_0000)];
    assert_eq!(first_fit(parts, lowest, highest, bytes, GRAIN), Some(AT));
    // Below the window's bottom or past its top: not taken.
    assert_eq!(first_fit([(0x1000_0000, 0x2_0000_0000)], lowest, highest, 0x1000_0000, GRAIN), Some(lowest));
    assert_eq!(first_fit([(highest + 1 - bytes / 2, highest + 1 + bytes)], lowest, highest, bytes, GRAIN), None);
    assert_eq!(first_fit([], lowest, highest, bytes, GRAIN), None);
}

#[test]
fn heaps_under_one_reserved_buffer_read_back_through_the_card() {
    // On the card the tests run on, where it has GPU upload heaps and tiled resources; the views
    // lie wherever the driver puts them (nothing is steered).
    let Some(host) = crate::host::host() else { return };
    if !host.mapped_card_memory() || !tiled(&host.device) {
        return;
    }
    let (bytes, piece) = (4 * MB, 2 * MB);
    let heaps: Vec<Heap> = pieces(bytes, piece)
        .into_iter()
        .map(|(offset, len)| {
            let heap = steer::upload_heap(&host.device, len).unwrap();
            let (placed, view) = steer::placed_view(&host.device, &heap, len).unwrap();
            Heap { placed, heap, view, offset, bytes: len }
        })
        .collect();
    assert_eq!(heaps.len(), 2);
    let buffer = tile(&host.device, host.queue(), &heaps, bytes).unwrap();
    // Fresh heaps read as zeros through the reserved buffer.
    let mut got = vec![0xffu8; FIRST_READ];
    assert!(heaps.iter().all(|h| read::fetch(&buffer, h.offset as u64, &mut got) && got.iter().all(|&b| b == 0)));
    // Each heap's mark, written through its view, reads back at the heap's offset, and a read
    // across the heaps' edge sees the end of one and the start of the next.
    for (k, h) in heaps.iter().enumerate() {
        let marks: Vec<u8> = (0..FIRST_READ).map(|i| mark(k, i)).collect();
        // SAFETY: the heap's own mapped view, FIRST_READ bytes at its start and end.
        unsafe {
            std::ptr::copy_nonoverlapping(marks.as_ptr(), h.view as *mut u8, FIRST_READ);
            std::ptr::copy_nonoverlapping(marks.as_ptr(), (h.view + h.bytes - FIRST_READ) as *mut u8, FIRST_READ);
        }
    }
    std::sync::atomic::fence(Ordering::SeqCst);
    for (k, h) in heaps.iter().enumerate() {
        assert!(read::fetch(&buffer, h.offset as u64, &mut got));
        assert!(got.iter().enumerate().all(|(i, &b)| b == mark(k, i)), "heap {k}");
    }
    let mut edge = vec![0u8; 2 * FIRST_READ];
    assert!(read::fetch(&buffer, (piece - FIRST_READ) as u64, &mut edge));
    assert!(edge[..FIRST_READ].iter().enumerate().all(|(i, &b)| b == mark(0, i)));
    assert!(edge[FIRST_READ..].iter().enumerate().all(|(i, &b)| b == mark(1, i)));
}
