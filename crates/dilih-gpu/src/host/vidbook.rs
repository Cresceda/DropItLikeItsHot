//! (#175, #164) Where our video memory is meant to lie, by pool; the pools
//! shaders read every frame held in the card's memory first; the system's
//! budget-change event; and a line every 5 s.
//!
//! Why: identical runs settled at one of two speeds for the whole run (RTX
//! 5080: 42-46 or 83-95 ms a frame). In the slow ones the card was busy all
//! frame with its memory controller at 2 % and 2-3 GB/s read over the bus:
//! something every frame reads was in the PC's memory. With ray tracing on
//! the passes that trace slowed down and the others did not. Past the budget
//! the system gives the process (`QueryVideoMemoryInfo`), the video memory
//! manager moves allocations of the card's to the PC's memory, the ones of
//! the lowest residency priority first and, among equals, whichever it
//! picks: which allocation went was down to the order things were made in
//! and the budget at the world's load. Every allocation of ours was at the
//! normal priority, the heap's mirror and the ray-tracing structures as much
//! as an idle texture block.
//!
//! What is done here:
//! - Every allocation made through `crate::host::resident` (buffers of
//!   every kind, texture blocks, parked blocks, host textures), the native
//!   ray-tracing buffers (`crate::cardledger`), the graphics heap's mirror
//!   and the heaps opened on title memory are noted by pool, with their
//!   bytes, until they go (an object of ours held in the allocation's
//!   private data, released with it). The pool comes from the heap's
//!   properties and the resource's shape ([`classify`]), or is given.
//! - The pools shaders read or write every frame and that are meant for the
//!   card ([`Pool::hot`]: the heap's mirror, card buffers, CPU-mapped card
//!   buffers, ray-tracing structures and scratch, render and depth targets)
//!   get a high residency priority (`DILIH_HOT_RESIDENCY`: on by default,
//!   `=2` the highest, `=0` off, as before). Textures, texture blocks and
//!   spare leases stay at the normal priority, so they are what the system
//!   moves first. With `DILIH_RESIDENCY_PRIORITY` given (one priority for
//!   all of ours) nothing is set here.
//! - The system's budget-change event (`DILIH_BUDGET_EVENT`, on by default;
//!   `=0` off) wakes a thread of ours that looks at the budget at once and
//!   hands it to the reaction past the budget (`crate::lowvram::evict`),
//!   which otherwise looks once a second.
//! - Every 5 s (`DILIH_VIDMEM_LINE`, on by default; `=0` off), one line:
//!   the card's own memory and the PC's shared memory, in use against
//!   budget, as the system counts them; ours by pool, meant for the card or
//!   for the PC; and how much of what is meant for the card the system has
//!   moved to the PC's memory, as bounds from those counts ([`moved`]).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

pub(crate) mod kinds;
pub(crate) use kinds::Kind;

const MB: u64 = 1 << 20;

/// What an allocation of ours is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Pool {
    /// The graphics heap's mirror (`crate::heap_twin`, a GPU upload heap).
    HeapMirror,
    /// Buffers in the card's memory that shaders may write (card copies of
    /// title buffers, indirect arguments, our scratch).
    CardBuffers,
    /// Buffers in card memory the CPU maps (windows on the bar, card copies
    /// filled through the bus, the send ring on the card).
    MappedCard,
    /// Native ray-tracing structures.
    RtStructures,
    /// Their build scratch.
    RtScratch,
    /// Buffers of the ray-tracing path given back to its leases, idle.
    RtSpare,
    /// Render and depth targets and textures shaders write.
    Targets,
    /// Blocks textures are placed in (and page heaps).
    TextureBlocks,
    /// Other textures of ours (committed).
    Textures,
    /// Other buffers in the card's memory.
    OtherLocal,
    /// Heaps under the card's images of title memory kept by the write watch
    /// (`crate::pool_mirror`, `crate::tiled`): shaders read them every frame,
    /// and they are the card's only copy of what they hold.
    Mirror,
    /// Copies of title buffers in the PC's memory that shaders read and
    /// write (`D3D12_HEAP_TYPE_CUSTOM`, `L0`).
    PcCopies,
    /// Blocks of textures parked in the PC's memory.
    ParkedTextures,
    /// Upload memory (write-combined, the PC's).
    Upload,
    /// Read-back memory (the PC's).
    Readback,
    /// Heaps opened on title memory (renderer port 1, the PC's).
    InPlace,
}

