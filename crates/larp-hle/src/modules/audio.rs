//! The console's audio hardware (`AcpHal.dll`):
//!
//! * the APU heap: host memory with 32-bit device addresses;
//! * SHAPE context arrays allocated from it;
//! * the audio coprocessor's command and message queues, where every
//!   command completes at once and is acknowledged as the hardware would;
//! * the XMA decoder: enabled XMA contexts are decoded on a thread of ours
//!   into their output rings, like the hardware does.
//!
//! SHAPE's other units (rate conversion, EQ, filters, mixing through
//! flowgraphs) are not emulated, so voices that need them stay silent.
//! Mixed audio leaves through the host's WASAPI, which titles and
//! middleware reach through COM like on PC. fmod's console build sets up
//! the coprocessor inside `System_Create` and waits there for its first
//! command to be acknowledged; the title uses only XMA contexts.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

/// Measures how long `Sleep(1)` takes in diagnostics builds (1 ms vs 15.6 ms).
#[cfg(feature = "diagnostics")]
pub fn timing_probe() {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    let _ = std::thread::Builder::new().name("larp timing probe".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let at = Instant::now();
            // SAFETY: plain wait.
            unsafe { windows_sys::Win32::System::Threading::Sleep(1) };
            let ms = at.elapsed().as_secs_f32() * 1000.0;
            tracing::trace!(ms, "Sleep(1): took");
        }
    });
}

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// The APU heap.

struct Block {
    size: usize,
    apu: u32,
    layout: Layout,
    /// From the non-cached heap (`APU_ALLOC_NONCACHED`).
    non_cached: bool,
}

struct Heap {
    /// By host address.
    blocks: BTreeMap<usize, Block>,
    /// Host address by device address.
    by_apu: BTreeMap<u32, usize>,
    /// Free device address ranges, start to end, merged with neighbours.
    free: BTreeMap<u32, u32>,
    /// Set by `ApuCreateHeap` or the first allocation: the heap exists.
    created: bool,
    /// The cached and non-cached sizes `ApuCreateHeap` was given (0 for a
    /// heap made by the first allocation).
    sizes: [u32; 2],
}

static HEAP: Mutex<Heap> = Mutex::new(Heap {
    blocks: BTreeMap::new(),
    by_apu: BTreeMap::new(),
    free: BTreeMap::new(),
    created: false,
    sizes: [0; 2],
});

/// Device addresses start above 0, which means "none" to titles.
const APU_BASE: u32 = 0x0001_0000;

impl Heap {
    /// First fit in the free ranges.
    fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        if self.free.is_empty() && !self.created {
            self.free.insert(APU_BASE, u32::MAX);
        }
        self.created = true;
        let (start, end, apu) = self.free.iter().find_map(|(&start, &end)| {
            let apu = start.checked_next_multiple_of(align)?;
            (apu.checked_add(size)? <= end).then_some((start, end, apu))
        })?;
        self.free.remove(&start);
        if start < apu {
            self.free.insert(start, apu);
        }
        if apu + size < end {
            self.free.insert(apu + size, end);
        }
        Some(apu)
    }

    fn give_back(&mut self, mut start: u32, mut end: u32) {
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        if let Some(after_end) = self.free.remove(&end) {
            end = after_end;
        }
        self.free.insert(start, end);
    }
}

/// Why the APU heap could not give a block.
#[derive(Debug)]
enum HeapRefusal {
    /// No free device-address range fits the request.
    NoDeviceRange { size: usize, align: usize },
    /// The host allocator returned null for the block.
    HostAllocator { len_bytes: usize },
}

impl HeapRefusal {
    /// Reports the refusal. Called with no lock held: a host refusal is
    /// written to `crashes.log`, so its cause is on record if the title fails
    /// after it.
    fn report(&self) {
        match *self {
            Self::NoDeviceRange { size, align } => tracing::warn!(
                size,
                align,
                "no free APU device-address range fits the request"
            ),
            Self::HostAllocator { len_bytes } => tracing::warn!(
                len_bytes,
                "host allocator refused APU heap allocation"
            ),
        }
    }
}

/// Zeroed host memory and its device address.
fn heap_alloc(size: usize, align: usize, non_cached: bool) -> Result<(*mut u8, u32), HeapRefusal> {
    let mut heap = lock(&HEAP);
    let fit = Layout::from_size_align(size.max(1), align.max(16))
        .ok()
        .and_then(|layout| {
            let apu = heap.take(u32::try_from(layout.size()).ok()?, align as u32)?;
            Some((layout, apu))
        });
    let Some((layout, apu)) = fit else {
        return Err(HeapRefusal::NoDeviceRange { size, align });
    };
    // SAFETY: non-zero size.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        heap.give_back(apu, apu + layout.size() as u32);
        return Err(HeapRefusal::HostAllocator {
            len_bytes: layout.size(),
        });
    }
    heap.blocks
        .insert(ptr as usize, Block { size, apu, layout, non_cached });
    heap.by_apu.insert(apu, ptr as usize);
    // The big ones are named in the log: they are the title's audio memory
    // given out of our allocator, which the memory line counts as ours.
    if size >= 32 << 20 {
        tracing::info!(mb = size >> 20, at = ?ptr, "audio memory for the title from our allocator");
    }
    Ok((ptr, apu))
}

fn heap_free(ptr: *mut u8) {
    let mut heap = lock(&HEAP);
    let Some(block) = heap.blocks.remove(&(ptr as usize)) else {
        return;
    };
    heap.by_apu.remove(&block.apu);
    heap.give_back(block.apu, block.apu + block.layout.size() as u32);
    drop(heap);
    // SAFETY: allocated by `heap_alloc` with this layout.
    unsafe { std::alloc::dealloc(ptr, block.layout) };
}

/// Sizes the heap once, before anything is allocated from it. The console
/// reserves both parts up front; we allocate per block, so the sizes only
/// decide whether the call is valid.
// shortcut: the cached and non-cached sizes are not enforced as limits;
// enforce them if a title relies on running out.
pub extern "system" fn ApuCreateHeap(cached: u32, non_cached: u32) -> HRESULT {
    const ALREADY_ALLOCATED: HRESULT = 0x8ACA_0001_u32 as i32;
    if cached == 0 {
        return E_INVALIDARG;
    }
    let mut heap = lock(&HEAP);
    if heap.created {
        return ALREADY_ALLOCATED;
    }
    heap.created = true;
    heap.sizes = [cached, non_cached];
    heap.free.insert(APU_BASE, u32::MAX);
    S_OK
}

/// The host address of a device address, null outside the heap.
pub extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    heap_unmap(apu).map_or(std::ptr::null_mut(), |p| p.cast())
}

/// The device address of any byte of a heap block, 0 elsewhere.
fn heap_map(ptr: usize) -> u32 {
    let heap = lock(&HEAP);
    match heap.blocks.range(..=ptr).next_back() {
        Some((&start, block)) if ptr < start + block.size.max(1) => {
            block.apu + (ptr - start) as u32
        }
        _ => 0,
    }
}

/// The host address of a device address, if a heap block holds it.
fn heap_unmap(apu: u32) -> Option<*mut u8> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    (apu < start.saturating_add(block.size.max(1) as u32))
        .then(|| (host + (apu - start) as usize) as *mut u8)
}

/// `len` bytes of title memory at a device address, if one heap block holds
/// them all.
fn heap_bytes<'a>(apu: u32, len: usize) -> Option<&'a mut [u8]> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let offset = (apu - start) as usize;
    (offset + len <= heap.blocks[&host].size)
        // SAFETY: inside a live heap block, which the title and the audio
        // hardware share like on the console.
        .then(|| unsafe { std::slice::from_raw_parts_mut((host + offset) as *mut u8, len) })
}

pub extern "system" fn ApuAlloc(
    out: *mut *mut c_void,
    apu: *mut u32,
    size: u32,
    align: u32,
    flags: u32,
) -> HRESULT {
    if out.is_null() || size == 0 || align < 4 || !align.is_power_of_two() {
        return E_INVALIDARG;
    }
    const NON_CACHED: u32 = 2;
    let (ptr, address) = match heap_alloc(size as usize, align as usize, flags & NON_CACHED != 0) {
        Ok(block) => block,
        Err(refusal) => {
            refusal.report();
            return E_OUTOFMEMORY;
        }
    };
    // SAFETY: checked non-null; optional out parameter checked below.
    unsafe {
        out.write(ptr.cast());
        if !apu.is_null() {
            apu.write(address);
        }
    }
    S_OK
}

/// `ApuHeapState`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApuHeapState {
    pub bytes_free: u32,
    pub bytes_allocated: u32,
    pub bytes_lost: u32,
    pub largest_free_block: u32,
    pub allocations: u32,
}

/// `ApuHeapGetState(state out, APU_ALLOC_CACHED or _NONCACHED)`: what the
/// title allocated from that heap; free is what is left of the size it
/// created the heap with (nothing for a heap made by the first
/// allocation), lost what blocks were rounded up by.
// shortcut: blocks are separate host allocations, so the free space is one
// block, as large as all of it.
pub extern "system" fn ApuHeapGetState(state: *mut ApuHeapState, flags: u32) -> HRESULT {
    const NOT_ALLOCATED: HRESULT = 0x8ACA_0002_u32 as i32;
    let non_cached = match flags {
        1 => false,
        2 => true,
        _ => return E_INVALIDARG,
    };
    if state.is_null() {
        return E_INVALIDARG;
    }
    let heap = lock(&HEAP);
    if !heap.created {
        return NOT_ALLOCATED;
    }
    let mut s = ApuHeapState::default();
    let mut used = 0u64;
    for block in heap.blocks.values().filter(|b| b.non_cached == non_cached) {
        s.allocations += 1;
        s.bytes_allocated = s.bytes_allocated.saturating_add(block.size as u32);
        s.bytes_lost = s.bytes_lost.saturating_add((block.layout.size() - block.size) as u32);
        used += block.layout.size() as u64;
    }
    s.bytes_free = u64::from(heap.sizes[usize::from(non_cached)]).saturating_sub(used) as u32;
    s.largest_free_block = s.bytes_free;
    // SAFETY: checked non-null.
    unsafe { state.write(s) };
    S_OK
}

pub extern "system" fn ApuFree(ptr: *mut c_void) {
    heap_free(ptr.cast());
}

pub extern "system" fn ApuMapVirtualAddress(ptr: *const c_void) -> u32 {
    heap_map(ptr as usize)
}

pub extern "system" fn ApuIsVirtualAddressValid(ptr: *const c_void, align: u32) -> bool {
    let apu = heap_map(ptr as usize);
    apu != 0 && (align == 0 || apu.is_multiple_of(align))
}

// SHAPE context arrays.

/// Six counts (rate conversion, EQ/compression, filter/volume, DMA, XMA,
/// PCM), then the six arrays and their device addresses.
#[repr(C, packed)]
pub struct ShapeContexts {
    counts: [u32; 6],
    arrays: [*mut c_void; 6],
    apu: [u32; 6],
}

/// Bytes per context: rate conversion, DMA and XMA as fmod clears them;
/// the others (not seen yet) get a generous upper bound.
const CONTEXT_BYTES: [usize; 6] = [32, 256, 256, 16, 64, 256];

static CONTEXTS: Mutex<Option<[usize; 6]>> = Mutex::new(None);

pub extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut ShapeContexts) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let mut allocated = lock(&CONTEXTS);
    if allocated.is_some() {
        return E_FAIL;
    }
    // SAFETY: the title passes its request; packed fields are copied out.
    let counts = unsafe { std::ptr::addr_of!((*contexts).counts).read_unaligned() };
    let mut arrays: [*mut c_void; 6] = [std::ptr::null_mut(); 6];
    let mut addresses = [0u32; 6];
    for i in 0..6 {
        if counts[i] == 0 {
            continue;
        }
        let (ptr, apu) = match heap_alloc(counts[i] as usize * CONTEXT_BYTES[i], 256, false) {
            Ok(block) => block,
            Err(refusal) => {
                arrays.iter().for_each(|&p| heap_free(p.cast()));
                drop(allocated);
                refusal.report();
                return E_OUTOFMEMORY;
            }
        };
        (arrays[i], addresses[i]) = (ptr.cast(), apu);
    }
    // SAFETY: as above.
    unsafe {
        std::ptr::addr_of_mut!((*contexts).arrays).write_unaligned(arrays);
        std::ptr::addr_of_mut!((*contexts).apu).write_unaligned(addresses);
    }
    *allocated = Some(arrays.map(|p| p as usize));
    let mut xma = XMA.write().unwrap_or_else(|e| e.into_inner());
    xma.array = arrays[4] as usize;
    xma.slots = (0..counts[4]).map(|_| Slot { voice: Mutex::new(None), ring: Mutex::new(Taken::default()) }).collect();
    S_OK
}

pub extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    match lock(&CONTEXTS).take() {
        Some(arrays) => {
            *XMA.write().unwrap_or_else(|e| e.into_inner()) = Xma::EMPTY;
            lock(&CARRIES).kept.clear();
            arrays.iter().for_each(|&p| heap_free(p as *mut u8));
            S_OK
        }
        None => E_FAIL,
    }
}

