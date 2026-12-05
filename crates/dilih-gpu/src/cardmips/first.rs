//! `DILIH_CARD_MIPS=2`: a level set's first pass never lands in title memory.
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/mips.rs:1-140 (a read of a change gets a buffer of
//! the layer's; its levels are detiled from it, uploaded, and the buffer is freed), :615 (`hand_out`), :705
//! (`wants_reads`), :929-979 (`destination`, `landed`), and apps/larp/src/mips.rs:1-60, GPL-3.0-or-later;
//! rewritten for this layer.
//!
//! **Into a buffer.** The first read of a new unit (one F25 level allocation, all GPU-only by the title's
//! table, shown at one address, nothing over it with a host copy yet, nothing kept to serve it) gives the
//! unit a buffer of ours of its size, and that read and every later one of the unit write their bytes there
//! ([`Route::Into`]) instead of into the title's pages. The front end still tells the write as one to the
//! unit's address, so a host copy over it is brought up to date as after any storage write.
//!
//! **Read from it.** Every read our layer makes of title memory goes through one function
//! (`crate::host`'s `read`: the copies at submission, the detiling of texture uploads, levels on demand,
//! the partial delta, the digests, the safety net, the filled-level watch, all of them). Bytes of a unit
//! with a buffer are taken from the buffer there ([`read_through`]); the rest of a read as before. So no
//! reader of title memory needs to know of it: the upload path is routed, not copied.
//!
//! **Taken.** When a read of the whole unit (from its start, every read's bytes) was made from the buffer
//! with no write running or come since (that is a texture's upload being detiled), the placed texture at
//! the unit's start is marked written by the host ([`crate::texture::host_written`]: no upload from title
//! memory is recorded for it again, no sweep lets its copy go) and the unit's copy is the master of its
//! bytes. A second later (every list that recorded an upload before has been submitted, and read the
//! buffer), the buffer is freed and the unit's 4 KiB pages are given back to Windows (stale bytes of a
//! page the pool used before). From then on the unit is a served one's twin: kept on the card at its free
//! (`=2` serves repeats as `=1` does).
//!
//! **Spilled.** A buffer no whole read came for in 30 s, or one under a texture the title's CPU reads,
//! is written into title memory (as the storage write would have been) and freed: the unit is an ordinary
//! one from then on. A taken unit the CPU reads, or another texture over it, gets its reads made again
//! into title memory (`super::materialize`).
//!
//! **Bounds.** At most `DILIH_CARD_MIPS_BUFFER_MB` (1024) of buffers at once; a unit past it reads into
//! title memory as before. The CPU readers of loaded textures (the eight sampler fills, the wind's, the
//! colour ramp, the rows reader) read loaded textures, which stay in title memory here: they see what they
//! always saw.

use std::cell::UnsafeCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, RwLock};

use super::{Core, Make, ON, Verdict, n};

/// The first pass's mode (`DILIH_CARD_MIPS=2`).
pub const FIRST: u8 = 3;

/// A unit's bytes while they are not in title memory.
pub struct Buffer {
    bytes: UnsafeCell<Box<[u8]>>,
    /// Writes into it running.
    inflight: AtomicU32,
    /// Writes landed (bumped after each).
    landings: AtomicU64,
    /// One more than `landings` when a whole read was made from it with no write running (0: none).
    copied: AtomicU64,
    /// The end of the bytes its reads wrote (from the unit's start).
    extent: AtomicUsize,
}

// SAFETY: its bytes are written by storage workers into ranges of their own and read by copies; a read of
// bytes being written is the race title memory had (the title reads a level only once its reads are done).
unsafe impl Sync for Buffer {}
// SAFETY: as above.
unsafe impl Send for Buffer {}

impl Buffer {
    fn new(len: usize) -> Arc<Buffer> {
        Arc::new(Buffer {
            bytes: UnsafeCell::new(vec![0u8; len].into_boxed_slice()),
            inflight: AtomicU32::new(0),
            landings: AtomicU64::new(0),
            copied: AtomicU64::new(0),
            extent: AtomicUsize::new(0),
        })
    }

    /// Where its bytes start.
    pub fn ptr(&self) -> *mut u8 {
        // SAFETY: the box is never replaced; the pointer is used for the ranges said above.
        unsafe { (*self.bytes.get()).as_mut_ptr() }
    }