/// How many pools there are.
const POOLS: usize = 16;

const ALL: [Pool; POOLS] = [
    Pool::HeapMirror,
    Pool::CardBuffers,
    Pool::MappedCard,
    Pool::RtStructures,
    Pool::RtScratch,
    Pool::RtSpare,
    Pool::Targets,
    Pool::TextureBlocks,
    Pool::Textures,
    Pool::OtherLocal,
    Pool::Mirror,
    Pool::PcCopies,
    Pool::ParkedTextures,
    Pool::Upload,
    Pool::Readback,
    Pool::InPlace,
];

impl Pool {
    /// Meant for the card's own memory.
    pub(crate) const fn local(self) -> bool {
        !matches!(self, Pool::PcCopies | Pool::ParkedTextures | Pool::Upload | Pool::Readback | Pool::InPlace)
    }

    /// Read or written by shaders every frame, and meant for the card: held
    /// there first ([`hot_priority`]).
    pub(crate) const fn hot(self) -> bool {
        matches!(
            self,
            Pool::HeapMirror
                | Pool::CardBuffers
                | Pool::MappedCard
                | Pool::RtStructures
                | Pool::RtScratch
                | Pool::Targets
                | Pool::OtherLocal
                | Pool::Mirror
        )
    }

    fn name(self) -> &'static str {
        match self {
            Pool::HeapMirror => "heap mirror",
            Pool::CardBuffers => "card buffers",
            Pool::MappedCard => "CPU-mapped card buffers",
            Pool::RtStructures => "RT structures",
            Pool::RtScratch => "RT scratch",
            Pool::RtSpare => "RT spare leases",
            Pool::Targets => "targets",
            Pool::TextureBlocks => "texture blocks",
            Pool::Textures => "textures",
            Pool::OtherLocal => "other",
            Pool::Mirror => "title-memory mirrors",
            Pool::PcCopies => "buffer copies",
            Pool::ParkedTextures => "parked textures",
            Pool::Upload => "upload",
            Pool::Readback => "read-back",
            Pool::InPlace => "title memory in place",
        }
    }

    fn from_index(i: u8) -> Pool {
        ALL[(i as usize).min(POOLS - 1)]
    }
}

/// What [`classify`] looks at: the heap's type and memory pool (raw
/// values of `D3D12_HEAP_TYPE` and `D3D12_MEMORY_POOL`), whether the
/// allocation is a heap, and of a resource whether it is a buffer and
/// whether it may be a target or written by shaders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shape {
    pub(crate) heap_type: i32,
    pub(crate) memory_pool: i32,
    pub(crate) heap: bool,
    pub(crate) buffer: bool,
    pub(crate) written: bool,
}

/// The pool of an allocation of `shape`.
pub(crate) fn classify(shape: Shape) -> Pool {
    const DEFAULT: i32 = D3D12_HEAP_TYPE_DEFAULT.0;
    const UPLOAD: i32 = D3D12_HEAP_TYPE_UPLOAD.0;
    const READBACK: i32 = D3D12_HEAP_TYPE_READBACK.0;
    const CUSTOM: i32 = D3D12_HEAP_TYPE_CUSTOM.0;
    const GPU_UPLOAD: i32 = D3D12_HEAP_TYPE_GPU_UPLOAD.0;
    const L1: i32 = D3D12_MEMORY_POOL_L1.0;
    let card = match shape.heap_type {
        UPLOAD => return Pool::Upload,
        READBACK => return Pool::Readback,
        GPU_UPLOAD => {
            return if shape.heap { Pool::HeapMirror } else { Pool::MappedCard };
        }
        CUSTOM => shape.memory_pool == L1,
        DEFAULT => true,
        // Unknown types: counted with the card's.
        _ => true,
    };
    match (card, shape.heap, shape.buffer, shape.written) {
        (false, true, _, _) => Pool::ParkedTextures,
        (false, false, true, _) => Pool::PcCopies,
        (false, false, false, _) => Pool::ParkedTextures,
        (true, true, _, _) => Pool::TextureBlocks,
        (true, false, true, true) => Pool::CardBuffers,
        (true, false, true, false) => Pool::OtherLocal,
        (true, false, false, true) => Pool::Targets,
        (true, false, false, false) => Pool::Textures,
    }
}

