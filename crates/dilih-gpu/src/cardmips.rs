//! `DILIH_CARD_MIPS=count|1` (off by default; a live switch) and `DILIH_MIP_STORE_MB` (1024): streamed texture
//! levels kept on the card by their content, and a level set whose content is on the card already served with
//! no storage read, no decode, no detile, no upload and no title memory touched.
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/mips.rs:1-140 (handles, kept textures), :615 (hand
//! out), :705 (`wants_reads`), :1584 (the store), :1675 (its trim), and apps/larp/src/mips.rs:1-60 (the CPU
//! readers of texels), GPL-3.0-or-later; rewritten for this layer. larp replaces the title's mip functions whole
//! and names a level set by its texinfo; here the title's functions stand, and what is ported is what they
//! feed:
//!
//! **Units.** One level allocation of the title's (F25: its level allocator hands out the address, its free
//! ends it; on this title a level change is a new allocation, F11) is a unit, held under a handle as larp
//! holds a range (bit 62, a generation of 16 bits at bits 24-39, an index of 24 bits; an index goes back to
//! the end of a queue at its release and its generation moves on, never to 0, so a handle of a unit gone names
//! none). Every storage read whose destination lies in a unit is noted in it: where in the unit, and what it
//! reads (file object, offset, sizes, options: [`content key`](Core::read)). That set is the unit's content.
//!
//! **Kept.** When the title releases the placed texture at a unit's start and frees the unit, a host copy
//! that held the whole texture (plain, every level, no stand-in) is kept in the store under the unit's
//! content and the texture's description, instead of being retired. Not kept: a unit any page of which the
//! title's table does not keep GPU-only (F24), one the title's CPU read ([`cpu_reads`]), one whose reads
//! went another way than its content said, one the host wrote.
//!
//! **Served (`=1`).** The first read into a new unit is looked up in the store; found (same unit size, a read
//! of the same content at the same place), the kept copy leaves the store for the unit, and that read and
//! each later one of the same content is not made ([`read`]: the request completes at once, nothing is
//! written, nothing told written). When the title's texture at the unit's start is first used, it takes the
//! kept copy as its host copy ([`before_make`]), marked as written by the host: no upload from title memory
//! is ever made into it, the sweeps pass it over. Should anything not fit (a read not in the content, a
//! texture of another description, one over the unit not at its start, a texture made before every read
//! came, the CPU reading it), the reads not made are made then, synchronously, before anyone reads the
//! memory ("materialized", counted; the hope is 0), and the unit is an ordinary one again.
//!
//! **Trim.** The store holds at most `DILIH_MIP_STORE_MB`, oldest out first; and while the card has no room
//! for new copies ([`crate::resource::room`]) or is over its budget, 256 MB of it go a second, so kept copies
//! never push the card over (AO296: over budget costs ~8 ms of card a frame). A copy is not kept while the
//! card has no room.
//!
//! **The CPU's texels** (larp apps/larp/src/mips.rs:31-52). larp moves loaded textures to the card too and so
//! gives the title's CPU readers (the eight CPU sampler view fills, the wind's readbacks, the colour ramp,
//! the rows reader) plain images. Here loaded textures stay in title memory, so those readers read what they
//! always read. The one streamed texture the CPU reads (`tex_hashed_texture_readback_once_q`'s, larp's
//! `cpu_read`) is never named: the reader's entry is hooked, and the unit under its texture is marked so,
//! made whole first if it was served. The level-0 block reader and the colour ramp's address call are hooked
//! the same way as a net (`dilih_hle` `dstorage::cardmips`).
//!
//! **`=count`** changes nothing: units, reads, the copies that would be kept and the reads that would not be
//! made (a model of the store with no copies in it), every 5 s.
//!
//! **`=2`**: larp's first pass too: a level set's bytes read into a buffer of the layer's, uploaded from it
//! and freed, never into title memory ([`first`]).

use std::any::Any;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub const OFF: u8 = 0;
pub const COUNT: u8 = 1;
pub const ON: u8 = 2;

mod first; // DILIH_CARD_MIPS=2: the first pass into buffers of ours, never title memory
pub use first::{Buffer, FIRST, Route, buffered};
pub(crate) use first::{read_through, whole_read};

fn read_mode(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => u64::from(ON),
        Some("2") => u64::from(FIRST),
        Some("count") => u64::from(COUNT),
        _ => u64::from(OFF),
    }
}

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_CARD_MIPS", read_mode);

/// The mode at the start: what the hooks of the run were set up for.
pub fn start_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = read_mode(std::env::var("DILIH_CARD_MIPS").ok().as_deref()) as u8;
        match mode {
            ON => tracing::info!(
                target: "dilih_gpu::host",
                "DILIH_CARD_MIPS=1: host copies of whole streamed levels are kept on the card by content (DILIH_MIP_STORE_MB={}); a level set kept there is served with no storage read, decode, detile or upload",
                store_cap() >> 20
            ),
            FIRST => tracing::info!(
                target: "dilih_gpu::host",
                "DILIH_CARD_MIPS=2: as =1, and a level set's first pass is read into a buffer of ours (DILIH_CARD_MIPS_BUFFER_MB={}), uploaded from there and freed: never into title memory",
                first::buffer_cap() >> 20
            ),
            COUNT => tracing::info!(target: "dilih_gpu::host", "DILIH_CARD_MIPS=count: what =1 would keep and serve, every 5 s; nothing changes"),
            _ => {}
        }
        mode
    })
}

