//! (`DILIH_HW_RT_BLAS_HEAPS=1`, live: read for each BLAS buffer made; off unless given;
//! ported from Darner fa0b1fc, `DARNER_HW_RT_BLAS_HEAPS`, credit Darner) BLAS buffers up to
//! 16 MB placed in shared 64 MB heaps instead of a committed buffer each.
//!
//! The path our runs take (`DILIH_RT_NATIVE=1`) is this one, `hwrt`: every new or grown
//! BLAS got a committed buffer (`HwRtManager::as_buffer`), and AO232 made 11,108 built and
//! 3,824 rehydrated in its 10 minutes. Darner measured on an RTX 5090 (driver 621.14)
//! 225-310 us to make a committed default buffer of 64 KB-4 MB and 135-160 us to release
//! it, against 2.6 and 0.6 us for a placed one in a heap made beforehand; the making is on
//! the thread that records the list. A placed buffer takes whole 64 KiB units, as a
//! committed one does on the card, so the card's memory per BLAS is the same; heaps are kept
//! for the run (their free units are the spare).
//!
//! A buffer's units go back when the D3D12 object itself goes: a [`SlotReturn`] kept as its
//! private data is released by the runtime then. So every holder a committed buffer had
//! (lists keeping it, retirements past their fences, the TLASes naming it) holds the
//! memory just as long. Not placed (committed, as before): larger than 16 MB, the switch
//! off, or no heap to be had. A line every 5 s with the native RT lines.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_HW_RT_BLAS_HEAPS", crate::live::one);

/// One shared heap's size.
const HEAP_BYTES: u64 = 64 << 20;
/// Its unit: a placed buffer's alignment.
const UNIT: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;
/// Units in one heap.
const UNITS: usize = (HEAP_BYTES / UNIT) as usize;
/// A BLAS larger than this keeps a committed buffer.
const LARGEST: u64 = 16 << 20;

/// Since the start: 0 placed, 1 committed (too large, switch off, no heap), 2 heaps made,
/// 3 microseconds making BLAS buffers (both kinds), 4 units in use now.
static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The first free run of `units` in a heap's bitmap (bit set: in use).
fn first_free_run(used: &[u64], units: usize) -> Option<usize> {
    let total = used.len() * 64;
    let (mut run, mut i) = (0usize, 0usize);
    while i < total {
        let word = used[i / 64];
        if i.is_multiple_of(64) && word == u64::MAX {
            run = 0;
            i += 64;
            continue;
        }
        if i.is_multiple_of(64) && word == 0 {
            if run + 64 >= units {
                return Some(i - run);
            }
            run += 64;
            i += 64;
            continue;
        }
        if word & (1 << (i % 64)) == 0 {
            run += 1;
            if run == units {
                return Some(i + 1 - units);
            }
        } else {
            run = 0;
        }
        i += 1;
    }
    None
}

fn mark_units(used: &mut [u64], start: usize, units: usize, on: bool) {
    for u in start..start + units {
        let bit = 1u64 << (u % 64);
        if on {
            used[u / 64] |= bit;
        } else {
            used[u / 64] &= !bit;
        }
    }
}

struct BlasHeap {
    heap: ID3D12Heap,
    /// Bit set: the unit is in use. With the free units' count.
    used: Mutex<([u64; UNITS / 64], usize)>,
}

// SAFETY: D3D12 heaps are free-threaded; the bitmap is under its mutex.
unsafe impl Send for BlasHeap {}
// SAFETY: as above.
unsafe impl Sync for BlasHeap {}

fn heaps() -> &'static Mutex<Vec<Arc<BlasHeap>>> {
    static HEAPS: OnceLock<Mutex<Vec<Arc<BlasHeap>>>> = OnceLock::new();
    HEAPS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Gives a placed buffer's units back when the runtime releases it.
struct SlotReturn {
    heap: Arc<BlasHeap>,
    start: usize,
    units: usize,
}

impl Drop for SlotReturn {
    fn drop(&mut self) {
        let mut used = self.heap.used.lock().unwrap_or_else(|e| e.into_inner());
        mark_units(&mut used.0, self.start, self.units, false);
        used.1 += self.units;
        STATS[4].fetch_sub(self.units as u64, Relaxed);
    }
}

