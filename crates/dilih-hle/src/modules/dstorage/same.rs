//! (`DILIH_DSTORAGE_SAME=1`, live; off unless set) A compressed storage request
//! for a piece read before (same file object, offset, sizes, options) into the
//! same destination, whose bytes there still hash (BLAKE3) to what the read
//! before left, is not read nor inflated nor unpacked: the destination already
//! holds what it would get. Everything a write tells (the guards opened and the
//! write noted, as [`super::into_destination`] does for an address or one run of
//! pages) is still told, so our copies of that memory are taken again as after
//! a real write: the outcome is the same bytes and the same notes, only sooner.
//! Ported from foxhound's `VICTORY_DSTORAGE_SAME` (its 0433dc9, ad49c2d,
//! d406463; CREDITS.md), simplified: a hit is told as a write, so foxhound's
//! let-go and card-written guards are not needed here.
//!
//! **Why** (AO232/AO236/AO237): 77-96 % of the requests while the camera turns
//! are pieces decompressed again within the last 30-60 s (the streaming line's
//! "sources decompressed again"), and the storage workers take 2-5 s of work a
//! second in the turns (4,000-8,700 requests a second).
//!
//! **Kept**: a piece's first read only notes its destination; from its second
//! on, the destination's hash after the write. Only destinations at an address
//! or in one run of pages (one view); others always run. At most 2^18 pieces
//! (then those without a hash go, then all).
//!
//! **Live**: read once per request; a change only starts or stops noting and
//! skipping, and an entry noted under the old value is still exact.
//!
//! Line every 10 s while on (`dilih_hle::modules::dstorage::same`): requests
//! completed at once and MB not read, repeats run anyway (another destination,
//! bytes differ, not one view), the hashing's ms.

use super::{PAGE_DESTINATION, Request, cpu};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static ON: dilih_gpu::live::Switch = dilih_gpu::live::Switch::new("DILIH_DSTORAGE_SAME", dilih_gpu::live::one);

pub(super) fn on() -> bool {
    ON.on()
}

/// Where a request writes: an address, or its page numbers and the offset
/// into the first.
#[derive(Clone, PartialEq, Eq, Debug)]
enum To {
    Address(usize),
    Pages(Vec<usize>, usize),
}

struct Left {
    to: To,
    hash: Option<[u8; 32]>,
}

static LEFT: Mutex<Option<HashMap<cpu::Key, Left>>> = Mutex::new(None);
/// Hits, bytes of hits, runs as the destination differs, as the bytes differ,
/// as no one view shows it, hashing ns.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const MOST: usize = 1 << 18;

fn to(r: &Request) -> To {
    if r.options & PAGE_DESTINATION == 0 {
        To::Address(r.destination as usize)
    } else {
        let offset = (r.page_offset & 0xffff) as usize;
        To::Pages(super::read_list(r.destination.cast(), offset, r.destination_size as usize), offset)
    }
}

/// BLAKE3 of the destination's `len` bytes, if one view shows them.
fn hash(to: &To, len: usize) -> Option<[u8; 32]> {
    let started = std::time::Instant::now();
    let hash = match to {
        // SAFETY: the title's destination of `len` bytes, its until completion.
        To::Address(at) => Some(*blake3::hash(unsafe { std::slice::from_raw_parts(*at as *const u8, len) }).as_bytes()),
        To::Pages(pages, offset) => {
            super::super::xmem::page_window(pages, *offset, len).map(|mut w| *blake3::hash(w.bytes()).as_bytes())
        }
    };
    COUNTS[5].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    hash
}

/// What a lookup decides (kept apart from memory for the tests).
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Done: the destination holds it.
    Holds,
    /// Not seen, or seen once: run.
    New,
    /// Run: another destination, bytes differ, or not one view.
    Differs(usize),
}

fn judge(left: Option<(&To, Option<[u8; 32]>)>, to: &To, now: impl FnOnce() -> Option<[u8; 32]>) -> Verdict {
    match left {
        None | Some((_, None)) => Verdict::New,
        Some((was, _)) if was != to => Verdict::Differs(2),
        Some((_, Some(want))) => match now() {
            Some(h) if h == want => Verdict::Holds,
            Some(_) => Verdict::Differs(3),
            None => Verdict::Differs(4),
        },
    }
}

