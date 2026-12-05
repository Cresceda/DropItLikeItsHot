//! (`DILIH_HW_RT_IB_MEMO=1`, live: off unless `1`; `verify`) The decode of a meshlet index buffer
//! at submission, remembered while the buffer's bytes stay the same.
//!
//! With `DILIH_HW_RT_INPUTS_AT_SUBMIT` (on) every meshlet index buffer of a BLAS build is decoded
//! as its list is submitted, on the submitting thread, every time. A dynamic mesh is built again
//! every frame (some 70 updates and 220 index buffers a frame in AO199, 1.5-2 MB of indices), and
//! its index buffer never changes: only its vertices move. The decode was 1.25 ms a frame of the
//! submitting thread's own code and 0.96 ms of `NtQueryVirtualMemory` under it (AO187's profile:
//! three questions about the mapping a buffer, the last over 256 KiB).
//!
//! With the switch a decode is kept by the buffer's address, counts and winding, with a digest
//! (`crate::texture::digest`, 128 bits) of the bytes it read: from the buffer's first byte to the
//! highest vertex index a triangle named. The next decode of the same key asks once whether those
//! bytes are still mapped, digests them, and on the same digest copies the kept indices.
//!
//! Exact: the kept indices are not the first decode's. They are decoded again from a copy of the
//! source bytes taken after it, and the digest is that copy's, so the pair holds whatever the
//! title wrote meanwhile. Nothing is kept of a decode in which a triangle named a vertex index
//! past what was mapped (its result depends on the mapping too). The submission that misses is
//! given the decode of title memory, as without the switch.
//!
//! `verify`: a hit is decoded all the same and compared; the decode is what is used. The line's
//! "differences" must be 0.
//!
//! Live: read once per index buffer, on the thread that fills the batch. What is kept under one
//! value is checked against the bytes before any use, so a change between frames or within one
//! needs nothing. At most [`LIMIT`] bytes of indices are kept: past that, what the last two
//! frames did not use is let go.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};

use super::{decode_meshlet_copy, decode_title_meshlet_ib, decode_title_meshlet_ib_read, title_readable};
use crate::texture::{Digest, digest};

const OFF: u64 = 0;
const ON: u64 = 1;
const VERIFY: u64 = 2;

static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_HW_RT_IB_MEMO", mode_of);

/// `DILIH_HW_RT_IB_MEMO`'s value: `1` on, `verify`, anything else (and unset) off.
/// On by default since run AO206 (2026-12-04): verify 248,515 hits compared, 0 differences; busy -1.4 ms alone,
/// part of the both-on gain above (`texture/blind.rs`). `=0` off, `verify` to check.
fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        None | Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

/// Indices kept at most, in bytes.
const LIMIT: usize = 64 << 20;

/// The buffer's address as asked, the index count asked, the vertex count, the winding.
type Key = (u64, u32, u32, bool);

struct Entry {
    /// Of the `len` bytes at the buffer's start that `out` was decoded from.
    digest: Digest,
    len: u64,
    /// The frame that last used it.
    used: u64,
    out: Box<[u8]>,
}

#[derive(Default)]
struct Memo {
    entries: HashMap<Key, Entry>,
    bytes: usize,
}

impl Memo {
    /// Keeps `entry`; past the limit, lets go of what `frame` and the one before did not use
    /// first, and of the new one if that is not enough.
    fn keep(&mut self, key: Key, entry: Entry, frame: u64, limit: usize) {
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.out.len();
        }
        if self.bytes + entry.out.len() > limit {
            self.entries.retain(|_, e| e.used + 1 >= frame);
            self.bytes = self.entries.values().map(|e| e.out.len()).sum();
            if self.bytes + entry.out.len() > limit {
                return;
            }
        }
        self.bytes += entry.out.len();
        self.entries.insert(key, entry);
    }
}

static MEMO: LazyLock<Mutex<Memo>> = LazyLock::new(Default::default);

/// Since the start: 0 decodes copied from the memo, 1 decodes made (nothing kept for the key),
/// 2 of them with the bytes changed since they were kept (or no longer mapped), 3 not kept as a
/// triangle named an index past the mapping, 4 not kept as the bytes changed under the decode,
/// 5 (verify) hits compared, 6 of them that differ, 7 bytes of indices copied.
static N: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

fn count(what: usize, n: u64) {
    N[what].fetch_add(n, Relaxed);
}

thread_local! {
    /// (`DILIH_HW_RT_SOFT_READS`) The bytes a hit's check read, kept for the next.
    static SOFT_COPY: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The `len` bytes of title memory at `ib`.
///
/// # Safety
/// They must be readable ([`title_readable`]).
unsafe fn source<'a>(ib: u64, len: u64) -> &'a [u8] {
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(ib as *const u8, len as usize) }
}

