//! (#127 DXR-2, first part) `VICTORY_DXR=1`: the instances of the title's
//! top-level builds, read from the upload memory its CPU wrote them to, as
//! the host's top level would take them, and the bottom levels they name
//! (what a host structure per bottom level would be kept for). Counted and
//! said every ten seconds with the title-memory line; nothing is built yet.
//!
//! (Part 2b) Each bottom level seen the first time is listed as triangles
//! ([`victory_shader::bvh::triangle_list`]) from what the CPU sees of title
//! memory, for the host build. That view is not current for most: the
//! builder's results stay on the card (`memory.rs`), so a static structure
//! is still packed there and a built one is the title's old bytes; those are
//! counted as unreadable.
//!
//! (Part 2c) With each line, those listed since are built on the card
//! ([`crate::dxr_build::Builder`]) and their vertices dropped.
//!
//! (Part 3) In the same list, a top level from the last instances read whose
//! bottom level is built, pointed at the host's bottom levels. Nothing
//! traces it yet.
//!
//! (DXR-3, first part) The builder compiles the shadow ray query kernel
//! ([`crate::dxr_trace::Shadows`]); the line says whether it could.
//!
//! (DXR-3, second part) The title's trace programs (`image_bvh*`), said
//! with their bindings when made (`pipeline.rs`), and their dispatches per
//! frame in a second line: what replacing them with the kernel needs.
//! `VICTORY_DXR_REPLACE=<hash>[,<hash>..]` names the programs to replace;
//! their dispatches are only counted on that line for now (which buffers
//! carry a title program's rays and results is not known until a report
//! names them, #131), and still run as the title's.
//!
//! (DXR-3, self-check) With each top level, up to [`AIMED`] rays from just
//! above a triangle of a bottom level (moved by its instance) straight at it,
//! through the kernel; the next line says how many hit. Every one should:
//! fewer means the mirror (lists, transforms, flags, top level) is wrong.
//!
//! (DXR-2, card lists) One the CPU's view cannot list is tried once more from
//! the card: once every host submission begun by the line after it was named
//! has finished ([`crate::host::submissions`]), up to [`SPAN`] bytes from its
//! address are copied, page by page, out of the copies the card's shaders
//! read title memory from (arena pages, title buffers' copies: `memory.rs`)
//! in the builder's next run, and walked the same way once that is done.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use victory_shader::bvh::{TriangleList, node_address, triangle_list};

/// Nodes a bottom level's walk reads at most.
const NODES: usize = 1 << 14;

/// Bytes from a bottom level's address copied from the card for its walk.
// shortcut: what NODES nodes of 128 bytes take, though a node pointer may go
// further; read the structure's size from its header if lists come out cut.
const SPAN: u64 = NODES as u64 * 128;

/// Bytes copied from the card per builder run at most.
// shortcut: a run's worth at a line; copy more often if lists come late.
const FETCH: u64 = 64 << 20;

/// Self-check rays per top level at most.
const AIMED: usize = 64;

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn length(a: [f32; 3]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// The list's largest triangle (the self-check aims at it), if any has an area.
fn sample(vertices: &[[[f32; 3]; 3]]) -> Option<[[f32; 3]; 3]> {
    let area = |t: &[[f32; 3]; 3]| length(cross(sub(t[1], t[0]), sub(t[2], t[0])));
    vertices.iter().filter(|t| area(t).is_finite()).max_by(|a, b| area(a).total_cmp(&area(b))).copied().filter(|t| area(t) > 0.0)
}

/// Up to `most` rays (with the bottom level each is for), spread over the
/// instances a ray can see (mask set) whose bottom level has a sample: from
/// just above the middle of the sample, moved by the instance, straight at it.
fn aim(instances: &[Instance], samples: &HashMap<u64, [[f32; 3]; 3]>, most: usize) -> Vec<(u64, crate::dxr_trace::Ray)> {
    let seen: Vec<_> = instances.iter().filter(|i| i.mask != 0).filter_map(|i| Some((i, samples.get(&i.bottom)?))).collect();
    let step = seen.len().div_ceil(most.max(1)).max(1);
    seen.into_iter()
        .step_by(step)
        .filter_map(|(i, t)| {
            let m = &i.transform;
            let at = |v: [f32; 3]| -> [f32; 3] { std::array::from_fn(|r| m[4 * r] * v[0] + m[4 * r + 1] * v[1] + m[4 * r + 2] * v[2] + m[4 * r + 3]) };
            let w = t.map(at);
            let n = cross(sub(w[1], w[0]), sub(w[2], w[0]));
            let (len, edge) = (length(n), length(sub(w[1], w[0])).max(length(sub(w[2], w[0]))));
            if !(len > 0.0 && len.is_finite()) {
                return None;
            }
            let d = (0.1 * edge).max(1e-3);
            let middle: [f32; 3] = std::array::from_fn(|k| (w[0][k] + w[1][k] + w[2][k]) / 3.0);
            let up = n.map(|x| x / len);
            let origin = std::array::from_fn(|k| middle[k] + up[k] * d);
            Some((i.bottom, crate::dxr_trace::Ray { origin, tmin: 0.0, direction: up.map(|x| -x), tmax: 2.0 * d }))
        })
        .take(most)
        .collect()
}

/// One instance description, laid out as a `D3D12_RAYTRACING_INSTANCE_DESC`
/// (64 bytes; the title's have the bottom level's address in the last 8).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Instance {
    pub(crate) transform: [f32; 12],
    /// 24 bits.
    pub(crate) id: u32,
    pub(crate) mask: u8,
    /// 24 bits.
    pub(crate) contribution: u32,
    pub(crate) flags: u8,
    pub(crate) bottom: u64,
}

impl Instance {
    /// The description as `instances` reads it, naming `bottom` instead.
    pub(crate) fn desc(&self, bottom: u64) -> [u64; 8] {
        let mut w = [0u64; 8];
        for (i, t) in self.transform.iter().enumerate() {
            w[i / 2] |= u64::from(t.to_bits()) << (32 * (i % 2));
        }
        let a = self.id & 0xFF_FFFF | u32::from(self.mask) << 24;
        let b = self.contribution & 0xFF_FFFF | u32::from(self.flags) << 24;
        w[6] = u64::from(a) | u64::from(b) << 32;
        w[7] = bottom;
        w
    }
}

/// Whether GFX10 `code` tests rays against tree nodes (`image_bvh*`).
pub(crate) fn traces(code: &[u8]) -> bool {
    victory_shader::gfx10::decode(code)
        .is_ok_and(|insts| insts.iter().any(|i| i.name().is_some_and(|n| n.starts_with("image_bvh"))))
}

/// (#127) The root view addresses the builder's rehydration dispatches named (LeafRehydration,
/// DecompressHeader), with the frame of the last; and since the last line: dispatches of each.
static REHYDRATED: Mutex<Option<(std::collections::BTreeMap<u64, (u64, usize, Vec<(usize, u64)>)>, [u64; 2])>> = Mutex::new(None);

/// A rehydration dispatch (`leaf`: LeafRehydration, else DecompressHeader) with root `views`.
pub(crate) fn rehydrated(leaf: bool, views: &[(usize, u64)]) {
    let frame = crate::frame::current();
    let mut r = REHYDRATED.lock().unwrap_or_else(|e| e.into_inner());
    let (map, counts) = r.get_or_insert_with(|| (std::collections::BTreeMap::new(), [0, 0]));
    counts[usize::from(!leaf)] += 1;
    // Each view with its root slot and the dispatch's other views (which is written is told by
    // the slot: LeafRehydration loads and stores through one of them).
    for &(slot, v) in views {
        map.insert(v, (frame, slot, views.to_vec()));
    }
}

/// (#127) Every root view a builder dispatch named (the last to name it): its kernel (the
/// counted name's second word, its hash's first 4 digits for unnamed ones), its slot.
static BUILDER_VIEWS: Mutex<std::collections::BTreeMap<u64, (Arc<str>, usize)>> = Mutex::new(std::collections::BTreeMap::new());

/// A builder dispatch of the program counted as `name` ("builder <kernel> <hash>").
pub(crate) fn builder_views(name: &str, views: &[(usize, u64)]) {
    let mut words = name.split(' ').skip(1);
    let kernel = match (words.next(), words.next()) {
        (Some("?"), Some(h)) => format!("?{}", &h[..h.len().min(4)]),
        (Some(k), _) => k.to_owned(),
        _ => "?".to_owned(),
    };
    let kernel: Arc<str> = kernel.into();
    // A compaction: its first root view the copy it writes, its second the structure it
    // copies (run D14: instances name the first, which does not list; the second lists).
    if &*kernel == "CopyAndCompactBVH" {
        let at = |s: usize| views.iter().find(|v| v.0 == s).map(|v| v.1);
        if let (Some(to), Some(from)) = (at(0), at(1))
            && to != from
        {
            let mut c = COMPACTED.lock().unwrap_or_else(|e| e.into_inner());
            let c = c.get_or_insert_with(HashMap::new);
            if c.len() > 1 << 16 {
                c.clear();
            }
            c.insert(to, from);
        }
    }
    let mut m = BUILDER_VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if m.len() > 1 << 20 {
        m.clear();
    }
    for &(slot, v) in views {
        m.insert(v, (kernel.clone(), slot));
    }
}

/// (#127) Compacted bottom levels: the copy's address -> the structure it was copied from.
static COMPACTED: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

/// The structure the compacted bottom level at `address` was copied from, if a compaction
/// wrote it.
fn compaction_source(address: u64) -> Option<u64> {
    COMPACTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&address).copied()
}

/// The builder view at or nearest below `address` within 16 MiB: "Kernel/slot+distance", or "-".
fn builder_near(address: u64) -> String {
    let m = BUILDER_VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    m.range(..=address).next_back().filter(|(v, _)| address - **v < 16 << 20).map_or("-".to_owned(), |(v, (k, s))| {
        let d = address - v;
        let near = if d == 0 { "+0".to_owned() } else if d <= 0x100 { format!("+{d:#x}") } else { format!("+{}K", d >> 10) };
        format!("{k}/{s}{near}")
    })
}