/// A [`SlotReturn`] as a plain COM object (`IUnknown` only).
#[repr(C)]
struct SlotReturnCom {
    vtable: *const windows::core::IUnknown_Vtbl,
    refs: std::sync::atomic::AtomicU32,
    slot: SlotReturn,
}

static VTABLE: windows::core::IUnknown_Vtbl = windows::core::IUnknown_Vtbl {
    QueryInterface: query,
    AddRef: add_ref,
    Release: release,
};

unsafe extern "system" fn query(
    this: *mut std::ffi::c_void,
    iid: *const windows::core::GUID,
    out: *mut *mut std::ffi::c_void,
) -> windows::core::HRESULT {
    if out.is_null() {
        return windows::core::HRESULT(0x8000_4003_u32 as i32); // E_POINTER
    }
    // SAFETY: the runtime passes a valid IID and out pointer.
    unsafe {
        if !iid.is_null() && *iid == <windows::core::IUnknown as Interface>::IID {
            add_ref(this);
            *out = this;
            windows::core::HRESULT(0)
        } else {
            *out = std::ptr::null_mut();
            windows::core::HRESULT(0x8000_4002_u32 as i32) // E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn add_ref(this: *mut std::ffi::c_void) -> u32 {
    // SAFETY: `this` is a live `SlotReturnCom`.
    let com = unsafe { &*this.cast::<SlotReturnCom>() };
    com.refs.fetch_add(1, Relaxed) + 1
}

unsafe extern "system" fn release(this: *mut std::ffi::c_void) -> u32 {
    // SAFETY: `this` is a live `SlotReturnCom`.
    let left = unsafe { &*this.cast::<SlotReturnCom>() }.refs.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference: made by `Box::into_raw` in `slot_return`.
        drop(unsafe { Box::from_raw(this.cast::<SlotReturnCom>()) });
    }
    left
}

/// `slot` as an `IUnknown` holding the only reference.
fn slot_return(slot: SlotReturn) -> windows::core::IUnknown {
    let com = Box::into_raw(Box::new(SlotReturnCom { vtable: &VTABLE, refs: std::sync::atomic::AtomicU32::new(1), slot }));
    // SAFETY: a COM object with one reference, which the `IUnknown` takes.
    unsafe { windows::core::IUnknown::from_raw(com.cast()) }
}

/// The private data key under which a placed BLAS buffer keeps its [`SlotReturn`].
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x6d61_7262_4c41_5348_6561_7053_6c6f_7432);

/// A run of `units` in one of the heaps, a new heap made if none has one.
fn take_units(device: &ID3D12Device, units: usize) -> Option<(Arc<BlasHeap>, usize)> {
    let mut heaps = heaps().lock().unwrap_or_else(|e| e.into_inner());
    // The newest first: the older ones are the more crowded.
    for heap in heaps.iter().rev() {
        let mut used = heap.used.lock().unwrap_or_else(|e| e.into_inner());
        if used.1 < units {
            continue;
        }
        if let Some(start) = first_free_run(&used.0, units) {
            mark_units(&mut used.0, start, units, true);
            used.1 -= units;
            return Some((heap.clone(), start));
        }
    }
    let mut made: Option<ID3D12Heap> = None;
    // SAFETY: plain heap creation.
    unsafe {
        device.CreateHeap(
            &D3D12_HEAP_DESC {
                SizeInBytes: HEAP_BYTES,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            },
            &mut made,
        )
    }
    .ok()?;
    let heap = made?;
    crate::host::vidbook::made_as(device, &heap, crate::host::vidbook::Pool::RtStructures);
    crate::lowvram::raise(device, &heap);
    STATS[2].fetch_add(1, Relaxed);
    let mut used = ([0u64; UNITS / 64], UNITS - units);
    mark_units(&mut used.0, 0, units, true);
    let heap = Arc::new(BlasHeap { heap, used: Mutex::new(used) });
    heaps.push(heap.clone());
    Some((heap, 0))
}

