//! `DILIH_GPU_ONLY_CARD=1|verify|count` (off by default; a live switch): title memory only the GPU ever sees
//! is kept on the card only.
//!
//! The console has one memory. Pool pages the title maps into its GPU view alone (streamed texture levels,
//! F24) are never read by its CPU: DirectStorage writes them, the GPU samples them. Here each such texture
//! has a host copy on the card and the pool page in the PC's memory besides. Once the copy holds the bytes,
//! the pool page is dead weight: under memory pressure Windows writes it to the page file and reads it back
//! for nobody.
//!
//! **What `=1` does.** It needs the GPU-only rule (`DILIH_GPU_ONLY=1`, implied when this is set at the
//! start): pages under the rule change on known events only. A thread of its own looks once a second at the
//! host copies of placed textures under the rule ([`crate::resource::rule_copies`]). A copy is taken when it
//! holds its whole texture, nothing known wrote its pages since the held bytes were read, it was seen so
//! twice two seconds apart, and the title memory read once more digests to what the copy holds. Then the
//! 4 KiB pages wholly inside it are given back to Windows (`DiscardVirtualMemory`; `MEM_RESET` if that is
//! refused): the card copy is the master from then on. Measured on this PC for a page-file section shown
//! through two views: the RAM comes back and nothing is written to the page file, whichever view holds
//! the pages; the bytes are zeros at once where the pages were in the working set of the view asked
//! through (the taker has just read them), else kept until Windows wants the RAM; the views stay one
//! memory; another view that holds the pages keeps them (as zeros) until it is trimmed, so the pool's
//! linear view is trimmed too. Commit does not fall.
//! - The copy is kept ([`pinned`]): the idle sweep and the room rule pass it over.
//! - Its refresh reads nothing while no known write came ([`spared`]).
//! - A known write (our DirectStorage write, a kernel read, a landing) makes title memory the truth again
//!   for the bytes it wrote; the copy takes them as today. A write that covered the copy only in part
//!   within five seconds is counted (the rest of its bytes is gone; must be 0).
//! - A new level at the address (F25 alloc), the title's free, a mapping change: the bytes are dead, the
//!   copy is an ordinary one again.
//!
//! **What is not built.** Reading a copy back from the card into title memory. So a copy taken is kept
//! until the title ends it, and a page that gets a CPU view, or that anything reads, while given back has
//! lost its bytes: counted, logged, and the copy stays the master for good (the picture stays right; a CPU
//! reader sees zeros). `=verify` measures how often that would happen before `=1` is ever run.
//!
//! **`=verify`** does everything but the giving back, the keeping and the sparing: the same copies are
//! taken in the books, and up to `DILIH_GPU_ONLY_CARD_VERIFY_MB` (512) of their pages are taken out of the
//! working set (no bytes lost) so that any access shows. Counted: accesses by our layer and by anyone else
//! (must be 0), copies that left the rule while taken (must be 0), writes in part (must be 0), evictions
//! that `=1` would have refused, refreshes it would have spared.
//!
//! **`=count`** changes nothing: the 5 s line only (how much title memory is GPU-only, how much of it is
//! in RAM, what host copies lie over it). No GPU-only rule needed.
//!
//! **Live.** `DILIH_GPU_ONLY_CARD` in the live file changes the mode from the next look on, among those the
//! start allows (`1` and `verify` need the rule from the start). Turning it off stops new copies being
//! taken; those taken stay as they are (their bytes are on the card alone).
//!
//! **Why the races are closed.** Known events bump a counter per 64 KiB block before anything else
//! ([`known`]); the taker reads the counters, digests, then, with the gate shut ([`pool_writing`],
//! [`reading`]; never waited for) and the book locked, takes the copy only if no counter moved. Our DirectStorage writes
//! into pool pages hold the gate from before their first byte to after their note, a texture refresh
//! holds it while it reads.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

const PAGE: usize = 4096;
const BLOCK: usize = 64 << 10;

pub const OFF: u8 = 0;
pub const ON: u8 = 1;
pub const VERIFY: u8 = 2;
pub const COUNT: u8 = 3;

fn read_mode(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => u64::from(ON),
        Some("verify") => u64::from(VERIFY),
        Some("count") => u64::from(COUNT),
        _ => u64::from(OFF),
    }
}

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_GPU_ONLY_CARD", read_mode);

/// The mode at the start (from the variable): what the hooks of the run were set up for.
pub fn start_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = read_mode(std::env::var("DILIH_GPU_ONLY_CARD").ok().as_deref()) as u8;
        match mode {
            ON => tracing::info!(
                target: "dilih_gpu::host",
                "DILIH_GPU_ONLY_CARD=1: host copies of placed textures all on GPU-only pages become the master once they hold their bytes; the pool pages under them are given back to Windows (RAM and page file; not commit), the copies kept until the title ends them; DILIH_GPU_ONLY=1 implied"
            ),
            VERIFY => tracing::info!(
                target: "dilih_gpu::host",
                "DILIH_GPU_ONLY_CARD=verify: the copies =1 would take are taken in the books only; any access to their pages is counted (must be 0); nothing is given back; DILIH_GPU_ONLY=1 implied"
            ),
            COUNT => tracing::info!(target: "dilih_gpu::host", "DILIH_GPU_ONLY_CARD=count: the 5 s line only (GPU-only title memory, in RAM, under which host copies)"),
            _ => {}
        }
        mode
    })
}

/// Whether the start asked for the GPU-only rule (`=1`, `=verify`).
pub fn wants_rule() -> bool {
    matches!(start_mode(), ON | VERIFY)
}

/// Whether anything of this runs (any mode at the start).
pub fn any() -> bool {
    start_mode() != OFF
}