/// The residency priority `DILIH_HOT_RESIDENCY` asks for the hot pools:
/// unset, empty or `1` high, `2` the highest, `0` none (as before).
pub(crate) fn hot_priority_of(value: Option<&str>) -> Option<D3D12_RESIDENCY_PRIORITY> {
    match value.map(str::trim) {
        Some("0") => None,
        Some("2") => Some(D3D12_RESIDENCY_PRIORITY_MAXIMUM),
        _ => Some(D3D12_RESIDENCY_PRIORITY_HIGH),
    }
}

/// [`hot_priority_of`] the environment, read once; none when
/// `DILIH_RESIDENCY_PRIORITY` (one priority for all of ours) is given.
fn hot_priority() -> Option<D3D12_RESIDENCY_PRIORITY> {
    static PRIORITY: std::sync::OnceLock<Option<D3D12_RESIDENCY_PRIORITY>> = std::sync::OnceLock::new();
    *PRIORITY.get_or_init(|| {
        let global = std::env::var("DILIH_RESIDENCY_PRIORITY").ok().is_some_and(|v| matches!(v.trim(), "1" | "2"));
        if global { None } else { hot_priority_of(std::env::var("DILIH_HOT_RESIDENCY").ok().as_deref()) }
    })
}

/// How much of what is meant for the card the system has moved to the PC's
/// memory, as `(at least, at most)` bytes, from the bytes of ours meant for
/// the card and for the PC (`ours_card`, `ours_pc`) and what the system
/// counts in use in the card's own memory and in the PC's shared memory.
///
/// The card's use holds all of ours that is on it and more (the driver's,
/// the swap chain, what is not noted), so what of ours it cannot hold has
/// gone: the least. The PC's shared use holds all of ours meant for the PC
/// and what was moved there, and more: what is left of it after ours is the
/// most (and never more than all that is meant for the card).
pub(crate) fn moved(ours_card: u64, ours_pc: u64, card_used: u64, pc_used: u64) -> (u64, u64) {
    let most = pc_used.saturating_sub(ours_pc).min(ours_card);
    let least = ours_card.saturating_sub(card_used).min(most);
    (least, most)
}

/// Whether the line is due at `now` (ms) after the last at `last` (0: none
/// yet), every `every` ms.
pub(crate) fn due(last: u64, now: u64, every: u64) -> bool {
    last == 0 || now.saturating_sub(last) >= every
}

/// Bytes alive per pool.
static BYTES: [AtomicU64; POOLS] = [const { AtomicU64::new(0) }; POOLS];
/// Bytes alive at the raised priority.
static RAISED: AtomicU64 = AtomicU64::new(0);
/// Budget-change events seen since the start.
static EVENTS: AtomicU64 = AtomicU64::new(0);

fn add(pool: Pool, bytes: u64) {
    BYTES[pool as usize].fetch_add(bytes, Ordering::Relaxed);
}

fn sub(pool: Pool, bytes: u64) {
    let _ = BYTES[pool as usize].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(bytes)));
}

/// For the memory-by-owner line (`crate::lowvram::owners`): the bytes alive in `pool`.
pub(crate) fn pool_bytes(pool: Pool) -> u64 {
    BYTES[pool as usize].load(Ordering::Relaxed)
}

fn sub_raised(bytes: u64) {
    let _ = RAISED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(bytes)));
}

/// An object the allocation holds and releases when it goes.
#[repr(C)]
struct Noted {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    pool: AtomicU8,
    raised: AtomicU8,
    /// Who made it ([`Kind`]).
    kind: AtomicU8,
    bytes: u64,
    raw: usize,
}