    pub fn len(&self) -> usize {
        // SAFETY: the length of a box never replaced.
        unsafe { (&(*self.bytes.get())).len() }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A write into it is done.
    pub fn landed(&self) {
        self.landings.fetch_add(1, Relaxed);
        self.inflight.fetch_sub(1, Relaxed);
    }

    /// Whether the last whole read was made after the last write landed, none running.
    fn copied_since_written(&self) -> bool {
        self.inflight.load(Relaxed) == 0 && self.copied.load(Relaxed) == self.landings.load(Relaxed) + 1
    }
}

/// A unit's first-pass state.
#[derive(Default)]
pub(crate) struct State {
    pub(super) buffer: Option<Arc<Buffer>>,
    /// 0: not taken; 1: its texture marked (`taken_at`); 2: its buffer freed.
    pub(super) taken: u8,
    since: u64,
    taken_at: u64,
}

/// Where a storage read goes.
pub enum Route {
    /// As always.
    Run,
    /// Not made: served from a kept copy.
    Skip,
    /// Into `buffer` at `offset`; say [`Buffer::landed`] when written.
    Into { buffer: Arc<Buffer>, offset: usize },
}

impl Route {
    pub fn is_run(&self) -> bool {
        matches!(self, Route::Run)
    }
}

/// What the thread does about a unit.
pub(crate) enum Act {
    /// Mark the texture at `at` written by the host, then [`Core::marked`].
    Mark { at: usize, h: u64 },
    /// Give back the pages of `[at, at + len)`: the buffer was freed.
    GiveBack { at: usize, len: usize },
    /// Write `buffer` into title memory at `at` (`len` bytes), then [`Core::spilled`].
    Spill { at: usize, len: usize, buffer: Arc<Buffer>, h: u64 },
}

/// Buffers alive by unit start (the readers' look-up, apart from the core's lock): bytes, the buffer.
static BUFFERS: RwLock<BTreeMap<usize, (usize, Arc<Buffer>)>> = RwLock::new(BTreeMap::new());
static ANY: AtomicUsize = AtomicUsize::new(0);
/// Bytes of buffers alive.
static HELD: AtomicU64 = AtomicU64::new(0);

fn listed(at: usize, b: Option<&Arc<Buffer>>) {
    let mut m = BUFFERS.write().unwrap_or_else(|e| e.into_inner());
    match b {
        Some(b) => {
            m.insert(at, (b.len(), b.clone()));
        }
        None => {
            m.remove(&at);
        }
    }
    ANY.store(m.len(), Relaxed);
    HELD.store(m.values().map(|(n, _)| *n as u64).sum(), Relaxed);
}

/// The most bytes of buffers at once (`DILIH_CARD_MIPS_BUFFER_MB`, 1024).
pub(crate) fn buffer_cap() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| std::env::var("DILIH_CARD_MIPS_BUFFER_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024) << 20)
}

/// A buffer no whole read came for is spilled after this long (ms).
const SPILL_MS: u64 = 30_000;
/// A taken unit's buffer is freed this long after its texture was marked (ms).
const FREE_MS: u64 = 1_000;

/// What the caller knows of a read for [`Core::route`].
pub(crate) struct Ask {
    pub(crate) mode: u8,
    /// Its unit is all GPU-only and nothing over it has a host copy (asked for a first read).
    pub(crate) may_serve: bool,
    /// One title address shows its destination.
    pub(crate) one_view: bool,
    /// Bytes of buffers allowed.
    pub(crate) cap: u64,
    /// ms.
    pub(crate) now: u64,
}

impl<T: Clone> Core<T> {
    /// [`Core::read`], and with `=2` a first-pass unit's reads into its buffer.
    pub(crate) fn route(
        &mut self,
        shown: &[(usize, usize)],
        key: u64,
        bytes: u64,
        ask: &Ask,
        saved: impl FnOnce() -> Box<dyn std::any::Any + Send>,
    ) -> (Route, Vec<Box<dyn std::any::Any + Send>>) {
        let target = shown.iter().find_map(|&(at, len)| self.unit_of(at, len).map(|h| (h, at)));
        let first = target.and_then(|(h, _)| self.handles.get_mut(h)).is_some_and(|u| u.reads.is_empty());
        let mut kept = Some(saved);
        let Verdict { skip, materialize } =
            self.read(shown, key, bytes, ask.mode, ask.may_serve, || (kept.take().expect("once"))());
        if skip {
            return (Route::Skip, materialize);
        }
        let (Some((h, at)), FIRST) = (target, ask.mode) else { return (Route::Run, materialize) };
        let held = HELD.load(Relaxed);
        let Some(u) = self.handles.get_mut(h) else { return (Route::Run, materialize) };
        if u.first.taken > 0 {
            self.counts[n::LATE] += 1;
            return (Route::Run, materialize);
        }
        let rel = at - u.at;
        if u.first.buffer.is_none() {
            let len = u.len.div_ceil(64 << 10) * (64 << 10);
            if !first || !ask.may_serve || !ask.one_view || u.cpu_read || u.broken || u.served.is_some() {
                return (Route::Run, materialize);
            }
            if held + len as u64 > ask.cap {
                self.counts[n::BUFFER_FULL] += 1;
                return (Route::Run, materialize);
            }
            let b = Buffer::new(len);
            listed(u.at, Some(&b));
            u.first.buffer = Some(b);
            u.first.since = ask.now;
            self.counts[n::BUFFERED] += 1;
        }
        let Some(b) = u.first.buffer.clone() else { return (Route::Run, materialize) };
        if rel + bytes as usize > b.len() {
            return (Route::Run, materialize);
        }
        b.inflight.fetch_add(1, Relaxed);
        b.extent.fetch_max(rel + bytes as usize, Relaxed);
        if let Some(saved) = kept.take() {
            u.skipped.push(saved());
        }
        self.counts[n::INTO] += 1;
        self.counts[n::INTO_BYTES] += bytes;
        (Route::Into { buffer: b, offset: rel }, materialize)
    }

