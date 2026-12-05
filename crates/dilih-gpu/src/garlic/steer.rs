//! Steering the CPU views of GPU upload heaps to the title's address (`DILIH_GARLIC_CARD`).
//!
//! Ported from the contributed `cardmem.rs` (its `steer`, `fill`, `decoy_places`, `pieces`),
//! rewritten for DILIH. What the driver does, as measured there on an RTX 5070: `CreateHeap` of a
//! GPU upload heap makes the heap's CPU view at once (`MEM_PRIVATE`, protection 0x404), at an
//! address Mm chooses with one bottom-up search and no address asked for. With every other free
//! part of the address space reserved, two small decoys left free for other allocations and a
//! hole of the heap's size at the target, the view lands in the hole. Bottom-up searches start at
//! 16 MB at most only in an exe linked without `HIGH_ENTROPY_VA` (with it, 1 to 3 TiB, and Mm
//! walks to the top and back in steps of the size: seconds a window), so nothing is steered from
//! an exe that carries it ([`steerable`]).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use super::{GRAIN, PAGE, SPACE, TILE, buffer_desc};

/// The most the decoy low down leaves free (at most half the heap a window steers, so that the
/// heap's view never fits in it).
const MOST_DECOY: usize = 256 << 20;
/// The most the decoy at the top leaves free (at most a quarter of the heap).
const MOST_TOP_DECOY: usize = 64 << 20;
/// The most reservations one window makes (room for them is taken before the window: nothing is
/// allocated while all address space is held).
const MOST_HELD: usize = 1 << 16;
/// The largest piece of free address space reserved at once.
const MOST_PIECE: usize = 1 << 40;

/// One GPU upload heap of a region and a buffer placed over all of it, mapped for good: the CPU's
/// way to its bytes (the card reaches them through the region's reserved buffer).
pub(super) struct Heap {
    /// (Before the heap: let go of first.)
    pub(super) placed: ID3D12Resource,
    pub(super) heap: ID3D12Heap,
    /// Where its CPU view lies, its bytes' offset in the region and their number.
    pub(super) view: usize,
    pub(super) offset: usize,
    pub(super) bytes: usize,
}

impl Drop for Heap {
    fn drop(&mut self) {
        // SAFETY: mapped once when made; nothing goes through the view after this.
        unsafe { self.placed.Unmap(0, None) };
    }
}

/// Heaps whose CPU views lie back to back from `at`, in order.
pub(super) struct Steered {
    pub(super) heaps: Vec<Heap>,
    pub(super) at: usize,
    pub(super) bytes: usize,
    /// The last window's decoys (low, top; 0: none) and the most reservations a window made.
    pub(super) decoys: [usize; 2],
    pub(super) held: usize,
    pub(super) phases: Phases,
}

/// A steering that did not end with every heap at its place; nothing of it is left.
pub(super) struct Missed {
    bytes: usize,
    /// The place of the heap it stopped at, that heap (from 0) of how many, where its view went.
    target: usize,
    heap: usize,
    heaps: usize,
    got: usize,
    fault: Fault,
    held: usize,
    phases: Phases,
}

enum Fault {
    /// No hole of the size in the range asked for.
    NoRoom(std::io::Error),
    /// The target's placeholder could not be cut into the heaps' places.
    Split(std::io::Error),
    /// The host refused the heap, the buffer over it or its mapping.
    Host(windows::core::Error),
    /// `Map` gave the heap's view elsewhere.
    Elsewhere,
    /// `Map` gave the heap's place, but the system shows no view of the heap's size there.
    Unseen,
}

/// Microseconds the windows held the address space (reserving, `CreateHeap`, letting go), how
/// many windows and the longest; and placing a buffer over each heap and `Map` after them.
#[derive(Clone, Copy, Default)]
pub(super) struct Phases {
    reserve: u64,
    create: u64,
    release: u64,
    windows: u32,
    longest: u64,
    map: u64,
}

impl Phases {
    fn add(&mut self, reserve: u64, create: u64, release: u64, map: u64) {
        self.reserve += reserve;
        self.create += create;
        self.release += release;
        self.windows += 1;
        self.longest = self.longest.max(reserve + create + release);
        self.map += map;
    }
}

