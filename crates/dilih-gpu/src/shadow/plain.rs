//! (`DILIH_CPU_SIDE_PLAIN`, off by default; `crate::sharedlean`) The CPU's side of a copy
//! with two sides (`Card::staging`) in plain memory of the process (`VirtualAlloc`), not in a
//! buffer of a custom `L0` heap that the card could read. Same bytes, same commit; they no
//! longer count as memory shared with the card, and making one costs no buffer creation.
//!
//! The audit (2026-12-03, integrate/all-on cd21d61bb): what of the card ever reads a CPU side.
//! - `Host::card_record`: the sends to the card side. With `DILIH_SEND_OWN` (on by default)
//!   the CPU copies what changed out of the CPU side into a send buffer
//!   (`host::send::take`, `Shadow::card_data`) and the card copies from there. Only when no
//!   send buffer could be made (`send::take` returned none) did the card copy straight from
//!   the CPU side. With plain sides `send::take` does not give up: it tries upload memory,
//!   memory shared with the card and card memory the CPU maps, waits and tries again, and stops
//!   the process loudly if none comes in two seconds (a send skipped would leave the card side
//!   stale: AO96's lesson). [`usable`] keeps plain sides off with `DILIH_SEND_OWN=0`.
//! - `host::upcheck` (`DILIH_UPCOPY_CHECK=1`, diagnostics): its check at rest compares the card
//!   side with the CPU side on the card; it leaves plain sides out.
//! - Nothing else: `Card::staging` is reached only through `Shadow::card_sides`, whose other
//!   callers read the card side's hashes (`before`), and the CPU side is never bound as a
//!   view. What shaders write comes back from the card side (fetch buffers) and is merged on
//!   the CPU into title memory and into the CPU side (`Shadow::card_merge`).
//! - The CPU side lives as long as its copy (`Card`), which `crate::host::retire` keeps until
//!   the card is done with the copy; with nothing of the card reading it, the CPU may free it
//!   with the copy.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// The CPU's sides in plain memory alive: how many, their bytes.
static ALIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`ALIVE`] now.
pub(crate) fn alive() -> [u64; 2] {
    [ALIVE[0].load(Ordering::Relaxed), ALIVE[1].load(Ordering::Relaxed)]
}

/// Whether plain sides are made for copies made from now on: asked (`DILIH_CPU_SIDE_PLAIN`
/// or `DILIH_SHARED_LEAN`) and the sends go through send buffers (`DILIH_SEND_OWN`).
pub(crate) fn usable() -> bool {
    crate::sharedlean::plain_asked() && crate::host::sends_own()
}

/// Plain memory of the process, committed, read and written by the CPU only.
pub(crate) struct Plain {
    at: *mut u8,
    len: usize,
    /// (`DILIH_CARD_CPU_FILE`, [`super::fileback`]) The temporary file `at` is a view of.
    file: Option<std::fs::File>,
}

// SAFETY: memory of our own, freed once; who writes which bytes is the copy's business, as
// with the mapping of a buffer.
unsafe impl Send for Plain {}
// SAFETY: as above.
unsafe impl Sync for Plain {}

impl Plain {
    /// `len` bytes, zeroed (as a new buffer is); none when the PC refuses the commit.
    pub(crate) fn new(len: u64) -> Option<Plain> {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let len = usize::try_from(len.max(1)).ok()?;
        if super::fileback::on()
            && let Some((at, file)) = super::fileback::map(len)
        {
            ALIVE[0].fetch_add(1, Ordering::Relaxed);
            ALIVE[1].fetch_add(len as u64, Ordering::Relaxed);
            return Some(Plain { at, len, file: Some(file) });
        }
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
        if at.is_null() {
            tracing::warn!(len, "no plain memory for a copy's CPU side");
            return None;
        }
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        ALIVE[1].fetch_add(len as u64, Ordering::Relaxed);
        Some(Plain { at, len, file: None })
    }

    pub(crate) fn data(&self) -> *mut u8 {
        self.at
    }
}

impl Drop for Plain {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        if let Some(file) = self.file.take() {
            // The view first; then the file closes, and is deleted.
            super::fileback::unmap(self.at, self.len);
            drop(file);
        } else {
            // SAFETY: our allocation, freed once.
            unsafe { VirtualFree(self.at.cast(), 0, MEM_RELEASE) };
        }
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        ALIVE[1].fetch_sub(self.len as u64, Ordering::Relaxed);
    }
}

/// The CPU's side of a copy with two sides.
pub(crate) enum CpuSide {
    /// A buffer in the PC's memory (`Host::shared_buffer`), as before.
    Buffer(ID3D12Resource),
    /// Plain memory ([`Plain`]): held for its bytes (the copy's `data` points into it), freed
    /// with it.
    Plain(#[allow(dead_code)] Plain),
}

impl CpuSide {
    /// The buffer, if it is one: what the card could copy from.
    pub(crate) fn resource(&self) -> Option<&ID3D12Resource> {
        match self {
            CpuSide::Buffer(buffer) => Some(buffer),
            CpuSide::Plain(_) => None,
        }
    }
}

/// A CPU side of `len` bytes for a copy with two sides, and where the CPU writes it: plain
/// memory when [`usable`], else (or when that is refused) a buffer shared with the card, named
/// a CPU side in the video memory book.
pub(crate) fn cpu_side(len: u64) -> Option<(CpuSide, *mut u8)> {
    if usable()
        && let Some(plain) = Plain::new(len)
    {
        let data = plain.data();
        return Some((CpuSide::Plain(plain), data));
    }
    let (buffer, data) = crate::host::host()?.shared_buffer(len)?;
    crate::host::vidbook::kind(&buffer, crate::host::vidbook::Kind::CpuSide);
    Some((CpuSide::Buffer(buffer), data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_memory_is_zeroed_writable_and_counted_until_it_goes() {
        let before = alive();
        let plain = Plain::new(3 * 65_536 + 5).expect("plain memory");
        let after = alive();
        assert_eq!(after[0], before[0] + 1);
        assert_eq!(after[1], before[1] + 3 * 65_536 + 5);
        // SAFETY: inside the allocation.
        unsafe {
            assert!(std::slice::from_raw_parts(plain.data(), 3 * 65_536 + 5).iter().all(|&b| b == 0));
            plain.data().add(3 * 65_536 + 4).write(7);
            assert_eq!(plain.data().add(3 * 65_536 + 4).read(), 7);
        }
        let side = CpuSide::Plain(plain);
        assert!(side.resource().is_none(), "nothing of the card can copy from a plain side");
        drop(side);
        // (Unit tests run one at a time, `--test-threads=1`.)
        assert_eq!(alive(), before);
    }
}