    /// What the thread is to do now (`now` in ms).
    pub(crate) fn tick(&mut self, now: u64) -> Vec<Act> {
        let mut acts = Vec::new();
        for (&at, &h) in &self.units {
            let Some((index, generation)) = super::parts(h) else { continue };
            let Some(u) = self.handles.slots.get_mut(index as usize).filter(|s| s.generation == generation).and_then(|s| s.record.as_mut())
            else {
                continue;
            };
            let Some(b) = &u.first.buffer else { continue };
            match u.first.taken {
                0 if b.copied_since_written() => acts.push(Act::Mark { at, h }),
                0 if b.inflight.load(Relaxed) == 0 && now.saturating_sub(u.first.since) >= SPILL_MS => {
                    acts.push(Act::Spill { at, len: b.extent.load(Relaxed), buffer: b.clone(), h })
                }
                1 if now.saturating_sub(u.first.taken_at) >= FREE_MS => {
                    let len = u.len;
                    u.first.buffer = None;
                    u.first.taken = 2;
                    listed(at, None);
                    acts.push(Act::GiveBack { at, len });
                }
                _ => {}
            }
        }
        acts
    }

    /// The texture at the start of the unit `h` was marked written by the host (`ok`), or none was found.
    pub(crate) fn marked(&mut self, h: u64, ok: bool, now: u64) {
        if !ok {
            return;
        }
        if let Some(u) = self.handles.get_mut(h)
            && u.first.taken == 0
            && u.first.buffer.is_some()
        {
            u.first.taken = 1;
            u.first.taken_at = now;
            u.adopted = true;
            self.counts[n::TAKEN] += 1;
        }
    }

    /// The unit `h`'s buffer was written into title memory: an ordinary unit from now on.
    pub(crate) fn spilled(&mut self, h: u64) {
        if let Some(u) = self.handles.get_mut(h)
            && let Some(b) = u.first.buffer.take()
        {
            listed(u.at, None);
            self.counts[n::SPILLED] += 1;
            self.counts[n::SPILLED_BYTES] += b.extent.load(Relaxed) as u64;
            // Taken (its texture marked) and spilled for the CPU: title memory is the truth again.
            if u.first.taken > 0 {
                u.broken = true;
            }
            u.first.taken = 0;
        }
    }

