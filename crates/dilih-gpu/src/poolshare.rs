//! (`DILIH_POOL_SHARE`, off unless set) The title's alias pool on the card: the host copies of
//! the targets the title places in it share one heap, overlapping only where the title has them
//! share a physical page.
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/poolheap.rs:1-60 (the idea and its
//! rule), :145-160 and :228-276 (members and places), :290-435 (the layout), :190-205 (a placed
//! copy holds its heap), crates/larp-gpu/src/resource.rs:2723-2750 and :2274-2300 (the member
//! hook and the placed creation), crates/larp-gpu/src/regions.rs:478-500 and
//! crates/larp-hle/src/modules/xmem.rs:840-866 (the page lists), and
//! crates/larp-gpu/src/cardmem.rs:256-276 (larp turns it on under a 10 GB budget,
//! `LARP_ALIAS_SHARE`; here a switch), GPL-3.0-or-later.
//!
//! The title's render targets, depth targets and textures its shaders write lie in the alias
//! pool (0x2C60 pages, 710 MiB, `crate::aliaspool`), whose pages it gives to several resources
//! whose passes do not overlap. A host copy of memory of its own for each holds what the
//! addresses come to, not what the pages do (larp measured 1,072-1,645 MiB for 387-476 MiB
//! packed; the memory-owners line here says how much "lies several to one title address").
//! Here the members are placed in one heap, two of them overlapping only if the title has them
//! share a physical page. The title's pages cannot be followed page by page (a resource's pages
//! are not next to each other; a placed resource is one range of its heap), so the members are
//! packed under that rule ([`pack`]): largest first, each at the lowest offset where everything
//! it would overlap shares a page with it.
//!
//! The title takes a member into use by a texture barrier from the undefined layout (or with
//! the discard flag); the host translates barrier groups into a wait only, so here that barrier
//! becomes, on a placed copy, an aliasing barrier to it and, for a target, its discard
//! ([`take_into_use`]): what D3D12 asks of a resource that shares memory. The title's own
//! aliasing barriers (`crate::list` `host_barrier`) pass as before.
//!
//! - `=count`: the members are noted and laid out at the first copy asked for, the line says
//!   what would be shared and how many barriers take a member into use; nothing changes.
//!   Run this first: with no barriers counted, `=1` is not safe.
//! - `=1`: as `count`, and the copies are placed in the heap. Whatever does not map cleanly gets
//!   memory of its own as before, counted by reason: not wholly on the pool's pages, made after
//!   the layout, of another description than laid out, the heap or a placement refused, a card
//!   of heap tier 1, the page lists busy.
//!
//! A placed copy holds its heap (private data), so a layout given up leaves its heap with the
//! copies still in it. A new layout is made when a copy is asked for a member made after the
//! layout and fewer than half of the layout's members still live (the title's frame reset).
//!
//! Lock order: [`STATE`] is taken under a texture's own lock (`crate::resource` `hosted`); under
//! it only the views' lock of `dilih-hle` is tried, never waited for.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

const PAGE: u64 = 64 << 10;
const MB: u64 = 1 << 20;

/// What the switch asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Count,
    On,
}

fn mode_of(v: Option<&str>) -> Mode {
    match v.map(str::trim) {
        Some("count") => Mode::Count,
        Some("1") => Mode::On,
        _ => Mode::Off,
    }
}

/// `DILIH_POOL_SHARE`: `count`, `1`, or off.
pub(crate) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let m = mode_of(std::env::var("DILIH_POOL_SHARE").ok().as_deref());
        if m != Mode::Off {
            tracing::info!(mode = ?m, "pool share (DILIH_POOL_SHARE): the alias pool's targets {}", if m == Mode::On {
                "share one heap where the title shares their pages"
            } else {
                "counted and laid out only, nothing changed"
            });
        }
        m
    })
}

/// Whether the switch is on in either mode.
pub fn wanted() -> bool {
    mode() != Mode::Off
}