// The XMA decoder.
//
// An XMA context (16 words in the shared context array) names up to two
// input buffers of 2 KiB packets, a ring of 256-byte output blocks the
// hardware fills with 16-bit PCM, and the read offset the title advances
// by command. Words and bit fields, as titles write them:
// 0: input 0 size in packets (0-11), loop count (12-19, 255 forever),
//    valid inputs (20-21), output size in blocks (22-26), write block
//    (27-31, hardware);
// 1: input 1 size (0-11), loop end subframe (12-13), loop start subframes
//    to skip (17-19), subframes to skip at the start (24-26), sample rate
//    (27-28: 24, 32, 44.1, 48 kHz), stereo (29), output writable (31);
// 2: read position in bits (0-25), error status (26-30), error (31);
// 3: loop start in bits (0-25); 4: loop end in bits (0-25), current input
//    (31); 5, 6: input addresses; 7: output address; 8: overlap buffer;
//    9: read block (0-4).
// Titles read back only the write block, "writable" and the read block,
// and take whatever lies between read and write.
// Locks. The title sends its commands from its time-critical mixer thread,
// and on the console none of them waits for the decoder, which is
// hardware. Here the decoder is a thread of ordinary priority, and a lock
// it holds while it is preempted holds the mixer for as long (a waiter's
// priority is not passed on to the holder). So a context has two locks,
// each held over no more than it guards:
// - `ring`, over the ring's words that both sides write: the read block
//   and "writable" (set) by the read command, the write block and
//   "writable" (cleared) by the decoder. The decoder takes it once a
//   block, when the block's samples are in place, for those words alone.
//   A read command takes no other lock, so it never waits for decoding.
// - `voice`, over the decoding state. The decoder holds it for one output
//   block and then goes on to the next context (`Xma::pump`), so enabling
//   or disabling a context waits for one block's decoding at most, and
//   when many rings are empty at once (after a load) every voice has its
//   first block before any has its second.
// Where both are held, `voice` is taken first. The write block, and
// "writable" cleared, move only under both: the decoder's pass, or a read
// command that found `voice` free (`LARP_AUDIO_BUFFER_MS` below).
//
// Keeping the rings full (ported from DropItLikeItsHot, where it fixed the
// crackling at low frame rates). The title mixes a 5.3 ms block at a time
// and takes what its rings hold; a ring not refilled in time is a voice
// that drops out for a block, heard as a crackle. At 15-30 fps with long
// hitches every core is busy, and a decoder of ordinary priority is set
// aside. The switches, read once:
// - `LARP_AUDIO_PRIORITY` (on; `=0` off): the decoding thread runs time
//   critical and joins the "Pro Audio" multimedia class (MMCSS), as the
//   host's own audio threads do.
// - `LARP_AUDIO_BUFFER_MS=<ms>` (60; `0` off; at most 500): each voice
//   keeps this much PCM decoded ahead of its ring, and a read command
//   refills the ring from it at once on the title's thread (copies only;
//   when the decoder holds the voice, the read command does not wait).
//   The context's input words move that much earlier than its output, as
//   on hardware with a deeper ring.
// - `LARP_XMA_HOLD_MS=<ms>` (50; `0` off; at most 1000): when both inputs
//   run dry, wait this long for the title to refill one before the tail
//   goes out padded and the decoder restarts cold. The error status is set
//   at once either way.
// - `LARP_XMA_REFILL` (on; `=0` off): a voice whose input ran out goes on
//   when the title makes an input valid again while the context stays
//   enabled, from a cold decoder; off, it stays silent until re-enabled.
// - `LARP_XMA_CARRY` (on; `=0` off; DropItLikeItsHot 4da900355/1fa25c727):
//   a frame that runs past the end of its input buffer is read on into the
//   next input when that input's headers go on with it, and decoded whole,
//   as one buffer of the stream would be (`xma::read_frame_across`). It was
//   dropped: 512 samples (10.7 ms at 48 kHz) missing at a buffer edge, a
//   click. Not for looping voices, nor across another stream, a packet skip
//   past the end or a seek (counted, then read as before). A frame pending
//   when both inputs ran dry waits with the decoder: read on if the title
//   refills while the decoder keeps its state (the hold, or the overlap
//   buffer below), let go when the tail is flushed.
// - `LARP_XMA_KEEP_DRY=1` (off): a voice dry in the middle of such a frame
//   is held past `LARP_XMA_HOLD_MS`, until refilled or disabled.
//   cond.: that the hardware waits so is inferred, not documented.
// - `LARP_AUDIO_GAIN=<0.25..4>` (1: unchanged): every voice we decode (XMA
//   here, Opus and converted PCM in `apu.rs`) is scaled, peaks past 0.75 of
//   full scale bent softly toward it ([`apply_gain`]) so a boost does not
//   clip harshly.
//   shortcut: the title mixes the voices itself and writes the mix to the
//   host's spatial audio stream, which the layer does not touch, so this is
//   the voices' level, not the mix's: many loud voices boosted together can
//   still reach full scale in the mix. Hooking the host stream's buffers
//   would be the upgrade.
// - `LARP_AUDIO_REVERB=0` (on): the title's reverb (the DSP's wet-only
//   convolutions, `dsp.rs`) puts out silence; the dry sound is unchanged.
//
// The overlap buffer (word 8) is how one voice's consecutive contexts go
// on from each other: the title copies it from one to the next. A context
// with one keeps what its decoder carries when its input runs out, instead
// of flushing it into the output; a context enabled with one written so
// goes on from it, so the seam is not decoded from a cold state.
//
// The title sizes the buffer for the hardware's own state, which need not
// hold our decoder's carry (half a frame per channel, about 1 KiB stereo):
// writing it all ran past the buffer into the title's memory (a 1.2.2 bug,
// larpcity 29ba7abf8), or did not fit the buffer's heap block and was lost.
// So the carry itself stays with us, and the buffer holds only a small
// marker naming it (`CARRY_MARK_BYTES`): whether the title passes the
// buffer's address on or copies its bytes, the marker reaches the next
// context.
// shortcut: a voice that ends on a context with an overlap buffer loses
// its last half frame (5 ms at 48 kHz), which the next context would have
// added to.

use larp_formats::xma;

struct Tuning {
    priority: bool,
    lead_ms: u32,
    hold_ms: u32,
    refill: bool,
    seams: Seams,
    /// `LARP_AUDIO_GAIN`; `None` at 1 (samples untouched).
    gain: Option<f32>,
    /// `LARP_XMA_PAD_END`.
    pad_end: bool,
    reverb: bool,
}

/// A switch that is on unless set to `0`.
fn on_unless_0(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// `LARP_AUDIO_GAIN`'s value: 1 when unset or not a number, else within 0.25..=4.
fn parse_gain(value: Option<&str>) -> f32 {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|g| g.is_finite())
        .map_or(1.0, |g| g.clamp(0.25, 4.0))
}

/// `x` (full scale 1) times `gain`; past 0.75 of full scale the result bends
/// smoothly toward full scale (tanh, slope 1 at the bend), never past it.
pub(crate) fn apply_gain(x: f32, gain: f32) -> f32 {
    const KNEE: f32 = 0.75;
    let y = x * gain;
    let a = y.abs();
    if a <= KNEE {
        return y;
    }
    (KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh()).copysign(y)
}

/// `LARP_AUDIO_GAIN`, `None` when it leaves the samples as they are.
pub(crate) fn output_gain() -> Option<f32> {
    tuning().gain
}

/// `LARP_AUDIO_REVERB`: false when the title's reverb is turned off.
pub(crate) fn reverb() -> bool {
    tuning().reverb
}

/// Milliseconds from a switch: `default` when unset or not a number, at most `max`.
fn parse_ms(value: Option<&str>, default: u32, max: u32) -> u32 {
    value.and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(default).min(max)
}

fn tuning() -> &'static Tuning {
    static TUNING: OnceLock<Tuning> = OnceLock::new();
    TUNING.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let tuning = Tuning {
            priority: on_unless_0(var("LARP_AUDIO_PRIORITY").as_deref()),
            lead_ms: parse_ms(var("LARP_AUDIO_BUFFER_MS").as_deref(), 60, 500),
            hold_ms: parse_ms(var("LARP_XMA_HOLD_MS").as_deref(), 50, 1000),
            refill: on_unless_0(var("LARP_XMA_REFILL").as_deref()),
            seams: Seams {
                carry: on_unless_0(var("LARP_XMA_CARRY").as_deref()),
                keep_dry: var("LARP_XMA_KEEP_DRY").is_some_and(|v| v.trim() == "1"),
            },
            gain: Some(parse_gain(var("LARP_AUDIO_GAIN").as_deref())).filter(|&g| g != 1.0),
            pad_end: var("LARP_XMA_PAD_END").is_some_and(|v| v.trim() == "1"),
            reverb: on_unless_0(var("LARP_AUDIO_REVERB").as_deref()),
        };
        tracing::info!(
            priority = tuning.priority,
            buffer_ms = tuning.lead_ms,
            hold_ms = tuning.hold_ms,
            refill = tuning.refill,
            carry = tuning.seams.carry,
            keep_dry = tuning.seams.keep_dry,
            gain = tuning.gain.unwrap_or(1.0),
            reverb = tuning.reverb,
            pad_end = tuning.pad_end,
            "audio switches (LARP_AUDIO_PRIORITY, LARP_AUDIO_BUFFER_MS, LARP_XMA_HOLD_MS, LARP_XMA_REFILL, \
             LARP_XMA_CARRY, LARP_XMA_KEEP_DRY, LARP_AUDIO_GAIN, LARP_AUDIO_REVERB, LARP_XMA_PAD_END)"
        );
        tuning
    })
}

/// Samples per channel in `ms` at the context's sample rate.
fn lead_samples(context: Context, ms: u32) -> usize {
    const RATES: [usize; 4] = [24_000, 32_000, 44_100, 48_000];
    RATES[context.field(1, 27, 2) as usize] * ms as usize / 1000
}

/// Raises the calling thread for audio (`LARP_AUDIO_PRIORITY`): time
/// critical, then the "Pro Audio" multimedia class. What took effect.
#[cfg(windows)]
fn raise_for_audio() -> &'static str {
    use windows_sys::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    let name: Vec<u16> = "Pro Audio".encode_utf16().chain([0]).collect();
    let mut index = 0u32;
    // SAFETY: settings of the calling thread; `name` is NUL-terminated and
    // outlives the call. The class handle lives as long as the thread.
    let (critical, mmcss) = unsafe {
        (
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) != 0,
            !AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index).is_null(),
        )
    };
    match (mmcss, critical) {
        (true, _) => "Pro Audio (MMCSS)",
        (false, true) => "time critical (MMCSS refused)",
        (false, false) => "normal (raising refused)",
    }
}

#[cfg(not(windows))]
fn raise_for_audio() -> &'static str {
    "normal"
}

const ENABLE_XMA: u32 = 5;
const ENABLE_XMAS: u32 = 6;
const DISABLE_XMA: u32 = 7;
const DISABLE_XMAS: u32 = 8;
const ADVANCE_XMA_READ: u32 = 18;

const BLOCK_BYTES: usize = 256;
const SAMPLES_PER_BLOCK: usize = BLOCK_BYTES / 2;
/// Error status: the input ran out.
const INPUT_INVALID: u32 = 4;

/// The marker in an overlap buffer: a tag, the channel count, three bytes
/// unused, then the key of the carry we keep for it (larpcity 29ba7abf8).
const CARRY_TAG: [u8; 4] = *b"VXO2";
const CARRY_MARK_BYTES: usize = 16;
/// Carries kept at most; past this the oldest go (a voice that never went
/// on from its buffer).
const CARRIES_KEPT: usize = 1024;

/// The carries named by overlap-buffer markers, by key; keys only grow, so
/// the first is the oldest.
struct Carries {
    next: u64,
    kept: BTreeMap<u64, xma::Carry>,
}

static CARRIES: Mutex<Carries> = Mutex::new(Carries { next: 1, kept: BTreeMap::new() });

/// The key a marker names, if `bytes` hold one for `channels`.
fn carry_mark(bytes: &[u8], channels: usize) -> Option<u64> {
    (bytes[..4] == CARRY_TAG && usize::from(bytes[4]) == channels)
        .then(|| u64::from_le_bytes(bytes[8..16].try_into().unwrap()))
}

/// Keeps what `decoder` carries for the context's overlap buffer: whether
/// it was kept (there is a buffer, in the heap, with room for the marker).
fn save_carry(context: Context, decoder: &xma::Decoder) -> bool {
    let address = context.get(8);
    let channels = decoder.channels();
    if address == 0 {
        return false;
    }
    let Some(out) = heap_bytes(address, CARRY_MARK_BYTES) else {
        return false;
    };
    let mut carries = lock(&CARRIES);
    // A marker already there names a carry nobody went on from: replaced.
    if let Some(old) = carry_mark(out, channels) {
        carries.kept.remove(&old);
    }
    let key = carries.next;
    carries.next += 1;
    carries.kept.insert(key, decoder.carry());
    while carries.kept.len() > CARRIES_KEPT {
        carries.kept.pop_first();
    }
    out[..4].copy_from_slice(&CARRY_TAG);
    out[4] = channels as u8;
    out[5..8].fill(0);
    out[8..16].copy_from_slice(&key.to_le_bytes());
    true
}

/// A decoder that goes on from the carry the context's overlap buffer
/// names, if a context of the same channels kept one there; the marker is
/// cleared and the carry dropped, so a buffer is gone on from once.
fn resume_carry(context: Context, channels: usize, rate: u32) -> Option<xma::Decoder> {
    let address = context.get(8);
    if address == 0 {
        return None;
    }
    let bytes = heap_bytes(address, CARRY_MARK_BYTES)?;
    let key = carry_mark(bytes, channels)?;
    bytes[..4].fill(0);
    let carry = lock(&CARRIES).kept.remove(&key)?;
    let mut decoder = xma::Decoder::new(channels, rate);
    decoder.resume(&carry).then_some(decoder)
}

/// The context's sample rate (word 1, bits 27-28).
fn rate(context: Context) -> u32 {
    const RATES: [u32; 4] = [24_000, 32_000, 44_100, 48_000];
    RATES[context.field(1, 27, 2) as usize]
}

struct Voice {
    decoder: Option<xma::Decoder>,
    pcm: VecDeque<i16>,
    /// Samples per channel still to drop (start or loop subframe skips).
    skip: usize,
    ended: bool,
    /// Both inputs ran out at this time and the tail is held back (`LARP_XMA_HOLD_MS`).
    dry_since: Option<Instant>,
    /// What the decoder carries is in the overlap buffer for this run-out of input.
    carried: bool,
    /// (`LARP_XMA_CARRY`) The head of a frame that ran past the end of the
    /// input it began in, read on at the start of the next input.
    head: Option<Head>,
    trace: Trace,
}

/// The head of a frame that runs past the end of its input buffer: that
/// buffer's packets from the frame's own on, and the frame's first bit in
/// them.
struct Head {
    packets: Vec<u8>,
    at: usize,
    /// The read position (word 2, bits 0-25) when the frame ran past the
    /// end. The next input goes on with the frame when it is read from its
    /// start (below 32: the other input, switched to) or from here still
    /// (the same input, refilled in place); another position is a seek.
    offset: u32,
}

/// How a voice's decoding goes on across the ends of its inputs.
#[derive(Clone, Copy)]
struct Seams {
    /// `LARP_XMA_CARRY`.
    carry: bool,
    /// `LARP_XMA_KEEP_DRY`.
    keep_dry: bool,
}

/// What happened at the ends of inputs since the start, counted with every
/// switch (the decoding thread's line, [`seam_counts_line`]).
mod seam {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
    /// Frames that ran past the end of their input.
    pub(super) const CROSSED: usize = 0;
    /// Of them, read on into the next input.
    pub(super) const CARRIED: usize = 1;
    /// Not read across: the next input did not go on with the frame.
    pub(super) const OTHER: usize = 2;
    /// ... the frame ran past the next input too.
    pub(super) const SHORT: usize = 3;
    /// ... a packet skip jumped past the end.
    pub(super) const SKIP: usize = 4;
    /// ... the voice loops.
    pub(super) const LOOPING: usize = 5;
    /// ... the decoder's tail was flushed at a dry spell.
    pub(super) const DRY: usize = 6;
    /// ... the next input was unreadable or read from elsewhere.
    pub(super) const LET_GO: usize = 7;
    /// Both inputs ran dry and one was refilled during `LARP_XMA_HOLD_MS`.
    pub(super) const HELD: usize = 8;
    /// ... the voice's input ended (the hold over).
    pub(super) const ENDED: usize = 9;
    /// ... an ended voice went on after a refill (`LARP_XMA_REFILL`).
    pub(super) const RESTARTED: usize = 10;