/// The mode now (live), held to what the start allows.
pub fn mode() -> u8 {
    let start = start_mode();
    if start == OFF {
        return OFF;
    }
    match SWITCH.get() as u8 {
        ON | VERIFY if !wants_rule() => COUNT,
        m => m,
    }
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// The smallest copy taken, bytes of whole pages inside it (`DILIH_GPU_ONLY_CARD_MIN_KB`, 64).
fn least() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| (setting("DILIH_GPU_ONLY_CARD_MIN_KB", 64) as usize) << 10)
}

/// The most title memory held card-only at once (`DILIH_GPU_ONLY_CARD_MB`, 0: no cap).
fn most() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| match setting("DILIH_GPU_ONLY_CARD_MB", 0) {
        0 => u64::MAX,
        mb => mb << 20,
    })
}

/// (`=verify`) The most pages taken out of the working set to watch (`DILIH_GPU_ONLY_CARD_VERIFY_MB`, 512):
/// they are dirty, so Windows writes them to the page file.
fn verify_most() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| setting("DILIH_GPU_ONLY_CARD_VERIFY_MB", 512) << 20)
}

// ---- The book (pure) ----

/// Why a copy taken is an ordinary copy again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Left {
    /// Known writes covered every page given back: title memory holds the texture again.
    RewrittenWhole = 0,
    /// Known writes covered only a part within the time allowed: the rest is gone (must be 0).
    RewrittenPart = 1,
    /// The title's level allocator handed the address out: a new texture.
    NewLevel = 2,
    /// The title freed the level.
    Freed = 3,
    /// The address shows another pool page, or none.
    Remapped = 4,
    /// The host copy went though taken (`=1`: must be 0; `=verify`: an eviction `=1` refuses).
    CopyGone = 5,
    /// No longer under the GPU-only rule: a CPU view, another view, given back (must be 0).
    OutOfRule = 6,
}
const LEFTS: usize = 7;

struct Entry {
    end: usize,
    serial: u64,
    /// The whole 4 KiB pages inside the copy: `[first byte, end byte)`.
    pages: (usize, usize),
    /// Their addresses in the title's linear view of the pool, by run.
    linear: Vec<(usize, usize)>,
    /// `=1`: the pages were given back (their bytes exist on the card alone).
    gone: bool,
    /// `=verify`: the pages were taken out of the working set to be watched.
    watched: bool,
    /// What known events covered since (bytes written again, bytes dead), merged; and since when.
    covered: Vec<(usize, usize)>,
    partial: Option<Instant>,
    /// (`=1`) Bytes given back were read, touched, or covered only in part: the copy stays the master for
    /// good, no longer watched.
    poisoned: bool,
    /// Our layer read the pages since the last look at the working set.
    ours: bool,
    /// Reads of ours not yet settled (count, bytes): a refresh `=1` spares takes its own back.
    pending: (u64, u64),
}

impl Entry {
    fn bytes(&self) -> u64 {
        (self.pages.1 - self.pages.0) as u64
    }
}

/// Adds `[a, b)` to sorted, merged `ranges`.
fn add_range(ranges: &mut Vec<(usize, usize)>, a: usize, b: usize) {
    if a >= b {
        return;
    }
    ranges.push((a, b));
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(s, e) in ranges.iter() {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    *ranges = out;
}

fn covers(ranges: &[(usize, usize)], a: usize, b: usize) -> bool {
    ranges.iter().any(|&(s, e)| s <= a && b <= e)
}

/// The whole 4 KiB pages inside `[start, end)`.
pub(crate) fn inside(start: usize, end: usize) -> (usize, usize) {
    let first = start.div_ceil(PAGE) * PAGE;
    let last = end / PAGE * PAGE;
    (first, last.max(first))
}

#[derive(Default)]
struct Book {
    /// By the copy's first address.
    held: BTreeMap<usize, Entry>,
    by_serial: HashMap<u64, usize>,
}

impl Book {
    fn over(&self, at: usize, end: usize) -> Vec<usize> {
        // Copies do not overlap: the one starting before `at` and those starting inside.
        let mut out: Vec<usize> = self.held.range(..at).next_back().filter(|(_, e)| e.end > at).map(|(&s, _)| s).into_iter().collect();
        out.extend(self.held.range(at..end).map(|(&s, _)| s));
        out
    }

    /// Takes the copy `[start, end)`; `None` if its whole pages are fewer than `least` bytes or another
    /// copy taken lies over it.
    fn take(&mut self, start: usize, end: usize, serial: u64, least: usize) -> Option<(usize, usize)> {
        let pages = inside(start, end);
        if pages.1 - pages.0 < least.max(PAGE) || !self.over(start, end).is_empty() {
            return None;
        }
        self.held.insert(
            start,
            Entry {
                end,
                serial,
                pages,
                linear: Vec::new(),
                gone: false,
                watched: false,
                covered: Vec::new(),
                partial: None,
                poisoned: false,
                ours: false,
                pending: (0, 0),
            },
        );
        self.by_serial.insert(serial, start);
        Some(pages)
    }

    fn remove(&mut self, start: usize) -> Option<Entry> {
        let e = self.held.remove(&start)?;
        self.by_serial.remove(&e.serial);
        Some(e)
    }

    /// A known event over `[at, at + len)` (bytes written again, or dead): the copies whose pages given back
    /// are all covered now leave. One covered in part stays as it is (the master, if given back: its refresh
    /// must not read the zeros beside the new bytes) until the rest comes or [`Self::overdue`] finds it.
    fn event(&mut self, at: usize, len: usize, now: Instant) -> Vec<Entry> {
        let end = at.saturating_add(len);
        let mut whole = Vec::new();
        for start in self.over(at, end) {
            let Some(e) = self.held.get_mut(&start) else { continue };
            add_range(&mut e.covered, at.max(e.pages.0), end.min(e.pages.1));
            e.partial.get_or_insert(now);
            if covers(&e.covered, e.pages.0, e.pages.1) {
                whole.push(start);
            }
        }
        whole.into_iter().filter_map(|s| self.remove(s)).collect()
    }

    fn copy_gone(&mut self, serial: u64) -> Option<Entry> {
        let start = self.by_serial.get(&serial).copied()?;
        self.remove(start)
    }

    /// Copies covered in part for longer than `after`, each found once: those not given back leave (returned);
    /// those given back stay the master for good (their addresses and bytes returned second).
    fn overdue(&mut self, now: Instant, after: Duration) -> (Vec<Entry>, Vec<(usize, u64)>) {
        let late: Vec<usize> = self
            .held
            .iter()
            .filter(|(_, e)| !e.poisoned && e.partial.is_some_and(|t| now.saturating_duration_since(t) >= after))
            .map(|(&s, _)| s)
            .collect();
        let (mut left, mut kept) = (Vec::new(), Vec::new());
        for s in late {
            match self.held.get_mut(&s) {
                Some(e) if e.gone => {
                    e.poisoned = true;
                    kept.push((s, e.bytes()));
                }
                Some(_) => left.extend(self.remove(s)),
                None => {}
            }
        }
        (left, kept)
    }

    /// The copy at `start` if it is the master (`=1`: its title memory was given back).
    fn master(&self, start: usize) -> Option<&Entry> {
        self.held.get(&start).filter(|e| e.gone)
    }

    fn bytes(&self) -> u64 {
        self.held.values().map(Entry::bytes).sum()
    }
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);
/// Copies taken now (a quick "none") and the span of their addresses.
static TAKEN: AtomicUsize = AtomicUsize::new(0);
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];

