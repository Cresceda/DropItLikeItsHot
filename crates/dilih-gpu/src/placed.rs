//! (`DILIH_PLACED_BUFFERS=1`, live; off unless `1`) Buffers of ours cut from heaps that stay,
//! for the hot paths that make one on a miss. Ported from larp (a VIctory fork),
//! `crates/larp-gpu/src/heaps.rs` (its users `host.rs:11580`, `:11641`, `:12785`, `:10496`,
//! `rt.rs:564`), GPL-3.0-or-later.
//!
//! A committed buffer is a heap of its own: made with `not_resident`, then
//! `crate::host::resident` (a synchronous `MakeResident`) and for most kinds
//! `crate::host::mapped` (a copy-queue round trip under the global aside lock). A placed buffer
//! is a piece of a heap made (and made resident and mapped) once: making one maps nothing.
//!
//! Heaps of 128 MiB per kind ([`Kind`]); a piece is whole 64 KiB steps (D3D12's placement
//! alignment); a buffer over 32 MiB stays committed. A piece goes back when the D3D12 object
//! itself goes: a private-data COM object of the buffer's that the runtime releases then (as
//! `crate::hwrt::blasheap` does). So a piece is never taken again while the card may use the
//! buffer: every holder a committed buffer had holds it just as long. A piece taken from the
//! fullest heap with room; a heap left empty is released unless it is its kind's only empty one.
//! Card heaps are `D3D12_HEAP_TYPE_DEFAULT` (the others the kind their committed buffers are),
//! and none is made while the card's use plus a heap would pass its budget: committed instead.
//! (`DILIH_HW_RT_BLAS_HEAPS`' 64 MB heaps, never released, held 1.66 GB for 565 MB of BLASes in
//! AO296, the card went to 103 % of its budget and its time rose 8.4 ms; BLASes are not routed
//! here.)
//!
//! **Not zeroed.** A committed buffer starts zeroed, a placed one holds what the buffer before
//! it held. So only callers that write every byte they later read take these (each call site
//! says why); host copies of title memory stay committed (larp's rule too, its heaps.rs:22-26).
//!
//! **The lock.** `POOLS` guards the tables only: a heap is made with no lock held, then
//! installed; a released heap is dropped after the lock is let go.
//!
//! A line every 5 s with the frame lines: pieces taken, given back, committed instead.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_PLACED_BUFFERS", crate::live::one);

/// One heap's size.
const HEAP: u64 = 128 << 20;
/// The largest buffer placed.
const MOST: u64 = 32 << 20;
/// A piece's step: D3D12's placement alignment for buffers.
const STEP: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;

/// Whether `DILIH_PLACED_BUFFERS=1`.
pub(crate) fn on() -> bool {
    SWITCH.on()
}

/// Where a buffer's memory is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps write-back and shaders read and write (`Host::shared_buffer`'s).
    Shared = 3,
}

/// The bytes a piece for a buffer of `size` takes; `None` past [`MOST`].
fn piece_len(size: u64) -> Option<u64> {
    let len = size.max(1).next_multiple_of(STEP);
    (len <= MOST).then_some(len)
}

/// A heap's free pieces: offset to length, none touching another.
#[derive(Debug)]
struct Free {
    map: BTreeMap<u64, u64>,
    bytes: u64,
}

impl Free {
    fn new() -> Self {
        Free { map: BTreeMap::from([(0, HEAP)]), bytes: HEAP }
    }

    fn empty(&self) -> bool {
        self.bytes == HEAP
    }

    /// The first free piece of `len` bytes, cut off; its offset.
    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &n) = self.map.iter().find(|&(_, &n)| n >= len)?;
        self.map.remove(&at);
        if n > len {
            self.map.insert(at + len, n - len);
        }
        self.bytes -= len;
        Some(at)
    }

    /// `[at, at + len)` free again, joined with the free pieces beside it.
    fn give(&mut self, mut at: u64, mut len: u64) {
        self.bytes += len;
        if let Some((&before, &n)) = self.map.range(..at).next_back()
            && before + n == at
        {
            self.map.remove(&before);
            at = before;
            len += n;
        }
        if let Some(n) = self.map.remove(&(at + len)) {
            len += n;
        }
        self.map.insert(at, len);
    }
}

/// One kind's heaps, by number (`None`: released, its number free for the next one made).
struct Pool<H> {
    heaps: Vec<Option<(H, Free)>>,
    /// Said once: no heap of this kind could be made; committed from then on.
    refused: bool,
}

