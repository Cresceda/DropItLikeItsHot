//! (#67) The title's BLAS inputs that are decoded on the CPU (quant24 vertex buffers, meshlet
//! index buffers, a transform the card cannot read in place) read when the build's list is
//! submitted, not when the build is recorded (`DILIH_HW_RT_INPUTS_AT_SUBMIT`, on; `=0` as before).
//!
//! The title may write those bytes after it records the build and before the card runs it.
//! Read at recording, a mesh's first build could find its meshlet header not written yet ("failed
//! to decode title meshlet IB", runs DV1/DV2) or half written: the geometry was given inactive, or
//! wrong, for good in a static BLAS, and a dynamic mesh's decode was cached by address. Rays then
//! hit the wrong geometry: darker lighting, heavier rays, different from run to run.
//!
//! Now only the shape of each decoded input is fixed when the build is recorded, from what does
//! not depend on the bytes: a place of fixed size in the batch's upload memory, its size from the
//! title's counts and from how much of its memory is mapped. The bytes are read and decoded into
//! that place as the list is submitted ([`fill`], the upload's fill step, run in order with the
//! list's other steps), every time it is submitted. What cannot be decoded then is left
//! inactive in its place: indices `0,0,0`, positions NaN.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{align_stage, decode_title_quant24_vb, readable_len, title_readable};

/// 0 inputs read and decoded at submission, 1 of them whose first bytes changed since the build
/// was recorded, 2 not decodable when recorded but whole at submission (a geometry the read at
/// recording gave inactive), 3 not decodable at submission (left inactive in their place).
pub(super) static LATE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `DILIH_HW_RT_INPUTS_AT_SUBMIT`: on unless `0`.
pub(super) fn on() -> bool {
    crate::toggled!("DILIH_HW_RT_INPUTS_AT_SUBMIT")
}

/// How many of the first bytes of an input are looked at when the build is recorded, to tell
/// whether the title wrote them before the submission.
const PRINT_BYTES: u64 = 64;

/// What the first bytes of an input were when its build was recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Seen {
    print: u64,
    /// Whether a decode then would have found a usable header.
    whole: bool,
}

/// An input read at submission into its place in the batch's upload memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LateRead {
    /// [`super::decode_title_meshlet_ib`] of `tris` triangles at most: `tris * 6` bytes.
    MeshletIb { ib: u64, tris: u32, vertex_count: u32, flip: bool, seen: Seen },
    /// [`decode_title_quant24_vb`]: `vcount * 12` bytes.
    Quant24Vb { vb: u64, vcount: u32, stride: u64, seen: Seen },
    /// The title's bytes as they are.
    Copy { from: u64, len: u32 },
}

impl LateRead {
    /// The bytes of its place.
    fn len(&self) -> usize {
        match *self {
            LateRead::MeshletIb { tris, .. } => tris as usize * 6,
            LateRead::Quant24Vb { vcount, .. } => vcount as usize * 12,
            LateRead::Copy { len, .. } => len as usize,
        }
    }
}

/// The inputs a batch reads at submission: each at its offset in the batch's stage.
pub(super) type Late = Vec<(usize, LateRead)>;

/// A place of `len` bytes, 16-byte aligned, at the end of `stage` (zeros until it is filled).
fn place(stage: &mut Vec<u8>, len: usize) -> usize {
    let at = align_stage(stage) as usize;
    stage.resize(at + len, 0);
    at
}

/// The triangles a meshlet index buffer's place holds: those the title asks for (`icount / 3`),
/// at most as many as the packed triangles that fit in `readable` mapped bytes (each takes 4
/// after the 12-byte header), so the place never depends on the bytes, only on the mapping.
fn meshlet_tris(icount: u32, readable: u64) -> u32 {
    let fit = readable.saturating_sub(12) / 4;
    (icount / 3).min(u32::try_from(fit).unwrap_or(u32::MAX))
}

/// Whether a meshlet header (its first 8 bytes) names meshlets and triangles.
fn meshlet_header_whole(h: &[u8]) -> bool {
    h.len() >= 8 && {
        let w0 = u32::from_le_bytes([h[0], h[1], h[2], h[3]]);
        let w1 = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
        w0 & 0x1_FFFF != 0 && w1 != 0
    }
}