fn book() -> MutexGuard<'static, Option<Book>> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

fn near(at: usize, len: usize) -> bool {
    TAKEN.load(Relaxed) != 0 && at < SPAN[1].load(Relaxed) && at.saturating_add(len) > SPAN[0].load(Relaxed)
}

// ---- Counters ----

mod n {
    pub(super) const TAKEN: usize = 0; // copies taken since the start
    pub(super) const TAKEN_BYTES: usize = 1;
    pub(super) const GIVEN_BYTES: usize = 2; // RAM given back (=1)
    pub(super) const WATCHED_BYTES: usize = 3; // taken out of the working set (=verify)
    pub(super) const REFUSED_DIFFERS: usize = 4; // title memory digests to something else
    pub(super) const REFUSED_EVENT: usize = 5; // a known event while taking
    pub(super) const REFUSED_OS: usize = 6; // Windows refused to give the pages back
    pub(super) const REFUSED_CAP: usize = 7;
    pub(super) const PINNED: usize = 8; // evictions refused (looks)
    pub(super) const SPARED: usize = 9; // refreshes spared
    pub(super) const SPARED_BYTES: usize = 10;
    pub(super) const OUR_READS: usize = 11; // our layer read pages taken (must be 0)
    pub(super) const OUR_READ_BYTES: usize = 12;
    pub(super) const TOUCHED: usize = 13; // copies whose pages someone else touched (must be 0)
    pub(super) const TOUCHED_BYTES: usize = 14;
    pub(super) const POISONED_BYTES: usize = 15; // bytes lost for good (=1)
    pub(super) const WOULD_SPARE: usize = 16; // =verify: refreshes =1 spares
    pub(super) const RESET: usize = 17; // given back by MEM_RESET (DiscardVirtualMemory refused)
    pub(super) const REFUSED_UNIT: usize = 18; // not one level allocation of the title's
    pub(super) const COUNT: usize = 19;
}
static N: [AtomicU64; n::COUNT] = [const { AtomicU64::new(0) }; n::COUNT];
/// Per [`Left`]: copies, bytes.
static LEFT: [[AtomicU64; 2]; LEFTS] = [const { [const { AtomicU64::new(0) }; 2] }; LEFTS];

fn add(i: usize, v: u64) {
    N[i].fetch_add(v, Relaxed);
}

fn left(why: Left, entries: &[Entry]) {
    for e in entries {
        LEFT[why as usize][0].fetch_add(1, Relaxed);
        LEFT[why as usize][1].fetch_add(e.bytes(), Relaxed);
        TAKEN.fetch_sub(1, Relaxed);
        let lost = e.gone && !e.poisoned && matches!(why, Left::RewrittenPart | Left::CopyGone | Left::OutOfRule);
        if lost {
            add(n::POISONED_BYTES, e.bytes());
        }
        if matches!(why, Left::RewrittenPart | Left::OutOfRule) || (why == Left::CopyGone && e.gone) {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Relaxed) < 24 {
                tracing::warn!(
                    at = format_args!("{:#x}", e.pages.0),
                    bytes = e.bytes(),
                    serial = e.serial,
                    given_back = e.gone,
                    why = ?why,
                    "DILIH_GPU_ONLY_CARD: a copy taken card-only left in a way that must not happen{}",
                    if lost { ": its title memory had been given back, those bytes are gone" } else { " (=verify: nothing was given back)" }
                );
            }
        }
    }
}

// ---- The gate and the per-block counters ----

static GATE: RwLock<()> = RwLock::new(());
const GENS: usize = 1 << 14;
static GEN: [AtomicU32; GENS] = [const { AtomicU32::new(0) }; GENS];

fn bump(at: usize, len: usize) {
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    if last - first >= GENS {
        for g in &GEN {
            g.fetch_add(1, Relaxed);
        }
        return;
    }
    for b in first..last {
        GEN[b % GENS].fetch_add(1, Relaxed);
    }
}

