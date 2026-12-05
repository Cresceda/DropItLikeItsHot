//! (`DILIH_PAGER_ARENA=1`) Our allocator of streamed memory, in place of the
//! title's pager (`crate::pagerhooks` replaces its entry points).
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/pager.rs:1-90,
//! :189-219 (budgets) and :229-1041, GPL-3.0-or-later.
//!
//! **What it replaces.** The title's pager hands streamed resources address
//! ranges in two windows (A for the CPU, B for the GPU) and maps pool pages
//! under them (`XMemMapPhysicalPages*`, our `MapViewOfFile3` /
//! `UnmapViewOfFile2` path in `modules::xmem`). Here the windows are one arena
//! of plain title memory, reserved write-watched like any title reservation
//! (`XMemVirtualAlloc`), and nothing is mapped or unmapped in it: a hand-out
//! commits its pages, a release decommits them. The GPU side hears of both as
//! it hears of a mapping and an unmapping today.
//!
//! **The shapes.** As the title's pager hands them out:
//! - A chunk of 61442 bytes or more gets a block of its own: 64 KiB pages, a
//!   power of two of them, aligned to its size, from a buddy allocator; the
//!   lowest free address that fits. Only its chunk's 64 KiB pages are
//!   committed.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16
//!   slots); CPU chunks (a map's virtual ones) and GPU chunks (its physical
//!   ones) never share a page.
//! - A map with a page count (`small_pages` at +2) gives back all of its last
//!   virtual chunk but its first slots.
//!
//! **The budget.** `g_mem_stream_pool_used` is kept as the title's pager
//! keeps it, under the title's own lock: a block adds its chunk's size
//! rounded to 64 KiB at the map's success, a new small page 64 KiB, an
//! emptied one takes it back. A map that does not fit under the budget is
//! refused and sets `g_mem_stream_starved`.
//!
//! **Reads in flight.** A block or emptied small page a storage read still
//! writes (`modules::dstorage::destination_in_flight`) rests, committed,
//! until it does not.
//!
//! **Breach checks.** A wrong hand-out corrupts memory silently. Every
//! hand-out comes from free space only, so two live ones cannot overlap;
//! every release is checked against what is live there (a block of that
//! shape, or slots all handed out), and one that does not match is refused
//! and said loudly ([`breach`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// The pager's page and a small page's slot.
pub(crate) const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk with a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: 0 to 61441 bytes get slots).
const BIG: u64 = 61442;
/// Blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;
/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// What the allocator keeps in step with the title: its counters.
pub(crate) trait Ledger {
    fn used(&self) -> u64;
    fn set_used(&self, v: u64);
    fn budget(&self) -> u64;
    fn starve(&self);
    fn peak(&self);
}

/// Where the title keeps its pager's lock and counters (addresses in its image).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Title {
    /// `g_xmem_pager_lock` and the title's functions taking and giving it.
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `_budget` (u64), `g_mem_stream_starved` (u8), the peak (u64).
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: [`CATEGORIES`] u64s.
    pub categories: usize,
}

static TITLE: std::sync::OnceLock<Title> = std::sync::OnceLock::new();
/// The arena's start and length (0: not open).
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

/// Whether any byte of `[at, at + len)` lies in the arena.
pub(crate) fn meets_arena(at: usize, len: usize) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed), ARENA[1].load(Relaxed));
    size != 0 && at < base + size && base < at.saturating_add(len.max(1))
}

/// The hooks are placed: `title` is where the title keeps its counters.
pub(crate) fn install(title: Title) {
    let _ = TITLE.set(title);
}

fn title() -> Option<&'static Title> {
    TITLE.get()
}