    pub(super) fn add(which: usize) {
        COUNTS[which].fetch_add(1, Relaxed);
    }

    pub(super) fn get() -> [u64; 11] {
        COUNTS.each_ref().map(|c| c.load(Relaxed))
    }
}

/// The [`seam`] counts, at most once a minute and only when they changed.
fn seam_counts_line() {
    static LAST: Mutex<Option<(Instant, [u64; 11])>> = Mutex::new(None);
    let mut last = lock(&LAST);
    if last.is_some_and(|(at, _)| at.elapsed().as_secs() < 60) {
        return;
    }
    let n = seam::get();
    if last.is_some_and(|(_, seen)| seen == n) || n.iter().all(|&c| c == 0) {
        return;
    }
    *last = Some((Instant::now(), n));
    tracing::info!(
        "XMA inputs since the start: {} frames ran past the end of their input, {} read on into the next \
         (LARP_XMA_CARRY); not read across: {} the next input did not go on with, {} ran past it too, {} packet \
         skip past the end, {} looping, {} at a dry spell, {} next input unreadable or read from elsewhere; inputs \
         ran dry and were refilled within LARP_XMA_HOLD_MS {} times, ended {} times, went on after ending {} times",
        n[seam::CROSSED],
        n[seam::CARRIED],
        n[seam::OTHER],
        n[seam::SHORT],
        n[seam::SKIP],
        n[seam::LOOPING],
        n[seam::DRY],
        n[seam::LET_GO],
        n[seam::HELD],
        n[seam::ENDED],
        n[seam::RESTARTED],
    );
}

/// What a voice did, for the debug log when it is disabled.
struct Trace {
    since: Instant,
    /// Samples per channel written to the ring.
    produced: usize,
    frames: u32,
    bad_frames: u32,
    /// The loudest sample written.
    peak: i16,
    /// Milliseconds after enabling when the input ran out.
    ended_ms: Option<u128>,
    /// TEMPORARY (phone audio): the stall line was written for this voice.
    stall_said: bool,
}

/// What the title took from a context's ring since it was enabled, for
/// the debug log: blocks (command 18), how often, and how often less than
/// the whole ring.
#[derive(Clone, Copy, Default)]
struct Taken {
    blocks: usize,
    takes: u32,
    partial_takes: u32,
}

/// A context's state on our side, under its two locks (the text above).
struct Slot {
    /// `Some` while the context is enabled.
    voice: Mutex<Option<Voice>>,
    /// Held over every write of the ring's shared words.
    ring: Mutex<Taken>,
}

struct Xma {
    /// Host address of the context array.
    array: usize,
    /// One entry per context.
    slots: Vec<Slot>,
}

impl Xma {
    const EMPTY: Xma = Xma {
        array: 0,
        slots: Vec::new(),
    };
}

/// `m`'s guard for a command of the title's; the wait is counted ([`count`]).
fn lock_for_command<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    let at = Instant::now();
    let guard = lock(m);
    count::waited(at.elapsed().as_micros() as u64);
    guard
}

/// What could grow over a long session, for the once-a-minute line
/// ([`minute_line`]; players heard crackling begin after 30-40 minutes and
/// grow). Totals since the start, and per-minute counts the line resets.
pub(crate) mod count {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Totals: enable and disable commands.
    pub(super) static ENABLES: AtomicU64 = AtomicU64::new(0);
    pub(super) static DISABLES: AtomicU64 = AtomicU64::new(0);
    /// Per minute: read commands; of them, those that left a ring empty while
    /// its context still had input (the title took all that was decoded:
    /// the voice drops out), and those that waited over 1 ms for the ring's
    /// lock, and the longest wait.
    pub(super) static READS: AtomicU64 = AtomicU64::new(0);
    pub(super) static DRAINED: AtomicU64 = AtomicU64::new(0);
    pub(super) static WAITS: AtomicU64 = AtomicU64::new(0);
    pub(super) static WAIT_US: AtomicU64 = AtomicU64::new(0);
    /// Per minute: decoding passes, their summed and longest time.
    pub(super) static PASSES: AtomicU64 = AtomicU64::new(0);
    pub(super) static PASS_SUM_US: AtomicU64 = AtomicU64::new(0);
    pub(super) static PASS_US: AtomicU64 = AtomicU64::new(0);
    /// Per minute: silence blocks written after a voice's end (`LARP_XMA_PAD_END`).
    pub(super) static PADDED: AtomicU64 = AtomicU64::new(0);

    pub(super) fn add(n: &AtomicU64) {
        n.fetch_add(1, Relaxed);
    }

    pub(super) fn waited(us: u64) {
        WAIT_US.fetch_max(us, Relaxed);
        if us > 1000 {
            add(&WAITS);
        }
    }

    pub(super) fn pass(us: u64) {
        add(&PASSES);
        PASS_SUM_US.fetch_add(us, Relaxed);
        PASS_US.fetch_max(us, Relaxed);
    }

    /// The per-minute counts, reset: reads, drained, waits, longest wait,
    /// passes, pass time summed, longest pass, padded.
    pub(super) fn take_minute() -> [u64; 8] {
        [&READS, &DRAINED, &WAITS, &WAIT_US, &PASSES, &PASS_SUM_US, &PASS_US, &PADDED].map(|n| n.swap(0, Relaxed))
    }

    pub(super) fn total(n: &AtomicU64) -> u64 {
        n.load(Relaxed)
    }

    /// Per minute: work our layer does on the title's own audio threads (on the console a
    /// coprocessor's), which its mixer waits for: calls, their summed and longest time.
    pub(crate) struct Timed([AtomicU64; 3]);

    impl Timed {
        pub(crate) const fn new() -> Timed {
            Timed([AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)])
        }

        pub(crate) fn add(&self, since: std::time::Instant) {
            let us = since.elapsed().as_micros() as u64;
            self.0[0].fetch_add(1, Relaxed);
            self.0[1].fetch_add(us, Relaxed);
            self.0[2].fetch_max(us, Relaxed);
        }

        /// Calls, summed us, longest us; reset.
        pub(super) fn take(&self) -> [u64; 3] {
            self.0.each_ref().map(|n| n.swap(0, Relaxed))
        }
    }

    /// Opus packets decoded (`apu.rs`) and DSP commands computed (`dsp.rs`), both where the
    /// title queues them.
    pub(crate) static OPUS: Timed = Timed::new();
    pub(crate) static DSP: Timed = Timed::new();
}

/// The voices as the minute line sees them ([`Xma::census`]).
#[derive(Debug, Default, PartialEq)]
struct Census {
    /// Contexts enabled now; of them, with the input used up, and of those
    /// drained and still enabled over 1 s after the end (the title waits for
    /// samples it never gets: its voice never finishes); and whose lock the
    /// decoder held at the look (not looked into).
    enabled: u32,
    ended: u32,
    stuck: u32,
    busy: u32,
    /// Summed over the voices looked into: ms of samples in their rings and
    /// decoded ahead of them.
    ring_ms: u64,
    ahead_ms: u64,
}

/// Once a minute: what would grow if something accumulates over a long
/// session (crackling that starts after 30-40 minutes and gets worse).
fn minute_line() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = lock(&LAST);
    if last.is_some_and(|at| at.elapsed().as_secs() < 60) {
        return;
    }
    let first = last.is_none();
    *last = Some(Instant::now());
    drop(last);
    let [reads, drained, waits, wait_us, passes, pass_sum, pass_us, padded] = count::take_minute();
    let [opus, opus_sum, opus_us] = count::OPUS.take();
    let [dsp, dsp_sum, dsp_us] = count::DSP.take();
    if first {
        return;
    }
    let c = xma().census();
    let looked = u64::from(c.enabled - c.busy).max(1);
    let (blocks, bytes) = {
        let heap = lock(&HEAP);
        (heap.blocks.len(), heap.blocks.values().map(|b| b.size).sum::<usize>())
    };
    tracing::info!(
        "audio, last minute: {} XMA contexts enabled ({} with their input used up, {} of them drained and \
         still enabled over 1 s, {} busy at the look), {} enabled and {} disabled since the start; rings hold \
         {} ms and {} ms are decoded ahead per voice on average; {reads} read commands, {drained} left a ring \
         empty with input left, {waits} waited over 1 ms (longest {wait_us} us); {passes} decoding passes, \
         mean {} us, longest {pass_us} us; {padded} silence blocks after an end (LARP_XMA_PAD_END); APU heap \
         {blocks} blocks, {} MB; on the title's audio threads: {opus} Opus packets, {} ms in all, longest          {opus_us} us; {dsp} DSP commands ({} reverb partitions active), {} ms in all, longest {dsp_us} us",
        c.enabled,
        c.ended,
        c.stuck,
        c.busy,
        count::total(&count::ENABLES),
        count::total(&count::DISABLES),
        c.ring_ms / looked,
        c.ahead_ms / looked,
        pass_sum / passes.max(1),
        bytes >> 20,
        opus_sum / 1000,
        super::dsp::partitions(),
        dsp_sum / 1000,
    );
}

/// Written only when the context arrays are allocated or released.
static XMA: RwLock<Xma> = RwLock::new(Xma::EMPTY);

fn xma() -> RwLockReadGuard<'static, Xma> {
    XMA.read().unwrap_or_else(|e| e.into_inner())
}

/// A context's words in title memory.
#[derive(Clone, Copy)]
struct Context(*mut u32);

impl Context {
    fn get(self, word: usize) -> u32 {
        // SAFETY: inside the context array; the title reads and writes it
        // concurrently, like the hardware's.
        unsafe { self.0.add(word).read_volatile() }
    }

    #[cfg(test)]
    fn set(self, word: usize, value: u32) {
        // SAFETY: as above.
        unsafe { self.0.add(word).write_volatile(value) }
    }

    fn field(self, word: usize, shift: u32, bits: u32) -> u32 {
        (self.get(word) >> shift) & ((1 << bits) - 1)
    }

    /// Atomic: the title writes other fields of the same words (input sizes and valid bits in
    /// word 0, input 1's size in word 1) while the context is enabled, and a plain read and
    /// write back would undo a write of the title's that came in between.
    fn set_field(self, word: usize, shift: u32, bits: u32, value: u32) {
        let mask = ((1u32 << bits) - 1) << shift;
        // SAFETY: as above; the context array's words are 4-byte aligned.
        let w = unsafe { std::sync::atomic::AtomicU32::from_ptr(self.0.add(word)) };
        let _ = w.fetch_update(SeqCst, SeqCst, |v| Some((v & !mask) | ((value << shift) & mask)));
    }

    fn channels(self) -> usize {
        1 + self.field(1, 29, 1) as usize
    }
}

impl Xma {
    fn context(&self, index: u32) -> Option<Context> {
        ((index as usize) < self.slots.len() && self.array != 0)
            .then(|| Context((self.array + index as usize * 64) as *mut u32))
    }

    /// The enabled voices now, for [`minute_line`]; a voice the decoder
    /// holds is counted busy, not waited for.
    fn census(&self) -> Census {
        let mut c = Census::default();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(context) = self.context(index as u32) else {
                continue;
            };
            let voice = match slot.voice.try_lock() {
                Ok(voice) => voice,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    // A command of the title's has it (the line runs between decoding passes).
                    c.enabled += 1;
                    c.busy += 1;
                    continue;
                }
            };
            let Some(voice) = voice.as_ref() else {
                continue;
            };
            c.enabled += 1;
            let channels = context.channels() as u64;
            let ms = |samples: u64| samples * 1000 / u64::from(rate(context)) / channels;
            let size = context.field(0, 22, 5).max(1);
            let (write, read) = (context.field(0, 27, 5) % size, context.field(9, 0, 5) % size);
            let filled = if context.field(1, 31, 1) == 0 { size } else { (write + size - read) % size };
            c.ring_ms += ms(u64::from(filled) * SAMPLES_PER_BLOCK as u64);
            c.ahead_ms += ms(voice.pcm.len() as u64);
            if voice.ended {
                c.ended += 1;
                let t = &voice.trace;
                if voice.pcm.is_empty() && t.ended_ms.is_some_and(|ended| t.since.elapsed().as_millis() > ended + 1000) {
                    c.stuck += 1;
                }
            }
        }
        c
    }

    fn enable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let mut voice = lock_for_command(&slot.voice);
        context.set_field(2, 26, 6, 0);
        tracing::debug!(
            index,
            words = ?(0..10).map(|w| format!("{:08x}", context.get(w))).collect::<Vec<_>>(),
            "XMA voice enabled"
        );
        #[cfg(feature = "diagnostics")]
        dump_input(index, context);
        // Going on from the context before it, if that one kept its carry.
        let decoder = resume_carry(context, context.channels(), rate(context));
        if decoder.is_some() {
            tracing::debug!(index, "XMA voice goes on from its overlap buffer");
        }
        *voice = Some(Voice {
            decoder,
            pcm: VecDeque::new(),
            skip: context.field(1, 24, 3) as usize * xma::SUBFRAME_SAMPLES,
            ended: false,
            dry_since: None,
            carried: false,
            head: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
                stall_said: false,
            },
        });
        *lock(&slot.ring) = Taken::default();
        drop(voice);
        count::add(&count::ENABLES);
        wake_decoder();
    }

    fn disable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let (voice, taken) = {
            let mut voice = lock_for_command(&slot.voice);
            (voice.take(), *lock(&slot.ring))
        };
        count::add(&count::DISABLES);
        let Some(voice) = voice else {
            return;
        };
        let t = &voice.trace;
        tracing::debug!(
            index,
            ms = t.since.elapsed().as_millis(),
            produced = t.produced,
            taken = taken.blocks * SAMPLES_PER_BLOCK / context.channels(),
            takes = taken.takes,
            partial_takes = taken.partial_takes,
            frames = t.frames,
            bad_frames = t.bad_frames,
            peak = t.peak,
            input_ended_ms = ?t.ended_ms,
            read_bit = context.field(2, 0, 26),
            input_bits = context.field(0, 0, 12) * xma::PACKET_BYTES as u32 * 8,
            "XMA voice disabled"
        );
    }

    /// Moves the title's read block on, which frees output space.
    fn advance_read(&self, index: u32, blocks: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        // The decoder writes "writable" too, and its write block against
        // this read block.
        let slot = &self.slots[index as usize];
        let mut taken = lock_for_command(&slot.ring);
        let size = context.field(0, 22, 5).max(1);
        // The count is the title's: reduced first, so the sum stays small.
        let read = (context.field(9, 0, 5) + blocks % size) % size;
        context.set_field(9, 0, 5, read);
        if blocks > 0 {
            context.set_field(1, 31, 1, 1);
            // `LARP_AUDIO_BUFFER_MS`: the freed blocks come back at once from
            // what is decoded ahead, unless the decoder holds the voice.
            if tuning().lead_ms > 0
                && let Ok(mut voice) = slot.voice.try_lock()
                && let Some(voice) = &mut *voice
            {
                while let Some(write) = fill_block(context, voice) {
                    publish(context, write);
                }
            }
        }
        taken.blocks += blocks as usize;
        taken.takes += 1;
        taken.partial_takes += u32::from(blocks < size);
        count::add(&count::READS);
        // Empty (writable, and the write block at the read block) before the input ran out.
        if context.field(1, 31, 1) == 1 && context.field(0, 27, 5) % size == read && context.field(2, 31, 1) == 0 {
            count::add(&count::DRAINED);
        }
        drop(taken);
        wake_decoder();
    }

    /// Fills every enabled context's output as far as it has room, going
    /// round the contexts a block at a time (the locks' text above).
    /// `busy` is the caller's list, kept between calls for its memory.
    /// Returns how many contexts are enabled.
    fn pump(&self, busy: &mut Vec<u32>) -> u32 {
        let start = Instant::now();
        busy.clear();
        busy.extend(0..self.slots.len() as u32);
        let mut active = 0;
        let mut first = true;
        let (lead_ms, pad_end) = (tuning().lead_ms, tuning().pad_end);
        // Each round keeps the contexts it wrote a block or decoded ahead for;
        // 64 rounds cover the deepest ring (31 blocks) and the longest lead.
        for _ in 0..64 {
            if busy.is_empty() {
                break;
            }
            busy.retain(|&index| {
                let Some(context) = self.context(index) else {
                    return false;
                };
                let slot = &self.slots[index as usize];
                let mut voice = lock(&slot.voice);
                let Some(voice) = &mut *voice else {
                    return false;
                };
                active += u32::from(first);
                step(index, context, voice, &slot.ring, lead_ms, pad_end)
            });
            first = false;
        }
        let took = start.elapsed();
        if took.as_millis() >= 4 {
            tracing::debug!(active, ms = took.as_millis(), "slow XMA decoding pass");
        }
        count::pass(took.as_micros() as u64);
        active
    }
}