fn gens(at: usize, end: usize) -> u64 {
    (at / BLOCK..end.div_ceil(BLOCK)).take(GENS).map(|b| u64::from(GEN[b % GENS].load(Relaxed))).sum()
}

/// Held by the runtime from before its first byte into pool pages (DirectStorage, through its own view)
/// until after the write is noted: no copy is taken meanwhile. `None`: nothing of this runs.
pub fn pool_writing() -> Option<RwLockReadGuard<'static, ()>> {
    wants_rule().then(|| GATE.read().unwrap_or_else(|e| e.into_inner()))
}

// ---- Hooks ----

/// A known event on `[at, at + len)` (`crate::pagekinds::known`; `kind` as `pagekinds::Known`: 0 ours,
/// 1 mapping change, 2 new level, 3 the net found it stale).
pub(crate) fn known(kind: u8, at: usize, len: usize) {
    if !wants_rule() || len == 0 {
        return;
    }
    bump(at, len);
    if kind == 2 {
        allocated(at, len);
    }
    if !near(at, len) {
        return;
    }
    let mut b = book();
    let Some(b) = b.as_mut() else { return };
    let why = match kind {
        0 => Left::RewrittenWhole,
        1 => Left::Remapped,
        2 => Left::NewLevel,
        _ => Left::OutOfRule,
    };
    left(why, &b.event(at, len, Instant::now()));
}

/// The title freed the level at `[at, at + len)`.
pub(crate) fn level_freed(at: usize, len: usize) {
    if !wants_rule() || len == 0 {
        return;
    }
    bump(at, len);
    ALLOCATED.lock().unwrap_or_else(|e| e.into_inner()).remove(&at);
    if !near(at, len) {
        return;
    }
    if let Some(b) = book().as_mut() {
        left(Left::Freed, &b.event(at, len, Instant::now()));
    }
}

/// The title's level allocations alive (address -> bytes), from its allocator's hooks (F25).
static ALLOCATED: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

fn allocated(at: usize, len: usize) {
    let mut a = ALLOCATED.lock().unwrap_or_else(|e| e.into_inner());
    if a.len() < 1 << 21 {
        a.insert(at, len);
    }
}

/// Whether `[start, end)` is one level allocation of the title's (it starts one, and ends within it or
/// within the 64 KiB page it ends in): a unit the title writes, maps and frees whole.
pub(crate) fn one_allocation(allocated: &BTreeMap<usize, usize>, start: usize, end: usize) -> bool {
    allocated.get(&start).is_some_and(|&len| {
        let alloc_end = start.saturating_add(len);
        end <= alloc_end.div_ceil(BLOCK) * BLOCK && alloc_end <= end.div_ceil(BLOCK) * BLOCK
    })
}

/// `DILIH_GPU_ONLY_CARD_UNIT` (on unless `0`): only copies that are one level allocation of the title's
/// are taken.
fn units_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_GPU_ONLY_CARD_UNIT").is_none_or(|v| v != "0"))
}

/// The host copy `serial` went.
pub(crate) fn copy_gone(serial: u64) {
    if TAKEN.load(Relaxed) == 0 {
        return;
    }
    if let Some(b) = book().as_mut()
        && let Some(e) = b.copy_gone(serial)
    {
        left(Left::CopyGone, &[e]);
    }
}

/// Whether the host copy of the texture at `start` must be kept: it is the master of its bytes. Counted.
pub(crate) fn pinned(start: usize) -> bool {
    if !near(start, 1) {
        return false;
    }
    let pinned = book().as_ref().is_some_and(|b| b.master(start).is_some());
    if pinned {
        add(n::PINNED, 1);
    }
    pinned
}

/// Whether title memory of the copy at `[start, start + len)` holds nothing to read: the copy is the
/// master and no known write came since. The refresh then reads nothing (as "unchanged").
pub(crate) fn spared(start: usize, len: usize) -> bool {
    // (`DILIH_CARD_MIPS=1`) A copy a served level set took: nothing in title memory to read.
    if crate::cardmips::master(start) {
        return true;
    }
    if !near(start, len) {
        return false;
    }
    if book().as_ref().is_some_and(|b| b.master(start).is_some()) {
        add(n::SPARED, 1);
        add(n::SPARED_BYTES, len as u64);
        true
    } else {
        false
    }
}

/// A texture refresh decides and reads title memory of the copy at `start`: the gate is held (no copy is
/// taken meanwhile), and at its end the reads it made of a copy taken in the books only (`=verify`) are
/// counted as refreshes `=1` spares, not as accesses to explain.
pub(crate) struct Reading {
    _gate: Option<RwLockReadGuard<'static, ()>>,
    start: usize,
}

pub(crate) fn reading(start: usize, len: usize) -> Reading {
    Reading { _gate: pool_writing(), start: if near(start, len) { start } else { 0 } }
}

impl Drop for Reading {
    fn drop(&mut self) {
        if self.start == 0 {
            return;
        }
        if let Some(e) = book().as_mut().and_then(|b| b.held.get_mut(&self.start))
            && !e.gone
            && std::mem::take(&mut e.pending).0 != 0
        {
            add(n::WOULD_SPARE, 1);
        }
    }
}

/// Whether a copy taken lies over `[at, at + len)` (the safety net leaves those alone).
pub(crate) fn holds(at: usize, len: usize) -> bool {
    crate::cardmips::master(at) || near(at, len) && book().as_ref().is_some_and(|b| !b.over(at, at.saturating_add(len)).is_empty())
}