/// The title's lock, held while this lives.
struct Locked(&'static Title);

impl Locked {
    fn take(t: &'static Title) -> Locked {
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl Ledger for Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image, written under the lock held.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let used = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
}

/// (`DILIH_PAGER_BUDGET_MB`, only with the arena) The pool budget asked for in
/// place of the title's, only lower; the category budgets lowered in its
/// ratio, so the title's fit knows what to thin. Read once.
fn asked_budget() -> u64 {
    static ASKED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var("DILIH_PAGER_BUDGET_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0) << 20
    })
}

/// Called from [`open`]: the title's init has set its budgets and calls the
/// pager's init before any hand-out.
fn lower_budget(t: &Title) {
    let asked = asked_budget() & !0xFFFF;
    if asked == 0 {
        return;
    }
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if own == 0 || asked >= own {
        tracing::warn!(asked_mb = asked >> 20, title_mb = own >> 20, "DILIH_PAGER_BUDGET_MB is not below the title's pool budget, which stays");
        return;
    }
    let mut was = [0u64; CATEGORIES];
    for (i, w) in was.iter_mut().enumerate() {
        let at = (t.categories + i * 8) as *mut u64;
        // SAFETY: the title's ten budgets in its image; its init thread is in
        // the pager's init and nothing reads them before a hand-out.
        unsafe {
            *w = at.read_volatile();
            at.write_volatile(((u128::from(*w) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF);
        }
    }
    // SAFETY: as above.
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    tracing::info!(from_mb = own >> 20, to_mb = asked >> 20, ?was, "DILIH_PAGER_BUDGET_MB: the title's stream pool budget lowered, its category budgets in ratio");
}

/// The arena `[base, base + len)` was reserved in place of the pager's
/// windows: hand-outs come from it from now on.
pub(crate) fn open(base: usize, len: usize) {
    let pages = (len / PAGE) as u32;
    *state() = Some(State::new(base, pages, true, Some(crate::modules::dstorage::destination_in_flight)));
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(pages as usize * PAGE, Relaxed);
    if let Some(t) = title() {
        lower_budget(t);
    }
    tracing::info!(
        base = format_args!("{base:#x}"),
        mb = (pages as usize * PAGE) >> 20,
        "DILIH_PAGER_ARENA=1: the streaming pager's hand-outs come from this arena (both of its windows); nothing is mapped or unmapped there"
    );
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: whether it holds GPU chunks, and which of its 16 slots are out.
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
}

/// The longest run of free slots in a small page's bitmap: start, length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at.is_multiple_of(1 << k) && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

/// The order of the block for `bytes`.
fn order_for(bytes: u64) -> usize {
    bytes.div_ceil(PAGE as u64).max(1).next_power_of_two().trailing_zeros() as usize
}

fn round64k(bytes: u64) -> u64 {
    bytes.wrapping_add(0xFFFF) & !0xFFFF
}

/// The slots of a small chunk of `size` bytes; one for a chunk of none.
fn slots_for(size: u64) -> u32 {
    (size.wrapping_add(4095) >> 12).clamp(1, 16) as u32
}

pub(crate) struct State {
    base: usize,
    pages: u32,
    buddy: Buddy,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page; per class (CPU 0, GPU 1) and longest free run the pages with it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Blocks given back while a storage read still wrote them: page, order, committed pages.
    resting: Vec<(u32, usize, u32)>,
    /// What is handed out by our own count (blocks' chunks on 64 KiB, small pages 64 KiB each).
    counted: u64,
    /// Whether the GPU side hears of commits and decommits (not in the tests).
    notes: bool,
    in_flight: Option<fn(usize, usize) -> bool>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    pub(crate) fn new(base: usize, pages: u32, notes: bool, in_flight: Option<fn(usize, usize) -> bool>) -> State {
        State {
            base,
            pages,
            buddy: Buddy::new(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting: Vec::new(),
            counted: 0,
            notes,
            in_flight,
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    fn page_of(&self, address: usize) -> Option<u32> {
        let page = (address.checked_sub(self.base)? / PAGE) as u32;
        (page < self.pages).then_some(page)
    }

    /// Whether every byte of `[at, at + len)` lies on pages handed out (committed).
    fn handed_out(&self, at: usize, len: usize) -> bool {
        let (Some(first), Some(last)) = (self.page_of(at), self.page_of(at + len.max(1) - 1)) else {
            return false;
        };
        (first..=last).all(|p| {
            self.small.contains_key(&p)
                || self.blocks.range(..=p).next_back().is_some_and(|(&s, b)| p < s + b.committed)
                || self.resting.iter().any(|&(s, _, c)| p >= s && p < s + c)
        })
    }

    fn written(&self, page: u32, order: usize) -> bool {
        let Some(f) = self.in_flight else { return false };
        add(IN_FLIGHT_ASKS, 1);
        f(self.address(page), PAGE << order)
    }

    /// A block nothing holds any more goes back, unless a storage read still writes it.
    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            self.decommit(page, committed);
            self.buddy.give(page, order);
        }
    }

    /// Resting blocks whose reads are done go back.
    fn settle(&mut self) {
        if self.resting.is_empty() {
            return;
        }
        for (page, order, committed) in std::mem::take(&mut self.resting) {
            if self.written(page, order) {
                self.resting.push((page, order, committed));
            } else {
                self.decommit(page, committed);
                self.buddy.give(page, order);
            }
        }
    }

    /// Commits `pages` pages from `page`; false if the host refused.
    fn commit(&self, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let (at, len) = (self.address(page), pages as usize * PAGE);
        let started = std::time::Instant::now();
        let done = {
            let _changing = self.notes.then(|| dilih_gpu::title_memory_remapping_in(&[(at, len)]));
            // SAFETY: inside the arena's reservation, which is ours.
            !unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) }.is_null()
        };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            tracing::error!(at = format_args!("{at:#x}"), len, error = %std::io::Error::last_os_error(),
                "DILIH_PAGER_ARENA: the host refused to commit arena pages; the hand-out is refused");
            return false;
        }
        if self.notes {
            // New memory there, as a mapping of pool pages was.
            dilih_gpu::title_memory_allocated(at, len);
            dilih_gpu::title_memory_remapped(at, len);
        }
        add(COMMITS, 1);
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    /// The committed pages of a block going back go to the system. Refused
    /// (said): they stay committed, and a later commit finds them so.
    fn decommit(&self, page: u32, pages: u32) {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let (at, len) = (self.address(page), pages as usize * PAGE);
        if self.notes {
            // As an unmapping of pool pages was: what the GPU side knew goes first.
            dilih_gpu::title_memory_unmapping(at, len);
            dilih_gpu::title_memory_freed(at, len);
        }
        let started = std::time::Instant::now();
        let done = {
            let _changing = self.notes.then(|| dilih_gpu::title_memory_remapping_in(&[(at, len)]));
            // SAFETY: arena pages nothing is handed out in and no storage read writes.
            (unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) }) != 0
        };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            tracing::error!(at = format_args!("{at:#x}"), len, error = %std::io::Error::last_os_error(),
                "DILIH_PAGER_ARENA: the host refused to decommit arena pages; they stay committed");
            return;
        }
        if self.notes {
            dilih_gpu::hlehooks::title_memory_unmapped(at, len);
        }
        add(DECOMMITS, 1);
        COMMITTED.fetch_sub(len as u64, Relaxed);
    }

    /// A block holding `bytes` (a multiple of 64 KiB), handed out as `kind`.
    fn block(&mut self, bytes: u64, kind: Kind) -> Option<usize> {
        let order = order_for(bytes);
        self.settle();
        let Some(page) = self.buddy.take(order) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        let committed = (round64k(bytes) / PAGE as u64) as u32;
        if !self.commit(page, committed) {
            self.buddy.give(page, order);
            add(REFUSED_ROOM, 1);
            return None;
        }
        self.blocks.insert(page, Block { order: order as u8, kind, committed });
        self.counted += round64k(bytes);
        Some(self.address(page))
    }

    /// Gives back the block at `address` handed out as `kind` for `bytes`;
    /// None (said) if no such block is live.
    fn unblock(&mut self, address: usize, bytes: u64, kind: Kind, what: &str) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        if b.kind != kind || (PAGE << b.order) < round64k(bytes) as usize {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        self.blocks.remove(&page);
        self.give(page, b.order as usize, b.committed);
        self.counted = self.counted.saturating_sub(round64k(bytes));
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let run = if s.used == u16::MAX { 0 } else { longest_free(s.used).1 } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    /// `n` slots (1 to 16) in a small page of the class; a new page adds
    /// 64 KiB to the title's count, unless it stands at the budget.
    fn slots(&mut self, t: &impl Ledger, n: u32, gpu: bool) -> Option<usize> {
        if n <= 15 {
            let found = (n as usize..=16).filter_map(|run| self.runs[usize::from(gpu)][run].first().copied()).min();
            if let Some(page) = found {
                let mut s = self.small[&page];
                let Some(slot) = first_fit(s.used, n) else {
                    breach(format_args!("small page {page} is indexed with a free run it does not have; a new page is taken"));
                    return self.new_small(t, n, gpu);
                };
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        self.new_small(t, n, gpu)
    }

    fn new_small(&mut self, t: &impl Ledger, n: u32, gpu: bool) -> Option<usize> {
        if t.used() == t.budget() {
            add(REFUSED_BUDGET, 1);
            return None;
        }
        self.settle();
        let Some(page) = self.buddy.take(0) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        if !self.commit(page, 1) {
            self.buddy.give(page, 0);
            add(REFUSED_ROOM, 1);
            return None;
        }
        t.set_used(t.used() + PAGE as u64);
        self.counted += PAGE as u64;
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16 });
        add(SMALL_PAGES, 1);
        Some(self.address(page))
    }

    /// Gives back `n` slots from `address`: a one-page block becomes a small
    /// page first, all of its slots out; an emptied small page goes back and
    /// takes 64 KiB from the title's count.
    fn unslot(&mut self, t: &impl Ledger, address: usize, n: u32, what: &str) {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return;
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if n == 0 || slot + n > 16 || !address.is_multiple_of(SLOT) {
            breach(format_args!("{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"));
            return;
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(page, Small { gpu, used: u16::MAX });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!("{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"));
                    return;
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, some not handed out (page {:#06x}); nothing is given back",
                s.used
            ));
            return;
        }
        s.used &= !mask;
        if s.used != 0 {
            self.set_small(page, s);
            return;
        }
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1);
        t.set_used(t.used().wrapping_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
    }
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination, size}`.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk gets
/// its memory (each destination written in the map, the map's base the
/// first's), or none does.
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` +0, `physical_count`
/// +1, the base +8, the chunks from +16), alive and the caller's.
pub(crate) unsafe fn alloc_map(map: *mut u8) -> bool {
    let Some(t) = title() else { return false };
    let t = Locked::take(t);
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return false;
    };
    // SAFETY: the caller's.
    unsafe { alloc_map_in(st, &t, map) }
}