/// What `dilih-hle` says is mapped in `[from, to)`: each 64 KiB page that shows a page of the
/// alias pool, in address order, as two numbers naming the physical page. `false`, with nothing
/// listed, where it cannot say without waiting.
pub type PoolPages = fn(from: usize, to: usize, out: &mut Vec<[usize; 2]>) -> bool;

static PAGES: std::sync::OnceLock<PoolPages> = std::sync::OnceLock::new();

/// `dilih-hle` gives the way to ask for the pool's pages (at the pool's allocation).
pub fn pages_from(pages: PoolPages) {
    let _ = PAGES.set(pages);
}

/// A resource to place: its bytes, alignment, and the physical pages under it.
pub(crate) struct Item {
    pub(crate) size: u64,
    pub(crate) alignment: u64,
    pub(crate) pages: Vec<[usize; 2]>,
}

/// Offsets for `items` in one heap, and the bytes the heap needs: largest first, each at the
/// lowest offset (0, or the end of one placed) where everything placed that it would overlap
/// shares a page with it. Two items overlap only where they share a page.
pub(crate) fn pack(items: &[Item]) -> (Vec<u64>, u64) {
    let n = items.len();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        for &page in &item.pages {
            let there = by_page.entry(page).or_default();
            if there.last() != Some(&i) {
                there.push(i);
            }
        }
    }
    let mut shares = vec![vec![false; n]; n];
    for there in by_page.values() {
        for &i in there {
            for &j in there {
                shares[i][j] = true;
            }
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(items[i].size), i));
    let mut placed: Vec<(u64, u64, usize)> = Vec::new();
    let mut ends: Vec<u64> = vec![0];
    let mut offsets = vec![0u64; n];
    let mut top = 0u64;
    for &i in &order {
        let (size, alignment) = (items[i].size, items[i].alignment.max(1));
        // The last candidate (past every end) always fits.
        let at = ends
            .iter()
            .map(|&end| end.next_multiple_of(alignment))
            .find(|&at| placed.iter().all(|&(from, to, j)| to <= at || from >= at + size || shares[i][j]))
            .unwrap_or_else(|| top.next_multiple_of(alignment));
        offsets[i] = at;
        placed.push((at, at + size, i));
        top = top.max(at + size);
        if let Err(spot) = ends.binary_search(&(at + size)) {
            ends.insert(spot, at + size);
        }
    }
    (offsets, top.next_multiple_of(PAGE))
}

/// A title texture of the pool's, as the title made it.
struct Member {
    address: usize,
    end: usize,
    /// Its host copy's description.
    desc: D3D12_RESOURCE_DESC,
    serial: u64,
}

/// Where a member's copy lies.
struct Place {
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
}

struct Layout {
    /// `None`: count only, or no heap (`refusal` says).
    heap: Option<ID3D12Heap>,
    places: HashMap<u64, Place>,
    /// Members left out, by serial: not wholly on the pool's pages.
    outside: std::collections::HashSet<u64>,
    /// Members noted before it was made have serials below this.
    made_at: u64,
    /// Why there is no heap, where one was wanted.
    refusal: Option<usize>,
}