thread_local! {
    /// The taker's own reads are not accesses to explain.
    static TAKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Our layer reads title memory `[at, at + len)`.
pub(crate) fn our_read(at: usize, len: usize) {
    if !near(at, len) || TAKER.with(std::cell::Cell::get) {
        return;
    }
    let mut b = book();
    let Some(b) = b.as_mut() else { return };
    let end = at.saturating_add(len);
    for start in b.over(at, end) {
        let Some(e) = b.held.get_mut(&start) else { continue };
        let (a, z) = (at.max(e.pages.0), end.min(e.pages.1));
        // Bytes a known event covered since are title memory again (or dead).
        if a >= z || covers(&e.covered, a, z) {
            continue;
        }
        e.pending.0 += 1;
        e.pending.1 += (z - a) as u64;
    }
}

// ---- Windows ----

#[cfg(windows)]
mod os {
    use super::PAGE;
    use windows_sys::Win32::System::Memory::{DiscardVirtualMemory, MEM_RESET, PAGE_READWRITE, VirtualAlloc, VirtualUnlock};
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Gives the pages of `[at, at + len)` back: 1 discarded, 2 reset (their bytes may or may not be seen
    /// again), 0 refused.
    pub(super) fn give_back(at: usize, len: usize) -> u8 {
        // SAFETY: committed pages of a view whose bytes the caller has made dead; a refusal changes nothing.
        if unsafe { DiscardVirtualMemory(at as *mut _, len) } == 0 {
            return 1;
        }
        // SAFETY: as above.
        if unsafe { VirtualAlloc(at as *mut _, len, MEM_RESET, PAGE_READWRITE) }.is_null() {
            return 0;
        }
        out(at, len);
        2
    }

    /// Takes the pages out of the working set (no bytes lost; a refusal changes nothing).
    pub(super) fn out(at: usize, len: usize) {
        // SAFETY: `VirtualUnlock` of pages not locked only trims them.
        unsafe { VirtualUnlock(at as *mut _, len) };
    }

    /// Per address: whether its 4 KiB page is in the working set. `None`: the question failed.
    pub(super) fn valid(addresses: &[usize]) -> Option<Vec<bool>> {
        let mut info: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = addresses
            .iter()
            .map(|&a| PSAPI_WORKING_SET_EX_INFORMATION { VirtualAddress: a as *mut _, ..Default::default() })
            .collect();
        if info.is_empty() {
            return Some(Vec::new());
        }
        // SAFETY: an array of entries of the stated size.
        let ok = unsafe {
            K32QueryWorkingSetEx(GetCurrentProcess(), info.as_mut_ptr().cast(), (info.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32)
        } != 0;
        // SAFETY: plain flags the call filled in.
        ok.then(|| info.iter().map(|w| unsafe { w.VirtualAttributes.Flags } & 1 != 0).collect())
    }

    pub(super) fn pages(at: usize, end: usize) -> impl Iterator<Item = usize> {
        (at / PAGE..end.div_ceil(PAGE)).map(|p| p * PAGE)
    }
}

/// (`DILIH_CARD_MIPS=2`) Gives back the 4 KiB pages wholly inside `[at, at + len)`, whose bytes nobody
/// reads again (a level set held on the card alone), and trims the pool's linear view of them: 1 discarded,
/// 2 reset, 0 refused or none.
#[cfg(windows)]
pub(crate) fn give_back_dead(at: usize, len: usize) -> u8 {
    let pages = inside(at, at.saturating_add(len));
    if pages.1 <= pages.0 {
        return 0;
    }
    let how = os::give_back(pages.0, pages.1 - pages.0);
    if how != 0 {
        for (l, n) in linear_runs(pages.0, pages.1) {
            os::out(l, n);
        }
    }
    how
}

/// The linear-view addresses of the pages `[first, last)` shown at a GPU-view address, by run.
#[cfg(windows)]
fn linear_runs(first: usize, last: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut at = first;
    while at < last {
        let end = ((at / BLOCK + 1) * BLOCK).min(last);
        if let Some(l) = crate::pagekinds::linear_of(at / BLOCK * BLOCK) {
            let l = l + at % BLOCK;
            match out.last_mut() {
                Some(run) if run.0 + run.1 == l => run.1 += end - at,
                _ => out.push((l, end - at)),
            }
        }
        at = end;
    }
    out
}

/// Starts the thread (once; any mode).
pub fn start() {
    static ONCE: OnceLock<()> = OnceLock::new();
    if !any() {
        return;
    }
    ONCE.get_or_init(|| {
        #[cfg(windows)]
        let _ = std::thread::Builder::new().name("dilih-card-only".into()).spawn(|| {
            let mut looks = Looks::default();
            let mut second = 0u64;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                second += 1;
                let mode = mode();
                if wants_rule() {
                    looks.leave();
                    looks.watch();
                    if matches!(mode, ON | VERIFY) && crate::pagekinds::gpu_only_mode() == 1 {
                        looks.take(mode);
                    }
                }
                if second.is_multiple_of(5) {
                    tracing::info!(target: "dilih_gpu::host", "{}", line(mode));
                }
            }
        });
    });
}

#[cfg(windows)]
#[derive(Default)]
struct Looks {
    /// Copies seen clean: serial -> (digest, when first).
    seen: HashMap<u64, (crate::texture::Digest, Instant)>,
    /// Where the next look at the copies starts (title address).
    from: u64,
    /// Where the next look at the working set starts.
    watch_from: usize,
    buf: Vec<u8>,
}

#[cfg(windows)]
impl Looks {
    /// Copies written in part for too long, and copies no longer under the rule.
    fn leave(&mut self) {
        let mut guard = book();
        let Some(b) = guard.as_mut() else { return };
        let (late, kept) = b.overdue(Instant::now(), Duration::from_secs(5));
        left(Left::RewrittenPart, &late);
        for (s, bytes) in kept {
            LEFT[Left::RewrittenPart as usize][0].fetch_add(1, Relaxed);
            LEFT[Left::RewrittenPart as usize][1].fetch_add(bytes, Relaxed);
            add(n::POISONED_BYTES, bytes);
            tracing::warn!(
                at = format_args!("{s:#x}"),
                bytes,
                "DILIH_GPU_ONLY_CARD=1: known writes or mapping changes covered a copy whose title memory was given back only in part for 5 s: the copy stays the master as it is (the new bytes are not shown; the rest exists on the card alone)"
            );
        }
        // Reads of ours no refresh took back: accesses to explain.
        for (&s, e) in b.held.iter_mut() {
            let (reads, bytes) = std::mem::take(&mut e.pending);
            if reads == 0 {
                continue;
            }
            e.ours = true;
            add(n::OUR_READS, reads);
            add(n::OUR_READ_BYTES, bytes);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Relaxed) < 16 {
                tracing::warn!(
                    copy = format_args!("{s:#x}"),
                    reads,
                    bytes,
                    serial = e.serial,
                    given_back = e.gone,
                    "DILIH_GPU_ONLY_CARD: our layer read title memory of a copy taken card-only, outside a refresh (must not happen){}",
                    if e.gone { ": it read zeros" } else { "" }
                );
            }
        }
        let ranges: Vec<(usize, usize, u64)> = b.held.iter().filter(|(_, e)| !e.poisoned).map(|(&s, e)| (s, e.end, e.serial)).collect();
        // The rule is asked without the book's lock (it takes the mapping record's).
        drop(guard);
        let out: Vec<(usize, u64, String)> = ranges
            .into_iter()
            .filter(|&(s, e, _)| !crate::pagekinds::exempt(s, e))
            .map(|(s, _, serial)| (s, serial, crate::pagekinds::describe(s)))
            .collect();
        if out.is_empty() {
            return;
        }
        let mut guard = book();
        let Some(b) = guard.as_mut() else { return };
        let mut gone = Vec::new();
        for (s, serial, whose) in out {
            let Some(entry) = b.held.get_mut(&s).filter(|e| e.serial == serial && !e.poisoned) else { continue };
            if !entry.gone {
                gone.push(s);
                continue;
            }
            // The master stays the master (its bytes are nowhere else): counted once, kept.
            entry.poisoned = true;
            LEFT[Left::OutOfRule as usize][0].fetch_add(1, Relaxed);
            LEFT[Left::OutOfRule as usize][1].fetch_add(entry.bytes(), Relaxed);
            add(n::POISONED_BYTES, entry.bytes());
            tracing::warn!(
                at = format_args!("{s:#x}"),
                whose = %whose,
                "DILIH_GPU_ONLY_CARD=1: a copy whose title memory was given back is no longer under the GPU-only rule (a CPU view or another view of its pages): a CPU reader sees zeros there; the copy stays the master"
            );
        }
        let gone: Vec<Entry> = gone.into_iter().filter_map(|s| b.remove(s)).collect();
        left(Left::OutOfRule, &gone);
    }

    /// The working set of the pages given back or taken out: any page back in it was touched.
    fn watch(&mut self) {
        const MOST: usize = 65_536;
        // (start, pages to ask): under the lock only the list is made.
        let asks: Vec<(usize, Vec<usize>)> = {
            let b = book();
            let Some(b) = b.as_ref() else { return };
            let mut out = Vec::new();
            let mut n = 0;
            for (&s, e) in b.held.range(self.watch_from..).chain(b.held.range(..self.watch_from)) {
                if n >= MOST {
                    self.watch_from = s;
                    break;
                }
                if !(e.gone || e.watched) || e.poisoned || e.partial.is_some() {
                    continue;
                }
                let mut pages: Vec<usize> = os::pages(e.pages.0, e.pages.1).collect();
                for &(l, len) in &e.linear {
                    pages.extend(os::pages(l, l + len));
                }
                n += pages.len();
                out.push((s, pages));
            }
            if n < MOST {
                self.watch_from = 0;
            }
            out
        };
        for (s, pages) in asks {
            let Some(valid) = os::valid(&pages) else { continue };
            let touched = valid.iter().filter(|&&v| v).count();
            if touched == 0 {
                continue;
            }
            let first = pages[valid.iter().position(|&v| v).unwrap_or(0)];
            // (Asked without the book's lock: it takes the runtime's.)
            let whose = crate::pagekinds::describe(first);
            let mut b = book();
            let Some(b) = b.as_mut() else { return };
            let Some(e) = b.held.get_mut(&s) else { continue };
            // A known write came meanwhile: its bytes brought the pages back.
            if e.partial.is_some() || e.poisoned {
                continue;
            }
            let ours = std::mem::take(&mut e.ours);
            if !ours {
                add(n::TOUCHED, 1);
                add(n::TOUCHED_BYTES, (touched * PAGE) as u64);
                static SAID: AtomicU64 = AtomicU64::new(0);
                if SAID.fetch_add(1, Relaxed) < 16 {
                    tracing::warn!(
                        at = format_args!("{first:#x}"),
                        copy = format_args!("{s:#x}"),
                        pages = touched,
                        whose = %whose,
                        given_back = e.gone,
                        "DILIH_GPU_ONLY_CARD: pages of a copy taken card-only came back into the working set with no known write and no read of ours: the title's CPU, or the kernel for it, touched them (must not happen){}",
                        if e.gone { ": it saw zeros" } else { "" }
                    );
                }
            }
            if e.gone {
                // The bytes are gone: the copy stays the master for good.
                e.poisoned = true;
                add(n::POISONED_BYTES, e.bytes());
            } else {
                // =verify: nothing lost; watched again from now.
                os::out(e.pages.0, e.pages.1 - e.pages.0);
                for &(l, len) in &e.linear {
                    os::out(l, len);
                }
            }
        }
    }

    /// Up to 64 MB of copies under the rule looked at; those clean twice are taken.
    fn take(&mut self, mode: u8) {
        const LOOK: u64 = 64 << 20;
        let copies = crate::resource::rule_copies(self.from, LOOK);
        self.from = copies.last().map_or(0, |c| c.0 + 1);
        if self.seen.len() > 1 << 16 {
            self.seen.clear();
        }
        let now = Instant::now();
        for (start, len, serial, digest, resource) in copies {
            let Some(digest) = digest else { continue };
            let (s, e) = (start as usize, (start + len) as usize);
            let pages = inside(s, e);
            if pages.1 - pages.0 < least() || !crate::resource::card_whole(resource, len) {
                continue;
            }
            if book().as_ref().is_some_and(|b| !b.over(s, e).is_empty()) {
                continue;
            }
            if units_only() && !one_allocation(&ALLOCATED.lock().unwrap_or_else(|e| e.into_inner()), s, e) {
                if self.seen.insert(serial, (digest, now)).is_none() {
                    add(n::REFUSED_UNIT, 1);
                }
                continue;
            }
            let clean = crate::pagekinds::held_at(serial)
                .is_some_and(|held| crate::watch::last_noted(s / BLOCK, e.div_ceil(BLOCK)) <= held);
            if !clean {
                self.seen.remove(&serial);
                continue;
            }
            match self.seen.get(&serial) {
                Some(&(d, t)) if d == digest && now.duration_since(t) >= Duration::from_secs(2) => {}
                Some(&(d, _)) if d == digest => continue,
                _ => {
                    self.seen.insert(serial, (digest, now));
                    continue;
                }
            }
            if book().as_ref().map_or(0, Book::bytes) + (pages.1 - pages.0) as u64 > most() {
                add(n::REFUSED_CAP, 1);
                continue;
            }
            // The proof: title memory digests to what the copy holds, with no known event meanwhile.
            let before = gens(s, e);
            self.buf.resize(len as usize, 0);
            TAKER.with(|t| t.set(true));
            let got = crate::host::read_there(s as *const u8, &mut self.buf);
            TAKER.with(|t| t.set(false));
            if got != len as usize || crate::texture::digest(&self.buf) != digest {
                add(n::REFUSED_DIFFERS, 1);
                self.seen.remove(&serial);
                continue;
            }
            let linear = linear_runs(pages.0, pages.1);
            let under = crate::pagekinds::exempt(s, e);
            // Never waited for: a writer waiting would hold every refresh and DirectStorage write back.
            let Ok(_shut) = GATE.try_write() else {
                add(n::REFUSED_EVENT, 1);
                continue;
            };
            let mut b = book();
            let b = b.get_or_insert_with(Default::default);
            if gens(s, e) != before || !under {
                add(n::REFUSED_EVENT, 1);
                self.seen.remove(&serial);
                continue;
            }
            if b.take(s, e, serial, least()).is_none() {
                continue;
            }
            let bytes = (pages.1 - pages.0) as u64;
            let entry = b.held.get_mut(&s).expect("just taken");
            entry.linear = linear;
            if mode == ON {
                match os::give_back(pages.0, pages.1 - pages.0) {
                    0 => {
                        add(n::REFUSED_OS, 1);
                        b.remove(s);
                        continue;
                    }
                    how => {
                        entry.gone = true;
                        add(n::GIVEN_BYTES, bytes);
                        if how == 2 {
                            add(n::RESET, 1);
                        }
                    }
                }
                // The other views of the pages hold nothing either from now: a touch there shows.
                for &(l, n) in &entry.linear {
                    os::out(l, n);
                }
            } else if N[n::WATCHED_BYTES].load(Relaxed) + bytes <= verify_most() {
                entry.watched = true;
                add(n::WATCHED_BYTES, bytes);
                os::out(pages.0, pages.1 - pages.0);
                for &(l, n) in &entry.linear {
                    os::out(l, n);
                }
            }
            add(n::TAKEN, 1);
            add(n::TAKEN_BYTES, bytes);
            TAKEN.fetch_add(1, Relaxed);
            SPAN[0].fetch_min(s, Relaxed);
            SPAN[1].fetch_max(e, Relaxed);
            self.seen.remove(&serial);
        }
    }
}

// ---- The line ----

fn mb(b: u64) -> f64 {
    b as f64 / 1048576.0
}

/// The count every mode prints: GPU-only title memory by the title's table, how much of it is in RAM
/// (two 4 KiB pages asked of each 64 KiB page), and what lies over it.
#[cfg(windows)]
fn census() -> String {
    let began = Instant::now();
    let (_, bytes, gpu, table) = crate::pagekinds::region();
    if gpu == 0 || table == 0 || bytes == 0 {
        return "GPU-only title memory: the title's streaming region is not set up yet".to_owned();
    }
    let blocks: Vec<usize> = (0..bytes / BLOCK)
        .filter(|&i| {
            // SAFETY: the title's table holds a u64 per page of the region.
            let e = unsafe { ((table + i * 8) as *const u64).read_volatile() };
            e >> 62 & 1 == 0 && e >> 63 == 1
        })
        .map(|i| gpu + i * BLOCK)
        .collect();
    let mut in_ram = 0u64;
    // By what lies over the page: a texture copy, a buffer copy or window, neither; [all, in RAM].
    let mut by = [[0u64; 2]; 3];
    for chunk in blocks.chunks(4096) {
        let asks: Vec<usize> = chunk.iter().flat_map(|&a| [a, a + 8 * PAGE]).collect();
        let valid = os::valid(&asks).unwrap_or_else(|| vec![false; asks.len()]);
        for (k, &a) in chunk.iter().enumerate() {
            let resident = (u64::from(valid[2 * k]) + u64::from(valid[2 * k + 1])) * (BLOCK as u64 / 2);
            in_ram += resident;
            let class = if crate::resource::texture_copy_over(a as u64) {
                0
            } else if crate::shadow::copy_over(a as u64) {
                1
            } else {
                2
            };
            by[class][0] += BLOCK as u64;
            by[class][1] += resident;
        }
    }
    let (mut copies, mut title, mut host) = (0u64, 0u64, 0u64);
    for (at, len, _, host_bytes) in crate::resource::placed_copies() {
        if len != 0 && crate::pagekinds::query(at as usize, len as usize)[0] == len {
            copies += 1;
            title += len;
            host += host_bytes;
        }
    }
    let all = (blocks.len() * BLOCK) as u64;
    format!(
        "GPU-only title memory (the title's table): {:.0} MB committed in the pool, {:.0} MB of it in RAM now, {:.0} MB not (on Windows' lists or in the page file); under a texture copy {:.0} MB ({:.0} in RAM), under a buffer copy or window {:.0} MB ({:.0} in RAM), under neither {:.0} MB ({:.0} in RAM); host copies of placed textures all on GPU-only pages {copies} ({:.0} MB of title memory, {:.0} MB on the card); counted in {:.1} ms",
        mb(all),
        mb(in_ram),
        mb(all.saturating_sub(in_ram)),
        mb(by[0][0]),
        mb(by[0][1]),
        mb(by[1][0]),
        mb(by[1][1]),
        mb(by[2][0]),
        mb(by[2][1]),
        mb(title),
        mb(host),
        began.elapsed().as_secs_f64() * 1e3,
    )
}

#[cfg(not(windows))]
fn census() -> String {
    String::new()
}

/// The 5 s line.
pub(crate) fn line(mode: u8) -> String {
    let v: Vec<u64> = N.iter().map(|c| c.load(Relaxed)).collect();
    let l: Vec<[u64; 2]> = LEFT.iter().map(|c| [c[0].load(Relaxed), c[1].load(Relaxed)]).collect();
    let (now_n, now_bytes, now_gone, poisoned) = book().as_ref().map_or((0, 0, 0, 0), |b| {
        (
            b.held.len(),
            b.bytes(),
            b.held.values().filter(|e| e.gone).map(Entry::bytes).sum::<u64>(),
            b.held.values().filter(|e| e.poisoned).count(),
        )
    });
    let name = match mode {
        ON => "1",
        VERIFY => "verify",
        COUNT => "count",
        _ => "0 (live; nothing new is taken)",
    };
    let mut out = format!("card-only (DILIH_GPU_ONLY_CARD={name}): {}", census());
    if !wants_rule() {
        return out;
    }
    let lf = |why: Left| format!("{} ({:.0} MB)", l[why as usize][0], mb(l[why as usize][1]));
    out += &format!(
        "; card-only now {now_n} copies {:.0} MB, RAM given back now {:.0} MB (since the start: taken {} copies {:.0} MB, given back {:.0} MB{}; =verify taken out of the working set to watch {:.0} MB); \
         fallbacks, must be 0: read by our layer {} ({:.1} MB), touched by the title's CPU or the kernel {} copies ({:.1} MB), left the GPU-only rule while taken {}, written again or remapped only in part {}, copy lost while the master {}; bytes lost for good {:.1} MB in {poisoned} copies kept as the master; \
         left as they should: written again whole {}, new level at the address {}, freed by the title {}, mapping changed {}; \
         evictions refused (looks at a copy that is the master) {}, refreshes spared {} ({:.0} MB), =verify: refreshes =1 would spare {}, evictions =1 would refuse {}; \
         not taken: title memory differs from what the copy holds {}, a known event, a refresh or a DirectStorage write while taking {}, Windows refused {}, over DILIH_GPU_ONLY_CARD_MB {}, not one level allocation of the title's (DILIH_GPU_ONLY_CARD_UNIT=0 takes those too) {}",
        mb(now_bytes),
        mb(now_gone),
        v[n::TAKEN],
        mb(v[n::TAKEN_BYTES]),
        mb(v[n::GIVEN_BYTES]),
        if v[n::RESET] == 0 { String::new() } else { format!(", {} by MEM_RESET", v[n::RESET]) },
        mb(v[n::WATCHED_BYTES]),
        v[n::OUR_READS],
        mb(v[n::OUR_READ_BYTES]),
        v[n::TOUCHED],
        mb(v[n::TOUCHED_BYTES]),
        lf(Left::OutOfRule),
        lf(Left::RewrittenPart),
        if mode == VERIFY { "0 (0 MB)".to_owned() } else { lf(Left::CopyGone) },
        mb(v[n::POISONED_BYTES]),
        lf(Left::RewrittenWhole),
        lf(Left::NewLevel),
        lf(Left::Freed),
        lf(Left::Remapped),
        v[n::PINNED],
        v[n::SPARED],
        mb(v[n::SPARED_BYTES]),
        v[n::WOULD_SPARE],
        if mode == VERIFY { lf(Left::CopyGone) } else { "0 (0 MB)".to_owned() },
        v[n::REFUSED_DIFFERS],
        v[n::REFUSED_EVENT],
        v[n::REFUSED_OS],
        v[n::REFUSED_CAP],
        v[n::REFUSED_UNIT],
    );
    out
}

#[cfg(test)]
mod tests;