/// [`alloc_map`] with the state and ledger given (the tests' way in).
///
/// # Safety
/// As [`alloc_map`].
pub(crate) unsafe fn alloc_map_in(st: &mut State, t: &impl Ledger, map: *mut u8) -> bool {
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let count = virtuals + physicals;
    // SAFETY: as above.
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    // The title's estimate before any hand-out: blocks by their 64 KiB, the
    // small chunks' 4 KiB slots (summed in 32 bits) by the pages they fill.
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        let s = size(i);
        if s.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
        } else {
            blocks = blocks.wrapping_add(round64k(s));
        }
    }
    let total = blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
    if t.used().wrapping_add(total) > t.budget() {
        t.starve();
        add(REFUSED_BUDGET, 1);
        return false;
    }
    let mut done = 0;
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        let at = if s < BIG { st.slots(t, slots_for(s), gpu) } else { st.block(round64k(s), if gpu { Kind::Gpu } else { Kind::Cpu }) };
        let Some(at) = at else { break };
        // SAFETY: as above.
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if done < count {
        // What was handed out goes back, the last first.
        for i in (0..done).rev() {
            let s = size(i);
            // SAFETY: as above.
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                st.unslot(t, at, slots_for(s), "a refused map's hand-out back");
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock(at, round64k(s), kind, "a refused map's hand-out back");
            }
        }
        add(REFUSED_MAPS, 1);
        return false;
    }
    for i in 0..count {
        let s = size(i);
        if s >= BIG {
            t.set_used(t.used().wrapping_add(round64k(s)));
            add(BLOCKS, 1);
            add(BYTES_OUT, round64k(s));
        } else {
            add(SLOT_RUNS, 1);
        }
    }
    t.peak();
    // SAFETY: as above; the map's base is its first chunk's address.
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
    true
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks go
/// back, but with a page count at +2 the last virtual chunk keeps its first
/// `small_pages` slots.
///
/// # Safety
/// As [`alloc_map`].
pub(crate) unsafe fn free_map(map: *mut u8) {
    let Some(t) = title() else { return };
    let t = Locked::take(t);
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    // SAFETY: the caller's.
    unsafe { free_map_in(st, &t, map) }
}