/// Decodes ahead (`lead_ms`, a few frames a turn) and writes one output
/// block of an enabled context whose ring has room; false when it did
/// neither (the ring full and enough ahead, the input used up, or nothing
/// decoded this time). `pad_end`: `LARP_XMA_PAD_END`.
fn step(index: u32, context: Context, voice: &mut Voice, ring: &Mutex<Taken>, lead_ms: u32, pad_end: bool) -> bool {
    let size = context.field(0, 22, 5);
    if size == 0 {
        return false;
    }
    // TEMPORARY (phone audio): the title disables a context once it has taken the samples it
    // expects (`aud_xma_voice_update`); one whose input is used up and that stays enabled was
    // given fewer than that, and its voice never finishes.
    let t = &mut voice.trace;
    if voice.ended
        && voice.pcm.is_empty()
        && !t.stall_said
        && t.ended_ms.is_some_and(|ended| t.since.elapsed().as_millis() > ended + 1000)
    {
        t.stall_said = true;
        tracing::debug!(
            index,
            produced = t.produced,
            taken = lock(ring).blocks * SAMPLES_PER_BLOCK / context.channels(),
            frames = t.frames,
            bad_frames = t.bad_frames,
            input_ended_ms = ?t.ended_ms,
            read_bit = context.field(2, 0, 26),
            input_bits = context.field(0, 0, 12) * xma::PACKET_BYTES as u32 * 8,
            "XMA voice: input used up and still enabled 1 s later (expected 0)"
        );
    }
    let mut busy = false;
    if lead_ms > 0 {
        let want = lead_samples(context, lead_ms) * context.channels();
        for _ in 0..2 {
            if voice.pcm.len() >= want || !decode(context, voice) {
                break;
            }
            busy = true;
        }
    }
    // Full. "Writable" is cleared only under the voice's lock, which is held here, so room
    // seen without the ring's lock is still there when the block is written.
    if context.field(1, 31, 1) == 0 {
        return busy;
    }
    // One decode step can leave less than a block (a switch of input buffer, a start skip
    // of whole subframes), so it is repeated until a block is there or the stream ends; a
    // tail shorter than a block still goes out. Sixteen steps without a sample give up.
    let mut empty_steps = 0u32;
    while voice.pcm.len() < SAMPLES_PER_BLOCK {
        let before = voice.pcm.len();
        if !decode(context, voice) {
            // `LARP_XMA_PAD_END`: ended and drained, the voice goes on in silence while the title
            // keeps it enabled, so it can take the samples it waits for and finish the voice.
            if pad_end && voice.ended && voice.pcm.is_empty() {
                voice.pcm.extend(std::iter::repeat_n(0, SAMPLES_PER_BLOCK));
                count::add(&count::PADDED);
                break;
            }
            // Ended (the tail goes out) or held for a refill (`LARP_XMA_HOLD_MS`: it waits).
            if voice.pcm.is_empty() || !voice.ended {
                return busy;
            }
            break;
        }
        if voice.pcm.len() == before {
            empty_steps += 1;
            if empty_steps > 16 {
                return busy;
            }
        } else {
            empty_steps = 0;
        }
    }
    // The title takes nothing past the write block: the samples go in before the ring's lock.
    let Some(write) = fill_block(context, voice) else {
        return busy;
    };
    let _ring = lock(ring);
    publish(context, write);
    true
}

/// Copies the next block of decoded PCM to the ring's write block: a whole
/// one, or the padded tail of an ended input. The block after it, for
/// [`publish`]; `None` when the ring is full or there is none to write.
/// The caller holds the voice's lock.
fn fill_block(context: Context, voice: &mut Voice) -> Option<u32> {
    let size = context.field(0, 22, 5);
    if size == 0
        || context.field(1, 31, 1) == 0
        || voice.pcm.is_empty()
        || (voice.pcm.len() < SAMPLES_PER_BLOCK && !voice.ended)
    {
        return None;
    }
    // The write block is the title's too: taken modulo the ring, or the first write could
    // land past the ring's end.
    let write = context.field(0, 27, 5) % size;
    let address = context.get(7) as usize + write as usize * BLOCK_BYTES;
    let out = heap_bytes(address as u32, BLOCK_BYTES)?;
    let gain = output_gain();
    for pair in out.as_chunks_mut::<2>().0 {
        let mut sample = voice.pcm.pop_front().unwrap_or(0);
        if let Some(g) = gain {
            sample = (apply_gain(f32::from(sample) / 32768.0, g) * 32767.0).round() as i16;
        }
        voice.trace.peak = voice.trace.peak.max(sample.saturating_abs());
        pair.copy_from_slice(&sample.to_le_bytes());
    }
    voice.trace.produced += SAMPLES_PER_BLOCK / context.channels();
    Some((write + 1) % size)
}

/// Moves the write block on to `write`; the caller holds both locks.
fn publish(context: Context, write: u32) {
    context.set_field(0, 27, 5, write);
    if write == context.field(9, 0, 5) % context.field(0, 22, 5).max(1) {
        // Full: nothing more until the title advances its read block.
        context.set_field(1, 31, 1, 0);
    }
}

/// Decodes the next frame of the current input into `voice.pcm`; false
/// when there is nothing left to decode.
fn decode(context: Context, voice: &mut Voice) -> bool {
    decode_with(context, voice, tuning().seams)
}

/// [`decode`], across the ends of inputs as `seams` says.
fn decode_with(context: Context, voice: &mut Voice, seams: Seams) -> bool {
    let valid = context.field(0, 20, 2);
    if voice.ended {
        // `LARP_XMA_REFILL`: refilled after the tail went out; the flush reset the decoder.
        if valid == 0 || !tuning().refill {
            return false;
        }
        voice.ended = false;
        seam::add(seam::RESTARTED);
        clear_input_invalid(context);
    }
    if valid != 0 && voice.dry_since.take().is_some() {
        // Refilled during the hold: the decoder's overlap and the partial block carry on.
        seam::add(seam::HELD);
        clear_input_invalid(context);
    }
    if valid != 0 {
        // Input again: a later run-out keeps the decoder's state anew.
        voice.carried = false;
    }
    let channels = context.channels();
    let mut current = context.field(4, 31, 1);
    if valid & (1 << current) == 0 {
        if valid & (1 << (1 - current)) == 0 {
            // Out of input. What the decoder carries goes to the overlap buffer for the
            // context after this one at once, as the title may copy it as soon as it sees
            // the status (the decoder keeps it too, should the title refill this one).
            if !voice.carried {
                voice.carried = voice.decoder.as_ref().is_some_and(|d| save_carry(context, d));
            }
            // The title learns it at once; with a hold
            // (`LARP_XMA_HOLD_MS`) the tail waits for a refill that would continue the stream.
            // `LARP_XMA_KEEP_DRY`: dry in the middle of a frame, it waits until refilled.
            let hold = Duration::from_millis(u64::from(tuning().hold_ms));
            let keep = seams.keep_dry && voice.head.is_some();
            if !hold.is_zero() || keep {
                let since = *voice.dry_since.get_or_insert_with(|| {
                    context.set_field(2, 26, 5, INPUT_INVALID);
                    context.set_field(2, 31, 1, 1);
                    Instant::now()
                });
                if keep || since.elapsed() < hold {
                    return false;
                }
                voice.dry_since = None;
            }
            // Without an overlap buffer, the overlap tail, then nothing; the decoder starts
            // over, so a frame across the gap goes with its state.
            if !voice.carried {
                if let Some(decoder) = &mut voice.decoder {
                    let mut tail = Vec::new();
                    decoder.flush(&mut tail);
                    voice.pcm.extend(tail);
                }
                if voice.head.take().is_some() {
                    seam::add(seam::DRY);
                }
            }
            seam::add(seam::ENDED);
            voice.ended = true;
            voice.trace.ended_ms = Some(voice.trace.since.elapsed().as_millis());
            context.set_field(2, 26, 5, INPUT_INVALID);
            context.set_field(2, 31, 1, 1);
            return !voice.pcm.is_empty();
        }
        current = 1 - current;
        context.set_field(4, 31, 1, current);
        context.set_field(2, 0, 26, 0);
    }
    let (address, packets) = match current {
        0 => (context.get(5), context.field(0, 0, 12)),
        _ => (context.get(6), context.field(1, 0, 12)),
    };
    // `LARP_XMA_CARRY`: the frame the last input ended in the middle of goes on at this
    // one's start, if this one is read from there. (Taken first: a head is never kept for
    // an input after this one.)
    let head = voice.head.take();
    let Some(data) = heap_bytes(address & !0x7ff, packets as usize * xma::PACKET_BYTES) else {
        if head.is_some() {
            seam::add(seam::LET_GO);
        }
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    if let Some(head) = head {
        let offset = context.field(2, 0, 26);
        if offset >= 32 && offset != head.offset {
            seam::add(seam::LET_GO);
        } else if decode_across(context, voice, current, data, head) {
            return true;
        }
    }
    let mut at = context.field(2, 0, 26) as usize;
    if at < 32 {
        at = 32 + xma::packet(data, 0).map_or(0, |p| p.first_frame_bit as usize);
    }
    let Some(frame) = xma::read_frame(data, at) else {
        // This input is used up. A frame that runs past its end goes on in the next input.
        if xma::crosses_end(data, at) {
            seam::add(seam::CROSSED);
            if seams.carry {
                if context.field(0, 12, 8) > 0 {
                    // Its loop end and start are this input's bits.
                    seam::add(seam::LOOPING);
                } else {
                    let first = at / (xma::PACKET_BYTES * 8);
                    voice.head = Some(Head {
                        packets: data[first * xma::PACKET_BYTES..].to_vec(),
                        at: at % (xma::PACKET_BYTES * 8),
                        offset: context.field(2, 0, 26),
                    });
                }
            }
        }
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    let decoder = voice.decoder.get_or_insert_with(|| xma::Decoder::new(channels, rate(context)));
    let mut pcm = Vec::with_capacity(xma::FRAME_SAMPLES * channels);
    voice.trace.frames += 1;
    if let Err(e) = decoder.decode(&frame.data, frame.bits, &mut pcm) {
        voice.trace.bad_frames += 1;
        if voice.trace.bad_frames <= 2 {
            tracing::debug!(
                at,
                bits = frame.bits,
                head = ?&frame.data[..frame.data.len().min(8)],
                %e,
                "XMA frame did not decode"
            );
        }
    }
    let mut next = frame.next.unwrap_or(0);
    let loops = context.field(0, 12, 8);
    let loop_end = context.field(4, 0, 26) as usize;
    let ends_loop = loop_end != 0
        && (frame.start == loop_end
            || (frame.start < loop_end && frame.next.is_none_or(|n| loop_end < n)));
    let looping = loops > 0 && ends_loop;
    if looping {
        let keep = (context.field(1, 12, 2) as usize + 1) * xma::SUBFRAME_SAMPLES * channels;
        pcm.truncate(keep);
        next = context.field(3, 0, 26) as usize;
        if loops != 255 {
            context.set_field(0, 12, 8, loops - 1);
        }
    }
    // What is still to skip is this frame's (the stream's first, or a
    // loop's first when it is its last too).
    let skip = (voice.skip * channels).min(pcm.len());
    voice.skip -= skip / channels;
    voice.pcm.extend(&pcm[skip..]);
    if looping {
        // The loop's own skip is of its first frame, decoded next: not of
        // this one, its last.
        voice.skip = context.field(1, 17, 3) as usize * xma::SUBFRAME_SAMPLES;
    }
    if next == 0 {
        context.set_field(0, 20 + current, 1, 0);
    }
    context.set_field(2, 0, 26, next as u32);
    true
}

/// (`LARP_XMA_CARRY`) Decodes the frame whose head the last input ended
/// with on into `data`, the start of input `current`, and sets the read
/// position after it; false when it is not read across there (counted by
/// why): the input is then read as before, the frame dropped.
fn decode_across(context: Context, voice: &mut Voice, current: u32, data: &[u8], head: Head) -> bool {
    let seam = head.packets.len() / xma::PACKET_BYTES;
    let mut joined = head.packets;
    joined.extend_from_slice(data);
    let frame = match xma::read_frame_across(&joined, head.at, seam) {
        Ok(frame) => frame,
        Err(why) => {
            seam::add(match why {
                xma::Across::Skip => seam::SKIP,
                xma::Across::Short => seam::SHORT,
                xma::Across::Other => seam::OTHER,
            });
            return false;
        }
    };
    seam::add(seam::CARRIED);
    let channels = context.channels();
    let decoder = voice.decoder.get_or_insert_with(|| xma::Decoder::new(channels, rate(context)));
    let mut pcm = Vec::with_capacity(xma::FRAME_SAMPLES * channels);
    voice.trace.frames += 1;
    if let Err(e) = decoder.decode(&frame.data, frame.bits, &mut pcm) {
        voice.trace.bad_frames += 1;
        if voice.trace.bad_frames <= 2 {
            tracing::debug!(at = head.at, bits = frame.bits, %e, "XMA frame across two inputs did not decode");
        }
    }
    let skip = (voice.skip * channels).min(pcm.len());
    voice.skip -= skip / channels;
    voice.pcm.extend(&pcm[skip..]);
    // Where the next frame is, in this input.
    let next = frame.next.map_or(0, |n| n - seam * xma::PACKET_BYTES * 8);
    if next == 0 {
        context.set_field(0, 20 + current, 1, 0);
    }
    context.set_field(2, 0, 26, next as u32);
    true
}

/// Clears the "input ran out" status and its error flag, which a refill ends.
fn clear_input_invalid(context: Context) {
    if context.field(2, 26, 5) == INPUT_INVALID {
        context.set_field(2, 26, 6, 0);
    }
}

/// `LARP_XMA_DUMP=<dir>`: saves the context words (`<n>-<index>.ctx`)
/// and input buffer 0 (`.xma`) of the first 32 voices enabled, to test
/// the decoder on a title's streams outside the title.
#[cfg(feature = "diagnostics")]
fn dump_input(index: u32, context: Context) {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let Some(dir) = std::env::var_os("LARP_XMA_DUMP") else {
        return;
    };
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n >= 32 {
        return;
    }
    let dir = std::path::PathBuf::from(dir);
    let words: Vec<u8> = (0..16).flat_map(|w| context.get(w).to_le_bytes()).collect();
    let input = heap_bytes(
        context.get(5) & !0x7ff,
        context.field(0, 0, 12) as usize * xma::PACKET_BYTES,
    );
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("{n:02}-{index}.ctx")), words);
    let _ = std::fs::write(dir.join(format!("{n:02}-{index}.xma")), input.unwrap_or_default());
}