impl std::fmt::Display for Phases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ms = |us: u64| us as f64 / 1000.0;
        write!(
            f,
            "address space held {:.1} ms in {} windows, the longest {:.1} ms (reserving {:.1}, CreateHeap {:.1}, letting go {:.1}); placing and Map after them {:.1} ms",
            ms(self.reserve + self.create + self.release),
            self.windows,
            ms(self.longest),
            ms(self.reserve),
            ms(self.create),
            ms(self.release),
            ms(self.map)
        )
    }
}

impl std::fmt::Display for Missed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (k, n) = (self.heap + 1, self.heaps);
        match &self.fault {
            Fault::NoRoom(e) => write!(f, "no hole of {:#x} bytes in the range asked for ({e})", self.bytes),
            Fault::Split(e) => write!(f, "target {:#x}: its placeholder could not be cut into {n} heaps' places ({e})", self.target),
            Fault::Host(e) => write!(f, "heap {k} of {n} at {:#x}: the host refused ({e})", self.target),
            Fault::Elsewhere => write!(f, "heap {k} of {n}: its place {:#x}, the view went to {:#x}", self.target, self.got),
            Fault::Unseen => write!(f, "heap {k} of {n}: Map gave its place {:#x}, but the system shows no view of its size there", self.target),
        }?;
        write!(f, "; at most {} reservations a window, {}", self.held, self.phases)
    }
}

fn micros(from: Instant, to: Instant) -> u64 {
    to.saturating_duration_since(from).as_micros() as u64
}

/// The highest address of the process's own.
fn top_address() -> usize {
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    // SAFETY: plain data the call fills in.
    let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    unsafe { GetSystemInfo(&mut info) };
    info.lpMaximumApplicationAddress as usize
}

/// `DllCharacteristics` of a 64-bit image whose first page is `headers`; `None` where it does not
/// read as one.
pub(super) fn dll_characteristics(headers: &[u8]) -> Option<u16> {
    let u16_at = |at: usize| headers.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |at: usize| headers.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // "MZ", `e_lfanew` at 0x3c, "PE\0\0", the optional header's magic of PE32+ (0x20b) at +24 and
    // `DllCharacteristics` at +24+70.
    if u16_at(0)? != 0x5a4d {
        return None;
    }
    let nt = u32_at(0x3c)? as usize;
    (u32_at(nt)? == 0x4550 && u16_at(nt + 24)? == 0x20b).then_some(())?;
    u16_at(nt + 24 + 70)
}

/// `IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA`.
pub(super) const HIGH_ENTROPY_VA: u16 = 0x20;

/// Whether this process's exe carries `HIGH_ENTROPY_VA`; `None` where its header does not read.
pub(super) fn high_entropy_va() -> Option<bool> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: the exe's image stays mapped while the process runs and its first page (its
    // headers) is readable.
    let headers = unsafe {
        let image = GetModuleHandleW(std::ptr::null()).cast_const().cast::<u8>();
        if image.is_null() {
            return None;
        }
        std::slice::from_raw_parts(image, 0x1000)
    };
    dll_characteristics(headers).map(|c| c & HIGH_ENTROPY_VA != 0)
}

/// Whether views may be steered from this process: only from an exe without `HIGH_ENTROPY_VA`
/// (`scripts\garlic-exe.ps1` makes such a copy). Said once, loudly, where not.
pub(super) fn steerable() -> bool {
    static STEERABLE: OnceLock<bool> = OnceLock::new();
    *STEERABLE.get_or_init(|| match high_entropy_va() {
        Some(false) => true,
        Some(true) => {
            tracing::warn!(
                "DILIH_GARLIC_CARD=1: the exe carries HIGH_ENTROPY_VA, so steering a view below 2^40 would hold the address space for seconds; title garlic memory stays in the PC's memory (run a copy made by scripts\\garlic-exe.ps1)"
            );
            false
        }
        None => {
            tracing::warn!("DILIH_GARLIC_CARD=1: the exe's PE header did not read, nothing is steered; title garlic memory stays in the PC's memory");
            false
        }
    })
}

/// Reserves `[a, b)` (cut to 64 KiB) in pieces of at most 1 TiB, a refused piece halved down to
/// 64 KiB and skipped then; the reservations into `held` while it has room. Allocates nothing.
fn reserve(a: usize, b: usize, held: &mut Vec<usize>) {
    let b = b & !(PAGE - 1);
    let mut at = a.next_multiple_of(PAGE);
    while at < b {
        if held.len() == held.capacity() {
            return;
        }
        let mut len = (b - at).min(MOST_PIECE);
        loop {
            // SAFETY: reserving free address space; nothing is committed.
            let p = unsafe { mem::VirtualAlloc(at as *const c_void, len, mem::MEM_RESERVE, mem::PAGE_NOACCESS) };
            if !p.is_null() {
                held.push(p as usize);
                break;
            }
            if len <= PAGE {
                break;
            }
            len = (len / 2) & !(PAGE - 1);
        }
        at += len;
    }
}