impl<H: Clone> Pool<H> {
    const fn new() -> Self {
        Pool { heaps: Vec::new(), refused: false }
    }

    /// A piece of `len` from the fullest heap that has one: the heap, its number, the offset.
    fn take(&mut self, len: u64) -> Option<(H, usize, u64)> {
        let i = (self.heaps.iter().enumerate())
            .filter_map(|(i, h)| h.as_ref().filter(|(_, f)| f.map.values().any(|&n| n >= len)).map(|(_, f)| (f.bytes, i)))
            .min()?
            .1;
        let (heap, free) = self.heaps[i].as_mut()?;
        Some((heap.clone(), i, free.take(len)?))
    }

    /// A heap made for a piece of `len`: installed with that piece taken at 0; its number.
    fn install(&mut self, heap: H, len: u64) -> usize {
        let mut free = Free::new();
        free.take(len);
        match self.heaps.iter().position(Option::is_none) {
            Some(i) => {
                self.heaps[i] = Some((heap, free));
                i
            }
            None => {
                self.heaps.push(Some((heap, free)));
                self.heaps.len() - 1
            }
        }
    }

    /// A piece back; the heap, out of the table, when that left it empty and another is empty.
    fn give(&mut self, number: usize, at: u64, len: u64) -> Option<H> {
        let (_, free) = self.heaps.get_mut(number)?.as_mut()?;
        free.give(at, len);
        if !free.empty() {
            return None;
        }
        let other_empty = (self.heaps.iter().enumerate()).any(|(i, h)| i != number && h.as_ref().is_some_and(|(_, f)| f.empty()));
        if other_empty { self.heaps[number].take().map(|(h, _)| h) } else { None }
    }

    fn held(&self) -> u64 {
        self.heaps.iter().flatten().count() as u64
    }
}

struct Heaps([Pool<ID3D12Heap>; 4]);
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Heaps {}

static POOLS: Mutex<Heaps> = Mutex::new(Heaps([Pool::new(), Pool::new(), Pool::new(), Pool::new()]));

/// Since the start: 0 pieces taken, 1 given back, 2 committed instead (switch on: too large,
/// no heap or no room on the card for one, placement refused), 3 pieces lost (a buffer that took no private data), 4 heaps
/// made, 5 heaps released.
static COUNT: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn pools() -> std::sync::MutexGuard<'static, Heaps> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A piece of `len` bytes of a heap of `kind`; a heap is made (no lock held) when none has room.
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    {
        let mut pools = pools();
        let pool = &mut pools.0[kind as usize];
        if let Some(found) = pool.take(len) {
            return Some(found);
        }
        if pool.refused {
            return None;
        }
    }
    if kind == Kind::Card && !card_room() {
        return None;
    }
    let properties = match kind {
        Kind::Card => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
        Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
        Kind::Shared => D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
    };
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP,
        Properties: properties,
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
    };
    let mut made: Option<ID3D12Heap> = None;
    // SAFETY: plain heap creation.
    let result = unsafe { device.CreateHeap(&desc, &mut made) };
    // Resident and mapped once, for every buffer placed in it.
    let made = result.ok().and(made).filter(|h| crate::host::resident(device, h).and_then(|()| crate::host::mapped(device)).is_ok());
    let Some(heap) = made else {
        let mut pools = pools();
        let pool = &mut pools.0[kind as usize];
        if !pool.refused {
            pool.refused = true;
            tracing::warn!(?kind, "DILIH_PLACED_BUFFERS: no heap could be made; buffers of this kind are committed from now on");
        }
        return None;
    };
    if kind == Kind::Card {
        crate::lowvram::raise(device, &heap);
    }
    COUNT[4].fetch_add(1, Relaxed);
    let number = pools().0[kind as usize].install(heap.clone(), len);
    Some((heap, number, 0))
}

/// Whether the card's use plus one more heap stays within its budget (unknown: yes).
fn card_room() -> bool {
    let Some([budget, used, ..]) = crate::host::host().and_then(|h| h.video_memory()) else { return true };
    used + HEAP <= budget
}

fn give(kind: usize, number: usize, at: u64, len: u64) {
    let released = pools().0[kind].give(number, at, len);
    // Dropped with the lock let go: the heap's release.
    if released.is_some() {
        COUNT[5].fetch_add(1, Relaxed);
    }
}