/// The allocation's interface pointer: its [`Noted`] (as an address).
static NOTED: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut HashMap<usize, usize>) -> T) -> T {
    f(NOTED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static METHODS: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    HRESULT(0x8000_4002_u32 as i32)
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Noted>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Noted>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let noted = Box::from_raw(this.cast::<Noted>());
            // Under the lock: a retag finds it there or not at all.
            // Counted only while in the map (one noted twice is not).
            with(|m| {
                if m.get(&noted.raw) == Some(&(this as usize)) {
                    m.remove(&noted.raw);
                    let pool = Pool::from_index(noted.pool.load(Ordering::Relaxed));
                    kinds::sub(pool, Kind::from_index(noted.kind.load(Ordering::Relaxed)), noted.bytes);
                    sub(pool, noted.bytes);
                    if noted.raised.load(Ordering::Relaxed) != 0 {
                        sub_raised(noted.bytes);
                    }
                }
            });
        }
        left
    }
}

/// The key of the private data the [`Noted`] object is held under.
const KEY: GUID = GUID::from_u128(0x6f1e_93a2_4c7d_4b05_a8e1_2d9c_57b3_0e64);

/// `pageable`'s shape and bytes, from the heap's properties and the
/// resource's description.
fn shape_of(device: &ID3D12Device, pageable: &ID3D12Pageable) -> Option<(Shape, u64)> {
    if let Ok(heap) = pageable.cast::<ID3D12Heap>() {
        // SAFETY: a live heap.
        let desc = unsafe { heap.GetDesc() };
        let shape = Shape {
            heap_type: desc.Properties.Type.0,
            memory_pool: desc.Properties.MemoryPoolPreference.0,
            heap: true,
            ..Shape::default()
        };
        return Some((shape, desc.SizeInBytes));
    }
    let resource = pageable.cast::<ID3D12Resource>().ok()?;
    let mut properties = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a live resource; a reserved one (no heap) refuses and is not noted.
    unsafe { resource.GetHeapProperties(Some(&mut properties), None) }.ok()?;
    // SAFETY: a live resource.
    let desc = unsafe { resource.GetDesc() };
    let buffer = desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER;
    let written = (desc.Flags
        & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
            | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
            | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS))
        .0
        != 0;
    let bytes = if buffer {
        desc.Width
    } else {
        // SAFETY: a description the device made a resource of.
        unsafe { device.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes
    };
    let shape = Shape {
        heap_type: properties.Type.0,
        memory_pool: properties.MemoryPoolPreference.0,
        heap: false,
        buffer,
        written,
    };
    Some((shape, bytes))
}

/// Raises `pageable` if `pool` is hot (and meant for the card); whether it
/// was raised. Nothing is ever lowered here: a buffer given back to a lease
/// (`crate::cardledger`) stays raised for its next use, without a call to
/// the system each time.
fn prioritise(device: &ID3D12Device, pageable: &ID3D12Pageable, pool: Pool) -> bool {
    let Some(priority) = hot_priority() else { return false };
    if !(pool.hot() && pool.local()) {
        return false;
    }
    let Ok(device) = device.cast::<ID3D12Device1>() else { return false };
    // SAFETY: a live heap or resource of the device's; one priority for one object.
    unsafe { device.SetResidencyPriority(1, &Some(pageable.clone()), &priority) }.is_ok()
}

/// Notes `object`, just made on `device`, in the pool its shape says, and
/// raises it if that pool is hot. Noting an object twice does nothing.
pub(crate) fn made(device: &ID3D12Device, object: &impl Interface) {
    note(device, object, None, Kind::Unnamed, true);
}

/// [`made`], in `pool` whatever its shape says.
pub(crate) fn made_as(device: &ID3D12Device, object: &impl Interface, pool: Pool) {
    note(device, object, Some(pool), Kind::Unnamed, true);
}