/// The free parts `[base, end)` of the address space from 64 KiB to `top`, from below.
/// Allocates nothing.
struct FreeParts {
    at: usize,
    top: usize,
}

impl Iterator for FreeParts {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<(usize, usize)> {
        while self.at < self.top {
            let mut info = mem::MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a question about our own address space into a local structure.
            if unsafe { mem::VirtualQuery(self.at as *const c_void, &mut info, size_of::<mem::MEMORY_BASIC_INFORMATION>()) } == 0 {
                break;
            }
            let (base, end) = (info.BaseAddress as usize, (info.BaseAddress as usize).saturating_add(info.RegionSize));
            if end <= self.at {
                break;
            }
            self.at = end;
            if info.State == mem::MEM_FREE {
                return Some((base, end));
            }
        }
        self.at = self.top;
        None
    }
}

/// Where the decoys of `sizes` go among the free parts `parts` (from below): the low one at the
/// start of the lowest part at least twice its size, the top one at the end of the highest part
/// at least twice its size. A part beside the target `[target, target + bytes)` takes none (once
/// the target is let go a decoy there would join its hole). 0 where no part fits a decoy.
pub(super) fn decoy_places(parts: impl IntoIterator<Item = (usize, usize)>, target: usize, bytes: usize, sizes: [usize; 2]) -> [usize; 2] {
    let (mut low, mut high) = (0, 0);
    for (base, end) in parts {
        let (from, to) = (base.next_multiple_of(PAGE), end & !(PAGE - 1));
        if end == target || base == target + bytes || to <= from {
            continue;
        }
        if low == 0 && sizes[0] != 0 && to - from >= 2 * sizes[0] {
            low = from;
        }
        if sizes[1] != 0 && to - from >= 2 * sizes[1] {
            high = to - sizes[1];
        }
    }
    // (Both in one part: the top one only clear of the other.)
    if low != 0 && high != 0 && high < low + sizes[0] {
        high = 0;
    }
    [low, high]
}

/// The decoys a window steering a heap of `bytes` leaves free, low and at the top: at most half
/// and a quarter of the heap, so that its view fits in neither.
pub(super) fn decoy_sizes(bytes: usize) -> [usize; 2] {
    [MOST_DECOY.min(bytes / 2) & !(PAGE - 1), MOST_TOP_DECOY.min(bytes / 4) & !(PAGE - 1)]
}

/// Reserves every free part from 64 KiB to `top` but the two decoys; their addresses.
/// Allocates nothing.
fn fill(top: usize, target: usize, bytes: usize, sizes: [usize; 2], held: &mut Vec<usize>) -> [usize; 2] {
    let places = decoy_places(FreeParts { at: PAGE, top }, target, bytes, sizes);
    let holes = [(places[0], sizes[0]), (places[1], sizes[1])];
    for (base, end) in (FreeParts { at: PAGE, top }) {
        if held.len() == held.capacity() {
            break;
        }
        let mut from = base;
        for (at, len) in holes {
            if at != 0 && at >= from && at < end {
                reserve(from, at, held);
                from = at + len;
            }
        }
        reserve(from, end, held);
    }
    places
}

/// The heaps a region of `bytes` is made of, as (offset, bytes) from its start, in order: each of
/// `piece` bytes (cut to the tile, at least one), the last what is left; where that is less than
/// half a piece it goes to the heap before it. `bytes` is rounded up to the tile.
pub(super) fn pieces(bytes: usize, piece: usize) -> Vec<(usize, usize)> {
    let bytes = bytes.max(1).next_multiple_of(TILE);
    let piece = (piece & !(TILE - 1)).max(TILE);
    let mut all: Vec<(usize, usize)> = (0..bytes).step_by(piece).map(|offset| (offset, piece.min(bytes - offset))).collect();
    if all.len() > 1
        && let Some(&(_, rest)) = all.last()
        && rest < piece / 2
    {
        all.pop();
        if let Some(before) = all.last_mut() {
            before.1 += rest;
        }
    }
    all
}

