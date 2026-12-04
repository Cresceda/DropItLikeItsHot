//! Host view descriptors a thread made for one list, copied for the next
//! (`DILIH_VIEW_REUSE=1`; `=verify`; live, off unless one of the two).
//!
//! Why: a list makes each view its fresh tables hold once
//! ([`super::ListViews`]), but only for itself: the next list a thread
//! translates makes the same views of the same host buffers and textures
//! again, each a call into the driver. AO187's CPU sample (2026-12-04, 215
//! lists a frame on six `dilih-list` threads) has 11.6 ms a frame of the
//! translating threads' 115.8 in views made for a list
//! (`super::make_twinned` under `HostHeap::make_listed_in`), 4.4 ms of it
//! inside `CreateShaderResourceView` for buffers alone: 19,000 or more a
//! frame at about 220 ns.
//!
//! **What is kept, and where it is asked.** Not the title's view: the driver
//! call. Everything `make_twinned` looks up for a view (the buffer's host
//! copy, a copy of the view's own bytes, the texture's host copy and its
//! base level, the levels filled, the stand-in formats) is looked up as
//! before, every time. Only at the end, where it would call
//! `CreateShaderResourceView` or `CreateUnorderedAccessView` with a host
//! resource and a host description, this module is asked for the descriptor
//! the same thread made before with the same two, and copies it
//! (`CopyDescriptorsSimple`) from a heap of its own that the card does not
//! see. So no lookup of `make_twinned` has to be proven the same over time:
//! none is left out.
//!
//! **The key** is all the driver was given: which call (shader view with a
//! description, shader view without one, unordered access view), the host
//! resource (its address), and every field of the description that its
//! dimension gives a meaning ([`srv_words`], [`uav_words`]). A description
//! of a dimension not listed there has no key and is made as before. The
//! device is the store's: a store made for another device is let go of
//! whole ([`Store::of`]).
//!
//! **When a kept descriptor stops being served** (it is never changed, only
//! not found any more):
//! - *The host resource is released or another takes its place.* The key
//!   also holds the address of the resource's owner (the buffer's
//!   `Arc<Shadow>`, the texture's `Arc<HostTexture>`), and the entry holds a
//!   `Weak` of it. While the entry is there, that `Weak` keeps the owner's
//!   allocation, so no other owner can be at the address: a caller that
//!   holds a live owner at the address holds the same one, whose resource
//!   is a plain field set once (nothing writes `Shadow::buffer` or
//!   `HostTexture::texture` after they are made). A released owner's
//!   entries are simply never asked for again; the `Weak` holds a few
//!   hundred bytes of the processor's memory, none of the card's.
//! - *Aliasing, twins, placed textures, levels filled.* All of these choose
//!   which host resource or description a view gets, before the driver
//!   call: a change gives another key.
//! - *A heap made again.* The descriptors lie in the store's own heap, made
//!   with the store and gone with it. The heaps they are copied to are not
//!   part of what a descriptor is.
//!
//! **Which views.** Buffer shader views, buffer unordered access views and
//! texture shader views, where a list makes them for its own views. Not:
//! constant buffer views (their descriptor is an address and a size, made
//! for every draw at a new address), samplers, ray-tracing structures,
//! unordered access views of textures (few, and their owner is not at hand
//! there), raw twins (made as before, beside a view found here), and
//! everything not made for a list's views (the title's own heap slots).
//!
//! **`=verify`** makes every view as before and uses that. Where the store
//! has the key it copies the kept descriptor to a spare slot and compares
//! the bytes with the one just made: differences are counted and the first
//! ones logged, and must be 0. After a difference `=1` serves nothing for
//! the rest of the run (it goes on as `verify`): a driver whose descriptors
//! are not the same bytes for the same resource and description is one
//! this cannot be used with.
//!
//! **Live.** The switch is read when a thread takes up another recording
//! ([`list_begins`]) and holds for the views it makes for that one. What is
//! in a store stays right whether it is asked or not, so the switch may go
//! on, off and on again at any time; a store is made the first time it is
//! needed and kept.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Read when a thread takes up another recording (see the module's text).
static REUSE: crate::live::Switch = crate::live::Switch::new("DILIH_VIEW_REUSE", mode_of);

const OFF: u8 = 0;
const ON: u8 = 1;
const VERIFY: u8 = 2;

/// `DILIH_VIEW_REUSE`'s value: `1` on, `verify`, anything else off.
fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => u64::from(ON),
        Some("verify") => u64::from(VERIFY),
        _ => u64::from(OFF),
    }
}