/// The ms of `LARP_VOICE_LOG=<ms>`, shared with the Opus decoder's log.
#[cfg(feature = "diagnostics")]
pub(crate) fn voice_log_ms() -> Option<u128> {
    static MS: OnceLock<Option<u128>> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LARP_VOICE_LOG")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&ms| ms > 0)
    })
}

/// `LARP_VOICE_LOG=<ms>`: every `ms`, a line per enabled voice with the
/// samples per channel decoded into its ring and taken from it by the title
/// since it was enabled. A voice heard while these stand still would hold a
/// lip sync clip that follows its play position.
#[cfg(feature = "diagnostics")]
fn voice_log(xma: &Xma) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Some(ms) = voice_log_ms() else {
        return;
    };
    let mut last = lock(&LAST);
    if last.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    *last = Some(Instant::now());
    drop(last);
    for (index, slot) in xma.slots.iter().enumerate() {
        let Some(context) = xma.context(index as u32) else {
            continue;
        };
        let voice = lock(&slot.voice);
        let Some(voice) = voice.as_ref() else {
            continue;
        };
        let taken = lock(&slot.ring).blocks * SAMPLES_PER_BLOCK / context.channels();
        tracing::info!(
            index,
            ms = voice.trace.since.elapsed().as_millis(),
            produced = voice.trace.produced,
            taken,
            read_bit = context.field(2, 0, 26),
            ended = voice.ended,
            "XMA voice position"
        );
    }
}

/// Starts the decoding thread on the first enabled voice, and has it fill
/// rings now: a voice just enabled or read from. Its priority is
/// `LARP_AUDIO_PRIORITY`'s (upstream's `LARP_XMA_PRIORITY` is not taken:
/// time critical is above all of its levels).
fn wake_decoder() {
    static DECODER: OnceLock<std::thread::Thread> = OnceLock::new();
    DECODER
        .get_or_init(|| {
            std::thread::Builder::new()
                .name("larp XMA decoder".into())
                .spawn(|| {
                    // Fading voices decode to denormal floats otherwise (`LARP_DENORMALS=flush`).
                    super::placement::console_float_mode();
                    let priority =
                        if tuning().priority { raise_for_audio() } else { "normal (LARP_AUDIO_PRIORITY=0)" };
                    tracing::info!(priority, "XMA decoder thread started");
                    let mut busy = Vec::new();
                    loop {
                        #[cfg(feature = "diagnostics")]
                        voice_log(&xma());
                        seam_counts_line();
                        minute_line();
                        xma().pump(&mut busy);
                        // A 256-byte output block lasts 2.7 ms at 48 kHz mono.
                        std::thread::park_timeout(std::time::Duration::from_millis(2));
                    }
                })
                .map_or_else(|_| std::thread::current(), |h| h.thread().clone())
        })
        .unpark();
}

/// Runs an XMA command; false for one this does not know.
fn xma_command(command: u32, word: impl Fn(usize) -> Option<u32>) -> bool {
    let xma = xma();
    match command {
        ENABLE_XMA => xma.enable(word(0).unwrap_or(u32::MAX)),
        DISABLE_XMA => xma.disable(word(0).unwrap_or(u32::MAX)),
        ENABLE_XMAS | DISABLE_XMAS => {
            for i in 0..xma.slots.len() as u32 {
                if word(i as usize / 32).unwrap_or(0) & (1 << (i % 32)) != 0 {
                    match command {
                        ENABLE_XMAS => xma.enable(i),
                        _ => xma.disable(i),
                    }
                }
            }
        }
        ADVANCE_XMA_READ => xma.advance_read(word(0).unwrap_or(u32::MAX), word(1).unwrap_or(0)),
        _ => return false,
    }
    true
}

// The audio coprocessor.

const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;

const FLOWGRAPH_COMPLETED: u32 = 0x02;
const COMMAND_COMPLETED: u32 = 0x10;
const DISCONNECTED: u32 = 0x80;

/// Audio frames of 128 samples at 48 kHz.
const FRAMES_PER_SECOND: u64 = 375;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Message {
    kind: u32,
    dropped: u32,
    usec: u32,
    data: [u8; 16],
}

struct State {
    connected: bool,
    /// Message kinds the title registered for.
    mask: u32,
    messages: VecDeque<Message>,
    /// Queue size given to `connect`.
    capacity: usize,
    /// Messages lost to a full queue since the last one queued.
    dropped: u32,
    since: Instant,
}

impl State {
    fn usec(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    fn frame(&self) -> u32 {
        (self.usec() * FRAMES_PER_SECOND / 1_000_000) as u32
    }

    /// Queues a registered message; a full queue drops it and counts it in
    /// the next one that fits.
    fn post(&mut self, kind: u32, data: &[u8]) {
        if self.mask & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            tracing::debug!(kind, dropped = self.dropped, "coprocessor message dropped");
            return;
        }
        let mut message = Message {
            kind,
            dropped: std::mem::take(&mut self.dropped),
            usec: self.usec() as u32,
            data: [0; 16],
        };
        message.data[..data.len()].copy_from_slice(data);
        self.messages.push_back(message);
    }
}

/// The interface object: its method table, then our state.
#[repr(C)]
pub struct Acp {
    vtable: &'static AcpMethods,
    state: Mutex<State>,
}

/// Past the methods we know: a newer title's.
extern "system" fn beyond<const SLOT: usize>(_: *mut Acp) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "audio coprocessor method not implemented"
    );
    E_NOTIMPL
}

#[repr(C)]
struct AcpMethods {
    connect: extern "system" fn(*mut Acp, u32, u32) -> HRESULT,
    disconnect: extern "system" fn(*mut Acp) -> HRESULT,
    submit: extern "system" fn(*mut Acp, u32, u64, u32, *const c_void, u32) -> HRESULT,
    pop_message: extern "system" fn(*mut Acp, *mut Message) -> bool,
    message_count: extern "system" fn(*mut Acp) -> u32,
    release: extern "system" fn(*mut Acp),
    /// So that a method a newer title adds logs instead of jumping into
    /// whatever follows the table.
    spare: [extern "system" fn(*mut Acp) -> HRESULT; 8],
}

static ACP_METHODS: AcpMethods = AcpMethods {
    connect,
    disconnect,
    submit,
    pop_message,
    message_count,
    release,
    spare: [
        beyond::<0x30>,
        beyond::<0x38>,
        beyond::<0x40>,
        beyond::<0x48>,
        beyond::<0x50>,
        beyond::<0x58>,
        beyond::<0x60>,
        beyond::<0x68>,
    ],
};

fn state(this: *mut Acp) -> MutexGuard<'static, State> {
    // SAFETY: title code calls methods on the object `AcpHalCreate` made,
    // which lives until `release`.
    lock(unsafe { &(*this).state })
}

extern "system" fn connect(this: *mut Acp, commands: u32, messages: u32) -> HRESULT {
    if commands == 0 {
        return E_INVALIDARG;
    }
    let mut state = state(this);
    state.connected = true;
    state.capacity = messages as usize;
    S_OK
}

extern "system" fn disconnect(this: *mut Acp) -> HRESULT {
    let mut state = state(this);
    if !state.connected {
        return E_FAIL;
    }
    state.post(DISCONNECTED, &[]);
    state.connected = false;
    S_OK
}

/// Done at once: message registrations take effect, a flowgraph completes
/// unprocessed, a command with an id is acknowledged, and its notification
/// word is set.
extern "system" fn submit(
    this: *mut Acp,
    command: u32,
    id: u64,
    _frame: u32,
    data: *const c_void,
    notification: u32,
) -> HRESULT {
    static SEEN: Mutex<u64> = Mutex::new(0);
    if command < 64 && *lock(&SEEN) & 1 << command == 0 {
        *lock(&SEEN) |= 1 << command;
        tracing::info!(command, "first coprocessor command of this kind");
    }
    let word = |at: usize| -> Option<u32> {
        // SAFETY: the command's data starts with these u32 fields.
        (!data.is_null()).then(|| unsafe { data.cast::<u32>().add(at).read_unaligned() })
    };
    // The state's lock guards the registrations and the message queue,
    // which an XMA command does not touch, so it is not held across one:
    // the title's other calls on the object (its message reads) do not
    // wait behind a context's lock.
    match command {
        REGISTER_MESSAGES => {
            state(this).mask |= word(0).unwrap_or(0);
        }
        UNREGISTER_MESSAGES => {
            state(this).mask &= !word(0).unwrap_or(0);
        }
        LOAD_FLOWGRAPH => {
            let flowgraph = word(1).unwrap_or(0);
            state(this).post(FLOWGRAPH_COMPLETED, &flowgraph.to_le_bytes());
        }
        _ if xma_command(command, word) => {}
        // shortcut: context updates and the other SHAPE units' commands are
        // acknowledged but not carried out; add them when a title sends
        // them (each kind is logged once above).
        _ => {}
    }
    if id != 0 {
        let mut state = state(this);
        let mut done = [0u8; 16];
        done[..4].copy_from_slice(&command.to_le_bytes());
        done[4..12].copy_from_slice(&id.to_le_bytes());
        done[12..].copy_from_slice(&state.frame().to_le_bytes());
        state.post(COMMAND_COMPLETED, &done);
    }
    if notification != 0
        && let Some(word) = heap_unmap(notification)
    {
        // SAFETY: a u32 in a heap block, which the title reads as volatile.
        unsafe { word.cast::<u32>().write_volatile(1) };
    }
    S_OK
}

extern "system" fn pop_message(this: *mut Acp, out: *mut Message) -> bool {
    let Some(message) = state(this).messages.pop_front() else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: the title passes room for one message.
        unsafe { out.write_unaligned(message) };
    }
    true
}

extern "system" fn message_count(this: *mut Acp) -> u32 {
    state(this).messages.len() as u32
}

extern "system" fn release(this: *mut Acp) {
    // SAFETY: made by `AcpHalCreate` with `Box::into_raw`; released once.
    drop(unsafe { Box::from_raw(this) });
}

pub extern "system" fn AcpHalCreate(out: *mut *mut Acp) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let acp = Box::new(Acp {
        vtable: &ACP_METHODS,
        state: Mutex::new(State {
            connected: false,
            mask: 0,
            messages: VecDeque::new(),
            capacity: 0,
            dropped: 0,
            since: Instant::now(),
        }),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(acp)) };
    S_OK
}

/// `LARP_AUDIO_DEVICE_MS`: the WASAPI buffer asked longer.
mod device;