/// The piece a placed buffer lies in, as a plain COM object (`IUnknown` only) in the buffer's
/// private data: given back when the runtime releases it, as it destroys the buffer.
#[repr(C)]
struct Piece {
    vtable: *const IUnknown_Vtbl,
    refs: AtomicU32,
    kind: usize,
    number: usize,
    at: u64,
    len: u64,
}

static VTABLE: IUnknown_Vtbl = IUnknown_Vtbl { QueryInterface: query, AddRef: add_ref, Release: release };

/// The private-data key of a [`Piece`].
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return HRESULT(0x8000_4003_u32 as i32); // E_POINTER
    }
    // SAFETY: the runtime passes a valid IID and out pointer; `this` is a live `Piece`.
    unsafe {
        if !iid.is_null() && *iid == IUnknown::IID {
            add_ref(this);
            *out = this;
            HRESULT(0)
        } else {
            *out = std::ptr::null_mut();
            HRESULT(0x8000_4002_u32 as i32) // E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: a live `Piece`.
    unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Relaxed) + 1
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: a live `Piece`.
    let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference: made by `Box::into_raw` in `place_now`.
        let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
        give(piece.kind, piece.number, piece.at, piece.len);
        COUNT[1].fetch_add(1, Relaxed);
    }
    left
}

/// A buffer of `size` bytes of `kind` placed in a heap of ours, starting in `state` with
/// `flags`; `None` when too large, no heap or the placement refused. Not zeroed.
fn place_now(device: &ID3D12Device, kind: Kind, size: u64, state: D3D12_RESOURCE_STATES, flags: D3D12_RESOURCE_FLAGS) -> Option<ID3D12Resource> {
    let len = piece_len(size)?;
    let (heap, number, at) = take(device, kind, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a piece of a heap of ours, 64 KiB aligned, that no live buffer lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = ?placed.err(), size, ?kind, "DILIH_PLACED_BUFFERS: a buffer could not be placed: committed instead (said once)"));
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece { vtable: &VTABLE, refs: AtomicU32::new(1), kind: kind as usize, number, at, len }));
    // SAFETY: a COM object of ours with one reference, which the `IUnknown` takes.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the runtime holds its own reference until the
    // buffer goes.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // Kept out of the heap for good rather than given back while this buffer lives.
        std::mem::forget(unknown);
        COUNT[3].fetch_add(1, Relaxed);
    }
    COUNT[0].fetch_add(1, Relaxed);
    Some(buffer)
}

/// [`place_now`] with the switch on, else `None`; a placement that fails with the switch on is
/// counted (the caller commits one).
pub(crate) fn place(device: &ID3D12Device, kind: Kind, size: u64, state: D3D12_RESOURCE_STATES, flags: D3D12_RESOURCE_FLAGS) -> Option<ID3D12Resource> {
    if !on() {
        return None;
    }
    let made = place_now(device, kind, size, state, flags);
    if made.is_none() {
        COUNT[2].fetch_add(1, Relaxed);
    }
    made
}

/// [`place`] (`Upload` or `Shared`), mapped whole.
fn place_mapped(device: &ID3D12Device, kind: Kind, size: u64, state: D3D12_RESOURCE_STATES, flags: D3D12_RESOURCE_FLAGS) -> Option<(ID3D12Resource, *mut u8)> {
    let buffer = place(device, kind, size, state, flags)?;
    let mut data = std::ptr::null_mut();
    // SAFETY: a live buffer in memory the CPU maps.
    if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_err() || data.is_null() {
        COUNT[2].fetch_add(1, Relaxed);
        return None;
    }
    crate::holders::mapped(&buffer, data.cast(), size, "a placed buffer");
    Some((buffer, data.cast()))
}

/// [`crate::host::Host::upload_buffer`], placed with the switch on. Only for a taker that
/// writes every byte the card later reads.
pub(crate) fn upload(host: &crate::host::Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    place_mapped(&host.device, Kind::Upload, size, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE)
        .or_else(|| host.upload_buffer(size))
}