/// The mode a recording's views are made in: the switch's, but `verify` in
/// place of on once a kept descriptor differed from one made anew.
fn mode_now(asked: u8, differed: u64) -> u8 {
    if asked == ON && differed > 0 { VERIFY } else { asked }
}

/// Sets of the store (two ways each).
const SETS: usize = 16384;
const WAYS: usize = 2;
/// The descriptors kept; one more slot is `verify`'s spare.
const KEPT: usize = SETS * WAYS;
/// One call in this many is timed.
const TIMED_EVERY: u32 = 32;

/// Which driver call a key is of ([`Key::words`]' first).
const SRV: u32 = 1;
const SRV_WHOLE: u32 = 2;
const UAV: u32 = 3;

/// All the driver is given for a view, and its resource's owner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Key {
    /// `Arc::as_ptr` of the owner of `resource`.
    owner: usize,
    /// The host resource's address.
    resource: usize,
    /// The call and the description ([`srv_words`], [`uav_words`]).
    words: [u32; 12],
}

impl Key {
    fn hash(&self) -> u64 {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = (self.owner as u64).wrapping_mul(K);
        h = (h.rotate_left(26) ^ self.resource as u64).wrapping_mul(K);
        for pair in self.words.chunks_exact(2) {
            h = (h.rotate_left(26) ^ (u64::from(pair[0]) | u64::from(pair[1]) << 32)).wrapping_mul(K);
        }
        h ^ h >> 29
    }
}

/// The words of a shader view's description (none given: the resource's
/// own view); `None` for a dimension whose fields are not listed here.
fn srv_words(desc: Option<&D3D12_SHADER_RESOURCE_VIEW_DESC>) -> Option<[u32; 12]> {
    let mut w = [0u32; 12];
    let Some(d) = desc else {
        w[0] = SRV_WHOLE;
        return Some(w);
    };
    (w[0], w[1], w[2], w[3]) = (SRV, d.Format.0 as u32, d.ViewDimension.0 as u32, d.Shader4ComponentMapping);
    // SAFETY: each arm reads the member its dimension names.
    unsafe {
        match d.ViewDimension {
            D3D12_SRV_DIMENSION_BUFFER => {
                let b = d.Anonymous.Buffer;
                w[4..9].copy_from_slice(&[b.FirstElement as u32, (b.FirstElement >> 32) as u32, b.NumElements, b.StructureByteStride, b.Flags.0 as u32]);
            }
            D3D12_SRV_DIMENSION_TEXTURE2D => {
                let t = d.Anonymous.Texture2D;
                w[4..8].copy_from_slice(&[t.MostDetailedMip, t.MipLevels, t.PlaneSlice, t.ResourceMinLODClamp.to_bits()]);
            }
            D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
                let t = d.Anonymous.Texture2DArray;
                w[4..10].copy_from_slice(&[t.MostDetailedMip, t.MipLevels, t.FirstArraySlice, t.ArraySize, t.PlaneSlice, t.ResourceMinLODClamp.to_bits()]);
            }
            D3D12_SRV_DIMENSION_TEXTURE3D => {
                let t = d.Anonymous.Texture3D;
                w[4..7].copy_from_slice(&[t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp.to_bits()]);
            }
            D3D12_SRV_DIMENSION_TEXTURECUBE => {
                let t = d.Anonymous.TextureCube;
                w[4..7].copy_from_slice(&[t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp.to_bits()]);
            }
            D3D12_SRV_DIMENSION_TEXTURECUBEARRAY => {
                let t = d.Anonymous.TextureCubeArray;
                w[4..9].copy_from_slice(&[t.MostDetailedMip, t.MipLevels, t.First2DArrayFace, t.NumCubes, t.ResourceMinLODClamp.to_bits()]);
            }
            _ => return None,
        }
    }
    Some(w)
}

/// The words of a buffer's unordered access view (made without a counter
/// resource); `None` for any other dimension.
fn uav_words(d: &D3D12_UNORDERED_ACCESS_VIEW_DESC) -> Option<[u32; 12]> {
    if d.ViewDimension != D3D12_UAV_DIMENSION_BUFFER {
        return None;
    }
    // SAFETY: the member its dimension names.
    let b = unsafe { d.Anonymous.Buffer };
    let mut w = [0u32; 12];
    w[..10].copy_from_slice(&[
        UAV,
        d.Format.0 as u32,
        d.ViewDimension.0 as u32,
        b.FirstElement as u32,
        (b.FirstElement >> 32) as u32,
        b.NumElements,
        b.StructureByteStride,
        b.CounterOffsetInBytes as u32,
        (b.CounterOffsetInBytes >> 32) as u32,
        b.Flags.0 as u32,
    ]);
    Some(w)
}