pub(crate) fn module() -> HleModule {
    device::install();
    HleModule {
        name: "audio",
        dlls: &["acphal.dll"],
        exports: vec![
            hle_export!(AcpHalAllocateShapeContexts),
            hle_export!(AcpHalReleaseShapeContexts),
            hle_export!(AcpHalCreate),
            hle_export!(ApuAlloc),
            hle_export!(ApuCreateHeap),
            hle_export!(ApuFree),
            hle_export!(ApuHeapGetState),
            hle_export!(ApuIsVirtualAddressValid),
            hle_export!(ApuMapApuAddress),
            hle_export!(ApuMapVirtualAddress),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our field writes do not undo the title's writes to the same word in between: the title
    /// flips a bit of word 0 (as it sets an input valid) while we move the write block.
    #[test]
    fn a_field_write_keeps_the_titles_bits() {
        const N: u32 = 200_000;
        let word = std::sync::atomic::AtomicU32::new(0);
        let at = word.as_ptr() as usize;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for i in 0..N {
                    Context(at as *mut u32).set_field(0, 27, 5, i % 32);
                }
            });
            for _ in 0..N + 1 {
                word.fetch_xor(1 << 20, SeqCst);
            }
        });
        assert_eq!(word.load(SeqCst) >> 20 & 1, 1, "a flip of the title's was lost");
    }

    #[test]
    fn switch_values_parse_and_clamp() {
        assert!(on_unless_0(None) && on_unless_0(Some("1")) && on_unless_0(Some("")));
        assert!(!on_unless_0(Some("0")) && !on_unless_0(Some(" 0 ")));
        assert_eq!(parse_gain(None), 1.0);
        assert_eq!(parse_gain(Some(" 2.5 ")), 2.5);
        assert_eq!(parse_gain(Some("9")), 4.0);
        assert_eq!(parse_gain(Some("0")), 0.25);
        assert_eq!(parse_gain(Some("NaN")), 1.0);
        assert_eq!(parse_gain(Some("loud")), 1.0);
        assert_eq!(parse_ms(None, 60, 500), 60);
        assert_eq!(parse_ms(Some(" 80 "), 60, 500), 80);
        assert_eq!(parse_ms(Some("0"), 60, 500), 0);
        assert_eq!(parse_ms(Some("9000"), 60, 500), 500);
        assert_eq!(parse_ms(Some("lots"), 60, 500), 60);
    }

    fn voice(samples: usize) -> Voice {
        Voice {
            decoder: None,
            pcm: (1..=samples as i16).collect(),
            skip: 0,
            ended: false,
            dry_since: None,
            carried: false,
            head: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
                stall_said: false,
            },
        }
    }

    /// `LARP_AUDIO_GAIN`: plain scaling up to the bend, then smooth and rising toward full
    /// scale, never past it, the same both ways; a full-scale i16 boosted 4x stays in range.
    #[test]
    fn the_gain_bends_peaks_below_full_scale() {
        assert_eq!(apply_gain(0.25, 2.0), 0.5);
        assert_eq!(apply_gain(-0.3, 0.5), -0.15);
        assert_eq!(apply_gain(0.75, 1.0), 0.75);
        let mut last = 0.0;
        for i in 1..=4000 {
            let x = i as f32 / 1000.0;
            let y = apply_gain(x, 4.0);
            assert!(y >= last && y <= 1.0, "{x}: {y}");
            assert_eq!(apply_gain(-x, 4.0), -y);
            last = y;
        }
        // Slope 1 at the bend: no corner.
        let (below, above) = (apply_gain(0.749, 1.0), apply_gain(0.751, 1.0));
        assert!((above - below - 0.002).abs() < 1e-4);
        let loudest = (apply_gain(-32768.0 / 32768.0, 4.0) * 32767.0).round();
        assert!((-32767.0..=32767.0).contains(&loudest));
    }

    /// What is decoded ahead fills the ring's free blocks (as a read command does), only
    /// whole blocks until the input ended, from a write block past the ring's end.
    #[test]
    fn decoded_ahead_refills_the_ring_in_whole_blocks() {
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 4 * BLOCK_BYTES as u32, 0x100, 2), S_OK);
        // A ring of four blocks, writable, 48 kHz mono, the write block at 6 (block 2).
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, 6 << 27 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(7, output_apu);
        context.set(9, 2);
        let mut voice = voice(4 * SAMPLES_PER_BLOCK + 50);
        let mut blocks = 0;
        while let Some(write) = fill_block(context, &mut voice) {
            publish(context, write);
            blocks += 1;
        }
        assert_eq!(blocks, 4, "the ring filled");
        assert_eq!((context.field(0, 27, 5), context.field(1, 31, 1)), (2, 0), "full: not writable");
        // SAFETY: the ring's first sample, of block 2: the voice's first.
        assert_eq!(unsafe { output.cast::<u8>().add(2 * BLOCK_BYTES).cast::<i16>().read() }, 1);
        // The title takes two blocks: 50 samples are not a block until the input ended.
        context.set_field(9, 0, 5, 0);
        context.set_field(1, 31, 1, 1);
        assert_eq!(fill_block(context, &mut voice), None);
        voice.ended = true;
        let write = fill_block(context, &mut voice).expect("the padded tail");
        publish(context, write);
        assert_eq!((write, context.field(1, 31, 1), voice.pcm.len()), (3, 1, 0));
        ApuFree(output);
    }

    /// `LARP_XMA_HOLD_MS` and `LARP_XMA_REFILL` at their defaults: a dry voice reports it at
    /// once and waits; past the hold its tail goes out; a refill brings it back.
    #[test]
    fn a_dry_voice_is_held_then_ends_then_resumes() {
        assert!(tuning().hold_ms > 0 && tuning().refill, "defaults");
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(1, 3 << 27);
        let mut voice = voice(0);
        assert!(!decode(context, &mut voice));
        assert!(!voice.ended && voice.dry_since.is_some(), "held");
        assert_eq!((context.field(2, 26, 5), context.field(2, 31, 1)), (INPUT_INVALID, 1));
        voice.dry_since = Instant::now().checked_sub(Duration::from_secs(2));
        assert!(!decode(context, &mut voice));
        assert!(voice.ended && voice.dry_since.is_none(), "ended past the hold");
        // Input 0 made valid again: no heap behind it, so it is used up at once, and the
        // status is cleared first.
        context.set_field(0, 20, 1, 1);
        assert!(decode(context, &mut voice));
        assert!(!voice.ended);
        assert_eq!((context.field(2, 26, 5), context.field(2, 31, 1)), (0, 0));
    }

    // `LARP_XMA_CARRY` / `LARP_XMA_KEEP_DRY` (DropItLikeItsHot 1fa25c727's cases, fitted to
    // `LARP_XMA_HOLD_MS` and the overlap buffer). Streams are built here, no title data.

    /// Sets bit `p` of `data`.
    fn put_bit(data: &mut [u8], p: usize, bit: u32) {
        data[p / 8] = (data[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
    }

    /// `packets` packets of one mono stream: back-to-back frames after
    /// their length fields, then padding of ones; the headers count the
    /// frames that begin in each packet. A frame is `len(i)` bits long and
    /// its bits after the length field are `body(i, bit)`.
    fn stream_of(packets: usize, mut len: impl FnMut(usize) -> usize, body: impl Fn(usize, usize) -> u32) -> Vec<u8> {
        const BITS: usize = xma::PACKET_BYTES * 8;
        const PAYLOAD: usize = BITS - 32;
        let mut data = vec![0u8; packets * xma::PACKET_BYTES];
        let at = |q: usize| q / PAYLOAD * BITS + 32 + q % PAYLOAD;
        let mut headers = vec![(0u32, 0u32); packets];
        let (mut q, mut i) = (0, 0);
        loop {
            let n = len(i);
            if q + n > packets * PAYLOAD {
                break;
            }
            let header = &mut headers[q / PAYLOAD];
            if header.0 == 0 {
                header.1 = (q % PAYLOAD) as u32;
            }
            header.0 += 1;
            for b in 0..n {
                let bit = if b < 15 { (n >> (14 - b)) as u32 & 1 } else { body(i, b - 15) };
                put_bit(&mut data, at(q + b), bit);
            }
            q += n;
            i += 1;
        }
        for pad in q..packets * PAYLOAD {
            put_bit(&mut data, at(pad), 1);
        }
        for (p, &(count, first)) in headers.iter().enumerate() {
            let word = count << 26 | first << 11;
            for b in 0..32 {
                put_bit(&mut data, p * BITS + b, word >> (31 - b) & 1);
            }
        }
        data
    }

    /// Frames of noise, 300 to 4299 bits (xorshift64 from `seed`).
    fn noise_xma(seed: u64, packets: usize) -> Vec<u8> {
        let mut x = seed;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let lens: Vec<usize> = (0..packets * 64).map(|_| 300 + (next() % 4000) as usize).collect();
        let bits: Vec<u64> = (0..packets * 2048).map(|_| next()).collect();
        stream_of(packets, |i| lens[i], |i, b| (bits[(i * 7 + b / 64) % bits.len()] >> (b % 64)) as u32 & 1)
    }

    /// Silent frames that decode without error (a fixed one-subframe layout,
    /// no coefficients), each 700 bits long: a frame crosses each packet's edge.
    fn silent_xma(packets: usize) -> Vec<u8> {
        stream_of(packets, |_| 700, |_, b| u32::from(b == 0))
    }

    /// Copies `bytes` into a new block of the APU heap; its host pointer and device address.
    fn on_heap(bytes: &[u8]) -> (*mut c_void, u32) {
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, bytes.len().max(1) as u32, 0x800, 1), S_OK);
        // SAFETY: just allocated with this size.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len()) };
        (ptr, apu)
    }

    /// A mono 48 kHz context over inputs `(device address, packets)`, the
    /// valid ones `valid` (bits), reading from input 0's first frame.
    fn xma_words(words: &mut [u32; 16], inputs: [(u32, usize); 2], valid: u32) -> Context {
        let context = Context(words.as_mut_ptr());
        context.set(0, inputs[0].1 as u32 | valid << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27 | inputs[1].1 as u32);
        context.set(5, inputs[0].0);
        context.set(6, inputs[1].0);
        context
    }

    /// Decodes until there is nothing left; with `end`, past `LARP_XMA_HOLD_MS` too (the tail
    /// goes out unless the voice is kept dry). The samples.
    fn decode_out(context: Context, voice: &mut Voice, seams: Seams, end: bool) -> Vec<i16> {
        let mut steps = 0;
        loop {
            while decode_with(context, voice, seams) {
                steps += 1;
                assert!(steps < 10_000, "the input never ran out");
            }
            if !end || voice.ended || voice.dry_since.is_none() {
                break;
            }
            voice.dry_since = Instant::now().checked_sub(Duration::from_secs(2));
            if !decode_with(context, voice, seams) && !voice.ended {
                break;
            }
        }
        voice.pcm.drain(..).collect()
    }

    const OFF: Seams = Seams {
        carry: false,
        keep_dry: false,
    };
    const CARRY: Seams = Seams {
        carry: true,
        keep_dry: false,
    };
    const KEEP: Seams = Seams {
        carry: true,
        keep_dry: true,
    };

    /// One buffer of a stream decoded to its end with `seams`: the samples, the voice and the
    /// context's end words (valid bits, status).
    fn one_buffer(whole: u32, packets: usize, seams: Seams) -> (Vec<i16>, Voice, (u32, u32)) {
        let mut words = [0u32; 16];
        let context = xma_words(&mut words, [(whole, packets), (0, 0)], 1);
        let mut voice = voice(0);
        let out = decode_out(context, &mut voice, seams, true);
        (out, voice, (context.field(0, 20, 2), context.field(2, 26, 6)))
    }

    /// A stream in two input buffers, a frame across the edge between them: it used to be
    /// dropped (512 samples missing). With `LARP_XMA_CARRY` the voice puts out exactly what one
    /// buffer of the whole stream gives, its end tail and context words too; a voice of one
    /// buffer is the same with the switches as without.
    #[test]
    fn a_frame_across_the_input_buffers_decodes_as_in_one_buffer() {
        for (name, stream) in [("noise", noise_xma(0x2545_f491_4f6c_dd1d, 4)), ("silent", silent_xma(4))] {
            let whole = on_heap(&stream);
            let (head, tail) = stream.split_at(2 * xma::PACKET_BYTES);
            let (first, second) = (on_heap(head), on_heap(tail));
            let (reference, one, end_words) = one_buffer(whole.1, 4, OFF);
            for seams in [CARRY, KEEP] {
                assert_eq!(one_buffer(whole.1, 4, seams).0, reference, "{name}: one buffer");
            }
            for seams in [OFF, CARRY, KEEP] {
                let before = seam::get();
                let mut words = [0u32; 16];
                let context = xma_words(&mut words, [(first.1, 2), (second.1, 2)], 3);
                let mut two = voice(0);
                let split = decode_out(context, &mut two, seams, true);
                let counts = seam::get();
                assert!(counts[seam::CROSSED] > before[seam::CROSSED], "{name}: no frame crossed");
                if seams.carry {
                    assert!(counts[seam::CARRIED] > before[seam::CARRIED], "{name}");
                    assert_eq!(split, reference, "{name}: not the samples of one buffer");
                    assert_eq!((two.trace.frames, two.trace.bad_frames), (one.trace.frames, one.trace.bad_frames));
                    assert_eq!((context.field(0, 20, 2), context.field(2, 26, 6)), end_words, "{name}");
                    assert_eq!(context.field(4, 31, 1), 1, "{name}: on input 1");
                } else {
                    // As before: one frame fewer, 512 samples short.
                    assert_eq!(two.trace.frames + 1, one.trace.frames, "{name}");
                    assert_eq!(split.len() + xma::FRAME_SAMPLES, reference.len(), "{name}");
                }
                if name == "silent" {
                    assert_eq!((one.trace.bad_frames, two.trace.bad_frames), (0, 0));
                } else {
                    assert!(reference.iter().any(|&x| x != 0), "noise frames gave only silence");
                }
            }
            for block in [whole.0, first.0, second.0] {
                ApuFree(block);
            }
        }
    }

    /// The first input ends in the middle of a frame and the second is not there yet. Refilled
    /// within `LARP_XMA_HOLD_MS`, `LARP_XMA_CARRY` goes on as one buffer would; refilled after
    /// it, the tail went out and the frame with it (as with the switch off), unless kept dry
    /// (`LARP_XMA_KEEP_DRY`).
    #[test]
    fn a_voice_refilled_after_running_dry_goes_on_when_its_decoder_waited() {
        let stream = noise_xma(0x9e37_79b9_7f4a_7c15, 4);
        let whole = on_heap(&stream);
        let (head, tail) = stream.split_at(2 * xma::PACKET_BYTES);
        let (first, second) = (on_heap(head), on_heap(tail));
        let reference = one_buffer(whole.1, 4, OFF).0;
        let mut late = Vec::new();
        for seams in [OFF, CARRY, KEEP] {
            for in_hold in [true, false] {
                let before = seam::get();
                let mut words = [0u32; 16];
                let context = xma_words(&mut words, [(first.1, 2), (second.1, 2)], 1);
                let mut voice = voice(0);
                let mut out = decode_out(context, &mut voice, seams, !in_hold);
                assert_eq!(context.field(2, 26, 5), INPUT_INVALID, "told at once");
                assert_eq!(voice.head.is_some(), seams.carry && (in_hold || seams.keep_dry), "the frame waits");
                assert_eq!(voice.ended, !in_hold && !seams.keep_dry);
                // The title fills input 1 and marks it valid.
                context.set_field(0, 21, 1, 1);
                out.extend(decode_out(context, &mut voice, seams, true));
                let counts = seam::get();
                if seams.carry && (in_hold || seams.keep_dry) {
                    assert_eq!(out, reference, "the stream across the refill");
                    assert!(counts[seam::HELD] > before[seam::HELD]);
                } else {
                    assert_ne!(out, reference, "the seam");
                }
                if !in_hold {
                    late.push(out);
                }
            }
        }
        assert_eq!(late[1], late[0], "LARP_XMA_CARRY alone past the hold is as off");
        for block in [whole.0, first.0, second.0] {
            ApuFree(block);
        }
    }

    /// An input that does not go on with the frame (another stream) is read from its first
    /// frame as before, the frame dropped and counted: the samples are the same as off.
    #[test]
    fn an_input_that_does_not_go_on_with_the_frame_is_read_as_before() {
        let stream = noise_xma(0x2545_f491_4f6c_dd1d, 4);
        let foreign = noise_xma(0x1234_5678_9abc_def1, 2);
        let (first, second) = (on_heap(&stream[..2 * xma::PACKET_BYTES]), on_heap(&foreign));
        let mut outputs = Vec::new();
        for seams in [OFF, CARRY, KEEP] {
            let before = seam::get();
            let mut words = [0u32; 16];
            let context = xma_words(&mut words, [(first.1, 2), (second.1, 2)], 3);
            let mut voice = voice(0);
            outputs.push((decode_out(context, &mut voice, seams, true), voice.trace.frames));
            if seams.carry {
                assert!(seam::get()[seam::OTHER] > before[seam::OTHER]);
            }
        }
        assert!(outputs[0].0.iter().any(|&x| x != 0));
        assert_eq!(outputs[1], outputs[0]);
        assert_eq!(outputs[2], outputs[0]);
        ApuFree(first.0);
        ApuFree(second.0);
    }

    /// A voice dry in the middle of a frame whose title refills the same input in place within
    /// the hold: read on from where the frame left it, the stream of one buffer. A title that
    /// sets another read position (a seek) is read from there, the frame let go, as off.
    #[test]
    fn a_voice_refilled_in_place_goes_on_unless_read_from_elsewhere() {
        let stream = noise_xma(0x9e37_79b9_7f4a_7c15, 4);
        let whole = on_heap(&stream);
        let (head, tail) = stream.split_at(2 * xma::PACKET_BYTES);
        let (first, second) = (on_heap(head), on_heap(tail));
        let reference = one_buffer(whole.1, 4, OFF).0;
        let seek = 32 + xma::packet(tail, 0).unwrap().first_frame_bit;
        let mut seeks = Vec::new();
        for seams in [OFF, CARRY] {
            for at in [None, Some(seek)] {
                let before = seam::get();
                let mut words = [0u32; 16];
                let context = xma_words(&mut words, [(first.1, 2), (0, 0)], 1);
                let mut voice = voice(0);
                let mut out = decode_out(context, &mut voice, seams, false);
                assert_eq!(voice.head.is_some(), seams.carry, "ran dry in the middle of a frame");
                context.set(5, second.1);
                context.set_field(0, 0, 12, 2);
                if let Some(at) = at {
                    context.set_field(2, 0, 26, at);
                }
                context.set_field(0, 20, 1, 1);
                out.extend(decode_out(context, &mut voice, seams, true));
                match (seams.carry, at) {
                    (true, None) => assert_eq!(out, reference, "refilled in place"),
                    (true, Some(_)) => {
                        assert!(seam::get()[seam::LET_GO] > before[seam::LET_GO]);
                        seeks.push(out);
                    }
                    (false, Some(_)) => seeks.push(out),
                    // (Off reads a buffer refilled in place from where the frame began in the
                    // old one: not compared.)
                    (false, None) => {}
                }
            }
        }
        assert!(seeks[0].iter().any(|&x| x != 0));
        assert_eq!(seeks[1], seeks[0], "a seek reads as off");
        for block in [whole.0, first.0, second.0] {
            ApuFree(block);
        }
    }

    /// The two carries together: a context with an overlap buffer that runs dry in the middle
    /// of a frame keeps the decoder's state there for the next context at once (the phone call
    /// fix) and keeps the frame for a refill of its own; refilled after the hold, it goes on as
    /// one buffer would, without the end tail (that went to the overlap buffer).
    #[test]
    fn the_overlap_buffer_and_the_frame_across_the_gap_go_together() {
        let stream = noise_xma(0x2545_f491_4f6c_dd1d, 4);
        let whole = on_heap(&stream);
        let (head, tail) = stream.split_at(2 * xma::PACKET_BYTES);
        let (first, second) = (on_heap(head), on_heap(tail));
        let (overlap, overlap_apu) = on_heap(&[0u8; 0x800]);
        let reference = one_buffer(whole.1, 4, OFF).0;
        let mut words = [0u32; 16];
        let context = xma_words(&mut words, [(first.1, 2), (second.1, 2)], 1);
        context.set(8, overlap_apu);
        let mut voice = voice(0);
        let mut out = decode_out(context, &mut voice, CARRY, true);
        assert!(voice.ended && voice.carried && voice.head.is_some(), "ended, carried, the frame kept");
        let mut next = [0u32; 16];
        let following = Context(next.as_mut_ptr());
        following.set(1, 3 << 27);
        following.set(8, overlap_apu);
        assert!(resume_carry(following, 1, rate(following)).is_some(), "the next context goes on");
        context.set_field(0, 21, 1, 1);
        out.extend(decode_out(context, &mut voice, CARRY, true));
        assert_eq!(out.len() + xma::FRAME_SAMPLES / 2, reference.len());
        assert_eq!(out[..], reference[..out.len()]);
        for block in [whole.0, first.0, second.0, overlap] {
            ApuFree(block);
        }
    }

    /// One turn of the decoder on a voice (`step`, under the voice's lock) writes one block
    /// at most, so a voice's lock is held for a block and the decoder goes round the voices
    /// a block at a time; the turn says whether there may be more.
    #[test]
    fn a_turn_writes_one_block_at_most() {
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 4 * BLOCK_BYTES as u32, 0x100, 2), S_OK);
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(7, output_apu);
        let mut voice = voice(8 * SAMPLES_PER_BLOCK);
        let ring = Mutex::new(Taken::default());
        for turn in 1..=4 {
            assert!(step(0, context, &mut voice, &ring, 0, false), "turn {turn}");
            assert_eq!(voice.trace.produced, turn * SAMPLES_PER_BLOCK, "one block a turn");
        }
        assert_eq!((context.field(0, 27, 5), context.field(1, 31, 1)), (0, 0), "full");
        assert!(!step(0, context, &mut voice, &ring, 0, false), "nothing to do while full");
        ApuFree(output);
    }

    /// A voice whose input is used up, its tail out, and that the title keeps enabled: off,
    /// its ring stays empty and the title never gets the samples it waits for; with
    /// `LARP_XMA_PAD_END` it goes on in silence, a block a turn, until the ring is full, and a
    /// refill still brings the stream back.
    #[test]
    fn an_ended_voice_goes_on_in_silence_only_with_pad_end() {
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 4 * BLOCK_BYTES as u32, 0x100, 2), S_OK);
        // SAFETY: just allocated.
        unsafe { output.cast::<u8>().write_bytes(0x55, 4 * BLOCK_BYTES) };
        for pad_end in [false, true] {
            let mut words = [0u32; 16];
            let context = Context(words.as_mut_ptr());
            context.set(0, 4 << 22);
            context.set(1, 1 << 31 | 3 << 27);
            context.set(7, output_apu);
            let mut voice = voice(0);
            voice.ended = true;
            let ring = Mutex::new(Taken::default());
            let before = count::PADDED.load(std::sync::atomic::Ordering::Relaxed);
            let mut turns = 0;
            while step(0, context, &mut voice, &ring, 0, pad_end) {
                turns += 1;
                assert!(turns <= 4, "past a full ring");
            }
            if pad_end {
                assert_eq!(turns, 4, "silence up to the full ring");
                assert_eq!(context.field(1, 31, 1), 0, "full");
                // SAFETY: the ring.
                let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 4 * BLOCK_BYTES) };
                assert!(ring.iter().all(|&b| b == 0), "silence");
                assert!(count::PADDED.load(std::sync::atomic::Ordering::Relaxed) >= before + 4);
            } else {
                assert_eq!((turns, context.field(0, 27, 5), context.field(1, 31, 1)), (0, 0, 1), "nothing written");
            }
            assert_eq!(voice.trace.produced, if pad_end { 4 * SAMPLES_PER_BLOCK } else { 0 });
        }
        ApuFree(output);
    }

    /// The per-minute counts are taken once: the next take starts from zero.
    #[test]
    fn the_minute_counts_reset_when_taken() {
        count::pass(300);
        count::pass(100);
        count::waited(5_000);
        let first = count::take_minute();
        assert!(first[4] >= 2 && first[5] >= 400 && first[6] >= 300, "{first:?}");
        assert!(first[2] >= 1 && first[3] >= 5_000, "{first:?}");
    }
}