/// [`crate::host::Host::shared_buffer`], placed with the switch on. Only for a taker that
/// writes every byte it later reads.
pub(crate) fn shared(host: &crate::host::Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    place_mapped(&host.device, Kind::Shared, size, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        .or_else(|| host.shared_buffer(size))
}

/// [`crate::host::Host::read_back_buffer`], placed with the switch on (in the copy destination
/// state). Only for a taker that reads what a copy wrote.
pub(crate) fn read_back(host: &crate::host::Host, size: u64) -> Option<ID3D12Resource> {
    place(&host.device, Kind::ReadBack, size, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE)
        .or_else(|| host.read_back_buffer(size))
}

/// The line, every 5 s with the frame lines (while on, or once any was taken).
pub(crate) fn line() {
    let c = |i: usize| COUNT[i].load(Relaxed);
    if !on() && c(0) == 0 {
        return;
    }
    let held: Vec<u64> = pools().0.iter().map(Pool::held).collect();
    tracing::info!("{}", text([c(0), c(1), c(2), c(3), c(4), c(5)], &held));
}

fn text([taken, given, fallbacks, lost, made, released]: [u64; 6], held: &[u64]) -> String {
    format!(
        "placed buffers (DILIH_PLACED_BUFFERS, after larp), since the start: {taken} pieces taken, {given} given back, \
         {fallbacks} committed instead, {lost} lost; heaps of {} MB held card/upload/read-back/shared {held:?} \
         ({made} made, {released} released)",
        HEAP >> 20
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_are_taken_given_back_and_joined() {
        let mut f = Free::new();
        assert_eq!(f.take(STEP), Some(0));
        assert_eq!(f.take(3 * STEP), Some(STEP));
        assert_eq!(f.take(STEP), Some(4 * STEP));
        f.give(STEP, 3 * STEP);
        assert_eq!(f.take(2 * STEP), Some(STEP), "first fit: the hole");
        f.give(STEP, 2 * STEP);
        f.give(0, STEP);
        f.give(4 * STEP, STEP);
        assert!(f.empty(), "every piece back");
        assert_eq!(f.map.len(), 1, "joined into one: {:?}", f.map);
        assert_eq!(f.take(HEAP), Some(0));
        assert_eq!(f.take(STEP), None, "full");
    }

    #[test]
    fn limits() {
        assert_eq!(piece_len(0), Some(STEP));
        assert_eq!(piece_len(1), Some(STEP));
        assert_eq!(piece_len(STEP + 1), Some(2 * STEP));
        assert_eq!(piece_len(MOST), Some(MOST));
        assert_eq!(piece_len(MOST + 1), None, "larger ones stay committed");
        let mut pool = Pool::<u32>::new();
        assert_eq!(pool.take(STEP), None, "no heap yet");
        let a = pool.install(7, MOST);
        for _ in 1..HEAP / MOST {
            assert!(pool.take(MOST).is_some());
        }
        assert_eq!(pool.take(STEP), None, "the heap is full");
        assert_eq!(a, 0);
    }

    #[test]
    fn the_fullest_heap_is_taken_from_and_an_empty_one_goes_unless_alone() {
        let mut pool = Pool::<u32>::new();
        let a = pool.install(1, 4 * STEP);
        let b = pool.install(2, STEP);
        assert_eq!(pool.take(STEP), Some((1, a, 4 * STEP)), "a is the fuller");
        assert_eq!(pool.give(a, 0, 4 * STEP), None);
        // b is now the fuller one (1 step taken against 1 in a).
        assert_eq!(pool.give(b, 0, STEP), None, "b empty, but no other empty: kept as the spare");
        assert_eq!(pool.give(a, 4 * STEP, STEP), Some(1), "a empty with b empty too: released");
        assert_eq!(pool.held(), 1);
        assert_eq!(pool.install(3, STEP), a, "a released number is taken again");
        assert_eq!(pool.give(9, 0, STEP), None, "an unknown heap: nothing");
        assert!(text([3, 2, 1, 0, 2, 1], &[1, 0, 0, 0]).contains("3 pieces taken, 2 given back, 1 committed instead"));
    }

    /// On the card: a placed buffer's piece goes back when the last reference to it goes.
    #[test]
    fn a_piece_goes_back_with_its_buffer() {
        let Some(host) = crate::host::host() else { return };
        let Some(res) = place_now(&host.device, Kind::Card, 200 << 10, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        else {
            return;
        };
        let given = COUNT[1].load(Relaxed);
        let again = res.clone();
        drop(res);
        assert_eq!(COUNT[1].load(Relaxed), given, "still held");
        drop(again);
        assert!(COUNT[1].load(Relaxed) > given);
    }
}
