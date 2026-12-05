use super::*;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

/// A stand-in image: a reservation as long as the highest entry, with each
/// entry's page committed and its bytes written (`good`) or one changed.
struct Image(usize);

impl Image {
    fn new(good: bool) -> Image {
        let len = ENTRIES.iter().map(|e| e.rva + 0x1000).max().unwrap();
        // SAFETY: a fresh reservation of ours.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        for (i, e) in ENTRIES.iter().enumerate() {
            // SAFETY: inside our reservation.
            unsafe { VirtualAlloc((base + e.rva) as *const _, e.prologue.len(), MEM_COMMIT, PAGE_READWRITE) };
            let mut bytes = e.prologue.to_vec();
            if !good && i == ENTRIES.len() - 1 {
                bytes[0] ^= 1;
            }
            // SAFETY: committed just now.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + e.rva) as *mut u8, bytes.len()) };
        }
        Image(base)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: ours.
        unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

#[test]
fn entries_are_compared_and_one_that_differs_refuses_all() {
    let good = Image::new(true);
    // SAFETY: the stand-in holds every entry's bytes.
    assert_eq!(unsafe { entries_differ(good.0) }, None);
    let bad = Image::new(false);
    // SAFETY: as above.
    let why = unsafe { entries_differ(bad.0) }.expect("the changed entry is found");
    assert!(why.contains("xmem_readback_item_alloc_dest_q"), "{why}");
    // `install` refuses there before writing anything (the switch is off in tests: nothing at all).
    // SAFETY: as above; no code runs from the stand-in.
    unsafe { install(bad.0, true) };
    assert!(!armed());
    for e in ENTRIES {
        // SAFETY: as above.
        let now = unsafe { std::slice::from_raw_parts((good.0 + e.rva) as *const u8, e.prologue.len()) };
        assert_eq!(now, e.prologue);
    }
}

#[test]
fn every_entry_has_room_for_a_jump() {
    for e in ENTRIES {
        assert!(e.prologue.len() >= 5, "{}", e.name);
    }
}

#[test]
fn span_encode_names_no_span() {
    assert_eq!(pager_span_encode(0x1234_0000, 0x1_0000), 0);
}

#[test]
fn map_bytes_rounds_as_the_pager_hands_out() {
    let mut m = [0u64; 2 + 3 * 3];
    m[0] = 2 | 1 << 8;
    m[2 + 2] = 100 << 10;
    m[5 + 2] = 5000;
    m[8 + 2] = 0;
    // SAFETY: a map of ours.
    assert_eq!(unsafe { map_bytes(m.as_ptr().cast()) }, (128 << 10) + 8192 + 4096);
}

extern "system" fn same(f: u32) -> u32 {
    f
}
extern "system" fn substitute(_: u32) -> u32 {
    0x47
}
extern "system" fn blocks(n: u32, format: u32, _: u32) -> u32 {
    if (0x46..0x55).contains(&format) { n.div_ceil(4) } else { n }
}
extern "system" fn bits(format: u32) -> u32 {
    if format == 0x47 { 16 } else { 32 }
}
extern "system" fn getter(_: *mut u8) -> usize {
    0x6e77
}
extern "system" fn set_getter(item: *mut u8, g: usize) {
    // SAFETY: the test's item; +0x60 is past the fields the function writes.
    unsafe { item.add(0x60).cast::<usize>().write_unaligned(g) }
}
extern "system" fn wanted(_: usize, flags: u8) -> u64 {
    u64::from(flags & 1)
}
extern "system" fn new16(bytes: u64) -> u64 {
    0x5000_0000 + bytes
}
extern "system" fn plain(_: *mut u8) -> u32 {
    777
}

fn calls(sub: extern "system" fn(u32) -> u32) -> Calls {
    Calls { substitute: sub, blocks, bits, getter, set_getter, copy_wanted: wanted, new16, plain_size: plain }
}

/// An item over a texture at `memory` of `count` x `stride` bytes, `flags` at +0x44.
fn item_over(texture: &mut [u8; 0x60], format: u8, memory: u64, count: u32, stride: u16, flags: u8) -> [u8; 0x68] {
    texture[8..12].copy_from_slice(&count.to_le_bytes());
    texture[0xC..0xE].copy_from_slice(&stride.to_le_bytes());
    texture[0x18..0x20].copy_from_slice(&memory.to_le_bytes());
    texture[0x44] = flags;
    let mut item = [0u8; 0x68];
    item[8..10].copy_from_slice(&256u16.to_le_bytes());
    item[0xA..0xC].copy_from_slice(&64u16.to_le_bytes());
    item[0xE] = 1;
    item[0xF] = format;
    item[0x30..0x38].copy_from_slice(&(texture.as_ptr() as u64).to_le_bytes());
    item
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

#[test]
fn a_read_back_reads_the_texture_in_place_unless_a_copy_is_wanted() {
    let mut texture = [0u8; 0x60];
    let mut item = item_over(&mut texture, 0x1C, 0x7000_0000, 4096, 16, 0);
    // SAFETY: the test's item and texture, laid out as the title's.
    let size = unsafe { readback_dest_with(item.as_mut_ptr(), &calls(same)) };
    assert_eq!(size, 4096 * 16);
    assert_eq!(u32_at(&item, 0x58), 1024, "256 pixels of 32 bits a row");
    assert_eq!(u64_at(&item, 0x18), 0x7000_0000, "the texture's memory, as it is");
    assert_eq!(u64_at(&item, 0x50), 0, "no copy");
    assert_eq!(u64_at(&item, 0x60), 0x6e77, "the getter set");

    let mut texture = [0u8; 0x60];
    let mut item = item_over(&mut texture, 0x1C, 0x7000_0000, 4096, 16, 1);
    // SAFETY: as above.
    unsafe { readback_dest_with(item.as_mut_ptr(), &calls(same)) };
    assert_eq!(u64_at(&item, 0x50), 0x5000_0000 + 4096 * 16, "the heap block of the copy");
    assert_eq!(u64_at(&item, 0x18), u64_at(&item, 0x50));
}

#[test]
fn a_read_back_of_a_substituted_compressed_format_counts_rows_of_blocks() {
    let mut texture = [0u8; 0x60];
    // Format 0x14 is one the title substitutes (bit 20 of its mask); here by BC1-like 0x47.
    let mut item = item_over(&mut texture, 0x14, 0x7000_0000, 0, 0, 0);
    // SAFETY: as above.
    let size = unsafe { readback_dest_with(item.as_mut_ptr(), &calls(substitute)) };
    assert_eq!(item[0xF], 0x47);
    // The title's arithmetic for a compressed format: bits x blocks >> 1 (64 x 16 / 2).
    assert_eq!(u32_at(&item, 0x58), 512);
    assert_eq!(size, 777, "no bytes on the texture: the plain size");
}