#[derive(Default)]
struct State {
    /// By title object.
    members: HashMap<usize, Member>,
    next: u64,
    layout: Option<Layout>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Since the start.
const LAID_OUT: usize = 0;
const AGAIN: usize = 1;
const PLACED: usize = 2;
/// Fallbacks, by reason: not wholly on the pool's pages, made after the layout, another
/// description than laid out, the page lists busy, no heap, the placement refused, heap tier 1.
const OUTSIDE: usize = 3;
const LATE: usize = 4;
const UNLIKE: usize = 5;
const BUSY: usize = 6;
const NO_HEAP: usize = 7;
const REFUSED: usize = 8;
const TIER: usize = 9;
/// (count) Copies that would have been placed.
const WOULD: usize = 10;
/// Barriers that take a member into use; aliasing barriers and discards recorded for them.
const TAKEN: usize = 11;
const ALIASED: usize = 12;
const DISCARDED: usize = 13;
const COUNTS: usize = 14;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the last layout: members, of them placed, bytes each with memory of its own, the heap's.
static LAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn add(what: usize) {
    COUNT[what].fetch_add(1, Relaxed);
}

/// The title made `object`, a texture its shaders or targets write, at `[address, end)`; its
/// host copy is of description `desc`.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC) {
    if end <= address {
        return;
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    let serial = s.next;
    s.next += 1;
    s.members.insert(object, Member { address, end, desc, serial });
}

/// `object` ended.
pub(crate) fn gone(object: usize) {
    if mode() == Mode::Off {
        return;
    }
    if let Some(s) = state().as_mut() {
        s.members.remove(&object);
    }
}

// {5C2E8A91-3F47-4D6B-B0E2-7A19C4D85F36}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5c2e8a91_3f47_4d6b_b0e2_7a19c4d85f36);

/// Whether `texture` was placed in the pool's heap here.
pub(crate) fn is_placed(texture: &ID3D12Resource) -> bool {
    if mode() != Mode::On {
        return false;
    }
    let mut size = 0u32;
    // SAFETY: a size query on a live object.
    unsafe { texture.GetPrivateData(&KEY, &mut size, None) }.is_ok() && size > 0
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

/// The host copy of title texture `object` (`desc`: its host description), placed in the pool's
/// heap; `None`: made with memory of its own (or not a member, or not `=1`).
pub(crate) fn placed(
    device: &ID3D12Device,
    object: usize,
    desc: &D3D12_RESOURCE_DESC,
    initial: u32,
    clear: Option<*const D3D12_CLEAR_VALUE>,
) -> Option<ID3D12Resource> {
    let mode = mode();
    if mode == Mode::Off {
        return None;
    }
    let (heap, offset) = {
        let mut g = state();
        let s = g.as_mut()?;
        let serial = s.members.get(&object)?.serial;
        let fresh = match &s.layout {
            None => true,
            Some(l) if !l.places.contains_key(&serial) && !l.outside.contains(&serial) && serial >= l.made_at => {
                // Members of the layout still alive: fewer than half, a new one.
                let alive = s.members.values().filter(|m| l.places.contains_key(&m.serial)).count();
                alive * 2 < l.places.len()
            }
            Some(_) => false,
        };
        if fresh {
            let again = s.layout.is_some();
            match lay_out(device, s, mode) {
                Ok(layout) => {
                    s.layout = Some(layout);
                    add(if again { AGAIN } else { LAID_OUT });
                }
                Err(why) => {
                    add(why);
                    return None;
                }
            }
        }
        let l = s.layout.as_ref()?;
        let Some(place) = l.places.get(&serial) else {
            add(if l.outside.contains(&serial) { OUTSIDE } else { LATE });
            return None;
        };
        if !same(&place.desc, desc) {
            add(UNLIKE);
            return None;
        }
        let Some(heap) = l.heap.clone() else {
            add(l.refusal.unwrap_or(WOULD));
            return None;
        };
        (heap, place.offset)
    };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: a live heap at an offset of its layout, sized for this description; the clear
    // value lives through the call.
    let made = unsafe { device.CreatePlacedResource(&heap, offset, desc, D3D12_RESOURCE_STATES(initial as i32), clear, &mut texture) };
    // SAFETY: the placed copy takes a reference of its own to the heap, released with it.
    let held = texture.as_ref().is_some_and(|t| unsafe { t.SetPrivateDataInterface(&KEY, &heap) }.is_ok());
    if made.is_err() || !held {
        add(REFUSED);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = ?made.err(), held, desc = ?desc, "pool share: a placement in the pool's heap was refused: made with memory of its own (said once)"));
        return None;
    }
    add(PLACED);
    texture
}