/// Books `object`, made outside `crate::host::resident` (a raw allocation of ours), as
/// `kind` in the pool its shape says: counted only, its residency priority left as it is.
/// Booked already: only its kind is set.
pub(crate) fn book<D: Interface>(device: &D, object: &impl Interface, kind: Kind) {
    let Ok(device) = device.cast::<ID3D12Device>() else { return };
    note(&device, object, None, kind, false);
    self::kind(object, kind);
}

/// `object`, noted before, was made by `kind` ([`kinds`]): its bytes count there from now
/// on. Not noted: nothing.
pub(crate) fn kind(object: &impl Interface, kind: Kind) {
    let Ok(pageable) = object.cast::<ID3D12Pageable>() else { return };
    let raw = pageable.as_raw() as usize;
    with(|m| {
        let Some(&at) = m.get(&raw) else { return };
        // SAFETY: in the map, so alive (its release takes it out under this lock).
        let noted = unsafe { &*(at as *const Noted) };
        let was = Kind::from_index(noted.kind.swap(kind as u8, Ordering::Relaxed));
        if was != kind {
            let pool = Pool::from_index(noted.pool.load(Ordering::Relaxed));
            kinds::sub(pool, was, noted.bytes);
            kinds::add(pool, kind, noted.bytes);
        }
    });
}

fn note(device: &ID3D12Device, object: &impl Interface, pool: Option<Pool>, kind: Kind, raise: bool) {
    let Ok(pageable) = object.cast::<ID3D12Pageable>() else { return };
    let raw = pageable.as_raw() as usize;
    if with(|m| m.contains_key(&raw)) {
        return;
    }
    let Some((shape, bytes)) = shape_of(device, &pageable) else { return };
    let pool = pool.unwrap_or_else(|| classify(shape));
    let raised = raise && prioritise(device, &pageable, pool);
    let made = Box::into_raw(Box::new(Noted {
        methods: &METHODS.0,
        references: AtomicU32::new(1),
        pool: AtomicU8::new(pool as u8),
        raised: AtomicU8::new(raised as u8),
        kind: AtomicU8::new(kind as u8),
        bytes,
        raw,
    }));
    let fresh = with(|m| {
        if m.contains_key(&raw) {
            return false;
        }
        m.insert(raw, made as usize);
        add(pool, bytes);
        kinds::add(pool, kind, bytes);
        if raised {
            RAISED.fetch_add(bytes, Ordering::Relaxed);
        }
        true
    });
    // SAFETY: a COM object of ours with one reference, which `object` here
    // takes and drops at the end; the allocation takes its own and releases
    // it when it goes. Not held (the call failed, or someone noted it in
    // between): it goes with `object`, counted out if it was counted in.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if fresh && pageable.SetPrivateDataInterface(&KEY, &object).is_err() {
            tracing::debug!("video memory book: an allocation took no private data");
        }
    }
}

/// The `n` largest allocations of ours alive of `least` bytes or more, largest first: their
/// pool, maker and bytes (`kinds::largest_text`: what single allocations of 1 GB in the
/// process's private memory are, if ours).
fn largest(n: usize, least: u64) -> Vec<(Pool, Kind, u64)> {
    let mut found: Vec<(Pool, Kind, u64)> = with(|m| {
        m.values()
            .filter_map(|&at| {
                // SAFETY: in the map, so alive (its release takes it out under this lock).
                let noted = unsafe { &*(at as *const Noted) };
                (noted.bytes >= least).then(|| {
                    let pool = Pool::from_index(noted.pool.load(Ordering::Relaxed));
                    (pool, Kind::from_index(noted.kind.load(Ordering::Relaxed)), noted.bytes)
                })
            })
            .collect()
    });
    found.sort_by_key(|&(_, _, bytes)| std::cmp::Reverse(bytes));
    found.truncate(n);
    found
}