/// The owner of a host resource a view is made of.
#[derive(Clone, Copy)]
pub(super) enum Of<'a> {
    Buffer(&'a Arc<crate::shadow::Shadow>),
    Texture(&'a Arc<crate::resource::HostTexture>),
    #[cfg(test)]
    Test(&'a Arc<u64>),
}

impl Of<'_> {
    fn address(&self) -> usize {
        match self {
            Of::Buffer(s) => Arc::as_ptr(s) as usize,
            Of::Texture(t) => Arc::as_ptr(t) as usize,
            #[cfg(test)]
            Of::Test(t) => Arc::as_ptr(t) as usize,
        }
    }

    fn held(&self) -> Held {
        match self {
            Of::Buffer(s) => Held::Buffer(Arc::downgrade(s)),
            Of::Texture(t) => Held::Texture(Arc::downgrade(t)),
            #[cfg(test)]
            Of::Test(t) => Held::Test(Arc::downgrade(t)),
        }
    }
}

/// What an entry holds of its owner: its allocation, so that the address in
/// the entry's key names no other owner while the entry is there.
// (Only held: never read.)
#[allow(dead_code)]
enum Held {
    Buffer(Weak<crate::shadow::Shadow>),
    Texture(Weak<crate::resource::HostTexture>),
    #[cfg(test)]
    Test(Weak<u64>),
}

struct Entry {
    key: Key,
    _owner: Held,
    /// The table's count when it was last found or put.
    used: u32,
}

/// Where a key is, or where it would be put.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Place {
    Found(usize),
    /// Not there: this place is empty, or (`true`) holds the entry of its
    /// set that was used longest ago.
    Free(usize, bool),
}

/// The keys of a store's descriptors: the entry at a place is of the
/// descriptor at that place of the heap.
struct Table {
    entries: Vec<Option<Entry>>,
    count: u32,
}

impl Table {
    fn new(sets: usize) -> Table {
        let mut entries = Vec::new();
        entries.resize_with(sets * WAYS, || None);
        Table { entries, count: 0 }
    }

    /// Where `key` is (and that it was used now), or where to put it.
    fn find(&mut self, key: &Key) -> Place {
        self.count = self.count.wrapping_add(1);
        let first = (key.hash() >> 32) as usize % (self.entries.len() / WAYS) * WAYS;
        let mut free = (first, u32::MAX, true);
        for at in first..first + WAYS {
            match &mut self.entries[at] {
                Some(e) if e.key == *key => {
                    e.used = self.count;
                    return Place::Found(at);
                }
                Some(e) => {
                    // (How long ago, so that the count may wrap.)
                    let ago = self.count.wrapping_sub(e.used);
                    if free.2 && (free.1 == u32::MAX || ago > free.1) {
                        free = (at, ago, true);
                    }
                }
                None => {
                    if free.2 {
                        free = (at, 0, false);
                    }
                }
            }
        }
        Place::Free(free.0, free.2)
    }

    /// Puts `key` at `at` ([`Place::Free`]) for the owner `of`.
    fn put(&mut self, at: usize, key: Key, of: Of) {
        debug_assert!(key.owner == of.address());
        self.entries[at] = Some(Entry { key, _owner: of.held(), used: self.count });
    }
}

/// A thread's kept descriptors.
struct Store {
    /// The device they were made with (its address).
    device: usize,
    /// Held for its descriptors.
    _heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
    table: Table,
    calls: u32,
}

impl Store {
    /// This thread's store for `device`, made if there is none or the one
    /// there is another device's.
    fn of<'a>(store: &'a mut Option<Store>, device: &ID3D12Device) -> Option<&'a mut Store> {
        let raw = device.as_raw() as usize;
        if store.as_ref().is_none_or(|s| s.device != raw) {
            *store = None;
            // SAFETY: plain object creation and queries.
            unsafe {
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: KEPT as u32 + 1,
                        ..Default::default()
                    })
                    .ok()?;
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
                *store = Some(Store { device: raw, _heap: heap, start, step, table: Table::new(SETS), calls: 0 });
            }
        }
        store.as_mut()
    }

    fn slot(&self, i: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i <= KEPT);
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i * self.step }
    }

    /// The bytes of the descriptor at `at`, if they can be read.
    fn bytes(&self, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<[u8; 64]> {
        let mut bytes = [0u8; 64];
        (self.step <= 64 && crate::host::read_into(at.ptr as *const u8, &mut bytes[..self.step])).then_some(bytes)
    }
}