/// Whether `r` (a compressed request of key `key`) is done already: its
/// destination holds what it would get. Then what a write tells is told.
pub(super) fn holds(r: &Request, key: &cpu::Key) -> bool {
    let len = r.destination_size as usize;
    let to = to(r);
    let left = LEFT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(key).map(|l| (l.to.clone(), l.hash)));
    let verdict = judge(left.as_ref().map(|(t, h)| (t, *h)), &to, || hash(&to, len));
    line();
    match verdict {
        Verdict::Holds => {
            COUNTS[0].fetch_add(1, Relaxed);
            COUNTS[1].fetch_add(len as u64, Relaxed);
            told_as_written(&to, len);
            true
        }
        Verdict::New => false,
        Verdict::Differs(i) => {
            COUNTS[i].fetch_add(1, Relaxed);
            false
        }
    }
}

/// What [`super::into_destination`] tells after a write of an address or of
/// one run of pages, for bytes that are already there.
fn told_as_written(to: &To, len: usize) {
    match to {
        To::Address(at) => {
            drop(dilih_gpu::kernel_writing(*at, len));
            if super::super::xmem::stream_notice() {
                dilih_gpu::kernel_will_write(*at, len);
            } else {
                dilih_gpu::title_memory_written(*at, len, false);
            }
        }
        To::Pages(pages, offset) => {
            let _card = dilih_gpu::cardonly::pool_writing();
            super::super::xmem::pages_written(pages, *offset, len);
        }
    }
}

/// `r` (key `key`) has written its destination: noted; hashed from the
/// piece's second read on.
pub(super) fn wrote(r: &Request, key: cpu::Key) {
    let len = r.destination_size as usize;
    let to = to(r);
    let seen = LEFT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&key));
    let hash = if seen { hash(&to, len) } else { None };
    let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    let map = left.get_or_insert_with(HashMap::new);
    if map.len() >= MOST && !map.contains_key(&key) {
        map.retain(|_, l| l.hash.is_some());
        if map.len() >= MOST {
            map.clear();
        }
    }
    map.insert(key, Left { to, hash });
}

fn line() {
    static SAID: AtomicU64 = AtomicU64::new(0);
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let said = SAID.load(Relaxed);
    if now < said + 10_000 || SAID.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let c = COUNTS.each_ref().map(|n| n.load(Relaxed));
    tracing::info!(
        "dstorage: repeats into a destination holding what they would get (DILIH_DSTORAGE_SAME: live), since the start: {} \
         completed at once ({} MB not read nor decompressed); run anyway: {} to another destination, {} whose bytes \
         differ, {} not shown by one view; hashing {} ms in all",
        c[0],
        c[1] >> 20,
        c[2],
        c[3],
        c[4],
        c[5] / 1_000_000
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_hashed_repeat_into_the_same_bytes_is_done() {
        let here = To::Address(0x1000);
        let h = [7u8; 32];
        assert_eq!(judge(None, &here, || Some(h)), Verdict::New, "first read");
        assert_eq!(judge(Some((&here, None)), &here, || Some(h)), Verdict::New, "second read: run, then hashed");
        assert_eq!(judge(Some((&here, Some(h))), &here, || Some(h)), Verdict::Holds);
        assert_eq!(judge(Some((&here, Some(h))), &here, || Some([8; 32])), Verdict::Differs(3));
        assert_eq!(judge(Some((&here, Some(h))), &To::Address(0x2000), || Some(h)), Verdict::Differs(2));
        let pages = To::Pages(vec![3, 4], 16);
        assert_eq!(judge(Some((&pages, Some(h))), &To::Pages(vec![3, 5], 16), || Some(h)), Verdict::Differs(2));
        assert_eq!(judge(Some((&pages, Some(h))), &pages, || None), Verdict::Differs(4), "not one view");
    }

    /// An address destination: noted, hashed on its second write, then held.
    #[test]
    fn a_destination_left_alone_is_held_after_two_reads() {
        let mut out = vec![5u8; 4096];
        let r = Request {
            options: 1,
            destination: out.as_mut_ptr().cast(),
            page_offset: 0,
            destination_size: out.len() as u32,
            source: std::ptr::null(),
            offset: 0,
            source_size: 10,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let key = cpu::Key { file: u64::MAX - 7, offset: 0, source: 10, options: 1, destination: 4096, intermediate: 0 };
        assert!(!holds(&r, &key));
        wrote(&r, key);
        assert!(!holds(&r, &key), "seen once: not hashed yet");
        wrote(&r, key);
        let to = To::Address(out.as_ptr() as usize);
        let left = LEFT.lock().unwrap().as_ref().unwrap().get(&key).map(|l| (l.to.clone(), l.hash));
        let (was, h) = left.unwrap();
        assert_eq!(judge(Some((&was, h)), &to, || hash(&to, 4096)), Verdict::Holds);
        out[100] = 6;
        assert_eq!(judge(Some((&was, h)), &to, || hash(&to, 4096)), Verdict::Differs(3), "the bytes changed");
    }
}