/// (#127, `VICTORY_DXR_SPLICE`) Since the last line: binds of a spliced program (its top level
/// published, none yet).
static SPLICED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A spliced program bound, with a published top level or none.
pub(crate) fn spliced_bind(published: bool) {
    SPLICED[usize::from(!published)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// (#127) The first dispatches of the builder's top-level steps, said (up to four of each):
/// constants, views (those in an upload block marked "upload": an instance block, with the
/// descriptions the block holds from there to its end), groups.
pub(crate) fn top_build_dispatch(name: &str, constants: &[u32], views: &[(usize, u64)], groups: Option<[u32; 3]>) {
    let raw_views = views;
    static SAID: [std::sync::atomic::AtomicU32; 2] = [const { std::sync::atomic::AtomicU32::new(0) }; 2];
    let which = usize::from(name.contains("SplitInstances"));
    if SAID[which].fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 4 {
        return;
    }
    let views: Vec<String> = views
        .iter()
        .map(|&(s, v)| match crate::upload::block(v as usize) {
            Some((from, len)) => format!("{s}:{v:#x} upload ({} descriptions to the block's end)", (from + len).saturating_sub(v as usize) / 64),
            None => format!("{s}:{v:#x}"),
        })
        .collect();
    tracing::info!(
        "dxr: {name}: constants {}; views {}; groups {groups:?} (VICTORY_DXR=1)",
        constants.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "),
        views.join(" ")
    );
    // (#127, hit identity) The first big top-level build: its base (constant dwords 0-1), its
    // view 0 (perhaps where its leaf instance nodes start, 128 bytes each in instance order, as
    // AMD's builder lays them out) and the first four descriptions' bottom levels, for a probe.
    if name.contains("ComputeInstanceBounds")
        && constants.get(6).is_some_and(|&n| n >= 256)
        && let (Some(&b0), Some(&b1), Some(&d0), Some(&d1)) = (constants.first(), constants.get(1), constants.get(2), constants.get(3))
        && let Some(&(_, leaves)) = raw_views.first()
    {
        let mut probe = TOP_PROBE.lock().unwrap_or_else(|e| e.into_inner());
        if probe.is_none() {
            let descs = u64::from(d0) | u64::from(d1) << 32;
            let n = constants[6].min(1 << 16) as usize;
            let mut w = vec![0u64; n * 8];
            if crate::texture::committed(descs as *const u8, n * 64) {
                crate::host::copy_mapped(w.as_mut_ptr().cast(), descs as *const u8, n * 64, false);
            }
            let all: Vec<u64> = w.chunks_exact(8).map(|d| d[7]).collect();
            let ids: Vec<u64> = w.chunks_exact(8).map(|d| d[6]).collect();
            *probe = Some(TopProbe {
                base: u64::from(b0) | u64::from(b1) << 32,
                leaves,
                count: constants[6],
                descs,
                list: constants.get(4).zip(constants.get(5)).map_or(0, |(&lo, &hi)| u64::from(lo) | u64::from(hi) << 32),
                list_n: constants.get(7).copied().unwrap_or(0).min(1 << 16),
                all: Arc::new(all),
                ids: Arc::new(ids),
            });
        }
    }
    // (Run D15: ComputeInstanceBounds' groups x 32 threads cover dword 6 (3542 in one), and
    // dwords 0-1 and 2-3 are addresses: one should hold the title's instance descriptions.)
    // The first two descriptions at each, from the CPU's view.
    let pair = |i: usize| constants.get(i).zip(constants.get(i + 1)).map(|(&lo, &hi)| u64::from(lo) | u64::from(hi) << 32);
    for (what, at) in [("dwords 0-1", pair(0)), ("dwords 2-3", pair(2))] {
        let Some(at) = at.filter(|&a| (1 << 32..1 << 40).contains(&a)) else { continue };
        let mut w = [0u64; 16];
        let readable = crate::texture::committed(at as *const u8, 128);
        if readable {
            crate::host::copy_mapped(w.as_mut_ptr().cast(), at as *const u8, 128, false);
        }
        let found = instances(&w);
        tracing::info!(
            "dxr: {name}: at {what} {at:#x}: {}; as instance descriptions {} of 2, bottom levels {:x?}; last words {:#x} {:#x} (VICTORY_DXR=1)",
            if readable { "readable" } else { "not in the CPU's view" },
            found.len(),
            found.iter().map(|i| i.bottom).collect::<Vec<_>>(),
            w[7],
            w[15]
        );
    }
}

/// (#127, hit identity) The last big build's descriptions' bottom levels, and since the last line:
/// big builds compared with the one before, positions compared, positions with the same
/// bottom level.
static LAST_DESCS: Mutex<(Vec<u64>, [u64; 3])> = Mutex::new((Vec::new(), [0; 3]));

/// A big top-level build's descriptions (`words`, 8 to one): compared with the last one's.
pub(crate) fn descs_compared(words: &[u64]) {
    if words.len() < 256 * 8 {
        return;
    }
    let now: Vec<u64> = words.chunks_exact(8).map(|d| d[7]).collect();
    let mut l = LAST_DESCS.lock().unwrap_or_else(|e| e.into_inner());
    let (last, counts) = &mut *l;
    if !last.is_empty() {
        counts[0] += 1;
        let n = last.len().min(now.len());
        counts[1] += n as u64;
        counts[2] += (0..n).filter(|&k| last[k] == now[k]).count() as u64;
    }
    *last = now;
}

/// See [`LAST_DESCS`]: (builds, positions, same), taken.
fn descs_counts() -> [u64; 3] {
    std::mem::take(&mut LAST_DESCS.lock().unwrap_or_else(|e| e.into_inner()).1)
}

/// (#127, hit identity) A built top level to look into (see `top_build_dispatch`).
#[derive(Debug, Clone)]
pub(crate) struct TopProbe {
    base: u64,
    leaves: u64,
    count: u32,
    /// The descriptions' address: fetched in the same copy as the leaves (the CPU's view of
    /// them at the build may be older than what the card read).
    descs: u64,
    /// The build's other buffer (`ComputeInstanceBounds` dwords 4-5) and its count (dword 7):
    /// perhaps the sorted list the leaves were made in.
    list: u64,
    list_n: u32,
    /// Every description's bottom level, in order, and its dwords 12-13 (id and mask,
    /// contribution and flags).
    all: Arc<Vec<u64>>,
    ids: Arc<Vec<u64>>,
}

/// The one top level to probe, taken by the mirror once its build is done.
static TOP_PROBE: Mutex<Option<TopProbe>> = Mutex::new(None);

/// (#127) The first rehydration dispatches' root constants, said once each (up to six of each
/// kind): where their buffers' addresses are.
pub(crate) fn rehydration_constants(leaf: bool, constants: &[u32], views: &[(usize, u64)]) {
    static SAID: [std::sync::atomic::AtomicU32; 2] = [const { std::sync::atomic::AtomicU32::new(0) }; 2];
    if SAID[usize::from(!leaf)].fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 6 {
        return;
    }
    let words: Vec<String> = constants.iter().map(|w| format!("{w:08x}")).collect();
    // As 40-bit addresses where two dwords make one (19-20 and 21-22 for LeafRehydration).
    let at = |i: usize| constants.get(i).zip(constants.get(i + 1)).map(|(&lo, &hi)| u64::from(lo) | u64::from(hi & 0xFFFF) << 32);
    tracing::info!(
        "dxr: {} constants ({}): {}; dwords 19-20 as an address {:#x?}, 21-22 {:#x?}; views {} (VICTORY_DXR=1)",
        if leaf { "LeafRehydration" } else { "DecompressHeader" },
        constants.len(),
        words.join(" "),
        at(19),
        at(21),
        views.iter().map(|(s, v)| format!("{s}:{v:#x}")).collect::<Vec<_>>().join(" ")
    );
}

/// The nearest root view a rehydration named at or below `address`, within 256 MiB (a view
/// may be the start of a buffer holding many bottom levels): its address and frame.
fn rehydrated_at(address: u64) -> Option<(u64, u64, usize, Vec<(usize, u64)>)> {
    let r = REHYDRATED.lock().unwrap_or_else(|e| e.into_inner());
    let (m, _) = r.as_ref()?;
    m.range(..=address).next_back().filter(|(v, _)| address - **v < 256 << 20).map(|(v, (f, s, all))| (*v, *f, *s, all.clone()))
}

/// The nearest view a rehydration named above `address` (its distance), for the line.
fn rehydrated_above(address: u64) -> Option<u64> {
    let r = REHYDRATED.lock().unwrap_or_else(|e| e.into_inner());
    let (m, _) = r.as_ref()?;
    m.range(address + 1..).next().map(|(v, _)| v - address)
}

/// Dispatches of trace programs since the last line, by program.
static DISPATCHES: Mutex<Option<HashMap<Arc<str>, u64>>> = Mutex::new(None);

/// A dispatch of the trace program `name` (direct or indirect).
pub(crate) fn dispatched(name: &Arc<str>) {
    let mut d = DISPATCHES.lock().unwrap_or_else(|e| e.into_inner());
    *d.get_or_insert_with(HashMap::new).entry(name.clone()).or_default() += 1;
}

/// The trace dispatches since the last call, per frame, most first, and
/// those of the programs `VICTORY_DXR_REPLACE` names.
fn dispatches(frames: f64) -> String {
    static LISTED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let listed = LISTED.get_or_init(|| listed(&std::env::var("VICTORY_DXR_REPLACE").unwrap_or_default()));
    let d = DISPATCHES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let replace = replaced(&d, listed);
    format!("{}{replace}", said(d, frames))
}

/// The program hashes in `VICTORY_DXR_REPLACE`'s value (comma-separated).
fn listed(text: &str) -> Vec<String> {
    text.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect()
}

/// What of `d` (by `name hash`) is of the programs `listed` names: nothing
/// if none are named.
fn replaced(d: &HashMap<Arc<str>, u64>, listed: &[String]) -> String {
    if listed.is_empty() {
        return String::new();
    }
    let of = |n: &str| n.rsplit(' ').next().is_some_and(|h| listed.iter().any(|l| l == h));
    let (n, m) = d.iter().filter(|(name, _)| of(name)).fold((0, 0), |(n, m), (_, c)| (n + c, m + 1));
    format!("; replace: {n} dispatches of {m} of the {} listed programs matched (not swapped yet)", listed.len())
}

fn said(d: HashMap<Arc<str>, u64>, frames: f64) -> String {
    let mut d: Vec<_> = d.into_iter().collect();
    d.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if d.is_empty() {
        return "none".into();
    }
    d.iter().map(|(n, c)| format!("{n} {:.1}", *c as f64 / frames)).collect::<Vec<_>>().join(", ")
}

/// The pieces of `[address, address + len)` as `locate` gives them (a byte
/// address's copy, offset there, bytes to its page's end), up to the first
/// byte that has none: (copy, offset, bytes).
fn pieces<T>(address: u64, len: u64, locate: impl Fn(u64) -> Option<(T, u64, u64)>) -> Vec<(T, u64, u64)> {
    let (mut out, mut at, end) = (Vec::new(), address, address.saturating_add(len));
    while at < end
        && let Some((copy, offset, n)) = locate(at).filter(|p| p.2 > 0)
    {
        let n = n.min(end - at);
        out.push((copy, offset, n));
        at += n;
    }
    out
}

/// (#127, probe) How far before an instance's node a header is looked for: an instance can
/// name an inner node of a structure (its address ends `..700`, no header there), whose
/// header lies before it.
const BACK: u64 = 64 << 10;

/// (#127, probe) What is found before the node at byte `node` of `bytes` (copied from title
/// address `start`): the nearest header (256-byte aligned, version 1 or 6, bottom-level mark)
/// within [`BACK`], and the triangles listed from the node as a root of each kind under it.
fn probe_report(start: u64, node: u64, bytes: &[u8]) -> String {
    let hex = |w: &[u32; 28]| w.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" ");
    let at_node = words(bytes, node).map(|w| hex(&w)).unwrap_or_default();
    for back in (0..=node.min(BACK)).step_by(256) {
        let at = node - back;
        let Some(h) = words(bytes, at) else { continue };
        let (version, marks) = (h[0] & 0xFFFF, h[0] >> 16);
        if (version == 1 || version == 6) && marks & 0x8000 != 0 {
            let base = start + at;
            let counts: Vec<String> = [5u32, 4, 0, 1, 2, 3]
                .iter()
                .map(|&k| {
                    let root = ((back >> 6) << 3) as u32 | k;
                    let l = triangle_list(base, root, NODES, |a| words(bytes, a.wrapping_sub(start)));
                    format!("{k}:{}{}", l.vertices.len(), if l.truncated { "+" } else { "" })
                })
                .collect();
            return format!(
                "probe node {:#x}: header {back} bytes before at {base:#x} ({}), triangles from the node by kind {}; node: {at_node}",
                start + node,
                hex(&h),
                counts.join(" ")
            );
        }
    }
    format!("probe node {:#x}: no header within {} KiB before; node: {at_node}", start + node, BACK >> 10)
}

/// (#127, root scan) For a structure whose header is not the version-6 layout: its first 56
/// dwords tried as the root node pointer, as given (a box kind), and as a 64-byte offset with
/// either box kind; the three that list the most triangles with finite vertices, with the
/// dword they came from. (The trace programs take the root from the top level's instance
/// node, not from this header, so it may lie anywhere in it.)
fn root_scan(address: u64, bytes: &[u8]) -> String {
    let mut found: Vec<(usize, String, u32)> = Vec::new();
    for half in [0u64, 112] {
        let Some(h) = words(bytes, half) else { continue };
        for (k, &w) in h.iter().enumerate() {
            let i = half as usize / 4 + k;
            let mut tries: Vec<(String, u32)> = Vec::new();
            if (4..=5).contains(&(w & 7)) {
                tries.push((format!("d{i} as pointer"), w));
            }
            if w != 0 && w < (bytes.len() as u32 >> 6) {
                tries.push((format!("d{i} x64 box32"), (w << 3) | 5));
                tries.push((format!("d{i} x64 box16"), (w << 3) | 4));
            }
            for (label, root) in tries {
                let l = triangle_list(address, root, NODES, |a| words(bytes, a.wrapping_sub(address)));
                let good = l.vertices.iter().filter(|t| t.iter().flatten().all(|c| c.is_finite() && c.abs() < 1.0e6)).count();
                if good > 0 {
                    found.push((good, label, root));
                }
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    let best: Vec<String> = found.iter().take(3).map(|(n, l, r)| format!("{l} (root {r:#x}): {n}")).collect();
    format!("roots {address:#x}: {}", if best.is_empty() { "none listed any triangles".to_owned() } else { best.join(", ") })
}

/// The first 28 dwords at byte `at` of `bytes`, if all are there.
fn words(bytes: &[u8], at: u64) -> Option<[u32; 28]> {
    let at = usize::try_from(at).ok()?;
    let b = bytes.get(at..at.checked_add(112)?)?;
    Some(std::array::from_fn(|i| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]])))
}

/// What `memory.rs` takes for a structure's address: 256-byte aligned, in
/// title memory.
fn is_structure(address: u64) -> bool {
    address & 0xFF == 0 && (1 << 32..1 << 37).contains(&address)
}

/// The instances in `words`, 8 to a description; those that name no
/// structure are passed over.
// shortcut: the title does not say how many it wrote, so this reads to the
// block's end (upload memory comes zeroed); count from the build's inputs
// when DXR-2 builds the top level.
pub(crate) fn instances(words: &[u64]) -> Vec<Instance> {
    words
        .chunks_exact(8)
        .filter(|w| is_structure(w[7]))
        .map(|w| {
            let mut transform = [0.0; 12];
            for (i, t) in transform.iter_mut().enumerate() {
                *t = f32::from_bits((w[i / 2] >> (32 * (i % 2))) as u32);
            }
            let (a, b) = (w[6] as u32, (w[6] >> 32) as u32);
            Instance {
                transform,
                id: a & 0xFF_FFFF,
                mask: (a >> 24) as u8,
                contribution: b & 0xFF_FFFF,
                flags: (b >> 24) as u8,
                bottom: w[7],
            }
        })
        .collect()
}

/// The bottom levels seen (address -> frame last named), and what came since
/// the last line.
#[derive(Default)]
pub(crate) struct Mirror {
    bottoms: HashMap<u64, u64>,
    tops: u64,
    instances: u64,
    named: u64,
    new: u64,
    /// The bottom levels that could be listed; the vertices go once built.
    pub(crate) lists: HashMap<u64, TriangleList>,
    /// Each listed one's [`sample`], kept after its vertices go.
    samples: HashMap<u64, [[f32; 3]; 3]>,
    listed: u64,
    triangles: u64,
    skipped: u64,
    truncated: u64,
    unreadable: u64,
    micros: u64,
    /// Those unreadable from the CPU's view, to be copied from the card once
    /// the host's submissions begun by a line (the mark) are done.
    card: Vec<(u64, Option<u64>)>,
    /// Since the last line, from the card: listed, their triangles, still unreadable.
    card_listed: u64,
    card_triangles: u64,
    /// (#127, coverage) Since the last line, of those listed from the card: with no triangle,
    /// cut at the node limit, with pointers skipped.
    card_shape: [u64; 3],
    card_unreadable: u64,
    /// Made with the first line; `Some(None)`: the device cannot.
    builder: Option<Option<crate::dxr_build::Builder>>,
    built: u64,
    failed: u64,
    /// The instances of the last read, for the next top level; gone once built.
    // shortcut: one read's instances (a title may write several top levels a
    // frame); keep them by top level when tracing needs the right one.
    last: Vec<Instance>,
    /// Since the last line: structures unreadable from the card's copy, by [`WHY`].
    card_why: [u64; 6],
    /// Since the last line: the header versions of those that were not version 6.
    versions: std::collections::BTreeMap<u32, u64>,
    /// Since the last line: the first words of up to two not-version-6 ones and
    /// one that listed, to compare their layouts.
    dumps: Vec<String>,
    /// The last top level built from: its instances, and those with a built bottom level.
    top_from: (u64, u64),
    /// (#127, probe) Nodes an instance named with no header there, to be copied from the
    /// card with [`BACK`] bytes before them; the starts of those copies asked for.
    probes: Vec<(u64, Option<u64>)>,
    probe_starts: std::collections::HashSet<u64>,
    /// (#127) Of the last top level's instances: a ray can see them (mask set), of those with a
    /// sample triangle, of those with a built bottom level; and the rays aimed (`aim`).
    aim_from: [u64; 4],
    /// (#127) Since the last line, of the structures the card's copy could not list: those a
    /// rehydration named, rehydrated before the copy was read, and after.
    rehydrated_unread: [u64; 3],
    /// (#127) Unreadable from the card's copy: asked again 60 frames on (address, frame due),
    /// those asked again, and since the last line of those: listed now, still unreadable
    /// while instances still name them, still unreadable and no longer named.
    retry: Vec<(u64, u64)>,
    retried: std::collections::HashSet<u64>,
    retry_counts: [u64; 3],
    /// (#127) Compacted bottom levels waiting on the structure they were copied from (its
    /// address -> theirs), and since the last line: given their source's triangles at once,
    /// sources asked for, given them once the source listed.
    compacted_waiting: HashMap<u64, Vec<u64>>,
    compacted_counts: [u64; 3],
    /// (#127, hit identity) The top level being probed and its fetch's mark; done once dumped.
    top_probe: Option<(TopProbe, Option<u64>)>,
    top_probed: bool,
    /// (#127, hit identity) The probed top level's leaves (from where) and descriptions as the
    /// card's copy gave them, until both are in.
    top_leaves: Option<(u64, Vec<u8>)>,
    /// (#127, coverage) Bottom-level roots by address as the title's top level names them (its
    /// leaves' +60 shifted 8 and +56's low 30 bits), for bottom levels without a header; and
    /// the frame the leaves are copied again from.
    roots: HashMap<u64, u32>,
    next_probe: u64,
    /// Bottom levels asked of the card again once a leaf gave their root (since the start).
    roots_asked: u64,
    /// (#127, coverage) Roots the leaf-map kernel gave (since the start), and the frame it is
    /// read again.
    roots_kernel: u64,
    next_kernel_roots: u64,
    top_descs: Option<Vec<u8>>,
    top_list: Option<Vec<u8>>,
    /// (#127) A builder run between lines ([`Self::run`]): no top level of the builder's own.
    between: bool,
}

impl Mirror {
    /// (#127, hit identity) With the probed top level's leaves and descriptions from one copy:
    /// whether a leaf's index (+112) names the description it was made from (its bottom level
    /// +60, id and flags +48 +52, either 48-byte matrix), whether each index is one leaf's, and
    /// how many of the CPU's descriptions at the build were the card's (the run D28 numbers
    /// used them).
    fn top_leaf_check(&mut self) {
        let (Some((p, _)), Some((from, leaves)), Some(descs)) = (self.top_probe.as_ref(), self.top_leaves.as_ref(), self.top_descs.as_ref()) else {
            return;
        };
        if p.list != 0 && p.list != p.descs && self.top_list.is_none() {
            return;
        }
        let word = |b: &[u8], at: usize| b.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let n = descs.len() / 64;
        let desc_blas = |i: usize| word(descs, 64 * i + 56).zip(word(descs, 64 * i + 60)).map(|(lo, hi)| u64::from(lo) | u64::from(hi) << 32);
        let cpu_same = (0..n.min(p.all.len())).filter(|&i| desc_blas(i) == Some(p.all[i])).count();
        let first = ((p.leaves - from) / 128) as usize;
        let slots = leaves.len() / 128;
        let (mut indexed, mut blas, mut ids, mut first_m, mut second_m, mut close) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        let mut seen = vec![0u8; n];
        let mut dups = 0usize;
        for s in first..slots {
            let at = 128 * s;
            let Some(i) = word(leaves, at + 112).map(|i| i as usize) else { break };
            if i >= n {
                continue;
            }
            indexed += 1;
            if seen[i] > 0 {
                dups += 1;
            }
            seen[i] = seen[i].saturating_add(1);
            let leaf_blas = word(leaves, at + 60).map(|w| u64::from(w) << 8);
            if leaf_blas.is_some() && leaf_blas == desc_blas(i).map(|b| b & !0xFF) {
                blas += 1;
            }
            if word(leaves, at + 48) == word(descs, 64 * i + 48) && word(leaves, at + 52) == word(descs, 64 * i + 52) {
                ids += 1;
            }
            let same = |off: usize| (0..12).all(|k| word(leaves, at + off + 4 * k) == word(descs, 64 * i + 4 * k));
            first_m += usize::from(same(0));
            second_m += usize::from(same(64));
            // The second matrix within 1e-3 of the description's (a copy through another form).
            let near = (0..12).all(|k| match (word(leaves, at + 64 + 4 * k), word(descs, 64 * i + 4 * k)) {
                (Some(a), Some(b)) => (f32::from_bits(a) - f32::from_bits(b)).abs() <= 1e-3 * f32::from_bits(b).abs().max(1.0),
                _ => false,
            });
            close += usize::from(near);
        }
        self.dumps.push(format!(
            "tlas leaves vs the card's descriptions (one copy): {} leaves from view 0, {indexed} with an index below the {n} descriptions ({dups} an index              another leaf has, {} descriptions named by none); of those the description's bottom level: {blas}, id and flags (+48 +52): {ids},              matrix at +0 its transform: {first_m}, at +64: {second_m} (within 1e-3: {close}); the CPU's descriptions at the build that were the              card's: {cpu_same} of {}",
            slots - first,
            seen.iter().filter(|&&c| c == 0).count(),
            n.min(p.all.len())
        ));
        // The other buffer: its first words, and whether its entries (4 or 8 bytes) name, for a
        // leaf by its place or by its index (+112), a description of the leaf's bottom level.
        if let Some(list) = self.top_list.as_ref() {
            let dw: Vec<String> = (0..32).filter_map(|k| word(list, 4 * k)).map(|w| format!("{w:08x}")).collect();
            let mut tests = Vec::new();
            for (size, what) in [(4usize, "4-byte"), (8, "8-byte")] {
                let entry = |k: usize| word(list, size * k).map(|w| w as usize);
                let (mut by_place, mut by_index) = (0usize, 0usize);
                for s in first..slots {
                    let at = 128 * s;
                    let leaf_blas = word(leaves, at + 60).map(|w| u64::from(w) << 8);
                    let matches = |i: Option<usize>| i.filter(|&i| i < n).and_then(desc_blas).map(|b| b & !0xFF) == leaf_blas && leaf_blas.is_some();
                    by_place += usize::from(matches(entry(s - first)));
                    by_index += usize::from(matches(word(leaves, at + 112).and_then(|i| entry(i as usize))));
                }
                tests.push(format!("{what} entries name the leaf's bottom level's description by its place {by_place}, by its index {by_index}"));
            }
            self.dumps.push(format!(
                "tlas build list {:#x} ({} entries, dword 7): {}; first words {}",
                p.list,
                p.list_n,
                tests.join("; "),
                dw.join(" ")
            ));
        }
        self.top_leaves = None;
        self.top_descs = None;
        self.top_list = None;
    }
}

/// The triangles of the bottom level at `address`, if `read` (the first 28
/// dwords at a byte address) gives its header, unpacked, and its root node.
/// Header: dword 0 version 6 with marks (0x8000 bottom level, 0x100 still
/// packed), dword 12 the root's node pointer, counted from the header.
/// (#127, coverage) Without such a header, `root` (the root the title's top level names for
/// this address: its leaves' +56 for this +60) if known: run D56 showed bottom levels whose
/// address holds node or vertex data, no header (the title's walk enters them by +56, run D57).
fn list(address: u64, root: Option<u32>, read: &mut impl FnMut(u64) -> Option<[u32; 28]>) -> Option<TriangleList> {
    let header = read(address)?;
    let headed = header[0] & 0xFFFF == 6 && (header[0] >> 16) & 0x8100 == 0x8000;
    let root = if headed { header[12] } else { root? };
    // A node of zeros is memory nothing wrote (or the card wrote, unseen here).
    read(address.wrapping_add(node_address(0, 0, root.into()))).filter(|w| w.iter().any(|&x| x != 0))?;
    let mut l = triangle_list(address, root, NODES, read);
    let bad = l.vertices.iter().filter(|t| exploded(std::slice::from_ref(t))).count();
    if bad > 0 {
        let at = exploded_at(&l.vertices).unwrap_or(0);
        let all = bad == l.vertices.len();
        EXPLODED[usize::from(!headed) + if all { 0 } else { 2 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        EXPLODED[4].fetch_add(bad as u64, std::sync::atomic::Ordering::Relaxed);
        let mut sample = EXPLODED_SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
        let kind = if headed { "header" } else { "root" };
        if sample.len() < 6 && sample.iter().filter(|s| s.starts_with(kind)).count() < 3 {
            sample.push(format!(
                "{kind} {address:#x} root {root:#x}: {} triangles, {bad} exploded; triangle {at}: {:?}",
                l.vertices.len(),
                l.vertices[at]
            ));
        }
        if all {
            return None;
        }
        drop_exploded(&mut l);
    }
    Some(l)
}

/// (#127, coverage) `l` without its exploded triangles (the per-triangle lists kept in step).
fn drop_exploded(l: &mut TriangleList) {
    let keep: Vec<bool> = l.vertices.iter().map(|t| !exploded(std::slice::from_ref(t))).collect();
    let mut k = keep.iter();
    l.vertices.retain(|_| *k.next().unwrap_or(&true));
    let mut k = keep.iter();
    l.ids.retain(|_| *k.next().unwrap_or(&true));
    let mut k = keep.iter();
    l.objects.retain(|_| *k.next().unwrap_or(&true));
    let mut k = keep.iter();
    l.prims.retain(|_| *k.next().unwrap_or(&true));
}

/// Lists [`list`] found exploded triangles in (since the start): dropped whole (all exploded)
/// with a header, from a leaf's root; kept without them, with a header, from a leaf's root; and
/// the exploded triangles dropped.
static EXPLODED: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
/// The first exploded lists, for the line.
static EXPLODED_SAMPLES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// (#127, coverage) Whether triangles look read from something that is not a bottom level (a
/// wrong root, memory used again): a coordinate not finite or past 100 km from the object's
/// origin, or an edge longer than 5 km. Rays would meet such triangles as spikes across the
/// scene ("vertex explosions"); the object is left out instead.
fn exploded(vertices: &[[[f32; 3]; 3]]) -> bool {
    exploded_at(vertices).is_some()
}

/// The first triangle [`exploded`] tells by.
fn exploded_at(vertices: &[[[f32; 3]; 3]]) -> Option<usize> {
    const FAR: f32 = 1.0e5;
    const EDGE: f32 = 5.0e3;
    vertices.iter().position(|t| {
        t.iter().flatten().any(|c| !c.is_finite() || c.abs() > FAR)
            || (0..3).any(|i| {
                let d = sub(t[i], t[(i + 1) % 3]);
                d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > EDGE * EDGE
            })
    })
}

/// Why [`list`] gave nothing for the structure at `address`, as an index
/// into [`WHY`]: no header readable, a version other than 6, still packed
/// (mark 0x100), not a bottom level (no mark 0x8000), its root node all zeros.
fn unlisted_why(address: u64, read: &mut impl FnMut(u64) -> Option<[u32; 28]>) -> usize {
    let Some(header) = read(address) else { return 0 };
    if header[0] & 0xFFFF != 6 {
        return 1;
    }
    let marks = header[0] >> 16;
    if marks & 0x100 != 0 {
        return 2;
    }
    if marks & 0x8000 == 0 {
        return 3;
    }
    4
}

/// The reasons [`unlisted_why`] tells, then one for a structure that is not
/// in the card's copy of title memory at all.
const WHY: [&str; 6] = ["no header", "not version 6", "still packed", "not a bottom level", "root empty", "not in the card's copy"];

impl Mirror {
    /// (#127, coverage) Every 8 frames, the roots the leaf-map kernel found for bottom levels the
    /// host has none for (from every spliced top level of the last frames, not only the probed
    /// one): kept, and those named and never listed asked of the card again with one.
    fn kernel_roots(&mut self) {
        let now = crate::frame::current();
        if now < self.next_kernel_roots {
            return;
        }
        self.next_kernel_roots = now + 8;
        for (address, root) in crate::dxr_leaves::roots(now, 8) {
            if self.roots.len() >= 1 << 16 {
                break;
            }
            if self.roots.insert(address, root) != Some(root) {
                self.roots_kernel += 1;
                if self.bottoms.contains_key(&address) && !self.lists.contains_key(&address) {
                    self.card.push((address, None));
                    self.roots_asked += 1;
                }
            }
        }
    }

    /// The instances in upload memory a dispatch named, in `frame`.
    /// `read`: the first 28 dwords at a byte address of title memory, `None`
    /// where it is not mapped.
    pub(crate) fn note(&mut self, words: &[u64], frame: u64, mut read: impl FnMut(u64) -> Option<[u32; 28]>) {
        let found = instances(words);
        self.tops += 1;
        // The title writes several top levels a frame (the #131 run: ~65 reads,
        // ~90 instances a frame, the last read 1-4 of them): the largest read
        // since the last build is the scene's.
        if found.len() >= self.last.len() {
            self.last.clone_from(&found);
        }
        self.instances += found.len() as u64;
        let mut named = std::collections::HashSet::new();
        for i in &found {
            // (#127, `VICTORY_DXR_DECODE`) One the decode path built on the card is left alone.
            if named.insert(i.bottom) && !crate::dxr_decode::has(i.bottom) && self.bottoms.insert(i.bottom, frame).is_none() {
                self.new += 1;
                // shortcut: listed on the submitting thread, once per address
                // and at most NODES nodes; move to a worker if the line's
                // milliseconds say so.
                let started = std::time::Instant::now();
                match list(i.bottom, self.roots.get(&i.bottom).copied(), &mut read) {
                    Some(l) => {
                        self.listed += 1;
                        self.triangles += l.vertices.len() as u64;
                        self.skipped += u64::from(l.skipped > 0);
                        self.truncated += u64::from(l.truncated);
                        if let Some(t) = sample(&l.vertices) {
                            self.samples.insert(i.bottom, t);
                        }
                        self.lists.insert(i.bottom, l);
                    }
                    None => {
                        self.unreadable += 1;
                        self.card.push((i.bottom, None));
                    }
                }
                self.micros += started.elapsed().as_micros() as u64;
            }
        }
        self.named += named.len() as u64;
    }

    /// The line, with what came since the last one over `frames` frames.
    /// `locate`: a byte address's place in the copy the card's shaders read
    /// it from (copy, offset, bytes to its page's end), if it has one.
    /// A builder run between lines (`VICTORY_DXR_SPLICE`: each frame): the bottom levels listed
    /// since, and a top level over the last instances read (`locate`: see [`Self::report`]).
    pub(crate) fn run(&mut self, locate: impl Fn(u64) -> Option<crate::dxr_build::Piece>) {
        // (#127) Bottom levels only: the same frame's top level is what spliced traces read,
        // and the builder's own (for the self-check) waits for the line.
        self.between = true;
        self.build(locate);
        self.between = false;
    }

    pub(crate) fn report(&mut self, frames: f64, frame: u64, locate: impl Fn(u64) -> Option<crate::dxr_build::Piece>) {
        self.build(locate);
        let recent = self.bottoms.values().filter(|&&f| frame.wrapping_sub(f) < 600).count();
        tracing::info!(
            "dxr: per frame {:.1} reads of instance memory (once per list and page), {:.0} instances, {:.0} bottom levels named; {} bottom levels new since the last line, {} in all, {} named in the last 600 frames; of the new, {} listed with {} triangles ({} with pointers skipped, {} cut at {} nodes) and {} unreadable from the CPU's view, in {:.1} ms; from the card {} more listed with {} triangles and {} still unreadable; on the card {} built ({} failed) since, {} in all, {} KiB ({} compacted, {} KiB saved); top level {}; ray query {}; the last top level's instances {} of {} with a built bottom level; unreadable from the card's copy: {}; their first header words: {} (VICTORY_DXR=1)",
            self.tops as f64 / frames,
            self.instances as f64 / frames,
            self.named as f64 / frames,
            self.new,
            self.bottoms.len(),
            recent,
            self.listed,
            self.triangles,
            self.skipped,
            self.truncated,
            NODES,
            self.unreadable,
            self.micros as f64 / 1000.0,
            self.card_listed,
            self.card_triangles,
            self.card_unreadable,
            self.built,
            self.failed,
            self.builder.iter().flatten().map(|b| b.built.len()).sum::<usize>(),
            self.builder.iter().flatten().map(|b| b.bytes()).sum::<u64>() >> 10,
            self.builder.iter().flatten().map(|b| b.compacted.0).sum::<u64>(),
            self.builder.iter().flatten().map(|b| b.compacted.1).sum::<u64>() >> 10,
            match self.builder.iter().flatten().find_map(|b| b.top.as_ref()) {
                Some(t) => format!("{} instances, {} KiB", t.instances, t.bytes >> 10),
                None => "none".into(),
            },
            match self.builder.iter_mut().flatten().next().map(|b| (&b.query, b.checked.take())) {
                Some((Ok(_), Some((hit, of)))) => format!("ready, self-check {hit} of {of} rays at listed triangles hit"),
                Some((Ok(_), None)) => "ready, no self-check since".into(),
                Some((Err(e), _)) => format!("none ({e})"),
                None => "none (no host builds)".into(),
            },
            self.top_from.1,
            self.top_from.0,
            WHY.iter().zip(self.card_why).map(|(w, n)| format!("{w} {n}")).collect::<Vec<_>>().join(", "),
            if self.versions.is_empty() {
                "none".to_string()
            } else {
                self.versions.iter().map(|(v, n)| format!("{v:#010x} x{n}")).collect::<Vec<_>>().join(", ")
            },
        );
        // (#127, coverage) The bottom levels named but not built, by why: never listed, listed
        // with no triangle, listed with some (left for a later run, or the build failed); and of
        // those named in the last 600 frames.
        if let Some(Some(builder)) = self.builder.as_ref() {
            let mut why = [[0usize; 3]; 2];
            for (&address, &seen) in &self.bottoms {
                if builder.built.contains_key(&address) {
                    continue;
                }
                let k = match self.lists.get(&address) {
                    None => 0,
                    Some(l) if l.vertices.is_empty() => 1,
                    Some(_) => 2,
                };
                why[0][k] += 1;
                if frame.wrapping_sub(seen) < 600 {
                    why[1][k] += 1;
                }
            }
            tracing::info!(
                "dxr: bottom levels named but not built: {} never listed, {} listed with no triangle, {} listed with triangles; of those named in the last 600 frames: {}, {}, {}; roots known from the title's leaves {} ({} from the leaf-map kernel), bottom levels asked again with one {}; exploded triangles (a coordinate not finite or past 100 km, an edge past 5 km): lists all exploded, left out: {} with a header, {} from a leaf's root; lists kept without them: {}, {}; {} triangles dropped; first ones: {} (VICTORY_DXR=1)",
                why[0][0],
                why[0][1],
                why[0][2],
                why[1][0],
                why[1][1],
                why[1][2],
                self.roots.len(),
                self.roots_kernel,
                self.roots_asked,
                EXPLODED[0].load(std::sync::atomic::Ordering::Relaxed),
                EXPLODED[1].load(std::sync::atomic::Ordering::Relaxed),
                EXPLODED[2].load(std::sync::atomic::Ordering::Relaxed),
                EXPLODED[3].load(std::sync::atomic::Ordering::Relaxed),
                EXPLODED[4].load(std::sync::atomic::Ordering::Relaxed),
                EXPLODED_SAMPLES.lock().unwrap_or_else(|e| e.into_inner()).join(" | ")
            );
        }
        let (named, counts) = REHYDRATED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map_or((0, [0, 0]), |(m, c)| (m.len(), std::mem::take(c)));
        let [hit, before, after] = std::mem::take(&mut self.rehydrated_unread);
        tracing::info!(
            "dxr: rehydration since the last line: {} LeafRehydration and {} DecompressHeader dispatches, {named} views named in \
             all; of the structures the card's copy could not list, {hit} were named by one ({before} rehydrated before the \
             copy was read, {after} after) (VICTORY_DXR=1)",
            counts[0],
            counts[1]
        );
        let take = |i: usize| SPLICED[i].swap(0, std::sync::atomic::Ordering::Relaxed);
        let (with, without) = (take(0), take(1));
        if with + without > 0 {
            tracing::info!(
                "dxr: spliced traversals since the last line: {with} binds with the host's top level ({:#x}), {without} before                  one was ready (VICTORY_DXR_SPLICE=1)",
                crate::dxr_build::published()
            );
        }
        let builds = crate::dxr_frame::last_builds();
        if !builds.is_empty() {
            let ((a, _), (b, _)) = crate::dxr_frame::pair();
            let text: Vec<String> = builds
                .iter()
                .map(|&(base, n)| format!("{base:#x}:{n}{}", if base == a { "=A" } else if base == b && b != 0 { "=B" } else { "" }))
                .collect();
            tracing::info!("dxr: the last whole frame's title top-level builds (base:instances, the pair marked): {} (VICTORY_DXR_SPLICE=1)", text.join(" "));
        }
        let [made, no_copy, no_table, too_many] = crate::dxr_frame::counts();
        if made + no_copy + no_table + too_many > 0 {
            tracing::info!(
                "dxr: same-frame top levels since the last line: {made} built on the title's queue; left out: {no_copy} with                  no host copy of the descriptions in one piece, {no_table} before the builder's table, {too_many} too big                  (VICTORY_DXR_SPLICE=1)"
            );
        }
        if crate::dxr_decode::on() {
            let (c, held, mb) = crate::dxr_decode::counts();
            tracing::info!(
                "dxr decode: bottom levels decoded and built on the card at the title's builder call {} ({} into buffers they had), {} held, {} MB; left to the CPU mirror: {} batched calls unread, {} sizes not known, {} with no title list, {} past 8 copies of title memory, {} over the budget, {} no identity room, {} failed; copies sharing a host build {}; written by the native build in place of the title's builder {} (VICTORY_DXR_NATIVE_BUILD=1), left to the builder {}, native writes failed {} (VICTORY_DXR_DECODE=1)",
                c[0], c[1], held, mb, c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[12], c[9], c[10], c[11]
            );
        }
        let [noted, asked, idle, unpaired, unmapped, mapped] = crate::dxr_leaves::why();
        if noted + asked > 0 {
            tracing::info!(
                "dxr: leaf maps since the start: {noted} top levels noted; {asked} asked before spliced dispatches, {idle} with none                  waiting this frame; {unpaired} not of the frame's pair, {unmapped} with leaves not in one run of host pages, {mapped}                  mapped (VICTORY_DXR_SPLICE=1)"
            );
        }
        let [leaves, indexed, flags, past, past_flags, unbuilt, rootless] = crate::dxr_leaves::counts();
        if leaves > 0 {
            tracing::info!(
                "dxr: leaf maps since the start: {leaves} leaves read, {indexed} with an index below the instance count, of them                  {flags} whose contribution and flags (+52) are that frame's description's dword 13; in slots past the instance                  count {past} indexed, {past_flags} of them matching; of this frame's leaves {unbuilt} with no host bottom                  level, {rootless} of them with no root (the title's walk skips them too) (VICTORY_DXR_SPLICE=1)"
            );
        }
        let [builds, positions, same] = descs_counts();
        if builds > 0 {
            tracing::info!(
                "dxr: big top-level builds since the last line: {builds} compared with the one before, {same} of {positions}                  positions with the same bottom level (VICTORY_DXR=1)"
            );
        }
        let [empty, cut, skipped] = std::mem::take(&mut self.card_shape);
        tracing::info!(
            "dxr: of the bottom levels listed from the card since the last line: {empty} with no triangle (never built), {cut}              cut at the {NODES}-node limit, {skipped} with pointers skipped (instances, procedural, unread nodes)              (VICTORY_DXR=1)"
        );
        let [at_once, asked, later] = std::mem::take(&mut self.compacted_counts);
        tracing::info!(
            "dxr: compacted bottom levels since the last line: {at_once} given their source's triangles at once, {asked}              sources asked for, {later} given them once the source listed; {} waiting (VICTORY_DXR=1)",
            self.compacted_waiting.values().map(Vec::len).sum::<usize>()
        );
        let [now_listed, still_named, still_gone] = std::mem::take(&mut self.retry_counts);
        tracing::info!(
            "dxr: unreadable bottom levels asked again 60 frames on, since the last line: {now_listed} listed now,              {still_named} still unreadable while instances name them, {still_gone} still unreadable and no longer named;              {} waiting (VICTORY_DXR=1)",
            self.retry.len()
        );
        let [seen, sampled, ready, aimed] = self.aim_from;
        tracing::info!(
            "dxr: self-check aim: of the last top level's {} instances {seen} visible to rays (mask set), {sampled} of those with a              sample triangle, {ready} of those built; {aimed} rays aimed (VICTORY_DXR=1)",
            self.top_from.0
        );
        tracing::info!("dxr: trace dispatches per frame: {} (VICTORY_DXR=1)", dispatches(frames));
        (self.tops, self.instances, self.named, self.new) = (0, 0, 0, 0);
        (self.listed, self.triangles, self.skipped, self.truncated, self.unreadable, self.micros) = (0, 0, 0, 0, 0, 0);
        (self.built, self.failed) = (0, 0);
        (self.card_listed, self.card_triangles, self.card_unreadable) = (0, 0, 0);
        self.card_why = [0; 6];
        self.versions.clear();
        for d in self.dumps.drain(..) {
            tracing::info!("dxr: first words of a {d} (VICTORY_DXR=1)");
        }
    }

    /// Builds the lists that still have vertices and a top level of the last
    /// instances, unless the last run is on the card; first lists those it
    /// copied from the card, and copies the next ones (`locate`: see
    /// [`Mirror::report`]).
    fn build(&mut self, locate: impl Fn(u64) -> Option<crate::dxr_build::Piece>) {
        self.kernel_roots();
        let fetching = self.builder.iter().flatten().any(|b| b.fetching() || b.lost > 0);
        if self.last.is_empty() && self.card.is_empty() && !fetching && self.lists.values().all(|l| l.vertices.is_empty()) {
            return;
        }
        // (Both of the probe's copies in from an earlier pass.)
        self.top_leaf_check();
        let builder = self.builder.get_or_insert_with(|| crate::host::host().and_then(|h| crate::dxr_build::Builder::new(&h.device)));
        let Some(builder) = builder.as_mut() else { return };
        let Some(fetched) = builder.fetched() else { return };
        // Those whose copy failed are not tried again.
        self.card_unreadable += std::mem::take(&mut builder.lost);
        for (address, bytes) in fetched {
            // (#127, hit identity) The probed top level's header, and its first leaf nodes.
            let probed = self.top_probe.as_ref().map(|(p, _)| (p.base, p.leaves - (p.leaves - p.base).min(512 * 128)));
            if let Some((p, _)) = self.top_probe.as_ref()
                && address == p.descs
                && probed.is_some_and(|(b, f)| address != b && address != f)
            {
                self.top_descs = Some(bytes);
                continue;
            }
            if let Some((p, _)) = self.top_probe.as_ref()
                && address == p.list
                && p.list != p.descs
                && probed.is_some_and(|(b, f)| address != b && address != f)
            {
                self.top_list = Some(bytes);
                continue;
            }
            if let Some((base, from)) = probed
                && (address == base || address == from)
            {
                let Some((p, _)) = self.top_probe.clone() else { continue };
                let dw = |at: usize, n: usize| {
                    (0..n)
                        .filter_map(|k| bytes.get(at + 4 * k..at + 4 * k + 4))
                        .map(|b| format!("{:08x}", u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                if address == p.base {
                    self.dumps.push(format!("tlas header {:#x} ({} instances): {}", p.base, p.count, dw(0, 32)));
                } else {
                    // Every 128-byte slot from `from`: its bottom level (+60, shifted 8) and its
                    // index (+112); then which order maps slots to descriptions.
                    let word = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                    let slots = bytes.len() / 128;
                    let (mut first_index, mut indexed, mut same_k, mut by_index, mut runs) = (None, 0usize, 0usize, 0usize, 0usize);
                    let mut ids_match = 0usize;
                    // Of those whose bottom level is the named description's: +52 alone the
                    // description's dword 13 (contribution and flags), and +48 alone its dword 12.
                    let (mut flags_match, mut id_match) = (0usize, 0usize);
                    let mut last: Option<u32> = None;
                    for s in 0..slots {
                        let (Some(blas), Some(index)) = (word(128 * s + 60), word(128 * s + 112)) else { break };
                        let blas = u64::from(blas) << 8;
                        if (index as usize) < p.all.len() {
                            indexed += 1;
                            first_index.get_or_insert((s, index));
                            if p.all[index as usize] == blas {
                                by_index += 1;
                                let d = p.ids[index as usize];
                                if word(128 * s + 52) == Some((d >> 32) as u32) {
                                    flags_match += 1;
                                }
                                if word(128 * s + 48) == Some(d as u32) {
                                    id_match += 1;
                                }
                            }
                            let id = word(128 * s + 48).zip(word(128 * s + 52)).map(|(a, b)| u64::from(a) | u64::from(b) << 32);
                            if id == Some(p.ids[index as usize]) {
                                ids_match += 1;
                            }
                        }
                        if last.is_some_and(|l| l + 1 != index) {
                            runs += 1;
                        }
                        last = Some(index);
                        // The slot's place counted from view 0, as a description's index.
                        let k = s as i64 - ((p.leaves - from) / 128) as i64;
                        if k >= 0 && (k as usize) < p.all.len() && p.all[k as usize] == blas {
                            same_k += 1;
                        }
                    }
                    self.dumps.push(format!(
                        "tlas leaves from {from:#x} (view 0 at slot {}): {slots} slots, {indexed} with an index (+112) below the {}                          descriptions; slot's bottom level (+60) is that of the description its index names: {by_index}; that of the                          description of its place from view 0: {same_k}; its id and flags (+48, +52) those of the description its                          index names: {ids_match}; of the bottom-level matches, +52 alone the description's dword 13:                          {flags_match}, +48 alone its dword 12: {id_match}; breaks in the index run: {runs}; first indexed slot {:?}",
                        (p.leaves - from) / 128,
                        p.all.len(),
                        first_index
                    ));
                    for s in [0usize, 1, slots / 2] {
                        self.dumps.push(format!("tlas slot {s}: {}", dw(128 * s, 32)));
                    }
                    // (#127, coverage) Every leaf's bottom level and root.
                    for s in 0..slots {
                        if let (Some(blas), Some(root)) = (word(128 * s + 60), word(128 * s + 56)) {
                            let root = root & 0x3FFF_FFFF;
                            let address = u64::from(blas) << 8;
                            if blas != 0 && root != 0x3FFF_FFFF && self.roots.len() < 1 << 16 && self.roots.insert(address, root).is_none() {
                                // Named, never listed: from the card again, now with its root.
                                if self.bottoms.contains_key(&address) && !self.lists.contains_key(&address) {
                                    self.card.push((address, None));
                                    self.roots_asked += 1;
                                }
                            }
                        }
                    }
                    // The leaves again some frames on (new bottom levels, new roots).
                    self.top_probed = false;
                    self.top_probe = None;
                    self.next_probe = crate::frame::current() + 300;
                    self.top_leaves = Some((from, bytes));
                }
                continue;
            }
            // (#127, probe) A node copied with what lies before it.
            if self.probe_starts.remove(&address) {
                if self.dumps.iter().filter(|d| d.starts_with("probe")).count() < 4 {
                    self.dumps.push(probe_report(address, BACK, &bytes));
                }
                continue;
            }
            match list(address, self.roots.get(&address).copied(), &mut |a| words(&bytes, a.wrapping_sub(address))) {
                Some(l) => {
                    self.card_listed += 1;
                    self.card_shape[0] += u64::from(l.vertices.is_empty());
                    self.card_shape[1] += u64::from(l.truncated);
                    self.card_shape[2] += u64::from(l.skipped > 0);
                    // Compacted copies of this one take its triangles too.
                    for to in self.compacted_waiting.remove(&address).unwrap_or_default() {
                        self.compacted_counts[2] += 1;
                        if let Some(t) = sample(&l.vertices) {
                            self.samples.insert(to, t);
                        }
                        self.lists.insert(to, l.clone());
                    }
                    if self.retried.remove(&address) {
                        self.retry_counts[0] += 1;
                    }
                    self.card_triangles += l.vertices.len() as u64;
                    if self.dumps.iter().all(|d| !d.starts_with("listed")) && let Some(h) = words(&bytes, 0) {
                        self.dumps.push(format!("listed {address:#x}: {}", h.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" ")));
                    }
                    if let Some(t) = sample(&l.vertices) {
                        self.samples.insert(address, t);
                    }
                    self.lists.insert(address, l);
                }
                None if compaction_source(address).is_some() => {
                    let Some(from) = compaction_source(address) else { continue };
                    // (#127) A compacted copy (its layout is not one `list` reads): the same
                    // triangles as the structure it was copied from.
                    // shortcut: the triangles' ids are the source's node pointers; a compacted
                    // copy's may differ (shadows do not need them; hit shading will).
                    if let Some(l) = self.lists.get(&from).cloned() {
                        self.compacted_counts[0] += 1;
                        if let Some(t) = sample(&l.vertices) {
                            self.samples.insert(address, t);
                        }
                        self.lists.insert(address, l);
                    } else {
                        self.compacted_counts[1] += 1;
                        let waiting = self.compacted_waiting.entry(from).or_default();
                        if waiting.is_empty() {
                            self.card.push((from, None));
                        }
                        waiting.push(address);
                    }
                }
                None => {
                    self.card_unreadable += 1;
                    let now = crate::frame::current();
                    if self.retried.remove(&address) {
                        let named = self.bottoms.get(&address).is_some_and(|&f| now.wrapping_sub(f) < 60);
                        self.retry_counts[if named { 1 } else { 2 }] += 1;
                    } else if self.retry.len() < 256 {
                        self.retry.push((address, now + 60));
                    }
                    let why = unlisted_why(address, &mut |a| words(&bytes, a.wrapping_sub(address)));
                    self.card_why[why] += 1;
                    // (#127, coverage) A header that is not version 6 (a packed bottom level?): its
                    // first 32 words, for the first few.
                    if why == 1 && self.dumps.iter().filter(|d| d.starts_with("packed")).count() < 4 {
                        let dw: Vec<String> = (0..32)
                            .filter_map(|k| bytes.get(4 * k..4 * k + 4))
                            .map(|b| format!("{:08x}", u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
                            .collect();
                        self.dumps.push(format!("packed {address:#x} ({} bytes copied): {}", bytes.len(), dw.join(" ")));
                    }
                    if self.dumps.iter().filter(|d| d.starts_with("unread")).count() < 8 {
                        self.dumps.push(format!("unread {address:#x}: nearest builder view {}", builder_near(address)));
                    }
                    if let Some((view, at, slot, all)) = rehydrated_at(address) {
                        self.rehydrated_unread[0] += 1;
                        // (The copy was asked for at least a line ago: within 2 frames is "after".)
                        self.rehydrated_unread[if at + 2 < crate::frame::current() { 1 } else { 2 }] += 1;
                        if self.dumps.iter().filter(|d| d.starts_with("inside")).count() < 1 {
                            let others: Vec<String> = all.iter().filter(|(s, _)| *s != slot).map(|(s, v)| format!("slot {s} {v:#x}")).collect();
                            self.dumps.push(format!(
                                "inside {address:#x}: {} bytes past a rehydration's view {view:#x} in root slot {slot} (frame {at}, now {}); its other views: {}",
                                address - view,
                                crate::frame::current(),
                                others.join(", ")
                            ));
                        }
                    } else if self.dumps.iter().filter(|d| d.starts_with("outside")).count() < 4 {
                        self.dumps.push(format!(
                            "outside {address:#x}: no rehydration view within 256 MiB below; nearest above {}",
                            rehydrated_above(address).map_or("none".to_owned(), |d| format!("{d} bytes on"))
                        ));
                    }
                    if why == 1
                        && let Some(h) = words(&bytes, 0)
                    {
                        *self.versions.entry(h[0]).or_default() += 1;
                        if h[0] >> 16 & 0x8000 == 0 {
                            // No bottom-level mark: a node, its header before it (probed).
                            if self.probes.len() < 8 && !self.probes.iter().any(|p| p.0 == address) {
                                self.probes.push((address, None));
                            }
                        } else if self.dumps.iter().filter(|d| d.starts_with("roots")).count() < 6 {
                            // (Root scan first: what decides the reader.)
                            self.dumps.push(root_scan(address, &bytes));
                        } else if self.dumps.iter().filter(|d| d.starts_with("other")).count() < 4 {
                            // Another header version: twice the words, for its layout.
                            let more = words(&bytes, 112).map(|w| w.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                            self.dumps.push(format!(
                                "other {address:#x}: {} | {more}",
                                h.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" ")
                            ));
                        }
                    }
                }
            }
        }
        // The card's copy of what the title's builder wrote is only whole once
        // the host's lists that ran it are done: those named before this line
        // were recorded in earlier frames, so in submissions begun by now (the
        // title's not yet begun counted in); copied once all those finished.
        let (begun, finished) = crate::host::submissions();
        let mark = begun + crate::queue::queued();
        // (#127) Those unreadable a while ago, asked again.
        let now = crate::frame::current();
        let (due, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.retry).into_iter().partition(|&(_, f)| f <= now);
        self.retry = wait;
        for (address, _) in due {
            self.retried.insert(address);
            self.card.push((address, None));
        }
        let (mut fetch, mut bytes) = (Vec::new(), 0);
        // Each once: taken out whether its bytes are on the card or not.
        self.card.retain_mut(|(address, due)| {
            if *due.get_or_insert(mark) > finished || bytes >= FETCH {
                return true;
            }
            let p = pieces(*address, SPAN, &locate);
            if p.is_empty() {
                self.card_unreadable += 1;
                self.card_why[5] += 1;
            } else {
                bytes += p.iter().map(|p| p.2).sum::<u64>();
                fetch.push((*address, p));
            }
            false
        });
        // (#127, hit identity) The probed top level's header and first leaf nodes, once built.
        if !self.top_probed && self.top_probe.is_none() && crate::frame::current() >= self.next_probe {
            self.top_probe = TOP_PROBE.lock().unwrap_or_else(|e| e.into_inner()).clone().map(|p| (p, None));
        }
        if let Some((p, due)) = self.top_probe.as_mut()
            && !self.top_probed
            && *due.get_or_insert(mark) <= finished
            && bytes < FETCH
        {
            let back = (p.leaves - p.base).min(512 * 128);
            for (start, len) in [(p.base, 256), (p.leaves - back, back + u64::from(p.count) * 128), (p.descs, u64::from(p.count) * 64), (p.list, u64::from(p.list_n.max(p.count)) * 8)] {
                let ps = pieces(start, len, &locate);
                if !ps.is_empty() {
                    bytes += ps.iter().map(|p| p.2).sum::<u64>();
                    fetch.push((start, ps));
                }
            }
            self.top_probed = true;
        }
        // (#127, probe) The nodes with what lies before them, once their writers have finished.
        let probe_starts = &mut self.probe_starts;
        self.probes.retain_mut(|(node, due)| {
            if *due.get_or_insert(mark) > finished || bytes >= FETCH {
                return true;
            }
            let start = node.saturating_sub(BACK);
            let p = pieces(start, BACK + SPAN, &locate);
            if !p.is_empty() {
                bytes += p.iter().map(|p| p.2).sum::<u64>();
                fetch.push((start, p));
                probe_starts.insert(start);
            }
            false
        });
        let ready = self
            .lists
            .iter()
            .filter(|(_, l)| !l.vertices.is_empty())
            .map(|(&a, l)| (a, &l.vertices[..], &l.objects[..], &l.prims[..], &l.ids[..]));
        let top = !self.between;
        let rays = if top { aim(&self.last, &self.samples, AIMED) } else { Vec::new() };
        if !self.last.is_empty() {
            let with = self.last.iter().filter(|i| builder.built.contains_key(&i.bottom) || crate::dxr_decode::has(i.bottom)).count();
            self.top_from = (self.last.len() as u64, with as u64);
            let seen: Vec<&Instance> = self.last.iter().filter(|i| i.mask != 0).collect();
            let sampled: Vec<&&Instance> = seen.iter().filter(|i| self.samples.contains_key(&i.bottom)).collect();
            let ready = sampled.iter().filter(|i| builder.built.contains_key(&i.bottom) || crate::dxr_decode::has(i.bottom)).count();
            self.aim_from = [seen.len() as u64, sampled.len() as u64, ready as u64, rays.len() as u64];
            // (#127) The instances' bottom levels, by the rehydration view at or just below each.
            // (With the positions in the block they hold: instances read past the title's count,
            // from an older frame's leftovers, would sit at its end.)
            let mut kinds: std::collections::BTreeMap<String, (usize, usize, usize)> = std::collections::BTreeMap::new();
            for (at, i) in self.last.iter().enumerate() {
                let listed = if self.lists.contains_key(&i.bottom) { "listed " } else { "unlisted " };
                // (Just the kernel and slot, and whether at the view itself.)
                let near = builder_near(i.bottom);
                let near = near.split_once('+').map_or(near.clone(), |(k, d)| format!("{k}{}", if d == "0" { "=" } else { "~" }));
                let k = kinds.entry(format!("{listed}{near}")).or_insert((0, usize::MAX, 0));
                *k = (k.0 + 1, k.1.min(at), k.2.max(at));
            }
            if self.dumps.iter().filter(|d| d.starts_with("slots")).count() < 3 {
                self.dumps.push(format!(
                    "slots of the {} instances' bottom levels: {}",
                    self.last.len(),
                    kinds.iter().map(|(k, (n, lo, hi))| format!("{k} {n} (at {lo}-{hi})")).collect::<Vec<_>>().join(", ")
                ));
            }
        }
        if let Some((built, failed)) = builder.build(ready, &self.last, &rays, fetch, top) {
            if top {
                self.last.clear();
            }
            self.built += built;
            self.failed += failed;
            // Failed ones are not tried again; their count says so.
            self.lists.values_mut().for_each(|l| {
                l.vertices = Vec::new();
                l.objects = Vec::new();
                l.prims = Vec::new();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn exploded_triangles_are_dropped_in_step() {
        let fine = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]];
        let wild = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 1.0e26]];
        let mut l = victory_shader::bvh::TriangleList {
            vertices: vec![fine, wild, fine],
            ids: vec![(1, 0), (2, 0), (3, 0)],
            objects: vec![10, 20, 30],
            prims: vec![100, 200, 300],
            skipped: 0,
            truncated: false,
        };
        super::drop_exploded(&mut l);
        assert_eq!(l.vertices.len(), 2);
        assert_eq!(l.ids, vec![(1, 0), (3, 0)]);
        assert_eq!(l.objects, vec![10, 30]);
        assert_eq!(l.prims, vec![100, 300]);
    }

    #[test]
    fn exploded_triangles_are_told() {
        let fine = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]];
        assert!(!super::exploded(&[fine]));
        assert!(super::exploded(&[fine, [[0.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0], [0.0, 1.0, 0.0]]]));
        assert!(super::exploded(&[[[0.0, 0.0, 0.0], [2.0e5, 0.0, 0.0], [0.0, 1.0, 0.0]]]));
        assert!(super::exploded(&[[[0.0, 0.0, 0.0], [6.0e3, 0.0, 0.0], [0.0, 1.0, 0.0]]]));
        assert!(!super::exploded(&[[[-900.0, 50.0, 3.0], [900.0, 50.0, 3.0], [0.0, 60.0, 3.0]]]));
    }

    use super::*;

    fn code(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn unlisted_structures_are_told_by_why() {
        let header = |first: u32| {
            move |_: u64| -> Option<[u32; 28]> {
                let mut w = [0u32; 28];
                w[0] = first;
                Some(w)
            }
        };
        assert_eq!(unlisted_why(0x1_0000_0000, &mut |_| None), 0);
        assert_eq!(unlisted_why(0x1_0000_0000, &mut header(5 | 0x8000 << 16)), 1);
        assert_eq!(unlisted_why(0x1_0000_0000, &mut header(6 | 0x8100 << 16)), 2);
        assert_eq!(unlisted_why(0x1_0000_0000, &mut header(6)), 3);
        assert_eq!(unlisted_why(0x1_0000_0000, &mut header(6 | 0x8000 << 16)), 4);
        assert_eq!(WHY.len(), 6);
    }

    #[test]
    fn programs_that_test_nodes_trace() {
        let end = 0xBF81_0000; // s_endpgm
        // image_bvh_intersect_ray v[13:16], [v1, v3 .. v12], s[12:15]
        let bvh = [0xF198_9F07, 0x0003_0D01, 0x0605_0403, 0x0A09_0807, 0x0000_0C0B];
        let mut words = bvh.to_vec();
        words.push(end);
        assert!(traces(&code(&words)));
        assert!(!traces(&code(&[0xBE94_037E, end]))); // s_mov_b32 s20, exec_lo
    }

    #[test]
    fn trace_dispatches_are_said_per_frame_most_first() {
        let d = HashMap::from([(Arc::from("shadow:CS_Trace_1 aa"), 1), (Arc::from("probe:CS_Trace_2 bb"), 3)]);
        assert_eq!(said(d, 2.0), "probe:CS_Trace_2 bb 1.5, shadow:CS_Trace_1 aa 0.5");
        assert_eq!(said(HashMap::new(), 2.0), "none");
    }

    #[test]
    fn replaced_programs_are_listed_by_hash_and_counted() {
        assert_eq!(listed(""), Vec::<String>::new());
        assert_eq!(listed(" AA, ,bb,"), ["aa", "bb"]);
        let d = HashMap::from([
            (Arc::from("shadow:CS_Trace_1 aa"), 4),
            (Arc::from("probe:CS_Trace_2 bb"), 3),
            (Arc::from("probe:CS_aa cc"), 5), // the hash, not the name, is matched
        ]);
        assert_eq!(replaced(&d, &[]), "");
        assert_eq!(
            replaced(&d, &listed("aa,dd")),
            "; replace: 4 dispatches of 1 of the 2 listed programs matched (not swapped yet)"
        );
        assert_eq!(
            replaced(&d, &listed("aa,bb")),
            "; replace: 7 dispatches of 2 of the 2 listed programs matched (not swapped yet)"
        );
    }

    fn record(id: u32, mask: u8, flags: u8, bottom: u64) -> [u64; 8] {
        let one = 1f32.to_bits() as u64;
        let two = 2f32.to_bits() as u64;
        // Rows of a 3x4: identity with a translation of 2 in x.
        [one, two << 32, one << 32, 0, 0, one, u64::from(id | u32::from(mask) << 24) | u64::from(7 | u32::from(flags) << 24) << 32, bottom]
    }

    #[test]
    fn self_check_rays_come_down_onto_each_sample_where_its_instance_put_it() {
        let words: Vec<u64> = [record(0, 1, 0, 0x1_0000_0000), record(1, 0, 0, 0x1_0000_0000), record(2, 1, 0, 0x1_0000_0200), record(3, 1, 0, 0x1_0000_0000)].concat();
        let found = instances(&words);
        let small = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let big = [[0.0, 0.0, 0.0], [3.0, 0.0, 0.0], [0.0, 3.0, 0.0]];
        assert_eq!(sample(&[small, [[0.0; 3]; 3], big]), Some(big));
        assert_eq!(sample(&[[[1.0; 3]; 3]]), None, "no area");
        let samples = HashMap::from([(0x1_0000_0000, small)]);
        // Mask 0 and no sample (0x1_0000_0200) are passed over: two instances left.
        let rays = aim(&found, &samples, 64);
        assert_eq!(rays.len(), 2);
        let (bottom, r) = rays[0];
        assert_eq!(bottom, 0x1_0000_0000);
        // Moved 2 in x; 0.1 of the longest edge above the middle, facing down, reaching twice that.
        let d = 0.1f32;
        for (got, want) in r.origin.iter().zip([2.0 + 1.0 / 3.0, 1.0 / 3.0, d]) {
            assert!((got - want).abs() < 1e-6, "{:?}", r.origin);
        }
        assert_eq!((r.direction, r.tmin), ([0.0, 0.0, -1.0], 0.0));
        assert!((r.tmax - 2.0 * d).abs() < 1e-6);
        assert_eq!(aim(&found, &samples, 1).len(), 1, "at most `most`");
        assert!(aim(&found, &HashMap::new(), 64).is_empty());
    }

    #[test]
    fn instances_are_read_as_d3d12_descriptions() {
        let mut words = record(0x12_3456, 0xAB, 4, 0x1_2345_6700).to_vec();
        words.extend([0; 8]);
        words.extend(record(1, 1, 0, 0x2_0000_0000));
        let found = instances(&words);
        assert_eq!(found.len(), 2);
        let i = found[0];
        assert_eq!(i.transform, [1.0, 0.0, 0.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert_eq!((i.id, i.mask, i.contribution, i.flags, i.bottom), (0x12_3456, 0xAB, 7, 4, 0x1_2345_6700));
        assert_eq!(found[1].bottom, 0x2_0000_0000);
    }

    #[test]
    fn a_description_reads_back_as_written() {
        let words = record(0x12_3456, 0xAB, 4, 0x1_2345_6700);
        let i = instances(&words)[0];
        assert_eq!(i.desc(i.bottom), words);
        assert_eq!(i.desc(0xDEAD_0000)[..7], words[..7]);
        assert_eq!(i.desc(0xDEAD_0000)[7], 0xDEAD_0000);
    }

    #[test]
    fn records_naming_no_structure_are_passed_over() {
        let mut words = record(1, 1, 0, 0x1_0000_0010).to_vec(); // not 256-byte aligned
        words.extend(record(1, 1, 0, 1 << 40)); // past title memory
        words.extend(record(1, 1, 0, 0x1_0000_0000));
        words.extend([5; 3]); // a part record at the end
        assert_eq!(instances(&words).len(), 1);
    }

    #[test]
    fn bottom_levels_are_counted_once_each() {
        let mut m = Mirror::default();
        let mut words = record(0, 1, 0, 0x1_0000_0000).to_vec();
        words.extend(record(1, 1, 0, 0x1_0000_0000));
        words.extend(record(2, 1, 0, 0x1_0000_0100));
        m.note(&words, 10, |_| None);
        m.note(&words[..8], 11, |_| None);
        assert_eq!((m.tops, m.instances, m.named, m.new, m.bottoms.len()), (2, 4, 3, 2, 2));
        m.report(2.0, 11, |_| None);
        assert_eq!((m.tops, m.new, m.bottoms.len()), (0, 0, 2));
    }

    /// A bottom level at 0x1_0000_0000: header, a 32-bit box node at byte
    /// 128 with one triangle node at byte 256 under it; `packed`: the header
    /// still has the mark.
    fn tree(address: u64, packed: bool) -> Option<[u32; 28]> {
        let mut w = [0u32; 28];
        match address.checked_sub(0x1_0000_0000)? {
            0 => {
                w[0] = 6 | (0x8000 | if packed { 0x100 } else { 0 }) << 16;
                w[12] = 128 >> 3 | 5;
            }
            128 => {
                w[..4].copy_from_slice(&[256 >> 3, u32::MAX, u32::MAX, u32::MAX]);
                w[4..10].copy_from_slice(&[-1f32, -1.0, -1.0, 1.0, 1.0, 1.0].map(f32::to_bits));
            }
            256 => {
                w[3] = 1f32.to_bits();
                w[7] = 1f32.to_bits();
                w[15] = 3;
            }
            _ => return None,
        }
        Some(w)
    }

    #[test]
    fn a_new_bottom_level_is_listed_once_and_one_not_readable_is_counted() {
        let mut m = Mirror::default();
        let mut words = record(0, 1, 0, 0x1_0000_0000).to_vec();
        words.extend(record(1, 1, 0, 0x1_0000_0100)); // nothing written there
        let mut reads = 0;
        m.note(&words, 1, |a| {
            reads += 1;
            tree(a, false)
        });
        let first = reads;
        m.note(&words, 2, |a| {
            reads += 1;
            tree(a, false)
        });
        assert_eq!(reads, first, "listed once");
        assert_eq!((m.listed, m.triangles, m.skipped, m.truncated, m.unreadable), (1, 1, 0, 0, 1));
        assert_eq!(m.lists[&0x1_0000_0000].ids, vec![(256 >> 3, 3)]);
        let mut packed = Mirror::default();
        packed.note(&words[..8], 1, |a| tree(a, true));
        assert_eq!((packed.listed, packed.unreadable), (0, 1));
        // With a card that builds: built once, its vertices gone, not built again.
        m.build(|_| None);
        if m.builder.as_ref().is_some_and(Option::is_some) && m.failed == 0 {
            assert_eq!(m.built, 1);
            assert!(m.lists[&0x1_0000_0000].vertices.is_empty());
            // The top level names the one built of the two instances.
            assert_eq!(m.builder.as_ref().unwrap().as_ref().unwrap().top.as_ref().map(|t| t.instances), Some(1));
            assert!(m.last.is_empty());
            m.build(|_| None);
            assert_eq!(m.built, 1);
        }
    }

    /// The bytes [`tree`] gives from 0x1_0000_0000 on, `len` of them.
    fn tree_bytes(len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; 384];
        for at in [0, 128, 256] {
            let w = tree(0x1_0000_0000 + at as u64, false).unwrap();
            bytes[at..at + 112].copy_from_slice(&w.map(u32::to_le_bytes).concat());
        }
        bytes.truncate(len);
        bytes
    }

    #[test]
    fn a_bottom_level_copied_from_the_card_lists_as_from_the_cpus_view() {
        let from_cpu = list(0x1_0000_0000, None, &mut |a| tree(a, false)).unwrap();
        let bytes = tree_bytes(384);
        let from_card = list(0x1_0000_0000, None, &mut |a| words(&bytes, a.wrapping_sub(0x1_0000_0000))).unwrap();
        assert_eq!((from_card.vertices, from_card.ids), (from_cpu.vertices, from_cpu.ids));
        // Cut inside the triangle node's 28 dwords: that pointer is skipped.
        let short = tree_bytes(300);
        let cut = list(0x1_0000_0000, None, &mut |a| words(&short, a.wrapping_sub(0x1_0000_0000))).unwrap();
        assert_eq!((cut.vertices.len(), cut.skipped), (0, 1));
        // Before the copy's start (the offset wraps): nothing.
        assert_eq!(words(&bytes, 0u64.wrapping_sub(4)), None);
    }

    #[test]
    fn a_span_is_cut_at_pages_up_to_the_first_not_on_the_card() {
        // Pages of 0x100 bytes from 0x1000: the first two in copies 7 and 9, the third in none.
        let locate = |at: u64| {
            let (page, within) = (at >> 8, at & 0xFF);
            let copy = [Some(7), Some(9), None].get(page.checked_sub(0x10)? as usize).copied().flatten()?;
            Some((copy, 0x1000 * page + within, 0x100 - within))
        };
        assert_eq!(pieces(0x1080, 0x40, locate), vec![(7, 0x10080, 0x40)]);
        assert_eq!(pieces(0x1080, 0x100, locate), vec![(7, 0x10080, 0x80), (9, 0x11000, 0x80)]);
        assert_eq!(pieces(0x1080, 0x1000, locate), vec![(7, 0x10080, 0x80), (9, 0x11000, 0x100)]);
        assert!(pieces(0x1200, 0x10, locate).is_empty());
    }

    #[test]
    fn a_compaction_names_its_copy_and_source() {
        builder_views("builder CopyAndCompactBVH b0fc38d36f25b863", &[(0, 0x7_0000_2000), (1, 0x7_0000_1000), (2, 0x7_0000_3000)]);
        assert_eq!(compaction_source(0x7_0000_2000), Some(0x7_0000_1000));
        assert_eq!(compaction_source(0x7_0000_1000), None);
        // Another kernel's views name no compaction.
        builder_views("builder ConstructBVH4 5552dac6a2b7a1fd", &[(0, 0x7_0000_5000), (1, 0x7_0000_4000)]);
        assert_eq!(compaction_source(0x7_0000_5000), None);
    }
}