/// A GPU upload heap of `bytes` for buffers alone; `CreateHeap` makes its CPU view.
pub(super) fn upload_heap(device: &ID3D12Device, bytes: usize) -> windows::core::Result<ID3D12Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes as u64,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation; the description outlives the call.
    unsafe { device.CreateHeap(&desc, &mut heap)? };
    heap.ok_or_else(windows::core::Error::empty)
}

/// A buffer placed over all `bytes` of `heap`, mapped (nothing read), and where `Map` put its CPU
/// view: the heap's own.
pub(super) fn placed_view(device: &ID3D12Device, heap: &ID3D12Heap, bytes: usize) -> windows::core::Result<(ID3D12Resource, usize)> {
    let desc = buffer_desc(bytes as u64);
    let mut placed: Option<ID3D12Resource> = None;
    let mut p: *mut c_void = std::ptr::null_mut();
    // SAFETY: plain creation over a live heap; `Map` writes `p`.
    unsafe {
        device.CreatePlacedResource(heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut placed)?;
        let placed = placed.ok_or_else(windows::core::Error::empty)?;
        placed.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut p))?;
        Ok((placed, p as usize))
    }
}

/// Whether the system shows memory committed from exactly `at`, the start of its allocation, for
/// `bytes` or more. Allocates nothing.
fn view_at(at: usize, bytes: usize) -> bool {
    let mut info = mem::MEMORY_BASIC_INFORMATION::default();
    // SAFETY: a question about our own address space into a local structure.
    let asked = unsafe { mem::VirtualQuery(at as *const c_void, &mut info, size_of::<mem::MEMORY_BASIC_INFORMATION>()) } != 0;
    asked && info.AllocationBase as usize == at && info.BaseAddress as usize == at && info.State == mem::MEM_COMMIT && info.RegionSize >= bytes
}

/// Cuts the placeholder over the region at `at` into one per heap of `pieces`; on a refusal all
/// placeholders are let go and the error comes back. Allocates nothing.
fn split(at: usize, pieces: &[(usize, usize)]) -> Result<(), std::io::Error> {
    for (k, &(offset, bytes)) in pieces.iter().enumerate().take(pieces.len().saturating_sub(1)) {
        // SAFETY: our own placeholder, cut at the start of what is left of it.
        let cut = unsafe { mem::VirtualFree((at + offset) as *mut c_void, bytes, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER) };
        if cut == 0 {
            let error = std::io::Error::last_os_error();
            for &(offset, _) in &pieces[..=k] {
                // SAFETY: our own placeholders, whole: those cut off and what is left.
                unsafe { mem::VirtualFree((at + offset) as *mut c_void, 0, mem::MEM_RELEASE) };
            }
            return Err(error);
        }
    }
    Ok(())
}

/// The first address from `from` on `align` where `size` bytes fit inside one free part of
/// `parts` (start, end; in address order) and end by `highest` (inclusive).
pub(super) fn first_fit(parts: impl IntoIterator<Item = (usize, usize)>, from: usize, highest: usize, size: usize, align: usize) -> Option<usize> {
    let limit = highest.saturating_add(1);
    parts.into_iter().find_map(|(base, end)| {
        let end = end.min(limit);
        let at = base.max(from).checked_add(align - 1)? & !(align - 1);
        (at < end && end - at >= size).then_some(at)
    })
}