/// [`decode_title_meshlet_ib`] into `out` (empty); or, where the buffer's bytes are those a kept
/// decode was made from, the kept indices given to `kept` and `out` left empty (no copy of them
/// but the caller's). Whether there are indices.
pub(super) fn decode(ib_va: u64, icount: u32, vertex_count: u32, flip: bool, out: &mut Vec<u8>, kept: &mut dyn FnMut(&[u8])) -> bool {
    let mode = MODE.get();
    if mode == OFF || !out.is_empty() {
        return decode_title_meshlet_ib(ib_va, icount, vertex_count, flip, out).is_some();
    }
    let key = (ib_va, icount, vertex_count, flip);
    decode_in(&mut MEMO.lock().unwrap_or_else(|e| e.into_inner()), mode == VERIFY, crate::frame::current(), LIMIT, key, out, kept)
}

fn decode_in(memo: &mut Memo, verify: bool, frame: u64, limit: usize, key: Key, out: &mut Vec<u8>, kept: &mut dyn FnMut(&[u8])) -> bool {
    let (ib_va, icount, vertex_count, flip) = key;
    let ib = ib_va & !3;
    if let Some(entry) = memo.entries.get_mut(&key) {
        // (`DILIH_HW_RT_SOFT_READS`) The bytes read as the GPU side reads them; where that fails,
        // or off: read in place where `title_readable` found all of it mapped.
        let soft = super::softread::on()
            .then(|| {
                SOFT_COPY.with_borrow_mut(|copy| {
                    copy.resize(entry.len as usize, 0);
                    super::softread::read(ib, copy).then(|| digest(copy) == entry.digest)
                })
            })
            .flatten();
        // SAFETY: read only where `title_readable` found all of it mapped.
        let same = soft.unwrap_or_else(|| title_readable(ib, entry.len) && digest(unsafe { source(ib, entry.len) }) == entry.digest);
        if same {
            entry.used = frame;
            if verify {
                let ok = decode_title_meshlet_ib(ib_va, icount, vertex_count, flip, out).is_some();
                count(5, 1);
                if !ok || out[..] != entry.out[..] {
                    count(6, 1);
                    if N[6].load(Relaxed) <= 8 {
                        tracing::warn!(
                            ib = format_args!("{ib_va:#x}"),
                            icount,
                            "DILIH_HW_RT_IB_MEMO=verify: the kept indices are not the decode's"
                        );
                    }
                }
                return ok;
            }
            kept(&entry.out);
            count(0, 1);
            count(7, entry.out.len() as u64);
            return true;
        }
        count(2, 1);
        if let Some(old) = memo.entries.remove(&key) {
            memo.bytes -= old.out.len();
        }
    }
    count(1, 1);
    let Some((_, _, read)) = decode_title_meshlet_ib_read(ib_va, icount, vertex_count, flip, out) else {
        return false;
    };
    if read.clipped || !title_readable(ib, read.len) {
        count(3, 1);
        return true;
    }
    // The pair that is kept: a copy of the bytes, and that copy's decode.
    // SAFETY: `title_readable` just found them mapped.
    let copy = unsafe { source(ib, read.len) }.to_vec();
    let mut again = Vec::new();
    match decode_meshlet_copy(&copy, icount, vertex_count, flip, &mut again) {
        Some((_, of_copy)) if !of_copy.clipped => {
            let entry = Entry { digest: digest(&copy), len: read.len, used: frame, out: again.into_boxed_slice() };
            memo.keep(key, entry, frame, limit);
        }
        _ => count(4, 1),
    }
    true
}

/// The line beside the other native RT lines (totals since the start, as theirs).
pub(super) fn line() {
    let (kept, bytes) = {
        let memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
        (memo.entries.len(), memo.bytes)
    };
    let n: [u64; 8] = std::array::from_fn(|i| N[i].load(Relaxed));
    if let Some(text) = line_text(MODE.get(), n, kept, bytes) {
        tracing::info!("{text}");
    }
}