/// Whether anything of this runs.
pub fn any() -> bool {
    start_mode() != OFF
}

static DISARMED: AtomicBool = AtomicBool::new(false);

/// A hook `=1` needs did not go in (another build): nothing is served from now on, counting goes on.
pub fn disarm(why: &str) {
    if !DISARMED.swap(true, Relaxed) && start_mode() >= ON {
        tracing::warn!(target: "dilih_gpu::host", why, "DILIH_CARD_MIPS=1|2 not armed: counting only (as =count)");
    }
}

/// The mode now (live), held to what the start allows.
pub fn mode() -> u8 {
    let start = start_mode();
    if start == OFF {
        return OFF;
    }
    let live = (SWITCH.get() as u8).min(FIRST);
    if live < ON {
        return live;
    }
    if start < ON || DISARMED.load(Relaxed) {
        return COUNT;
    }
    live.min(start)
}

/// The store's most bytes (`DILIH_MIP_STORE_MB`, 1024).
fn store_cap() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| std::env::var("DILIH_MIP_STORE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024) << 20)
}

/// FNV-1a over words; never 0.
fn fnv(words: impl IntoIterator<Item = u64>) -> u64 {
    words.into_iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, w| {
        w.to_le_bytes().iter().fold(h, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
    }) | 1
}

/// The content key of a storage read: what it reads (the runtime's file object number, the offset, the
/// sizes, the decoding options).
pub fn content_key(file: u64, offset: u64, source: u32, options: u64, destination: u32, intermediate: u32) -> u64 {
    fnv([file, offset, u64::from(source), options, u64::from(destination), u64::from(intermediate)])
}

/// A texture's description words as the store names them (the filler words left out by the caller).
pub(crate) fn desc_key(words: &[u32; 14]) -> u64 {
    fnv(words.iter().map(|&w| u64::from(w)))
}

// ---- Handles (larp crates/larp-gpu/src/mips.rs:24-31) ----

/// Bit 62: a handle.
const HANDLE: u64 = 1 << 62;
const INDEX_BITS: u32 = 24;
const GENERATION_SHIFT: u32 = 24;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << GENERATION_SHIFT | u64::from(index)
}

/// Index and generation of a value of a handle's shape.
fn parts(handle: u64) -> Option<(u32, u16)> {
    let generation = (handle >> GENERATION_SHIFT) as u16;
    (handle & !(HANDLE | 0xFF_FFFF_FFFF) == 0 && handle & HANDLE != 0 && generation != 0)
        .then_some(((handle & ((1 << INDEX_BITS) - 1)) as u32, generation))
}

struct Slot<R> {
    generation: u16,
    record: Option<R>,
}

/// Records under handles: an index goes to the back of a queue at its release, and its generation moves on.
pub(crate) struct Handles<R> {
    slots: Vec<Slot<R>>,
    free: VecDeque<u32>,
}

impl<R> Default for Handles<R> {
    fn default() -> Self {
        Handles { slots: Vec::new(), free: VecDeque::new() }
    }
}

impl<R> Handles<R> {
    /// `record` under a handle of its own; `None` when every index is in use.
    pub(crate) fn hand_out(&mut self, record: R) -> Option<u64> {
        let index = match self.free.pop_front() {
            Some(i) => i,
            None if self.slots.len() < 1 << INDEX_BITS => {
                self.slots.push(Slot { generation: 1, record: None });
                self.slots.len() as u32 - 1
            }
            None => return None,
        };
        let slot = &mut self.slots[index as usize];
        slot.record = Some(record);
        Some(handle_of(index, slot.generation))
    }

    pub(crate) fn get_mut(&mut self, handle: u64) -> Option<&mut R> {
        let (index, generation) = parts(handle)?;
        self.slots.get_mut(index as usize).filter(|s| s.generation == generation)?.record.as_mut()
    }

    /// The record goes; the handle names none from now on.
    pub(crate) fn release(&mut self, handle: u64) -> Option<R> {
        let (index, generation) = parts(handle)?;
        let slot = self.slots.get_mut(index as usize).filter(|s| s.generation == generation)?;
        let record = slot.record.take()?;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free.push_back(index);
        Some(record)
    }
}

// ---- The store (larp :1584, :1675) ----

/// A read of a unit: where in it (bytes from its start) and its content key.
pub(crate) type Read = (u32, u64);

/// A kept copy and its name. `item` is `None` in the model (`=count`).
pub(crate) struct Entry<T> {
    item: Option<T>,
    /// The texture's description ([`desc_key`]).
    key: u64,
    /// The unit's reads, sorted, each once.
    reads: Vec<Read>,
    len: usize,
    bytes: u64,
    tick: u64,
}