/// A placed BLAS buffer of `width` bytes (a multiple of 256), or `None`.
fn place(device: &ID3D12Device, width: u64) -> Option<ID3D12Resource> {
    let units = width.div_ceil(UNIT) as usize;
    let (heap, start) = take_units(device, units)?;
    STATS[4].fetch_add(units as u64, Relaxed);
    // From here on the units go back when `ret` (or the buffer holding it) goes.
    let ret = slot_return(SlotReturn { heap: heap.clone(), start, units });
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: a buffer placed at a 64 KiB-aligned offset inside the heap
    // (`start + units <= UNITS`), in units no other live buffer has.
    unsafe {
        device.CreatePlacedResource(
            &heap.heap,
            start as u64 * UNIT,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            None,
            &mut res,
        )
    }
    .ok()?;
    let res = res?;
    // SAFETY: a plain call on a live object; the runtime holds `ret` until the buffer goes,
    // then releases it (its units go back).
    unsafe { res.SetPrivateDataInterface(&KEY, &ret) }.ok()?;
    Some(res)
}

/// A BLAS buffer of `bytes`: placed in a shared heap with the switch on and when it fits
/// one, else `committed()`; and whether it was placed.
pub(super) fn make(
    device: &ID3D12Device,
    bytes: u64,
    committed: impl FnOnce() -> Option<ID3D12Resource>,
) -> Option<(ID3D12Resource, bool)> {
    let started = std::time::Instant::now();
    let width = bytes.max(256).next_multiple_of(256);
    let placed = (width <= LARGEST && SWITCH.on()).then(|| place(device, width)).flatten();
    let made = match placed {
        Some(res) => {
            STATS[0].fetch_add(1, Relaxed);
            Some((res, true))
        }
        None => {
            STATS[1].fetch_add(1, Relaxed);
            committed().map(|res| (res, false))
        }
    };
    STATS[3].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
    made
}

/// The line, every 5 s with the native RT lines (while on, or once any was placed).
pub(super) fn line() {
    let s = |i: usize| STATS[i].load(Relaxed);
    if !SWITCH.on() && s(0) == 0 {
        return;
    }
    tracing::info!("{}", text([s(0), s(1), s(2), s(3), s(4)]));
}

fn text([placed, committed, heaps, us, units]: [u64; 5]) -> String {
    let made = placed + committed;
    format!(
        "native RT BLAS buffers (DILIH_HW_RT_BLAS_HEAPS, after Darner), since the start: {placed} placed in shared heaps, \
         {committed} committed; {heaps} heaps of {} MB ({} MB in use); making them {} ms in all ({:.1} us each)",
        HEAP_BYTES >> 20,
        (units * UNIT) >> 20,
        us / 1000,
        if made == 0 { 0.0 } else { us as f64 / made as f64 },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_runs_are_found_and_marked() {
        let mut used = [0u64; UNITS / 64];
        assert_eq!(first_free_run(&used, 3), Some(0));
        mark_units(&mut used, 0, 3, true);
        assert_eq!(first_free_run(&used, 1), Some(3));
        mark_units(&mut used, 3, 70, true);
        assert_eq!(first_free_run(&used, 64), Some(73), "a run across whole words");
        mark_units(&mut used, 1, 1, false);
        assert_eq!(first_free_run(&used, 1), Some(1), "a hole given back is found first");
        assert_eq!(first_free_run(&used, 2), Some(73));
        let full = [u64::MAX; UNITS / 64];
        assert_eq!(first_free_run(&full, 1), None);
        assert!(text([3, 1, 1, 400, 16]).contains("3 placed in shared heaps, 1 committed; 1 heaps of 64 MB (1 MB in use)"));
    }

    /// On the card: a placed buffer's units go back when the last reference to it goes.
    #[test]
    fn units_go_back_with_the_buffer() {
        let Some(host) = crate::host::host() else { return };
        let before = STATS[4].load(Relaxed);
        let Some(res) = place(&host.device, 200 << 10) else { return };
        assert_eq!(STATS[4].load(Relaxed), before + 4);
        let again = res.clone();
        drop(res);
        assert_eq!(STATS[4].load(Relaxed), before + 4, "still held");
        drop(again);
        assert_eq!(STATS[4].load(Relaxed), before);
    }
}