/// The layout of the members alive now, a heap for it in `=1`; `Err`: the reason (a counter).
fn lay_out(device: &ID3D12Device, s: &State, mode: Mode) -> Result<Layout, usize> {
    let pages_of = PAGES.get().ok_or(OUTSIDE)?;
    let mut members: Vec<&Member> = s.members.values().collect();
    members.sort_by_key(|m| m.serial);
    let mut items = Vec::new();
    let mut ids = Vec::new();
    let mut outside = std::collections::HashSet::new();
    for m in members {
        let from = m.address & !(PAGE as usize - 1);
        let mut pages = Vec::new();
        if !pages_of(from, m.end, &mut pages) {
            return Err(BUSY);
        }
        // SAFETY: a plain query on a live device.
        let info = unsafe { device.GetResourceAllocationInfo(0, &[m.desc]) };
        if pages.len() as u64 != ((m.end - from) as u64).div_ceil(PAGE) || info.SizeInBytes == u64::MAX || info.Alignment == 0 {
            outside.insert(m.serial);
            continue;
        }
        items.push(Item { size: info.SizeInBytes, alignment: info.Alignment.max(PAGE), pages });
        ids.push((m.serial, m.desc));
    }
    let (offsets, top) = pack(&items);
    let own: u64 = items.iter().map(|i| i.size).sum();
    let alignment = items.iter().map(|i| i.alignment).max().unwrap_or(PAGE);
    LAST[0].store((items.len() + outside.len()) as u64, Relaxed);
    LAST[1].store(items.len() as u64, Relaxed);
    LAST[2].store(own, Relaxed);
    LAST[3].store(top, Relaxed);
    tracing::info!(
        "pool share (DILIH_POOL_SHARE={}): laid out {} targets of the alias pool ({} more not wholly on its pages): {} MB each \
         with memory of its own, {} MB in one heap, {} MB saved",
        if mode == Mode::On { "1" } else { "count" },
        items.len(),
        outside.len(),
        own / MB,
        top / MB,
        own.saturating_sub(top) / MB,
    );
    let places = ids
        .into_iter()
        .zip(offsets)
        .map(|((serial, desc), offset)| (serial, Place { offset, desc }))
        .collect();
    let mut layout = Layout { heap: None, places, outside, made_at: s.next, refusal: None };
    if mode != Mode::On || items.is_empty() {
        return Ok(layout);
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let tier2 = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    if !tier2 {
        tracing::warn!("pool share: the card's heaps hold one kind of resource each (tier 1): memory of their own as before");
        layout.refusal = Some(TIER);
        return Ok(layout);
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: top.next_multiple_of(alignment),
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: alignment,
        Flags: D3D12_HEAP_FLAG_NONE,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    match (made, heap) {
        (Ok(()), Some(heap)) => {
            crate::host::vidbook::made_as(device, &heap, crate::host::vidbook::Pool::Targets);
            crate::host::name(&heap, || format!("the alias pool's targets, {} MB", top / MB));
            layout.heap = Some(heap);
        }
        (made, _) => {
            tracing::warn!(error = ?made.err(), mb = top / MB, "pool share: no heap for the alias pool's targets: memory of their own as before");
            layout.refusal = Some(NO_HEAP);
        }
    }
    Ok(layout)
}

/// The title's texture barriers in `count` barrier groups at `groups` that take a member into
/// use (from the undefined layout, or with the discard flag): their resources, read at the call
/// (a thin recording translates later). Counted in both modes; listed in `=1` only.
pub(crate) fn takes(count: u32, groups: *const u8) -> Vec<u64> {
    const TEXTURE: u32 = 1;
    const UNDEFINED: u32 = 0xffff_ffff;
    const DISCARD: u32 = 1;
    if mode() == Mode::Off || groups.is_null() || count == 0 || count > 256 {
        return Vec::new();
    }
    let mut found = Vec::new();
    for g in 0..count as usize {
        // SAFETY: the title's array of `count` 16-byte groups `(type, count, barriers)`.
        let (kind, n, at) = unsafe {
            let p = groups.add(16 * g);
            (p.cast::<u32>().read_unaligned(), p.add(4).cast::<u32>().read_unaligned(), p.add(8).cast::<*const u8>().read_unaligned())
        };
        if kind != TEXTURE || at.is_null() || n > 4096 {
            continue;
        }
        for i in 0..n as usize {
            // SAFETY: the group's 64-byte texture barriers: layout before at 16, the resource at
            // 24, flags at 56.
            let (before, resource, flags) = unsafe {
                let b = at.add(64 * i);
                (b.add(16).cast::<u32>().read_unaligned(), b.add(24).cast::<u64>().read_unaligned(), b.add(56).cast::<u32>().read_unaligned())
            };
            if resource != 0 && (before == UNDEFINED || flags & DISCARD != 0) {
                found.push(resource);
            }
        }
    }
    if found.is_empty() {
        return found;
    }
    {
        let g = state();
        let Some(s) = g.as_ref() else { return Vec::new() };
        found.retain(|&o| s.members.contains_key(&(o as usize)));
    }
    COUNT[TAKEN].fetch_add(found.len() as u64, Relaxed);
    if mode() != Mode::On {
        found.clear();
    }
    found
}

/// For the members `taken` ([`takes`]) whose copies are placed: an aliasing barrier to each,
/// then a discard of each target (D3D12 asks a target that shares memory to be cleared,
/// discarded or copied to before anything else once it is taken into use).
pub(crate) fn take_into_use(list: &crate::host::HostList, taken: &[u64]) {
    const TARGET: i32 = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0;
    const DEPTH: i32 = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0;
    let mut aliasing = Vec::new();
    let mut discard = Vec::new();
    for &o in taken {
        let Some(t) = crate::resource::host_resource(o as This) else { continue };
        if !is_placed(t) {
            continue;
        }
        aliasing.push(D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResourceAfter: unsafe { std::mem::transmute_copy(t) },
                }),
            },
        });
        // SAFETY: a plain query on a live resource.
        let flags = unsafe { t.GetDesc() }.Flags.0;
        if flags & DEPTH != 0 {
            discard.push((o, D3D12_RESOURCE_STATE_DEPTH_WRITE.0 as u32));
        } else if flags & TARGET != 0 {
            discard.push((o, D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32));
        }
    }
    if aliasing.is_empty() {
        return;
    }
    crate::barscope::count(crate::barscope::Origin::State, &aliasing);
    // SAFETY: an open list and live resources.
    unsafe { list.list.ResourceBarrier(&aliasing) };
    COUNT[ALIASED].fetch_add(aliasing.len() as u64, Relaxed);
    for (o, wanted) in discard {
        crate::list::ensure_state(list, o as This, wanted);
        let Some(t) = crate::resource::host_resource(o as This) else { continue };
        // SAFETY: an open list; the target in the state a discard asks.
        unsafe { list.list.DiscardResource(t, None) };
        add(DISCARDED);
    }
}

