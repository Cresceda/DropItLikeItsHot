//! (memory audit item 2) Which of our buffers lies where in the PC's
//! memory (`DILIH_HOLDERS=1`, off by default; the launcher's `-Diag` sets it).
//!
//! The address-space walk (`copystat::log_memory_map`) groups private and
//! write-combined allocations by size, and run-118 left 6.2 GB of them
//! nameless: 4 of 1,024 MB (2.4 GB committed), 40 of 32 MB (1.25 GB) and 99
//! of 32 MB write-combined (2.5 GB). With this on, every buffer the host maps
//! (upload, shared and mapped card buffers, and the view heaps' CPU sides) is
//! noted with its mapping and the name it is given, until it goes; the walk
//! then prints, per group, its first address and the names of ours found in
//! its allocations, and the bytes of ours by name. A group with none of ours
//! is the driver's or the system's (command allocators, the driver's own
//! heaps), which no buffer of ours maps.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

pub(crate) mod who; // where committed memory lies, whose it is, pages back (DILIH_MEMORY_BREAKDOWN, DILIH_PAGE_BACK)

/// A region of the walk: allocation, start, bytes, committed, type, protection.
type Region = (usize, usize, usize, bool, u32, u32);

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_HOLDERS").is_ok_and(|v| v.trim() == "1"))
}

struct Mapping {
    len: u64,
    name: String,
}

#[derive(Default)]
struct Registry {
    /// Mapped CPU address: what lies there.
    at: BTreeMap<usize, Mapping>,
    /// A resource's interface pointer: its mapped address.
    of: HashMap<usize, usize>,
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    f(REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default))
}

/// A name's kind: up to its first digit or address (names of single buffers
/// carry sizes and addresses).
fn kind(name: &str) -> &str {
    let end = name.find(|c: char| c.is_ascii_digit()).unwrap_or(name.len());
    name[..end].trim_end_matches(['(', ' ', 'x', ':', '#']).trim_end()
}

/// `resource` is mapped at `at` for `len` bytes, as `what` (until it is
/// named, [`named`]). It is let go of when the resource goes.
pub(crate) fn mapped(resource: &ID3D12Resource, at: *mut u8, len: u64, what: &str) {
    if !on() || at.is_null() {
        return;
    }
    let raw = resource.as_raw() as usize;
    with(|r| {
        r.at.insert(at as usize, Mapping { len, name: what.to_owned() });
        r.of.insert(raw, at as usize);
    });
    gone_with(resource, at as usize);
}

/// Memory that is no resource of ours to watch (a view heap's CPU side):
/// noted for the life of the process.
pub(crate) fn region(at: usize, len: u64, what: &str) {
    if on() && at != 0 {
        with(|r| r.at.insert(at, Mapping { len, name: what.to_owned() }));
    }
}

/// Whether the resource of interface pointer `raw` is noted.
pub(crate) fn noted(raw: usize) -> bool {
    on() && with(|r| r.of.contains_key(&raw))
}

/// The resource of interface pointer `raw` is named `name`.
pub(crate) fn named(raw: usize, name: &str) {
    with(|r| {
        if let Some(at) = r.of.get(&raw).copied()
            && let Some(m) = r.at.get_mut(&at)
        {
            m.name = name.to_owned();
        }
    });
}

/// The kinds of ours mapped in `[base, base + len)` and their bytes.
pub(crate) fn kinds_in(base: usize, len: usize) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    with(|r| {
        for (_, m) in r.at.range(base..base.saturating_add(len)) {
            let k = kind(&m.name);
            match out.iter_mut().find(|(n, _)| n == k) {
                Some(e) => e.1 += m.len,
                None => out.push((k.to_owned(), m.len)),
            }
        }
    });
    out
}

/// All we have mapped, by kind: buffers and bytes, biggest first.
pub(crate) fn by_kind() -> Vec<(String, u64, u64)> {
    let mut out: HashMap<String, (u64, u64)> = HashMap::new();
    with(|r| {
        for m in r.at.values() {
            let e = out.entry(kind(&m.name).to_owned()).or_default();
            e.0 += 1;
            e.1 += m.len;
        }
    });
    let mut out: Vec<(String, u64, u64)> = out.into_iter().map(|(k, (n, b))| (k, n, b)).collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.2));
    out
}