/// Counts' places ([`HERE`], [`COUNTS`]).
const HITS: usize = 0;
const MISSES: usize = 1;
/// Misses that took the place of another entry.
const REPLACED: usize = 2;
/// Views with no key, or no store: made as before.
const UNKEYED: usize = 3;
/// (`verify`) Kept descriptors compared, those that differed, those that could not be read.
const COMPARED: usize = 4;
const DIFFERED: usize = 5;
const UNREAD: usize = 6;
/// Timed parts, in ns, and how many of each: finding the key, the driver's
/// call, a descriptor copy, putting an entry.
const NS: usize = 7;
const TIMED: usize = 11;
const N: usize = 15;
const FIND: usize = 0;
const MAKE: usize = 1;
const COPY: usize = 2;
const PUT: usize = 3;

thread_local! {
    /// The mode of the recording this thread is at ([`list_begins`]).
    static LIST_MODE: Cell<u8> = const { Cell::new(OFF) };
    /// The mode of the view this thread is making now ([`listed`]).
    static MODE: Cell<u8> = const { Cell::new(OFF) };
    static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
    /// This thread's counts since it began, and what of them [`COUNTS`] has.
    static HERE: [Cell<u64>; N] = const { [const { Cell::new(0) }; N] };
    static GIVEN: [Cell<u64>; N] = const { [const { Cell::new(0) }; N] };
}

/// All threads' counts since the last line ([`line`]).
static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
/// Kept descriptors that differed from one made anew, since the start.
static DIFFERED_EVER: AtomicU64 = AtomicU64::new(0);

fn count(i: usize, n: u64) {
    HERE.with(|h| h[i].set(h[i].get() + n));
}

/// This thread takes up another recording: the switch is read for the views
/// it makes for it, and its counts go to the line's.
pub(super) fn list_begins() {
    let asked = REUSE.get() as u8;
    let mode = mode_now(asked, DIFFERED_EVER.load(Relaxed));
    if mode != asked {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                target: "dilih_gpu::list::thin",
                "DILIH_VIEW_REUSE=1 serves nothing for the rest of the run: a kept view descriptor differed from one made anew (it goes on as verify)"
            );
        });
    }
    LIST_MODE.set(mode);
    HERE.with(|here| {
        GIVEN.with(|given| {
            for i in 0..N {
                let (h, g) = (here[i].get(), given[i].get());
                if h != g {
                    COUNTS[i].fetch_add(h - g, Relaxed);
                    given[i].set(h);
                }
            }
        })
    });
}

/// Runs `make`, which makes a view for this thread's list views, with the
/// recording's mode.
pub(super) fn listed<R>(make: impl FnOnce() -> R) -> R {
    struct Back(u8);
    impl Drop for Back {
        fn drop(&mut self) {
            MODE.set(self.0);
        }
    }
    let _back = Back(MODE.replace(LIST_MODE.get()));
    make()
}

/// `CreateShaderResourceView` of the buffer of `shadow` at `at`.
pub(super) fn buffer_srv(device: &ID3D12Device, shadow: &Arc<crate::shadow::Shadow>, desc: &D3D12_SHADER_RESOURCE_VIEW_DESC, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    // SAFETY: a live buffer and a slot of our heaps (the caller's, or the store's).
    let make = |at| unsafe { device.CreateShaderResourceView(&shadow.buffer, Some(desc), at) };
    if MODE.get() == OFF {
        return make(at);
    }
    view(device, Of::Buffer(shadow), shadow.buffer.as_raw() as usize, srv_words(Some(desc)), at, make);
}

/// `CreateShaderResourceView` of the texture of `copy` at `at`.
pub(super) fn texture_srv(
    device: &ID3D12Device,
    copy: &Arc<crate::resource::HostTexture>,
    desc: Option<&D3D12_SHADER_RESOURCE_VIEW_DESC>,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    // SAFETY: a live texture and a slot of our heaps (the caller's, or the store's).
    let make = |at| unsafe { device.CreateShaderResourceView(&copy.texture, desc.map(std::ptr::from_ref), at) };
    if MODE.get() == OFF {
        return make(at);
    }
    view(device, Of::Texture(copy), copy.texture.as_raw() as usize, srv_words(desc), at, make);
}