/// `resource`, noted before, is in `pool` from now on (raised if `pool` is
/// hot and it was not).
pub(crate) fn retag(resource: &ID3D12Resource, pool: Pool) {
    let Ok(pageable) = resource.cast::<ID3D12Pageable>() else { return };
    let raw = pageable.as_raw() as usize;
    let moved = with(|m| {
        let at = *m.get(&raw)?;
        // SAFETY: in the map, so alive (its release takes it out under this lock).
        let noted = unsafe { &*(at as *const Noted) };
        let was = Pool::from_index(noted.pool.swap(pool as u8, Ordering::Relaxed));
        if was == pool {
            return None;
        }
        sub(was, noted.bytes);
        add(pool, noted.bytes);
        let kind = Kind::from_index(noted.kind.load(Ordering::Relaxed));
        kinds::sub(was, kind, noted.bytes);
        kinds::add(pool, kind, noted.bytes);
        Some((at, noted.bytes, noted.raised.load(Ordering::Relaxed) != 0))
    });
    let Some((at, bytes, false)) = moved else { return };
    let Some(host) = super::made_host() else { return };
    if !prioritise(&host.device, &pageable, pool) {
        return;
    }
    with(|m| {
        if m.get(&raw) == Some(&at) {
            // SAFETY: as above.
            let noted = unsafe { &*(at as *const Noted) };
            if noted.raised.swap(1, Ordering::Relaxed) == 0 {
                RAISED.fetch_add(bytes, Ordering::Relaxed);
            }
        }
    });
}

/// `DILIH_VIDMEM_LINE` (on by default; `=0` off).
fn line_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_VIDMEM_LINE").ok().is_none_or(|v| v.trim() != "0"))
}

/// `DILIH_BUDGET_EVENT` (on by default; `=0` off).
fn budget_event_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_BUDGET_EVENT").ok().is_none_or(|v| v.trim() != "0"))
}

/// The line's text, from both memory groups (`[budget, use, ..]` for the
/// card's own and the PC's shared) and the bytes per pool (in [`ALL`]'s order).
pub(crate) fn line_text(own: [u64; 2], shared: [u64; 2], bytes: &[u64; POOLS], raised: u64, events: u64, priority: &str) -> String {
    let (card, pc): (Vec<_>, Vec<_>) = ALL.iter().zip(bytes).partition(|(p, _)| p.local());
    let total = |v: &[(&Pool, &u64)]| v.iter().map(|(_, b)| **b).sum::<u64>();
    let list = |v: &[(&Pool, &u64)]| v.iter().map(|(p, b)| format!("{} {}", p.name(), **b / MB)).collect::<Vec<_>>().join(", ");
    let (ours_card, ours_pc) = (total(&card), total(&pc));
    let (least, most) = moved(ours_card, ours_pc, own[1], shared[1]);
    format!(
        "video memory by pool (DILIH_VIDMEM_LINE, every 5 s): the card's own {} MB in use of a budget of {} MB ({} %), \
         the PC's shared with the card {} MB in use of {} MB; ours meant for the card {} MB ({}); ours in the PC's memory {} MB ({}); \
         of ours meant for the card the system moved to the PC's memory at least {} MB, at most {} MB; held first at {} residency \
         (DILIH_HOT_RESIDENCY) {} MB; budget-change events {} (DILIH_BUDGET_EVENT)",
        own[1] / MB,
        own[0] / MB,
        own[1].saturating_mul(100).checked_div(own[0]).unwrap_or(0),
        shared[1] / MB,
        shared[0] / MB,
        ours_card / MB,
        list(&card),
        ours_pc / MB,
        list(&pc),
        least / MB,
        most / MB,
        priority,
        raised / MB,
        events
    )
}

