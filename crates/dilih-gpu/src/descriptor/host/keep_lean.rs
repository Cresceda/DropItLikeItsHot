//! (`DILIH_KEEP_LEAN`) A slot's hold of what it views, with less traffic on
//! lines all recording threads share.
//!
//! [`super::HostHeap::keep`] runs for every slot made (AO136: 4.0 ms a frame
//! of the list threads, three quarters of it in the slot's lock, beside 1.0
//! in [`crate::host::retire_resource`]). Two costs went with it that the
//! answer does not need:
//! - its callers cloned the resource first (a reference count every thread
//!   bumps on the same few buffers: the list's scratch, the graphics heap's
//!   copy), and the clone was dropped again when the slot already held it;
//! - what the slot let go was retired under the one lock of all retirements.
//!
//! With the switch, the slot is compared with a borrowed resource and only a
//! change clones it ([`super::HostHeap::keep_ref`]), and what is let go waits
//! in a batch of the thread's own, numbered as [`crate::host::retire_resource`]
//! numbers it, until [`MOST`] are there or the oldest is [`OLDEST_MS`] old;
//! then the batch is retired under one lock. A resource is dropped no sooner
//! than before (its number is taken when it is let go; a batch only comes
//! later). A thread keeps at most `MOST - 1` resources alive past that until it
//! next lets one go (a list thread: within its next list).

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// Resources a batch holds before it is retired.
const MOST: usize = 32;
/// The age (ms, `crate::host::coarse_ms`) of a batch's oldest at which it is
/// retired with the next one let go.
const OLDEST_MS: u64 = 50;

struct Batch {
    held: Vec<(u64, ID3D12Resource)>,
    since: u64,
}

impl Drop for Batch {
    fn drop(&mut self) {
        if !self.held.is_empty() {
            crate::host::retire_resources(&mut self.held);
        }
    }
}

thread_local! {
    static BATCH: std::cell::RefCell<Batch> = const { std::cell::RefCell::new(Batch { held: Vec::new(), since: 0 }) };
}

/// `old`, which a slot showed, is let go: retired with this thread's batch.
pub(super) fn retire(old: ID3D12Resource) {
    let Some(at) = crate::host::retire_stamp() else {
        drop(old);
        return;
    };
    let now = crate::host::coarse_ms();
    let mut old = Some(old);
    let _ = BATCH.try_with(|b| {
        let mut b = b.borrow_mut();
        if b.held.is_empty() {
            b.since = now;
        }
        b.held.extend(old.take().map(|o| (at, o)));
        if b.held.len() >= MOST || now.saturating_sub(b.since) >= OLDEST_MS {
            crate::host::retire_resources(&mut b.held);
            crate::listcpu::count(crate::listcpu::c::RETIRE_BATCHES);
        }
    });
    // (A thread that is ending has no batch: retired alone, at its number.)
    if let Some(old) = old {
        crate::host::retire_resources(&mut vec![(at, old)]);
    }
}

/// What this thread's batch holds is retired now (the switch went off).
pub(super) fn flush() {
    let _ = BATCH.try_with(|b| {
        let mut b = b.borrow_mut();
        if !b.held.is_empty() {
            crate::host::retire_resources(&mut b.held);
        }
    });
}

/// Whether this thread's batch holds anything.
#[inline]
pub(super) fn holding() -> bool {
    BATCH.try_with(|b| !b.borrow().held.is_empty()).unwrap_or(false)
}