fn name_of(len: usize, reads: &[Read]) -> u64 {
    fnv(std::iter::once(len as u64).chain(reads.iter().flat_map(|&(at, key)| [u64::from(at), key])))
}

fn sorted(reads: &[Read]) -> Vec<Read> {
    let mut r = reads.to_vec();
    r.sort_unstable();
    r.dedup();
    r
}

pub(crate) struct Store<T> {
    by_name: HashMap<u64, Entry<T>>,
    /// Unit size and one read -> names holding it.
    index: HashMap<(usize, Read), Vec<u64>>,
    bytes: u64,
    tick: u64,
}

impl<T> Default for Store<T> {
    fn default() -> Self {
        Store { by_name: HashMap::new(), index: HashMap::new(), bytes: 0, tick: 0 }
    }
}

/// The most entries kept (a name each).
const MOST_ENTRIES: usize = 1 << 16;

impl<T> Store<T> {
    /// Keeps `e` under its name: what held the name before goes (returned).
    fn keep(&mut self, mut e: Entry<T>) -> Vec<T> {
        let name = name_of(e.len, &e.reads);
        let mut gone: Vec<T> = self.take(name).and_then(|old| old.item).into_iter().collect();
        if self.by_name.len() >= MOST_ENTRIES {
            gone.extend(self.trim_count(1));
        }
        self.tick += 1;
        e.tick = self.tick;
        for &r in &e.reads {
            self.index.entry((e.len, r)).or_default().push(name);
        }
        self.bytes += e.bytes;
        self.by_name.insert(name, e);
        gone
    }

    /// The name of the newest entry of a unit of `len` bytes that holds `read`.
    fn find(&self, len: usize, read: Read) -> Option<u64> {
        let names = self.index.get(&(len, read))?;
        names.iter().filter_map(|n| self.by_name.get(n).map(|e| (e.tick, *n))).max().map(|(_, n)| n)
    }

    fn get(&self, name: u64) -> Option<&Entry<T>> {
        self.by_name.get(&name)
    }

    fn take(&mut self, name: u64) -> Option<Entry<T>> {
        let e = self.by_name.remove(&name)?;
        self.bytes -= e.bytes;
        for r in &e.reads {
            if let Some(names) = self.index.get_mut(&(e.len, *r)) {
                names.retain(|&n| n != name);
                if names.is_empty() {
                    self.index.remove(&(e.len, *r));
                }
            }
        }
        Some(e)
    }

    /// The oldest out until at most `most` bytes are held, then oldest out until `more` bytes went besides.
    fn trim(&mut self, most: u64, more: u64) -> Vec<T> {
        let mut by_age: Vec<(u64, u64)> = self.by_name.iter().map(|(&n, e)| (e.tick, n)).collect();
        by_age.sort_unstable();
        let (mut out, mut went) = (Vec::new(), 0);
        for (_, name) in by_age {
            if self.bytes <= most && went >= more {
                break;
            }
            let beyond = self.bytes <= most;
            if let Some(e) = self.take(name) {
                if beyond {
                    went += e.bytes;
                }
                out.extend(e.item);
            }
        }
        out
    }

    fn trim_count(&mut self, n: usize) -> Vec<T> {
        let mut by_age: Vec<(u64, u64)> = self.by_name.iter().map(|(&n, e)| (e.tick, n)).collect();
        by_age.sort_unstable();
        by_age.into_iter().take(n).filter_map(|(_, name)| self.take(name)).filter_map(|e| e.item).collect()
    }
}

// ---- Units ----

pub(crate) struct Unit<T> {
    at: usize,
    len: usize,
    /// Its reads in the order they came, each once.
    reads: Vec<Read>,
    /// (`=1`) The kept copy it is served from.
    served: Option<Entry<T>>,
    /// (`=count`) The model entry it would be served from.
    would: Option<u64>,
    /// The texture at its start took the copy.
    adopted: bool,
    cpu_read: bool,
    /// Went another way than its content said: never kept.
    broken: bool,
    /// The reads not made, as the front end keeps them.
    skipped: Vec<Box<dyn Any + Send>>,
    /// The copy the texture at its start left at its release: (copy, description, bytes).
    stash: Option<(Option<T>, u64, u64)>,
    /// (`=2`) Its first pass.
    first: first::State,
}

impl<T> Unit<T> {
    fn new(at: usize, len: usize) -> Self {
        Unit {
            at,
            len,
            reads: Vec::new(),
            served: None,
            would: None,
            adopted: false,
            cpu_read: false,
            broken: false,
            skipped: Vec::new(),
            stash: None,
            first: first::State::default(),
        }
    }

    fn complete(&self, e: &Entry<T>) -> bool {
        sorted(&self.reads) == e.reads
    }
}

