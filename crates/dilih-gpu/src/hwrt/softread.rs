//! (`DILIH_HW_RT_SOFT_READS=1`, live; off unless `1`) Native RT inputs read as the GPU side reads
//! title memory (`crate::host::read_into`), not through `title_readable`.
//!
//! Ported from Darner (tyr0nsur/Darner, `DARNER_HW_RT_SOFT_READS`, fa0b1fc: "BLAS inputs read
//! without making host views"; BLAS prep about 200 -> 25 ms a second there).
//!
//! **Why.** `title_readable` makes every view the runtime keeps in its books alone a mapping of
//! the host's (`watch::soft_make_real`, under the guards' write lock) and then asks Windows about
//! the pages (`VirtualQuery`). AO207: `NtQueryVirtualMemory` 1.19 ms a frame on the submitting
//! thread (the meshlet memo's hit check), 1.66 on the translating threads, 1.59 on the title's
//! (`read_geometries`' transforms).
//!
//! **Exact.** A read that succeeds gives the bytes the old in-place read would have (the copy
//! fails where a page is not there, and reads views in the books from their pages). Where it
//! fails, the old way runs as before, so nothing that was readable is read as not readable.
//! What is no longer done is making those books-only views mappings of the host's, which only the
//! check needed.
//!
//! Where: the meshlet index memo's hit check (`ibmemo`), the transforms `read_geometries` keeps
//! with a request, the transforms a build stages, the count of given transforms (`hwrt_tx`), and
//! at submission (`late`) the plain copies and the first bytes compared with those recorded.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_HW_RT_SOFT_READS", crate::live::one);

/// Since the start: reads made so, bytes, reads that failed (the old way ran).
static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether the switch is on (read per input).
pub(crate) fn on() -> bool {
    SWITCH.on()
}

/// `dst.len()` bytes of title memory at `addr` into `dst`, as the GPU side reads them; false if a
/// page is not there (the caller then asks the old way).
pub(crate) fn read(addr: u64, dst: &mut [u8]) -> bool {
    read_with(addr, dst, &|at, d| crate::host::read_into(at as *const u8, d))
}

fn read_with(addr: u64, dst: &mut [u8], reader: &dyn Fn(u64, &mut [u8]) -> bool) -> bool {
    if addr == 0 || dst.is_empty() {
        return false;
    }
    let ok = reader(addr, dst);
    N[0].fetch_add(1, Relaxed);
    N[1].fetch_add(dst.len() as u64, Relaxed);
    if !ok {
        N[2].fetch_add(1, Relaxed);
    }
    ok
}

/// A transform's 12 words, read so; `None` if the read failed.
pub(crate) fn transform(addr: u64) -> Option<[u32; 12]> {
    let mut b = [0u8; 48];
    read(addr, &mut b).then(|| std::array::from_fn(|i| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]])))
}

/// A transform's 12 words with the switch on and the read good; else the old check and read.
pub(crate) fn transform_or(addr: u64, old: impl FnOnce() -> Option<[u32; 12]>) -> Option<[u32; 12]> {
    if addr != 0 && on() && let Some(words) = transform(addr) {
        return Some(words);
    }
    old()
}

fn line_text(n: [u64; 3], on: bool) -> Option<String> {
    let [reads, bytes, failed] = n;
    (reads > 0).then(|| {
        format!(
            "native RT inputs read as the GPU side reads them (DILIH_HW_RT_SOFT_READS={}, from Darner), since the start: {reads} reads, \
             {:.1} MB, {failed} of them not all there (asked the old way)",
            u8::from(on),
            bytes as f64 / 1e6
        )
    })
}

/// With the native RT lines.
pub(super) fn line() {
    if let Some(text) = line_text(N.each_ref().map(|n| n.load(Relaxed)), on()) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_counts_and_a_failed_one_says_so() {
        let mut d = [0u8; 4];
        assert!(!read_with(0, &mut d, &|_, _| true), "address 0 is not read");
        assert!(read_with(64, &mut d, &|at, d| {
            d.copy_from_slice(&(at as u32).to_le_bytes());
            true
        }));
        assert_eq!(u32::from_le_bytes(d), 64);
        assert!(!read_with(64, &mut d, &|_, _| false));
    }

    #[test]
    fn a_transform_is_the_words_in_memory_and_off_asks_the_old_way() {
        let words: [u32; 12] = std::array::from_fn(|i| 0x3f80_0000 + i as u32);
        let addr = words.as_ptr() as u64;
        assert_eq!(transform(addr), Some(words));
        // Off (unset in tests): the old way's answer, whatever memory holds.
        if !on() {
            assert_eq!(transform_or(addr, || None), None);
            assert_eq!(transform_or(addr, || Some([7; 12])), Some([7; 12]));
        }
    }

    #[test]
    fn the_line_waits_for_a_read() {
        assert!(line_text([0; 3], true).is_none());
        let text = line_text([10, 2_000_000, 1], true).unwrap();
        assert!(text.contains("=1, from Darner"), "{text}");
        assert!(text.contains("10 reads, 2.0 MB, 1 of them not all there"), "{text}");
    }
}