/// An object the resource holds and releases when it goes.
#[repr(C)]
struct Gone {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    at: usize,
    raw: usize,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static GONE: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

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
    unsafe { (*this.cast::<Gone>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Gone>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Gone>());
            with(|r| {
                if r.of.get(&gone.raw) == Some(&gone.at) {
                    r.of.remove(&gone.raw);
                    r.at.remove(&gone.at);
                }
            });
        }
        left
    }
}

fn gone_with(resource: &ID3D12Resource, at: usize) {
    const KEY: GUID = GUID::from_u128(0x2b7c_51d4_8e0a_4f6c_9d13_6a5e_0c47_b821);
    let raw = resource.as_raw() as usize;
    let made = Box::into_raw(Box::new(Gone { methods: &GONE.0, references: AtomicU32::new(1), at, raw }));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the resource takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        let _ = resource.SetPrivateDataInterface(&KEY, &object);
    }
}

/// Every how many memory lines (one each 5 s) the address space is walked
/// for the memory map line ([`log_memory_map`]): `DILIH_MEMORY_MAP=<n>` (6:
/// every 30 s, the old default). Unset or `0`: no walk. Every bench sets the
/// frame log, and a walk cost 1.24 ms a frame of `NtQueryVirtualMemory` on
/// its thread (AO207), so it is a diagnostic now.
fn memory_map() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| std::env::var("DILIH_MEMORY_MAP").map_or(0, |v| v.trim().parse().unwrap_or(6)))
}

/// The last walk ([`log_memory_map`]): the bytes committed by kind, and when it ended
/// (`crate::host::now_ms`; 0: none yet).
static LAST_WALK: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// For the memory-by-owner line (`crate::lowvram::owners`): what the last walk found
/// committed, by kind (the title's heaps, views of its pages, its page pool, process heap
/// segments, 4 MiB allocations, write-combined, other private of 1 MB and more, smaller
/// private, mappings at host addresses, programs), and when it ended (ms). `None`: no walk yet.
pub(crate) fn last_walk() -> Option<([u64; 10], u64)> {
    use std::sync::atomic::Ordering::Relaxed;
    let at = LAST_WALK[10].load(Relaxed);
    (at != 0).then(|| (std::array::from_fn(|k| LAST_WALK[k].load(Relaxed)), at))
}

/// Asks where the pages in `asked` (address, answer) are ([`who::page_state`]) and adds the
/// bytes each stands for (kind, bytes, whether it may be read back) to its kind's state;
/// those in a page file that may be read back are noted in `paged` (up to 4 GiB of them).
fn in_memory(asked: &mut Vec<[usize; 2]>, stands: &mut Vec<(usize, u64, bool)>, states: &mut [[u64; 10]; who::STATES], paged: &mut Vec<(usize, usize)>) {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: our own process; `asked` holds that many entries of two
    // words each, as the call fills them in.
    let ok = unsafe {
        K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32)
    } != 0;
    if ok {
        for (a, &(kind, bytes, back)) in asked.iter().zip(stands.iter()) {
            let state = who::page_state(a[1]);
            states[state][kind] += bytes;
            if back && state == who::IN_FILE && paged.len() < 1 << 16 {
                paged.push((a[0], bytes as usize));
            }
        }
    }
    asked.clear();
    stands.clear();
}

/// Logs what the process has committed by kind, from a walk of its address
/// space, and how much of each kind is in physical memory (one page in
/// sixteen is asked about). The kinds tell the title's own memory from
/// ours: the title's heaps and page views lie at console addresses (below
/// 1 TiB), everything the host allocates lies far above. Run 30, seen
/// from outside at 18.0 GB private: 4.6 GB the title's heaps, 2.6 GB in
/// 162 segments of the process heap, 2.7 GB in 707 allocations of 4 MiB
/// (windows of title memory), 0.46 GB the pipeline library's file; mapped
/// and so not private: 6.2 GB the title's page pool, 2.0 GB the driver's
/// shader cache file.
/// shortcut: the walk takes about 0.6 s on a thread of its own, and a
/// query of a region of gigabytes holds up other threads' memory calls
/// for its length (89 ms for the 6.2 GB pool), so it runs with every
/// sixth memory line only.
pub(crate) fn log_memory_map() {
    walk();
}