/// Counters (since the last line, but `ALIVE`-style ones read live).
pub(crate) mod n {
    pub(crate) const UNITS: usize = 0; // units handed out
    pub(crate) const READS: usize = 1; // reads into units
    pub(crate) const READ_BYTES: usize = 2;
    pub(crate) const OUTSIDE: usize = 3; // reads into no unit
    pub(crate) const SERVED: usize = 4; // units served (=1) / would be (=count)
    pub(crate) const SKIPPED: usize = 5; // reads not made (=1) / would not be (=count)
    pub(crate) const SKIPPED_BYTES: usize = 6;
    pub(crate) const ADOPTED: usize = 7; // textures that took a kept copy
    pub(crate) const DIVERGED: usize = 8; // a read not in the content (materialized)
    pub(crate) const INCOMPLETE: usize = 9; // a texture made before every read came (materialized)
    pub(crate) const OTHER_TEXTURE: usize = 10; // another description, or not at the start (materialized)
    pub(crate) const CPU_READ: usize = 11; // the CPU read a served unit (materialized)
    pub(crate) const KEPT: usize = 12; // copies kept (=1) / that would be (=count)
    pub(crate) const KEPT_BYTES: usize = 13;
    pub(crate) const TRIMMED: usize = 14;
    pub(crate) const TRIMMED_BYTES: usize = 15;
    pub(crate) const NOT_WHOLE: usize = 16; // released copies not whole (not kept)
    pub(crate) const NOT_KEPT: usize = 17; // units freed with no copy to keep, or not keepable
    pub(crate) const CPU_UNITS: usize = 18; // units the CPU read
    pub(crate) const NO_HANDLE: usize = 19;
    pub(crate) const MATERIALIZED_READS: usize = 20;
    pub(crate) const NO_ROOM: usize = 21; // (=1) copies not kept: the card had no room
    pub(crate) const BUFFERED: usize = 22; // (=2) units whose first pass went into a buffer
    pub(crate) const INTO: usize = 23; // reads into buffers
    pub(crate) const INTO_BYTES: usize = 24;
    pub(crate) const TAKEN: usize = 25; // units whose texture took its upload from the buffer
    pub(crate) const SPILLED: usize = 26; // buffers written into title memory after all
    pub(crate) const SPILLED_BYTES: usize = 27;
    pub(crate) const GIVEN_BACK: usize = 28; // bytes of pages given back after a buffer was freed
    pub(crate) const LATE: usize = 29; // reads into a unit after it was taken (must be 0)
    pub(crate) const BUFFER_FULL: usize = 30; // first passes into title memory: buffers at their cap
    pub(crate) const COUNT: usize = 31;
}

/// What [`Core::read`] says: whether the read is not made, and reads not made before to make now first.
pub(crate) struct Verdict {
    pub(crate) skip: bool,
    pub(crate) materialize: Vec<Box<dyn Any + Send>>,
}

/// What [`Core::before_make`] says.
pub(crate) enum Make<T> {
    /// No unit served under it: made as always.
    Normal,
    /// Take this copy.
    Adopt(T),
    /// Make these reads first, then make it as always.
    Materialize(Vec<Box<dyn Any + Send>>),
}

/// Units the texture at whose start was still alive at their free: the name waits for its release.
struct Pending {
    reads: Vec<Read>,
    len: usize,
    since: u64,
    /// Its texture took a kept copy (so the host wrote it, and that is no reason not to keep it).
    adopted: bool,
}

/// How long a freed unit waits for its texture's release (seconds).
const PENDING_SECONDS: u64 = 60;

pub(crate) struct Core<T> {
    handles: Handles<Unit<T>>,
    /// Unit start -> handle.
    units: BTreeMap<usize, u64>,
    pub(crate) store: Store<T>,
    pending: HashMap<usize, Pending>,
    pub(crate) counts: [u64; n::COUNT],
}

impl<T> Default for Core<T> {
    fn default() -> Self {
        Core { handles: Handles::default(), units: BTreeMap::new(), store: Store::default(), pending: HashMap::new(), counts: [0; n::COUNT] }
    }
}

impl<T: Clone> Core<T> {
    /// The unit whose bytes hold `[at, at + len)` (rounded up to its last 64 KiB page, as the title maps it).
    fn unit_of(&self, at: usize, len: usize) -> Option<u64> {
        let (&start, &h) = self.units.range(..=at).next_back()?;
        let unit_len = self.handles_len(h)?;
        let end = start.saturating_add(unit_len).div_ceil(64 << 10) * (64 << 10);
        (at.saturating_add(len) <= end).then_some(h)
    }

    fn handles_len(&self, h: u64) -> Option<usize> {
        let (index, generation) = parts(h)?;
        let slot = self.handles.slots.get(index as usize).filter(|s| s.generation == generation)?;
        slot.record.as_ref().map(|u| u.len)
    }

    /// Ends the unit under `h`: its served copy back in the store (unused), or out (returned) if a texture
    /// took it.
    fn end_unit(&mut self, h: u64) -> (Option<Unit<T>>, Vec<T>) {
        let Some(mut u) = self.handles.release(h) else { return (None, Vec::new()) };
        self.units.remove(&u.at);
        self.forget_buffer(&mut u);
        let mut out = Vec::new();
        if let Some(e) = u.served.take() {
            if u.adopted || u.cpu_read {
                out.extend(e.item);
            } else {
                out.extend(self.store.keep(e));
            }
        }
        (Some(u), out)
    }