fn line_text(mode: u64, n: [u64; 8], kept: usize, bytes: usize) -> Option<String> {
    if mode == OFF && n.iter().all(|&v| v == 0) {
        return None;
    }
    Some(format!(
        "native RT meshlet index memo (DILIH_HW_RT_IB_MEMO={}: live), since the start: {} decodes copied from the memo ({} MB of \
         indices), {} made ({} with the bytes changed or gone since kept, {} not kept for an index past the mapping, {} for bytes \
         changed under the decode); verify: {} hits compared, {} differences (must be 0); {kept} buffers, {} MB kept of {} MB",
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        n[0],
        n[7] >> 20,
        n[1],
        n[2],
        n[3],
        n[4],
        n[5],
        n[6],
        bytes >> 20,
        LIMIT >> 20,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A meshlet index buffer of `meshlets` meshlets of 4 vertex indices each and two triangles
    /// a meshlet, vertex indices counting up from `first`.
    fn buffer(meshlets: u32, first: u16) -> Vec<u8> {
        let tris = meshlets * 2;
        let mut b = Vec::new();
        b.extend_from_slice(&meshlets.to_le_bytes());
        b.extend_from_slice(&tris.to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        for m in 0..meshlets {
            // `base_vi` in the second word.
            b.extend_from_slice(&[0; 4]);
            b.extend_from_slice(&(m * 4).to_le_bytes());
            b.extend_from_slice(&[0; 8]);
        }
        for m in 0..meshlets {
            for (i0, i1, i2) in [(0u32, 1u32, 2u32), (2, 1, 3)] {
                b.extend_from_slice(&(i0 | i1 << 7 | i2 << 14 | m << 21).to_le_bytes());
            }
        }
        for v in 0..meshlets * 4 {
            b.extend_from_slice(&(first + v as u16).to_le_bytes());
        }
        b
    }

    fn plain(b: &[u8], icount: u32, vertex_count: u32, flip: bool) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        decode_title_meshlet_ib(b.as_ptr() as u64, icount, vertex_count, flip, &mut out).map(|_| out)
    }

    /// The indices [`decode_in`] gives, decoded or kept (never both).
    fn through(memo: &mut Memo, verify: bool, frame: u64, key: Key) -> Option<Vec<u8>> {
        let (mut out, mut given) = (Vec::new(), None);
        let ok = decode_in(memo, verify, frame, LIMIT, key, &mut out, &mut |kept| given = Some(kept.to_vec()));
        assert!(given.is_none() || out.is_empty());
        ok.then(|| given.unwrap_or(out))
    }

    #[test]
    fn the_switch_reads_off_on_and_verify() {
        assert_eq!(mode_of(None), ON);
        assert_eq!(mode_of(Some("0")), OFF);
        assert_eq!(mode_of(Some(" 1 ")), ON);
        assert_eq!(mode_of(Some("verify")), VERIFY);
        assert_eq!(mode_of(Some("2")), OFF);
    }

    /// The decode of a copy of the bytes read is the decode of the buffer, and says how far it
    /// read: the same length, nothing clipped.
    #[test]
    fn a_copy_of_what_was_read_decodes_to_the_same_indices() {
        let b = buffer(5, 100);
        for (icount, vertex_count, flip) in [(30, 1000, false), (30, 1000, true), (12, 1000, false), (999, 1000, false), (30, 110, false)] {
            let mut out = Vec::new();
            let (_, n, read) = decode_title_meshlet_ib_read(b.as_ptr() as u64, icount, vertex_count, flip, &mut out).expect("decodes");
            assert!(!read.clipped);
            assert!(read.len as usize <= b.len(), "{} of {}", read.len, b.len());
            let mut again = Vec::new();
            let (n_copy, of_copy) = decode_meshlet_copy(&b[..read.len as usize], icount, vertex_count, flip, &mut again).expect("decodes");
            assert_eq!((n_copy, of_copy), (n, read));
            assert_eq!(again, out, "icount {icount} vertices {vertex_count} flip {flip}");
        }
        // All ten triangles asked for: every vertex index is read, to the buffer's end.
        let mut out = Vec::new();
        let (_, n, read) = decode_title_meshlet_ib_read(b.as_ptr() as u64, 30, 1000, false, &mut out).expect("decodes");
        assert_eq!((n, read.len as usize), (30, b.len()));
        assert_eq!(&out[..12], &[100, 0, 101, 0, 102, 0, 102, 0, 101, 0, 103, 0]);
        // A copy cut short of an index a triangle names: clipped, never taken for the whole.
        let mut cut = Vec::new();
        let (_, of_cut) = decode_meshlet_copy(&b[..b.len() - 2], 30, 1000, false, &mut cut).expect("decodes");
        assert!(of_cut.clipped);
        assert_ne!(cut, out);
        // No header, no triangles: as the decode of title memory.
        assert_eq!(decode_meshlet_copy(&b[..8], 30, 1000, false, &mut cut), None);
        assert_eq!(decode_meshlet_copy(&b, 2, 1000, false, &mut cut), None);
        assert_eq!(decode_meshlet_copy(&[0; 64], 30, 1000, false, &mut cut), None);
    }

    /// Hits give the plain decode's bytes; a change of any byte read (the header, a meshlet, a
    /// triangle, a vertex index) is a miss that gives the new decode and is kept in its turn.
    #[test]
    fn the_memo_gives_the_plain_decode_until_a_byte_it_read_changes() {
        let mut b = buffer(6, 7);
        let key = (b.as_ptr() as u64, 36u32, 500u32, false);
        let mut memo = Memo::default();
        let made = || N[1].load(Relaxed);
        let run = |memo: &mut Memo, b: &[u8], frame: u64| {
            assert_eq!(through(memo, false, frame, key), plain(b, key.1, key.2, key.3));
        };
        run(&mut memo, &b, 1);
        assert_eq!(memo.entries.len(), 1);
        let before = made();
        run(&mut memo, &b, 2);
        run(&mut memo, &b, 3);
        assert_eq!(made(), before, "two hits");
        assert_eq!(memo.entries[&key].used, 3);
        let vertex_indices = b.len() - 6 * 4 * 2;
        for (frame, at) in [(4u64, 12 + 4), (5, 12 + 6 * 16 + 5), (6, vertex_indices + 3), (7, b.len() - 1)] {
            b[at] ^= 1;
            let before = made();
            run(&mut memo, &b, frame);
            assert_eq!(made(), before + 1, "byte {at} changed: decoded again");
            run(&mut memo, &b, frame);
            assert_eq!(made(), before + 1, "and kept");
        }
        // Another count or winding is another key.
        assert_eq!(through(&mut memo, false, 8, (key.0, 12, key.2, true)), plain(&b, 12, key.2, true));
        assert_eq!(memo.entries.len(), 2);
        // A header that names nothing: no indices, nothing kept, as the plain decode.
        b[..8].fill(0);
        assert_eq!(through(&mut memo, false, 9, key), None);
        assert!(!memo.entries.contains_key(&key));
    }

    /// Verify uses the decode and counts a kept entry that is not it.
    #[test]
    fn verify_decodes_all_the_same_and_counts_what_differs() {
        let b = buffer(3, 0);
        let key = (b.as_ptr() as u64, 18u32, 100u32, false);
        let mut memo = Memo::default();
        assert!(through(&mut memo, true, 1, key).is_some());
        let (compared, differ) = (N[5].load(Relaxed), N[6].load(Relaxed));
        assert_eq!(through(&mut memo, true, 2, key), plain(&b, 18, 100, false));
        assert_eq!((N[5].load(Relaxed), N[6].load(Relaxed)), (compared + 1, differ));
        // A kept entry made wrong by hand is found, and not used.
        memo.entries.get_mut(&key).expect("kept").out[0] ^= 0xff;
        assert_eq!(through(&mut memo, true, 3, key), plain(&b, 18, 100, false));
        assert_eq!((N[5].load(Relaxed), N[6].load(Relaxed)), (compared + 2, differ + 1));
    }

    /// Past the limit what the last two frames did not use goes; what they used stays, and a
    /// new entry that still does not fit is not kept.
    #[test]
    fn the_memo_lets_go_of_what_recent_frames_did_not_use() {
        let entry = |used: u64| Entry { digest: digest(&[]), len: 0, used, out: vec![0u8; 100].into_boxed_slice() };
        let mut memo = Memo::default();
        for k in 0..3u64 {
            memo.keep((k, 0, 0, false), entry(k + 1), k + 1, 300);
        }
        assert_eq!((memo.entries.len(), memo.bytes), (3, 300));
        // Frame 4: the entries used in frames 1 and 2 go, frame 3's stays.
        memo.keep((9, 0, 0, false), entry(4), 4, 300);
        assert_eq!((memo.entries.len(), memo.bytes), (2, 200));
        assert!(memo.entries.contains_key(&(2, 0, 0, false)) && memo.entries.contains_key(&(9, 0, 0, false)));
        // The same key again takes its old entry's place.
        memo.keep((9, 0, 0, false), entry(4), 4, 300);
        assert_eq!((memo.entries.len(), memo.bytes), (2, 200));
        // Everything recent and no room: the new one is not kept.
        memo.keep((10, 0, 0, false), entry(4), 4, 250);
        assert_eq!((memo.entries.len(), memo.bytes), (2, 200));
    }

    #[test]
    fn the_line_is_quiet_when_off_and_unused() {
        assert_eq!(line_text(OFF, [0; 8], 0, 0), None);
        let text = line_text(ON, [900, 100, 3, 2, 1, 0, 0, 5 << 20], 40, 3 << 20).expect("a line");
        assert!(text.contains("(DILIH_HW_RT_IB_MEMO=1: live), since the start: 900 decodes copied from the memo (5 MB of indices), 100 made (3 with"), "{text}");
        assert!(text.ends_with("verify: 0 hits compared, 0 differences (must be 0); 40 buffers, 3 MB kept of 64 MB"), "{text}");
        assert!(line_text(VERIFY, [0; 8], 0, 0).expect("a line").contains("=verify: live"));
    }
}