#[cfg(test)]
/// Upstream's tests (gamingwithhomie/larp 1250552dd), fitted to the two locks
/// per context and `LARP_XMA_HOLD_MS`.
mod coprocessor_tests {
    use super::*;

    #[test]
    fn the_coprocessor_table_has_room_after_its_last_method() {
        let bytes = size_of::<AcpMethods>();
        assert!(bytes >= (6 + 8) * 8, "{bytes} bytes of table");
        let table = std::ptr::from_ref(&ACP_METHODS).cast::<*const ()>();
        let mut seen = Vec::new();
        for index in 6..6 + 8 {
            // SAFETY: a `repr(C)` table of function pointers, of at least this many.
            let entry = unsafe { table.add(index).read() };
            assert!(!entry.is_null(), "entry {index}");
            assert!(!seen.contains(&entry), "entry {index} repeats");
            seen.push(entry);
            type Spare = extern "system" fn(*mut Acp) -> HRESULT;
            // SAFETY: a spare entry, which takes the object and returns a result.
            let spare: Spare = unsafe { std::mem::transmute(entry) };
            assert_eq!(
                spare(std::ptr::null_mut()),
                crate::modules::xasync::E_NOTIMPL
            );
        }
    }

    #[test]
    fn heap_maps_every_byte_of_a_block() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0x100, 128, 1), S_OK);
        assert!(apu != 0 && apu.is_multiple_of(128));
        let inner = ptr.cast::<u8>().wrapping_add(0x40).cast_const().cast();
        assert_eq!(ApuMapVirtualAddress(inner), apu + 0x40);
        assert!(ApuIsVirtualAddressValid(ptr, 128));
        assert_eq!(heap_unmap(apu + 4), Some(ptr.cast::<u8>().wrapping_add(4)));
        ApuFree(ptr);
        assert_eq!(ApuMapVirtualAddress(ptr), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0x100, 6, 1), E_INVALIDARG);
    }

    /// The context arrays and the heap exist once per process: tests that
    /// allocate from them run one at a time (a concurrent allocation could
    /// take a freed range a test expects back).
    static CONTEXT_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn heap_reuses_freed_addresses() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut a, mut b, mut c) = (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let (mut apu_a, mut apu_b, mut apu_c) = (0, 0, 0);
        assert_eq!(ApuAlloc(&mut a, &mut apu_a, 0x1000, 0x1000, 1), S_OK);
        assert_eq!(ApuAlloc(&mut b, &mut apu_b, 0x1000, 0x1000, 1), S_OK);
        ApuFree(a);
        assert_eq!(ApuAlloc(&mut c, &mut apu_c, 0x800, 0x800, 1), S_OK);
        // The freed range is free again, whichever part `c` took.
        assert!(
            lock(&HEAP)
                .free
                .iter()
                .any(|(&s, &e)| s <= apu_a + 0x800 && apu_a + 0x1000 <= e)
                || apu_c == apu_a
        );
        assert_eq!(
            ApuMapApuAddress(apu_b + 8),
            b.cast::<u8>().wrapping_add(8).cast()
        );
        assert!(ApuMapApuAddress(0).is_null());
        assert_eq!(
            ApuCreateHeap(64 << 20, 0),
            0x8ACA_0001_u32 as i32,
            "too late"
        );
        ApuFree(b);
        ApuFree(c);
    }

    /// The state of each heap counts what was allocated from it. (Other
    /// tests share the heap, so the counts are lower bounds.)
    #[test]
    fn heap_state_counts_each_heap() {
        let mut ptr = std::ptr::null_mut();
        assert_eq!(ApuAlloc(&mut ptr, std::ptr::null_mut(), 100, 64, 2), S_OK);
        let mut state = ApuHeapState::default();
        assert_eq!(ApuHeapGetState(&mut state, 2), S_OK);
        assert!(state.allocations >= 1 && state.bytes_allocated >= 100, "{state:?}");
        assert_eq!(ApuHeapGetState(&mut state, 3), E_INVALIDARG);
        assert_eq!(ApuHeapGetState(std::ptr::null_mut(), 1), E_INVALIDARG);
        assert_eq!(size_of::<ApuHeapState>(), 20);
        ApuFree(ptr);
    }

    /// Two packets of three silent mono frames each: a fixed one-subframe
    /// layout, no transmitted coefficients.
    fn silent_stream() -> Vec<u8> {
        let mut data = vec![0xffu8; 2 * xma::PACKET_BYTES];
        let mut put = |at: usize, value: u32, width: usize| {
            for i in 0..width {
                let (p, bit) = (at + i, (value >> (width - 1 - i)) & 1);
                data[p / 8] = (data[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
            }
        };
        for packet in 0..2 {
            let base = packet * xma::PACKET_BYTES * 8;
            put(base, 3 << 26, 32);
            for frame in 0..3 {
                let at = base + 32 + frame * 31;
                put(at, 31, 15); // length
                put(at + 15, 0b10, 2); // fixed layout, one 512-sample subframe
                put(at + 17, 0, 8 + 1 + 3 + 2); // gain, no trim, empty subframe
            }
        }
        data
    }

    /// A read block past the end of the ring (6 on a ring of four) is block
    /// 2 of it: a stream that loops forever fills blocks 0 and 1 and the
    /// pass ends. It used to fill the ring for good, holding the voice.
    #[test]
    fn xma_read_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        // SAFETY: the ring was just allocated.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        // As in `xma_contexts_decode_into_their_output_rings`, but looping
        // forever from the first frame to the last, and read block 6.
        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 6);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        // A pass on a thread of its own (the decoding thread runs them too),
        // so that one that never ends fails this test instead of hanging it.
        let (done, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new());
            let _ = done.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            // End it as a full ring would, to release the contexts below.
            context.set_field(1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let (write, writable) = (context.field(0, 27, 5), context.field(1, 31, 1));
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        // Blocks 0 and 1 written (silence), 2 and 3 left for the title.
        assert_eq!((write, writable), (2, 0));
        assert!(ring[..0x200].iter().all(|&b| b == 0));
        assert!(ring[0x200..].iter().all(|&b| b == 0x55));
    }

    /// A write block past the end of the ring (6 on a ring of four) is block
    /// 2 of it: blocks 2, 3 and 0 are filled, up to the read block (1). It
    /// used to write block 6 first, past the ring's end.
    #[test]
    fn xma_write_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x800, 0x100, 2),
            S_OK
        );
        // SAFETY: the allocation was just made: the ring (four blocks) and a guard
        // area after it, which the pass must not touch.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x800) };

        // As in `xma_contexts_decode_into_their_output_rings`, but looping
        // forever from the first frame to the last; write block 6, read block 1.
        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22 | 6 << 27);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 1);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        // A pass on a thread of its own (the decoding thread runs them too),
        // so that one that never ends fails this test instead of hanging it.
        let (done, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new());
            let _ = done.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            // End it as a full ring would, to release the contexts below.
            context.set_field(1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let (write, writable) = (context.field(0, 27, 5), context.field(1, 31, 1));
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x800) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        // Blocks 2, 3 and 0 written (silence), 1 left for the title, and
        // nothing past the ring.
        assert_eq!((write, writable), (1, 0));
        assert!(ring[0x400..].iter().all(|&b| b == 0x55), "written past the ring");
        let block = |n: usize| &ring[n * 0x100..(n + 1) * 0x100];
        assert!([0, 2, 3].iter().all(|&n| block(n).iter().all(|&b| b == 0)));
        assert!(block(1).iter().all(|&b| b == 0x55));
    }

    #[test]
    fn xma_contexts_decode_into_their_output_rings() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));

        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        // SAFETY: the ring was just allocated.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        // As the title sets one up: two packets, input 0 valid, a ring of
        // four blocks, writable, 48 kHz mono, reading from the first frame.
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(7, output_apu);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        xma().pump(&mut Vec::new());
        // Full: all four blocks written (silence), the write block wrapped
        // onto the read block, and the ring no longer writable.
        assert_eq!(context.field(0, 27, 5), 0);
        assert_eq!(context.field(1, 31, 1), 0);
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) };
        assert!(ring.iter().all(|&b| b == 0));

        // Read four blocks at a time until the input has run out and the
        // ring keeps room (the decoding thread may fill it too).
        for _ in 0..20 {
            submit(ADVANCE_XMA_READ, &[1, 4]);
            xma().pump(&mut Vec::new());
            if context.field(2, 31, 1) == 1 && context.field(1, 31, 1) == 1 {
                break;
            }
        }
        // `LARP_XMA_HOLD_MS`: the tail waits for a refill; end the hold and let it out.
        for _ in 0..20 {
            if let Some(voice) = lock(&xma().slots[1].voice).as_mut() {
                voice.dry_since = voice.dry_since.map(|_| Instant::now() - std::time::Duration::from_secs(2));
            }
            submit(ADVANCE_XMA_READ, &[1, 4]);
            xma().pump(&mut Vec::new());
            if lock(&xma().slots[1].voice).as_ref().is_some_and(|v| v.ended && v.pcm.is_empty()) {
                break;
            }
        }
        // Six frames and the flushed tail: 3,328 samples, 26 blocks.
        let produced = |x: &Xma| lock(&x.slots[1].voice).as_ref().map(|v| v.trace.produced);
        assert_eq!(produced(&xma()), Some(26 * SAMPLES_PER_BLOCK));
        assert_eq!(context.field(0, 20, 2), 0, "input used up");
        assert_eq!(context.field(2, 26, 5), INPUT_INVALID);

        // A count near `u32::MAX` wraps the read block like any other
        // (3 + 0xffff_ffff blocks on a ring of four is block 2); the sum
        // used to overflow.
        context.set_field(9, 0, 5, 3);
        submit(ADVANCE_XMA_READ, &[1, u32::MAX]);
        assert_eq!(context.field(9, 0, 5), 2);

        submit(DISABLE_XMA, &[1]);
        assert_eq!(produced(&xma()), None);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    /// A read command (the title's mixer thread) never waits for a voice the decoder holds:
    /// it frees the blocks and goes, and the ring is refilled from what is decoded ahead
    /// (`LARP_AUDIO_BUFFER_MS`) once the voice is free.
    #[test]
    fn a_read_command_does_not_wait_for_a_held_voice() {
        let _serial = lock(&CONTEXT_TESTS);
        assert!(tuning().lead_ms > 0, "default");
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2), S_OK);
        // A ring of four blocks, full (write block at the read block, not writable), 48 kHz
        // mono, no input: what is decoded ahead is set by hand.
        context.set(0, 4 << 22);
        context.set(1, 3 << 27);
        context.set(7, output_apu);
        assert!(xma_command(ENABLE_XMA, |i| (i == 0).then_some(1)));
        let xma_now = xma();
        let mut held = lock(&xma_now.slots[1].voice);
        held.as_mut().unwrap().pcm = (0..8 * SAMPLES_PER_BLOCK as i16).collect();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma_command(ADVANCE_XMA_READ, |i| [1, 2].get(i).copied());
            let _ = done.send(());
        });
        let went = finished.recv_timeout(Duration::from_secs(5)).is_ok();
        let (read, write, writable) = (context.field(9, 0, 5), context.field(0, 27, 5), context.field(1, 31, 1));
        drop(held);
        drop(xma_now);
        if went {
            // Free now: the next read command (or the decoding thread) refills the ring.
            xma_command(ADVANCE_XMA_READ, |i| [1, 1].get(i).copied());
        }
        let full = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            context.field(1, 31, 1) == 0
        });
        let left = lock(&xma().slots[1].voice).as_ref().map(|v| v.pcm.len());
        assert!(xma_command(DISABLE_XMA, |i| (i == 0).then_some(1)));
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(went, "the read command waited for the held voice");
        assert_eq!((read, write, writable), (2, 0, 1), "two blocks freed, none written while held");
        assert!(full, "refilled once the voice was free");
        assert_eq!(left, Some(5 * SAMPLES_PER_BLOCK), "three blocks written from what was ahead");
    }

    /// The minute line's census: a voice drained after its end and still enabled over 1 s
    /// later is counted stuck (the title waits for samples it never gets), with its ring's
    /// and decoded-ahead time.
    #[test]
    fn the_census_counts_stuck_voices() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        // A ring of four blocks, two of them filled (write 2, read 0), 48 kHz mono, no input.
        context.set(0, 4 << 22 | 2 << 27);
        context.set(1, 1 << 31 | 3 << 27);
        assert_eq!(xma().census(), Census::default());
        assert!(xma_command(ENABLE_XMA, |i| (i == 0).then_some(1)));
        {
            let x = xma();
            let mut voice = lock(&x.slots[1].voice);
            let voice = voice.as_mut().unwrap();
            voice.ended = true;
            voice.trace.since = Instant::now() - Duration::from_secs(5);
            voice.trace.ended_ms = Some(0);
        }
        let c = xma().census();
        assert!(xma_command(DISABLE_XMA, |i| (i == 0).then_some(1)));
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        // Two blocks of 128 mono samples at 48 kHz: 5 ms.
        assert_eq!(c, Census { enabled: 1, ended: 1, stuck: 1, busy: 0, ring_ms: 5, ahead_ms: 0 });
    }

    /// A context with an overlap buffer keeps its carry there when its
    /// input runs out, instead of flushing it; the next context of the voice
    /// goes on from it, once.
    #[test]
    fn consecutive_contexts_go_on_through_the_overlap_buffer() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        // A small buffer in a block of its own, smaller than the whole carry: the carry used
        // to be refused there, and in a bigger block written past the buffer (larpcity 29ba7abf8).
        let (mut overlap, mut overlap_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut overlap, &mut overlap_apu, 0x100, 0x80, 2), S_OK);
        // SAFETY: the buffer just allocated.
        unsafe { overlap.cast::<u8>().write_bytes(0x55, 0x100) };

        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        // Two packets, input 0 valid, 48 kHz mono, an overlap buffer.
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(8, overlap_apu);
        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::new(),
            skip: 0,
            ended: false,
            dry_since: None,
            carried: false,
            head: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
                stall_said: false,
            },
        };
        for _ in 0..32 {
            if !decode(context, &mut voice) || voice.ended {
                break;
            }
        }
        // `LARP_XMA_HOLD_MS`: held for a refill first, the carry already kept.
        assert!(voice.carried && voice.dry_since.is_some(), "held");
        voice.dry_since = Instant::now().checked_sub(std::time::Duration::from_secs(2));
        decode(context, &mut voice);
        assert!(voice.ended);
        // Six frames, and no tail: it went to the buffer.
        assert_eq!(voice.pcm.len(), 6 * xma::FRAME_SAMPLES);
        // SAFETY: the buffer just allocated.
        let kept = unsafe { std::slice::from_raw_parts(overlap.cast::<u8>(), 0x100) }.to_vec();
        assert_eq!((&kept[..4], kept[4]), (&CARRY_TAG[..], 1));
        assert!(kept[CARRY_MARK_BYTES..].iter().all(|&b| b == 0x55), "written past the marker");

        // The next context, given the same buffer, goes on from it; once.
        let mut next = [0u32; 16];
        let following = Context(next.as_mut_ptr());
        following.set(1, 3 << 27);
        following.set(8, overlap_apu);
        assert!(resume_carry(following, 1, rate(following)).is_some());
        assert!(resume_carry(following, 1, rate(following)).is_none(), "gone on from once");
        // A context of other channels does not take it.
        assert!(save_carry(context, voice.decoder.as_ref().unwrap()));
        assert!(resume_carry(following, 2, 48_000).is_none());

        // A title that copies the buffer's bytes to another buffer: the marker goes with them,
        // and the carry with it.
        let (mut copy, mut copy_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut copy, &mut copy_apu, 0x100, 0x80, 2), S_OK);
        // SAFETY: both buffers are 0x100 bytes.
        unsafe { std::ptr::copy_nonoverlapping(overlap.cast::<u8>(), copy.cast::<u8>(), 0x100) };
        following.set(8, copy_apu);
        assert!(resume_carry(following, 1, rate(following)).is_some(), "went on from the copy");
        ApuFree(input);
        ApuFree(overlap);
        ApuFree(copy);
    }

    /// Past `CARRIES_KEPT` carries the oldest is dropped: its marker then names nothing, so the
    /// context starts afresh rather than going on from another voice's carry; releasing the
    /// contexts drops every kept carry (larpcity 29ba7abf8).
    #[test]
    fn kept_carries_are_bounded_and_fail_closed() {
        let _serial = lock(&CONTEXT_TESTS);
        let decoder = xma::Decoder::new(1, 48_000);
        let (mut a, mut a_apu) = (std::ptr::null_mut(), 0);
        let (mut b, mut b_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut a, &mut a_apu, 0x100, 0x80, 2), S_OK);
        assert_eq!(ApuAlloc(&mut b, &mut b_apu, 0x100, 0x80, 2), S_OK);
        lock(&CARRIES).kept.clear();
        let (mut wa, mut wb) = ([0u32; 16], [0u32; 16]);
        let (ca, cb) = (Context(wa.as_mut_ptr()), Context(wb.as_mut_ptr()));
        ca.set(1, 3 << 27);
        ca.set(8, a_apu);
        cb.set(1, 3 << 27);
        cb.set(8, b_apu);

        assert!(save_carry(ca, &decoder));
        // Each save into `b` over a cleared marker leaves the one before behind.
        for _ in 0..CARRIES_KEPT {
            // SAFETY: the buffer just allocated.
            unsafe { b.cast::<u8>().write_bytes(0, CARRY_MARK_BYTES) };
            assert!(save_carry(cb, &decoder));
        }
        assert_eq!(lock(&CARRIES).kept.len(), CARRIES_KEPT);
        assert!(resume_carry(ca, 1, 48_000).is_none(), "dropped");
        // SAFETY: the buffer just allocated.
        assert_eq!(unsafe { std::slice::from_raw_parts(a.cast::<u8>(), 4) }, [0; 4], "stale marker cleared");
        assert_eq!(lock(&CARRIES).kept.len(), CARRIES_KEPT, "no other carry taken");
        assert!(resume_carry(cb, 1, 48_000).is_some());
        assert!(resume_carry(cb, 1, 48_000).is_none());

        let mut request = ShapeContexts { counts: [0, 0, 0, 0, 1, 0], arrays: [std::ptr::null_mut(); 6], apu: [0; 6] };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        assert!(save_carry(cb, &decoder));
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(lock(&CARRIES).kept.is_empty());
        assert!(resume_carry(cb, 1, 48_000).is_none());
        ApuFree(a);
        ApuFree(b);
    }

    /// A loop over the first two frames, which ends after the second
    /// frame's second subframe and starts two subframes into the first.
    /// Each end of the loop is cut in its own frame.
    #[test]
    fn a_loop_skips_subframes_of_its_first_frame() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };

        // Frames start at bits 32, 63 and 94 of each packet.
        let (first, second, third) = (32, 63, 94);
        let (end_subframe, skip_subframes) = (1, 2);
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        // Two packets, one loop, input 0 valid; 48 kHz mono.
        context.set(0, 2 | 1 << 12 | 1 << 20 | 4 << 22);
        context.set(
            1,
            1 << 31 | 3 << 27 | end_subframe << 12 | skip_subframes << 17,
        );
        context.set(2, first);
        context.set(3, first);
        context.set(4, second);
        context.set(5, input_apu);
        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::new(),
            skip: 0,
            ended: false,
            dry_since: None,
            carried: false,
            head: None,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
                stall_said: false,
            },
        };
        let mut step = |expect_next: u32| {
            let before = voice.pcm.len();
            assert!(decode(context, &mut voice));
            assert_eq!(context.field(2, 0, 26), expect_next);
            voice.pcm.len() - before
        };
        let subframe = xma::SUBFRAME_SAMPLES;
        // Before the loop: the first frame whole.
        assert_eq!(step(second), 4 * subframe);
        // The loop's last frame: its first two subframes, then back.
        assert_eq!(step(first), 2 * subframe, "the loop's last frame");
        assert_eq!(context.field(0, 12, 8), 0, "one loop, taken");
        // The loop's first frame again: without its first two subframes.
        assert_eq!(step(second), 2 * subframe, "the loop's first frame");
        // No loops left: both frames whole, and on to the third.
        assert_eq!(step(third), 4 * subframe);
        ApuFree(input);
    }

    #[test]
    fn full_message_queues_count_drops() {
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 16, 2), S_OK);
        let mask = COMMAND_COMPLETED;
        assert_eq!(
            (m.submit)(
                acp,
                REGISTER_MESSAGES,
                0,
                u32::MAX,
                (&raw const mask).cast(),
                0
            ),
            S_OK
        );
        for id in 1..=4 {
            assert_eq!((m.submit)(acp, 12, id, u32::MAX, std::ptr::null(), 0), S_OK);
        }
        assert_eq!((m.message_count)(acp), 2);
        let mut message = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!((m.pop_message)(acp, &mut message) && (m.pop_message)(acp, &mut message));
        assert_eq!((m.submit)(acp, 12, 5, u32::MAX, std::ptr::null(), 0), S_OK);
        assert!((m.pop_message)(acp, &mut message));
        let dropped = message.dropped;
        assert_eq!(dropped, 2);
        (m.release)(acp);
    }

    #[test]
    fn startup_as_fmod_does_it() {
        let _serial = lock(&CONTEXT_TESTS);
        // Context arrays: rate conversion, DMA and XMA.
        let mut request = ShapeContexts {
            counts: [0x200, 0, 0, 0x400, 0x200, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(size_of::<ShapeContexts>(), 0x60);
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let arrays = request.arrays;
        assert!(!arrays[0].is_null() && !arrays[3].is_null() && !arrays[4].is_null());
        assert!(arrays[1].is_null());
        // SAFETY: 0x200 rate-conversion contexts of 32 bytes were allocated.
        unsafe { arrays[0].cast::<u8>().write_bytes(0, 0x200 << 5) };

        // Connect, register every message but frame starts, then wait for
        // the registration to be acknowledged.
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x804, 0x804), S_OK);
        let mask = 0xfe_u32;
        let data = (&raw const mask).cast();
        assert_eq!(
            (m.submit)(acp, REGISTER_MESSAGES, 1, u32::MAX, data, 0),
            S_OK
        );
        let mut message = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!((m.pop_message)(acp, &mut message));
        let (kind, dropped) = (message.kind, message.dropped);
        assert_eq!((kind, dropped), (COMMAND_COMPLETED, 0));
        assert_eq!(
            u64::from_le_bytes(message.data[4..12].try_into().unwrap()),
            1
        );
        assert!(!(m.pop_message)(acp, &mut message));
        assert_eq!((m.disconnect)(acp), S_OK);
        assert_eq!((m.message_count)(acp), 1, "disconnected");
        (m.release)(acp);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ShapeContexts, 96, { counts: 0, arrays: 24, apu: 72 });
        assert_layout!(Message, 28, { kind: 0, dropped: 4, usec: 8, data: 12 });
    }
}