    /// The title's level allocator handed out `[at, at + len)`.
    pub(crate) fn allocated(&mut self, at: usize, len: usize) -> Vec<T> {
        self.pending.remove(&at);
        let mut out = Vec::new();
        if let Some(&old) = self.units.get(&at) {
            out.extend(self.end_unit(old).1);
        }
        match self.handles.hand_out(Unit::new(at, len)) {
            Some(h) => {
                self.units.insert(at, h);
                self.counts[n::UNITS] += 1;
            }
            None => self.counts[n::NO_HANDLE] += 1,
        }
        out
    }

    /// The title freed the unit at `at`; `keepable`: all its pages GPU-only by the title's table. Returns the
    /// copies to retire.
    pub(crate) fn freed(&mut self, at: usize, keepable: bool, now: u64) -> Vec<T> {
        let Some(&h) = self.units.get(&at) else { return Vec::new() };
        let (Some(mut u), mut out) = self.end_unit(h) else { return Vec::new() };
        let keepable = keepable && !u.broken && !u.cpu_read && !u.reads.is_empty();
        match u.stash.take() {
            Some((item, key, bytes)) if keepable => {
                self.counts[n::KEPT] += 1;
                self.counts[n::KEPT_BYTES] += bytes;
                out.extend(self.store.keep(Entry { item, key, reads: sorted(&u.reads), len: u.len, bytes, tick: 0 }));
            }
            Some((item, _, _)) => {
                self.counts[n::NOT_KEPT] += 1;
                out.extend(item);
            }
            None if keepable => {
                if self.pending.len() < 1 << 16 {
                    self.pending.insert(at, Pending { reads: sorted(&u.reads), len: u.len, since: now, adopted: u.adopted });
                }
            }
            None => self.counts[n::NOT_KEPT] += 1,
        }
        out
    }

    /// The title released the placed texture at `at` (description `key`), whose host copy is `item` if it
    /// held the whole texture (`None` in the model, `whole` says), of `bytes`; `host_wrote`: the host wrote
    /// it. Returns the copies to retire.
    pub(crate) fn released(&mut self, at: usize, key: u64, item: Option<T>, whole: bool, bytes: u64, host_wrote: bool) -> Vec<T> {
        if !whole {
            self.counts[n::NOT_WHOLE] += 1;
            return item.into_iter().collect();
        }
        if let Some(&h) = self.units.get(&at)
            && let Some(u) = self.handles.get_mut(h)
        {
            if (host_wrote && !u.adopted) || u.broken || u.cpu_read {
                self.counts[n::NOT_KEPT] += 1;
                return item.into_iter().collect();
            }
            let old = u.stash.replace((item, key, bytes));
            return old.and_then(|(i, _, _)| i).into_iter().collect();
        }
        match self.pending.remove(&at) {
            Some(p) if !host_wrote || p.adopted => {
                self.counts[n::KEPT] += 1;
                self.counts[n::KEPT_BYTES] += bytes;
                self.store.keep(Entry { item, key, reads: p.reads, len: p.len, bytes, tick: 0 })
            }
            _ => item.into_iter().collect(),
        }
    }

    /// The unit a read whose destination the title sees at `shown` lands in: its start, its bytes, and
    /// whether no read came into it yet (the serving is decided at the first).
    pub(crate) fn span(&self, shown: &[(usize, usize)]) -> Option<(usize, usize, bool)> {
        let h = shown.iter().find_map(|&(at, len)| self.unit_of(at, len))?;
        let (index, generation) = parts(h)?;
        let u = self.handles.slots.get(index as usize).filter(|s| s.generation == generation)?.record.as_ref()?;
        Some((u.at, u.len, u.reads.is_empty()))
    }

    /// A storage read of content `key` and `bytes` bytes whose destination the title sees at `shown`;
    /// `may_serve`: its unit is all GPU-only by the title's table and no texture over it has a host copy
    /// yet (asked by the caller for a first read); `saved` keeps the request for a later making.
    pub(crate) fn read(
        &mut self,
        shown: &[(usize, usize)],
        key: u64,
        bytes: u64,
        mode: u8,
        may_serve: bool,
        saved: impl FnOnce() -> Box<dyn Any + Send>,
    ) -> Verdict {
        let mut v = Verdict { skip: false, materialize: Vec::new() };
        let Some(h) = shown.iter().find_map(|&(at, len)| self.unit_of(at, len)) else {
            self.counts[n::OUTSIDE] += 1;
            return v;
        };
        let at = shown.iter().find(|&&(a, l)| self.unit_of(a, l) == Some(h)).map_or(0, |&(a, _)| a);
        let Some(u) = self.handles.get_mut(h) else { return v };
        let read: Read = ((at - u.at) as u32, key);
        let first = u.reads.is_empty();
        if !u.reads.contains(&read) {
            u.reads.push(read);
        }
        self.counts[n::READS] += 1;
        self.counts[n::READ_BYTES] += bytes;
        if first {
            if mode == OFF || u.cpu_read || !may_serve {
                return v;
            }
            let Some(name) = self.store.find(u.len, read) else { return v };
            // A name the model kept (no copy) serves nothing.
            if first::serves(mode) && self.store.get(name).is_none_or(|e| e.item.is_none()) {
                return v;
            }
            self.counts[n::SERVED] += 1;
            if mode == COUNT {
                u.would = Some(name);
            } else {
                u.served = self.store.take(name);
                u.skipped.push(saved());
                v.skip = true;
            }
            self.counts[n::SKIPPED] += 1;
            self.counts[n::SKIPPED_BYTES] += bytes;
            return v;
        }
        if let Some(e) = &u.served {
            if e.reads.binary_search(&read).is_ok() {
                u.skipped.push(saved());
                self.counts[n::SKIPPED] += 1;
                self.counts[n::SKIPPED_BYTES] += bytes;
                v.skip = true;
            } else {
                self.counts[n::DIVERGED] += 1;
                v.materialize = Self::unserve(&mut self.store, u, &mut self.counts);
            }
        } else if let Some(name) = u.would {
            if self.store.get(name).is_some_and(|e| e.reads.binary_search(&read).is_ok()) {
                self.counts[n::SKIPPED] += 1;
                self.counts[n::SKIPPED_BYTES] += bytes;
            } else {
                self.counts[n::DIVERGED] += 1;
                u.would = None;
            }
        }
        v
    }