/// A placeholder of `bytes` at the first room on `align` (a power of two) in `[lowest,
/// highest]`, found by our own walk as `xmem`'s own search finds the title's places (the
/// system's search with address requirements once held the address-space lock for 27 s); 0
/// where there is none (tried 4 times, as a place may be taken between the walk and the call).
/// Allocates nothing.
fn placeholder(lowest: usize, highest: usize, bytes: usize, align: usize) -> usize {
    let mut from = lowest;
    for _ in 0..4 {
        let Some(at) = first_fit(FreeParts { at: from, top: highest.saturating_add(1) }, from, highest, bytes, align) else {
            return 0;
        };
        // SAFETY: a fresh placeholder over free address space the walk just found; the system
        // refuses it if it was taken since.
        let got = unsafe {
            mem::VirtualAlloc2(std::ptr::null_mut(), at as *const c_void, bytes, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
        } as usize;
        if got == at {
            return at;
        }
        from = at + align;
    }
    0
}

/// Makes a region of at least `size` bytes out of GPU upload heaps of `piece` bytes ([`pieces`])
/// whose CPU views the driver makes back to back from an address in `[lowest, highest]` on
/// `align`:
/// - first window: the target is reserved as a placeholder ([`placeholder`]) and cut into one
///   placeholder per heap ([`split`]);
/// - per heap, in a window of its own under [`SPACE`]: every other free part of the address space
///   is reserved but two decoys ([`fill`]), the heap's placeholder is let go (the one hole its
///   view fits in), the heap is made, the system is asked whether the view lies exactly there,
///   and every reservation is let go;
/// - after the window a buffer is placed over the heap and mapped, and `Map` must give the place.
///
/// Inside a window nothing is logged or allocated. Any miss lets everything go: `Err`.
///
/// shortcut: threads that take address space outside [`SPACE`] during a window (the driver,
/// NGX, the heap's arenas) find only the decoys and the hole; one that takes the hole sends the
/// view elsewhere and the commit goes the PC's way (counted, said).
pub(super) fn steer(device: &ID3D12Device, size: usize, lowest: usize, highest: usize, align: usize, piece: usize) -> Result<Steered, Missed> {
    let bytes = size.max(1).next_multiple_of(GRAIN);
    let align = align.max(GRAIN).next_power_of_two();
    let pieces = pieces(bytes, piece);
    let top = top_address();
    let lowest = lowest.next_multiple_of(PAGE);
    let highest = (highest.min(top).saturating_add(1) & !0xfff).saturating_sub(1);
    let mut held: Vec<usize> = Vec::with_capacity(MOST_HELD);
    let mut heaps: Vec<Heap> = Vec::with_capacity(pieces.len());
    let mut phases = Phases::default();
    let (mut target, mut decoys, mut most_held) = (0, [0; 2], 0);
    for (k, &(offset, len)) in pieces.iter().enumerate() {
        let sizes = decoy_sizes(len);
        held.clear();

        // The window.
        let space = SPACE.lock().unwrap_or_else(|e| e.into_inner());
        let began = Instant::now();
        if k == 0 {
            target = placeholder(lowest, highest, bytes, align);
            let cut = if target == 0 { Err(std::io::Error::last_os_error()) } else { split(target, &pieces) };
            if let Err(error) = cut {
                phases.add(micros(began, Instant::now()), 0, 0, 0);
                drop(space);
                let fault = if target == 0 { Fault::NoRoom(error) } else { Fault::Split(error) };
                return Err(Missed { bytes, target, heap: 0, heaps: pieces.len(), got: 0, fault, held: 0, phases });
            }
        }
        let place = target + offset;
        decoys = fill(top, place, len, sizes, &mut held);
        // SAFETY: our own placeholder, whole: the hole the heap's view is to take.
        unsafe { mem::VirtualFree(place as *mut c_void, 0, mem::MEM_RELEASE) };
        let reserved = Instant::now();
        let heap = upload_heap(device, len);
        let created = Instant::now();
        let seen = heap.is_ok() && view_at(place, len);
        for &h in &held {
            // SAFETY: our own reservations, whole.
            unsafe { mem::VirtualFree(h as *mut c_void, 0, mem::MEM_RELEASE) };
        }
        let released = Instant::now();
        drop(space);
        // The view lies where it lies since `CreateHeap`; `Map`, the slow part, needs no window.
        let made = heap.and_then(|heap| placed_view(device, &heap, len).map(|(placed, view)| Heap { placed, heap, view, offset, bytes: len }));
        let mapped = Instant::now();
        phases.add(micros(began, reserved), micros(reserved, created), micros(created, released), micros(released, mapped));
        most_held = most_held.max(held.len());

        let (got, fault) = match made {
            Ok(heap) if seen && heap.view == place => {
                heaps.push(heap);
                continue;
            }
            // (The heap goes here, and its view with it.)
            Ok(heap) => (heap.view, if heap.view == place { Fault::Unseen } else { Fault::Elsewhere }),
            Err(e) => (0, Fault::Host(e)),
        };
        drop(heaps);
        for &(offset, _) in &pieces[k + 1..] {
            // SAFETY: our own placeholders, whole: the places not taken yet.
            unsafe { mem::VirtualFree((target + offset) as *mut c_void, 0, mem::MEM_RELEASE) };
        }
        return Err(Missed { bytes, target: place, heap: k, heaps: pieces.len(), got, fault, held: most_held, phases });
    }
    Ok(Steered { heaps, at: target, bytes, decoys, held: most_held, phases })
}