/// Last line (ms) and last warning of memory moved (ms).
static LAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Once a second, from the host's sweep: starts the budget-change thread
/// once, and makes the line when it is due.
pub(crate) fn tick() {
    start_budget_event();
    if !line_on() {
        return;
    }
    let now = super::now_ms().max(1);
    let last = LAST[0].load(Ordering::Relaxed);
    if !due(last, now, 5_000) || LAST[0].compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let Some(host) = super::made_host() else { return };
    let Some([own, shared]) = host.video_memory_groups() else { return };
    let bytes: [u64; POOLS] = std::array::from_fn(|i| BYTES[i].load(Ordering::Relaxed));
    let priority = match hot_priority() {
        Some(p) if p == D3D12_RESIDENCY_PRIORITY_MAXIMUM => "the highest",
        Some(_) => "high",
        None => "normal (off)",
    };
    let raised = RAISED.load(Ordering::Relaxed);
    let events = EVENTS.load(Ordering::Relaxed);
    tracing::info!(
        "{}; {}; {}",
        line_text([own[0], own[1]], [shared[0], shared[1]], &bytes, raised, events, priority),
        kinds::text(&kinds::now()),
        kinds::largest_text(&largest(8, kinds::LARGE))
    );
    let ours = |local: bool| ALL.iter().zip(&bytes).filter(|(p, _)| p.local() == local).map(|(_, b)| *b).sum::<u64>();
    let (least, _) = moved(ours(true), ours(false), own[1], shared[1]);
    if least >= 64 * MB && due(LAST[1].load(Ordering::Relaxed), now, 60_000) {
        LAST[1].store(now, Ordering::Relaxed);
        tracing::warn!(
            "the system moved at least {} MB of our memory meant for the card to the PC's memory (the card's own {} MB in use of \
             {} MB): what shaders read there crosses the bus every frame",
            least / MB,
            own[1] / MB,
            own[0] / MB
        );
    }
}

/// Starts, once, the thread that waits for the system's budget-change event
/// ([`budget_event_on`]).
fn start_budget_event() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !budget_event_on() {
        return;
    }
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("dilih-budget".into()).spawn(budget_event_thread);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread for the budget-change event");
        }
    });
}