    /// The unit is an ordinary one again: its reads not made, to make now (the served copy back in the store
    /// unless a texture took it).
    fn unserve(store: &mut Store<T>, u: &mut Unit<T>, counts: &mut [u64; n::COUNT]) -> Vec<Box<dyn Any + Send>> {
        u.broken = true;
        if !u.adopted
            && let Some(e) = u.served.take()
        {
            // Unused: its bytes are as they were. What it replaces in the store goes with it, nothing else.
            drop(store.keep(e));
        }
        let skipped = std::mem::take(&mut u.skipped);
        counts[n::MATERIALIZED_READS] += skipped.len() as u64;
        skipped
    }

    /// The title's texture over `[start, start + len)` (description `key`) gets its first host copy.
    pub(crate) fn before_make(&mut self, start: usize, len: usize, key: u64) -> Make<T> {
        let Some(h) = self.unit_of(start, len.max(1)) else { return Make::Normal };
        if let Some(make) = self.taken_other(h) {
            return make;
        }
        let Some(u) = self.handles.get_mut(h) else { return Make::Normal };
        let Some(e) = &u.served else { return Make::Normal };
        let at_start = start == u.at && e.key == key;
        if at_start
            && u.complete(e)
            && let Some(item) = e.item.clone()
        {
            if !u.adopted {
                u.adopted = true;
                self.counts[n::ADOPTED] += 1;
            }
            return Make::Adopt(item);
        }
        self.counts[if at_start { n::INCOMPLETE } else { n::OTHER_TEXTURE }] += 1;
        Make::Materialize(Self::unserve(&mut self.store, u, &mut self.counts))
    }

    /// Whether the unit starting at `start` is served and its texture took the copy: its title memory holds
    /// nothing to read.
    pub(crate) fn master(&self, start: usize) -> bool {
        let Some(&h) = self.units.get(&start) else { return false };
        let Some((index, generation)) = parts(h) else { return false };
        self.handles
            .slots
            .get(index as usize)
            .filter(|s| s.generation == generation)
            .and_then(|s| s.record.as_ref())
            .is_some_and(|u| u.adopted && !u.broken && (u.served.is_some() || u.first.taken > 0))
    }

    /// The title's CPU reads texels at `at`: the unit under it is never named; reads not made are made now.
    pub(crate) fn cpu_reads(&mut self, at: usize) -> Vec<Box<dyn Any + Send>> {
        let Some(h) = self.unit_of(at, 1) else { return Vec::new() };
        let Some(u) = self.handles.get_mut(h) else { return Vec::new() };
        if !u.cpu_read {
            u.cpu_read = true;
            self.counts[n::CPU_UNITS] += 1;
        }
        if (u.served.is_none() && u.first.taken < 2) || u.broken {
            return Vec::new();
        }
        self.counts[n::CPU_READ] += 1;
        Self::unserve(&mut self.store, u, &mut self.counts)
    }

    /// Trims the store to `most` bytes, and `more` bytes besides; freed units waiting longer than allowed
    /// are let go. Returns the copies to retire.
    pub(crate) fn trim(&mut self, most: u64, more: u64, now: u64) -> Vec<T> {
        self.pending.retain(|_, p| now.saturating_sub(p.since) < PENDING_SECONDS);
        let before = self.store.bytes;
        let entries = self.store.by_name.len();
        let out = self.store.trim(most, more);
        self.counts[n::TRIMMED] += (entries - self.store.by_name.len()) as u64;
        self.counts[n::TRIMMED_BYTES] += before - self.store.bytes;
        out
    }

    /// Units alive and their bytes.
    pub(crate) fn alive(&self) -> (usize, u64) {
        let bytes = self.handles.slots.iter().filter_map(|s| s.record.as_ref()).map(|u| u.len as u64).sum();
        (self.units.len(), bytes)
    }
}

// ---- The layer's side ----

#[cfg(windows)]
type Item = std::sync::Arc<crate::resource::HostTexture>;

#[cfg(windows)]
static CORE: Mutex<Option<Core<Item>>> = Mutex::new(None);