/// [`log_memory_map`]; the breakdown's line, if its switch is on (`who::BREAKDOWN`).
fn walk() -> Option<String> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_WRITECOMBINE,
        VirtualQuery,
    };
    const KINDS: [&str; 10] = [
        "the title's heaps (private, console addresses)",
        "views of the title's pages (mapped, console addresses)",
        "the title's page pool (mapped, 1 GB and more)",
        "process heap segments (private, 15.8 MB each)",
        "windows of title memory and other 4 MiB allocations",
        "write-combined (buffers shared with the card)",
        "other private allocations of 1 MB and more",
        "other private allocations under 1 MB",
        "files and other mappings at host addresses",
        "programs and libraries",
    ];
    /// Console addresses lie below this.
    const HOST: usize = 1 << 40;
    /// One page asked about stands for this much.
    const STEP: usize = 64 << 10;
    let started = std::time::Instant::now();
    let mut regions: Vec<Region> = Vec::new();
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State != MEM_FREE {
            regions.push((
                m.AllocationBase as usize,
                m.BaseAddress as usize,
                m.RegionSize,
                m.State == MEM_COMMIT,
                m.Type,
                m.Protect,
            ));
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    // Each allocation's whole size, reserved parts included.
    let mut whole: HashMap<usize, usize> = HashMap::new();
    for r in &regions {
        *whole.entry(r.0).or_default() += r.2;
    }
    let kind = |r: &Region| -> usize {
        let size = whole.get(&r.0).copied().unwrap_or(0);
        let console = r.0 < HOST;
        if r.4 == MEM_IMAGE {
            9
        } else if r.4 == MEM_MAPPED {
            match (console, size >= 1 << 30) {
                (false, _) => 8,
                (true, true) => 2,
                (true, false) => 1,
            }
        } else if console {
            0
        } else if size == 0xfd_0000 {
            3
        } else if size == 4 << 20 {
            4
        } else if r.5 & PAGE_WRITECOMBINE != 0 {
            5
        } else if size >= 1 << 20 {
            6
        } else {
            7
        }
    };
    let mut committed = [0u64; 10];
    let mut states = [[0u64; 10]; who::STATES];
    let mut paged: Vec<(usize, usize)> = Vec::new();
    let mut asked: Vec<[usize; 2]> = Vec::with_capacity(4096);
    let mut stands: Vec<(usize, u64, bool)> = Vec::with_capacity(4096);
    for r in regions.iter().filter(|r| r.3) {
        let k = kind(r);
        committed[k] += r.2 as u64;
        // Read back from a page file (`DILIH_PAGE_BACK`): private memory that may be read, not the card's.
        let back = matches!(k, 0 | 3 | 4 | 6 | 7) && r.5 & (PAGE_GUARD | PAGE_NOACCESS) == 0;
        let mut offset = 0;
        while offset < r.2 {
            asked.push([r.1 + offset, 0]);
            stands.push((k, STEP.min(r.2 - offset) as u64, back));
            if asked.len() == 4096 {
                in_memory(&mut asked, &mut stands, &mut states, &mut paged);
            }
            offset += STEP;
        }
    }
    if !asked.is_empty() {
        in_memory(&mut asked, &mut stands, &mut states, &mut paged);
    }
    let present = states[0];
    who::walked(&states, &paged);
    for (kept, bytes) in LAST_WALK.iter().zip(committed) {
        kept.store(bytes, std::sync::atomic::Ordering::Relaxed);
    }
    LAST_WALK[10].store(crate::host::now_ms().max(1), std::sync::atomic::Ordering::Relaxed);
    let text: Vec<String> = (0..KINDS.len())
        .filter(|&k| committed[k] > 0)
        .map(|k| format!("{} {} MB ({} MB in memory)", KINDS[k], committed[k] >> 20, present[k] >> 20))
        .collect();
    tracing::info!(
        target: "dilih_gpu::framelog",
        "memory map ({} regions, {} ms): {}",
        regions.len(),
        started.elapsed().as_millis(),
        text.join("; ")
    );
    // The private allocations the kinds above leave as "other" (and the
    // write-combined ones), grouped by their size: the sizes name their
    // owners (the pipeline library's file to the byte, a snapshot buffer
    // of a title heap's size, the driver's blocks). Committed bytes by
    // allocation first, then allocations by (kind, whole size).
    let mut by_allocation: HashMap<usize, (usize, u64)> = HashMap::new();
    for r in regions.iter().filter(|r| r.3) {
        let k = kind(r);
        if k == 5 || k == 6 {
            by_allocation.entry(r.0).or_insert((k, 0)).1 += r.2 as u64;
        }
    }
    // (memory audit item 2) With `DILIH_HOLDERS=1` each group also
    // names its lowest allocation's address and the buffers of ours mapped in
    // its allocations (none: the driver's or the system's).
    #[derive(Default)]
    struct Group {
        n: u64,
        bytes: u64,
        first: usize,
        ours: Vec<(String, u64)>,
    }
    let holders = on();
    let mut groups: HashMap<(usize, usize), Group> = HashMap::new();
    for (base, &(k, bytes)) in &by_allocation {
        let size = whole.get(base).copied().unwrap_or(0);
        let group = groups.entry((k, size)).or_default();
        group.n += 1;
        group.bytes += bytes;
        group.first = if group.first == 0 { *base } else { group.first.min(*base) };
        if holders {
            for (kind, b) in kinds_in(*base, size) {
                match group.ours.iter_mut().find(|(n, _)| *n == kind) {
                    Some(e) => e.1 += b,
                    None => group.ours.push((kind, b)),
                }
            }
        }
    }
    let mut groups: Vec<((usize, usize), Group)> = groups.into_iter().collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.1.bytes));
    let biggest: Vec<String> = groups
        .iter()
        .take(20)
        .map(|((k, size), g)| {
            let named = if !holders {
                String::new()
            } else if g.ours.is_empty() {
                format!(" [first at {:#x}; none of ours mapped there]", g.first)
            } else {
                let ours: Vec<String> = g.ours.iter().map(|(n, b)| format!("{n} {} MB", b >> 20)).collect();
                format!(" [first at {:#x}; ours: {}]", g.first, ours.join(", "))
            };
            format!(
                "{} of {:.2} MB{}: {} MB{named}",
                g.n,
                *size as f64 / (1 << 20) as f64,
                if *k == 5 { " write-combined" } else { "" },
                g.bytes >> 20
            )
        })
        .collect();
    tracing::info!(
        target: "dilih_gpu::framelog",
        "memory map, other private allocations by size, the {} biggest groups of {} (committed): {}",
        biggest.len(),
        groups.len(),
        biggest.join("; ")
    );
    if holders {
        let kinds: Vec<String> =
            by_kind().iter().map(|(k, n, b)| format!("{k}: {n} {} MB", b >> 20)).collect();
        tracing::info!(target: "dilih_gpu::framelog", "memory map, buffers of ours mapped by the PC (DILIH_HOLDERS), by name: {}", kinds.join("; "));
    }
    who::BREAKDOWN.on().then(|| {
        let line = who::breakdown(&regions, kind, &whole);
        tracing::info!(target: "dilih_gpu::framelog", "{line}");
        line
    })
}

/// With every [`memory_map`]-th memory line: the walk ([`log_memory_map`])
/// on a thread of its own, unless one is still walking.
pub(crate) fn walk_now_and_then() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    static LINES: AtomicU64 = AtomicU64::new(0);
    static WALKING: AtomicBool = AtomicBool::new(false);
    let every = memory_map();
    if every != 0 && LINES.fetch_add(1, Relaxed) % every == every - 1 && !WALKING.swap(true, Relaxed) {
        let walk = std::thread::Builder::new().name("dilih-memory-map".into()).spawn(|| {
            log_memory_map();
            WALKING.store(false, Relaxed);
        });
        if walk.is_err() {
            WALKING.store(false, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn kinds_leave_sizes_and_addresses_out() {
        assert_eq!(super::kind("staging of 0x1f2 128x128x1 f71"), "staging of");
        assert_eq!(super::kind("staging of textures (a block)"), "staging of textures (a block)");
        assert_eq!(super::kind("bytes a submission sends up"), "bytes a submission sends up");
    }
}