/// `CreateUnorderedAccessView` (no counter) of the buffer of `shadow` at `at`.
pub(super) fn buffer_uav(device: &ID3D12Device, shadow: &Arc<crate::shadow::Shadow>, desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    // SAFETY: a live buffer and a slot of our heaps (the caller's, or the store's).
    let make = |at| unsafe { device.CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(desc), at) };
    if MODE.get() == OFF {
        return make(at);
    }
    view(device, Of::Buffer(shadow), shadow.buffer.as_raw() as usize, uav_words(desc), at, make);
}

/// The descriptor `make` makes at `at`: copied from this thread's store if
/// it holds `words` of `resource`, else made (and kept). `verify`: made, and
/// compared with the one kept.
fn view(
    device: &ID3D12Device,
    of: Of,
    resource: usize,
    words: Option<[u32; 12]>,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    make: impl Fn(D3D12_CPU_DESCRIPTOR_HANDLE),
) {
    let mode = MODE.get();
    STORE.with_borrow_mut(|store| {
        let (Some(words), Some(store)) = (words, Store::of(store, device)) else {
            count(UNKEYED, 1);
            return make(at);
        };
        let key = Key { owner: of.address(), resource, words };
        store.calls = store.calls.wrapping_add(1);
        let timed = store.calls.is_multiple_of(TIMED_EVERY);
        let now = || timed.then(std::time::Instant::now);
        let took = |part: usize, from: Option<std::time::Instant>, to: Option<std::time::Instant>| {
            if let (Some(from), Some(to)) = (from, to) {
                count(NS + part, to.duration_since(from).as_nanos() as u64);
                count(TIMED + part, 1);
            }
        };
        // SAFETY (the copies below): slots of the store's heap and of the
        // caller's, neither of them seen by the card while it is written.
        let copy = |to, from| unsafe { device.CopyDescriptorsSimple(1, to, from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let t0 = now();
        let place = store.table.find(&key);
        let t1 = now();
        took(FIND, t0, t1);
        match place {
            Place::Found(i) if mode == VERIFY => {
                make(at);
                let t2 = now();
                let spare = store.slot(KEPT);
                copy(spare, store.slot(i));
                took(MAKE, t1, t2);
                took(COPY, t2, now());
                count(HITS, 1);
                match (store.bytes(spare), store.bytes(at)) {
                    (Some(kept), Some(made)) if kept == made => count(COMPARED, 1),
                    (Some(kept), Some(made)) => {
                        count(COMPARED, 1);
                        count(DIFFERED, 1);
                        if DIFFERED_EVER.fetch_add(1, Relaxed) < 16 {
                            tracing::warn!(
                                target: "dilih_gpu::list::thin",
                                ?key,
                                kept = ?&kept[..store.step],
                                made = ?&made[..store.step],
                                "DILIH_VIEW_REUSE=verify: a kept view descriptor is not the one made anew"
                            );
                        }
                        // The one made anew is kept from here on.
                        make(store.slot(i));
                    }
                    _ => count(UNREAD, 1),
                }
            }
            Place::Found(i) => {
                copy(at, store.slot(i));
                took(COPY, t1, now());
                count(HITS, 1);
            }
            Place::Free(i, replaced) => {
                // Made in the store's own slot, then copied as a later one
                // is: what is kept is never read back from the caller's heap.
                let slot = store.slot(i);
                if mode == VERIFY {
                    make(at);
                    took(MAKE, t1, now());
                    make(slot);
                } else {
                    make(slot);
                    let t2 = now();
                    copy(at, slot);
                    took(MAKE, t1, t2);
                    took(COPY, t2, now());
                }
                let t3 = now();
                store.table.put(i, key, of);
                took(PUT, t3, now());
                count(MISSES, 1);
                count(REPLACED, u64::from(replaced));
            }
        }
    });
}

/// What reuse saved a frame, in ms: the driver's call less a copy for each
/// view found, less the lookups of all and what the views not found cost
/// more (their copy and their entry). `ns`: one of each of [`FIND`] ..
/// [`PUT`], in ns.
fn saved_ms(hits: f64, misses: f64, ns: [f64; 4]) -> f64 {
    (hits * (ns[MAKE] - ns[COPY]) - (hits + misses) * ns[FIND] - misses * (ns[COPY] + ns[PUT])) / 1e6
}

/// For the frame lines (beside `list::thin`'s).
pub(crate) fn line(frames: f64) {
    let frames = frames.max(1.0);
    let c: [f64; N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64);
    let mode = REUSE.get() as u8;
    if mode == OFF && c[HITS] + c[MISSES] + c[UNKEYED] == 0.0 {
        return;
    }
    let ns: [f64; 4] = std::array::from_fn(|i| c[NS + i] / c[TIMED + i].max(1.0));
    let (hits, misses) = (c[HITS] / frames, c[MISSES] / frames);
    let differed = DIFFERED_EVER.load(Relaxed);
    let verify = mode_now(mode, differed) == VERIFY;
    tracing::info!(
        target: "dilih_gpu::list::thin",
        "view descriptors reused over lists, per frame (DILIH_VIEW_REUSE={}: live): {hits:.0} hits ({:.0} % of the views asked for), \
         {misses:.0} misses made and kept ({:.0} in another's place), {:.0} without a key made as before; verify: {:.0} compared, \
         {:.0} mismatches, {:.0} unread ({differed} mismatches since the start: must be 0); a view made {:.0} ns, a copy {:.0} ns, \
         a lookup {:.0} ns, an entry put {:.0} ns: about {:.2} ms a frame {} on the translating threads",
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        100.0 * hits / (hits + misses).max(1e-9),
        c[REPLACED] / frames,
        c[UNKEYED] / frames,
        c[COMPARED] / frames,
        c[DIFFERED] / frames,
        c[UNREAD] / frames,
        ns[MAKE],
        ns[COPY],
        ns[FIND],
        ns[PUT],
        saved_ms(hits, misses, ns),
        if verify { "would be saved (verify makes every view)" } else { "saved" },
    );
}

/// This thread's counts since it began: views found, not found, found and not the one made
/// anew (`verify`), and without a key.
#[cfg(test)]
pub(crate) fn counts_here() -> (u64, u64, u64, u64) {
    HERE.with(|c| (c[HITS].get(), c[MISSES].get(), c[DIFFERED].get(), c[UNKEYED].get()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(first: u64, count: u32, stride: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: 5768,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { FirstElement: first, NumElements: count, StructureByteStride: stride, Flags: D3D12_BUFFER_SRV_FLAG_NONE },
            },
        }
    }

    fn key(owner: &Arc<u64>, resource: usize, desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> Key {
        Key { owner: Arc::as_ptr(owner) as usize, resource, words: srv_words(Some(desc)).unwrap() }
    }

    #[test]
    fn the_switch_is_on_at_1_and_verify_only() {
        assert_eq!(mode_of(None), u64::from(OFF));
        assert_eq!(mode_of(Some("0")), u64::from(OFF));
        assert_eq!(mode_of(Some("")), u64::from(OFF));
        assert_eq!(mode_of(Some("yes")), u64::from(OFF));
        assert_eq!(mode_of(Some(" 1 ")), u64::from(ON));
        assert_eq!(mode_of(Some("verify")), u64::from(VERIFY));
        // After a difference, on serves nothing.
        assert_eq!(mode_now(ON, 0), ON);
        assert_eq!(mode_now(ON, 1), VERIFY);
        assert_eq!(mode_now(OFF, 1), OFF);
        assert_eq!(mode_now(VERIFY, 3), VERIFY);
    }

    /// Every field the driver reads of a description is in its words: a
    /// change of any one gives other words, the same fields the same.
    #[test]
    fn a_descriptions_words_hold_every_field() {
        let base = buffer(16, 64, 12);
        let words = |d: &D3D12_SHADER_RESOURCE_VIEW_DESC| srv_words(Some(d)).unwrap();
        assert_eq!(words(&base), words(&buffer(16, 64, 12)));
        let mut seen = vec![words(&base), srv_words(None).unwrap()];
        let mut other = |d: D3D12_SHADER_RESOURCE_VIEW_DESC| {
            let w = words(&d);
            assert!(!seen.contains(&w), "{w:?}");
            seen.push(w);
        };
        other(buffer(17, 64, 12));
        other(buffer(16 + (1 << 32), 64, 12));
        other(buffer(16, 65, 12));
        other(buffer(16, 64, 16));
        let mut d = base;
        d.Format.0 = 42;
        other(d);
        d = base;
        d.Shader4ComponentMapping = 1;
        other(d);
        d = base;
        d.Anonymous.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_RAW;
        other(d);
        // Textures, by dimension: each field, and the same numbers under
        // another dimension.
        let texture = |dimension: D3D12_SRV_DIMENSION, f: [u32; 5], clamp: f32| {
            let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(28), ViewDimension: dimension, Shader4ComponentMapping: 5768, ..Default::default() };
            match dimension {
                D3D12_SRV_DIMENSION_TEXTURE2D => d.Anonymous.Texture2D = D3D12_TEX2D_SRV { MostDetailedMip: f[0], MipLevels: f[1], PlaneSlice: f[2], ResourceMinLODClamp: clamp },
                D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
                    d.Anonymous.Texture2DArray =
                        D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: f[0], MipLevels: f[1], FirstArraySlice: f[2], ArraySize: f[3], PlaneSlice: f[4], ResourceMinLODClamp: clamp }
                }
                D3D12_SRV_DIMENSION_TEXTURE3D => d.Anonymous.Texture3D = D3D12_TEX3D_SRV { MostDetailedMip: f[0], MipLevels: f[1], ResourceMinLODClamp: clamp },
                D3D12_SRV_DIMENSION_TEXTURECUBE => d.Anonymous.TextureCube = D3D12_TEXCUBE_SRV { MostDetailedMip: f[0], MipLevels: f[1], ResourceMinLODClamp: clamp },
                _ => {
                    d.Anonymous.TextureCubeArray =
                        D3D12_TEXCUBE_ARRAY_SRV { MostDetailedMip: f[0], MipLevels: f[1], First2DArrayFace: f[2], NumCubes: f[3], ResourceMinLODClamp: clamp }
                }
            }
            d
        };
        for (dimension, fields) in [
            (D3D12_SRV_DIMENSION_TEXTURE2D, 3),
            (D3D12_SRV_DIMENSION_TEXTURE2DARRAY, 5),
            (D3D12_SRV_DIMENSION_TEXTURE3D, 2),
            (D3D12_SRV_DIMENSION_TEXTURECUBE, 2),
            (D3D12_SRV_DIMENSION_TEXTURECUBEARRAY, 4),
        ] {
            let plain = [0, 9, 0, 1, 0];
            assert_eq!(words(&texture(dimension, plain, 0.0)), words(&texture(dimension, plain, 0.0)));
            other(texture(dimension, plain, 0.0));
            other(texture(dimension, plain, 1.5));
            for i in 0..fields {
                let mut f = plain;
                f[i] += 2;
                other(texture(dimension, f, 0.0));
            }
        }
        // Dimensions not listed have no words: such a view is made as before.
        for dimension in [D3D12_SRV_DIMENSION_TEXTURE1D, D3D12_SRV_DIMENSION_TEXTURE2DMS, D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE, D3D12_SRV_DIMENSION_UNKNOWN] {
            assert!(srv_words(Some(&D3D12_SHADER_RESOURCE_VIEW_DESC { ViewDimension: dimension, ..Default::default() })).is_none());
        }
        // Unordered access views: each field; never a shader view's words.
        let unordered = |first: u64, count: u32, stride: u32, counter: u64, flags: D3D12_BUFFER_UAV_FLAGS, format: i32| D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format),
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { FirstElement: first, NumElements: count, StructureByteStride: stride, CounterOffsetInBytes: counter, Flags: flags },
            },
        };
        let none = D3D12_BUFFER_UAV_FLAG_NONE;
        assert_eq!(uav_words(&unordered(16, 64, 12, 0, none, 0)), uav_words(&unordered(16, 64, 12, 0, none, 0)));
        for d in [
            unordered(16, 64, 12, 0, none, 0),
            unordered(17, 64, 12, 0, none, 0),
            unordered(16 + (1 << 32), 64, 12, 0, none, 0),
            unordered(16, 65, 12, 0, none, 0),
            unordered(16, 64, 16, 0, none, 0),
            unordered(16, 64, 12, 8, none, 0),
            unordered(16, 64, 12, 1 << 32, none, 0),
            unordered(16, 64, 12, 0, D3D12_BUFFER_UAV_FLAG_RAW, 0),
            unordered(16, 64, 12, 0, none, 42),
        ] {
            let w = uav_words(&d).unwrap();
            assert!(!seen.contains(&w), "{w:?}");
            seen.push(w);
        }
        assert!(uav_words(&D3D12_UNORDERED_ACCESS_VIEW_DESC { ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() }).is_none());
    }

    /// A descriptor is found by the same owner, resource and description
    /// only.
    #[test]
    fn a_key_is_found_by_all_of_it() {
        let mut table = Table::new(64);
        let (a, b) = (Arc::new(1u64), Arc::new(2u64));
        let desc = buffer(0, 64, 16);
        let k = key(&a, 0x1000, &desc);
        let Place::Free(at, false) = table.find(&k) else { panic!("found in an empty table") };
        table.put(at, k, Of::Test(&a));
        assert_eq!(table.find(&k), Place::Found(at));
        assert_eq!(table.find(&key(&a, 0x1000, &buffer(0, 64, 16))), Place::Found(at));
        // Another owner, another resource, another description, another call.
        assert!(matches!(table.find(&key(&b, 0x1000, &desc)), Place::Free(..)));
        assert!(matches!(table.find(&key(&a, 0x2000, &desc)), Place::Free(..)));
        assert!(matches!(table.find(&key(&a, 0x1000, &buffer(1, 64, 16))), Place::Free(..)));
        assert!(matches!(table.find(&Key { words: srv_words(None).unwrap(), ..k }), Place::Free(..)));
        let mut uav = k;
        uav.words[0] = UAV;
        assert!(matches!(table.find(&uav), Place::Free(..)));
    }

    /// While an entry is there, no other owner can be at its owner's
    /// address: a released owner's entry is never found by a new one.
    #[test]
    fn a_released_owners_descriptor_is_not_found_by_another() {
        let mut table = Table::new(64);
        let desc = buffer(0, 64, 16);
        let old = Arc::new(7u64);
        let address = Arc::as_ptr(&old) as usize;
        let k = key(&old, 0x1000, &desc);
        let Place::Free(at, _) = table.find(&k) else { panic!() };
        table.put(at, k, Of::Test(&old));
        drop(old);
        // New owners (the same size: the allocator would hand the address
        // out again at once if it were free), with the same resource
        // address and description as the old one's.
        let new: Vec<Arc<u64>> = (0..4096u64).map(Arc::new).collect();
        for owner in &new {
            assert_ne!(Arc::as_ptr(owner) as usize, address);
            assert!(matches!(table.find(&key(owner, 0x1000, &desc)), Place::Free(..)));
        }
        // Once the entry is gone, the address is free again; nothing is left
        // to find there.
        table.entries[at] = None;
        assert!(table.entries.iter().all(Option::is_none));
    }

    /// A set holds two; the third takes the place of the one used longest
    /// ago, which is then not found.
    #[test]
    fn a_full_set_gives_up_the_entry_used_longest_ago() {
        let mut table = Table::new(1);
        let owner = Arc::new(0u64);
        let keys: Vec<Key> = (0..3).map(|i| key(&owner, 0x1000, &buffer(i, 64, 16))).collect();
        for k in &keys[..2] {
            let Place::Free(at, false) = table.find(k) else { panic!() };
            table.put(at, *k, Of::Test(&owner));
        }
        // The first is used again: the second is the older one.
        let Place::Found(first) = table.find(&keys[0]) else { panic!() };
        let Place::Found(second) = table.find(&keys[1]) else { panic!() };
        assert_ne!(first, second);
        assert_eq!(table.find(&keys[0]), Place::Found(first));
        assert_eq!(table.find(&keys[2]), Place::Free(second, true));
        table.put(second, keys[2], Of::Test(&owner));
        assert_eq!(table.find(&keys[2]), Place::Found(second));
        assert_eq!(table.find(&keys[0]), Place::Found(first));
        assert_eq!(table.find(&keys[1]), Place::Free(second, true));
        // The count may wrap: how long ago is still told.
        table.count = u32::MAX - 1;
        table.entries[first].as_mut().unwrap().used = u32::MAX - 3;
        table.entries[second].as_mut().unwrap().used = u32::MAX - 2;
        let Place::Found(_) = table.find(&keys[2]) else { panic!() };
        assert_eq!(table.find(&keys[1]), Place::Free(first, true));
    }

    /// Keys spread over the sets (owners a few bytes apart, descriptions
    /// that differ in one element).
    #[test]
    fn keys_spread_over_the_sets() {
        let mut sets = std::collections::HashSet::new();
        for owner in 0..64usize {
            for first in 0..64u64 {
                let k = Key { owner: 0x2000_0000 + owner * 0x1c0, resource: 0x3000_0000 + owner * 0x80, words: srv_words(Some(&buffer(first, 64, 16))).unwrap() };
                sets.insert((k.hash() >> 32) as usize % SETS);
            }
        }
        // 4,096 keys in 16,384 sets: about 3,600 distinct if spread evenly.
        assert!(sets.len() > 3300, "{}", sets.len());
    }

    #[test]
    fn the_saving_is_the_calls_less_the_copies_and_the_lookups() {
        // 10,000 found: each 200 ns less; 12,000 lookups of 10 ns; 2,000 not found: 50 ns more each.
        let ms = saved_ms(10_000.0, 2_000.0, [10.0, 220.0, 20.0, 30.0]);
        assert!((ms - (2.0 - 0.12 - 0.1)).abs() < 1e-9, "{ms}");
        // Nothing found: a loss.
        assert!(saved_ms(0.0, 1000.0, [10.0, 220.0, 20.0, 30.0]) < 0.0);
    }
}