/// [`free_map`] with the state and ledger given.
///
/// # Safety
/// As [`alloc_map`].
pub(crate) unsafe fn free_map_in(st: &mut State, t: &impl Ledger, map: *mut u8) {
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    // SAFETY: the map's chunks.
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        trim(st, t, field(i, 1) as usize, field(i, 2), kept);
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            st.unslot(t, at, slots_for(size), "a map's small chunk");
            add(FREED_SLOT_RUNS, 1);
            continue;
        }
        let bytes = round64k(size);
        if st.unblock(at, bytes, if gpu { Kind::Gpu } else { Kind::Cpu }, "a map's chunk").is_none() {
            continue;
        }
        t.set_used(t.used().wrapping_sub(bytes));
        add(FREED_BLOCKS, 1);
        add(BYTES_BACK, bytes);
    }
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots.
fn trim(st: &mut State, t: &impl Ledger, at: usize, size: u64, kept: u16) {
    add(TRIMS, 1);
    let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let gone = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
    if size >= BIG {
        let Some(b) = st.page_of(at).filter(|&p| st.address(p) == at).and_then(|p| st.blocks.get(&p).copied()) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return;
        };
        if b.order != 0 || gone != 0 {
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the chunk is kept whole",
                1u32 << b.order
            ));
            return;
        }
        if kept & 0xF != 0 {
            st.unslot(t, at + (usize::from(kept) << 12), 16 - u32::from(kept & 0xF), "a trim");
        }
        return;
    }
    if gone != 0 {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        st.unslot(t, at + (usize::from(kept) << 12), n - u32::from(kept), "a trim of a small chunk");
    }
}