#[cfg(windows)]
fn with<R>(f: impl FnOnce(&mut Core<Item>) -> R) -> R {
    f(CORE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Core::default))
}

static START: OnceLock<std::time::Instant> = OnceLock::new();

/// Seconds since the first call.
fn now() -> u64 {
    START.get_or_init(std::time::Instant::now).elapsed().as_secs()
}

/// Milliseconds since the first call.
fn now_ms() -> u64 {
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Does what [`Core::tick`] or [`Core::cpu_spill`] said.
#[cfg(windows)]
fn act_on(act: first::Act) {
    match act {
        first::Act::Mark { at, h } => {
            let this = crate::resource::placed_texture_at(at as u64);
            if let Some(this) = this {
                crate::texture::host_written(this);
            }
            let t = now_ms();
            with(|c| c.marked(h, this.is_some(), t));
        }
        first::Act::GiveBack { at, len } => {
            if crate::cardonly::give_back_dead(at, len) != 0 {
                let bytes = crate::cardonly::inside(at, at + len);
                with(|c| c.counts[n::GIVEN_BACK] += (bytes.1 - bytes.0) as u64);
            }
        }
        first::Act::Spill { at, len, buffer, h } => {
            first::settle(&buffer);
            // As the storage write would have: through our copy into title memory, noted as our write.
            crate::host::copy_mapped(at as *mut u8, buffer.ptr(), len.min(buffer.len()), true);
            crate::title_memory_written(at, len, false);
            with(|c| c.spilled(h));
        }
    }
}

#[cfg(windows)]
fn retire(items: Vec<Item>) {
    for item in items {
        crate::host::retire(item);
    }
}

/// What makes the reads not made (`dilih_hle`'s storage front end), synchronously.
pub type Materialize = fn(Vec<Box<dyn Any + Send>>);
static MATERIALIZE: AtomicUsize = AtomicUsize::new(0);

pub fn set_materialize(f: Materialize) {
    MATERIALIZE.store(f as usize, Relaxed);
}

/// Makes the reads not made, now; counted lost (logged) if no front end said how.
pub fn materialize(saved: Vec<Box<dyn Any + Send>>) {
    if saved.is_empty() {
        return;
    }
    match MATERIALIZE.load(Relaxed) {
        0 => tracing::warn!(target: "dilih_gpu::host", reads = saved.len(), "DILIH_CARD_MIPS: reads not made cannot be made (no front end)"),
        f => {
            // SAFETY: set from a `Materialize`.
            let f: Materialize = unsafe { std::mem::transmute::<usize, Materialize>(f) };
            f(saved);
        }
    }
}

/// F25: the title's level allocator handed out `[at, at + len)`.
#[cfg(windows)]
pub fn level_allocated(at: usize, len: usize) {
    if !any() || len == 0 {
        return;
    }
    start();
    retire(with(|c| c.allocated(at, len)));
}

/// F25: the title freed the level at `at`.
#[cfg(windows)]
pub fn level_freed(at: usize, len: usize) {
    if !any() || len == 0 {
        return;
    }
    let keepable = crate::pagekinds::table_gpu_only(at, len);
    let t = now();
    retire(with(|c| c.freed(at, keepable, t)));
}

/// A storage read (content `key`, `bytes`) whose destination the title sees at `shown` (`one_view`: at one
/// address): where it goes, and reads not made before that the caller makes first.
pub fn read(
    shown: &[(usize, usize)],
    key: u64,
    bytes: u64,
    one_view: bool,
    saved: impl FnOnce() -> Box<dyn Any + Send>,
) -> (Route, Vec<Box<dyn Any + Send>>) {
    let mode = mode();
    if mode == OFF {
        return (Route::Run, Vec::new());
    }
    let Some((at, len, first)) = with(|c| c.span(shown)) else {
        with(|c| c.counts[n::OUTSIDE] += 1);
        return (Route::Run, Vec::new());
    };
    // Asked with no lock of ours held (the table's and the textures' locks are taken).
    let may_serve = first
        && crate::pagekinds::table_gpu_only(at, len)
        && crate::resource::placed_copy_in(at as u64, len as u64).is_none();
    let ask = first::Ask { mode, may_serve, one_view, cap: first::buffer_cap(), now: now_ms() };
    with(|c| c.route(shown, key, bytes, &ask, saved))
}

/// The title's placed texture `[start, start + len)` (description `key`) gets its first host copy: the kept
/// copy it takes, if any. Reads not made under it are made first when it does not fit.
#[cfg(windows)]
pub(crate) fn before_make(start: usize, len: usize, key: u64) -> Option<Item> {
    if !any() {
        return None;
    }
    match with(|c| c.before_make(start, len, key)) {
        Make::Normal => None,
        Make::Adopt(item) => Some(item),
        Make::Materialize(saved) => {
            materialize(saved);
            None
        }
    }
}

/// Whether the copy of the texture at `start` is the master of its bytes: a served unit's taken copy.
#[cfg(windows)]
pub(crate) fn master(start: usize) -> bool {
    any() && with(|c| c.master(start))
}

/// The title released the placed texture at `at`: see [`Core::released`].
#[cfg(windows)]
pub(crate) fn released(at: usize, key: u64, item: Option<Item>, bytes: u64, host_wrote: bool) {
    if !any() {
        return;
    }
    let whole = item.is_some();
    let mode = mode();
    if whole && first::serves(mode) && !crate::resource::room(crate::host::host().and_then(|h| h.video_memory())) {
        with(|c| c.counts[n::NO_ROOM] += 1);
        retire(item.into_iter().collect());
        return;
    }
    // The model keeps names only.
    let item = item.filter(|_| first::serves(mode));
    retire(with(|c| c.released(at, key, item, whole, bytes, host_wrote)));
}

/// The title's CPU reads texels at `at` (a hooked reader).
pub fn cpu_reads(at: usize) {
    if !any() || at == 0 {
        return;
    }
    #[cfg(windows)]
    {
        // A buffer under it goes into title memory first.
        if let Some(act) = with(|c| c.cpu_spill(at)) {
            act_on(act);
        }
        let saved = with(|c| c.cpu_reads(at));
        if !saved.is_empty() {
            static SAID: AtomicUsize = AtomicUsize::new(0);
            if SAID.fetch_add(1, Relaxed) < 16 {
                tracing::warn!(target: "dilih_gpu::host", at = format_args!("{at:#x}"), reads = saved.len(), "DILIH_CARD_MIPS: the CPU reads a served level set: its reads are made now");
            }
            materialize(saved);
        }
    }
}

/// The thread: trims the store once a second, a line every 5 s.
#[cfg(windows)]
fn start() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let _ = std::thread::Builder::new().name("dilih-card-mips".into()).spawn(|| {
            let mut tick = 0u64;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                tick += 1;
                // (`=2`) Units whose texture took its upload from the buffer, buffers to free or spill.
                let t = now_ms();
                for act in with(|c| c.tick(t)) {
                    act_on(act);
                }
                if !tick.is_multiple_of(10) {
                    continue;
                }
                let second = tick / 10;
                let memory = crate::host::host().and_then(|h| h.video_memory());
                let tight = !crate::resource::room(memory) || memory.is_some_and(|[budget, used, ..]| used > budget);
                let t = now();
                retire(with(|c| c.trim(store_cap(), if tight { 256 << 20 } else { 0 }, t)));
                if second.is_multiple_of(5) {
                    let line = with(|c| {
                        let l = line(c, mode());
                        c.counts = [0; n::COUNT];
                        l
                    });
                    tracing::info!(target: "dilih_gpu::host", "{line}");
                }
            }
        });
    });
}