/// The line, every 5 s with the memory owners' (`crate::lowvram::owners`), while on.
pub(crate) fn line() {
    let mode = mode();
    if mode == Mode::Off {
        return;
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let l: [u64; 4] = std::array::from_fn(|i| LAST[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::info!(
        "pool share (DILIH_POOL_SHARE={}): {members} pool targets alive; layouts {} (again {}), the last {} of {} placed, \
         {} MB each with memory of its own, {} MB in its heap, {} MB saved; since the start: copies placed {}, would be \
         (count) {}; memory of their own: not on the pool's pages {}, made after the layout {}, another description {}, \
         page lists busy {}, no heap {}, refused {}, heap tier 1 {}; barriers taking a member into use {}, aliasing \
         barriers {}, discards {}",
        if mode == Mode::On { "1" } else { "count" },
        c[LAID_OUT] + c[AGAIN],
        c[AGAIN],
        l[1],
        l[0],
        l[2] / MB,
        l[3] / MB,
        l[2].saturating_sub(l[3]) / MB,
        c[PLACED],
        c[WOULD],
        c[OUTSIDE],
        c[LATE],
        c[UNLIKE],
        c[BUSY],
        c[NO_HEAP],
        c[REFUSED],
        c[TIER],
        c[TAKEN],
        c[ALIASED],
        c[DISCARDED],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const U: u64 = PAGE;

    fn item(units: u64, pages: &[usize]) -> Item {
        Item { size: units * U, alignment: U, pages: pages.iter().map(|&p| [1, p]).collect() }
    }

    /// No two items overlap unless they share a page; every offset is aligned; all fit.
    fn check(items: &[Item], offsets: &[u64], top: u64) {
        for (i, a) in items.iter().enumerate() {
            assert_eq!(offsets[i] % a.alignment, 0, "item {i} unaligned");
            assert!(offsets[i] + a.size <= top, "item {i} past the heap");
            for (j, b) in items.iter().enumerate().skip(i + 1) {
                let overlap = offsets[i] < offsets[j] + b.size && offsets[j] < offsets[i] + a.size;
                let shares = a.pages.iter().any(|p| b.pages.contains(p));
                assert!(!overlap || shares, "items {i} and {j} overlap without a shared page");
            }
        }
    }

    #[test]
    fn modes_read() {
        assert_eq!(mode_of(None), Mode::Off);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("count")), Mode::Count);
        assert_eq!(mode_of(Some(" 1 ")), Mode::On);
    }

    #[test]
    fn sharing_a_page_overlaps() {
        let items = [item(4, &[1, 2, 3, 4]), item(2, &[3, 9])];
        let (offsets, top) = pack(&items);
        assert_eq!(offsets, [0, 0]);
        assert_eq!(top, 4 * U);
        check(&items, &offsets, top);
    }

    #[test]
    fn apart_without_a_shared_page() {
        let items = [item(3, &[1, 2, 3]), item(2, &[4, 5])];
        let (offsets, top) = pack(&items);
        assert_eq!(offsets, [0, 3 * U]);
        assert_eq!(top, 5 * U);
        check(&items, &offsets, top);
    }

    #[test]
    fn sharing_is_not_passed_on() {
        // A shares with B, B with C, A not with C: C may lie over B but not over A.
        let items = [item(2, &[1]), item(3, &[1, 2]), item(2, &[2])];
        let (offsets, top) = pack(&items);
        check(&items, &offsets, top);
        assert_eq!(offsets, [0, 0, 2 * U]);
        assert_eq!(top, 4 * U);
    }

    #[test]
    fn alignment_is_kept() {
        let mut big = item(1, &[7]);
        big.alignment = 64 * U;
        let items = [item(3, &[1]), big];
        let (offsets, top) = pack(&items);
        check(&items, &offsets, top);
        assert_eq!(offsets[1] % (64 * U), 0);
        assert!(offsets[1] >= 3 * U);
    }

    #[test]
    fn many_never_overlap_wrongly() {
        // A fixed walk of sizes and pages (the pool's 0x2C60 pages, resources of 1-40 pages).
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m
        };
        let items: Vec<Item> = (0..300)
            .map(|_| {
                let n = 1 + next(40) as usize;
                let first = next(0x2c60) as usize;
                Item { size: n as u64 * U, alignment: U, pages: (0..n).map(|k| [1, (first + k * 3) % 0x2c60]).collect() }
            })
            .collect();
        let (offsets, top) = pack(&items);
        check(&items, &offsets, top);
        assert!(top <= items.iter().map(|i| i.size).sum::<u64>());
    }
}