/// Whether every byte of `[at, at + len)` is arena memory handed out now
/// (a storage read into anything else would fault).
pub(crate) fn handed_out(at: usize, len: usize) -> bool {
    state().as_ref().is_some_and(|s| s.handed_out(at, len))
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first 64), counted for the line.
fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!("DILIH_PAGER_ARENA: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!("DILIH_PAGER_ARENA: further broken invariants are counted in its line only");
    }
}

const BLOCKS: usize = 0;
const SLOT_RUNS: usize = 1;
const FREED_BLOCKS: usize = 2;
const FREED_SLOT_RUNS: usize = 3;
const SMALL_PAGES: usize = 4;
const SMALL_EMPTIED: usize = 5;
const MADE_SMALL: usize = 6;
const TRIMS: usize = 7;
const REFUSED_BUDGET: usize = 8;
const REFUSED_MAPS: usize = 9;
const REFUSED_ROOM: usize = 10;
const RESTED: usize = 11;
const COMMITS: usize = 12;
const DECOMMITS: usize = 13;
const SYSTEM_NS: usize = 14;
const IN_FLIGHT_ASKS: usize = 15;
const BYTES_OUT: usize = 16;
const BYTES_BACK: usize = 17;
const COUNTS: usize = 18;

static WINDOW: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    WINDOW[i].fetch_add(n, Relaxed);
}

/// Broken invariants since the start.
pub(crate) fn breaches() -> u64 {
    BREACHES.load(Relaxed)
}

/// The allocator's line over the last `secs` seconds (nothing before [`open`]).
pub(crate) fn line(secs: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let c: [f64; COUNTS] = std::array::from_fn(|i| WINDOW[i].swap(0, Relaxed) as f64 / secs);
    let (counted, resting) = state().as_ref().map_or((0, 0), |s| (s.counted, s.resting.len()));
    let (used, budget) = title().map_or((0, 0), |t| {
        // SAFETY: the title's counters, eight bytes each; read without its lock, for the log.
        unsafe { ((t.used as *const u64).read_volatile(), (t.budget as *const u64).read_volatile()) }
    });
    let mb = |b: u64| b >> 20;
    tracing::info!(
        "DILIH_PAGER_ARENA, a second: handed out {:.1} blocks ({:.1} MB) and {:.1} slot runs ({:.1} new small pages); \
         given back {:.1} blocks ({:.1} MB) and {:.1} slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small); \
         refused {:.2} for the budget, {:.2} maps undone, {:.2} for room; rested under a read {:.2} (resting now {resting}); \
         {:.1} commits and {:.1} decommits ({:.2} ms in them), {:.1} in-flight asks; in use {} MB by our count, {} MB by the title's \
         (budget {} MB), arena committed {} MB; broken invariants since the start {}",
        c[BLOCKS],
        c[BYTES_OUT] / 1048576.0,
        c[SLOT_RUNS],
        c[SMALL_PAGES],
        c[FREED_BLOCKS],
        c[BYTES_BACK] / 1048576.0,
        c[FREED_SLOT_RUNS],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[RESTED],
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        c[IN_FLIGHT_ASKS],
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        breaches(),
    );
}

#[cfg(test)]
#[path = "pager_tests.rs"]
mod tests;