/// Whether a quant24 header (32 bytes: bias, swizzle, scale) holds finite numbers.
fn quant24_header_whole(h: &[u8]) -> bool {
    let f = |i: usize| f32::from_le_bytes([h[i * 4], h[i * 4 + 1], h[i * 4 + 2], h[i * 4 + 3]]);
    h.len() >= 32 && [0, 1, 2, 4, 5, 6].iter().all(|&i| f(i).is_finite())
}

/// FNV-1a over `bytes`.
fn print(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// The first bytes at `at` (up to `len`), read if mapped.
fn first_bytes(at: u64, len: u64) -> Vec<u8> {
    // (`DILIH_HW_RT_SOFT_READS`) Read as the GPU side reads them; where not all there, as before.
    if super::softread::on() {
        let mut bytes = vec![0u8; len.min(PRINT_BYTES) as usize];
        if super::softread::read(at, &mut bytes) {
            return bytes;
        }
    }
    let n = readable_len(at, len.min(PRINT_BYTES));
    if n == 0 {
        return Vec::new();
    }
    // SAFETY: `readable_len` found `n` mapped, readable bytes at `at`.
    unsafe { std::slice::from_raw_parts(at as *const u8, n as usize) }.to_vec()
}

/// What `readable_len(at, len)` says for each of `lens`, from `mapped`, its answer for the
/// longest of them: `readable_len` gives the mapped bytes from `at` on, cut at the length asked,
/// so a shorter ask's answer is the longer one's cut at its own length. (It also makes the
/// views in the books under what it asks about real: the longest ask covers the others'.)
fn asked_once<const N: usize>(mapped: u64, lens: [u64; N]) -> [u64; N] {
    lens.map(|len| mapped.min(len))
}

/// A meshlet index buffer's place in `stage`, read at submission: its offset and index count.
/// `None` when it cannot be given whatever the title writes (no buffer, nothing asked, its
/// header not mapped).
pub(super) fn stage_meshlet(
    stage: &mut Vec<u8>,
    late: &mut Late,
    ib_va: u64,
    icount: u32,
    vertex_count: u32,
    flip: bool,
) -> Option<(u64, u32)> {
    let ib = ib_va & !3;
    if ib == 0 || icount < 3 || vertex_count == 0 {
        return None;
    }
    // One question to Windows where there were three (the header's 12 bytes, the packed
    // triangles, the first bytes): the mapped bytes from `ib` on, as far as the longest of the
    // three asks, answer each of them ([`asked_once`]).
    let packed = 12 + u64::from(icount / 3) * 4;
    let [header, packed, first] = asked_once(readable_len(ib, packed.max(PRINT_BYTES)), [12, packed, PRINT_BYTES]);
    if header < 12 {
        return None;
    }
    let tris = meshlet_tris(icount, packed);
    if tris == 0 {
        return None;
    }
    // SAFETY: `readable_len` found `first` mapped, readable bytes at `ib`.
    let head = unsafe { std::slice::from_raw_parts(ib as *const u8, first as usize) };
    let seen = Seen { print: print(head), whole: meshlet_header_whole(head) };
    let read = LateRead::MeshletIb { ib: ib_va, tris, vertex_count, flip, seen };
    let at = place(stage, read.len());
    late.push((at, read));
    Some((at as u64, tris * 3))
}

/// A quant24 vertex buffer's place in `stage` (float3 positions), read at submission: its
/// offset. `None` when its memory is not mapped.
pub(super) fn stage_quant24(stage: &mut Vec<u8>, late: &mut Late, vb: u64, vcount: u32, stride: u64) -> Option<u64> {
    let actual_stride = (stride & 0x7FFF).max(8);
    if vb < 0x20 || vcount == 0 || !title_readable(vb - 0x20, 0x20) {
        return None;
    }
    let vbytes = u64::from(vcount - 1).checked_mul(actual_stride)?.checked_add(8)?;
    if !title_readable(vb, vbytes) {
        return None;
    }
    let head = first_bytes(vb - 0x20, PRINT_BYTES);
    let seen = Seen { print: print(&head), whole: quant24_header_whole(&head) };
    let read = LateRead::Quant24Vb { vb, vcount, stride, seen };
    let at = place(stage, read.len());
    late.push((at, read));
    Some(at as u64)
}

/// `len` of the title's bytes at `from`, as they are at submission: their offset in `stage`.
pub(super) fn stage_copy(stage: &mut Vec<u8>, late: &mut Late, from: u64, len: u32) -> u64 {
    let read = LateRead::Copy { from, len };
    let at = place(stage, read.len());
    late.push((at, read));
    at as u64
}

/// A place filled from what was decoded: the decoded bytes first, the rest inactive (indices
/// `0,0,0`, or NaN positions when `nan`). Nothing decoded: all of it inactive.
fn fill_slot(slot: &mut [u8], decoded: Option<&[u8]>, nan: bool) {
    let n = decoded.map_or(0, |d| d.len().min(slot.len()));
    if let Some(d) = decoded {
        slot[..n].copy_from_slice(&d[..n]);
    }
    let rest = &mut slot[n..];
    if nan {
        for c in rest.chunks_mut(4) {
            let bits = super::NAN_BITS.to_le_bytes();
            c.copy_from_slice(&bits[..c.len()]);
        }
    } else {
        rest.fill(0);
    }
}

thread_local! {
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Reads one input into `slot` (its place, of [`LateRead::len`] bytes).
fn read_into(slot: &mut [u8], read: &LateRead) {
    let (seen, at) = match *read {
        LateRead::Copy { from, len } => {
            // (`DILIH_HW_RT_SOFT_READS`) Read as the GPU side reads it; where not all there, as before.
            if super::softread::on() && super::softread::read(from, slot) {
                return;
            }
            if title_readable(from, u64::from(len)) {
                // SAFETY: `title_readable` verified `len` bytes at `from`.
                slot.copy_from_slice(unsafe { std::slice::from_raw_parts(from as *const u8, len as usize) });
            } else {
                slot.fill(0);
            }
            return;
        }
        LateRead::MeshletIb { ib, seen, .. } => (seen, ib & !3),
        LateRead::Quant24Vb { vb, seen, .. } => (seen, vb - 0x20),
    };
    LATE[0].fetch_add(1, Ordering::Relaxed);
    if print(&first_bytes(at, PRINT_BYTES)) != seen.print {
        LATE[1].fetch_add(1, Ordering::Relaxed);
    }
    SCRATCH.with_borrow_mut(|scratch| {
        scratch.clear();
        // (`DILIH_HW_RT_IB_MEMO`) Indices kept from an earlier decode of the same bytes went
        // into the place as they are.
        let mut filled = false;
        let (ok, nan) = match *read {
            LateRead::MeshletIb { ib, tris, vertex_count, flip, .. } => {
                let mut kept = |kept: &[u8]| {
                    fill_slot(slot, Some(kept), false);
                    filled = true;
                };
                (super::ibmemo::decode(ib, tris * 3, vertex_count, flip, scratch, &mut kept), false)
            }
            LateRead::Quant24Vb { vb, vcount, stride, .. } => {
                (decode_title_quant24_vb(vb, vcount, stride, scratch).is_some(), true)
            }
            LateRead::Copy { .. } => unreachable!(),
        };
        if ok {
            if !seen.whole {
                LATE[2].fetch_add(1, Ordering::Relaxed);
            }
        } else {
            LATE[3].fetch_add(1, Ordering::Relaxed);
            static TOLD: AtomicU64 = AtomicU64::new(0);
            if TOLD.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    read = ?read,
                    "hwrt: a BLAS input could not be decoded at submission; its triangles inactive in their place"
                );
            }
        }
        if !filled {
            fill_slot(slot, ok.then_some(scratch.as_slice()), nan);
        }
    });
}