fn budget_event_thread() {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    let Some(host) = super::made_host() else { return };
    let Some(adapter) = host.adapter.as_ref() else { return };
    // SAFETY: an event of ours, registered with our own adapter, waited for
    // on this thread for the life of the process.
    unsafe {
        let Ok(event) = CreateEventW(None, false, false, None) else { return };
        match adapter.RegisterVideoMemoryBudgetChangeNotificationEvent(event) {
            Ok(_cookie) => tracing::info!(
                "the card's budget looked at as soon as the system changes it (DILIH_BUDGET_EVENT; =0: once a second only)"
            ),
            Err(e) => {
                tracing::warn!(error = %e, "no budget-change event: the budget is looked at once a second");
                let _ = CloseHandle(event);
                return;
            }
        }
        while WaitForSingleObject(event, INFINITE) == WAIT_OBJECT_0 {
            EVENTS.fetch_add(1, Ordering::Relaxed);
            // (The look says a change of 256 MB or more itself.)
            let memory = host.video_memory();
            crate::lowvram::evict::tick(memory);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(heap_type: D3D12_HEAP_TYPE, memory_pool: D3D12_MEMORY_POOL, heap: bool, buffer: bool, written: bool) -> Shape {
        Shape { heap_type: heap_type.0, memory_pool: memory_pool.0, heap, buffer, written }
    }

    #[test]
    fn pools_come_from_heap_properties_and_shape() {
        let unknown = D3D12_MEMORY_POOL_UNKNOWN;
        // The heap's mirror and CPU-mapped card buffers.
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_GPU_UPLOAD, unknown, true, false, false)), Pool::HeapMirror);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_GPU_UPLOAD, unknown, false, true, true)), Pool::MappedCard);
        // Default heaps: texture blocks; buffers written or not; targets and textures.
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_DEFAULT, unknown, true, false, false)), Pool::TextureBlocks);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_DEFAULT, unknown, false, true, true)), Pool::CardBuffers);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_DEFAULT, unknown, false, true, false)), Pool::OtherLocal);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_DEFAULT, unknown, false, false, true)), Pool::Targets);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_DEFAULT, unknown, false, false, false)), Pool::Textures);
        // Custom heaps in the PC's memory (L0) and in the card's (L1).
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0, false, true, true)), Pool::PcCopies);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0, true, false, false)), Pool::ParkedTextures);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L1, false, true, true)), Pool::CardBuffers);
        // Upload and read-back.
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_UPLOAD, unknown, false, true, false)), Pool::Upload);
        assert_eq!(classify(shape(D3D12_HEAP_TYPE_READBACK, unknown, false, true, false)), Pool::Readback);
    }

    #[test]
    fn hot_pools_are_the_cards_and_read_every_frame() {
        for pool in ALL {
            if pool.hot() {
                assert!(pool.local(), "{pool:?} hot but not meant for the card");
            }
        }
        assert!(Pool::HeapMirror.hot() && Pool::RtStructures.hot() && Pool::RtScratch.hot() && Pool::Targets.hot());
        assert!(Pool::CardBuffers.hot() && Pool::MappedCard.hot() && Pool::Mirror.hot());
        // What the system may move first.
        assert!(!Pool::TextureBlocks.hot() && !Pool::Textures.hot() && !Pool::RtSpare.hot());
        assert!(!Pool::Upload.local() && !Pool::PcCopies.local() && !Pool::InPlace.local());
        // Every pool's index comes back as itself.
        for (i, pool) in ALL.iter().enumerate() {
            assert_eq!(*pool as usize, i);
            assert_eq!(Pool::from_index(i as u8), *pool);
        }
    }

    #[test]
    fn the_switch_picks_the_priority() {
        assert_eq!(hot_priority_of(None), Some(D3D12_RESIDENCY_PRIORITY_HIGH));
        assert_eq!(hot_priority_of(Some("1")), Some(D3D12_RESIDENCY_PRIORITY_HIGH));
        assert_eq!(hot_priority_of(Some(" 2 ")), Some(D3D12_RESIDENCY_PRIORITY_MAXIMUM));
        assert_eq!(hot_priority_of(Some("0")), None);
    }

    #[test]
    fn moved_memory_is_bounded_by_both_groups() {
        const G: u64 = 1 << 30;
        // All of ours fits on the card and the PC's use is ours: nothing moved.
        assert_eq!(moved(10 * G, 2 * G, 11 * G, 2 * G), (0, 0));
        // The card holds 1 GB less than ours meant for it, and the PC holds 1.5 GB past ours.
        assert_eq!(moved(12 * G, 2 * G, 11 * G, 7 * G / 2), (G, 3 * G / 2));
        // The most is never more than all that is meant for the card.
        assert_eq!(moved(G, 0, 0, 9 * G), (G, G));
        // Counts off (the PC's use under ours): the least is held to the most.
        assert_eq!(moved(12 * G, 3 * G, 11 * G, 2 * G), (0, 0));
    }

    #[test]
    fn the_line_is_due_every_five_seconds() {
        assert!(due(0, 1, 5_000));
        assert!(!due(10_000, 14_999, 5_000));
        assert!(due(10_000, 15_000, 5_000));
        assert!(!due(10_000, 9_000, 5_000));
    }

    #[test]
    fn the_line_says_both_groups_and_every_pool() {
        let mut bytes = [0u64; POOLS];
        bytes[Pool::HeapMirror as usize] = 174 * MB;
        bytes[Pool::TextureBlocks as usize] = 8_000 * MB;
        bytes[Pool::Upload as usize] = 500 * MB;
        let text = line_text([15_000 * MB, 7_000 * MB], [15_000 * MB, 900 * MB], &bytes, 174 * MB, 3, "high");
        assert!(text.contains("the card's own 7000 MB in use of a budget of 15000 MB (46 %)"), "{text}");
        assert!(text.contains("the PC's shared with the card 900 MB in use of 15000 MB"), "{text}");
        assert!(text.contains("ours meant for the card 8174 MB (heap mirror 174,"), "{text}");
        assert!(text.contains("ours in the PC's memory 500 MB (buffer copies 0"), "{text}");
        // The card holds 1,174 MB less than ours meant for it, the PC 400 MB past ours: 400 at least and at most.
        assert!(text.contains("at least 400 MB, at most 400 MB"), "{text}");
        assert!(text.contains("held first at high residency (DILIH_HOT_RESIDENCY) 174 MB; budget-change events 3"), "{text}");
        for pool in ALL {
            assert!(text.contains(pool.name()), "{text} lacks {}", pool.name());
        }
    }
}