    /// The title's CPU reads texels at `at`: a buffer under it goes into title memory first.
    pub(crate) fn cpu_spill(&mut self, at: usize) -> Option<Act> {
        let h = self.unit_of(at, 1)?;
        let u = self.handles.get_mut(h)?;
        let b = u.first.buffer.clone()?;
        u.cpu_read = true;
        Some(Act::Spill { at: u.at, len: b.extent.load(Relaxed), buffer: b, h })
    }

    /// A taken unit (its buffer freed) under a texture made now that is not the one at its start: its
    /// reads are made into title memory.
    pub(super) fn taken_other(&mut self, h: u64) -> Option<Make<T>> {
        let u = self.handles.get_mut(h)?;
        if u.first.taken < 2 || u.broken || u.served.is_some() {
            return None;
        }
        self.counts[n::OTHER_TEXTURE] += 1;
        Some(Make::Materialize(Self::unserve(&mut self.store, u, &mut self.counts)))
    }

    /// The unit's buffer goes with it.
    pub(super) fn forget_buffer(&mut self, u: &mut super::Unit<T>) {
        if u.first.buffer.take().is_some() {
            listed(u.at, None);
        }
    }
}

/// A read of title memory `[src, src + len)` into `dst`: bytes of units with a buffer from there, the rest
/// by `title` (as before). True if all was read.
pub(crate) fn read_through(src: usize, dst: *mut u8, len: usize, title: impl FnOnce() -> bool) -> bool {
    if ANY.load(Relaxed) == 0 || len == 0 {
        return title();
    }
    let found = {
        let m = BUFFERS.read().unwrap_or_else(|e| e.into_inner());
        m.range(..=src).next_back().filter(|&(&at, &(n, _))| src < at + n).map(|(&at, (_, b))| (at, b.clone()))
    };
    let Some((at, b)) = found else { return title() };
    let off = src - at;
    let n = len.min(b.len() - off);
    let landings = b.landings.load(Relaxed);
    let ok = if n == len { true } else { title() };
    // SAFETY: `n` bytes of the buffer from `off` (inside it) into the caller's `len` bytes.
    unsafe { std::ptr::copy_nonoverlapping(b.ptr().add(off), dst, n) };
    whole(&b, off, n, landings);
    ok
}

/// A read of `[src, src + len)` is made as one (a copy our layer may cut into pieces read side by side):
/// if it is a whole read of a buffer, say so.
pub(crate) fn whole_read(src: usize, len: usize) {
    if ANY.load(Relaxed) == 0 {
        return;
    }
    let found = BUFFERS.read().unwrap_or_else(|e| e.into_inner()).get(&src).map(|(_, b)| b.clone());
    if let Some(b) = found {
        let landings = b.landings.load(Relaxed);
        whole(&b, 0, len.min(b.len()), landings);
    }
}

/// A read of `n` bytes from `off` of `b`, begun with `landings` landed: a whole one (every written byte
/// from the start, no write running) is noted by the landings it saw.
fn whole(b: &Buffer, off: usize, n: usize, landings: u64) {
    let extent = b.extent.load(Relaxed);
    if off == 0 && extent > 0 && n >= extent && b.inflight.load(Relaxed) == 0 {
        b.copied.store(landings + 1, Relaxed);
    }
}

/// Bytes of buffers alive.
pub(crate) fn held() -> u64 {
    HELD.load(Relaxed)
}

/// Whether `[at, at + len)` lies in a unit's buffer now.
pub fn buffered(at: usize) -> bool {
    ANY.load(Relaxed) != 0 && BUFFERS.read().unwrap_or_else(|e| e.into_inner()).range(..=at).next_back().is_some_and(|(&s, &(n, _))| at < s + n)
}

/// `ON` or more: serving from the store.
pub(crate) fn serves(mode: u8) -> bool {
    mode >= ON
}

/// Spins until no write runs into `b` (at most 100 ms).
pub(crate) fn settle(b: &Buffer) {
    let t = std::time::Instant::now();
    while b.inflight.load(Relaxed) != 0 && t.elapsed() < std::time::Duration::from_millis(100) {
        std::thread::yield_now();
    }
}

#[cfg(test)]
mod tests;
