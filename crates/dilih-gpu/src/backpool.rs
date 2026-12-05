//! Read-back buffers of the title's texture to buffer copies used again
//! (`DILIH_READ_BACK_POOL`, on unless `0`).
//!
//! Each such copy (`crate::list` `read_back`: the exposure metering's two
//! small float targets every frame, among others) made a committed buffer in
//! the read-back heap while the list was recorded, and dropped it when the
//! list was reset: a heap and a resource made and freed on a recording
//! thread for a few hundred bytes. Now a buffer whose texels have landed in
//! title memory (`crate::host` `read_backs`: the list that wrote it has run)
//! goes back to a pool when the list lets it go, and a later read back takes
//! the smallest idle one that holds it (at most twice its size) instead of
//! making one. A buffer that never landed (a list reset without running, a
//! submission given up) is let go as before. At most [`IDLE_BYTES`] wait.
//!
//! The buffers stay in the copy destination state, as made; the copy into
//! one writes its footprint from offset 0, so a larger one serves as well.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_READ_BACK_POOL"))
}

/// The most bytes idle buffers are charged.
const IDLE_BYTES: u64 = 8 << 20;

/// What a buffer is charged: its size in 64 KiB units (a committed buffer
/// takes at least that).
fn charge(size: u64) -> u64 {
    size.max(1).div_ceil(64 << 10) * (64 << 10)
}

/// Idle buffers by size, and the bytes they are charged.
struct Idle<B> {
    buffers: Vec<(u64, B)>,
    charged: u64,
}

impl<B> Idle<B> {
    const fn new() -> Self {
        Self { buffers: Vec::new(), charged: 0 }
    }

    /// The smallest idle buffer of `size` bytes or more, but not more than
    /// twice that, and its size.
    fn take(&mut self, size: u64) -> Option<(u64, B)> {
        let at = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, (s, _))| *s >= size && *s <= size.saturating_mul(2).max(64 << 10))
            .min_by_key(|(_, (s, _))| *s)
            .map(|(i, _)| i)?;
        let (s, buffer) = self.buffers.swap_remove(at);
        self.charged -= charge(s);
        Some((s, buffer))
    }

    /// Takes `buffer` in, unless that would charge more than `most`.
    fn give(&mut self, size: u64, buffer: B, most: u64) -> bool {
        if self.charged + charge(size) > most {
            return false;
        }
        self.charged += charge(size);
        self.buffers.push((size, buffer));
        true
    }
}

static IDLE: Mutex<Idle<ID3D12Resource>> = Mutex::new(Idle::new());

/// Since the start: taken from the pool, made new, given back, let go (the
/// pool full, or never landed).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A read-back buffer a list holds until it is reset.
pub(crate) struct Back {
    buffer: ID3D12Resource,
    size: u64,
    landed: AtomicBool,
}

impl Back {
    /// Its texels went to title memory: the list that wrote it has run.
    pub(crate) fn landed(&self) {
        self.landed.store(true, Relaxed);
    }
}

impl std::ops::Deref for Back {
    type Target = ID3D12Resource;

    fn deref(&self) -> &ID3D12Resource {
        &self.buffer
    }
}

impl Drop for Back {
    fn drop(&mut self) {
        if !on() || !self.landed.load(Relaxed) {
            COUNTS[3].fetch_add(1, Relaxed);
            return;
        }
        let given = IDLE.lock().unwrap_or_else(|e| e.into_inner()).give(self.size, self.buffer.clone(), IDLE_BYTES);
        COUNTS[if given { 2 } else { 3 }].fetch_add(1, Relaxed);
    }
}

/// A read-back buffer of at least `size` bytes, in the copy destination state.
pub(crate) fn take(host: &crate::host::Host, size: u64) -> Option<Back> {
    let size = size.max(1);
    if on() {
        let found = IDLE.lock().unwrap_or_else(|e| e.into_inner()).take(size);
        if let Some((size, buffer)) = found {
            COUNTS[0].fetch_add(1, Relaxed);
            return Some(Back { buffer, size, landed: AtomicBool::new(false) });
        }
    }
    // (`DILIH_PLACED_BUFFERS`) The copy writes what is read; pooled ones are reused anyway.
    let buffer = crate::placed::read_back(host, size)?;
    let made = COUNTS[1].fetch_add(1, Relaxed) + 1;
    if on() && made.is_power_of_two() {
        let [taken, _, given, let_go] = COUNTS.each_ref().map(|c| c.load(Relaxed));
        tracing::info!(
            "read-back buffers of the title's texture copies since the start (DILIH_READ_BACK_POOL=1): {taken} taken \
             from the pool, {made} made, {given} given back, {let_go} let go"
        );
    }
    Some(Back { buffer, size, landed: AtomicBool::new(false) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_buffer_that_holds_it_is_taken() {
        let mut idle = Idle::<char>::new();
        assert!(idle.give(300_000, 'a', 8 << 20));
        assert!(idle.give(200_000, 'b', 8 << 20));
        assert!(idle.give(1 << 20, 'c', 8 << 20));
        assert_eq!(idle.take(150_000), Some((200_000, 'b')));
        // 300,000 is more than twice 100,000.
        assert_eq!(idle.take(100_000), None);
        assert_eq!(idle.take(250_000), Some((300_000, 'a')));
        assert_eq!(idle.take(600_000), Some((1 << 20, 'c')));
        assert_eq!(idle.charged, 0);
        assert_eq!(idle.take(1), None);
    }

    #[test]
    fn small_buffers_serve_any_size_within_their_64_kib() {
        let mut idle = Idle::<u8>::new();
        assert!(idle.give(48, 1, 8 << 20));
        assert_eq!(idle.take(16), Some((48, 1)));
        assert!(idle.give(20, 2, 8 << 20));
        assert_eq!(idle.take(48), None);
    }

    #[test]
    fn the_pool_keeps_no_more_than_its_bytes() {
        let mut idle = Idle::<u8>::new();
        assert!(idle.give(64 << 10, 1, 128 << 10));
        assert!(idle.give(1, 2, 128 << 10));
        assert!(!idle.give(1, 3, 128 << 10));
        assert_eq!(idle.charged, 128 << 10);
        assert_eq!(idle.take(64 << 10), Some((64 << 10, 1)));
        assert!(idle.give(1, 3, 128 << 10));
    }
}