fn line<T: Clone>(c: &Core<T>, mode: u8) -> String {
    let k = &c.counts;
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let (units, unit_bytes) = c.alive();
    let would = if first::serves(mode) { "" } else { "would be " };
    format!(
        "card mips (DILIH_CARD_MIPS={}): units {units} alive ({:.0} MB), {} new; reads into units {} ({:.0} MB), outside {}; \
         {would}served {} units, reads {would}not made {} ({:.0} MB); copies taken {}; made after all {} reads (read not in content {}, \
         made before its reads {}, other texture {}, CPU read {}); {would}kept {} ({:.0} MB), released not whole {}, not kept {}; \
         not kept for want of room {}; store {} ({:.0} of {:.0} MB), trimmed {} ({:.0} MB); units the CPU read {}; no handle {}; \
         first pass (=2): units into buffers {}, reads {} ({:.0} MB), buffers held {:.0} MB, taken by their texture {}, \
         pages given back {:.0} MB, spilled into title memory {} ({:.0} MB), buffers full {}, late reads {} (must be 0)",
        match mode {
            ON => "1",
            FIRST => "2",
            COUNT => "count",
            _ => "off",
        },
        mb(unit_bytes),
        k[n::UNITS],
        k[n::READS],
        mb(k[n::READ_BYTES]),
        k[n::OUTSIDE],
        k[n::SERVED],
        k[n::SKIPPED],
        mb(k[n::SKIPPED_BYTES]),
        k[n::ADOPTED],
        k[n::MATERIALIZED_READS],
        k[n::DIVERGED],
        k[n::INCOMPLETE],
        k[n::OTHER_TEXTURE],
        k[n::CPU_READ],
        k[n::KEPT],
        mb(k[n::KEPT_BYTES]),
        k[n::NOT_WHOLE],
        k[n::NOT_KEPT],
        k[n::NO_ROOM],
        c.store.by_name.len(),
        mb(c.store.bytes),
        mb(store_cap()),
        k[n::TRIMMED],
        mb(k[n::TRIMMED_BYTES]),
        k[n::CPU_UNITS],
        k[n::NO_HANDLE],
        k[n::BUFFERED],
        k[n::INTO],
        mb(k[n::INTO_BYTES]),
        mb(first::held()),
        k[n::TAKEN],
        mb(k[n::GIVEN_BACK]),
        k[n::SPILLED],
        mb(k[n::SPILLED_BYTES]),
        k[n::BUFFER_FULL],
        k[n::LATE],
    )
}

#[cfg(test)]
mod tests;