/// At the batch's submission: reads every input of `late` into its place in the batch's upload
/// memory (`base`, `len` bytes).
///
/// # Safety
/// `base` must point to `len` writable bytes no one else touches meanwhile.
pub(super) unsafe fn fill(base: *mut u8, len: usize, late: &[(usize, LateRead)]) {
    for (at, read) in late {
        let n = read.len();
        if at.saturating_add(n) > len {
            continue;
        }
        // SAFETY: `at + n <= len`, within the caller's buffer.
        let slot = unsafe { std::slice::from_raw_parts_mut(base.add(*at), n) };
        read_into(slot, read);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_meshlet_place_depends_on_the_counts_and_the_mapping_never_on_the_bytes() {
        // All asked fit.
        assert_eq!(meshlet_tris(300, 12 + 100 * 4 + 999), 100);
        // Only 40 packed triangles' worth mapped.
        assert_eq!(meshlet_tris(300, 12 + 40 * 4), 40);
        assert_eq!(meshlet_tris(300, 11), 0);
        // A count not a multiple of 3 drops its last partial triangle.
        assert_eq!(meshlet_tris(301, u64::MAX), 100);
    }

    /// One ask for the longest length gives what each ask alone gives, wherever the mapping
    /// ends: on memory of ours with its last page given back.
    #[test]
    fn one_question_answers_the_three_it_stands_for() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: memory of our own, reserved and committed here, its second page decommitted.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(base, 0);
        // SAFETY: as above.
        assert_ne!(unsafe { VirtualFree((base + 4096) as *mut _, 4096, MEM_DECOMMIT) }, 0);
        // Asks that end before the mapping's end, at it and past it, from places near it.
        for back in [4096u64, 300, 64, 40, 12, 5, 1] {
            let at = base + 4096 - back;
            for packed in [16u64, 60, 64, 200, 5000] {
                let lens = [12, packed, PRINT_BYTES];
                let alone = lens.map(|len| readable_len(at, len));
                let once = asked_once(readable_len(at, packed.max(PRINT_BYTES)), lens);
                assert_eq!(once, alone, "{back} bytes before the end, packed {packed}");
                assert_eq!(first_bytes(at, PRINT_BYTES).len() as u64, once[2]);
                assert_eq!(title_readable(at, 12), once[0] >= 12);
            }
        }
        // Nothing mapped at all.
        assert_eq!(asked_once(readable_len(base + 4096, 64), [12, 16, 64]), [0, 0, 0]);
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn places_are_16_byte_aligned_and_zero_until_filled() {
        let mut stage = vec![7u8; 5];
        let at = place(&mut stage, 20);
        assert_eq!(at, 16);
        assert_eq!(stage.len(), 36);
        assert!(stage[16..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_place_holds_what_was_decoded_and_the_rest_inactive() {
        let mut slot = [9u8; 12];
        fill_slot(&mut slot, Some(&[1, 2, 3, 4, 5, 6]), false);
        assert_eq!(slot, [1, 2, 3, 4, 5, 6, 0, 0, 0, 0, 0, 0]);
        let mut slot = [9u8; 24];
        fill_slot(&mut slot, None, true);
        for c in slot.chunks(4) {
            assert!(f32::from_le_bytes([c[0], c[1], c[2], c[3]]).is_nan());
        }
        // More decoded than the place holds: cut, never past it.
        let mut slot = [0u8; 4];
        fill_slot(&mut slot, Some(&[1, 2, 3, 4, 5, 6]), false);
        assert_eq!(slot, [1, 2, 3, 4]);
    }

    #[test]
    fn headers_not_written_yet_are_told_apart() {
        assert!(!meshlet_header_whole(&[0; 12]));
        let mut h = [0u8; 12];
        h[0] = 2;
        assert!(!meshlet_header_whole(&h));
        h[4] = 3;
        assert!(meshlet_header_whole(&h));
        let mut q = [0u8; 32];
        assert!(quant24_header_whole(&q));
        q[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(!quant24_header_whole(&q));
        // The swizzle word is not a number.
        let mut q = [0u8; 32];
        q[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(quant24_header_whole(&q));
    }

    /// A meshlet index buffer: one meshlet at vertex index 0, `tris` packed triangles
    /// `(t, t+1, t+2)` local, then the vertex indices `0..` as `u16`, 16-byte aligned memory.
    fn meshlet_ib(tris: u32) -> Vec<u64> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&tris.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 16]);
        for t in 0..tris {
            let packed = t | ((t + 1) << 7) | ((t + 2) << 14);
            bytes.extend_from_slice(&packed.to_le_bytes());
        }
        for v in 0..(tris + 2) as u16 {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let mut words = vec![0u64; bytes.len().div_ceil(8)];
        // SAFETY: `words` holds at least `bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), words.as_mut_ptr().cast::<u8>(), bytes.len()) };
        words
    }

    #[test]
    fn a_meshlet_header_written_after_the_build_is_recorded_is_decoded_whole_at_submission() {
        let tris = 4u32;
        let mut ib = meshlet_ib(tris);
        let written = ib[0];
        // Written by "the title" through this pointer only, as the title writes its memory.
        let word = ib.as_mut_ptr();
        // Recorded before the title wrote its header.
        // SAFETY: `ib` holds this word.
        unsafe { word.write_volatile(0) };
        let va = word as u64;
        let (mut stage, mut late) = (vec![0xEEu8; 3], Late::new());
        let (at, icount) = stage_meshlet(&mut stage, &mut late, va, tris * 3, 64, false).unwrap();
        assert_eq!((at, icount), (16, 12));
        assert_eq!(stage.len(), 16 + 24);
        let before = LATE.each_ref().map(|c| c.load(Ordering::Relaxed));
        // The title writes it, then submits.
        // SAFETY: as above.
        unsafe { word.write_volatile(written) };
        let len = stage.len();
        // SAFETY: `stage` holds `len` bytes.
        unsafe { fill(stage.as_mut_ptr(), len, &late) };
        let got: Vec<u16> = stage[16..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(got, [0, 1, 2, 1, 2, 3, 2, 3, 4, 3, 4, 5]);
        let after = LATE.each_ref().map(|c| c.load(Ordering::Relaxed));
        // (Other tests may count too: at least these.)
        assert!(after[0] > before[0]);
        assert!(after[1] > before[1]);
        assert!(after[2] > before[2]);
        drop(ib);
    }

    #[test]
    fn a_meshlet_buffer_never_written_is_left_degenerate_in_its_place() {
        let tris = 3u32;
        let mut ib = meshlet_ib(tris);
        ib[0] = 0;
        let va = ib.as_mut_ptr() as u64;
        let (mut stage, mut late) = (Vec::new(), Late::new());
        let (at, _) = stage_meshlet(&mut stage, &mut late, va, tris * 3, 64, false).unwrap();
        stage[at as usize..].fill(0xAB);
        let len = stage.len();
        // SAFETY: `stage` holds `len` bytes.
        unsafe { fill(stage.as_mut_ptr(), len, &late) };
        assert!(stage[at as usize..].iter().all(|&b| b == 0));
    }

    #[test]
    fn quant24_positions_are_read_at_submission() {
        // Header: bias (1, 2, 3), swizzle 2 (as is), scale (1, 1, 1); then one vertex.
        let mut mem = [0u32; 10];
        let vb_at = 8;
        let base = mem.as_mut_ptr();
        let va = base as u64 + (vb_at as u64) * 4;
        let (mut stage, mut late) = (Vec::new(), Late::new());
        let at = stage_quant24(&mut stage, &mut late, va, 1, 8).unwrap() as usize;
        // Written after the build is recorded: the header, then the vertex (q0 = 5, q1 = 0,
        // q2 = 7).
        let header = [1f32, 2.0, 3.0, f32::from_bits(2), 1.0, 1.0, 1.0].map(f32::to_bits);
        let writes = header.into_iter().enumerate().chain([(vb_at, 5 << 8), (vb_at + 1, 7 << 16)]);
        for (i, w) in writes {
            // SAFETY: `mem` holds 10 words.
            unsafe { base.add(i).write_volatile(w) };
        }
        let len = stage.len();
        // SAFETY: `stage` holds `len` bytes.
        unsafe { fill(stage.as_mut_ptr(), len, &late) };
        let p: Vec<f32> = stage[at..at + 12].chunks(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        assert_eq!(p, [6.0, 2.0, 10.0]);
    }

    #[test]
    fn a_copy_takes_the_bytes_as_they_are_at_submission() {
        let mut src = [0u8; 48];
        let p = src.as_mut_ptr();
        let (mut stage, mut late) = (Vec::new(), Late::new());
        let at = stage_copy(&mut stage, &mut late, p as u64, 48) as usize;
        // SAFETY: `src` holds 48 bytes.
        unsafe {
            p.write_volatile(42);
            p.add(47).write_volatile(7);
        }
        let len = stage.len();
        // SAFETY: `stage` holds `len` bytes.
        unsafe { fill(stage.as_mut_ptr(), len, &late) };
        assert_eq!((stage[at], stage[at + 47]), (42, 7));
    }
}
