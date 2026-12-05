//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`dilih-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! The title shows one physical page at several addresses, and writes it
//! through one while the card reads it at another. So a block is clean, and
//! known by its bit, only while every view of its page is read-only
//! ([`cover`]): a write through any of them faults, opens them all and takes
//! clean and bit from all of them ([`open`]). A view mapped anew of a page
//! that is guarded elsewhere has the others looked at again
//! ([`views_mapped`]). What we write ourselves is told at one address and
//! counts at all ([`writing`], [`landed_beside`], [`wrote`]). Not so for a
//! page shown in more than [`MANY_VIEWS`] places (what the title shows where
//! it has nothing). `DILIH_VIEW_GUARD=0`: each address for itself, as
//! before.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// The parts of a page.
const PARTS: usize = PAGE / KERNEL_PAGE;
/// All of them.
const WHOLE: u16 = u16::MAX;

/// Whether the parts of a page that the kernel names are kept, and a refresh
/// copies those (`DILIH_PAGE_PARTS=0`: the 64 KiB page, as before).
///
/// The kernel says which 4 KiB pages were written, and a copy took the 64 KiB
/// around each: 29 MB a frame written so were most of 114 MB copied, and as
/// much sent up and hashed again on the card (session play-1125-0203, run
/// cpu-2). What is checked is as before, a page.
///
/// Live (`crate::live`): read for each page noted, with the journal held. Off,
/// a page noted loses its parts and is taken whole; on, a page that had none
/// gets them all stamped with its last write before this one, so a copy that
/// took it before then takes all of it. A page's parts are never newer than
/// what was written, either way.
fn parts_on() -> bool {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_PAGE_PARTS", crate::live::unless_zero);
    ON.on()
}

impl Journal {
    /// The pages of `[first, last)` ever found written, with the asking that last did, in
    /// page order. (`DILIH_JOURNAL_FLAT`) From the flat table for ranges it is quicker
    /// for; with `verify` from both, the map's used.
    fn written_in(&self, first: usize, last: usize) -> Vec<(usize, u64)> {
        let by_map = || -> Vec<(usize, u64)> { self.written.range(first..last).map(|(&p, &w)| (p, w)).collect() };
        let mode = if self.flat && last.saturating_sub(first) <= flat::MOST && flat::holds(first, last) { flat::mode() } else { 0 };
        match mode {
            0 => by_map(),
            1 => {
                flat::answered(last - first, None);
                flat::written_in(first, last)
            }
            _ => {
                let old = by_map();
                flat::answered(last - first, Some(flat::written_in(first, last) != old));
                old
            }
        }
    }

    /// Whether no page of `[first, last)` was found written after the copy took it
    /// (`taken`, from `first` on) or after `ranged`. (`DILIH_JOURNAL_FLAT`) As above.
    fn none_newer(&self, first: usize, last: usize, taken: &[u64], ranged: u64) -> bool {
        let by_map = || self.written.range(first..last).all(|(&page, &write)| write <= taken[page - first].max(ranged));
        let mode = if self.flat && flat::holds(first, last) { flat::mode() } else { 0 };
        match mode {
            0 => by_map(),
            1 => {
                flat::looked(last - first, None);
                flat::none_newer(first, taken, ranged)
            }
            _ => {
                let old = by_map();
                flat::looked(last - first, Some(flat::none_newer(first, taken, ranged) != old));
                old
            }
        }
    }

    /// Page `page` was found written by asking `now`: the parts in `parts`
    /// (a bit each). The asking that found it written before (0: none).
    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        // (Coder W) A stamp of a range over it is no more ([`BlockSeqs`]).
        bump_block(page);
        // (Coder W, `DILIH_REFRESH_STALE`) Into the log the copies read their changes from.
        stalelog::append(page, now);
        let before = self.written.insert(page, now).unwrap_or(0);
        // (`DILIH_JOURNAL_FLAT`) And in the table beside the map, kept in every mode.
        if self.flat {
            flat::note(page, now);
        }
        // (Coder W, diagnostics) The journal's size over the session, every 30 s.
        #[cfg(feature = "diagnostics")]
        {
            use std::sync::atomic::Ordering::Relaxed;
            static NOTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(30);
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let n = NOTES.fetch_add(1, Relaxed);
            if n % 4096 == 0 {
                let s = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
                if s >= NEXT.load(Relaxed) {
                    NEXT.store(s + 30, Relaxed);
                    tracing::info!(
                        seconds = s,
                        pages = self.written.len(),
                        pages_with_parts = self.parts.len(),
                        notes = n,
                        "the write journal: pages it holds (one stamp each, the last write) and pages with parts"
                    );
                }
            }
        }
        if parts == WHOLE || !parts_on() {
            self.parts.remove(&page);
            return before;
        }
        let all = self.parts.entry(page).or_insert([before; PARTS]);
        for (k, at) in all.iter_mut().enumerate() {
            if parts >> k & 1 != 0 {
                *at = now;
            }
        }
        before
    }

    /// The parts of `page` written by an asking after `taken`.
    fn parts_since(&self, page: usize, taken: u64) -> u16 {
        match self.parts.get(&page) {
            Some(all) => all.iter().enumerate().filter(|(_, at)| **at > taken).fold(0, |m, (k, _)| m | 1 << k),
            None => WHOLE,
        }
    }
}

/// Of the pages of a copy that were written after it took them (page number,
/// the asking it took the page at): the parts to take again, a bit for each
/// 4 KiB, in the same order.
pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    let j = journal();
    pages.iter().map(|&(page, taken)| j.parts_since(page, taken)).collect()
}

/// Numbers the askings; 0 is "never". Counted up with the journal held
/// (shared will do: what notes an answer holds it alone).
static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (Coder H, F23 meter; coder K, `DILIH_GPU_ONLY`) The number of the last
/// asking so far (no new one). (Both trees added it; one kept.)
pub(crate) fn asking_now() -> u64 {
    ASKED.load(std::sync::atomic::Ordering::Relaxed)
}

fn next_asking() -> u64 {
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// A title-memory range whose changed pages another subsystem needs to read.
pub(crate) struct Tracked {
    start: usize,
    end: usize,
    seen: Mutex<BTreeMap<usize, u64>>,
}

/// Tracks a runtime GPU-memory range, including physical-page views when
/// `views` is true. Other process memory is not tracked.
pub(crate) fn track(start: usize, len: usize, views: bool) -> Option<Tracked> {
    let end = start.checked_add(len)?;
    if len == 0 || writes(start, end, views).is_none() {
        return None;
    }
    Some(Tracked {
        start,
        end,
        seen: Mutex::default(),
    })
}

struct Journal {
    /// Page number → the asking that last found it written.
    written: BTreeMap<usize, u64>,
    /// The same for each of a page's sixteen parts ([`KERNEL_PAGE`]), where
    /// the parts are known ([`parts_on`]); a page that is not here was
    /// written whole, as far as anyone knows.
    parts: std::collections::HashMap<usize, [u64; PARTS], std::hash::BuildHasherDefault<PageHash>>,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    ahead: Ahead,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
    /// Whether this is the journal the flat table mirrors ([`flat`]): the one there is,
    /// not one a test makes for itself.
    flat: bool,
}

/// Read by many threads at once (a submission's refreshes run on several),
/// written only to note an answer: the kernel is asked, and view memory
/// guarded, with the range held in [`ASKING`] and not under this lock. Under
/// one lock for all of it those threads ran one at a time: 22 of 96 looks at
/// the submitting thread, and one in six of those at the six threads beside
/// it, found it waiting for that lock (run pooloff1). The page ranges of
/// [`Journal::ahead`]. `DILIH_AHEAD_SEARCH=1` (default off: one walk through
/// all of them per question, as before): kept by their starts with, for
/// each, the furthest end of it and those before it, so whether one holds a
/// range is found by halving (each refresh asked two or three times, 10,000
/// refreshes a frame, a few hundred ranges). The same answers either way.
struct Ahead {
    ranges: Vec<(usize, usize)>,
    most: Vec<usize>,
    /// (`DILIH_CLEAN_SNAP`) The same ranges, for threads that read them without the
    /// journal's lock ([`aheadsnap`]); `None`: none (or the switch is off).
    snap: Option<std::sync::Arc<aheadsnap::Sorted>>,
}

/// (CPU round 2) The page ranges the asking stands for, searched by halving and read
/// without the journal's lock.
mod aheadsnap;

/// (`DILIH_ASK_HOLD_RUNS`) A submission's asking holds only the runs it asks about.
mod holdruns;

/// (`DILIH_ASK_HOLD_OWN`) The same in both parts of the asking, live, with a verify.
mod holdown;

/// (`DILIH_ASK_AHEAD`) A submission's asking made while the one before it is prepared.
pub(crate) mod askahead;

fn ahead_search() -> bool {
    aheadsnap::search()
}

impl Ahead {
    const fn new() -> Ahead {
        Ahead { ranges: Vec::new(), most: Vec::new(), snap: None }
    }

    fn set(&mut self, ranges: Vec<(usize, usize)>) {
        self.set_with(ranges, ahead_search());
    }

    /// [`Ahead::set`], searched by halving or not.
    fn set_with(&mut self, mut ranges: Vec<(usize, usize)>, search: bool) {
        self.most.clear();
        if search {
            ranges.sort_unstable();
            let mut most = 0;
            self.most.extend(ranges.iter().map(|r| {
                most = most.max(r.1);
                most
            }));
        }
        self.ranges = ranges;
        // (`DILIH_LOOK_GEN`: its stamps read them the same way. Turned on while an asking stands,
        // there are none until the next: its stamps then answer nothing, and the looks are made.)
        self.snap = ((aheadsnap::on() || crate::lookgen::mode() != crate::lookgen::OFF || cfg!(test)) && !self.ranges.is_empty())
            .then(|| std::sync::Arc::new(aheadsnap::Sorted::new(self.ranges.clone())));
        aheadsnap::changed();
    }

    fn clear(&mut self) {
        self.ranges.clear();
        self.most.clear();
        self.snap = None;
        aheadsnap::changed();
    }

    fn take(&mut self) -> Vec<(usize, usize)> {
        self.most.clear();
        self.snap = None;
        aheadsnap::changed();
        std::mem::take(&mut self.ranges)
    }

    /// Whether one of the ranges holds pages `[first, last)`.
    fn holds(&self, first: usize, last: usize) -> bool {
        if self.most.len() == self.ranges.len() && !self.ranges.is_empty() {
            // Those that start at `first` or before; of them the furthest end.
            let n = self.ranges.partition_point(|r| r.0 <= first);
            return n > 0 && self.most[n - 1] >= last;
        }
        self.ranges.iter().any(|&(a, b)| a <= first && last <= b)
    }
}

static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    written: BTreeMap::new(),
    parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
    ahead: Ahead::new(),
    ahead_asked: 0,
    kept: false,
    flat: true,
});

fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()))
}

fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
    match JOURNAL.try_write() {
        Ok(j) => j,
        Err(_) => waited(2, || JOURNAL.write().unwrap_or_else(|e| e.into_inner())),
    }
}

/// (Coder W, `DILIH_CLEAN_STAMP`) Per 64 KiB block, the number of the last change of what
/// [`nothing_new`] reads of it when its blocks are known by their bits: a journal note of the
/// block, its published bit cleared, a write beside its guard. Numbers come from one counter,
/// so "no block of a range changed since number `n`" is a walk over the range's blocks with
/// no lock. A range found clean by its bits with the counter at `n` (read before the look) is
/// clean while every block's number is still at most `n` (the copy's own notes only grow more
/// current; shaders' ranges in flight clear the copy's stamp).
struct BlockSeqs([std::sync::atomic::AtomicPtr<[std::sync::atomic::AtomicU64; BlockSeqs::IN_PIECE]>; BlockSeqs::PIECES]);

impl BlockSeqs {
    /// Blocks of a piece (1 GiB).
    const IN_PIECE: usize = 1 << 14;
    /// 128 TiB.
    const PIECES: usize = 1 << 17;

    fn piece(&self, block: usize) -> Option<&[std::sync::atomic::AtomicU64; BlockSeqs::IN_PIECE]> {
        let p = self.0.get(block / Self::IN_PIECE)?.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: null, or a piece made by `bump`, never freed.
        unsafe { p.as_ref() }
    }
}

static BLOCK_SEQS: BlockSeqs = BlockSeqs([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; BlockSeqs::PIECES]);
static BLOCK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The number a look about to begin is stamped with.
pub(crate) fn block_seq_now() -> u64 {
    BLOCK_SEQ.load(std::sync::atomic::Ordering::SeqCst)
}

/// Block `block` changed (see [`BlockSeqs`]).
fn bump_block(block: usize) {
    use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
    let Some(place) = BLOCK_SEQS.0.get(block / BlockSeqs::IN_PIECE) else {
        return;
    };
    if place.load(Acquire).is_null() {
        let piece: Box<[std::sync::atomic::AtomicU64; BlockSeqs::IN_PIECE]> =
            Box::new([const { std::sync::atomic::AtomicU64::new(0) }; BlockSeqs::IN_PIECE]);
        let piece = Box::into_raw(piece);
        if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
            // SAFETY: made just now, and another thread's is there.
            drop(unsafe { Box::from_raw(piece) });
        }
    }
    let n = BLOCK_SEQ.fetch_add(1, SeqCst) + 1;
    if let Some(piece) = BLOCK_SEQS.piece(block) {
        piece[block % BlockSeqs::IN_PIECE].fetch_max(n, SeqCst);
    }
}

/// (Coder W) `DILIH_REFRESH_STALE`: every journal note, in order, per region of 1 GiB of
/// title address space (64 KiB pages, each note with its asking). A copy
/// reads what was added over its span since it last read ([`stalelog::pull`]) and marks those
/// pages stale: what the journal has noted since, whatever noted it (askings, guards, our writes,
/// landings, other views noted by their callers). A region keeps its last `KEEP` notes; a copy
/// that read before what was dropped marks its whole span in that region stale (as at its
/// first read).
pub(crate) mod stalelog {
    use std::collections::{HashMap, VecDeque};
    use std::sync::RwLock;

    /// Pages of a region (1 GiB).
    pub(crate) const REGION: usize = 1 << 14;
    const KEEP: usize = 1 << 19;

    /// 0 off, 1 on, 2 verify.
    pub(crate) fn mode() -> u8 {
        static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| match std::env::var("DILIH_REFRESH_STALE").as_deref().map(str::trim) {
            Ok("1") => 1,
            Ok("verify") => 2,
            _ => 0,
        })
    }

    struct Region {
        /// The number of `pages[0]`.
        first: u64,
        /// The page (in the region) and the asking that noted it (the latest, for a repeat).
        pages: VecDeque<(u32, u64)>,
    }

    static LOG: RwLock<Option<HashMap<usize, Region>>> = RwLock::new(None);

    /// Page `page` was noted (under the journal's lock).
    pub(super) fn append(page: usize, asking: u64) {
        if mode() == 0 {
            return;
        }
        let (region, at) = (page / REGION, (page % REGION) as u32);
        let mut log = LOG.write().unwrap_or_else(|e| e.into_inner());
        let r = log.get_or_insert_with(HashMap::new).entry(region).or_insert(Region { first: 0, pages: VecDeque::new() });
        // (No folding of a repeat into the last entry: a copy may have read that one already, and
        // would never see the repeat; run-237's remaining misses.)
        if r.pages.len() >= KEEP {
            r.pages.pop_front();
            r.first += 1;
        }
        r.pages.push_back((at, asking));
    }

    /// Of the pages `[first, last)`: marks in `stale` (a bit per page from `first`) every page
    /// noted since `pos` (per region, the number to read from; updated), all of a region's
    /// pages if what it had read is gone.
    /// Returns the pages it marked whose note came after asking `now` (the caller's answer has
    /// not seen them: they stay stale after it takes the range).
    pub(crate) fn pull(first: usize, last: usize, pos: &mut HashMap<usize, u64>, stale: &mut [u64], now: u64) -> Vec<usize> {
        let mut later = Vec::new();
        let log = LOG.read().unwrap_or_else(|e| e.into_inner());
        let Some(log) = log.as_ref() else {
            return later;
        };
        let mut mark = |page: usize| {
            let i = page - first;
            stale[i / 64] |= 1 << (i % 64);
        };
        for region in first / REGION..=(last.max(first + 1) - 1) / REGION {
            let Some(r) = log.get(&region) else {
                continue;
            };
            let end = r.first + r.pages.len() as u64;
            let from = pos.get(&region).copied();
            let (lo, hi) = ((region * REGION).max(first), ((region + 1) * REGION).min(last));
            match from {
                Some(p) if p >= r.first => {
                    for &(at, asking) in r.pages.range((p - r.first) as usize..) {
                        let page = region * REGION + at as usize;
                        if (lo..hi).contains(&page) {
                            mark(page);
                            if asking > now {
                                later.push(page);
                            }
                        }
                    }
                }
                _ => (lo..hi).for_each(&mut mark),
            }
            pos.insert(region, end);
        }
        later
    }
}

/// (Coder W, `DILIH_REFRESH_STALE=1`) The number `writes` would answer `[start, end)` with from
/// the journal alone (its blocks known by their bits, or the submission's asking holds it), with
/// nothing asked; `None` if it would ask the kernel or the guards.
pub(crate) fn journal_answer(start: usize, end: usize) -> Option<u64> {
    if !light() {
        return None;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if published(start, end) {
        let _j = journal();
        return Some(next_asking());
    }
    let j = journal();
    j.ahead.holds(first, last).then_some(j.ahead_asked)
}

/// (Coder W, `DILIH_REFRESH_STALE=1`) The asking that last found each of `pages` written (0:
/// never), as the journal has it.
pub(crate) fn last_written(pages: &[usize]) -> Vec<u64> {
    let j = journal();
    pages.iter().map(|p| j.written.get(p).copied().unwrap_or(0)).collect()
}

/// Whether no block of `[start, end)` changed after number `n` ([`BlockSeqs`]).
pub(crate) fn blocks_unchanged_since(start: usize, end: usize, n: u64) -> bool {
    (start / BLOCK..end.div_ceil(BLOCK))
        .all(|b| BLOCK_SEQS.piece(b).is_none_or(|p| p[b % BlockSeqs::IN_PIECE].load(std::sync::atomic::Ordering::SeqCst) <= n))
}

/// Whether a range [`nothing_new`] answered clean from the journal when the block counter was
/// `n` is still clean: the submission's asking still covers it (or its bits know it), and no
/// block of it changed since. A range the asking no longer covers is looked at again (writes
/// since are not in the journal yet).
pub(crate) fn journal_still_clean(start: usize, end: usize, n: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // (`DILIH_CLEAN_SNAP`) The asking's ranges as this thread last read them, if they
    // have not changed since: no lock. In the same order as below: the bits and the ranges first,
    // the blocks' numbers after (a block noted after those were read fails the stamp).
    if aheadsnap::on() {
        return journal_still_clean_snap(start, end, n);
    }
    let known = published(start, end);
    let j = journal();
    let quiet = (known || j.ahead.holds(first, last)) && blocks_unchanged_since(start, end, n);
    drop(j);
    quiet
}

/// (`DILIH_CLEAN_SNAP`) [`journal_still_clean`] with the asking's ranges as this thread last
/// read them ([`aheadsnap::holds_now`]).
fn journal_still_clean_snap(start: usize, end: usize, n: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let known = published(start, end)
        || aheadsnap::holds_now(first, last, || {
            let j = journal();
            // (Read under the lock: the number goes with these ranges.)
            (aheadsnap::GEN.load(std::sync::atomic::Ordering::SeqCst), j.ahead.snap.clone())
        });
    known && blocks_unchanged_since(start, end, n)
}

/// (`DILIH_LOOK_GEN`, [`crate::lookgen`]) Whether a range a look found clean when the block
/// counter was `n` (read before the look) would be found clean now, as far as the watch goes:
/// its blocks are known by their bits or the asking that stands holds it (the ranges as this
/// thread last read them, read again under the journal's lock when they changed), and no block
/// of it changed since `n`. No lock unless the asking's ranges changed.
pub(crate) fn clean_since(start: usize, end: usize, n: u64) -> bool {
    journal_still_clean_snap(start, end, n)
}

/// Whether every block of `[start, end)` is known clean by its bits ([`published`]).
pub(crate) fn known_by_bits(start: usize, end: usize) -> bool {
    published(start, end)
}

/// Since the last line: waits and nanoseconds of waiting, of all threads, for
/// the ranges held ([`ASKING`]), the journal to read it, the journal to note
/// in it, and the guards (faults of the title's among them).
#[cfg(feature = "diagnostics")]
static WAITS: [[std::sync::atomic::AtomicU64; 2]; 4] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4];

#[cfg(feature = "diagnostics")]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let began = std::time::Instant::now();
    let got = f();
    let ns = began.elapsed().as_nanos() as u64;
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(ns, Relaxed);
    // (Coder W) And by thread: which threads the trackers' locks hold up.
    crate::copystep::thread_ns(if what == 3 { crate::copystep::T_GUARDS } else { crate::copystep::T_OTHER_LOCKS }, ns);
    got
}

#[cfg(not(feature = "diagnostics"))]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    // (`DILIH_CHECK_SPLIT`) Timed for its line; else as it was.
    crate::checklean::lock_wait(what, f)
}

/// [`WAITS`], taken, for the log: per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn lock_waits(frames: f64) -> String {
    let of = |what: usize| {
        let [n, ns] = [0, 1].map(|i| WAITS[what][i].swap(0, std::sync::atomic::Ordering::Relaxed));
        format!("{:.0} {:.2} ms", n as f64 / frames, ns as f64 / 1e6 / frames)
    };
    format!("ranges held {}, journal read {}, journal noted in {}, guards {}", of(0), of(1), of(2), of(3))
}

/// The page ranges some thread is asking about: asking forgets what it
/// answers, so until the answer is in the journal no other thread may ask
/// about any of the same pages (it would be told they were not written).
/// Taken before the journal's lock, never under it.
static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// Pages `[first, last)` held in [`ASKING`] until dropped.
struct Asking(usize, usize);

impl Asking {
    fn hold(first: usize, last: usize) -> Asking {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| a < last && first < b) {
            // (`DILIH_ASK_HOLD_OWN=verify`) Behind a submission's asking that holds everything:
            // for pages it asks about, or for other memory.
            let behind = holdown::waits_behind(first, last).map(|same| (same, std::time::Instant::now()));
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| a < last && first < b) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
            if let Some((same, at)) = behind {
                holdown::waited_behind(same, at);
            }
        }
        held.push((first, last));
        Asking(first, last)
    }

    /// Everything: an asking for a whole submission.
    fn hold_all() -> Asking {
        Asking::hold(0, usize::MAX)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|&r| r == (self.0, self.1)) {
            held.swap_remove(i);
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

thread_local! {
    /// Room for the kernel's answer.
    static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The pages of `[first, last)` the kernel says were written since it was
/// last asked, in order, each once, with their written parts; `None` if the range is not write-watched
/// memory of one reservation. The caller holds the range ([`Asking`]).
fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        let mut count = (last - first) * PAGE / KERNEL_PAGE;
        if found.len() < count {
            found.resize(count, 0);
        }
        let mut granularity = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // (`DILIH_ASK_COST`: every call that answers is timed for the fit.)
        let timed = crate::askfit::learning().then(std::time::Instant::now);
        let bench = crate::subrec::clock();
        // (`DILIH_PREP_SPLIT`) The submitting thread's askings in its turn.
        let split = crate::host::prepsplit::ask_begin();
        // (`DILIH_CHECK_SPLIT`) Every thread's askings: wall, processor, pages.
        let check = crate::checklean::ask_begin();
        let zone = crate::timeline::span("write watch: an ask");
        let room = count;
        // One call: `flags` 1 resets what it finds, 0 only finds.
        let mut ask = |flags: u32, found: &mut Vec<usize>, count: &mut usize| {
            *count = room;
            // SAFETY: the answer buffer holds `room` entries.
            let rc = unsafe {
                GetWriteWatch(flags, (first * PAGE) as *const _, (last - first) * PAGE, found.as_mut_ptr().cast(), count, &mut granularity)
            };
            rc != 0
        };
        // (`DILIH_ASK_FAST`) Under a submission's asking: found without the reset (`1`), or both
        // ways compared and the resetting call's answer used (`verify`).
        let failed = match askfast::how() {
            askfast::ON => {
                let at = std::time::Instant::now();
                let failed = ask(0, &mut found, &mut count);
                if !failed && count > 0 {
                    askfast::found_call(at.elapsed().as_nanos() as u64);
                    // (The answer is in address order.)
                    askfast::found_at(found[0] / PAGE, found[count - 1] / PAGE + 1);
                }
                failed
            }
            askfast::VERIFY => {
                let failed = ask(0, &mut found, &mut count);
                let named: Vec<usize> = if failed { Vec::new() } else { found[..count].to_vec() };
                let failed = failed || ask(WRITE_WATCH_FLAG_RESET, &mut found, &mut count);
                if !failed {
                    askfast::checked(&named, &found[..count]);
                }
                failed
            }
            _ => ask(WRITE_WATCH_FLAG_RESET, &mut found, &mut count),
        };
        zone.end();
        crate::host::prepsplit::ask_end(split, (last - first) as u64, if failed { 0 } else { count as u64 });
        crate::checklean::ask_end(check, (last - first) as u64, if failed { 0 } else { count as u64 });
        #[cfg(feature = "diagnostics")]
        {
            tally(10, u64::from(failed));
            tally(11, started.elapsed().as_nanos() as u64);
        }
        if failed {
            return None;
        }
        if let Some(timed) = timed {
            crate::askfit::sample((last - first) as u64, count as u64, timed.elapsed().as_nanos() as u64);
        }
        // (Plan step 0, `DILIH_REFRESH_ACCOUNT=1`) Per region.
        crate::regionacct::asked(first * PAGE, (last - first) * PAGE, count);
        #[cfg(feature = "diagnostics")]
        {
            tally(12, count as u64);
            use crate::copystat::{C, add};
            add(C::Watches, 1);
            add(C::WatchUs, started.elapsed().as_micros() as u64);
            slow(started.elapsed().as_micros() as u64);
            tally(0, 1);
            tally(1, ((last - first) * (PAGE >> 10)) as u64);
        }
        let mut pages: Vec<(usize, u16)> = Vec::new();
        for &at in &found[..count] {
            let (page, part) = (at / PAGE, 1u16 << (at % PAGE / KERNEL_PAGE));
            match pages.last_mut() {
                Some((last, parts)) if *last == page => *parts |= part,
                _ => pages.push((page, part)),
            }
        }
        // (Plan step 3, `DILIH_COHERENT_SET`) Written where shader writes were left on the card.
        crate::coherent::found_written(&pages);
        // (`DILIH_SUBMIT_RECORD`, the submit bench) Counted; recorded with the pages' bytes.
        if let Some(asked) = bench {
            crate::subrec::answered(&pages, asked);
        }
        Some(pages)
    })
}

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range).
///
/// `DILIH_AHEAD_GAP_KB` (default 8192, 8 MiB): another fork measured 1 MiB as cheaper (fewer
/// pages walked between ranges for its extra calls). With `DILIH_ASK_COST=1` the gap the
/// calls' fitted cost gives is used instead, once enough calls are in ([`crate::askfit`]).
fn ahead_gap() -> usize {
    static GAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| {
        let kb = std::env::var("DILIH_AHEAD_GAP_KB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(8192);
        (kb.clamp(4, 1 << 20) << 10) / PAGE
    })
}
/// (`crate::askcut`) The gap, in 64 KiB pages, over which [`ask_ahead`]
/// joins ranges into one call.
pub(crate) fn join_gap() -> usize {
    crate::askfit::gap(ahead_gap())
}

/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// (`DILIH_COLD_WW`) Blocks no asking found written for many frames.
mod cold;
/// (`DILIH_JOURNAL_FLAT`) The journal's last writes in a flat table, for the looks.
mod flat;
/// What an asking made clean published under the guards' lock shared (`DILIH_FAST_PUBLISH`).
mod fast_publish;
/// (`DILIH_ASK_FAST`) The submission's asking without the reset; a helper resets behind it.
mod askfast;
/// (`DILIH_CLEAN_MIRROR`) Publishing, and the guard's first look, with no lock.
mod cleanmirror;
/// (`DILIH_GUARDS_FAST`) The guard's protections changed after the lock is let go.
mod guardsfast;

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in run 14). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        // Not view memory known by its bits: the kernel would refuse the
        // asking (and, asked together with others, theirs).
        .filter(|r| r.0 < r.1 && !published(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    if pieces.len() < 2 {
        return;
    }
    pieces.sort_unstable();
    // The submission's one asking stands ([`ask_once`]): what it does not
    // hold is left to `writes`.
    if journal().kept {
        return;
    }
    // (`DILIH_ASK_HOLD_RUNS=1`) Only the runs asked about are held, not all memory:
    // the other threads' askings of other memory (the graphics heap mirror's, textures') go on
    // beside this one, and this one does not wait for theirs to end.
    // (`DILIH_ASK_HOLD_OWN=1`, live: the same; `=verify`: everything held, and what it would
    // have held kept for the waits behind it to be told apart.)
    let own = holdown::mode();
    let hold_runs = holdruns::on() || own == holdown::ON;
    let _all = (!hold_runs).then(Asking::hold_all);
    // (`DILIH_COLD_WW`) Cold blocks are left out of the askings, and held as
    // asked: the journal answers for them.
    let cold_on = cold::frames() > 0;
    let cold_frame = crate::frame::current();
    let (pieces, left_out) = if cold_on { cold::split(&pieces, cold_frame) } else { (pieces, Vec::new()) };
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    // (`DILIH_ASK_COST=1`: the gap the calls' measured cost gives, once fitted.)
    let gap = crate::askfit::gap(ahead_gap());
    let groups = holdruns::groups(&pieces, gap, AHEAD_MAX);
    let extents = if hold_runs || own != holdown::OFF { holdruns::asked_extents(&groups, cold_on) } else { Vec::new() };
    let _would = (own == holdown::VERIFY && !hold_runs).then(|| holdown::would(extents.clone()));
    if own == holdown::ON {
        holdown::held(extents.len());
    }
    let _runs = hold_runs.then(|| Asking::hold_many(extents.clone()));
    for (i, k, first, last) in groups {
        // (`DILIH_ASK_HOLD_OWN=1`) No other thread holds pages of a run asked about.
        if own == holdown::ON && (k - i >= 2 || cold_on) {
            holdown::alone(&ASKING.0.lock().unwrap_or_else(|e| e.into_inner()), &extents, first, last);
        }
        if cold_on && k == i + 1 {
            // (`DILIH_COLD_WW`) A piece alone is asked about here: what is
            // left of a range beside its cold blocks is held with them only
            // if it was asked about.
            if let Some(pages) = kernel_written(first, last) {
                written.extend(pages);
                asked.push((first, last));
            }
        } else {
            ask_run(&pieces[i..k], &mut asked, &mut written);
        }
    }
    if cold_on {
        cold::noted(&asked, &written, cold_frame);
        asked.extend(left_out);
        // (A range is held if one of these holds all of it.)
        asked = cold::union(asked);
    }
    note_hot(&written);
    let mut j = journal_mut();
    j.ahead_asked = next_asking();
    j.ahead.set(asked);
    let now = j.ahead_asked;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in run 75 the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// Whether a thread asks, between a submission's askings, about the memory
/// they found written (`DILIH_ASK_EARLY=<ms>` between its rounds; off
/// unless given: in run cpu-2 the submissions' own askings were none the
/// cheaper for its 650 a frame, 12 to 18 ms where 9 were).
///
/// An asking's cost is the pages it finds written and resets, some 1.4
/// microseconds each, and the title writes 7,000 a frame: the first
/// submission that refreshes its 174 MB heap stood 8 to 10 ms in one call
/// (session play-1125-0203). Asked a little at a time while the title
/// records, the same pages are in the journal when the submission comes, and
/// its own asking finds those written since.
///
/// Nothing is seen later than before: a page goes into the journal as found
/// written by an asking of its own number, as from any thread that asks, and
/// the submission still asks for itself. A page the title writes again after
/// such a round faults once more.
fn early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = match std::env::var("DILIH_ASK_EARLY") {
            Ok(v) => v.trim().parse::<f64>().unwrap_or(2.0),
            Err(_) => 0.0,
        };
        std::time::Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| !d.is_zero())
    })
}

/// The pieces of memory (by [`EARLY_PIECE`] pages) that submissions' askings
/// found written lately: how many pages each, halved every round of 64.
static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// The pieces asked in a round, at most.
const EARLY_MOST: usize = 24;
/// The pages of a piece: 2 MiB.
const EARLY_PIECE: usize = (2 << 20) / PAGE;
/// Told when a submission asked.
static HOT_MOVED: Condvar = Condvar::new();

/// Since the last frame line: pieces asked early, the microseconds of it.
static EARLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`EARLY`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 2] {
    [0, 1].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// A submission's asking found `written` (pages).
fn note_hot(written: &[(usize, u16)]) {
    let Some(every) = early() else {
        return;
    };
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    for (page, _) in written {
        let n = hot.entry(page / EARLY_PIECE).or_default();
        *n = (*n + 1).min(1 << 10);
    }
    HOT_MOVED.notify_one();
    drop(hot);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("dilih-ask-early".into()).spawn(move || ask_early(every));
    });
}

fn ask_early(every: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    // So many rounds without a submission's asking: wait for one.
    const IDLE: u32 = 100;
    let mut round = 0u32;
    let mut idle = 0;
    let mut last = 0u64;
    loop {
        std::thread::sleep(every);
        let pieces: Vec<usize> = {
            let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
            let now = ASKED.load(Relaxed);
            idle = if now == last { idle + 1 } else { 0 };
            while idle > IDLE {
                hot = HOT_MOVED.wait(hot).unwrap_or_else(|e| e.into_inner());
                idle = 0;
            }
            round += 1;
            if round.is_multiple_of(64) {
                hot.retain(|_, n| {
                    *n /= 2;
                    *n > 0
                });
            }
            // The most written: a piece with a few pages is as dear to ask as
            // one with many.
            let mut most: Vec<(u32, usize)> = hot.iter().filter(|h| *h.1 >= 16).map(|(&p, &n)| (n, p)).collect();
            most.sort_unstable_by(|a, b| b.cmp(a));
            most.into_iter().take(EARLY_MOST).map(|(_, p)| p).collect()
        };
        let began = std::time::Instant::now();
        let mut asked = 0;
        for piece in pieces {
            // (A submission's asking stands: what it holds is answered from
            // the journal, and costs nothing here.)
            if published(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE) {
                continue;
            }
            asked += 1;
            let _ = writes(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE, false);
        }
        EARLY[0].fetch_add(asked, Relaxed);
        EARLY[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        last = ASKED.load(Relaxed);
    }
}

/// The submission's refreshes are done: `writes` asks the kernel again.
/// (Coder W) Whether the submission's one asking stands ([`ask_once`]).
pub(crate) fn once_kept() -> bool {
    journal().kept
}

pub(crate) fn ask_ahead_done() {
    let mut j = journal_mut();
    if !j.kept {
        j.ahead.clear();
    }
}

/// Whether a submission asks the kernel once, before its first refresh,
/// about every range its lists refresh (`DILIH_ASK_ONCE=1`; off by
/// default).
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. With the switch the journal answers all of them from one
/// asking made when the submission starts.
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default since run 81 (with card buffers: 375-450 ms a frame
    // against 573-647, the picture unchanged over four minutes);
    // `DILIH_ASK_ONCE=0` asks per range, as before.
    *ON.get_or_init(|| std::env::var_os("DILIH_ASK_ONCE").is_none_or(|v| v != "0"))
}

/// With [`once`]: asks about `ranges` (everything a submission's lists
/// refresh) as [`ask_ahead`] does, and lets that asking stand until
/// [`ask_once_end`].
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    if !once() {
        return;
    }
    // (Plan step 1, `DILIH_ASK_CUT`) What the rules answer without the kernel is left out.
    let cut = crate::askcut::apply(ranges);
    let ranges = cut.as_deref().unwrap_or(ranges);
    // (Coder W, `DILIH_ASK_ONCE_GUARDS=verify`) A new submission's early blocks.
    if ask_once_guards() != 0 {
        early_reset();
    }
    ask_once_end();
    // (Fault tracking, being ported in another tree, answers for memory with no kernel
    // asking: once it lands, this is to be skipped while it is on, unless
    // `DILIH_ASK_QUIET_FAULT=1`, as in the source.)
    // (`DILIH_ASK_FAST`) Found without the reset; reset behind on a helper once noted.
    let fast = askfast::Scope::begin();
    if quiet_frames() > 0 {
        ask_once_quiet(ranges);
    } else {
        ask_ahead(ranges);
        ask_rest(ranges);
    }
    reset_behind(fast.found());
}

/// (`DILIH_ASK_FAST`) The ranges (64 KiB pages) where the submission's asking found pages without
/// resetting them, its answer in the journal and its holds let go: handed to the helper that
/// resets them, or reset here if it cannot take them.
fn reset_behind(found: Vec<(usize, usize)>) {
    if found.is_empty() {
        return;
    }
    let n = found.len();
    match askfast::queue(found, reset_now) {
        Ok(()) => askfast::handed(n, false),
        Err(found) => {
            askfast::handed(n, true);
            reset_now(found);
        }
    }
}

/// (`DILIH_ASK_FAST`) Asks the kernel about `ranges` WITH the reset and notes every page it finds
/// under a number of its own, each call's range held until its answer is in the journal: what any
/// resetting asking does (the argument in [`askfast`]).
fn reset_now(ranges: Vec<(usize, usize)>) {
    for (first, last, parts) in askfast::group(ranges) {
        let held = Asking::hold(first, last);
        let written = match kernel_written(first, last) {
            Some(pages) => pages,
            // Memory that changed hands since (or a joined call refused): each range alone. One
            // refused now is not write-watched any more: nothing of it to reset.
            None if parts.len() > 1 => {
                let mut written: Vec<(usize, u16)> = parts.iter().filter_map(|&(a, b)| kernel_written(a, b)).flatten().collect();
                written.sort_unstable_by_key(|&(page, _)| page);
                written.dedup_by(|b, a| {
                    let same = a.0 == b.0;
                    if same {
                        a.1 |= b.1;
                    }
                    same
                });
                written
            }
            None => Vec::new(),
        };
        if !written.is_empty() {
            note_hot(&written);
            let mut j = journal_mut();
            let now = next_asking();
            for (page, parts) in written {
                j.note(page, parts, now);
            }
        }
        drop(held);
    }
}

/// `DILIH_ASK_QUIET=<frames>` (0 or unset: off): memory nothing was found written in for that
/// many frames is asked about once a frame, not once a submission.
///
/// The kernel walks every page of a range it is asked about, and each of a frame's
/// submissions asked about the ranges its lists refresh, mostly the same ones. Title memory
/// is taken in blocks of 1 MiB here, and a block is asked about whole. One in which a written
/// page was found within the last `frames` frames is asked about at every submission that
/// refreshes part of it, as before; any other at the first such submission of a frame, and
/// the journal answers for it until the next frame.
///
/// What changes: a write into a quiet block that arrives after the first asking of the frame
/// is seen by the next frame, so a list later in the same frame draws from the bytes of
/// before, once. From then on the block is asked about at every submission.
fn quiet_frames() -> u64 {
    // (`DILIH_AB` naming it: 30 frames and off, in turn.)
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_ASK_QUIET") {
        return if on { 30 } else { 0 };
    }
    static FRAMES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FRAMES.get_or_init(|| std::env::var("DILIH_ASK_QUIET").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// Blocks that may lie between two blocks of one asking (`DILIH_ASK_QUIET_GAP_MB`, 32: a
/// clean page walked is a few nanoseconds, a call that resets pages some 50 microseconds).
fn quiet_gap() -> usize {
    static GAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| std::env::var("DILIH_ASK_QUIET_GAP_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(32))
}

/// Journal pages to a block of [`quiet_frames`].
const QUIET_BLOCK: usize = (1 << 20) / PAGE;

/// Of a block: the frame it was last asked about whole (`u64::MAX`: never), the last frame
/// a written page was found in it (`u64::MAX`: never), and whether asking about it whole
/// fails (it is not all inside one write-watched reservation).
#[derive(Clone, Copy)]
struct Quiet {
    asked: u64,
    written: u64,
    partial: bool,
}

const NEVER: Quiet = Quiet { asked: u64::MAX, written: u64::MAX, partial: false };

struct QuietBlocks {
    blocks: std::collections::HashMap<usize, Quiet, std::hash::BuildHasherDefault<PageHash>>,
    frame: u64,
}

static QUIET: Mutex<Option<QuietBlocks>> = Mutex::new(None);

/// Since the last frame line: blocks asked about because they were written lately, quiet
/// blocks asked about as the first of a frame, ranges answered by the journal alone (an
/// asking left out), ranges asked about on their own, kernel askings made.
static QUIET_TOLD: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// [`ask_once`] with [`quiet_frames`]: the same journal state at the end (the asking
/// stands until [`ask_once_end`]), but quiet blocks asked once a frame.
fn ask_once_quiet(ranges: &[(usize, usize)]) {
    use std::sync::atomic::Ordering::Relaxed;
    // (The frame count that exists in every build; `queue::presented` is diagnostics only.)
    let frame = crate::frame::current();
    let keep = quiet_frames();
    // Not view memory known by its bits: the kernel would refuse it.
    let ranges: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1 && !published(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    let _all = Asking::hold_all();
    let mut held = QUIET.lock().unwrap_or_else(|e| e.into_inner());
    let state = held.get_or_insert_with(|| QuietBlocks { blocks: Default::default(), frame });
    state.frame = frame;
    let lately = |q: &Quiet| q.written != u64::MAX && frame.wrapping_sub(q.written) <= keep;
    // The blocks to ask about now.
    let mut wanted: Vec<usize> = Vec::new();
    for &(first, last) in &ranges {
        for block in first / QUIET_BLOCK..=(last - 1) / QUIET_BLOCK {
            let q = *state.blocks.entry(block).or_insert(NEVER);
            if !q.partial && (q.asked != frame || lately(&q)) {
                wanted.push(block);
            }
        }
    }
    wanted.sort_unstable();
    wanted.dedup();
    let mut written: Vec<(usize, u16)> = Vec::new();
    // Asks about blocks `[first, last)` whole and notes it in them; false if the kernel does
    // not answer for all of it.
    let ask_blocks = |state: &mut QuietBlocks, written: &mut Vec<(usize, u16)>, first: usize, last: usize| -> bool {
        QUIET_TOLD[4].fetch_add(1, Relaxed);
        let Some(pages) = kernel_written(first * QUIET_BLOCK, last * QUIET_BLOCK) else {
            return false;
        };
        for block in first..last {
            let q = state.blocks.entry(block).or_insert(NEVER);
            QUIET_TOLD[if q.asked == frame || lately(&*q) { 0 } else { 1 }].fetch_add(1, Relaxed);
            q.asked = frame;
        }
        for &(page, _) in &pages {
            if let Some(q) = state.blocks.get_mut(&(page / QUIET_BLOCK)) {
                q.written = frame;
            }
        }
        written.extend(pages);
        true
    };
    let mut i = 0;
    while i < wanted.len() {
        let mut k = i + 1;
        // Blocks a few MiB apart are one asking: the kernel walks the pages between them in
        // less time than another call takes (and they count as asked about). At most 1 GiB
        // an asking (its answer needs 8 bytes per 4 KiB page).
        while k < wanted.len() && wanted[k] <= wanted[k - 1] + 1 + quiet_gap() && wanted[k] - wanted[i] < AHEAD_MAX / QUIET_BLOCK {
            k += 1;
        }
        let run = &wanted[i..k];
        let whole = ask_blocks(state, &mut written, run[0], run[run.len() - 1] + 1);
        if !whole && run.len() > 1 {
            // One of them is not all write-watched memory: each on its own.
            for &block in run {
                if !ask_blocks(state, &mut written, block, block + 1)
                    && let Some(q) = state.blocks.get_mut(&block)
                {
                    q.partial = true;
                }
            }
        } else if !whole && let Some(q) = state.blocks.get_mut(&run[0]) {
            q.partial = true;
        }
        i = k;
    }
    // What the journal now answers for: a range whose blocks were all asked about this
    // frame. Any other is asked about on its own, as without the switch.
    let mut ahead: Vec<(usize, usize)> = Vec::new();
    for &(first, last) in &ranges {
        let covered = (first / QUIET_BLOCK..=(last - 1) / QUIET_BLOCK)
            .all(|block| state.blocks.get(&block).is_some_and(|q| !q.partial && q.asked == frame));
        if covered {
            QUIET_TOLD[2].fetch_add(1, Relaxed);
            ahead.push((first, last));
        } else if !ahead.iter().any(|&(a, b)| a <= first && last <= b) {
            QUIET_TOLD[4].fetch_add(1, Relaxed);
            if let Some(pages) = kernel_written(first, last) {
                QUIET_TOLD[3].fetch_add(1, Relaxed);
                written.extend(pages);
                ahead.push((first, last));
            }
        }
    }
    drop(held);
    note_hot(&written);
    let mut j = journal_mut();
    // One number for everything noted here, which this submission's asking stands under.
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    j.ahead.set(ahead);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn ported_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if cold::frames() > 0 {
        cold::line(frames);
    }
    if quiet_frames() > 0 {
        let t: Vec<f64> = QUIET_TOLD.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
        let known = QUIET.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |q| q.blocks.len());
        tracing::info!(
            "title memory asked about per frame (DILIH_ASK_QUIET={}): {:.0} blocks of 1 MiB written lately, {:.0} quiet ones as the \
             first of a frame, {:.0} ranges answered from the journal alone (askings left out), {:.0} ranges on their own; {:.0} \
             kernel askings in all; {known} blocks known",
            quiet_frames(),
            t[0],
            t[1],
            t[2],
            t[3],
            t[4],
        );
    }
    if view_known() {
        let v: Vec<f64> = VIEW_KNOWN.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
        tracing::info!(
            "view memory known as such per frame (DILIH_VIEW_KNOWN): {:.0} kernel askings left out, {:.0} questions to Windows left out",
            v[0],
            v[1],
        );
    }
    if runs_joined() {
        let r: Vec<f64> = PROTECT_RUNS.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
        tracing::info!(
            "protection changed by runs per frame (DILIH_PROTECT_RUNS): other views {:.0} calls for {:.0} blocks made read-only, \
             {:.1} runs refused (then block by block); opened {:.0} calls for {:.0} blocks, {:.1} runs refused",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
            r[5],
        );
    }
    let spans = ARM_SPANS[0].load(Relaxed);
    if spans != 0 || arm_span() != 0 {
        tracing::info!(
            "guards made read-only several runs at a call (DILIH_ARM_SPAN), since the start: {spans} calls for {} runs, {} refused \
             (then run by run)",
            ARM_SPANS[1].load(Relaxed),
            ARM_SPANS[2].load(Relaxed),
        );
    }
}

/// [`ask_once`] after its [`ask_ahead`]: what that left to `writes`, and the asking stands. A
/// submission's one asking is begun as soon as the submission has the lock, on a thread kept
/// for it ([`ask_first`]), beside the steps done on the card and the wait for flights; the
/// submission waits for it before its sweep (which may write title memory and end the asking),
/// and asks for more where it asked before if it has to ([`ask_more`]).
///
/// Why: the asking is the kernel resetting the pages found written, 4 to 5 ms a frame on the
/// thread a frame waits for, and it reads nothing the steps before it make. Memory the title's
/// other threads write meanwhile is seen by the next submission's asking, as what they write
/// while the refreshes run is today. After a wait for flights (what they landed is title memory
/// written) the asking is made again, whole, where it was made before.
///
/// Live (`crate::live`): a submission reads it once, as it begins, and goes
/// one way to its end (the asking begun or not is held in the submission);
/// the next may go the other. Either way each submission asks once for what
/// it reads, so neither leaves a write unseen.
pub(crate) fn first() -> bool {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_ASK_FIRST", crate::live::one);
    once() && ON.on()
}

/// A submission's one asking, begun by [`ask_first`]: whether it is made.
pub(crate) struct AskedFirst(std::sync::Arc<(Mutex<bool>, Condvar)>);

impl AskedFirst {
    /// Until that asking is made (or has given up: [`ask_more`] finds out).
    pub(crate) fn wait(&self) {
        let done = &*self.0;
        let mut made = done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*made {
            made = done.1.wait(made).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// [`ask_once`] of `ranges`, begun on the thread kept for it ([`first`]); here and now if there
/// is no such thread.
pub(crate) fn ask_first(ranges: Vec<(usize, usize)>) -> AskedFirst {
    type Job = Box<dyn FnOnce() + Send>;
    static THREAD: std::sync::OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = std::sync::OnceLock::new();
    let done = std::sync::Arc::new((Mutex::new(false), Condvar::new()));
    let told = done.clone();
    let job: Job = Box::new(move || {
        // (However it ends, the submission that waits goes on: where no asking stands it
        // makes its own.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask_once(&ranges)));
        *told.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        told.1.notify_all();
    });
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("dilih-ask".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("dilih-ask");
                // (The submitting thread waits for it: above normal, as that thread is.)
                use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
                // SAFETY: this thread's own priority.
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
                jobs.into_iter().for_each(|job| job())
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
    AskedFirst(done)
}

/// After [`ask_first`] was waited for: asks about what of `ranges` the asking that stands does
/// not hold, and it stands on; all of them, as [`ask_once`] does, if none stands (it found
/// nothing to hold, gave up, or was ended since). Whether anything was asked.
pub(crate) fn ask_more(ranges: &[(usize, usize)]) -> bool {
    if !once() {
        return false;
    }
    // (Plan step 1, `DILIH_ASK_CUT`) As in `ask_once`.
    let cut = crate::askcut::apply(ranges);
    let ranges = cut.as_deref().unwrap_or(ranges);
    let not_held: Option<Vec<(usize, usize)>> = {
        let j = journal();
        j.kept.then(|| {
            ranges
                .iter()
                .copied()
                .filter(|&(start, end)| start < end && !j.ahead.holds(start / PAGE, end.div_ceil(PAGE)))
                .collect()
        })
    };
    let Some(not_held) = not_held else {
        ask_once(ranges);
        return true;
    };
    // (Outside the journal's lock: `published` has locks of its own.)
    if not_held.iter().all(|&(start, end)| published(start, end)) {
        return false;
    }
    ask_rest(ranges);
    true
}

/// (`DILIH_ASK_FIRST`) Submissions whose asking was begun first, those asked again whole,
/// and those that asked for more, since the last frame-rate line.
pub(crate) static ASKED_FIRST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn ask_rest(ranges: &[(usize, usize)]) {
    // (`DILIH_ASK_HOLD_OWN=1`) Not everything: the ranges it asks about, listed below.
    let own = holdown::mode();
    let _all = (own != holdown::ON).then(Asking::hold_all);
    let ahead = {
        let mut j = journal_mut();
        j.ahead.take()
    };
    // (`DILIH_AHEAD_SEARCH=1`: searched by halving.)
    let mut ahead = aheadsnap::Held::new(ahead, ahead_search());
    // (`DILIH_ASK_HOLD_OWN`) The ranges it may ask about, listed once (those not known by
    // their bits now), and of them the ones the first part does not hold: held together until
    // what is found is noted (`1`), or kept for the waits behind this asking (`verify`).
    let listed: Vec<(usize, usize)> = if own == holdown::OFF {
        Vec::new()
    } else {
        ranges.iter().filter(|r| r.0 < r.1 && !published(r.0, r.1)).map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE))).collect()
    };
    let need: Vec<(usize, usize)> = listed.iter().copied().filter(|&(first, last)| !ahead.holds(first, last)).collect();
    let _would = (own == holdown::VERIFY).then(|| holdown::would(need.clone()));
    let _held = (own == holdown::ON).then(|| {
        holdown::held(need.len());
        Asking::hold_many(need.clone())
    });
    // `ask_ahead` leaves a range that lies alone to `writes`, which asks
    // once per flush: with one asking for the submission that was every
    // such range asked again at each of its 70 flushes (run 76: 2,300
    // askings a frame with the switch on, as without it). They are asked
    // here, once; what is not write-watched stays with `writes`.
    let mut written = Vec::new();
    // (Coder W, `DILIH_ASK_ONCE_GUARDS`) View memory the kernel will not answer for.
    let mut guarded: Vec<(usize, usize)> = Vec::new();
    let mut ask = |first: usize, last: usize| {
        if !ahead.holds(first, last) {
            // (`DILIH_ASK_HOLD_OWN=1`) A range asked about is one of those held (it was not
            // held by the first part when they were listed, and what is held only grows), and
            // no other thread holds pages of it.
            if own == holdown::ON {
                holdown::alone(&ASKING.0.lock().unwrap_or_else(|e| e.into_inner()), &need, first, last);
            }
            match kernel_written(first, last) {
                Some(pages) => {
                    written.extend(pages);
                    ahead.push((first, last));
                }
                None => guarded.push((first, last)),
            }
        }
    };
    if own == holdown::ON {
        // Only what was listed, so only what is held.
        for &(first, last) in &listed {
            ask(first, last);
        }
    } else {
        for &(start, end) in ranges {
            if start >= end || published(start, end) {
                continue;
            }
            ask(start / PAGE, end.div_ceil(PAGE));
        }
    }
    let mut ahead = ahead.into_vec();
    // (Coder W) The guards of those, once for the submission (merged), as every refresh's
    // `writes` would ask them: blocks written since their last arming are noted and armed again.
    let mut armed: Vec<usize> = Vec::new();
    let mode = ask_once_guards();
    if mode != 0 && !guarded.is_empty() {
        guarded.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (a, b) in guarded {
            match merged.last_mut() {
                Some(m) if a <= m.1 => m.1 = m.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        let mut found = 0u64;
        for (first, last) in merged {
            if let Some(blocks) = guard(first * PAGE, last * PAGE) {
                found += blocks.len() as u64;
                written.extend(blocks.iter().map(|&b| (b, WHOLE)));
                armed.extend(blocks);
                if mode == 1 {
                    ahead.push((first, last));
                }
            }
        }
        early_found(&armed, found, false);
    }
    note_hot(&written);
    let mut j = journal_mut();
    // A number of its own, and the one this asking stands under: between
    // the two parts another thread may have asked about a range of the
    // second, copied it, and the title written it since. Under the first
    // part's number that write was older than the copy, and never copied.
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    j.ahead.set(ahead);
    drop(j);
    // Noted: what the guards made clean of it is known by its bits from now on (as `writes`).
    if !armed.is_empty() && light() {
        publish(&armed);
    }
}

/// (Coder W, `DILIH_ASK_ONCE_GUARDS`) Right after the submission's one asking ([`ask_once`]):
/// the guards of `ranges` (the guarded copies' spans the submission refreshes, which that asking
/// leaves out: the kernel refuses view memory we made read-only), asked once, merged: blocks
/// written since their arming noted and armed again; with `1` the asking stands for them too.
pub(crate) fn ask_once_guarded(ranges: &[(usize, usize)]) {
    let mode = ask_once_guards();
    if mode == 0 || ranges.is_empty() || !light() {
        return;
    }
    let _all = Asking::hold_all();
    let mut pages: Vec<(usize, usize)> = ranges.iter().filter(|r| r.0 < r.1).map(|&(a, b)| (a / PAGE, b.div_ceil(PAGE))).collect();
    pages.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in pages {
        match merged.last_mut() {
            Some(m) if a <= m.1 => m.1 = m.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let (mut armed, mut covered) = (Vec::new(), Vec::new());
    for (first, last) in merged {
        if let Some(blocks) = guard(first * PAGE, last * PAGE) {
            armed.extend(blocks);
            covered.push((first, last));
        }
    }
    early_found(&armed, armed.len() as u64, false);
    {
        let mut j = journal_mut();
        let now = next_asking();
        // (As `wrote`: under the submission's asking its answers stand under this number.)
        if j.kept {
            j.ahead_asked = now;
        }
        for &b in &armed {
            j.note(b, WHOLE, now);
        }
        if mode == 1 && j.kept {
            let mut ahead = j.ahead.take();
            ahead.extend(covered);
            j.ahead.set(ahead);
        }
    }
    if !armed.is_empty() {
        publish(&armed);
    }
}

/// (Coder W) `DILIH_ASK_ONCE_GUARDS`: 0 off, 1 on, 2 verify.
///
/// The submission's one asking ([`ask_once`]) asks the kernel only: view memory guarded by us is
/// refused there and left to `writes`, which walks and arms the guards of each refresh's range
/// again (run-250: ~200 such asks a frame, ~85 us each). With the switch the guards of all those
/// ranges are asked once, merged, at the submission's asking (the same `guard`: blocks written
/// since their arming are noted and armed again), and with `1` the asking stands for them too, so
/// later refreshes answer from the journal. What a title thread writes there after it is seen by
/// the next submission's asking, as `ASK_ONCE` already has it for write-watched memory.
/// `verify`: the early pass runs, the asking does not stand for those ranges (each refresh asks
/// as today), and the blocks a refresh's guards then find written that the early pass did not are
/// counted, with how many of them were found late in the submission before as well.
pub(crate) fn ask_once_guards() -> u8 {
    // (`DILIH_AB` naming it: on and off, in turn.)
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_ASK_ONCE_GUARDS") {
        return u8::from(on);
    }
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DILIH_ASK_ONCE_GUARDS").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("verify") => 2,
        _ => 0,
    })
}

/// (`DILIH_ASK_ONCE_GUARDS`) The early pass's blocks of this submission, the blocks found late
/// in the one before, and counters since the last line: early passes, blocks found early, blocks
/// found late (by a refresh), of them also late the submission before.
static EARLY_SETS: Mutex<Option<(std::collections::HashSet<usize>, std::collections::HashSet<usize>, std::collections::HashSet<usize>)>> = Mutex::new(None);
static EARLY_N: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn early_reset() {
    let mut e = EARLY_SETS.lock().unwrap_or_else(|e| e.into_inner());
    let (now, late, before) = e.get_or_insert_with(Default::default);
    *before = std::mem::take(late);
    now.clear();
}

fn early_found(blocks: &[usize], found: u64, reset: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    EARLY_N[0].fetch_add(1, Relaxed);
    EARLY_N[1].fetch_add(found, Relaxed);
    let mut e = EARLY_SETS.lock().unwrap_or_else(|e| e.into_inner());
    let (now, late, before) = e.get_or_insert_with(Default::default);
    if reset {
        *before = std::mem::take(late);
        now.clear();
    }
    now.extend(blocks.iter().copied());
}

/// (`=verify`) A refresh's guards found `blocks` written.
fn late_found(blocks: &[usize]) {
    use std::sync::atomic::Ordering::Relaxed;
    if ask_once_guards() != 2 || blocks.is_empty() {
        return;
    }
    let mut e = EARLY_SETS.lock().unwrap_or_else(|e| e.into_inner());
    let Some((now, late, before)) = e.as_mut() else {
        return;
    };
    for &b in blocks {
        if !now.contains(&b) && late.insert(b) {
            EARLY_N[2].fetch_add(1, Relaxed);
            if before.contains(&b) {
                EARLY_N[3].fetch_add(1, Relaxed);
            }
        }
    }
    drop(e);
    static DUE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ms = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let due = DUE.load(Relaxed);
    if ms >= due && DUE.compare_exchange(due, ms + 5000, Relaxed, Relaxed).is_ok() {
        let frame = crate::frame::current();
        let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed)).max(1) as f64;
        let v: [u64; 4] = std::array::from_fn(|i| EARLY_N[i].swap(0, Relaxed));
        tracing::info!(
            "guards asked once a submission (DILIH_ASK_ONCE_GUARDS=verify) per frame: {:.1} early passes found {:.0} blocks written; \
             refreshes' guards then found {:.1} blocks written that the early pass had not (title writes during preparation; under =1 \
             seen a submission later), {:.1} of them found late the submission before too (written on all the time)",
            v[0] as f64 / frames,
            v[1] as f64 / frames,
            v[2] as f64 / frames,
            v[3] as f64 / frames
        );
    }
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    let mut j = journal_mut();
    if j.kept {
        j.kept = false;
        j.ahead.clear();
    }
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    askahead::ours(at, len);
    crate::pagekinds::ours(crate::pagekinds::Ours::ListCopy, at, len);
    crate::lockmeter::note(crate::lockmeter::Source::ListCopy, at, len);
    let mut j = journal_mut();
    if !j.kept || len == 0 {
        return;
    }
    let now = next_asking();
    // What is copied from now on counts as copied after these writes (fork
    // PR 410): answers older than the writes in them made every refresh
    // until the next asking copy the pages again.
    j.ahead_asked = now;
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.note(other / PAGE, WHOLE, now);
        }
    }
}

/// The blocks of `[at, at + len)` whose pages the title shows at other
/// addresses too, and there.
fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() || len == 0 {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere(at / BLOCK * BLOCK, at.saturating_add(len))
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`]. Adds what was
/// asked to `asked` and the pages found written to `written`.
fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, asked, written);
    ask_run(b, asked, written);
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked.
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    j.ahead
        .holds(first, last)
        .then(|| (j.ahead_asked, j.written.range(first..last).map(|(&p, &w)| (p, w)).collect()))
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is not write-watched (nor,
/// with `guarded`, view memory, which is then guarded).
pub(crate) fn writes(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    writes_with(start, end, guarded, |j, first, last| j.written_in(first, last))
}

/// [`writes`] for whoever only needs to know whether a page of `[start, end)` was found written
/// after asking `since`: `Some(true)` if none was, with no list of them made (Darner's
/// `writes_since`). Asks, notes and guards exactly as [`writes`] does.
pub(crate) fn unwritten_since(start: usize, end: usize, guarded: bool, since: u64) -> Option<bool> {
    writes_with(start, end, guarded, |j, first, last| j.written.range(first..last).all(|(_, &w)| w <= since)).map(|(_, none)| none)
}

/// [`writes`], its answer of the journal's pages `answer` makes (journal, first page, past the last).
fn writes_with<T>(start: usize, end: usize, guarded: bool, answer: impl Fn(&Journal, usize, usize) -> T) -> Option<(u64, T)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let of = |j: &Journal| answer(j, first, last);
    // (coder K, `DILIH_GPU_ONLY=1`) Pages the title keeps GPU-only (F24): nothing but our own known writes
    // changes them, and those are in the journal (`crate::pagekinds::known`). No kernel, no guard.
    // With `DILIH_KNOWN_WRITES=1` a buffer copy's refresh reaches here only for the pages
    // its filter did not spare (`Shadow::update_free`: KNOWN_WRITES first, then this rule, then tracking).
    if crate::pagekinds::gpu_only_mode() == 1 {
        if crate::pagekinds::exempt_asked(start, end, guarded) {
            let j = journal();
            return Some((next_asking(), of(&j)));
        }
        crate::pagekinds::returned(first, last);
    }
    let _kinds = crate::pagekinds::Timed::new(crate::pagekinds::Work::WriteWatchAsk, start, end.saturating_sub(start));
    // Asked ahead with the submission's other ranges: the journal has it.
    let ahead = |j: &Journal| j.ahead.holds(first, last).then(|| (j.ahead_asked, of(j)));
    if let Some(known) = ahead(&journal()) {
        return Some(known);
    }
    // Read-only since an asking noted it: the bits first, then the journal.
    if guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    // View memory queried without guards (e.g. texture pass) would always be
    // refused by GetWriteWatch; skip the failing kernel call immediately.
    if !guarded && PROTECTED.any(first, last) {
        return None;
    }
    // Asked, and the answer noted, with the range held: nothing else asks
    // about any of it in between.
    let _range = Asking::hold(first, last);
    if let Some(known) = ahead(&journal()) {
        return Some(known);
    }
    let mut guards_asked = false;
    // (View memory read-only by our hand: the kernel would refuse.)
    let refused = guarded && light() && PROTECTED.any(first, last);
    let refused = refused || guarded && known_view(first) && {
        VIEW_KNOWN[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    };
    // (Coder W, `DILIH_REFRESH_SPLIT=1`) The ask split: the kernel's, the guards', the note.
    let kernel_at = std::time::Instant::now();
    let asked_kernel = if refused { None } else { kernel_written(first, last) };
    if !refused {
        crate::copystep::rsplit(crate::copystep::R_ASK_KERNEL, kernel_at, last - first);
    }
    let pages = match asked_kernel {
        Some(pages) => pages,
        None => {
            guards_asked = true;
            if !guarded {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            let guard_at = std::time::Instant::now();
            let found = guard(first * PAGE, last * PAGE);
            if let Some(blocks) = &found {
                late_found(blocks);
            }
            let written = found.map(|pages| pages.into_iter().map(|p| (p, WHOLE)).collect::<Vec<_>>());
            crate::copystep::rsplit(crate::copystep::R_ASK_GUARD, guard_at, written.as_ref().map_or(0, Vec::len));
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        // Nothing to note: the others may go on reading.
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    crate::pagekinds::found_written(pages.iter().map(|p| p.0));
    let noted_at = std::time::Instant::now();
    let found = pages.len();
    let answer = {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.note(page, parts, now);
        }
        (now, of(&j))
    };
    crate::copystep::rsplit(crate::copystep::R_ASK_NOTE, noted_at, found);
    // Noted: what the guards made clean of it is known by its bits from
    // now on. (The range is still held: no other asking of any of it came
    // between.)
    if guards_asked && light() {
        publish(&pages.iter().map(|p| p.0).collect::<Vec<_>>());
    }
    Some(answer)
}

/// (coder K, `DILIH_GPU_ONLY=1`) A known write of ours (or a mapping change, a new texture level) on
/// these 64 KiB pages: noted in the journal as an asking that found them written whole, so every copy that
/// took them before takes them again. As [`wrote`]: under a submission's one asking the answers stand
/// under this number.
pub(crate) fn note_known(pages: &[usize]) {
    if pages.is_empty() {
        return;
    }
    let mut j = journal_mut();
    let now = next_asking();
    if j.kept {
        j.ahead_asked = now;
    }
    for &page in pages {
        j.note(page, WHOLE, now);
    }
    drop(j);
    // (Merge, G+J) With `DILIH_KNOWN_WRITES` on too, the known-writes
    // ledger is told of the same blocks (after the asking above, so the mark is
    // >= every take before it): a page the journal now calls written is never
    // spared by that filter, and its verify does not count this note as a
    // "write the filter missed" (demotion). Nothing when `DILIH_KNOWN_WRITES`
    // is off (`knownwrites::note` returns at once).
    for &page in pages {
        crate::knownwrites::note(crate::knownwrites::SRC_OUR_COPY, page * PAGE, PAGE);
    }
}

/// What the write watch says of a page a copy took
/// (`DILIH_KNOWN_WRITES_WATCH_WINS`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Reported {
    /// The standing asking holds the page and nothing was found since the take.
    Clean,
    /// Noted written since the take.
    Written,
    /// No standing asking holds it: nobody asked, so nothing is known.
    NotAsked,
}

/// [`Reported`] for each of `pages` (page, the asking it was taken at).
pub(crate) fn reported(pages: &[(usize, u64)]) -> Vec<Reported> {
    let j = journal();
    pages
        .iter()
        .map(|&(page, taken)| {
            if j.written.get(&page).is_some_and(|&w| w > taken) {
                Reported::Written
            } else if j.ahead.holds(page, page + 1) {
                Reported::Clean
            } else {
                Reported::NotAsked
            }
        })
        .collect()
}

/// (coder K) The newest journal note on the 64 KiB pages `[first, last)` (0: none).
pub(crate) fn last_noted(first: usize, last: usize) -> u64 {
    journal().written.range(first..last).map(|(_, &w)| w).max().unwrap_or(0)
}

/// Whether nothing of `[start, end)` was written that a copy with the notes
/// `copied` (the asking after which each page from page `base` on was taken)
/// and `ranged` (the asking after which a range that holds this one was
/// taken whole, or 0) does not hold, as [`writes`] would answer with nothing
/// asked: the submission's asking covers the range, or its blocks are known
/// by their bits. `false` if something would have to be asked.
pub(crate) fn nothing_new(start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // The bits first, then the journal, as in `writes`.
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let j = journal();
    if !known && !j.ahead.holds(first, last) {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied.get(from..last - base)) else {
        return false;
    };
    (ranged != 0 || taken.iter().all(|&at| at != 0)) && j.none_newer(first, last, taken, ranged)
}

/// Why [`nothing_new`] did not say "nothing" ([`new_why`]): shaders may be writing a range of
/// the copy (said by the copy, not here); no asking and no bits cover the range; the copy has
/// no note that it holds every page of it; a page was noted written after the copy took it.
pub(crate) const NEW_PENDING: usize = 0;
pub(crate) const NEW_NOT_ASKED: usize = 1;
pub(crate) const NEW_NO_NOTE: usize = 2;
pub(crate) const NEW_WRITTEN: usize = 3;

/// (`DILIH_CLEAN_STAMP=verify`) For a range [`nothing_new`] did not call clean: what it lacked,
/// by the same looks in the same order. (Looked again, so a moment later: an asking may have
/// ended or a write been noted in between.)
pub(crate) fn new_why(start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> usize {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let known = published(start, end);
    let j = journal();
    if !known && !j.ahead.holds(first, last) {
        return NEW_NOT_ASKED;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied.get(from..last - base)) else {
        return NEW_NO_NOTE;
    };
    if j.written.range(first..last).any(|(&page, &write)| write > taken[page - first].max(ranged) && taken[page - first].max(ranged) != 0) {
        return NEW_WRITTEN;
    }
    NEW_NO_NOTE
}

impl Tracked {
    /// Takes changed pages of `[from, to)`, cut to the tracked range. A
    /// partial page stays changed so a later take can read its other bytes.
    pub(crate) fn take(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Vec::new();
        }
        let Some((_, pages)) = writes(from, to, true) else {
            return Vec::new();
        };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut new: Vec<(usize, u64)> = Vec::new();
        for (page, write) in pages {
            let last = seen.get(&page).copied();
            if last.is_some_and(|last| last >= write) || (page * PAGE).max(from) >= ((page + 1) * PAGE).min(to) {
                continue;
            }
            // Keep partial pages dirty: the caller has not taken the rest.
            if (page * PAGE).max(self.start) >= from
                && ((page + 1) * PAGE).min(self.end) <= to
            {
                seen.insert(page, write);
            }
            new.push((page, last.unwrap_or(0)));
        }
        // Of a page taken before, the parts written since, where they are
        // known (`DILIH_TAKE_PARTS=0`: the page).
        let parts = if crate::toggled!("DILIH_TAKE_PARTS") { parts_written(&new) } else { vec![WHOLE; new.len()] };
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (&(page, last), &parts) in new.iter().zip(&parts) {
            let mut parts = if last == 0 { WHOLE } else { parts };
            while parts != 0 {
                let first = parts.trailing_zeros() as usize;
                let past = first + (!(parts >> first)).trailing_zeros() as usize;
                parts &= if past >= PARTS { 0 } else { u16::MAX << past };
                let (start, end) = ((page * PAGE + first * KERNEL_PAGE).max(from), (page * PAGE + past.min(PARTS) * KERNEL_PAGE).min(to));
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some((_, last)) if *last == start => *last = end,
                    _ => ranges.push((start, end)),
                }
            }
        }
        ranges
    }
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Whether a protection found under a block (`old` of a `VirtualProtect`) is one the watch left or may
/// take: read-write or read-only. With `DILIH_ALIAS_POOL_RESERVE=count` also with the alias pool's counting
/// guard on top (`crate::aliaspool`): the watch's own protection takes its place. Refused, the block was
/// never guarded and its copies were taken as written at every asking (run AO297: 1.4 GB a frame sent).
pub(crate) fn ours_to_guard(old: u32) -> bool {
    guardable(old, crate::aliaspool::counting())
}

fn guardable(old: u32, counting: bool) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE};
    let old = if counting { old & !PAGE_GUARD } else { old };
    matches!(old, PAGE_READWRITE | PAGE_READONLY)
}

#[cfg(test)]
mod guardable_tests {
    use super::guardable;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE};

    #[test]
    fn the_pool_count_guard_does_not_keep_a_block_unguarded() {
        assert!(guardable(PAGE_READWRITE, false) && guardable(PAGE_READONLY, false));
        // Without the count, a guard page is not the watch's (the load-read meter's, say).
        assert!(!guardable(PAGE_READWRITE | PAGE_GUARD, false));
        // With it, the pool's counting guard gives way to the watch's protection.
        assert!(guardable(PAGE_READWRITE | PAGE_GUARD, true) && guardable(PAGE_READONLY | PAGE_GUARD, true));
        // Other memory stays as it is either way.
        assert!(!guardable(PAGE_EXECUTE_READ, true) && !guardable(PAGE_NOACCESS | PAGE_GUARD, true));
    }
}

/// Whether the refreshes of host copies go the light way
/// (`DILIH_LIGHT_REFRESH=0`: as before): view memory nothing wrote since
/// it was last asked about is known by its bits ([`PUBLISHED`]), a copy
/// nothing of whose range changed is told so before any thread is woken
/// for it (`crate::host`, `Shadow::nothing_new`), and the ends of a range,
/// pages the range holds in part, are not copied again at every refresh
/// (`Shadow::copy_stale`).
///
/// A frame asked about view memory some 1,500 times, for nearly all of it
/// to hear that nothing was written, on up to seven threads at once, each
/// asking under the guards' one lock and behind [`ASKING`]'s: 94 ms a frame
/// of all threads' time (run record-1), most of it waiting.
pub(crate) fn light() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_LIGHT_REFRESH").is_none_or(|v| v != "0"))
}

/// A bit per block of the address space, in pieces made when first needed
/// and never let go.
pub(crate) struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; Bits::PIECES]);

/// The bits of 4 GiB.
type BitsPiece = [std::sync::atomic::AtomicU64; Bits::WORDS];

impl Bits {
    const WORDS: usize = 1 << 10;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 15;

    pub(crate) const fn new() -> Bits {
        Bits([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Bits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Bits::WORDS)?.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: null, or a piece made by `set`, which is never freed.
        unsafe { piece.as_ref() }
    }

    pub(crate) fn set(&self, block: usize) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let Some(place) = self.0.get(word / Bits::WORDS) else {
            return;
        };
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        if let Some(piece) = self.piece(word) {
            piece[word % Bits::WORDS].fetch_or(1 << (block % 64), SeqCst);
        }
        // (Coder W) Written beside its guard: no longer known clean.
        if std::ptr::eq(self, &BESIDE) {
            bump_block(block);
        }
    }

    /// Sixty-four of them.
    /// Sets it; whether it was set before (`None`: out of the address space).
    fn set_was(&self, block: usize) -> Option<bool> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let place = self.0.get(word / Bits::WORDS)?;
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        let bit = 1 << (block % 64);
        self.piece(word).map(|piece| piece[word % Bits::WORDS].fetch_or(bit, SeqCst) & bit != 0)
    }

    /// Whether it was set; it is not now.
    fn clear_was(&self, block: usize) -> bool {
        let word = block / 64;
        let bit = 1 << (block % 64);
        self.piece(word)
            .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
    }

    /// Those set of `[first, last)`, in order, without collecting them (`last` at most the
    /// address space's end).
    fn set_in_iter(&self, first: usize, last: usize) -> impl Iterator<Item = usize> + '_ {
        let last = last.min(Bits::PIECES * Bits::WORDS * 64).max(first);
        let mut word = first / 64;
        let end = last.div_ceil(64);
        let mut bits = 0u64;
        std::iter::from_fn(move || {
            loop {
                if bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    return Some((word - 1) * 64 + bit);
                }
                if word >= end {
                    return None;
                }
                match self.piece(word) {
                    Some(piece) => {
                        bits = piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & in_word(word * 64, first, last);
                        word += 1;
                    }
                    None => word = (word / Bits::WORDS + 1) * Bits::WORDS,
                }
            }
        })
    }

    /// How many are set.
    fn count(&self) -> usize {
        self.0
            .iter()
            .filter_map(|p| {
                // SAFETY: null, or a piece made by `set`, which is never freed.
                unsafe { p.load(std::sync::atomic::Ordering::Acquire).as_ref() }
            })
            .map(|piece| piece.iter().map(|w| w.load(std::sync::atomic::Ordering::SeqCst).count_ones() as usize).sum::<usize>())
            .sum()
    }

    pub(crate) fn word(&self, word: usize) -> u64 {
        self.piece(word).map_or(0, |piece| piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Whether it was set, and is no more.
    pub(crate) fn take(&self, block: usize) -> bool {
        self.any(block, block + 1) && {
            let (word, bit) = (block / 64, 1 << (block % 64));
            self.piece(word)
                .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
        }
    }

    pub(crate) fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            // Ahead of the protection's change, and seen by whoever the
            // writer tells of its write.
            piece[word % Bits::WORDS].fetch_and(!(1 << (block % 64)), std::sync::atomic::Ordering::SeqCst);
        }
        // (Coder W) Not known by its bit any more.
        if std::ptr::eq(self, &PUBLISHED) {
            bump_block(block);
        }
    }

    /// Whether a bit of `[first, last)` is set.
    pub(crate) fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        false
    }

    /// (coder K) The blocks of `[first, last)` whose bits are set, in order.
    pub(crate) fn set_in(&self, first: usize, last: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut word = first / 64;
        while word * 64 < last {
            if self.piece(word).is_none() {
                word = (word / Bits::WORDS + 1) * Bits::WORDS;
                continue;
            }
            let mut w = self.word(word) & in_word(word * 64, first, last);
            while w != 0 {
                out.push(word * 64 + w.trailing_zeros() as usize);
                w &= w - 1;
            }
            word += 1;
        }
        out
    }

    /// Whether the bits of all of `[first, last)` are set (not so of none).
    pub(crate) fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }

    /// (port, for [`VIEWED`]) Clears the bits of `[first, last)`; pieces never made are
    /// passed over whole.
    fn clear_range(&self, first: usize, last: usize) {
        let last = last.min(Bits::PIECES * Bits::WORDS * 64);
        let mut block = first;
        while block < last {
            let word = block / 64;
            match self.piece(word) {
                Some(piece) => {
                    piece[word % Bits::WORDS].fetch_and(!in_word(word * 64, block, last), std::sync::atomic::Ordering::SeqCst);
                    block = (word + 1) * 64;
                }
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
    }
}

/// Whether a block once made read-only by our hand stays known as view memory while its
/// guard is open, until the runtime maps, unmaps or frees memory there
/// ([`title_memory_changed`], [`title_memory_freed`], [`title_memory_allocated`]).
///
/// A range whose first block the title wrote since it was last asked about has that block
/// neither read-only nor noted absent, so nothing here says it is a view: the kernel's write
/// watch is asked and fails, and then Windows is asked what the memory is (`is_view`, a walk
/// of the page tables). With the switch both are left out for such a block.
fn view_known() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_VIEW_KNOWN").is_some_and(|v| v == "1"))
}

/// (port, [`view_known`]) The blocks once made read-only by our hand: view memory.
static VIEWED: Bits = Bits::new();

/// (port, [`view_known`]) Since the last frame line: kernel askings left out for a block
/// known as a view, and questions to Windows left out.
pub(crate) static VIEW_KNOWN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// (port, [`view_known`]) Whether the first block of `[first, last)` is known as a view.
fn known_view(first: usize) -> bool {
    view_known() && VIEWED.any(first, first + 1)
}

/// (port, [`view_known`]) What the runtime changed at `[at, at + len)` is not known as a
/// view any more.
fn view_forgotten(at: usize, len: usize) {
    if view_known() {
        VIEWED.clear_range(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    }
}

/// The blocks that are read-only by our hand, not written since, and of
/// which the journal holds every write from before that: for those, what
/// [`writes`] answers is in the journal, and neither the kernel, nor the
/// guards' lock, nor [`ASKING`] need be asked.
///
/// Why that is so: a block's bit is set under the guards' lock while the
/// block is clean, by the asking that made it clean, after that asking noted
/// in the journal what it found ([`publish`]). It is cleared under the same
/// lock, before the block becomes writable again ([`open`]) or is forgotten
/// ([`title_memory_remapped`]). So while the bit is set nothing can have
/// written the block through this address, and who sees the bit and looks
/// at the journal after that finds every earlier write in it. A write that
/// comes while the bit is looked at is no different from one that comes just
/// after an asking: the next asking finds the block open.
///
/// So too for the blocks of placeholders that were copied as zeros
/// (`Guards::held`): nothing can be there before the runtime maps it, and
/// it tells of that ([`title_memory_remapped`]) before the title is.
static PUBLISHED: Bits = Bits::new();

/// (`DILIH_CLEAN_MIRROR`) The guards' clean and placeholder sets, mirrored by whoever changes
/// them (in every mode), for [`cleanmirror`]'s lock-free reads.
static CLEAN_BITS: Bits = Bits::new();
static HELD_BITS: Bits = Bits::new();

/// The blocks read-only by our hand, or about to be: set under the guards'
/// lock ahead of the protection, cleared under it when the block is open
/// again. Who finds none set has no guard to open and need not wait for the
/// lock ([`writing`]): some 700 pieces a frame are landed in memory that is
/// no view.
static PROTECTED: Bits = Bits::new();

/// The blocks the title's bytes were put in beside their guards
/// ([`put_beside`]) and that no asking has told as written since. Such a
/// block is as it was else: read-only, clean, and an asking that finds its
/// bit here takes the bit and tells it as written.
///
/// The bit is set when the bytes are in, at every view of the page, and
/// [`PUBLISHED`]'s is cleared after that. So an asking either finds the bit
/// or came before the title's thread went on from its write; and who takes
/// the bit reads the bytes after.
static BESIDE: Bits = Bits::new();

/// How much was put into a block beside its guard since it was last told as
/// written (`crate::titlewrite::MOST`), by a few bits of its number.
static PUT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

fn put_count(block: usize) -> &'static std::sync::atomic::AtomicU32 {
    &PUT[block % PUT.len()]
}

/// Whether [`put_beside`] put it there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Beside {
    Done,
    /// The block has had its share.
    Full,
    /// Not guarded, or there is no other way to its page, or the runtime is
    /// changing a mapping.
    Cannot,
}

/// Whether a block of `[at, at + len)` is (or is about to be) read-only by
/// our hand. `len` is not 0.
#[inline]
pub(crate) fn guards_any(at: usize, len: usize) -> bool {
    PROTECTED.any(at / BLOCK, (at.saturating_add(len) - 1) / BLOCK + 1)
}

/// The title's bytes for a guarded block, put in by `put` at our own view of
/// the same page: it is given what to add to an address of the block (as by
/// `wrapping_add`). `weight`: how much of the block's share it is.
pub(crate) fn put_beside(block: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    use std::sync::atomic::Ordering::Relaxed;
    // (Being opened loose by a fault: writable in a moment, the store goes the plain way.)
    if !light() || !view_guard() || !PROTECTED.any(block, block + 1) || LOOSE.any(block, block + 1) {
        return Beside::Cannot;
    }
    let count = put_count(block);
    if count.load(Relaxed) + weight > crate::titlewrite::MOST {
        return Beside::Full;
    }
    // No mapping changes until all is told: a view of the page that came
    // after the look at them would not be.
    let Some(_reading) = title_memory_reading_now() else {
        return Beside::Cannot;
    };
    let Some((page, shown)) = crate::inplace::beside_page(block * BLOCK) else {
        return Beside::Cannot;
    };
    put(page.wrapping_sub(block * BLOCK));
    count.fetch_add(weight, Relaxed);
    for view in shown.iter().filter(|&&view| view != 0) {
        BESIDE.set(view / BLOCK);
    }
    for view in shown.iter().filter(|&&view| view != 0) {
        PUBLISHED.clear(view / BLOCK);
    }
    Beside::Done
}

/// A faulting store of the title's leaves `block` as it is: whether it may be
/// left out (until that has been so often, since the block was taken, that
/// the faults cost more than opening it).
pub(crate) fn nothing_put(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let count = put_count(block);
    count.load(Relaxed) < crate::titlewrite::MOST && count.fetch_add(1, Relaxed) < crate::titlewrite::MOST
}

/// Descriptor heap hooks (`crate::heap_hooks`): the 64 KiB block of title
/// memory at `at` was written through our own view of its page, with no
/// fault. It is told as written at every address the title shows the page
/// at, as [`put_beside`] tells it: the guard stays, the block is no longer
/// known by its bit, and the next asking takes it.
pub(crate) fn written_beside(at: usize) {
    let page = at / BLOCK * BLOCK;
    let mut views = crate::inplace::pages_of(page);
    if views.is_empty() {
        views.push(page);
    }
    for &view in &views {
        BESIDE.set(view / BLOCK);
    }
    for view in views {
        PUBLISHED.clear(view / BLOCK);
    }
}

/// Descriptor heap hooks: the blocks of `[first, last)` that are neither
/// guarded nor known to be unmapped (memory that is to stay guarded, and was
/// opened by a change of mapping or by a write of ours).
pub(crate) fn unguarded(first: usize, last: usize) -> Vec<usize> {
    let g = guards();
    (first..last)
        .filter(|&block| !g.protected.contains(block) && !g.absent.contains(block))
        .collect()
}

/// The title is about to write block by block around `at`: as by a fault.
pub(crate) fn opened_for_writing(at: usize) {
    if port_guard() {
        open_shared(at);
        return;
    }
    let g = guards();
    if open(&g, at, at + 1) != 0 {
        g.opened(at / BLOCK);
    }
}

/// Renderer port #6: a write fault no longer takes the guards' one lock alone. [`GUARDS`] is a
/// lock for readers and one writer and its block sets are atomic words ([`Blocks`]); a fault
/// takes the lock shared and the claims of the block it opens and of its page's other views
/// ([`Claims`]), so it waits only for faults on the same blocks and for what still takes the
/// lock alone (every guarding, a mapping changed, memory freed...), which no claim can be held
/// across.
///
/// Why: per game thread about 4 ms of fault handling and another ~4 ms waiting for the guards'
/// lock a frame (run P1-stampverify); the open world takes ~1,850-2,400 faults a frame.
pub(crate) fn port_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("DILIH_PORT_GUARD").is_ok_and(|v| v.trim() == "1");
        // (Loose openings are settled by a holder of the lock alone: see `fault_unlocked`.)
        let on = asked && !loose_possible();
        if on {
            tracing::info!("DILIH_PORT_GUARD: write faults take the guards' lock shared and their blocks' claims");
        } else if asked {
            tracing::info!("DILIH_PORT_GUARD left off: DILIH_FAULT_UNLOCKED opens write faults without the guards' lock");
        }
        on
    })
}

/// The guards' lock shared ([`port_guard`]).
fn guards_shared() -> std::sync::RwLockReadGuard<'static, Guards> {
    match GUARDS.try_read() {
        Ok(g) => g,
        Err(_) => waited(3, || GUARDS.read().unwrap_or_else(|e| e.into_inner())),
    }
}

/// The blocks a thread holding [`GUARDS`] shared is changing the state of ([`port_guard`]):
/// a bit each, set by who changes it ([`Claims`]).
static BUSY: Bits = Bits::new();

/// Claims of blocks ([`BUSY`]), let go when dropped.
struct Claims(Vec<usize>);

impl Claims {
    /// The claims of `blocks` (in order, each once), waited for one after the other: who waits
    /// holds only claims of lower blocks, so no two wait for each other.
    fn wait_for(blocks: &[usize]) -> Claims {
        debug_assert!(blocks.windows(2).all(|w| w[0] < w[1]));
        for &block in blocks {
            let mut tries = 0u32;
            while BUSY.set_was(block) != Some(false) {
                tries += 1;
                if tries < 64 {
                    std::hint::spin_loop();
                } else {
                    // Another thread's `VirtualProtect` of the block.
                    std::thread::yield_now();
                }
            }
        }
        Claims(blocks.to_vec())
    }
}

impl Drop for Claims {
    fn drop(&mut self) {
        for &block in &self.0 {
            BUSY.clear(block);
        }
    }
}

/// (`DILIH_PORT_GUARD`) Faults opened under the shared lock, since the last frame line.
pub(crate) static PORT_GUARD_FAULTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`open`] of the block at `at` for a write of the title's, holding the guards' lock shared
/// and the claims of the block and of its page's other views: how many blocks were opened (0:
/// it was not guarded, or another thread opened it first).
fn open_shared(at: usize) -> usize {
    let block = at / BLOCK;
    let g = guards_shared();
    let mut views: Vec<usize> = vec![block];
    loop {
        let _claims = Claims::wait_for(&views);
        if !g.protected.contains(block) {
            return 0;
        }
        if g.aliased.contains(block) {
            // The views as the table has them now, as `open` looks them up: theirs claimed
            // too, in order, before anything changes.
            let mut now: Vec<usize> = crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect();
            now.push(block);
            now.sort_unstable();
            now.dedup();
            if now.iter().any(|b| views.binary_search(b).is_err()) {
                views = now;
                continue;
            }
        }
        let opened = open(&g, at, at + 1);
        if opened != 0 {
            g.opened(block);
            PORT_GUARD_FAULTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        return opened;
    }
}

// ---------------------------------------------------------------------------------------------
// Loose openings (`DILIH_FAULT_UNLOCKED`): a write fault that opens its block without the
// guards' lock.
//
// The one state that kills the title: a block read-only by our hand that `PROTECTED` no longer
// holds. A write to it finds nothing to open and the handler passes the access violation on.
// Everything below is ordered so that a loose opening never leaves that state behind:
//
// - The notes stay "guarded" until settled, so no holder of the lock makes such a block read-only
//   again: a guard makes read-only only blocks the notes hold open ([`guard`]'s runs,
//   [`protect_alias`] after its check of `LOOSE`), never one they hold guarded. The one way that
//   did, `DILIH_ARM_SPAN`'s single change over guarded blocks between two runs, is turned off
//   while loose openings may happen ([`loose_possible`]).
// - A fault whose change of protection found the block writable already (a guard was making it
//   read-only at that moment, or the lock's way had opened it) did not open it: settling that
//   leaves the notes alone, so the guard that comes after keeps its block ([`took_over`]). A
//   change that was refused leaves them alone too.
// - No mapping changes while a fault takes, changes and lists a block: it holds the mapping lock
//   shared for that, without waiting; the runtime's change takes the guards' lock afterwards and
//   so settles the fault first.
// - Should the state come about all the same, a write to a block once opened loose that the
//   guards no longer hold and that is read-only is given back its write access and counted
//   ([`rescue_loose`]), not passed on.
//
// With `DILIH_GUARD_REST` and `DILIH_GUARD_HOT`: a block opened loose counts as resting until it
// is settled (told as written at every asking, never made read-only, refused to a guard of another
// view of its page), and settling notes it opened at the fault's moment, not the settle's
// ([`Guards::opened_at`]), so its rest, and how hot it is, come out as by the locked way. A hot
// rest only keeps blocks open longer and never makes one read-only, so it cannot bring about the
// state above here. (Another fork saw its title die twice within a minute, writing to a guarded
// page, with its own lock-free faults and a 50 ms hot rest under Wine. Its settling, as we read
// it, takes a refused change of protection for an opening, which leaves exactly that state; a
// refusal may well be likelier under Wine. Here a refusal settles as no opening. Until a run says
// otherwise, the faults line's count of blocks given back is the thing to watch with both on,
// Wine above all.)
// ---------------------------------------------------------------------------------------------

/// Whether a write fault opens its guarded block without the guards' lock
/// (`DILIH_FAULT_UNLOCKED`, on by default; `=0` turns it off; in diagnostics builds `DILIH_AB` may name it).
///
/// The open world takes some 2,200 write faults a frame and the handler's time in them came to
/// about 25 ms a frame over all threads; a fault itself is a few microseconds, the rest is the wait
/// for the guards' one lock behind other faults and behind refreshes that guard (another fork
/// measured 252 of 281 ms in its handler as that wait). Here the fault takes its block by a bit of its
/// own ([`LOOSE`]), tells it (and the other views of its page) as written by their bits, and
/// changes the protection itself; the guards' notes are brought up to date by the next thread that
/// takes the lock, before it looks at anything ([`settle`]).
///
/// Left to the locked way: a block another fault is opening loose that does not become writable
/// within a short wait, a page shown at other addresses with `DILIH_OPEN_ONE_VIEW=0`, views in the
/// runtime's books alone (`DILIH_SOFT_VIEWS`), a moment when the runtime changes a mapping there,
/// and a refused change of protection.
fn fault_unlocked() -> bool {
    #[cfg(test)]
    if LOOSE_IN_TEST.get() {
        return true;
    }
    if !loose_possible() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    {
        static BIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        if let Some(bit) = *BIT.get_or_init(|| crate::ab::bit("DILIH_FAULT_UNLOCKED")) {
            return crate::ab::on(bit);
        }
    }
    true
}

/// Whether a write fault may open a block loose at any time in this run ([`fault_unlocked`] on,
/// or named by `DILIH_AB`): what does not go with that stays off for the whole run
/// (`DILIH_PORT_GUARD`, and `DILIH_ARM_SPAN`'s joining of runs over guarded blocks).
///
/// Not with the load-read meter (`DILIH_LOAD_READ_METER`, `crate::loadmeter`): it adds guard
/// pages to protections it looked at under the guards' lock, counting on nothing of theirs
/// changing between, and would undo a loose opening that came between.
fn loose_possible() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        let named = crate::ab::bit("DILIH_FAULT_UNLOCKED").is_some();
        #[cfg(not(feature = "diagnostics"))]
        let named = false;
        let asked = named || crate::switch::default_on("DILIH_FAULT_UNLOCKED");
        // (The meter's switch read as it does, not by asking it: it installs the handler, which
        // asks this.)
        let meter = cfg!(feature = "diagnostics") && std::env::var("DILIH_LOAD_READ_METER").is_ok_and(|v| v.trim() == "1");
        if asked && meter {
            tracing::info!("DILIH_FAULT_UNLOCKED left off: the load-read meter (DILIH_LOAD_READ_METER) is on");
        } else if asked {
            tracing::info!(named, "DILIH_FAULT_UNLOCKED: write faults open their blocks without the guards' lock");
        }
        asked && !meter
    })
}

#[cfg(test)]
thread_local! {
    /// [`fault_unlocked`], for this thread's faults.
    static LOOSE_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The blocks a write fault has taken to open loose, from before it changes anything until a
/// holder of the guards' lock has settled it ([`settle`]). Whoever sets the bit owns the block;
/// a fault that finds it set waits for that one ([`wait_loose`]) or goes the locked way.
///
/// Why no write is missed: the fault sets this bit and [`BESIDE`]'s, and clears [`PUBLISHED`]'s,
/// all before the block is writable, and the guards' notes still say "guarded and clean" until it
/// is settled. Every holder of the lock that would rely on those notes looks at this bit:
/// [`guard`] tells such a block as written and leaves it as it is, [`publish`] does not note it
/// (looking again after it has, as for `BESIDE`), [`protect_alias`] does not count it read-only
/// for another view. Who asks by the bits alone ([`published`]) finds `PUBLISHED`'s cleared. And a
/// write the title makes after the fault is in the notes as soon as anyone takes the lock.
static LOOSE: Bits = Bits::new();

/// Of the blocks in [`LOOSE`], those whose protection the owning fault has changed itself: writable
/// until settled. Another fault on the block waits for this bit, not for an answer of Windows.
static LOOSE_DONE: Bits = Bits::new();

/// The other views of the pages of blocks in [`LOOSE`]: written through the view being opened and
/// still read-only. Told as written at every asking and never noted clean or published until the
/// opening is settled, which takes their clean notes.
static LOOSE_TOLD: Bits = Bits::new();

/// The blocks in `Guards::aliased`, readable without the lock: a fault that finds its block's bit
/// here tells the other views of its page as written ([`LOOSE_TOLD`]), as [`open`] does. The bit is
/// set before [`protect_alias`] looks at [`LOOSE`]'s, and a fault sets `LOOSE`'s before it looks
/// here: of a fault and a guard that counts the block read-only for another view, one sees the
/// other (both orders are of `SeqCst` operations).
static ALIAS_SEEN: Bits = Bits::new();

/// Blocks opened loose at least once since their mapping last changed ([`rescue_loose`]).
static LOOSE_ONCE: Bits = Bits::new();

/// A block opened loose, waiting to be settled.
struct LooseOpen {
    block: usize,
    /// When the fault changed the protection: the start of its rest.
    at: std::time::Instant,
    /// The other views of its page it told as written ([`LOOSE_TOLD`]).
    others: Vec<usize>,
    /// Whether the fault made it writable itself ([`took_over`]).
    took: bool,
}

/// The loose openings not settled yet, and how many (looked at without the list's lock by every
/// taker of the guards' lock).
static LOOSE_LIST: Mutex<Vec<LooseOpen>> = Mutex::new(Vec::new());
static LOOSE_WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Openings past which a fault goes the locked way, which settles them all.
const LOOSE_MOST: usize = 1024;

/// What became of a write fault's try to open its block loose ([`open_loose`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Loose {
    /// Writable now: the write is made again.
    Opened,
    /// Another fault holds the block's [`LOOSE`] bit.
    Busy,
    /// Nothing done that the locked way does not do again (or undo): go that way.
    Locked,
}

/// Whether a write fault's change of protection opened the block itself: it went through, and it
/// found the block read-only. Found writable, someone else had opened it (the lock's way), or a
/// guard was about to make it read-only and will right after; a guard made so must be kept.
fn took_over(done: bool, old: u32) -> bool {
    done && old == windows_sys::Win32::System::Memory::PAGE_READONLY
}

/// Opens guarded block `block` for a write fault without the guards' lock ([`fault_unlocked`]).
fn open_loose(block: usize) -> Loose {
    use std::sync::atomic::Ordering::SeqCst;
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    // No change of mapping until the block is listed: the change takes the guards' lock after
    // that, and settles it first. (Not waited for: the locked way then.)
    let Some(_fence) = title_memory_reading_now_in(block * BLOCK, BLOCK) else {
        return Loose::Locked;
    };
    if LOOSE_WAITING.load(SeqCst) >= LOOSE_MOST {
        return Loose::Locked;
    }
    match LOOSE.set_was(block) {
        Some(false) => {}
        Some(true) => return Loose::Busy,
        None => return Loose::Locked,
    }
    // This fault's from here until settled. (What follows is looked at after the bit is set.)
    if !PROTECTED.any(block, block + 1) {
        // Opened the locked way meanwhile: nothing done.
        LOOSE.clear(block);
        return Loose::Locked;
    }
    // (`DILIH_GUARDS_FAST`) An asking is making it read-only without the lock (this fault may be
    // one from before an earlier opening, held up in the handler): its protection lands first,
    // then this one's. (It looks at our bit after setting its own: `guardsfast::claim`.)
    if guardsfast::ARMING.any(block, block + 1) {
        guardsfast::wait_armed(block);
        if !PROTECTED.any(block, block + 1) {
            LOOSE.clear(block);
            return Loose::Locked;
        }
    }
    let others: Vec<usize> = if ALIAS_SEEN.any(block, block + 1) {
        if !open_one_view() {
            LOOSE.clear(block);
            return Loose::Locked;
        }
        crate::inplace::pages_of(block * BLOCK).into_iter().map(|page| page / BLOCK).filter(|&other| other != block).collect()
    } else {
        Vec::new()
    };
    // Told as written, every one, before the block can be written.
    for &other in &others {
        LOOSE_TOLD.set(other);
        BESIDE.set(other);
    }
    BESIDE.set(block);
    for &other in &others {
        PUBLISHED.clear(other);
    }
    PUBLISHED.clear(block);
    LOOSE_ONCE.set(block);
    let at = std::time::Instant::now();
    let mut old = 0;
    // SAFETY: a block we made read-only; only its protection changes.
    let mut done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) } != 0;
    if done && !ours_to_guard(old) {
        // Not what we left there (as in `unguard`): it keeps its protection.
        // SAFETY: as above, as it was.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        done = false;
    }
    let took = took_over(done, old);
    if took {
        LOOSE_DONE.set(block);
    }
    // After the change: who settles it may let the block be guarded again.
    {
        let mut list = LOOSE_LIST.lock().unwrap_or_else(|e| e.into_inner());
        list.push(LooseOpen { block, at, others, took });
        LOOSE_WAITING.store(list.len(), SeqCst);
    }
    if done { Loose::Opened } else { Loose::Locked }
}

/// A write fault on a block another fault is opening loose: whether that one has made it writable,
/// waited for a little (turning, then yielding) with no question to Windows. `false`: the caller
/// goes the locked way, which settles the other first.
fn wait_loose(block: usize, at: usize) -> bool {
    for i in 0..256u32 {
        if LOOSE_DONE.any(block, block + 1) {
            return again_loose(at);
        }
        if !LOOSE.any(block, block + 1) {
            return false;
        }
        if i < 64 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
    false
}

thread_local! {
    /// The address this thread's last write fault was sent back to by [`wait_loose`], how many
    /// times in a row, and when last.
    static LOOSE_AGAIN: std::cell::Cell<(usize, u32, Option<std::time::Instant>)> = const { std::cell::Cell::new((0, 0, None)) };
}

/// Whether the write to `at` is made again on the bits' word alone: four times in a row for one
/// address (each within a millisecond of the last); after that the locked way, which settles what
/// is pending and looks at the block itself.
fn again_loose(at: usize) -> bool {
    again_loose_at(at, std::time::Instant::now())
}

/// [`again_loose`] at `now`.
fn again_loose_at(at: usize, now: std::time::Instant) -> bool {
    let (last, times, when) = LOOSE_AGAIN.get();
    let times = if last == at && when.is_some_and(|w| now.saturating_duration_since(w) < std::time::Duration::from_millis(1)) {
        times
    } else {
        0
    };
    if times >= 4 {
        LOOSE_AGAIN.set((0, 0, None));
        return false;
    }
    LOOSE_AGAIN.set((at, times + 1, Some(now)));
    true
}

/// Brings the loose openings into the guards' notes: as [`open`] and [`unguard`] do for a block a
/// write fault opened, but for the protection, which is changed already. By every taker of the
/// guards' lock, before anything else ([`guards`]).
fn settle(g: &Guards) {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    if LOOSE_WAITING.load(SeqCst) == 0 {
        return;
    }
    let began = std::time::Instant::now();
    let list = {
        let mut list = LOOSE_LIST.lock().unwrap_or_else(|e| e.into_inner());
        LOOSE_WAITING.store(0, SeqCst);
        std::mem::take(&mut *list)
    };
    let n = list.len() as u64;
    settle_list(g, list);
    LOOSE_N[LN_SETTLED].fetch_add(n, Relaxed);
    LOOSE_N[LN_SETTLE_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
}

/// [`settle`] of `list`.
fn settle_list(g: &Guards, list: Vec<LooseOpen>) {
    for LooseOpen { block, at, mut others, took } in list {
        if took && g.aliased.contains(block) {
            if others.is_empty() {
                // Guarded with its other views after the fault looked: they were not made clean
                // since (`protect_alias` refuses a block of `LOOSE`); not clean now.
                others = crate::inplace::pages_of(block * BLOCK)
                    .into_iter()
                    .map(|page| page / BLOCK)
                    .filter(|&other| other != block)
                    .collect();
            }
            g.unalias(block);
        }
        // The other views' clean notes go whatever became of the opening: their `LOOSE_TOLD` bits
        // go below, and another fault opening a view of the same page may have told them too and
        // not be listed yet. Gone, the notes stay so until a guard finds every view of the page
        // read-only and none being opened (`protect_alias`). A copy too many at worst.
        for &other in &others {
            g.clean.remove(other);
            PUBLISHED.clear(other);
        }
        if took {
            if g.protected.remove(block) {
                g.clean.remove(block);
                PUBLISHED.clear(block);
                PROTECTED.clear(block);
            }
            g.opened_at(block, at);
        }
        for &other in &others {
            LOOSE_TOLD.clear(other);
        }
        LOOSE_DONE.clear(block);
        LOOSE.clear(block);
    }
}

/// Whether a block of `[first, last)` is being opened loose, or is another view of such a block's
/// page, and not settled yet.
fn loose_unsettled(first: usize, last: usize) -> bool {
    LOOSE.any(first, last) || LOOSE_TOLD.any(first, last)
}

/// A write to `at` faulted and nothing else took it, in a block opened loose once since its
/// mapping changed ([`LOOSE_ONCE`]): if the guards do not hold it and it is a read-only view, the
/// state the notes above say must never be. Given back its write access and told as written
/// (nothing is missed: a block the guards do not hold is copied at every asking), counted, and
/// said once.
fn rescue_loose(block: usize, at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery,
    };
    if !LOOSE_ONCE.any(block, block + 1) {
        return false;
    }
    let g = guards();
    if g.protected.contains(block) || PROTECTED.any(block, block + 1) || LOOSE.any(block, block + 1) {
        return false;
    }
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    if n == 0 || info.State != MEM_COMMIT || info.Type != MEM_MAPPED || info.Protect != PAGE_READONLY {
        return false;
    }
    g.clean.remove(block);
    BESIDE.set(block);
    PUBLISHED.clear(block);
    let mut old = 0;
    // SAFETY: title view memory the guards made read-only once; only its protection changes.
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) } != 0;
    drop(g);
    if done {
        LOOSE_N[LN_RESCUED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                address = format_args!("{:#x}", block * BLOCK),
                "a write fault found a view block read-only that the guards no longer hold, after a loose opening; given back its \
                 write access (DILIH_FAULT_UNLOCKED)"
            );
        });
    }
    done
}

/// Since the last faults line ([`fault_line`]): write faults taken; opened loose; sent back after
/// another fault's loose opening; tried loose and gone the locked way after all; loose openings
/// settled, and the nanoseconds of that; waits for the guards' lock by faults going the locked
/// way, and their nanoseconds (settling included); blocks given back their write access by
/// [`rescue_loose`].
static LOOSE_N: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];
const LN_FAULTS: usize = 0;
const LN_OPENED: usize = 1;
const LN_AFTER: usize = 2;
const LN_LOCKED: usize = 3;
const LN_SETTLED: usize = 4;
const LN_SETTLE_NS: usize = 5;
const LN_WAITS: usize = 6;
const LN_WAIT_NS: usize = 7;
const LN_RESCUED: usize = 8;

/// The faults line, per frame, its counts taken: logged with the frame meter's lines whether the
/// switch is on or off, so the two runs of an A/B can be set side by side.
pub(crate) fn fault_line(frames: f64) -> String {
    let n: [f64; 9] = std::array::from_fn(|i| LOOSE_N[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames.max(1.0));
    format!(
        "write faults per frame (DILIH_FAULT_UNLOCKED={}): {:.0} taken, {:.0} opened without the guards' lock, {:.0} sent back after \
         another fault's opening, {:.0} gone the locked way after all; {:.0} settled by holders of the lock in {:.2} ms; faults waited \
         for the lock {:.0} times, {:.2} ms; {:.0} blocks found read-only and unguarded given back their write access",
        u8::from(fault_unlocked()),
        n[LN_FAULTS],
        n[LN_OPENED],
        n[LN_AFTER],
        n[LN_LOCKED],
        n[LN_SETTLED],
        n[LN_SETTLE_NS] / 1e6,
        n[LN_WAITS],
        n[LN_WAIT_NS] / 1e6,
        n[LN_RESCUED],
    ) + &fast_publish::stale_line().map(|line| format!("; {line}")).unwrap_or_default()
}

/// An asking made blocks of `pages` clean and noted them in the journal.
fn publish(pages: &[usize]) {
    // (`DILIH_CLEAN_MIRROR`) With no lock, from the mirrors.
    if cleanmirror::mode() != cleanmirror::OFF && cleanmirror::publish(pages) {
        return;
    }
    if fast_publish::mode() != 0 {
        return fast_publish::publish_shared(pages);
    }
    let g = guards();
    for &page in pages {
        // (Not a block being opened loose, nor another view of one: `LOOSE`.)
        if (g.clean.contains(page) || g.held.contains(page)) && !loose_unsettled(page, page + 1) && !guardsfast::any(page, page + 1) {
            PUBLISHED.set(page);
            // (Put there since, or taken loose since: whoever did clears the
            // bit after this is set, or its own bit is found here.)
            if BESIDE.any(page, page + 1) || loose_unsettled(page, page + 1) || guardsfast::any(page, page + 1) {
                PUBLISHED.clear(page);
            }
        }
    }
}

/// Whether placeholders are known for what they are (`DILIH_KNOWN_HOLES=0`:
/// every hole is looked at at every asking, as before).
///
/// Most ranges asked about have holes, reservations the title maps its pages
/// into as it streams (231,000 regions, 1,125 of a frame's 1,530 asked view
/// ranges, run next1-1). Such a range was never known whole: each asking put
/// a question to Windows for each of its holes, under the guards' lock, and
/// 111 ms a frame of all threads' time went into waiting for that lock.
fn known_holes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_KNOWN_HOLES").is_none_or(|v| v != "0") && light())
}

/// Whether `block` lies in a placeholder: a reservation in which pages come
/// to be only by mapping a view (or an allocation) in its place, which an
/// ordinary commit cannot do.
fn placeholder(block: usize) -> bool {
    /// `MEMORY_REGION_INFORMATION` (ntddk).
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        allocation_base: usize,
        allocation_protect: u32,
        region_type: u32,
        region_size: usize,
        commit_size: usize,
        partition_id: usize,
        node_preference: usize,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    // (Class 3 answers with the kind of memory in that word, not the flags.)
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    const PLACEHOLDER_RESERVATION: u32 = 1 << 8;
    let mut region = Region::default();
    // SAFETY: the answer's room and its size.
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (block * BLOCK) as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<Region>(),
            std::ptr::null_mut(),
        )
    };
    status >= 0 && region.region_type & PLACEHOLDER_RESERVATION != 0
}

/// The runtime gave the title memory at `[at, at + len)`, allocated or
/// committed: what was known of holes there is asked again.
pub fn title_memory_allocated(at: usize, len: usize) {
    // (`DILIH_BAKE_TRACE`) Memory given to the title is there from now on.
    crate::baketrace::mapped(at, len);
    crate::pagekinds::ours(crate::pagekinds::Ours::Mapped, at, len);
    crate::lockmeter::note(crate::lockmeter::Source::Mapped, at, len);
    view_forgotten(at, len);
    // (`DILIH_COLD_WW`) Memory given anew is asked about again.
    cold::touched(at, len);
    if len == 0 || !known_holes() {
        return;
    }
    let g = guards();
    let blocks: Vec<usize> = g.held.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.held.remove(block);
        PUBLISHED.clear(block);
    }
}

/// Once a frame: a hundredth of the known holes are looked at, in case one
/// was filled with nobody telling ([`title_memory_allocated`],
/// [`title_memory_remapped`]), which no title we know does.
pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocks: Vec<usize> = {
        let g = guards();
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            // (Or unmapped memory was mapped since the part was taken: told
            // already, and forgotten.)
            let g = guards();
            // (Looked at again under the lock: unmapped and known as a hole
            // again since the look above, it is no filled one, #100.)
            if uncommitted_end(block) <= block && g.held.remove(block) {
                PUBLISHED.clear(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        address = format_args!("{:#x}", block * BLOCK),
                        "a placeholder of the title's was filled with nobody telling (DILIH_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}

/// Whether a block of `[start, end)` is view memory read-only by our hand:
/// the kernel keeps no written pages of it and would refuse an asking.
pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

/// Whether nothing of `[start, end)` can have been written since an asking
/// noted it in the journal ([`PUBLISHED`]).
fn published(start: usize, end: usize) -> bool {
    // (Blocks written through our view by the heap hooks are told first.)
    crate::heap_hooks::tell_watch();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (In this order: who puts something in beside a guard sets the one bit,
    // then clears the other, which an asking that is publishing the block may
    // just be setting.)
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last)
}

/// Since the last frame line: what asking about title memory was. Kernel
/// askings and the KiB they walked; view ranges answered by their bits, by
/// the guards whole clean, and block by block; blocks made read-only; blocks
/// opened by ourselves; nanoseconds waiting for the guards' lock and
/// nanoseconds of changing protections (all threads); questions to Windows
/// about holes; kernel askings refused; nanoseconds in kernel askings; the
/// 4 KiB pages they found written.
#[cfg(feature = "diagnostics")]
static ASKS: [std::sync::atomic::AtomicU64; 13] = [const { std::sync::atomic::AtomicU64::new(0) }; 13];

#[cfg(feature = "diagnostics")]
fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 13] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The guards' lock, the wait for it counted.
#[track_caller]
fn guards_timed() -> GuardsHeld {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// A set of blocks, a bit each: a fault, or a look at a range of thousands of
/// blocks, is a few words of it and no walk through a tree of every guarded
/// block there is. Of atomic words: a set can be read, and a block's bit
/// changed, through a shared reference; who holds the guards' lock alone sees
/// and changes them as before.
///
/// (`DILIH_CLEAN_MIRROR`) The clean and placeholder sets keep a mirror each ([`CLEAN_BITS`],
/// [`HELD_BITS`]), read with no lock.
///
/// (`DILIH_GUARDS_FAST`) The protected set waits, as a block leaves it, for an asking arming it
/// without the lock ([`guardsfast`]).
struct Blocks(Bits, Option<&'static Bits>, bool);

impl Blocks {
    /// The blocks of 4 GiB (a piece of [`Bits`]).
    #[cfg(test)]
    const IN_PIECE: usize = Bits::WORDS * 64;

    const fn new() -> Blocks {
        Blocks(Bits::new(), None, false)
    }

    /// The protected set ([`guardsfast`]).
    const fn armed() -> Blocks {
        Blocks(Bits::new(), None, true)
    }

    /// One mirrored in `mirror` ([`cleanmirror`]).
    const fn mirrored(mirror: &'static Bits) -> Blocks {
        Blocks(Bits::new(), Some(mirror), false)
    }

    fn word(&self, word: usize) -> u64 {
        self.0.word(word)
    }

    fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    /// Whether it was not there.
    fn insert(&self, block: usize) -> bool {
        let new = self.0.set_was(block) == Some(false);
        if let Some(mirror) = self.1 {
            mirror.set(block);
        }
        new
    }

    /// Whether it was there.
    fn remove(&self, block: usize) -> bool {
        // (`DILIH_GUARDS_FAST`) Not opened or forgotten while its protection is still landing.
        if self.2 {
            guardsfast::wait_armed(block);
        }
        let was = self.0.clear_was(block);
        if let Some(mirror) = self.1 {
            mirror.clear(block);
            // (`DILIH_CLEAN_MIRROR`) Neither clean nor a placeholder now: unpublished, and no
            // lock-free publisher still at it, before the caller can make it writable.
            if !(CLEAN_BITS.any(block, block + 1) || HELD_BITS.any(block, block + 1)) {
                PUBLISHED.clear(block);
                cleanmirror::drain(block);
            }
        }
        was
    }

    fn insert_all(&self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    /// Those of `range`, in order.
    fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        // (Exclusive. No block's number is near the top.)
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .max(first);
        self.0.set_in_iter(first, last)
    }

    fn len(&self) -> usize {
        self.0.count()
    }

    /// Whether every block of `[first, last)` is there: what
    /// `range(first..last).count() == last - first` says, a word at a time
    /// (`DILIH_CLEAN_WORDS=0`: that count, as before). The asking looked so
    /// at whether its whole range is clean, block by block under the guards'
    /// lock: 2,800 blocks for the title's 174 MB heap.
    fn all(&self, first: usize, last: usize) -> bool {
        if !crate::toggled!("DILIH_CLEAN_WORDS") {
            return self.range(first..last).count() == last.saturating_sub(first);
        }
        // (`Bits::all` is not so of none; the count is.)
        last <= first || self.0.all(first, last)
    }
}

/// Of the 64 blocks from `at` on, those in `[from, to)`, a bit each.
fn in_word(at: usize, from: usize, to: usize) -> u64 {
    let low = from.saturating_sub(at).min(64);
    let high = to.saturating_sub(at).min(64);
    if low >= high { 0 } else { (u64::MAX >> (64 - (high - low))) << low }
}

/// The bits of a word that are set, by number.
struct BitsOf(u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// Whether a write fault opens the view that was written and leaves the
/// page's other views read-only, not clean any more
/// (`DILIH_OPEN_ONE_VIEW=0`: opens them all, as before).
///
/// The others were opened (a change of protection each, under the guards'
/// lock, with other faults waiting) and made read-only again when the page
/// was next taken, though the title writes through one of them: 586 faults a
/// frame opened 880 blocks (run faults-1). A write through one left as it was
/// faults, and opens it.
fn open_one_view() -> bool {
    crate::toggled!("DILIH_OPEN_ONE_VIEW")
}

/// How long a block the title has just opened by a write is left open by
/// those that take it (`DILIH_GUARD_REST=<microseconds>`, 3,000 unless
/// given; `0`: not at all, as before).
///
/// 220 of a frame's 586 faults came within 3 ms after a refresh had taken the
/// block and made it read-only, while the title was still writing it, and
/// what a refresh takes is asked about again by the next within a millisecond
/// (run faults-1): made read-only, written, opened, up to a dozen times a
/// frame. A block that rests counts as written at each asking, so nothing is
/// missed; it is read-only at the first asking after its rest, which the
/// title's later writes are seen by.
fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("DILIH_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            std::env::var("DILIH_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    /// [`rest`], for what this thread asks.
    static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

struct Guards {
    /// Blocks we made read-only.
    protected: Blocks,
    /// Of those, the ones not written since a copy took them.
    clean: Blocks,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: Blocks,
    /// Of those, the ones in placeholders ([`known_holes`]).
    held: Blocks,
    /// Blocks that were absent and turned out to be other memory than views
    /// when something was there again: never guarded, copied every time.
    foreign: BTreeSet<usize>,
    /// Blocks (first, past the last) the kernel writes now
    /// ([`kernel_writing`]), and blocks the runtime has unmapped in a change
    /// not yet done ([`title_memory_unmapping`]). Not in the sets above, and
    /// left as they are by [`guard`], which reports them written.
    kernel: Vec<(usize, usize)>,
    changing: Vec<(usize, usize)>,
    /// Blocks whose page is shown at other addresses too and that were made
    /// read-only together with those (which are in it as well): what opens
    /// one opens them all. (A write's range can be huge, `fread`'s, so only
    /// these are looked up.)
    aliased: Blocks,
    /// Blocks opened by a write fault, when, and how hot each is ([`rest`], [`hot_rest`]).
    /// Behind a lock of its own: with renderer port #6 faults note in it holding [`GUARDS`]
    /// shared.
    opened: Mutex<std::collections::HashMap<usize, Opened, std::hash::BuildHasherDefault<PageHash>>>,
}

/// When a write fault opened a block, and how many times running it had been written again
/// soon after it was taken ([`hot_rest`]).
#[derive(Clone, Copy)]
struct Opened {
    at: std::time::Instant,
    hot: u8,
}

/// How long a block the title writes again soon after each time it is taken rests at most. A
/// block opened by a fault within its rest and 50 ms more after the last time rests twice as
/// long the next time, up to this; one that stayed clean longer rests [`rest`] again. A
/// resting block is told as written at every asking (as it always was), so nothing is missed:
/// what it costs is a look at its bytes at every refresh over it, in place of a protection
/// change and a fault each time. The open world took 2,214-2,398 faults a frame, 29.5-32.5 ms
/// of all threads (play session 2026-11-30 20:23).
fn hot_rest() -> std::time::Duration {
    #[cfg(test)]
    if HOT_IN_TEST.get() != 0 {
        return std::time::Duration::from_millis(HOT_IN_TEST.get());
    }
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *MS.get_or_init(|| {
        let ms = std::env::var("DILIH_GUARD_HOT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0u64).min(1000);
        tracing::info!(ms, "DILIH_GUARD_HOT: the longest rest of a block the title writes again and again (0: off)");
        ms
    });
    std::time::Duration::from_millis(ms)
}

#[cfg(test)]
thread_local! {
    /// [`hot_rest`] in milliseconds, for what this thread asks (0: as set).
    static HOT_IN_TEST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// (`DILIH_GUARD_HOT`) Blocks that rested past [`rest`] for being hot, and faults that made a
/// block hotter, since the start.
pub(crate) static GUARD_HOT_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

impl Opened {
    /// How long a block opened so rests.
    fn rest(&self, rest: std::time::Duration) -> std::time::Duration {
        if self.hot == 0 || rest.is_zero() {
            return rest;
        }
        let most = hot_rest();
        if most.is_zero() {
            return rest;
        }
        rest.saturating_mul(1 << self.hot.min(16)).min(most.max(rest))
    }
}

impl Guards {
    fn left_alone(&self, block: usize) -> bool {
        self.kernel.iter().chain(&self.changing).any(|&(first, last)| (first..last).contains(&block))
    }

    /// Whether `block` is left open for now: the title has just written it.
    fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        if rest.is_zero() {
            return false;
        }
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        opened.get(&block).is_some_and(|o| {
            let elapsed = o.at.elapsed();
            let longer = o.rest(rest);
            if elapsed >= rest && elapsed < longer {
                GUARD_HOT_COUNTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            elapsed < longer
        })
    }

    /// A write fault opened `block`.
    fn opened(&self, block: usize) {
        self.opened_at(block, std::time::Instant::now());
    }

    /// A write fault opened `block` at `now` (a loose opening's, settled later: [`settle`]).
    fn opened_at(&self, block: usize, now: std::time::Instant) {
        const MANY: usize = 1 << 13;
        let rest = rest();
        let hot_most = hot_rest();
        let mut opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        if opened.len() >= MANY {
            let keep = std::time::Duration::from_millis(50) + hot_most;
            opened.retain(|_, o| o.at.elapsed() < keep);
            if opened.len() >= MANY {
                opened.clear();
            }
        }
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        let (at, hot) = match opened.get(&block) {
            // A later opening is noted already (the locked way's, before this was settled).
            Some(o) if o.at > now => (o.at, o.hot),
            // Written again within its rest and a little more: hotter.
            Some(o)
                if !hot_most.is_zero()
                    && now.saturating_duration_since(o.at) < o.rest(rest) + std::time::Duration::from_millis(50) =>
            {
                GUARD_HOT_COUNTS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (now, o.hot.saturating_add(1).min(16))
            }
            _ => (now, 0),
        };
        opened.insert(block, Opened { at, hot });
    }

    /// `block`'s page is guarded together with its other views ([`ALIAS_SEEN`] first).
    fn alias(&self, block: usize) {
        ALIAS_SEEN.set(block);
        self.aliased.insert(block);
    }

    fn unalias(&self, block: usize) {
        if self.aliased.remove(block) {
            ALIAS_SEEN.clear(block);
        }
    }
}

static GUARDS: RwLock<Guards> = RwLock::new(Guards {
    protected: Blocks::armed(),
    clean: Blocks::mirrored(&CLEAN_BITS),
    absent: Blocks::new(),
    held: Blocks::mirrored(&HELD_BITS),
    foreign: BTreeSet::new(),
    kernel: Vec::new(),
    changing: Vec::new(),
    aliased: Blocks::new(),
    opened: Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())),
});

/// (coder G) Runs `f` holding the guards' lock: no protection of theirs changes meanwhile.
pub(crate) fn with_guards_locked<T>(f: impl FnOnce() -> T) -> T {
    let _g = guards();
    f()
}

/// Local (`DILIH_GUARDS_SPIN=<microseconds>`): how long a taker of the guards' lock turns in
/// place before it sleeps (zero: not at all, as before).
fn guards_spin() -> std::time::Duration {
    static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    std::time::Duration::from_micros(*US.get_or_init(|| {
        std::env::var("DILIH_GUARDS_SPIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    }))
}

/// The guards' lock, when it was not free at once.
///
/// Local (`DILIH_GUARDS_SPIN=<microseconds>`, off unless given): the lock is held for tens of
/// microseconds (a change of protection) and a frame has some 800 takers, the title's threads in
/// write faults among them; a taker that sleeps is woken one at a time, each a scheduling round
/// (profile c5: 1,017 samples waiting for it against 460 inside it). It turns in place this long
/// before it sleeps.
fn guards_slow() -> std::sync::RwLockWriteGuard<'static, Guards> {
    let spin = guards_spin();
    if !spin.is_zero() {
        let until = std::time::Instant::now() + spin;
        loop {
            for _ in 0..64 {
                std::hint::spin_loop();
            }
            if let Ok(g) = GUARDS.try_write() {
                GUARDS_SPUN[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return g;
            }
            if std::time::Instant::now() >= until {
                break;
            }
        }
        GUARDS_SPUN[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    GUARDS.write().unwrap_or_else(|e| e.into_inner())
}

/// (`DILIH_GUARDS_SPIN`) Since the start: takes that got the lock while turning, and those
/// that slept after all.
pub(crate) static GUARDS_SPUN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[track_caller]
fn guards() -> GuardsHeld {
    #[cfg(feature = "diagnostics")]
    let at = std::panic::Location::caller();
    let g = match GUARDS.try_write() {
        Ok(g) => g,
        Err(_) => waited(3, guards_slow),
    };
    #[cfg(feature = "diagnostics")]
    let g = GuardsHeld { g, at, since: crate::copystep::held_meter().then(std::time::Instant::now) };
    // What write faults opened without the lock, into the notes before anything looks at them.
    settle(&g);
    g
}

/// (Coder W, diagnostics) The guards' lock as held, timed from the take to the release, by
/// the code that took it ([`crate::copystep::guards_held`]).
#[cfg(feature = "diagnostics")]
struct GuardsHeld {
    g: std::sync::RwLockWriteGuard<'static, Guards>,
    at: &'static std::panic::Location<'static>,
    since: Option<std::time::Instant>,
}

#[cfg(not(feature = "diagnostics"))]
type GuardsHeld = std::sync::RwLockWriteGuard<'static, Guards>;

#[cfg(feature = "diagnostics")]
impl std::ops::Deref for GuardsHeld {
    type Target = Guards;
    fn deref(&self) -> &Guards {
        &self.g
    }
}

#[cfg(feature = "diagnostics")]
impl std::ops::DerefMut for GuardsHeld {
    fn deref_mut(&mut self) -> &mut Guards {
        &mut self.g
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for GuardsHeld {
    fn drop(&mut self) {
        if let Some(since) = self.since {
            crate::copystep::guards_held(self.at, since.elapsed().as_nanos() as u64);
        }
    }
}

/// The 4 KiB pages of title memory that what shaders wrote was put into,
/// and the frame it last was: in pieces made when first needed and never let
/// go. Some 20,000 pages a frame are noted by the relay and the landing
/// threads: in a map behind one lock that was 309 waits for it and 280 looks
/// at its table in the 40 s of a profile, as many as all else of the landings'
/// notes (run faults-5).
struct Landed([std::sync::atomic::AtomicPtr<LandedPiece>; Landed::PIECES]);

/// Of 256 MiB: the frame (its low 31 bits and one), 0 for never.
type LandedPiece = [std::sync::atomic::AtomicU32; Landed::PAGES];

impl Landed {
    const PAGES: usize = 1 << 16;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 19;

    fn stamp(frame: u64) -> u32 {
        (frame as u32 & 0x7fff_ffff) + 1
    }

    fn note(&self, page: usize, frame: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<LandedPiece> = Box::new([const { std::sync::atomic::AtomicU32::new(0) }; Landed::PAGES]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    // SAFETY: made just now, and another thread's is there.
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        // SAFETY: a piece, which is never freed.
        let at = unsafe { &(&*piece)[page % Landed::PAGES] };
        let stamp = Landed::stamp(frame);
        // (Most are noted several times a frame: no write then.)
        if at.load(Relaxed) != stamp {
            at.store(stamp, Relaxed);
        }
    }

    /// Whether `page` was noted in a frame from `since` on, up to `now`.
    fn since(&self, page: usize, since: u64, now: u64) -> bool {
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return false;
        };
        // SAFETY: null, or a piece, which is never freed.
        let Some(piece) = (unsafe { place.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
            return false;
        };
        let stamp = piece[page % Landed::PAGES].load(std::sync::atomic::Ordering::Relaxed);
        stamp != 0 && u64::from(Landed::stamp(now).wrapping_sub(stamp) & 0x7fff_ffff) <= now.saturating_sub(since)
    }
}

static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);

/// A page's number, spread.
#[derive(Default)]
struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// What shaders wrote is about to go into title memory at `[at, at + len)`.
pub(crate) fn landing(at: usize, len: usize) {
    crate::pagekinds::ours(crate::pagekinds::Ours::Landing, at, len);
    // (Coder J) In flight until the caller's `knownwrites::landed` (the bytes are in).
    crate::knownwrites::landing(at, len);
    crate::lockmeter::note(crate::lockmeter::Source::Landing, at, len);
    // (`DILIH_COLD_WW`) Where the card's bytes land is asked about again.
    cold::touched(at, len);
    {
        let frame = crate::frame::current();
        let (first, last) = (at / KERNEL_PAGE, (at + len.max(1) - 1) / KERNEL_PAGE);
        (first..=last).for_each(|page| LANDED.note(page, frame));
        for (block, others) in elsewhere(at, len) {
            let block = block / KERNEL_PAGE;
            let here = first.max(block)..=last.min(block + BLOCK / KERNEL_PAGE - 1);
            for other in others {
                here.clone().for_each(|page| LANDED.note(page - block + other / KERNEL_PAGE, frame));
            }
        }
    }
    writing(at, len);
}


/// What shaders wrote went into title memory through another view of the
/// same pages (`crate::inplace::beside`): `pages` (of 4 KiB, by number)
/// hold some of it, all of them in `spans` (address, bytes).
///
/// Nothing faulted and no guard was opened. A guarded block stays read-only,
/// clean, and known by its bit ([`PUBLISHED`]), all of which say that the
/// title wrote nothing there: our write is an entry of the journal, which
/// every answer about the block comes from, the quick ones and the guards'
/// alike (a block whose guard is off they report anyway). So neither the
/// guards' lock nor a protection is touched here, or by the next refresh.
/// Noted after the bytes are in, never before: a copy that read the block
/// before they were did so with the number of an asking made before that,
/// which is under the one given here, and takes it again; noted before, a
/// copy could read the older bytes with a number above the note's.
///
/// Returns the note's number, and for each 64 KiB block noted the number of
/// the block's last write before (0: none is known).
pub(crate) fn landed_beside(pages: &[usize], spans: &[(usize, usize)]) -> (u64, Vec<(usize, u64)>) {
    for &(at, len) in spans {
        crate::pagekinds::ours(crate::pagekinds::Ours::Landing, at, len);
        crate::lockmeter::note(crate::lockmeter::Source::Landing, at, len);
    }
    let mut before = Vec::with_capacity(spans.len());
    let noted;
    // The same pages at other addresses: copies of the memory there have not
    // what was put in either.
    let elsewhere: Vec<(usize, Vec<usize>)> = spans.iter().flat_map(|&(at, len)| elsewhere(at, len)).collect();
    {
        let frame = crate::frame::current();
        for &page in pages {
            LANDED.note(page, frame);
        }
        for (block, others) in &elsewhere {
            let first = block / KERNEL_PAGE;
            for &page in pages.iter().filter(|&&page| (first..first + BLOCK / KERNEL_PAGE).contains(&page)) {
                others.iter().for_each(|other| LANDED.note(page - first + other / KERNEL_PAGE, frame));
            }
        }
    }
    {
        let mut j = journal_mut();
        let now = next_asking();
        noted = now;
        let mut blocks: Vec<(usize, u16)> = Vec::with_capacity(spans.len());
        for &page in pages {
            let (block, part) = (page / PARTS, 1u16 << (page % PARTS));
            match blocks.last_mut() {
                Some((last, parts)) if *last == block => *parts |= part,
                _ => blocks.push((block, part)),
            }
        }
        for (block, parts) in blocks {
            before.push((block, j.note(block, parts, now)));
        }
        for (_, others) in &elsewhere {
            for other in others {
                j.note(other / PAGE, WHOLE, now);
            }
        }
    }
    for &(at, len) in spans {
        // A placed texture there changes with no descriptor written.
        crate::descriptor::host::remapped(at, len);
    }
    for other in elsewhere.into_iter().flat_map(|(_, others)| others) {
        crate::descriptor::host::remapped(other, BLOCK);
    }
    (noted, before)
}

/// Whether every write of the title's to 64 KiB block `block` so far is in
/// the journal ([`PUBLISHED`]).
pub(crate) fn block_published(block: usize) -> bool {
    published(block * BLOCK, (block + 1) * BLOCK)
}

/// Whether shaders' writes went into a page of `[at, at + len)` in the last
/// `frames` frames.
pub(crate) fn landed_lately(at: usize, len: usize, frames: u64) -> bool {
    let now = crate::frame::current();
    (at / 4096..=(at + len.max(1) - 1) / 4096).any(|page| LANDED.since(page, now.saturating_sub(frames), now))
}

/// Whether every block of `[at, at + len)` is view memory written since a
/// host copy last took it: guarded then, and the guard is off. (Written by
/// the title, or by us putting a flight's shader writes into it, if not
/// beside the guard, [`landed_beside`].) Not for
/// blocks no copy ever took, which were never guarded: the caller's range
/// lies in a copy a flight was given, which took all of it. (Nor for blocks
/// read-only by way of another view of their page: whether they were written
/// since is not known.)
pub(crate) fn written_since_taken(at: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let g = guards();
    (at / BLOCK..=(at + len - 1) / BLOCK)
        .all(|b| !g.clean.contains(b) && !g.absent.contains(b) && !g.protected.contains(b))
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them. `None` if the memory is not a view.
fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    let _kinds = crate::pagekinds::Timed::new(crate::pagekinds::Work::GuardArm, start, end.saturating_sub(start));
    // (Blocks written through our view by the heap hooks are told first.)
    crate::heap_hooks::tell_watch();
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards" (run 58).
    // `DILIH_GUARD_ASK=1` asks every time, as before.
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let known = !*ASK.get_or_init(|| std::env::var_os("DILIH_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1) || {
            let g = guards_timed();
            g.protected.contains(first) || g.absent.contains(first)
        });
    let known = known || known_view(first) && {
        VIEW_KNOWN[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    };
    if !known && !is_view(start, end) {
        return None;
    }
    install();
    // (`DILIH_CLEAN_MIRROR`) Nothing written, mapped or new since the range was last taken, read
    // with no lock from the mirrors.
    if cleanmirror::mode() != cleanmirror::OFF && cleanmirror::clean(first, last) {
        #[cfg(feature = "diagnostics")]
        tally(3, 1);
        return Some(Vec::new());
    }
    // The holes that an ordinary commit may have filled, with no word of the
    // runtime's. Windows is asked with the lock not held (the range is, no
    // other thread asks about it: `ASKING`); what the runtime tells meanwhile
    // takes the block out of the set, and it is looked at as any other.
    let unsure: Vec<usize> = {
        let g = guards_timed();
        if g.clean.all(first, last) && !BESIDE.any(first, last) && !loose_unsettled(first, last) && !guardsfast::any(first, last) {
            // Nothing written, mapped or new since the range was last taken.
            #[cfg(feature = "diagnostics")]
            tally(3, 1);
            return Some(Vec::new());
        }
        g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect()
    };
    let mut came: Vec<(usize, bool)> = Vec::new();
    let mut uncommitted_until = first;
    for block in unsure {
        // One question for the blocks of a region.
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block >= uncommitted_until {
            // The hole may have been given up, and its address be the
            // title's heap's, or code's, now: not ours to guard.
            came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
        }
    }
    let rest = rest();
    // (`DILIH_GUARDS_FAST`) Protections noted under the lock, changed after it (dropped after `g`).
    let fast = guardsfast::mode();
    let mut arming = guardsfast::Arming::new(fast);
    let mut g = guards_timed();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    // The range's blocks that are neither clean nor known to be holes. A
    // frame asks about some 10 GB of view memory, 150,000 blocks, nearly all
    // clean.
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        // (Blocks being opened loose, and the other views of their pages, are written whatever
        // the notes say: `LOOSE`.)
        // (`DILIH_GUARDS_FAST`) And blocks another asking is arming or fixing.
        let loose = LOOSE.word(word) | LOOSE_TOLD.word(word) | guardsfast::unsure(word);
        let known = (g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word)) & !loose;
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    // (Local, `DILIH_ARM_SPAN`) Runs waiting to be made read-only in one call.
    let span_gap = if fast != guardsfast::OFF { 0 } else { arm_span() };
    let mut span: Vec<(usize, usize)> = Vec::new();
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            run = None;
            span.push((from, to));
            // The blocks between are read-only by our hand and clean, and the
            // next was guarded before (view memory of the title's data): one
            // call for both runs and what lies between.
            let joined = span_gap != 0
                && block - to <= span_gap
                && span.len() < 64
                && known_view(block)
                && (to..block).all(|b| g.protected.contains(b) && g.clean.contains(b) && !BESIDE.any(b, b + 1));
            if !joined {
                protect_runs(&mut g, &mut span, &mut arming);
                // Faults of the title's wait for the lock: each block is done on
                // its own, and looked at anew below.
                drop(g);
                // (`DILIH_GUARDS_FAST`) No claim held while the lock is waited for.
                arming.flush();
                g = guards_timed();
            }
        }
        // Opened loose by a fault, or another view of such a block's page, and not settled
        // yet: told as written, and left as it is (`LOOSE`; its `BESIDE` bit stays for the
        // asking after the settling).
        if loose_unsettled(block, block + 1) {
            span.extend(run.take());
            protect_runs(&mut g, &mut span, &mut arming);
            continue;
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            // Read-only by way of another view of its page, or not clean
            // because one could not be made so. (Or clean, and bytes were put
            // in beside the guard: it stays.)
            span.extend(run.take());
            protect_runs(&mut g, &mut span, &mut arming);
            if g.clean.contains(block) {
                continue;
            }
            if cover(&mut g, block, block + 1) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else {
            span.extend(run.take());
            protect_runs(&mut g, &mut span, &mut arming);
        }
    }
    span.extend(run);
    protect_runs(&mut g, &mut span, &mut arming);
    drop(g);
    arming.flush();
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    Some(written)
}

/// [`protect_span`] in [`guard`]; with `DILIH_GUARDS_FAST`, run by run, noted now and changed
/// when `arming` is flushed ([`guardsfast::arm`]).
fn protect_runs(g: &mut Guards, span: &mut Vec<(usize, usize)>, arming: &mut guardsfast::Arming) {
    if !arming.on() {
        return protect_span(g, span);
    }
    for (from, to) in span.drain(..) {
        guardsfast::arm(g, from, to, arming);
    }
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (run 54: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
/// `DILIH_GUARD_HOLES=0` looks at the first address only, as before.
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| std::env::var_os("DILIH_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours), or
        // the answer as it was before.
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent. The same physical pages
/// at every other view of them are made read-only too: a write through
/// one of those is this memory written, and only a fault can say so.
/// `DILIH_VIEW_GUARD=0` leaves the other views as they are, as before.
fn protect(g: &mut Guards, from: usize, to: usize) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to);
}

/// (Local, `DILIH_ARM_SPAN=<blocks>`, off unless given; needs `DILIH_VIEW_KNOWN=1`) How
/// many blocks, read-only by our hand and clean, may lie between two runs of written blocks
/// that [`guard`] makes read-only in one call.
///
/// A change of protection is some 28 microseconds here whatever its size (the other
/// processors are told to forget the pages), and a frame has some 210 of them, all under the
/// guards' lock, which the submitting thread and the title's faults wait for (run y4: 5.9 ms
/// a frame changing protections, 4.2 ms waiting). The title's writes lie close together: two
/// runs with a few guarded blocks between them are one call over all of it, which changes
/// nothing for the blocks between (read-only already).
fn arm_span() -> usize {
    // One change over guarded blocks makes read-only again a block a fault may be opening loose
    // at that moment (`fault_unlocked`): not while that may happen.
    if loose_possible() {
        return 0;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_ARM_SPAN") {
        return if on { 16 } else { 0 };
    }
    static GAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| std::env::var("DILIH_ARM_SPAN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// (`DILIH_ARM_SPAN`) Since the start: calls that made several runs read-only at once, the
/// runs they held, and such calls that failed (the runs then done one by one).
pub(crate) static ARM_SPANS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`protect`] for the runs of `span` (in order; what lies between them is read-only by our
/// hand already, and every run but the first was guarded before): one change of protection
/// over all of it, or run by run where that is refused. Leaves `span` empty.
fn protect_span(g: &mut Guards, span: &mut Vec<(usize, usize)>) {
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    if span.len() >= 2 {
        let (from, to) = (span[0].0, span[span.len() - 1].1);
        if !soft_any(from * BLOCK, (to - from) * BLOCK) {
            // Ahead of the protection (`PROTECTED`).
            for &(a, b) in span.iter() {
                (a..b).for_each(|block| PROTECTED.set(block));
            }
            let mut old = 0;
            #[cfg(feature = "diagnostics")]
            let started = std::time::Instant::now();
            // SAFETY: title view memory; only its protection changes.
            let done = unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READONLY, &mut old) } != 0;
            #[cfg(feature = "diagnostics")]
            {
                tally(5, span.iter().map(|r| (r.1 - r.0) as u64).sum());
                tally(8, started.elapsed().as_nanos() as u64);
            }
            if done && ours_to_guard(old) {
                ARM_SPANS[0].fetch_add(1, Relaxed);
                ARM_SPANS[1].fetch_add(span.len() as u64, Relaxed);
                for (a, b) in span.drain(..) {
                    #[cfg(feature = "diagnostics")]
                    crate::faultbook::note(crate::faultbook::What::Taken, a, b, 0);
                    g.protected.insert_all(a..b);
                    g.clean.insert_all(a..b);
                    (a..b).for_each(|block| VIEWED.set(block));
                    cover(g, a, b);
                }
                return;
            }
            ARM_SPANS[2].fetch_add(1, Relaxed);
            if done {
                // The first run is not for us to guard: as it was. (The others were guarded
                // before, and are done below.)
                let (a, b) = span[0];
                // SAFETY: as above.
                unsafe { VirtualProtect((a * BLOCK) as *const _, (b - a) * BLOCK, old, &mut old) };
                (a..b).for_each(|block| PROTECTED.clear(block));
                span.remove(0);
            }
        }
    }
    for (a, b) in span.drain(..) {
        protect(g, a, b);
    }
}

/// Views of one page past which its views are not guarded together.
pub(crate) const MANY_VIEWS: usize = 64;

/// Whether all the views of a guarded page are guarded together
/// (`DILIH_VIEW_GUARD`).
pub(crate) fn view_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_VIEW_GUARD").is_none_or(|v| v != "0"))
}

/// Diagnostics: blocks guarded together with their other views, blocks
/// opened because another view of theirs was written, and blocks opened
/// because a view of theirs was mapped; since the start.
#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the blocks `[from, to)`, which are read-only by our hand where they
/// can be: every other view of their pages is made read-only too. Where one
/// cannot be (the kernel writes through it now, or the runtime is changing
/// it), a write through it would not be seen: that block is not clean, and
/// told as written at every asking, until it can. Whether all are covered.
fn cover(g: &mut Guards, from: usize, to: usize) -> bool {
    let runs = runs_joined();
    let mut all = true;
    // (`DILIH_PROTECT_RUNS`) Guarded blocks and their other views that wait for the calls below.
    let mut waiting: Vec<(usize, Vec<usize>)> = Vec::new();
    for (page, others) in elsewhere(from * BLOCK, (to - from) * BLOCK) {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue; // not there, or not ours to guard
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.alias(block);
        let mut covered = true;
        let mut wait = Vec::new();
        for other in others {
            if !runs {
                covered &= protect_alias(g, other / BLOCK);
                continue;
            }
            match alias_ready(g, other / BLOCK) {
                Some(done) => covered &= done,
                None => wait.push(other / BLOCK),
            }
        }
        if !covered {
            all = false;
            g.clean.remove(block);
        }
        if !wait.is_empty() {
            waiting.push((block, wait));
        }
    }
    if waiting.is_empty() {
        return all;
    }
    // shortcut: a block of `[from, to)` that `protect_here` left out yet is another view of one
    // here is guarded below without its own other views (block by block it would get them);
    // unlikely, as the same call refused it there. Upgrade: a second pass over such blocks.
    let mut blocks: Vec<usize> = waiting.iter().flat_map(|(_, wait)| wait.iter().copied()).collect();
    blocks.sort_unstable();
    blocks.dedup();
    // Ahead of the protection, as in `alias_call` (which a block done one by one goes through).
    blocks.iter().for_each(|&block| PROTECTED.set(block));
    #[cfg(feature = "diagnostics")]
    let mut taken = 0;
    let _ns = by_runs(&blocks, windows_sys::Win32::System::Memory::PAGE_READONLY, &PROTECT_RUNS[..3], &mut |block, done| {
        if done {
            alias_taken(g, block);
            #[cfg(feature = "diagnostics")]
            {
                taken += 1;
            }
        } else {
            alias_call(g, block);
        }
    });
    #[cfg(feature = "diagnostics")]
    {
        tally(5, taken);
        tally(8, _ns);
    }
    for (block, wait) in waiting {
        if !wait.iter().all(|&other| g.protected.contains(other)) {
            all = false;
            g.clean.remove(block);
        }
    }
    all
}

/// (`DILIH_PROTECT_RUNS=1`, off unless given, read once) [`cover`] and [`unguard`] change the
/// protection of a run of adjacent blocks in one call, not block by block. AO288: some 400 calls a
/// frame on camera pans, each holding the process's address-space lock (2.6 ms a frame in the
/// kernel; `cover` 53 %, `unguard` 22 %). Only blocks chosen one by one are joined, never across
/// a block that is not (a fault may be opening that one loose meanwhile), so it works with
/// `DILIH_FAULT_UNLOCKED`, which `DILIH_ARM_SPAN` cannot.
fn runs_joined() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_PROTECT_RUNS"))
}

/// (`DILIH_PROTECT_RUNS`) Since the last frame line, for [`cover`] then [`unguard`]: calls, blocks
/// in them, runs of several blocks refused (then block by block).
pub(crate) static PROTECT_RUNS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// `blocks` (sorted, no repeats) as runs `[from, to)` of adjacent blocks.
fn block_runs(blocks: &[usize]) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &block in blocks {
        match runs.last_mut() {
            Some(run) if run.1 == block => run.1 += 1,
            _ => runs.push((block, block + 1)),
        }
    }
    runs
}

/// Gives each run of `blocks` (sorted, no repeats) protection `new` in one call, then tells
/// `each` of every block whether that was done (`true`) or the block is to be done alone
/// (`false`): a single block, or a run whose call was refused or that was not read-only or
/// read-write (its first block given back what it had, as [`protect_here`] does; the others'
/// earlier protection is not known). Counts into `n` as [`PROTECT_RUNS`]; nanoseconds in its calls.
fn by_runs(blocks: &[usize], new: u32, n: &[std::sync::atomic::AtomicU64], each: &mut dyn FnMut(usize, bool)) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut ns = 0;
    for (from, to) in block_runs(blocks) {
        n[0].fetch_add(1, Relaxed);
        n[1].fetch_add((to - from) as u64, Relaxed);
        if to - from == 1 {
            each(from, false);
            continue;
        }
        let started = std::time::Instant::now();
        let mut old = 0;
        // SAFETY: title view memory; only its protection changes.
        let done = unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, new, &mut old) } != 0;
        let fits = done && ours_to_guard(old);
        if done && !fits {
            // SAFETY: as above, as it was.
            unsafe { VirtualProtect((from * BLOCK) as *const _, BLOCK, old, &mut old) };
        }
        ns += started.elapsed().as_nanos() as u64;
        if !fits {
            n[2].fetch_add(1, Relaxed);
        }
        (from..to).for_each(|block| each(block, fits));
    }
    ns
}

#[cfg(test)]
mod protect_runs_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
        VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
    };

    fn protection(block: usize) -> u32 {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        assert_ne!(unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) }, 0);
        info.Protect
    }

    /// `blocks` blocks reserved, the first `committed` of them committed read-write; the first block.
    fn blocks(blocks: usize, committed: usize) -> usize {
        // SAFETY: fresh memory of ours (allocations start on 64 KiB, a block's size at most).
        let p = unsafe { VirtualAlloc(std::ptr::null(), blocks * BLOCK, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        // SAFETY: as above.
        assert_ne!(unsafe { VirtualAlloc(p as *const _, committed * BLOCK, MEM_COMMIT, PAGE_READWRITE) } as usize, 0);
        assert_eq!(p % BLOCK, 0);
        p / BLOCK
    }

    fn free(first: usize) {
        // SAFETY: the reservation of `blocks`.
        unsafe { VirtualFree((first * BLOCK) as *mut _, 0, MEM_RELEASE) };
    }

    /// `by_runs` over `set`: what `each` was told, and the counts.
    fn run(set: &[usize], new: u32) -> (Vec<(usize, bool)>, [u64; 3]) {
        let n = [const { AtomicU64::new(0) }; 3];
        let mut told = Vec::new();
        by_runs(set, new, &n, &mut |block, done| told.push((block, done)));
        (told, n.map(|n| n.load(Relaxed)))
    }

    #[test]
    fn runs_join_adjacent_blocks_and_split_at_gaps() {
        assert_eq!(block_runs(&[1, 2, 3, 7, 9, 10]), [(1, 4), (7, 8), (9, 11)]);
        assert_eq!(block_runs(&[5]), [(5, 6)]);
        assert!(block_runs(&[]).is_empty());
    }

    #[test]
    fn runs_change_only_the_chosen_blocks() {
        let b = blocks(6, 6);
        let set = [b, b + 1, b + 3, b + 4];
        let (told, n) = run(&set, PAGE_READONLY);
        assert_eq!(told, set.map(|block| (block, true)));
        assert_eq!(n, [2, 4, 0]);
        let got: Vec<u32> = (b..b + 6).map(protection).collect();
        assert_eq!(got, [PAGE_READONLY, PAGE_READONLY, PAGE_READWRITE, PAGE_READONLY, PAGE_READONLY, PAGE_READWRITE]);
        // A block alone is left to the caller, no call made.
        let (told, n) = run(&[b + 2], PAGE_READONLY);
        assert_eq!((told, n), (vec![(b + 2, false)], [1, 1, 0]));
        assert_eq!(protection(b + 2), PAGE_READWRITE);
        let (told, _) = run(&set, PAGE_READWRITE);
        assert!(told.iter().all(|t| t.1));
        assert!((b..b + 6).all(|block| protection(block) == PAGE_READWRITE));
        free(b);
    }

    #[test]
    fn runs_fall_back_block_by_block() {
        // Refused: the second block is not committed. Nothing changes.
        let b = blocks(2, 1);
        let (told, n) = run(&[b, b + 1], PAGE_READONLY);
        assert_eq!((told, n), (vec![(b, false), (b + 1, false)], [1, 2, 1]));
        assert_eq!(protection(b), PAGE_READWRITE);
        free(b);
        // Not ours at its start: that block gets its protection back.
        let b = blocks(2, 2);
        let mut old = 0;
        // SAFETY: our own memory.
        assert_ne!(unsafe { VirtualProtect((b * BLOCK) as *const _, BLOCK, PAGE_NOACCESS, &mut old) }, 0);
        let (told, n) = run(&[b, b + 1], PAGE_READONLY);
        assert_eq!((told, n), (vec![(b, false), (b + 1, false)], [1, 2, 1]));
        assert_eq!(protection(b), PAGE_NOACCESS);
        free(b);
    }
}

/// Makes `block` read-only: another view of a page a copy is about to take
/// through its own, so that a write through this one faults too. It is not
/// noted clean: the copies of title memory at this view have not taken the
/// page ([`guard`] tells such a block as written, then notes it clean).
/// One that is clean stays so: had the page been written since its copies
/// took it, [`open`] would have opened it. Whether it is read-only now.
fn protect_alias(g: &mut Guards, block: usize) -> bool {
    alias_ready(g, block).unwrap_or_else(|| alias_call(g, block))
}

/// [`protect_alias`]'s looks: its answer, or `None` where the change of protection is to be made.
fn alias_ready(g: &mut Guards, block: usize) -> Option<bool> {
    g.alias(block);
    // (After its `ALIAS_SEEN` bit: a fault opening it loose that did not see that bit is seen
    // here.) Being opened loose: writable, whatever the notes say, as a resting block.
    if loose_unsettled(block, block + 1) {
        return Some(false);
    }
    if g.protected.contains(block) {
        return Some(true);
    }
    if g.left_alone(block) {
        return Some(false);
    }
    // (V2, `DILIH_SOFT_VIEWS`) A view in the runtime's books alone: nothing
    // writes through it before it is made real, read-only then since it is
    // held here (made real under this lock, or read-only without it). Guarded
    // in the books, with no call (the host has a placeholder there and would
    // refuse, and the guarded view beside it would never be clean).
    if soft_any(block * BLOCK, BLOCK) {
        PROTECTED.set(block);
        g.protected.insert(block);
        soft_count(SN_GUARD_ALIAS, 1);
        return Some(true);
    }
    if g.rests(block, rest()) {
        return Some(false);
    }
    None
}

/// [`protect_alias`]'s change of protection, its looks passed.
fn alias_call(g: &mut Guards, block: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    // Ahead of the protection.
    PROTECTED.set(block);
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(5, 1);
        tally(8, started.elapsed().as_nanos() as u64);
    }
    if done && ours_to_guard(old) {
        alias_taken(g, block);
        return true;
    }
    if done {
        // Not for us to guard: as it was.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
    }
    PROTECTED.clear(block);
    false
}

/// Notes other view `block` made read-only by our hand.
fn alias_taken(g: &mut Guards, block: usize) {
    g.protected.insert(block);
    if view_known() {
        VIEWED.set(block);
    }
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
}

/// [`protect`] for one range, without the other views of its pages.
fn protect_here(g: &mut Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !ours_to_guard(old) {
            // What is there is not for us to guard (code, or memory the
            // title protects itself): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(5, (to - from) as u64);
            tally(8, started.elapsed().as_nanos() as u64);
        }
        done
    };
    let note = |g: &mut Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
        if view_known() {
            (from..to).for_each(|block| VIEWED.set(block));
        }
    };
    // Ahead of the protection (`PROTECTED`).
    (from..to).for_each(|block| PROTECTED.set(block));
    // (V2, `DILIH_SOFT_VIEWS`) Views in the runtime's books alone are
    // guarded there (as in [`protect_alias`]); the runs between them as before.
    if soft_any(from * BLOCK, (to - from) * BLOCK) {
        let mut at = from;
        while at < to {
            match soft_next(at, to) {
                Some(soft) if soft == at => {
                    note(g, at, at + 1);
                    soft_count(SN_GUARD_HERE, 1);
                    at += 1;
                }
                next => {
                    let end = next.unwrap_or(to);
                    protect_plain(g, at, end, &set, &note);
                    at = end;
                }
            }
        }
        return;
    }
    protect_plain(g, from, to, &set, &note);
}

/// [`protect_here`] of blocks none of which is in the runtime's books alone.
fn protect_plain(
    g: &mut Guards,
    from: usize,
    to: usize,
    set: &dyn Fn(usize, usize) -> bool,
    note: &dyn Fn(&mut Guards, usize, usize),
) {
    if set(from, to) {
        note(g, from, to);
        return;
    }
    let mut uncommitted_until = from;
    for block in from..to {
        // (Not one question a block of a region that is not there.)
        if block >= uncommitted_until && set(block, block + 1) {
            note(g, block, block + 1);
            continue;
        }
        PROTECTED.clear(block);
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block < uncommitted_until {
            g.absent.insert(block);
            if known_holes() && placeholder(block) {
                g.held.insert(block);
            }
        }
    }
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; how many there were. The same physical pages at
/// every other view of them are written by that too (the write that faulted,
/// or is ours, `crate::host::copy_mapped`, goes through one view): they are
/// clean no longer, whether they are opened as well ([`open_one_view`]) or
/// not.
fn open(g: &Guards, start: usize, end: usize) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        let marks = remap_marks() != 0;
        for block in aliased {
            g.unalias(block);
            for other in crate::inplace::pages_of(block * BLOCK) {
                // (C3) `DILIH_REMAP_MARKS`: the page is written through one
                // of its views (a fault, our write, the kernel's): a placed
                // texture at any of its views changed with nothing else to
                // tell of it (textures picked by index are not guarded
                // themselves). Its slots are looked at by the next texture
                // pass, as for a mapping (`descriptor::host::remapped`:
                // locks one mutex of its own and calls nothing).
                if marks {
                    crate::descriptor::host::marked(other & !(BLOCK - 1), BLOCK);
                    REMAP_MARKED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                let other = other / BLOCK;
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    PUBLISHED.clear(other);
                    continue;
                }
                g.unalias(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

/// (C3, `DILIH_REMAP_METER=1`, the runtime's meter in xmem) Our notes of a
/// change of mapping, every thread, in ns since [`remap_notes_take`]: the
/// guards, views, descriptor and in-place records the runtime's hooks update
/// (`title_memory_unmapping`, `_remapped`, `_splitting`, `_view`, the
/// exact-unmap hook).
static NOTES_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) struct NotesTimed(Option<std::time::Instant>);

impl NotesTimed {
    pub(crate) fn new() -> NotesTimed {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let on = *ON.get_or_init(|| std::env::var("DILIH_REMAP_METER").is_ok_and(|v| v.trim() == "1"));
        NotesTimed(on.then(std::time::Instant::now))
    }
}

impl Drop for NotesTimed {
    fn drop(&mut self) {
        if let Some(t) = self.0 {
            NOTES_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// [`NOTES_NS`] since the last call.
pub fn remap_notes_take() -> u64 {
    NOTES_NS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// (C3, item 1b) `DILIH_REMAP_MARKS`, default off. Why "a texture picked
/// by index changed after its upload with nothing to tell of it": such a
/// texture is uploaded once with no write-watch asking and no guard
/// (`DILIH_TEXTURE_ONCE`), and the title writes its pages through another
/// view (the warning's `blocks_shown_elsewhere`). A guarded block whose page
/// is shown elsewhere is guarded together with its other views ([`cover`]);
/// a write through any of them faults and [`open`]s them all, but nothing
/// told the texture pass. `=1`: [`open`] marks every view of such a page for
/// the next texture pass (`descriptor::host::remapped`), so the texture is
/// uploaded again at once instead of found changed by the recheck frames
/// later. `=guard`: also, after the upload of a texture picked by index whose
/// pages are shown elsewhere, its memory is guarded (with those views), so a
/// write through any view is told even where nothing else guards them.
/// Counter: "remap marks" in the texture-pass line ([`remap_marks_line`]).
pub(crate) fn remap_marks() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DILIH_REMAP_MARKS").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("guard") => 3,
        _ => 0,
    })
}

/// Since the last line: pages marked by [`open`]; textures guarded after
/// their upload (`=guard`); of those, ones whose guarding failed in part.
pub(crate) static REMAP_MARKED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// `DILIH_REMAP_MARKS=guard`: guards title memory `[at, at + len)` of a
/// texture picked by index just uploaded, if any of its pages is shown at
/// another address too. Called without the heap's locks being needed by
/// anything the guards' lock holder takes ([`open`] takes only the views'
/// and the remapped ranges' locks).
pub(crate) fn guard_shown_elsewhere(at: usize, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    if remap_marks() & 2 == 0 || len == 0 {
        return;
    }
    if crate::inplace::shown_elsewhere(at & !(BLOCK - 1), at.saturating_add(len)).is_empty() {
        return;
    }
    REMAP_MARKED[1].fetch_add(1, Relaxed);
    if writes(at, at.saturating_add(len), true).is_none() {
        REMAP_MARKED[2].fetch_add(1, Relaxed);
    }
}

/// The "remap marks" line, every five seconds while the switch is on.
pub(crate) fn remap_marks_line() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LINE_MS: AtomicU64 = AtomicU64::new(0);
    if remap_marks() == 0 {
        return;
    }
    let now = crate::host::now_ms();
    let last = LINE_MS.load(Relaxed);
    if now < last + 5000 || LINE_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let n: Vec<u64> = REMAP_MARKED.iter().map(|n| n.swap(0, Relaxed)).collect();
    let s: Vec<u64> = crate::descriptor::host::MARKS.iter().map(|n| n.swap(0, Relaxed)).collect();
    tracing::info!(
        "remap marks (DILIH_REMAP_MARKS), last 5 s: {} pages of written views marked for the texture pass, slots under them {}, \
         of those uploaded before and made due {}; {} textures guarded after upload ({} not all guarded)",
        n[0],
        s[0],
        s[1],
        n[1],
        n[2]
    );
}

/// Gives write access back to `blocks`, guarded ones.
fn unguard(g: &Guards, blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // All of them before the first can be written: a write through one is a
    // write of the others' bytes.
    for &block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
    }
    let open = |block: usize| {
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe {
            if VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0
                && !ours_to_guard(old)
            {
                // Not what we left there: the address is other memory's
                // (code's, say), which keeps its protection.
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old);
            }
        }
    };
    if runs_joined() {
        let mut sorted = blocks.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        by_runs(&sorted, PAGE_READWRITE, &PROTECT_RUNS[3..], &mut |block, done| {
            if !done {
                open(block);
            }
            PROTECTED.clear(block);
        });
    } else {
        for &block in blocks {
            open(block);
            PROTECTED.clear(block);
        }
    }
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
    }
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks.
/// The runtime calls it (as `kernel_will_write`) before the title's kernel
/// reads into its own memory.
pub fn writing(at: usize, len: usize) {
    // (`DILIH_STREAM_FINALS`) A write of ours: nothing there is final.
    crate::finals::written(at, len);
    askahead::ours(at, len);
    // (`DILIH_COMMIT_ON_TOUCH`) Ours go through the kernel too.
    crate::lazy::commit(at, len);
    // (`DILIH_WC_HEAP_ON_DEMAND`, `DILIH_ALIAS_POOL_RESERVE`) As above.
    crate::wcdemand::commit_range(at, len);
    crate::aliaspool::commit_range(at, len);
    crate::rtarena::commit_range(at, len);
    crate::pagekinds::ours(crate::pagekinds::Ours::OurCopy, at, len);
    crate::pagekinds::known(crate::pagekinds::Known::Ours, at, len);
    crate::lockmeter::note(crate::lockmeter::Source::OurCopy, at, len);
    // The length is the title's (`fread`'s size times count, saturated).
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let g = guards_timed();
        let opened = open(&g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    // A placed texture there changes with no descriptor written.
    crate::descriptor::host::remapped(at, len);
}

/// The kernel writes title memory `[at, at + len)` until what this returns
/// is dropped ([`kernel_writing`]).
pub struct KernelWrite(usize, usize);

/// The runtime is about to have the kernel write title memory
/// `[at, at + len)` (a file read): its guarded blocks are opened, as by
/// [`writing`], and no refresh guards them again before what this returns is
/// dropped, at the end of that call. One that did would make the kernel's
/// write fail (the kernel does not fault into our handler): a read cut
/// short, which the title takes for what the file holds.
pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    // (`DILIH_STREAM_FINALS`) A write of ours: nothing there is final.
    crate::finals::written(at, len);
    // (`DILIH_COMMIT_ON_TOUCH`) A kernel write into memory not committed yet fails.
    crate::lazy::commit(at, len);
    // (`DILIH_WC_HEAP_ON_DEMAND`, `DILIH_ALIAS_POOL_RESERVE`) So does one into a block given back, or a pool page.
    crate::wcdemand::commit_range(at, len);
    crate::aliaspool::commit_range(at, len);
    crate::rtarena::commit_range(at, len);
    // (V2, `DILIH_SOFT_VIEWS`) The kernel's write does not fault into our
    // handler: views in the runtime's books alone there are made real first.
    soft_make_real(at, len, SOFT_BY_TITLE_CALL);
    soft_would_write(at, len);
    crate::pagekinds::ours(crate::pagekinds::Ours::KernelRead, at, len);
    // (coder G) A kernel write into a guard page fails: the load-read meter's go first.
    crate::loadmeter::kernel_writing(at, len);
    crate::lockmeter::note(crate::lockmeter::Source::KernelRead, at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    {
        let mut g = guards_timed();
        open(&g, at, at.saturating_add(len));
        if len != 0 {
            // Nothing known of them stands while they are left alone.
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    PUBLISHED.clear(block);
                }
            }
            g.kernel.push((first, last));
        }
    }
    crate::descriptor::host::remapped(at, len);
    KernelWrite(first, if len == 0 { first } else { last })
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        crate::pagekinds::ours(crate::pagekinds::Ours::KernelRead, self.0 * BLOCK, (self.1 - self.0) * BLOCK);
        // (coder K) After the kernel's write: copies that read before it take the pages again.
        crate::pagekinds::known(crate::pagekinds::Known::Ours, self.0 * BLOCK, (self.1 - self.0) * BLOCK);
        // (Coder H, F23 meter) The kernel's bytes are there now.
        crate::lockmeter::note(crate::lockmeter::Source::KernelRead, self.0 * BLOCK, (self.1 - self.0) * BLOCK);
        if self.0 == self.1 {
            return;
        }
        let mut g = guards();
        if let Some(i) = g.kernel.iter().position(|&r| r == (self.0, self.1)) {
            g.kernel.swap_remove(i);
        }
    }
}

/// What `DILIH_PAGE_WRITES` asks to be done with a write the guards do
/// not see once its bytes are there ([`title_memory_written`]), as bits:
/// 1, the guarded blocks under it are opened and count as written (host
/// copies of buffers and textures read through tables take them again);
/// 2, the placed textures picked by index that lie under it are due again;
/// 4, both also for reads to plain addresses when they have finished.
/// Unset or `guards`: bit 1 alone. `0`: nothing, counted only (the default
/// until run 199). `1`: bits 1 and 2. `slots`: bit 2 alone. `all`:
/// everything.
/// (Bit 1 by default: in every run 10,000 to 50,000 guarded blocks of host
/// copies lay under such writes and kept the bytes from before; runs 197
/// and 198 opened them, 9,766 and 10,796 blocks, with nothing worse for
/// it. Bit 2 makes texture slots due and is the one that flooded the
/// queue in an earlier form: still asked for by name.)
pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DILIH_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

/// Since the start: writes into physical pages through the runtime's own
/// views that landed at addresses the title has mapped (one for each run
/// of addresses); their bytes; guarded blocks that lay under them (host
/// copies that would otherwise keep the bytes from before); reads to
/// plain addresses that finished.
pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The bytes of a write the guards do not see are there: title memory
/// `[at, at + len)`. `pages`: DirectStorage wrote them into physical pages
/// through a view of the runtime's own, and this is an address where the
/// title has those pages mapped (no title address faulted, nothing was
/// mapped or unmapped; the shortcut this file's header names). Otherwise a
/// read to a plain address has finished, of which [`writing`] was told
/// before it began.
///
/// Here it is counted always and acted on as [`page_writes`] says. Called
/// without the runtime's page-table lock; takes the guards' lock, then,
/// alone, the lock of the ranges kept for the texture pass.
pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    crate::finals::written(at, len);
    crate::pagekinds::ours(if pages { crate::pagekinds::Ours::KernelPages } else { crate::pagekinds::Ours::KernelRead }, at, len);
    crate::lockmeter::note(if pages { crate::lockmeter::Source::KernelPages } else { crate::lockmeter::Source::KernelRead }, at, len);
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    // (coder K, `DILIH_GPU_ONLY=1`) The bytes are there: noted for the pages no tracking looks at.
    crate::pagekinds::known(crate::pagekinds::Known::Ours, at, len);
    let mode = page_writes();
    let end = at.saturating_add(len);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            return;
        }
    }
    {
        let g = guards();
        let guarded = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&g, at, end);
        }
    }
    // A placed texture there changed with no descriptor written.
    crate::descriptor::host::page_written(at, len);
}

/// The runtime mapped a view of the physical bytes `[offset, offset + len)`
/// of `section` (`crate::inplace::title_memory_view`): the view is
/// writable, so the same bytes guarded at another view must be checked
/// again - and are, the pages noted written, which also has the next check
/// guard the new view ([`cover`]).
pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    // (Coder J, `DILIH_KNOWN_WRITES`) A new writable view: every address
    // showing these bytes may change through it - a mapping change for all.
    if crate::knownwrites::on() {
        for (at, n) in crate::inplace::views_of_section(section, offset, len) {
            crate::knownwrites::note(crate::knownwrites::SRC_MAPPED, at, n);
        }
    }
    if !view_guard() {
        return;
    }
    let ranges = crate::inplace::views_of_section(section, offset, len);
    // (A block is noted in `PROTECTED` ahead of the look at its page's views
    // that did not find this one yet.)
    if !ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        return;
    }
    // All of them, once one is guarded: another may have been made clean
    // since that look, relying on those that are opened here. And all
    // together: none may be writable while another is clean (who asks about
    // that one by its bits takes no lock).
    let split = crate::mapsplit::start();
    let g = guards();
    crate::mapsplit::stop(crate::mapsplit::Step::GuardsWait, split);
    let _opening = crate::mapsplit::span(crate::mapsplit::Step::Protect);
    let blocks: Vec<usize> =
        ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
    #[cfg(feature = "diagnostics")]
    ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
    unguard(&g, &blocks);
}

/// The runtime is about to unmap a view of which it maps a part again at
/// once ([`title_memory_unmapping`] of all of it comes next): the title's
/// threads may write through that part before we are told of it
/// ([`views_mapped`]). What is guarded of its pages at other views is opened,
/// and not guarded again before the change is done ([`Remapping`]).
pub fn title_memory_splitting(at: usize, len: usize) {
    let _notes = NotesTimed::new();
    let _split = crate::mapsplit::notes();
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    // (Coder J, `DILIH_KNOWN_WRITES`) The view and every other address of its
    // pages are opened: a mapping change for all (run-146 spared two such pages).
    crate::knownwrites::note(crate::knownwrites::SRC_MAPPED, at, len);
    for &other in &others {
        crate::knownwrites::note(crate::knownwrites::SRC_MAPPED, other, BLOCK);
    }
    if others.is_empty() {
        return;
    }
    let split = crate::mapsplit::start();
    let mut g = guards();
    crate::mapsplit::stop(crate::mapsplit::Step::GuardsWait, split);
    let _opening = crate::mapsplit::span(crate::mapsplit::Step::Protect);
    // (The view itself too: the part that stays is read-only until then. And
    // all of them told as written before the first is writable.)
    for &other in &others {
        g.clean.remove(other / BLOCK);
        PUBLISHED.clear(other / BLOCK);
    }
    open(&g, at, at.saturating_add(len));
    for other in others {
        open(&g, other, other + BLOCK);
        if CHANGING.get().0 {
            CHANGING.set((true, true));
            g.changing.push((other / BLOCK, other / BLOCK + 1));
        }
    }
}

/// Held shared by a read of title memory in place, and alone by the runtime
/// while it changes what title memory shows.
///
/// The runtime does not change a mapping in one step. To unmap one page of
/// a view it unmaps the whole view and maps what stays again
/// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
/// call commits it (`map`, then `commit`). For that moment pages the title
/// never gave up are "reserved, never committed", and a thread reading
/// them in place takes an access violation: run 71 in `Layout::detile`,
/// run 74 in the hash before it, both under `Staging::refresh_now`, which
/// had asked whether the texture was all mapped and been told yes. Asking
/// cannot help; not changing the mapping while such a read is under way
/// does.
static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping(#[allow(dead_code)] Changing, std::time::Instant);

impl Drop for Remapping {
    fn drop(&mut self) {
        // From asking for the lock until it is let go (the frame log).
        crate::framelog::add(crate::framelog::T::RemapUs, self.1.elapsed().as_micros() as u64);
        #[cfg(feature = "diagnostics")]
        fine::line();
        // The change is done: what is there now may be guarded.
        if CHANGING.replace((false, false)).1 {
            let _letting_go = crate::mapsplit::span(crate::mapsplit::Step::LetGo);
            guards().changing.clear();
        }
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How often the runtime began or ended a change of what title memory
/// shows: odd while one is under way.
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// This thread holds [`Remapping`]; and put blocks in
    /// [`Guards::changing`].
    static CHANGING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// For [`again_after_change`]: to be asked before what may fail.
pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

/// `f` failed to read or write title memory, at some time since [`changes`]
/// said `since`. If the runtime changed a mapping in that time, the pages
/// may have been away for that moment only ([`MAPPING`]): again, when the
/// change is done. Whether `f` did it.
pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

/// Returns when the change of a mapping that is under way, if one is, is
/// over (or has been going on for 2 ms): pages it took away for its moment
/// are back. Another may have begun.
pub(crate) fn change_over() {
    let now = changes();
    if now.is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    while changes() == now && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
}

/// [`changes`], when no change is under way (or one has been for a second).
fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            return now;
        }
        // SAFETY: gives the processor to another thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

/// Faults of title threads that met a change of mapping and went on after
/// it ([`came_back`]).
static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A title thread's access to `at` (`write`: a write) faulted. Whether it
/// can be made now: if a change of mapping is under way, after it.
///
/// The console changes one page's mapping and no other's. Here the rest of
/// a view is unmapped and mapped again ([`MAPPING`]), and a title thread that
/// uses a page of it just then, which the title never gave up, faulted
/// ("reserved, never committed", or read-only for the moment between our
/// forgetting a guarded block and its unmapping). It waits here instead.
/// Memory that is not there with no change under way is not waited for.
fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        // (V2, `DILIH_SOFT_VIEWS`) Kept in the books again by the change
        // waited for: made real.
        if soft_make_real(at, 1, SOFT_BY_OUR_FAULT) {
            return true;
        }
        if !write {
            return readable_view(at);
        }
        // (A refresh may have guarded the page that came back.)
        open(&guards(), at, at + 1) != 0 || writable(at)
    };
    let before = changes();
    if there() || again_after_change(before, there) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Whether `at` is in a committed page of a view that can be read.
fn readable_view(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

/// Title memory that could not be written with what was to go there (what a
/// shader wrote, a title's copy): counted, and said at the 1st, 2nd, 4th, 8th
/// and so on. A page the title unmapped loses nothing by it; a page that is
/// there does.
pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, "title memory not written");
    }
}


/// The runtime is about to map, unmap or move physical pages of title
/// memory: until what it returns is dropped, no read of title memory in
/// place is under way and none begins ([`title_memory_reading`]). Taken
/// around the whole change, the unmapping and the mapping again.
pub fn title_memory_remapping() -> Remapping {
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    title_memory_remapping_in(&[(0, usize::MAX)])
}

/// [`title_memory_remapping`] for a change that touches title memory in
/// `ranges` (start, end) alone: with `DILIH_MAP_LOCK_FINE=1` reads in
/// place of other memory go on meanwhile ([`fine`]); without it, as
/// [`title_memory_remapping`]. Every address whose mapping the change takes
/// away or makes, even for a moment (the rest of a view unmapped and mapped
/// again), must be in `ranges`.
pub fn title_memory_remapping_in(ranges: &[(usize, usize)]) -> Remapping {
    // For the title's own threads ([`came_back`]): the runtime's calls come here directly.
    install();
    let asked = std::time::Instant::now();
    let changing = if fine::on() {
        Changing::Fine(fine::write(ranges))
    } else {
        Changing::Whole(MAPPING.write().unwrap_or_else(|e| e.into_inner()))
    };
    crate::framelog::add(crate::framelog::T::Remaps, 1);
    crate::framelog::add(crate::framelog::T::RemapWaitUs, asked.elapsed().as_micros() as u64);
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CHANGING.set((true, false));
    Remapping(changing, asked)
}

/// What a read of title memory in place holds ([`title_memory_reading`]).
pub struct Reading(#[allow(dead_code)] Read);

#[allow(dead_code)]
enum Read {
    Whole(std::sync::RwLockReadGuard<'static, ()>),
    Fine(fine::ReadGuard),
}

#[allow(dead_code)]
enum Changing {
    Whole(std::sync::RwLockWriteGuard<'static, ()>),
    Fine(fine::WriteGuard),
}

/// For reading title memory in place: until what it returns is dropped,
/// the runtime changes no mapping, so memory found mapped stays mapped.
/// Not to be taken twice by one thread, nor held across anything that
/// maps title memory.
pub fn title_memory_reading() -> Reading {
    title_memory_reading_in(0, usize::MAX)
}

/// [`title_memory_reading`] of `[at, at + len)` alone: with
/// `DILIH_MAP_LOCK_FINE=1` only a change of that memory is waited for.
pub fn title_memory_reading_in(at: usize, len: usize) -> Reading {
    if fine::on() {
        return Reading(Read::Fine(fine::read(at, at.saturating_add(len))));
    }
    if let Ok(guard) = MAPPING.try_read() {
        return Reading(Read::Whole(guard));
    }
    let waiting = std::time::Instant::now();
    let guard = MAPPING.read().unwrap_or_else(|e| e.into_inner());
    fine::waited(waiting);
    Reading(Read::Whole(guard))
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping (or waits to), for a caller that has another
/// way to read and would rather not wait.
pub fn title_memory_reading_now() -> Option<Reading> {
    title_memory_reading_now_in(0, usize::MAX)
}

/// [`title_memory_reading_now`] of `[at, at + len)` alone (see
/// [`title_memory_reading_in`]).
pub fn title_memory_reading_now_in(at: usize, len: usize) -> Option<Reading> {
    if fine::on() {
        return fine::try_read(at, at.saturating_add(len)).map(|g| Reading(Read::Fine(g)));
    }
    match MAPPING.try_read() {
        Ok(guard) => Some(Reading(Read::Whole(guard))),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(Read::Whole(e.into_inner()))),
        Err(std::sync::TryLockError::WouldBlock) => {
            fine::refused();
            None
        }
    }
}

/// (C3, item 2a) `DILIH_MAP_LOCK_FINE=1`, default off: the mapping lock by
/// range. Without it each of the title's mapping calls holds [`MAPPING`]
/// alone and no read of title memory in place runs anywhere meanwhile; with
/// it a reader waits only for a change that touches its own range.
///
/// Invariant (the guarantee of [`MAPPING`] for every reader of a range R):
/// while a reader of R holds its guard, no change of mapping of memory
/// overlapping R is under way. Proof: a reader enters ([`read`]) only when,
/// under [`State`]'s mutex, no writer whose ranges overlap R is announced,
/// and it is then listed in `readers` under the same mutex; a writer
/// ([`write`]) announces its ranges under that mutex first and starts its
/// change only when, under that mutex, no listed reader overlaps them. Both
/// checks and both entries are made under one mutex, so of a reader of R and
/// a writer of an overlapping W whichever is listed first is seen by the
/// other, which waits: they are never both past their checks. A writer is
/// announced from before its wait until its guard is dropped, so a reader
/// arriving meanwhile waits too (writers are not starved). Writers are one
/// at a time (`WRITER`), as with the lock: the count of changes stays odd
/// exactly while one is under way ([`changes`]), and the per-thread change
/// notes ([`CHANGING`]) are as before. Unranged readers and writers take the
/// whole address space, so they exclude exactly as the lock did.
pub(crate) mod fine {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Condvar, Mutex, MutexGuard};

    pub(crate) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("DILIH_MAP_LOCK_FINE").is_ok_and(|v| v.trim() == "1"))
    }

    struct State {
        /// The announced writer's ranges (start, end): waiting or changing.
        writer: Option<Vec<(usize, usize)>>,
        /// Readers in place now: their range, and a ticket to find them by.
        readers: Vec<(usize, usize, u64)>,
        next: u64,
    }

    static STATE: Mutex<State> = Mutex::new(State { writer: None, readers: Vec::new(), next: 1 });
    static MOVED: Condvar = Condvar::new();
    static WRITER: Mutex<()> = Mutex::new(());

    fn state() -> MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn overlaps(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
        ranges.iter().any(|&(a, b)| a < to && from < b)
    }

    pub(crate) struct ReadGuard(u64);

    impl Drop for ReadGuard {
        fn drop(&mut self) {
            let mut s = state();
            if let Some(i) = s.readers.iter().position(|r| r.2 == self.0) {
                s.readers.swap_remove(i);
            }
            if s.writer.is_some() {
                MOVED.notify_all();
            }
        }
    }

    pub(crate) struct WriteGuard(#[allow(dead_code)] MutexGuard<'static, ()>);

    impl Drop for WriteGuard {
        fn drop(&mut self) {
            state().writer = None;
            MOVED.notify_all();
            // (`WRITER` goes after this, with the field.)
        }
    }

    pub(crate) fn read(from: usize, to: usize) -> ReadGuard {
        let mut s = state();
        let mut waiting = None;
        while s.writer.as_deref().is_some_and(|w| overlaps(w, from, to)) {
            waiting.get_or_insert_with(std::time::Instant::now);
            s = MOVED.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        let ticket = s.next;
        s.next += 1;
        s.readers.push((from, to, ticket));
        drop(s);
        if let Some(waiting) = waiting {
            self::waited(waiting);
        } else {
            N[3].fetch_add(1, Relaxed);
        }
        ReadGuard(ticket)
    }

    pub(crate) fn try_read(from: usize, to: usize) -> Option<ReadGuard> {
        let mut s = state();
        if s.writer.as_deref().is_some_and(|w| overlaps(w, from, to)) {
            drop(s);
            refused();
            return None;
        }
        let ticket = s.next;
        s.next += 1;
        s.readers.push((from, to, ticket));
        N[3].fetch_add(1, Relaxed);
        Some(ReadGuard(ticket))
    }

    pub(crate) fn write(ranges: &[(usize, usize)]) -> WriteGuard {
        let one = WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = state();
        s.writer = Some(ranges.to_vec());
        let others = s.readers.iter().any(|r| !overlaps(ranges, r.0, r.1));
        while s.readers.iter().any(|r| overlaps(ranges, r.0, r.1)) {
            s = MOVED.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if others {
            N[5].fetch_add(1, Relaxed);
        }
        drop(s);
        N[6].fetch_add(1, Relaxed);
        WriteGuard(one)
    }

    /// Since the last line: reader waits, their µs, the longest; readers that
    /// did not wait; tries refused; changes made while readers of other
    /// memory went on (the fine lock's gain); changes.
    static N: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

    /// A reader waited from `since` until now.
    pub(crate) fn waited(since: std::time::Instant) {
        let us = since.elapsed().as_micros() as u64;
        N[0].fetch_add(1, Relaxed);
        N[1].fetch_add(us, Relaxed);
        N[2].fetch_max(us, Relaxed);
    }

    pub(crate) fn refused() {
        N[4].fetch_add(1, Relaxed);
    }

    /// The line every five seconds (with diagnostics, either way).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn line() {
        static LINE_MS: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let last = LINE_MS.load(Relaxed);
        if now < last + 5000 || LINE_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
            return;
        }
        let n: Vec<u64> = N.iter().map(|n| n.swap(0, Relaxed)).collect();
        tracing::info!(
            "mapping lock readers (DILIH_MAP_LOCK_FINE={}), last 5 s: {} waits {:.1} ms (longest {:.1} ms), {} without waiting, \
             {} tries refused; changes {}, {} of them with readers of other memory going on",
            u8::from(on()),
            n[0],
            n[1] as f64 / 1e3,
            n[2] as f64 / 1e3,
            n[3],
            n[4],
            n[6],
            n[5]
        );
    }
}

/// The runtime mapped title memory `[at, at + len)`: what it shows is new,
/// so it is no longer guarded (nor known unmapped), and read-write.
///
/// The view is there before we are told of it, and a copy's refresh on
/// another thread may have guarded its blocks in between (it finds blocks
/// it knew absent committed, and holds [`GUARDS`], which we wait for).
/// Forgetting such a block and leaving it read-only would make the title's
/// next write to it an access violation nobody takes (`on_write` finds it
/// neither guarded nor writable) and a kernel read into it fail, so the
/// write access is given back.
pub fn title_memory_remapped(at: usize, len: usize) {
    crate::finals::written(at, len);
    crate::pagekinds::ours(crate::pagekinds::Ours::Mapped, at, len);
    crate::pagekinds::known(crate::pagekinds::Known::Mapped, at, len);
    crate::lockmeter::note(crate::lockmeter::Source::Mapped, at, len);
    let _notes = NotesTimed::new();
    let _split = crate::mapsplit::notes();
    let _timed = crate::framelog::Timed::new(crate::framelog::T::RemapNotesNs);
    {
        let _tickets = crate::mapsplit::span(crate::mapsplit::Step::Texback);
        crate::texback::remapped(at, len);
    }
    // (`DILIH_STREAM_BOUND`) A texture whose memory was mapped anew ends no stream.
    crate::streambound::memory_gone(at, len);
    let g = title_memory_changed(at, len);
    let _opening = crate::mapsplit::span(crate::mapsplit::Step::Protect);
    open(&g, at, at.saturating_add(len));
}

/// The runtime is about to unmap title memory `[at, at + len)`: it is
/// nothing of ours any more. Its protection goes with it. Until the change
/// is done ([`Remapping`]) no refresh guards what is there: one that did
/// before the unmapping would leave the address guarded, clean and known by
/// its bits ([`PUBLISHED`]) with no view behind it.
pub fn title_memory_unmapping(at: usize, len: usize) {
    crate::finals::written(at, len);
    crate::pieces::released(at, len);
    // (`DILIH_STREAM_LINE`) Bytes the title unmapped.
    crate::streamlog::add(crate::streamlog::S::Unmaps, 1);
    crate::streamlog::add(crate::streamlog::S::UnmappedBytes, len as u64);
    // (`DILIH_BAKE_TRACE`) And when, page by page.
    crate::baketrace::unmapped(at, len);
    crate::pagekinds::ours(crate::pagekinds::Ours::Mapped, at, len);
    crate::pagekinds::known(crate::pagekinds::Known::Mapped, at, len);
    crate::loadmeter::unmapping(at, len);
    crate::lockmeter::note(crate::lockmeter::Source::Mapped, at, len);
    let _notes = NotesTimed::new();
    let _split = crate::mapsplit::notes();
    let _timed = crate::framelog::Timed::new(crate::framelog::T::RemapNotesNs);
    // (`DILIH_HW_RT_FREED_GATHERED=1`) Inside a page-mapping copy: at its end, with its other ranges.
    #[cfg(windows)]
    {
        let _tables = crate::mapsplit::span(crate::mapsplit::Step::Hwrt);
        crate::hwrt::title_memory_unmapping(at, len);
    }
    {
        let _tickets = crate::mapsplit::span(crate::mapsplit::Step::Texback);
        crate::texback::remapped(at, len);
    }
    crate::streambound::memory_gone(at, len);
    let mut g = title_memory_changed(at, len);
    if CHANGING.get().0 && len != 0 {
        CHANGING.set((true, true));
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        match g.changing.last_mut() {
            Some(before) if before.1 == first => before.1 = last,
            _ => g.changing.push((first, last)),
        }
    }
    let blocks: Vec<usize> = g.protected.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        PROTECTED.clear(block);
    }
}

/// The title is about to free or decommit memory of its own,
/// `[at, at + len)`, or with no length the whole allocation at `at`: what
/// was noted of its blocks (guarded, clean, absent) would be taken for true
/// of the next memory at the address.
pub fn title_memory_freed(at: usize, len: usize) {
    // (`DILIH_STREAM_FINALS`; with no length, the whole allocation from `at` on.)
    if crate::finals::touches(at, usize::MAX) {
        crate::finals::written(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at).max(1) });
    }
    // (`DILIH_BAKE_TRACE`) Memory the title frees is away from now on (with
    // no length: the whole allocation).
    if crate::baketrace::on() {
        crate::baketrace::unmapped(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    }
    crate::shadow::write_combined_freed(at, len);
    // (`DILIH_GPU_RO_SKIP`) Read-only intervals of neighbouring allocations were merged: a whole one to its end.
    let whole = len == 0 && crate::gpu_ro::noted();
    crate::gpu_ro::freed(at, if whole { allocation_end(at, at).saturating_sub(at) } else { len });
    // (`DILIH_STREAM_BOUND`) Textures whose memory went end no stream; a whole allocation
    // (no length) to the end found before it goes.
    if crate::streambound::kept() {
        crate::streambound::memory_gone(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    }
    // (Coder J, `DILIH_KNOWN_WRITES`) What it showed goes: a mapping change
    // (run-152's seven changed-or-uncompared misses: pages of streaming GPU-view
    // windows found written by a guard opened here, unreadable, no mark since the take).
    if crate::knownwrites::on() || crate::lockmeter::on() {
        let n = if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) };
        crate::lockmeter::note(crate::lockmeter::Source::Mapped, at, n);
    }
    // (With no length, the whole allocation: what is known of it as views is forgotten
    // from `at` to its end.)
    if view_known() {
        view_forgotten(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at).max(BLOCK) });
    }
    let mut g = guards();
    let first = at / BLOCK;
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next().copied()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    LOOSE_ONCE.clear_range(first, end);
    // (Memory that is still a view is not freed by that call, which fails:
    // it must not stay read-only.)
    open(&g, at, end * BLOCK);
}

/// The end of the allocation at `at`, if `inside` lies in it; else `at`.
fn allocation_end(at: usize, inside: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        next = ask(to);
    }
    end
}

/// Tells what keeps track of what title memory shows; the guards, with no
/// block of the range known unmapped.
#[track_caller]
fn title_memory_changed(at: usize, len: usize) -> GuardsHeld {
    // A placed texture there arrives, goes or changes with no descriptor
    // written.
    // (`crate::mapsplit`: each note a step of the mapping call it is made in.)
    let split = crate::mapsplit::start();
    crate::descriptor::host::remapped(at, len);
    crate::mapsplit::stop(crate::mapsplit::Step::Descriptor, split);
    // The views the runtime told us of there are no longer what it shows.
    crate::inplace::views_gone(at, len);
    // And nothing stays in place over it.
    let split = crate::mapsplit::start();
    crate::inplace::title_memory_freeing(at, len);
    crate::mapsplit::stop(crate::mapsplit::Step::InPlace, split);
    view_forgotten(at, len);
    let split = crate::mapsplit::start();
    let mut g = guards();
    crate::mapsplit::stop(crate::mapsplit::Step::GuardsWait, split);
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    let aliased: Vec<usize> = g.aliased.range(range.clone()).collect();
    for block in aliased {
        g.unalias(block);
    }
    // (Settled by the take above: what is there now was never opened loose.)
    LOOSE_ONCE.clear_range(range.start, range.end);
    g
}

/// (Coder H, F23 writer probes) Whether the guards hold `block` (a 64 KiB
/// block number) read-only, or are about to.
pub(crate) fn guarded_block(block: usize) -> bool {
    PROTECTED.any(block, block + 1)
}

/// (Coder H, F23 writer probes, `crate::lockmeter`) Makes those of `blocks`
/// (sorted) read-only that are plain read-write title memory the guards
/// neither hold nor leave alone (the kernel writing there, a change under
/// way); returns them. Under the guards' lock, so the guards' own view of a
/// block is never changed.
pub(crate) fn probe_protect(blocks: &[usize]) -> Vec<usize> {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let g = guards();
    let mut armed = Vec::new();
    for &block in blocks {
        if g.protected.contains(block) || PROTECTED.any(block, block + 1) || g.left_alone(block) {
            continue;
        }
        let mut old = 0;
        // SAFETY: title memory; only its protection changes, and back below
        // if it was not plain read-write.
        if unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } == 0 {
            continue;
        }
        if old == PAGE_READWRITE {
            armed.push(block);
        } else {
            // SAFETY: as above, as it was.
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        }
    }
    armed
}

/// (Coder H, F23 writer probes) Makes `blocks` read-write again, those the
/// guards do not hold now.
pub(crate) fn probe_unprotect(blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    if blocks.is_empty() {
        return;
    }
    let g = guards();
    for &block in blocks {
        if g.protected.contains(block) || PROTECTED.any(block, block + 1) {
            continue;
        }
        let mut old = 0;
        // SAFETY: a block we made read-only; back to what it was.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) };
    }
}

// (V2, `DILIH_SOFT_VIEWS=copies|verify`, the runtime's `xmem::soft`) Views
// of the GPU's page-mapping copies kept in the runtime's books alone: told to
// us as mapped (`title_memory_remapped`, `inplace::title_memory_view`), while
// the host has an empty placeholder of the view's own there. Nothing of the
// title's writes through such a view without faulting first, so:
// - our reads of title memory take their bytes from the books (the runtime
//   copies them out of the section's lasting view): `crate::host::read` and
//   what goes through it, `read_sparse`, `texture::readable` (and with it
//   `committed`, `mapped_bytes`), the texture refresh in place, `shadow::copy_all`;
// - the guards guard them in the books: no protection change
//   ([`protect_here`], [`protect_alias`]), which the host would refuse;
// - our writes into them and the kernel's ([`crate::host::write_mapped`],
//   `copy_mapped` to a title destination, [`kernel_writing`]) and the
//   title's calls that ask the host about them make them real first
//   ([`soft_make_real`]);
// - any other touch, the title's or a direct one of ours, faults: the handler
//   below makes the view real and the access is made again.
// Made real, a view is mapped read-only where the guards hold the block (as a
// guarded view is) and read-write where they do not, decided under the
// guards' lock; when that lock cannot be had at once (the faulting thread may
// hold it) read-only, and a write to it that the guards do not hold is let
// through by the handler ([`SOFT_RO`]). No thread waits for a mapping call or
// for the guards' lock here: the runtime's books have a lock of their own,
// never held across a call into this crate (see the runtime's note on
// MAP_QUIET).

/// What the runtime gives for its views in the books alone.
pub struct SoftViews {
    /// `(address, to, bytes)`: if a view in the books holds `address`,
    /// copies its bytes from there on (to the view's end at most) to `to` and
    /// says `(true, bytes copied)`; else `(false, n)`: the next `n` bytes (up
    /// to `bytes`) are in no such view.
    pub read: fn(usize, *mut u8, usize) -> (bool, usize),
    /// `(address, bytes, read_only(block), by)`: maps every view in the books
    /// overlapping the range for real, read-only where `read_only` of its
    /// 64 KiB block says; whether one was. `by`: [`SOFT_BY_TITLE_FAULT`]...
    pub make_real: fn(usize, usize, &dyn Fn(usize) -> bool, u8) -> bool,
    /// (verify) `(address, bytes)`: the views mapped for real that would have
    /// been kept in the books, compared byte for byte with what the books
    /// read: (pages the same, pages that differ).
    pub verify: fn(usize, usize) -> (u64, u64),
}

/// Made real by: a fault of title code, a fault of other code (ours), a write
/// of ours (copy-back, a copy to a title destination), a call of the title's
/// (a file read into it, a question about it).
pub const SOFT_BY_TITLE_FAULT: u8 = 0;
pub const SOFT_BY_OUR_FAULT: u8 = 1;
pub const SOFT_BY_OUR_WRITE: u8 = 2;
pub const SOFT_BY_TITLE_CALL: u8 = 3;

static SOFT_HOOKS: std::sync::OnceLock<SoftViews> = std::sync::OnceLock::new();

/// The runtime keeps views in its books alone ([`SoftViews`]).
pub fn use_soft_views(hooks: SoftViews) {
    let _ = SOFT_HOOKS.set(hooks);
    install();
}

/// Blocks of views in the books alone (set before the runtime records one,
/// cleared after it is made real or gone: a clear bit is never one).
static SOFT: Bits = Bits::new();
/// Blocks made real read-only for want of the guards' lock.
static SOFT_RO: Bits = Bits::new();
/// (verify) Blocks of views mapped for real that would be in the books.
static WOULD: Bits = Bits::new();
static SOFT_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WOULD_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn blocks_of(at: usize, len: usize) -> std::ops::Range<usize> {
    at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)
}

/// The runtime is about to keep `[at, at + len)` in its books alone.
pub fn soft_view_noted(at: usize, len: usize) {
    SOFT_ANY.store(true, std::sync::atomic::Ordering::SeqCst);
    blocks_of(at, len).for_each(|b| SOFT.set(b));
}

/// The runtime mapped `[at, at + len)` for real (it stays its view).
pub fn soft_view_real(at: usize, len: usize) {
    blocks_of(at, len).for_each(|b| SOFT.clear(b));
}

/// The runtime let `[at, at + len)` go (unmapped, whichever it was).
pub fn soft_view_gone(at: usize, len: usize) {
    blocks_of(at, len).for_each(|b| {
        SOFT.clear(b);
        SOFT_RO.clear(b);
    });
}

/// (verify) `[at, at + len)` is (`on`) or is no more a view that would be
/// kept in the books.
pub fn soft_view_would(at: usize, len: usize, on: bool) {
    if on {
        WOULD_ANY.store(true, std::sync::atomic::Ordering::SeqCst);
        blocks_of(at, len).for_each(|b| WOULD.set(b));
    } else {
        blocks_of(at, len).for_each(|b| WOULD.clear(b));
    }
}

/// Whether a view in the books alone may hold a byte of `[at, at + len)`.
#[inline]
pub(crate) fn soft_any(at: usize, len: usize) -> bool {
    len != 0 && SOFT_ANY.load(std::sync::atomic::Ordering::Relaxed) && {
        let r = blocks_of(at, len);
        SOFT.any(r.start, r.end)
    }
}

/// (verify) Whether a view that would be in the books holds a byte of it.
#[inline]
pub(crate) fn would_any(at: usize, len: usize) -> bool {
    len != 0 && WOULD_ANY.load(std::sync::atomic::Ordering::Relaxed) && {
        let r = blocks_of(at, len);
        WOULD.any(r.start, r.end)
    }
}

/// The first block of `[first, last)` that may be in the books alone.
pub(crate) fn soft_next(first: usize, last: usize) -> Option<usize> {
    if !SOFT_ANY.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let mut block = first;
    while block < last {
        let word = block / 64;
        if SOFT.piece(word).is_none() {
            block = (word / Bits::WORDS + 1) * Bits::WORDS * 64;
            continue;
        }
        let bits = SOFT.word(word) >> (block % 64);
        if bits == 0 {
            block = (word + 1) * 64;
            continue;
        }
        let at = block + bits.trailing_zeros() as usize;
        return (at < last).then_some(at);
    }
    None
}

/// Since the last line: reads served from the books and their bytes; blocks
/// guarded in the books (here, as another view of a guarded page); views
/// made real for want of the guards' lock (read-only), writes let through
/// to such; (verify) reads of views that would be in the books and their
/// bytes, pages compared the same, pages that differ, our writes and the
/// kernel's that would have made one real.
static SOFT_N: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];
const SN_READS: usize = 0;
const SN_READ_BYTES: usize = 1;
const SN_GUARD_HERE: usize = 2;
const SN_GUARD_ALIAS: usize = 3;
const SN_RO: usize = 4;
const SN_RO_OPENED: usize = 5;
const SN_WOULD_READS: usize = 6;
const SN_WOULD_BYTES: usize = 7;
const SN_SAME: usize = 8;
const SN_DIFFER: usize = 9;
const SN_WOULD_WRITES: usize = 10;

fn soft_count(what: usize, n: u64) {
    SOFT_N[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`SOFT_N`] since the last asking (the runtime's 5 s line).
pub fn soft_view_counts() -> [u64; 11] {
    std::array::from_fn(|i| SOFT_N[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// [`SoftViews::read`]; `None` without the runtime's books.
pub(crate) fn soft_read(at: usize, to: *mut u8, len: usize) -> Option<(bool, usize)> {
    let hooks = SOFT_HOOKS.get()?;
    let (books, n) = (hooks.read)(at, to, len);
    if books && n != 0 {
        soft_count(SN_READS, 1);
        soft_count(SN_READ_BYTES, n as u64);
    }
    Some((books, n))
}

/// (verify) A read of ours of `[at, at + len)` went to memory mapped for real:
/// what of it would be in the books is compared with the books (64 MB of
/// pages a second at most).
pub(crate) fn soft_verify(at: usize, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    if !would_any(at, len) {
        return;
    }
    soft_count(SN_WOULD_READS, 1);
    soft_count(SN_WOULD_BYTES, len as u64);
    static WINDOW: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
    let now = crate::host::now_ms() / 1000;
    if WINDOW[0].swap(now, Relaxed) != now {
        WINDOW[1].store(0, Relaxed);
    }
    if WINDOW[1].fetch_add(len as u64, Relaxed) > 64 << 20 {
        return;
    }
    if let Some(hooks) = SOFT_HOOKS.get() {
        let (same, differ) = (hooks.verify)(at, len);
        soft_count(SN_SAME, same);
        soft_count(SN_DIFFER, differ);
    }
}

/// (verify) A write of ours or the kernel's into `[at, at + len)` that would
/// have made a view in the books real first.
pub(crate) fn soft_would_write(at: usize, len: usize) {
    if would_any(at, len) {
        soft_count(SN_WOULD_WRITES, 1);
    }
}

/// Makes the views in the books alone over `[at, at + len)` real ([`SoftViews`]),
/// as `by` says; whether one was. Read-only where the guards hold the block.
pub fn soft_make_real(at: usize, len: usize, by: u8) -> bool {
    if !soft_any(at, len) {
        return false;
    }
    let Some(hooks) = SOFT_HOOKS.get() else {
        return false;
    };
    match GUARDS.try_write() {
        Ok(g) => (hooks.make_real)(at, len, &|block| g.protected.contains(block) || PROTECTED.any(block, block + 1), by),
        Err(std::sync::TryLockError::Poisoned(e)) => {
            let g = e.into_inner();
            (hooks.make_real)(at, len, &|block| g.protected.contains(block) || PROTECTED.any(block, block + 1), by)
        }
        // The guards' lock may be this thread's own: read-only, and a write
        // the guards do not hold is let through ([`install`]).
        Err(std::sync::TryLockError::WouldBlock) => (hooks.make_real)(
            at,
            len,
            &|block| {
                SOFT_RO.set(block);
                soft_count(SN_RO, 1);
                true
            },
            by,
        ),
    }
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    // The handler's own span made once here, so that what its first use sets
    // up (the CSV's switch, Tracy's source location) is never set up in a fault.
    crate::timeline::span("a fault looked at").end();
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        // (Coder W, diagnostics) The handler's time, by thread.
        let began = std::time::Instant::now();
        // SAFETY: the caller's.
        let r = unsafe { on_write_timed(info) };
        let ns = began.elapsed().as_nanos() as u64;
        #[cfg(feature = "diagnostics")]
        crate::copystep::thread_ns(crate::copystep::T_FAULTS, ns);
        // (#86) Always on, for the frame-rate line: the faults taken, not the ones passed on.
        if r == EXCEPTION_CONTINUE_EXECUTION {
            // (Plan step 0, `DILIH_REFRESH_ACCOUNT=1`) Per region.
            // (Plan step 3, `DILIH_COHERENT_SET`) A write where shader writes were left on the card.
            if crate::regionacct::on() || crate::coherent::on() {
                // SAFETY: the exception being dispatched.
                let rec = unsafe { &*(*info).ExceptionRecord };
                if rec.NumberParameters >= 2 {
                    if crate::regionacct::on() {
                        crate::regionacct::fault(rec.ExceptionInformation[1]);
                    }
                    if rec.ExceptionInformation[0] == 1 {
                        crate::coherent::fault_written(rec.ExceptionInformation[1]);
                    }
                }
            }
            // (`DILIH_SUBMIT_RECORD`, the submit bench) The block written.
            // SAFETY: the exception being dispatched.
            let rec = unsafe { &*(*info).ExceptionRecord };
            if rec.NumberParameters >= 2 {
                crate::subrec::faulted(rec.ExceptionInformation[1]);
            }
            crate::framelog::add(crate::framelog::T::GuardFaults, 1);
            crate::framelog::add(crate::framelog::T::GuardFaultNs, ns);
            crate::titlewait::add(crate::titlewait::Kind::Faults, ns);
            LOOSE_N[LN_FAULTS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        r
    }

    unsafe fn on_write_timed(info: *mut EXCEPTION_POINTERS) -> i32 {
        // (coder G, DILIH_LOAD_READ_METER) A guard page of the load-read meter: noted, the access goes on.
        // SAFETY: the exception being dispatched.
        if unsafe { crate::loadmeter::fault(info) } {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        let _fault = crate::timeline::span("a fault looked at");
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        // (`DILIH_ALIAS_POOL_RESERVE`, `DILIH_WC_HEAP_ON_DEMAND`) A touch of the alias pool, or of the
        // write-combined heap outside a live allocation, anyone's (our safe copies' too): its page committed
        // (or counted), the access made again.
        if r.NumberParameters >= 2 && r.ExceptionInformation[0] <= 1 {
            let (at, rip, write) = (r.ExceptionInformation[1], r.ExceptionAddress as usize, r.ExceptionInformation[0] == 1);
            // (`DILIH_RT_ARENA_RESERVE`) Before the heap's: a block set aside there is counted as its own.
            let violation = r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS;
            if crate::aliaspool::fault(r.ExceptionCode as u32, at, rip, write)
                || (violation && crate::rtarena::fault(at, rip, write))
                || (violation && crate::wcdemand::fault(at, rip, write))
            {
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        // (V2, `DILIH_SOFT_VIEWS`) A touch of a view in the runtime's books
        // alone, any kind and anyone's (our safe copies' too, which would
        // otherwise fail): made real, and the access made again. First, so
        // that nothing below takes it for memory that is not there.
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && soft_any(r.ExceptionInformation[1], 1)
        {
            let rip = r.ExceptionAddress as usize;
            let title = crate::loadmeter::title_range();
            let by = if (title.0..title.1).contains(&rip) { SOFT_BY_TITLE_FAULT } else { SOFT_BY_OUR_FAULT };
            if soft_make_real(r.ExceptionInformation[1], 1, by) {
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        const READ: usize = 0;
        const WRITE: usize = 1;
        // A fault of our own copies (`crate::safecopy`): whatever it is, if
        // it is not a block we guard, the copy fails and goes on from there.
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        // SAFETY: as above.
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            // SAFETY: the context the system passes, to go on from.
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => fail(exit),
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        let block = at / BLOCK;
        // (coder G, DILIH_PAGE_KINDS) A title write on a GPU-only page: F24 says there is none.
        crate::pagekinds::write_fault(at, r.ExceptionAddress as usize);
        // (Coder H, F23 writer probes) A page the meter made read-only for a
        // frame: the writer noted, the page writable again; then as before.
        crate::lockmeter::probe_hit(at, context);
        // Descriptor heap hooks: the hooked view heap is written through its hooks
        // only; a write that faults on its guard is one they miss, and is traced
        // (`crate::heap_hooks`; its STRICT switch stops the process there).
        if PROTECTED.any(block, block + 1) {
            crate::heap_hooks::guard_fault(at, r.ExceptionAddress as usize, context);
        }
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            // SAFETY: the context the system passes, to go on from.
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            crate::lockmeter::fault(at, r.ExceptionAddress as usize);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // (V2, `DILIH_SOFT_VIEWS`) A view made real read-only for want of
        // the guards' lock ([`soft_make_real`]) that the guards do not hold:
        // read-write, as it would have been made. Under the guards' lock, so
        // that no guard of it is being made meanwhile.
        if SOFT_RO.any(block, block + 1) {
            use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
            let g = guards();
            if !g.protected.contains(block) && !PROTECTED.any(block, block + 1) && SOFT_RO.take(block) {
                let mut old = 0;
                // SAFETY: a view the runtime mapped read-only for us; only its
                // protection changes.
                let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) } != 0;
                drop(g);
                if done {
                    soft_count(SN_RO_OPENED, 1);
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
            }
        }
        // (`DILIH_FAULT_UNLOCKED=1`) Opened without the guards' lock, settled by its next holder.
        // Not views in the runtime's books alone, whose protection is the guards' lock's to decide.
        if fault_unlocked()
            && PROTECTED.any(block, block + 1)
            && !soft_any(block * BLOCK, BLOCK)
            && !SOFT_RO.any(block, block + 1)
        {
            use std::sync::atomic::Ordering::Relaxed;
            match open_loose(block) {
                Loose::Opened => {
                    LOOSE_N[LN_OPENED].fetch_add(1, Relaxed);
                    crate::pagekinds::work(crate::pagekinds::Work::GuardFault, block * BLOCK, BLOCK, 0);
                    crate::heatmap::fault(at);
                    crate::lockmeter::fault(at, r.ExceptionAddress as usize);
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                        crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                    }
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
                // Another fault's opening: writable once its change is done, which its bit says.
                Loose::Busy if wait_loose(block, at) => {
                    LOOSE_N[LN_AFTER].fetch_add(1, Relaxed);
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
                Loose::Busy | Loose::Locked => {
                    LOOSE_N[LN_LOCKED].fetch_add(1, Relaxed);
                }
            }
        }
        // Another thread may have opened the block since this one faulted
        // (then nothing waits for the lock), and a copy may have guarded it
        // again since that (then it is ours again, not read-only for some
        // other reason).
        for _ in 0..3 {
            if !PROTECTED.any(block, block + 1) && writable(at) {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            // (`DILIH_PORT_GUARD=1`) The lock shared and the block's claims, not the lock alone.
            if port_guard() {
                if open_shared(at) != 0 {
                    crate::pagekinds::work(crate::pagekinds::Work::GuardFault, block * BLOCK, BLOCK, 0);
                    crate::heatmap::fault(at);
                    crate::lockmeter::fault(at, r.ExceptionAddress as usize);
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
                continue;
            }
            let began = std::time::Instant::now();
            // (Let go again before the next look: the runtime wants the
            // guards to end a change.)
            let g = guards();
            let waited = began.elapsed();
            // (Always, for the faults line: the wait `DILIH_FAULT_UNLOCKED` is about.)
            LOOSE_N[LN_WAITS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            LOOSE_N[LN_WAIT_NS].fetch_add(waited.as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            let opened = open(&g, at, at + 1);
            if opened != 0 {
                g.opened(block);
                drop(g);
                crate::pagekinds::work(crate::pagekinds::Work::GuardFault, block * BLOCK, BLOCK, 0);
                crate::heatmap::fault(at);
                crate::lockmeter::fault(at, r.ExceptionAddress as usize);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = (began.elapsed() - waited).as_nanos() as u64;
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // (`DILIH_FAULT_UNLOCKED`) Read-only, unguarded, once opened loose: given back, counted.
        if rescue_loose(block, at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => EXCEPTION_CONTINUE_EXECUTION,
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // (The switch read, and said, here rather than in the first fault.)
        let _ = fault_unlocked();
        // (`DILIH_HEAP_HEATMAP`) Its switch read here, not in the handler.
        let _ = crate::heatmap::on();
        // SAFETY: the handler only touches our guard state and protections.
        unsafe { AddVectoredExceptionHandler(1, Some(on_write)) };
    });
}

/// Whether `at` is committed read-write memory now.
fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    #[test]
    fn the_parts_of_a_page_written_since_it_was_taken() {
        let mut j = Journal {
            written: BTreeMap::new(),
            parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
            ahead: Ahead::new(),
            ahead_asked: 0,
            kept: false,
            flat: false,
        };
        assert_eq!(j.parts_since(7, 0), WHOLE);
        assert_eq!(j.note(7, WHOLE, 3), 0);
        // Parts 0 and 5 at 4, part 5 again at 6: at 2 the whole page is due.
        assert_eq!(j.note(7, 0b10_0001, 4), 3);
        assert_eq!(j.note(7, 0b10_0000, 6), 4);
        assert_eq!(j.parts_since(7, 2), WHOLE);
        assert_eq!(j.parts_since(7, 3), 0b10_0001);
        assert_eq!(j.parts_since(7, 4), 0b10_0000);
        assert_eq!(j.parts_since(7, 5), 0b10_0000);
        assert_eq!(j.parts_since(7, 6), 0);
        // Written whole: all of it, whoever took it before.
        assert_eq!(j.note(7, WHOLE, 8), 6);
        assert_eq!(j.parts_since(7, 7), WHOLE);
        // A page never written before: what was not named was never written.
        assert_eq!(j.note(9, 0b100, 9), 0);
        assert_eq!(j.parts_since(9, 5), 0b100);
    }

    #[test]
    fn bits_set_in_a_range_are_listed_and_known_notes_are_newest() {
        static B: Bits = Bits::new();
        for b in [3, 64, 65, 200, 1 << 26] {
            B.set(b);
        }
        assert_eq!(B.set_in(0, 300), vec![3, 64, 65, 200]);
        assert_eq!(B.set_in(4, 65), vec![64]);
        assert_eq!(B.set_in((1 << 26) - 5, (1 << 26) + 5), vec![1 << 26]);
        assert!(B.set_in(201, 1 << 20).is_empty());
        // (coder K) A known write is noted above every asking before it.
        let before = asking_now();
        note_known(&[0x7fff_0001, 0x7fff_0002]);
        assert!(last_noted(0x7fff_0001, 0x7fff_0003) > before);
        assert_eq!(last_noted(0x7fff_0003, 0x7fff_0004), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    #[test]
    fn written_pages_are_reported_to_every_asker() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4 * PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(p, 0);
        let (start, end) = (p, p + 4 * PAGE);
        // The journal may hold pages of another test's memory that was here.
        let (none, before) = writes(start, end, false).expect("watched");
        assert!(before.iter().all(|&(_, w)| w < none), "{before:?}");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
        let (now, after) = writes(start, end, false).expect("watched");
        let new = |w: Vec<(usize, u64)>| w.into_iter().filter(|w| w.1 > none).collect::<Vec<_>>();
        assert_eq!(new(after), [(p / PAGE + 1, now)]);
        // Another asker after the kernel's bit was cleared still sees it.
        let (later, again) = writes(p + PAGE, p + 2 * PAGE, false).expect("watched");
        assert!(later > now);
        assert_eq!(new(again), [(p / PAGE + 1, now)]);
        let mut plain = vec![0u8; PAGE];
        assert!(
            writes(
                plain.as_mut_ptr() as usize,
                plain.as_ptr() as usize + PAGE,
                true
            )
            .is_none()
        );
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// (`DILIH_JOURNAL_FLAT`) What askings note is in the flat table as in the map, and the
    /// journal answers the same from either, in every mode.
    #[test]
    fn the_flat_table_answers_as_the_journal_map() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        let (start, end) = (p, p + 4 * PAGE);
        let (first, last) = (p / PAGE, p / PAGE + 4);
        let (none, _) = writes(start, end, false).expect("watched");
        // SAFETY: committed pages of ours.
        unsafe {
            ((p + PAGE + 8) as *mut u8).write(1);
            ((p + 3 * PAGE) as *mut u8).write(1);
        }
        let (now, _) = writes(start, end, false).expect("watched");
        assert_eq!(flat::last(first + 1), now);
        assert_eq!(flat::last(first + 3), now);
        let differed = flat::differed_ever();
        for mode in [None, Some("1"), Some("verify")] {
            crate::live::set_for_test("DILIH_JOURNAL_FLAT", mode);
            let j = journal();
            let by_map: Vec<(usize, u64)> = j.written.range(first..last).map(|(&p, &w)| (p, w)).collect();
            assert_eq!(j.written_in(first, last), by_map, "{mode:?}");
            assert_eq!(flat::written_in(first, last), by_map);
            // A copy that took every page after the writes; one that took them before; one
            // that took a range over them whole after; one that never took the last page
            // (not written: nothing newer there either).
            assert!(j.none_newer(first, last, &[now; 4], 0), "{mode:?}");
            assert!(!j.none_newer(first, last, &[none; 4], 0), "{mode:?}");
            assert!(j.none_newer(first, last, &[none; 4], now), "{mode:?}");
            assert!(j.none_newer(first, first + 1, &[none], 0) == by_map.iter().all(|&(p, w)| p != first || w <= none), "{mode:?}");
            assert!(!j.none_newer(first + 1, first + 2, &[none], 0), "{mode:?}");
        }
        crate::live::set_for_test("DILIH_JOURNAL_FLAT", None);
        assert_eq!(flat::differed_ever(), differed, "verify found the table and the map apart");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A kernel read into a guarded view block fails; opened first, it
    /// lands and the block counts as written.
    #[test]
    fn kernel_reads_into_guarded_blocks_after_opening() {
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK).Value as usize
        };
        assert_ne!(view, 0);
        assert!(guard(view, view + 2 * BLOCK).is_some()); // now read-only
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        // `ReadFile` inside: the kernel writes the view.
        let read = |file: &mut std::fs::File| {
            file.rewind().unwrap();
            // SAFETY: 13 bytes of our view, nothing else refers to them.
            let into = unsafe { std::slice::from_raw_parts_mut((view + 100) as *mut u8, 13) };
            file.read(into).is_ok_and(|n| n == 13)
        };
        assert!(
            !read(&mut file),
            "the kernel does not fault into our handler"
        );
        writing(view + 100, 13);
        assert!(read(&mut file));
        // SAFETY: the bytes just read.
        let landed = unsafe { std::slice::from_raw_parts((view + 100) as *const u8, 13) };
        assert_eq!(landed, b"from the disk");
        assert_eq!(
            guard(view, view + 2 * BLOCK),
            Some((view / PAGE..view / PAGE + 1).collect())
        );
        // Before the view goes, as the runtime does: the address may be
        // another test's the moment it is free.
        title_memory_unmapping(view, 2 * BLOCK);
        // SAFETY: our view.
        unsafe {
            UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                },
            )
        };
    }

    /// A placeholder of `blocks` blocks, each its own.
    fn placeholder(blocks: usize) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder, split.
        unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            for block in 0..blocks - 1 {
                assert_ne!(
                    VirtualFree((p + block * BLOCK) as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER),
                    0
                );
            }
            p
        }
    }

    /// Private memory of `protect` in place of the placeholder of one block.
    fn private_at(at: usize, protect: u32) {
        use windows_sys::Win32::System::Memory::{MEM_REPLACE_PLACEHOLDER, VirtualAlloc2};
        // SAFETY: our placeholder.
        let got = unsafe {
            VirtualAlloc2(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                at as *const _,
                BLOCK,
                MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
                protect,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(got as usize, at);
    }

    fn protection(at: usize) -> u32 {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: plain data the query fills in.
        unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.Protect
        }
    }

    /// A refresh between the opening of a kernel read's destination and the
    /// read itself leaves it open: the read lands, and is seen.
    #[test]
    fn a_refresh_leaves_open_what_the_kernel_is_writing() {
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
        assert!(writes(at, at + 2 * BLOCK, true).is_some());
        assert!(published(at, at + 2 * BLOCK) || !light());
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        file.rewind().unwrap();
        let writing = kernel_writing(at + 100, 13);
        // The refresh: the block being written is new to it every time, and
        // stays open; the other is as it was.
        for _ in 0..2 {
            assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
            let (now, found) = writes(at, at + BLOCK, true).expect("a view");
            assert!(found.contains(&(at / PAGE, now)));
            assert!(writable(at) && !writable(at + BLOCK));
            assert!(!published(at, at + BLOCK));
        }
        // SAFETY: 13 bytes of our view, nothing else refers to them.
        let into = unsafe { std::slice::from_raw_parts_mut((at + 100) as *mut u8, 13) };
        assert_eq!(file.read(into).expect("the kernel's write lands"), 13);
        assert_eq!(into, b"from the disk");
        drop(writing);
        // Seen by the next refresh, and guarded again.
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        assert!(!writable(at));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    /// A hole the kernel is to write is no known hole meanwhile, nor is one
    /// the runtime has begun to change; after that it is again.
    #[test]
    fn what_is_left_alone_is_no_known_hole() {
        let p = placeholder(3);
        let known = |block: usize| published(p + block * BLOCK, p + (block + 1) * BLOCK);
        let ask = || writes(p, p + 3 * BLOCK, true).expect("as a view");
        ask();
        let holes = known_holes();
        assert!((0..3).all(known) == holes);
        let writing = kernel_writing(p + BLOCK + 5, 100);
        for _ in 0..2 {
            assert!(known(0) == holes && !known(1) && known(2) == holes);
            let (now, written) = ask();
            assert!(written.contains(&(p / PAGE + 1, now)));
            assert!(written.iter().all(|w| w.0 == p / PAGE + 1 || w.1 < now));
        }
        assert!(!guards().held.contains(p / BLOCK + 1));
        drop(writing);
        ask();
        assert!((0..3).all(known) == holes);
        {
            let _changing = title_memory_remapping();
            title_memory_unmapping(p, BLOCK);
            ask();
            assert!(!known(0) && !guards().held.contains(p / BLOCK));
        }
        ask();
        assert!((0..3).all(known) == holes);
        title_memory_freed(p, BLOCK);
        assert!(!known(0) && !guards().held.contains(p / BLOCK));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A refresh during a change of mapping guards nothing the runtime has
    /// begun to unmap: no note of it stays behind.
    #[test]
    fn nothing_is_guarded_between_our_forgetting_it_and_its_unmapping() {
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of a block, mapped read-write.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        assert!(writes(at, at + BLOCK, true).is_some());
        let changing = title_memory_remapping();
        title_memory_unmapping(at, BLOCK);
        assert!(writes(at, at + BLOCK, true).is_some());
        {
            let g = guards();
            assert!(!g.protected.contains(at / BLOCK) && !g.clean.contains(at / BLOCK));
        }
        assert!(!published(at, at + BLOCK));
        drop(changing);
        assert!(!guards().left_alone(at / BLOCK));
        // Unmapped once the change is done: until then its block is left
        // alone, and so would be another test's view mapped at the address.
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    /// Memory at an address where blocks were guarded or absent is not
    /// taken for them: code stays code, private memory is not guarded.
    #[test]
    fn other_memory_at_a_guarded_address_keeps_its_protection() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MapViewOfFile3, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let p = placeholder(3);
        // SAFETY: a section's block in place of the first placeholder.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                p as *const _,
                0,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p);
        // One block guarded, two absent.
        assert_eq!(guard(p, p + 3 * BLOCK).map(|w| w.len()), Some(3));
        // Not told of what comes: the view goes, code is there; and private
        // memory in the holes.
        // SAFETY: our view.
        assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
        private_at(p, PAGE_EXECUTE_READ);
        private_at(p + BLOCK, PAGE_READWRITE);
        private_at(p + 2 * BLOCK, PAGE_EXECUTE_READWRITE);
        // (The runtime's allocations it tells of, or the holes stay known.)
        title_memory_allocated(p + BLOCK, 2 * BLOCK);
        let as_made = || {
            assert_eq!(protection(p), PAGE_EXECUTE_READ);
            assert_eq!(protection(p + BLOCK), PAGE_READWRITE);
            assert_eq!(protection(p + 2 * BLOCK), PAGE_EXECUTE_READWRITE);
        };
        let holes = [p / PAGE + 1, p / PAGE + 2];
        for _ in 0..2 {
            let written = guard(p, p + 3 * BLOCK).expect("as a view");
            assert!(holes.iter().all(|page| written.contains(page)), "copied every time");
            as_made();
            let g = guards();
            assert!(holes.iter().all(|&block| !g.held.contains(block) && !g.absent.contains(block)));
        }
        writing(p, BLOCK);
        as_made();
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our allocations.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// Memory the title frees leaves no note of its blocks, whether it names
    /// its length or the allocation.
    #[test]
    fn freed_memory_leaves_no_notes() {
        let p = placeholder(3);
        let noted = |block: usize| {
            let g = guards();
            let block = p / BLOCK + block;
            g.protected.contains(block) || g.clean.contains(block) || g.absent.contains(block)
        };
        assert!(guard(p, p + 3 * BLOCK).is_some());
        assert!(noted(0) && noted(1) && noted(2));
        // The middle allocation.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(0) && !noted(1) && noted(2));
        title_memory_freed(p, BLOCK);
        assert!(!noted(0) && noted(2));
        // Nothing noted there: nothing to do, and nothing beside it.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(2));
        title_memory_freed(p + 2 * BLOCK, 0);
        assert!(!noted(2));
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A write between another thread's asking about a range and the second
    /// part of a submission's one asking is later than what that thread
    /// copied.
    #[test]
    fn the_rest_of_the_one_asking_has_a_number_of_its_own() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        // One range: `ask_ahead` leaves it.
        let ranges = [(p, p + 4 * PAGE)];
        ask_ahead(&ranges);
        let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_rest(&ranges);
        let last = journal().written.get(&(p / PAGE + 1)).copied();
        ask_once_end();
        assert!(last.is_some_and(|last| last > copied), "{last:?} is not after {copied}");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The runtime maps a view and then tells us; a copy's refresh on another
    /// thread can guard it in between. Told, it is the title's to write: a
    /// block left read-only and forgotten would be an access violation in
    /// title code.
    #[test]
    fn a_block_guarded_before_we_were_told_of_its_view_can_be_written() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write; the
        // view holds it.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK);
            CloseHandle(section);
            view
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        // The refresh, then the runtime's word.
        assert!(guard(at, at + 2 * BLOCK).is_some());
        assert!(!writable(at) && !writable(at + BLOCK));
        title_memory_remapped(at, 2 * BLOCK);
        assert!(writable(at) && writable(at + BLOCK));
        // SAFETY: inside the view; a fault would end the process.
        unsafe { ((at + 8) as *mut u8).write_volatile(1) };
        // Looked at again as new, and guarded again.
        assert_eq!(
            guard(at, at + 2 * BLOCK),
            Some((at / PAGE..at / PAGE + 2).collect())
        );
        assert!(!writable(at));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    #[test]
    fn writes_in_partly_committed_view_blocks_are_reported() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            SEC_RESERVE, UnmapViewOfFile,
        };

        const SIZE: usize = 3 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                // SAFETY: our view is still mapped.
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        // SAFETY: a new reserved pagefile section. The view holds its own
        // reference after we close the handle, including on assertion failure.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SIZE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        let commit = |at: usize, len| {
            // SAFETY: these pages belong to our reserved view.
            let committed = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT, PAGE_READWRITE) };
            assert_eq!(committed as usize, at);
        };
        let early = start + BLOCK + 3 * KERNEL_PAGE;
        let late = start + 2 * BLOCK + 3 * KERNEL_PAGE;
        commit(start, BLOCK);
        commit(early, KERNEL_PAGE);
        let refresh = || guard(start, start + SIZE).unwrap();
        assert_eq!(refresh(), [start / PAGE, early / PAGE, late / PAGE]);
        // The last block is still entirely reserved.
        assert!(!refresh().contains(&(late / PAGE)));

        commit(late, KERNEL_PAGE); // Ordinary commit, without a runtime mapping notification.
        for at in [early, late] {
            assert!(writable(at));
            // SAFETY: each address is inside its committed read-write page.
            unsafe { (at as *mut u8).write_volatile(1) };
        }
        assert_eq!(refresh(), [early / PAGE, late / PAGE]);
    }

    /// A range of view memory whose first block is not mapped is a view
    /// all the same: its blocks are reported once, then the ones written
    /// or mapped since.
    #[test]
    fn a_range_that_begins_in_an_unmapped_block_is_guarded() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of three; the middle block is mapped first.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (3 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        // Nothing mapped at all: a view with every block absent.
        assert!(is_view(p, p + 3 * BLOCK));
        let middle = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        // The range begins in the placeholder, its middle block is a view.
        assert!(is_view(p, p + 3 * BLOCK));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()), "nothing written since");
        // SAFETY: inside the mapped middle block.
        unsafe { ((p + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        let first = map(0);
        title_memory_remapped(p, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(0).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        // Memory of ours that is no view stays none.
        let mut local = [0u8; 16];
        let at = local.as_mut_ptr() as usize;
        assert!(!is_view(at, at + local.len()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), middle, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// Blocks of a placeholder between views are reported once, then not
    /// again (they cannot be guarded) until the runtime maps them.
    #[test]
    fn unmapped_blocks_are_reported_once_until_mapped() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of two; block 0 shows the section's first block, as the
        // runtime maps physical pages.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let first = map(0);
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(
            guard(p, p + 3 * BLOCK),
            Some(Vec::new()),
            "nothing written since"
        );
        let second = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), second, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// A pagefile section mapped twice: two views of the same physical
    /// pages, the second left for the test; the section handle, the two
    /// addresses.
    fn two_views(bytes: usize) -> (usize, usize, usize) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile,
        };
        // SAFETY: a fresh pagefile section, mapped twice; the views keep
        // the section alive and the handle is closed by the caller.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            assert_ne!(one, 0);
            assert_ne!(two, 0);
            crate::inplace::title_memory_view(one, bytes, section as usize, 0);
            crate::inplace::title_memory_view(two, bytes, section as usize, 0);
            (section as usize, one, two)
        }
    }

    /// The section of [`two_views`] is closed and its views unmapped; the
    /// guard is told they are gone first.
    fn drop_views(section: usize, views: &[usize], bytes: usize) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        for &view in views {
            title_memory_remapped(view, bytes);
            // SAFETY: a view of the section mapped by `two_views`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                })
            };
        }
        // SAFETY: the section's last reference.
        unsafe { CloseHandle(section as *mut std::ffi::c_void) };
    }

    /// The title wrote the pages of a guarded texture through another view
    /// of them: the fault at that view is the guard's to see, and the
    /// guarded view's next check reports the pages written.
    #[test]
    fn a_write_through_another_view_is_reported_at_the_guarded_one() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        // The first check takes it in (and every view of its pages).
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        // Writing through the other view faults into the handler, which
        // opens that view and the guarded one: the next check sees it.
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A view of guarded pages is mapped anew: it is writable, so the
    /// guarded view checks its pages again (and guards the new view).
    #[test]
    fn a_view_mapped_beside_a_guarded_one_makes_it_check_again() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        title_memory_remapped(other, SIZE);
        crate::inplace::title_memory_view(other, SIZE, section, 0);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A write of the runtime's own, told at one view of the pages
    /// (`writing`): the other views' next checks report the pages written.
    #[test]
    fn a_write_told_at_one_view_is_reported_at_the_others() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        writing(other + BLOCK, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        // Half a page and the next: both blocks, not just the first's.
        writing(other + BLOCK / 2, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// Both views of the pages are checked, each for a copy of its own
    /// (the title shows one physical page at several addresses, and each
    /// address has its host copy): a write through either is reported at
    /// both, whichever is checked first. Guarding the pages for the first
    /// view's check must not note the second view clean, or its copy would
    /// keep the bytes from before the write.
    #[test]
    fn a_write_is_reported_at_every_checked_view() {
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages = |view: usize, block: usize| (view + block * BLOCK) / PAGE;
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0), pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0), pages(two, 1)]), "the second view's first check");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()), "nothing written yet");
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()), "nothing written yet");
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((two + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 1)]), "written through this view, checked second");
        // SAFETY: the first view, as above.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0)]));
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0)]), "written through this view, checked second");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()));
        drop_views(section, &[one, two], SIZE);
    }

    /// A write opens the view it goes through and no other: the others stay
    /// read-only, are told as written, and take writes of their own.
    #[test]
    fn a_write_opens_the_view_it_goes_through() {
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(writable(two) && !writable(one));
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert!(writable(two) && writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        // Written at the view that was left as it was, after the other.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "not clean, though never opened");
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // Of a page that was told at one view, a kernel write to the other
        // finds it open.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(!writable(one));
        writing(one, 8);
        assert!(writable(one));
        drop_views(section, &[one, two], BLOCK);
    }

    /// The same with faults that open their blocks without the guards' lock
    /// (`DILIH_FAULT_UNLOCKED`): the view written is opened alone, the other is told as written
    /// at its next asking, and the asking's take of the lock settles the opening, after which all
    /// is as the locked way leaves it. (A fault that could not go loose, the mapping lock taken by
    /// another test, goes the locked way: the same answers.)
    #[test]
    fn a_write_opened_loose_is_told_at_every_view() {
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        let settled = |view: usize| !loose_unsettled(view / BLOCK, view / BLOCK + 1);
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        LOOSE_IN_TEST.set(true);
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "written through the other view");
        assert!(settled(one) && settled(two), "settled by the asking");
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        // And through the other, asked about in the other order.
        unsafe { ((one + 8) as *mut u8).write(2) };
        assert!(writable(one) && !writable(two));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]), "written through the other view");
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert!(settled(one) && settled(two));
        LOOSE_IN_TEST.set(false);
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block the title has just written is not made read-only, and is told
    /// as written at each asking, at every view of it, until it has rested.
    #[test]
    fn a_block_just_written_rests() {
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        let rests = |rests: bool| REST_IN_TEST.set(std::time::Duration::from_secs(if rests { 3600 } else { 0 }));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        rests(true);
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "nothing written: as it was");
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
            assert!(writable(two), "no fault for the next write");
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK) && !published(one, one + BLOCK));
            unsafe { ((two + 8) as *mut u8).write(1) };
        }
        rests(false);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What is put in beside a guard is told at every view, once, and the
    /// block stays read-only; until it has had its share.
    #[test]
    fn what_the_title_puts_in_beside_a_guard_is_told() {
        let (section, one, two) = two_views(BLOCK);
        crate::title_memory_section(section, BLOCK as u64, true);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        assert!(writes(one, one + BLOCK, true).is_some() && writes(two, two + BLOCK, true).is_some());
        put_count(one / BLOCK).store(0, std::sync::atomic::Ordering::Relaxed);
        let put = |byte: u8| loop {
            // SAFETY: a byte of the section's only page.
            let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(byte) });
            // (Other tests hold changes of mapping.)
            if done != Beside::Cannot {
                return done;
            }
        };
        for round in 1..4 {
            assert_eq!(put(round), Beside::Done);
            // SAFETY: the view the title reads it by.
            assert_eq!(unsafe { ((two + 100) as *const u8).read_volatile() }, round);
            assert!(!writable(one) && !writable(two) && !published(one, one + BLOCK) && !published(two, two + BLOCK));
            for view in [two, one] {
                assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
                assert_eq!(guard(view, view + BLOCK), Some(Vec::new()));
            }
        }
        for _ in 0..crate::titlewrite::MOST {
            assert_eq!(put(9), Beside::Done);
        }
        assert_eq!(put(9), Beside::Full);
        // A refresh between gives it its share again.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(put(9), Beside::Done);
        // Opened by a fault, it is told by that.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        // SAFETY: a view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(put_beside(one / BLOCK, 1, |_| panic!("it is not guarded")), Beside::Cannot);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
        crate::title_memory_section_gone(section);
    }

    /// Stores that fault, and copies, as the title makes them: what is there
    /// after, the block's guard and what the next asking says.
    #[test]
    fn stores_and_copies_of_the_title_leave_the_guard() {
        use std::sync::atomic::{AtomicU32, Ordering};
        unsafe extern "system-unwind" fn real(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            // SAFETY: by the caller.
            unsafe { std::ptr::copy(from, to, n) };
            to
        }
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        crate::title_memory_section(section, SIZE as u64, true);
        let pages = |view: usize| vec![view / PAGE, view / PAGE + 1];
        assert_eq!(guard(one, one + SIZE), Some(pages(one)));
        assert_eq!(guard(two, two + SIZE), Some(pages(two)));
        let copy = crate::titlewrite::import("memcpy", real as *const () as usize);
        crate::titlewrite::ON_IN_TEST.set(true);
        let copy = if copy == real as *const () as usize {
            crate::titlewrite::copy_for_test(real as *const () as usize)
        } else {
            copy
        };
        // SAFETY: of that signature.
        let copy: unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = unsafe { std::mem::transmute(copy) };
        // No change of mapping meanwhile but the other tests' moments of it:
        // a store that meets one opens the block, as before.
        let mut kept = 0;
        let quiet = || {
            while title_memory_reading_now().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        for round in 1..200u32 {
            quiet();
            // SAFETY (all): words of the view.
            unsafe { ((one + 64) as *mut u32).write_volatile(round) };
            let was = unsafe { AtomicU32::from_ptr((two + 64) as *mut u32) }.fetch_sub(1, Ordering::SeqCst);
            assert_eq!((was, unsafe { ((one + 64) as *const u32).read_volatile() }), (round, round - 1));
            let bytes = vec![round as u8; 3000 + round as usize];
            // Over the end of the first block.
            assert_eq!(unsafe { copy((one + BLOCK - 1000) as *mut u8, bytes.as_ptr(), bytes.len()) } as usize, one + BLOCK - 1000);
            let there = unsafe { std::slice::from_raw_parts((two + BLOCK - 1000) as *const u8, bytes.len()) };
            assert!(there == bytes && unsafe { ((two + BLOCK + 2000 + round as usize) as *const u8).read_volatile() } != round as u8);
            kept += usize::from(!writable(one) && !writable(two));
            for view in [one, two] {
                assert_eq!(guard(view, view + SIZE), Some(pages(view)), "round {round}");
                assert_eq!(guard(view, view + SIZE), Some(Vec::new()), "round {round}");
            }
        }
        assert!(kept > 10, "the guard stayed {kept} times: {:?}", crate::titlewrite::DONE);
        // What is there already is not written: nothing to tell.
        for k in 0..10 {
            // SAFETY (all): as above.
            unsafe { ((one + 64) as *mut u32).write_volatile(198) };
            let same = unsafe { std::slice::from_raw_parts((one + BLOCK - 900) as *const u8, 1500) }.to_vec();
            unsafe { copy((one + BLOCK - 900) as *mut u8, same.as_ptr(), same.len()) };
            assert!(!writable(one) && !writable(two), "{k}");
        }
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        // Many stores to a block: it is opened.
        quiet();
        for k in 0..20 {
            unsafe { ((one + 128 + k * 4) as *mut u32).write_volatile(7) };
        }
        assert!(writable(one));
        crate::titlewrite::ON_IN_TEST.set(false);
        drop_views(section, &[one, two], SIZE);
        crate::title_memory_section_gone(section);
    }

    /// Of a page taken before, what is taken again is the kernel's pages
    /// written since; where they are not known, all of it.
    #[test]
    fn what_is_taken_again_is_what_was_written() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            // SAFETY: committed pages of ours.
            unsafe { ((p + at) as *mut u8).write_volatile(1) }
        };
        let tracked = track(p, 4 * PAGE, false).expect("watched");
        // (Other tests' memory was here.)
        (0..4).for_each(|page| write(page * PAGE + 5));
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p, p + 4 * PAGE)], "never taken");
        assert!(tracked.take(p, p + 4 * PAGE).is_empty());
        write(PAGE + 5000);
        write(PAGE + 8192);
        write(PAGE + 65535);
        write(2 * PAGE);
        assert_eq!(
            tracked.take(p, p + 4 * PAGE),
            [(p + PAGE + 4096, p + PAGE + 3 * 4096), (p + 2 * PAGE - 4096, p + 2 * PAGE + 4096)]
        );
        write(2 * PAGE + 70);
        // Two askings' writes are in what is taken after both.
        assert!(writes(p, p + 4 * PAGE, false).is_some());
        write(2 * PAGE + 9000);
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p + 2 * PAGE, p + 2 * PAGE + 4096), (p + 2 * PAGE + 8192, p + 2 * PAGE + 12288)]);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The frames pages were last landed in.
    #[test]
    fn landed_pages_are_known_by_their_frame() {
        static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);
        let landed = &LANDED;
        for page in [0, 5, Landed::PAGES - 1, Landed::PAGES, 7 * Landed::PAGES + 3] {
            assert!(!landed.since(page, 0, 100));
            landed.note(page, 100);
            assert!(landed.since(page, 100, 100) && landed.since(page, 0, 100) && landed.since(page, 90, 110));
            assert!(!landed.since(page, 101, 110));
            landed.note(page, 0x1_0000_0005);
            assert!(landed.since(page, 0x1_0000_0000, 0x1_0000_0007) && !landed.since(page, 0x1_0000_0006, 0x1_0000_0007));
            assert!(!landed.since(page + 1, 0, 0x1_0000_0007));
        }
        landed.note(usize::MAX / 4096, 1);
        assert!(!landed.since(usize::MAX / 4096, 0, 1));
    }

    /// The set of blocks against another of the same.
    #[test]
    fn blocks_are_a_set() {
        let (set, mut other) = (Blocks::new(), BTreeSet::new());
        let mut seed = 1u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..40_000 {
            // About the ends of pieces and words.
            let block = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
            if next(3) == 0 {
                assert_eq!(set.remove(block), other.remove(&block));
            } else {
                assert_eq!(set.insert(block), other.insert(block));
            }
            assert_eq!(set.contains(block), other.contains(&block));
            if round % 64 == 0 {
                let a = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
                let b = a + [next(10), next(300), 2 * Blocks::IN_PIECE + next(100)][next(3)];
                assert!(set.range(a..b).eq(other.range(a..b).copied()), "{a}..{b}");
                assert!(set.range(a..).eq(other.range(a..).copied()) && set.range(..).eq(other.iter().copied()));
                assert!(set.range(a..=b).eq(other.range(a..=b).copied()));
                assert_eq!(set.len(), other.len());
            }
        }
        assert_eq!(set.range(5..usize::MAX).next(), other.range(5..).next().copied());
    }

    /// What is known of a block by its bit is so at every view of its page:
    /// the write through one takes the bits of all.
    #[test]
    fn bits_go_at_every_view() {
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let ask = |at: usize| writes(at, at + SIZE, true).expect("a view");
        for at in [one, two, one, two] {
            ask(at);
        }
        assert!(published(one, one + SIZE) && published(two, two + SIZE));
        let (before, _) = ask(two);
        // SAFETY: the first view, opened by the handler.
        unsafe { ((one + BLOCK + 8) as *mut u8).write(1) };
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK), "the other block is as it was");
        assert!(!published(one + BLOCK, one + SIZE) && !published(two + BLOCK, two + SIZE));
        let told = |at: usize| ask(at).1.iter().find(|w| w.0 == (at + BLOCK) / PAGE).map_or(0, |w| w.1);
        assert!(told(two) > before && told(one) > before);
        drop_views(section, &[one, two], SIZE);
    }

    /// While the kernel writes through one view, the same page at another
    /// is told as written at every asking, and the first is not guarded.
    #[test]
    fn what_the_kernel_writes_through_is_not_guarded_for_another_view() {
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        let writing = kernel_writing(two, 100);
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]), "the kernel may be writing it");
            assert!(writable(two));
        }
        assert!(!written_since_taken(one, 8), "by whom is not known");
        drop(writing);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // SAFETY: opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What shaders wrote, put in past the guards and told at one view, is
    /// told at the others, whose copies have not got it; and so is what we
    /// wrote while a submission's one asking stands.
    #[test]
    fn what_is_put_in_beside_the_guards_is_told_at_every_view() {
        let (section, one, two) = two_views(BLOCK);
        writes(two, two + BLOCK, true).expect("a view");
        let (before, _) = writes(two, two + BLOCK, true).expect("a view");
        assert!(published(two, two + BLOCK));
        landed_beside(&[one / 4096 + 3], &[(one + 3 * 4096, 16)]);
        let (_, told) = writes(two, two + BLOCK, true).expect("a view");
        assert!(told.iter().any(|w| w.0 == two / PAGE && w.1 > before), "{told:?} after {before}");
        assert!(landed_lately(two + 3 * 4096, 16, 1) && !landed_lately(two + 4 * 4096, 16, 1));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A view is cut in two by the runtime: until that is done, its pages
    /// count as written wherever else they are shown.
    #[test]
    fn a_view_being_split_leaves_its_pages_unguarded_elsewhere() {
        const SIZE: usize = 3 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages: Vec<usize> = (0..3).map(|k| one / PAGE + k).collect();
        assert_eq!(guard(one, one + SIZE), Some(pages.clone()));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        let changing = title_memory_remapping();
        title_memory_splitting(two, SIZE);
        title_memory_unmapping(two, SIZE);
        for _ in 0..2 {
            assert_eq!(guard(one, one + SIZE), Some(pages.clone()), "written through the part that stays");
        }
        // The first and last page stay mapped.
        for k in [0, 2] {
            title_memory_remapped(two + k * BLOCK, BLOCK);
            crate::inplace::title_memory_view(two + k * BLOCK, BLOCK, section, (k * BLOCK) as u64);
        }
        drop(changing);
        assert_eq!(guard(one, one + SIZE), Some(pages));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert!(!writable(two) && writable(two + BLOCK) && !writable(two + 2 * BLOCK));
        drop_views(section, &[one, two], SIZE);
    }

    /// A page shown in more than `MANY_VIEWS` views is guarded at each by
    /// itself: the others stay writable, and nothing looks through them all.
    #[test]
    fn a_page_of_many_views_is_guarded_one_view_at_a_time() {
        let (section, one, two) = two_views(BLOCK);
        let filler = one + (1 << 45);
        for n in 0..MANY_VIEWS {
            crate::inplace::title_memory_view(filler + n * BLOCK, BLOCK, section, 0);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        assert!(writable(two), "another view of it is left alone");
        // SAFETY: the guarded view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        title_memory_remapped(filler, MANY_VIEWS * BLOCK);
        drop_views(section, &[one, two], BLOCK);
    }

    /// A write or mapping that runs past the end of the address space (a
    /// title's `fread` with a huge count) covers up to the end; the sum used
    /// to overflow. Up there no test has guarded blocks.
    #[test]
    fn ranges_past_the_address_space_end_do_not_overflow() {
        let top = usize::MAX - 16;
        writing(top, PAGE);
        title_memory_remapped(top, usize::MAX);
    }
}

/// (V2, `DILIH_SOFT_VIEWS`) A runtime that keeps views in its books alone,
/// for tests: one set of hooks for the test process.
#[cfg(test)]
mod soft_tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
        MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, MapViewOfFile3, PAGE_NOACCESS, PAGE_READONLY,
        PAGE_READWRITE, UnmapViewOfFile, VirtualAlloc2, VirtualFree,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// What the test runtime keeps in its books alone: address, section,
    /// offset, and where the page's bytes are (our view of the section).
    static IN_BOOKS: Mutex<Vec<(usize, usize, u64, usize)>> = Mutex::new(Vec::new());

    fn books() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            use_soft_views(SoftViews {
                read: |at, to, len| {
                    let books = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(&(base, _, _, bytes)) = books.iter().find(|v| (v.0..v.0 + BLOCK).contains(&at)) {
                        let n = (base + BLOCK - at).min(len);
                        // SAFETY: our view of the page, and room for `len` bytes.
                        unsafe { std::ptr::copy_nonoverlapping((bytes + at - base) as *const u8, to, n) };
                        return (true, n);
                    }
                    let next = books.iter().map(|v| v.0).filter(|&base| base > at).min();
                    (false, next.map_or(len, |next| (next - at).min(len)))
                },
                make_real: |at, len, read_only, _| {
                    let mut books = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                    let mut any = false;
                    books.retain(|&(base, section, offset, _)| {
                        if base + BLOCK <= at || base >= at + len.max(1) {
                            return true;
                        }
                        // SAFETY: the section over the view's own placeholder.
                        let view = unsafe {
                            MapViewOfFile3(section as _, GetCurrentProcess(), base as _, offset, BLOCK, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0)
                        };
                        assert_eq!(view.Value as usize, base);
                        if read_only(base / BLOCK) {
                            let mut old = 0;
                            // SAFETY: the view just mapped.
                            assert_ne!(unsafe { windows_sys::Win32::System::Memory::VirtualProtect(base as _, BLOCK, PAGE_READONLY, &mut old) }, 0);
                        }
                        soft_view_real(base, BLOCK);
                        any = true;
                        false
                    });
                    any
                },
                verify: |_, _| (0, 0),
            });
        });
    }

    /// A view kept in the books alone: read from its page, committed as far
    /// as a texture goes, guarded in the books (told once, then clean, never
    /// absent); made real read-only since it is guarded, a write through it
    /// faults, opens it and is reported; a direct read of the other one makes
    /// it real (read-only too, guarded) and reads the page.
    #[test]
    fn a_view_in_the_books_alone_is_read_guarded_and_made_real() {
        const SIZE: usize = 2 * BLOCK;
        books();
        // SAFETY: a pagefile section of two blocks with a view of ours, and a
        // placeholder of two cut in two.
        let (section, real, soft) = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let real = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
            assert_ne!(real, 0);
            for i in 0..SIZE {
                ((real + i) as *mut u8).write((i / 7) as u8);
            }
            let soft = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                SIZE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(soft, 0);
            assert_ne!(VirtualFree(soft as _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 0);
            (section as usize, real, soft)
        };
        // As the runtime tells of them: known as in the books first.
        IN_BOOKS.lock().unwrap().extend([(soft, section, 0, real), (soft + BLOCK, section, BLOCK as u64, real + BLOCK)]);
        soft_view_noted(soft, SIZE);
        title_memory_remapped(soft, SIZE);
        crate::inplace::title_memory_view(soft, SIZE, section, 0);
        // Read from the pages, across both views and on into nothing.
        let mut out = vec![0u8; SIZE - 100];
        assert!(crate::host::read_into((soft + 100) as *const u8, &mut out));
        assert!(out.iter().enumerate().all(|(i, &b)| b == ((i + 100) / 7) as u8));
        assert!(crate::texture::committed(soft as *const u8, SIZE));
        // Guarded in the books: told once, then clean; there, not absent.
        let blocks = vec![soft / BLOCK, soft / BLOCK + 1];
        assert_eq!(guard(soft, soft + SIZE), Some(blocks));
        assert_eq!(guard(soft, soft + SIZE), Some(Vec::new()));
        assert!(guards().absent.range(soft / BLOCK..soft / BLOCK + 2).next().is_none());
        // Made real (a write of ours is coming): read-only, as guarded.
        assert!(soft_make_real(soft, 1, SOFT_BY_OUR_WRITE));
        assert!(!soft_any(soft, BLOCK) && soft_any(soft + BLOCK, BLOCK));
        assert!(!writable(soft));
        // A write through it faults, opens it and is reported.
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((soft + 8) as *mut u8).write_volatile(0xee) };
        assert_eq!(guard(soft, soft + BLOCK), Some(vec![soft / BLOCK]));
        // SAFETY: the same page in our view.
        assert_eq!(unsafe { ((real + 8) as *const u8).read() }, 0xee);
        // A direct read of the other: the handler makes it real and reads.
        // SAFETY: made real by the read's fault.
        assert_eq!(unsafe { ((soft + BLOCK + 70) as *const u8).read_volatile() }, ((BLOCK + 70) / 7) as u8);
        assert!(!soft_any(soft, SIZE));
        for at in [soft, soft + BLOCK] {
            title_memory_unmapping(at, BLOCK);
            soft_view_gone(at, BLOCK);
            // SAFETY: views mapped above.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }
        // SAFETY: our view and the section's last handle.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: real as *mut _ });
            windows_sys::Win32::Foundation::CloseHandle(section as _);
        }
    }
}

#[cfg(test)]
mod mapping_tests {
    use super::{title_memory_reading, title_memory_remapping};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A change of mapping waits for a read in place that is under way, and
    /// a read in place waits for a change of mapping.
    #[test]
    fn reads_in_place_and_remappings_wait_for_each_other() {
        // A reader holds; the change does not begin until it lets go.
        let changed = Arc::new(AtomicBool::new(false));
        let reading = title_memory_reading();
        let (began, wait) = mpsc::channel();
        let change = {
            let changed = changed.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _changing = title_memory_remapping();
                changed.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!changed.load(Ordering::SeqCst), "the mapping changed under a read in place");
        drop(reading);
        change.join().unwrap();
        assert!(changed.load(Ordering::SeqCst));
        // A change holds; the read does not begin until it is done.
        let read = Arc::new(AtomicBool::new(false));
        let changing = title_memory_remapping();
        let (began, wait) = mpsc::channel();
        let reader = {
            let read = read.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _reading = title_memory_reading();
                read.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!read.load(Ordering::SeqCst), "a read in place began during a change of mapping");
        drop(changing);
        reader.join().unwrap();
        assert!(read.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod many_askers_tests {
    use super::{PAGE, writes};
    use windows_sys::Win32::System::Memory::*;

    /// Threads that write pages and ask about overlapping ranges at the same
    /// time: whoever wrote a page before asking is told of that write (by
    /// its own asking or by one that took the kernel's answer before it).
    #[test]
    fn no_write_is_lost_between_askers() {
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 48;
        const THREADS: usize = 8;
        // SAFETY: a reservation of our own, freed at the end.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert!(at != 0 && at.is_multiple_of(PAGE));
        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    let mut last = [0u64; PAGES];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..4000 {
                        let page = next(PAGES);
                        let from = page - next(page.min(12) + 1);
                        let to = page + 1 + next((PAGES - page).min(12));
                        // SAFETY: committed memory of ours; what the racing
                        // writers leave in it does not matter.
                        unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// The same of view memory, which is guarded: what its bits answer
    /// misses no write either, however often blocks are opened and guarded
    /// again between.
    #[test]
    fn no_write_to_views_is_lost_between_askers() {
        writes_to_views_are_not_lost::<1>(0, false);
    }

    /// The same with blocks that rest after a write ([`super::rest`]).
    #[test]
    fn no_write_to_resting_views_is_lost_between_askers() {
        writes_to_views_are_not_lost::<1>(50, false);
        writes_to_views_are_not_lost::<3>(50, false);
    }

    /// The same of pages shown at three addresses, each of which has copies
    /// of its own: a write through any of them, or put past the guards, is
    /// told at all. A fourth view comes and goes meanwhile, and is written
    /// too. (The first assertion fails within a few rounds if a guard holds
    /// for one address only, `DILIH_VIEW_GUARD=0`.)
    #[test]
    fn no_write_through_another_view_is_lost_between_askers() {
        writes_to_views_are_not_lost::<3>(0, false);
    }

    /// The same with half the writers' faults opening their blocks without the guards' lock
    /// (`DILIH_FAULT_UNLOCKED`), beside faults that take it, askings, a view that comes and
    /// goes, and blocks that rest.
    #[test]
    fn no_write_is_lost_with_faults_that_take_no_lock() {
        writes_to_views_are_not_lost::<1>(0, true);
        writes_to_views_are_not_lost::<3>(0, true);
        writes_to_views_are_not_lost::<3>(50, true);
    }

    /// (`DILIH_CLEAN_MIRROR`, `DILIH_GUARDS_FAST`) The same with publishing and the guard's first
    /// look made with no lock, and protections changed after the lock is let go, beside faults that
    /// open blocks without it: five rounds, `verify` and `1` in turn (HotScarlett's stress test of
    /// the arming crashed 2 of 5 runs before its claim was ported; a protection left on a block the
    /// books opened crashes the writer here too).
    #[test]
    fn no_write_is_lost_with_lock_free_publish_and_late_arming() {
        for round in 0..5 {
            let mode = if round % 2 == 0 { "verify" } else { "1" };
            crate::live::set_for_test("DILIH_CLEAN_MIRROR", Some(mode));
            crate::live::set_for_test("DILIH_GUARDS_FAST", Some(mode));
            writes_to_views_are_not_lost::<1>(0, true);
            writes_to_views_are_not_lost::<3>(0, true);
            writes_to_views_are_not_lost::<1>(50, true);
            writes_to_views_are_not_lost::<1>(0, false);
        }
        crate::live::set_for_test("DILIH_CLEAN_MIRROR", None);
        crate::live::set_for_test("DILIH_GUARDS_FAST", None);
        assert_eq!(super::guardsfast::bad_ever(), 0, "armed blocks not as the books say");
        assert_eq!(super::cleanmirror::mirror_ever(), 0, "mirrors apart from the sets");
    }

    fn writes_to_views_are_not_lost<const VIEWS: usize>(rest: u64, loose: bool) {
        let rest = std::time::Duration::from_micros(rest);
        const PAGES: usize = 12;
        const THREADS: usize = 8;
        // SAFETY: views of a section of our own.
        let (section, all): (usize, [usize; VIEWS]) = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            crate::title_memory_section(section as usize, (PAGES * PAGE) as u64, true);
            let all = std::array::from_fn(|_| {
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
                assert!(at != 0 && at.is_multiple_of(PAGE));
                super::title_memory_remapped(at, PAGES * PAGE);
                crate::title_memory_view(at, PAGES * PAGE, section as usize, 0);
                at
            });
            (section as usize, all)
        };
        let by_bits = std::sync::atomic::AtomicUsize::new(0);
        let past = std::sync::atomic::AtomicUsize::new(0);
        let title_beside = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            if VIEWS > 1 {
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    let mut last = [0u64; VIEWS];
                    for round in 0..300usize {
                        let (page, asked) = (round * 5 % PAGES, round % VIEWS);
                        // SAFETY (all): a view of one page of the section,
                        // this thread's alone.
                        let one = unsafe {
                            MapViewOfFile(section as _, FILE_MAP_WRITE, 0, (page * PAGE) as u32, PAGE).Value as usize
                        };
                        assert_ne!(one, 0);
                        super::title_memory_remapped(one, PAGE);
                        crate::title_memory_view(one, PAGE, section, (page * PAGE) as u64);
                        unsafe { ((one + THREADS * 8) as *mut u64).write_volatile(round as u64) };
                        let (now, written) =
                            writes(all[asked] + page * PAGE, all[asked] + (page + 1) * PAGE, true).expect("a view");
                        let number = written.first().map_or(0, |w| w.1);
                        assert!(number > last[asked], "page {page}, through a new view: {number} is not after {}", last[asked]);
                        last[asked] = now.max(last[asked]);
                        {
                            let _changing = super::title_memory_remapping();
                            super::title_memory_unmapping(one, PAGE);
                        }
                        // After the change, which leaves the address alone:
                        // no other test's view is mapped there meanwhile.
                        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: one as *mut _ }) };
                        last = [last[asked]; VIEWS];
                    }
                });
            }
            for t in 0..THREADS {
                let (by_bits, past, title_beside) = (&by_bits, &past, &title_beside);
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    // (Half the writers open their blocks loose, half the locked way.)
                    super::LOOSE_IN_TEST.set(loose && t % 2 == 0);
                    let mut last = [[0u64; PAGES]; VIEWS];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..500 {
                        let page = next(PAGES);
                        let from = page - next(page.min(3) + 1);
                        let to = page + 1 + next((PAGES - page).min(3));
                        // Written through one view, asked about at another.
                        let (through, asked) = (all[next(VIEWS)], next(VIEWS));
                        #[allow(unused_assignments)]
                        let mut how = 0;
                        let (at, last) = (all[asked], &mut last[asked]);
                        if next(4) != 0 {
                            // As in the test above, or after a word of ours,
                            // or past the guard.
                            let word = through + page * PAGE + t * 8;
                            // SAFETY (both): as above.
                            // (Waited for: other tests hold changes of mapping.)
                            // (Some as a copy of the title's, or a store of it, does.)
                            if next(3) == 0
                                && super::put_beside(word / PAGE, 1, |delta| unsafe {
                                    (word.wrapping_add(delta) as *mut u64).write_volatile(3);
                                }) == super::Beside::Done
                            {
                                title_beside.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                                let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                                assert!(number > last[page], "page {page}, beside: {number} is not after {}", last[page]);
                                for l in &mut last[from..to] {
                                    *l = now;
                                }
                                continue;
                            }
                            let reading = (next(3) == 0).then(super::title_memory_reading);
                            how = usize::from(reading.is_some());
                            let beside = reading.as_ref().and_then(|_| crate::inplace::beside(word, 8));
                            if let Some(to) = beside {
                                unsafe { (to as *mut u64).write_volatile(2) };
                                super::landed_beside(&[word / 4096], &[(word, 8)]);
                                past.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                assert_eq!(unsafe { (word as *const u64).read_volatile() }, 2, "put elsewhere");
                            } else {
                                how += 2;
                                if next(4) == 0 {
                                    super::writing(word, 8);
                                    how += 4;
                                }
                                unsafe { (word as *mut u64).write_volatile(1) };
                            }
                        } else {
                            // Nothing written: what is asked counts as before.
                            by_bits.fetch_add(
                                usize::from(super::published(at + from * PAGE, at + to * PAGE)),
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            let (now, _) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                            for l in &mut last[from..to] {
                                *l = now;
                            }
                            continue;
                        }
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(
                            number > last[page],
                            "{VIEWS} views, page {page}, through {:x} ({how}), asked at {:x}: {number} is not after {}",
                            through / PAGE + page,
                            at / PAGE + page,
                            last[page]
                        );
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        assert!(past.into_inner() > 0, "nothing was put past the guards");
        assert!(title_beside.into_inner() > 0, "nothing of the title's was put in beside the guards");
        // (The view stays: at its address other tests' memory would be told
        // of these writes.)
    }

    /// A range of a placeholder with views in it is known whole, its holes
    /// among it, until something is mapped into one, unmapped from it or
    /// allocated there. A hole that is no placeholder's is asked about.
    #[test]
    fn holes_are_known_until_the_runtime_tells() {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 8;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section)
        };
        let map = |block: usize| unsafe {
            let to = at + block * PAGE;
            VirtualFree(to as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            let view = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                to as *const _,
                (block * PAGE) as u64,
                PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, to);
            super::title_memory_remapped(to, PAGE);
        };
        map(1);
        map(5);
        assert!(super::placeholder(at / PAGE) && super::placeholder(at / PAGE + 7) && !super::placeholder(at / PAGE + 5));
        let end = at + BLOCKS * PAGE;
        let ask = |since: u64| -> (u64, Vec<usize>) {
            let (now, written) = writes(at, end, true).expect("a view");
            (now, written.into_iter().filter(|w| w.1 > since).map(|w| w.0 - at / PAGE).collect())
        };
        let (first, all) = ask(0);
        assert_eq!(all, (0..BLOCKS).collect::<Vec<_>>());
        assert!(super::published(at, end), "with its holes");
        // Written; mapped into; unmapped.
        unsafe { ((at + 5 * PAGE) as *mut u8).write_volatile(1) };
        assert!(!super::published(at, end));
        let (second, all) = ask(first);
        assert_eq!(all, [5]);
        map(2);
        assert!(!super::published(at, end));
        let (third, all) = ask(second);
        assert_eq!(all, [2]);
        unsafe { ((at + 2 * PAGE) as *mut u8).write_volatile(1) };
        let (fourth, all) = ask(third);
        assert_eq!(all, [2]);
        super::title_memory_unmapping(at + 5 * PAGE, PAGE);
        unsafe {
            let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: (at + 5 * PAGE) as *mut _ };
            UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER);
        }
        let (fifth, all) = ask(fourth);
        assert_eq!(all, [5]);
        assert!(super::published(at, end));
        // Told of memory there, though there is none: asked about again.
        super::title_memory_allocated(at, PAGE);
        assert!(!super::published(at, end));
        let (_, all) = ask(fifth);
        assert_eq!(all, []);
        // A reservation of the ordinary kind is no placeholder.
        let plain = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(!super::placeholder(plain / PAGE));
        super::look_at_holes();
        assert!(!super::published(at, end), "block 0 stays asked about");
        assert!(super::published(at + PAGE, end), "the others are as they were");
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// Pages mapped into a placeholder, written and unmapped again, each by a
    /// thread of its own as the runtime does it, while others ask about all
    /// of it: what was written, and that a page came or went, is told to
    /// whoever asks after it, and blocks are known by their bits meanwhile.
    #[test]
    fn no_mapping_is_lost_between_askers() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 12;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            for block in 0..BLOCKS - 1 {
                VirtualFree((at + block * PAGE) as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            }
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section as usize)
        };
        let end = at + BLOCKS * PAGE;
        let (stop, by_bits) = (AtomicBool::new(false), AtomicUsize::new(0));
        let number = |written: &[(usize, u64)], block: usize| written.iter().find(|w| w.0 == at / PAGE + block).map_or(0, |w| w.1);
        std::thread::scope(|s| {
            let mappers: Vec<_> = (0..4usize)
                .map(|t| {
                    let number = &number;
                    s.spawn(move || {
                        for round in 0..120 {
                            let block = t * 3 + round % 3;
                            let to = at + block * PAGE;
                            let (before, _) = writes(at, end, true).expect("a view");
                            unsafe {
                                let view = MapViewOfFile3(
                                    section as _,
                                    GetCurrentProcess(),
                                    to as *const _,
                                    (block * PAGE) as u64,
                                    PAGE,
                                    MEM_REPLACE_PLACEHOLDER,
                                    PAGE_READWRITE,
                                    std::ptr::null_mut(),
                                    0,
                                );
                                assert_eq!(view.Value as usize, to);
                                super::title_memory_remapped(to, PAGE);
                                (to as *mut u8).write_volatile(round as u8);
                            }
                            let (mapped, written) = writes(at, end, true).expect("a view");
                            assert!(number(&written, block) > before, "mapped and written: not told");
                            unsafe { ((to + 9) as *mut u8).write_volatile(round as u8) };
                            let (again, written) = writes(to, to + PAGE, true).expect("a view");
                            assert!(number(&written, block) > mapped, "written again: not told");
                            {
                                // As the runtime unmaps: in a change. An asking that looked
                                // while the view was going would find no placeholder there
                                // yet, and note the block a hole it must look at ever after
                                // (#100).
                                let _changing = super::title_memory_remapping();
                                super::title_memory_unmapping(to, PAGE);
                                let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: to as *mut _ };
                                // SAFETY: the view mapped above.
                                assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
                            }
                            let _ = again;
                        }
                    })
                })
                .collect();
            for t in 0..3usize {
                let (stop, by_bits) = (&stop, &by_bits);
                s.spawn(move || {
                    let mut k = t;
                    while !stop.load(Ordering::Relaxed) {
                        k = (k * 5 + 3) % 64;
                        let (from, to) = (at + k % 6 * PAGE, end - k / 8 % 5 * PAGE);
                        by_bits.fetch_add(usize::from(super::published(from, to)), Ordering::Relaxed);
                        assert!(writes(from, to, true).is_some());
                    }
                });
            }
            let failed = mappers.into_iter().map(|m| m.join()).filter(Result::is_err).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failed, 0);
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        // All unmapped: known whole, and nothing but holes.
        writes(at, end, true).expect("a view");
        assert!(super::published(at, end), "not published: {}", why_not_published(at, BLOCKS));
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// What is known of each block of `[at, at + blocks)` that its bit does
    /// not answer for, for the last check above (#100).
    fn why_not_published(at: usize, blocks: usize) -> String {
        let g = super::guards();
        let first = at / PAGE;
        (first..first + blocks)
            .filter(|&b| !super::PUBLISHED.all(b, b + 1) || super::BESIDE.any(b, b + 1))
            .map(|b| {
                format!(
                    "[block {} beside {} clean {} absent {} held {} protected {} foreign {} uncommitted {} placeholder {}]",
                    b - first,
                    super::BESIDE.any(b, b + 1),
                    g.clean.contains(b),
                    g.absent.contains(b),
                    g.held.contains(b),
                    g.protected.contains(b),
                    g.foreign.contains(&b),
                    super::uncommitted_end(b) > b,
                    super::placeholder(b),
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A block's bit goes with everything that makes it the title's to write,
    /// or forgets it.
    #[test]
    fn bits_go_with_the_guard() {
        // SAFETY: a view of a section of our own, which stays.
        let at = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * PAGE) as u32, std::ptr::null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE).Value as usize
        };
        let end = at + 2 * PAGE;
        let takes: [&dyn Fn(); 4] = [
            &|| super::title_memory_remapped(at, PAGE),
            // SAFETY: the view.
            &|| unsafe { ((at + 8) as *mut u8).write_volatile(1) },
            &|| super::writing(at, 1),
            // (Told again, as of a view mapped there next: it is read-only.)
            &|| {
                super::title_memory_unmapping(at, PAGE);
                assert!(!super::published(at, end), "forgotten");
                super::title_memory_remapped(at, PAGE);
                let mut old = 0;
                // SAFETY: the view.
                unsafe { VirtualProtect(at as *const _, PAGE, PAGE_READWRITE, &mut old) };
            },
        ];
        for (i, take) in takes.iter().enumerate() {
            writes(at, end, true).expect("a view");
            assert!(super::published(at, end), "{i}");
            take();
            assert!(!super::published(at, end), "{i}");
            assert!(super::published(at + PAGE, end), "{i}: the other block");
        }
        super::title_memory_unmapping(at, 2 * PAGE);
    }

    /// A range's bits are all of its blocks', whatever lies beside them.
    #[test]
    fn bits_of_ranges() {
        static BITS: super::Bits = super::Bits::new();
        let blocks = [0usize, 1, 63, 64, 65, 127, 128, 200, 65535, 65536, 65537, 1 << 20, (1 << 31) - 1];
        for &b in &blocks {
            assert!(!BITS.all(b, b + 1));
            BITS.set(b);
            assert!(BITS.all(b, b + 1));
        }
        assert!(BITS.all(0, 2) && BITS.all(63, 66) && BITS.all(127, 129) && BITS.all(65535, 65538));
        assert!(!BITS.all(0, 3) && !BITS.all(62, 64) && !BITS.all(65534, 65536) && !BITS.all(5, 5));
        for b in 300..700 {
            BITS.set(b);
        }
        assert!(BITS.all(300, 700) && !BITS.all(299, 700) && !BITS.all(300, 701));
        BITS.clear(511);
        assert!(!BITS.all(300, 700) && BITS.all(300, 511) && BITS.all(512, 700));
        assert!(!BITS.all(1 << 40, (1 << 40) + 1), "outside the address space");
    }
}

#[cfg(test)]
mod guard_hot_tests {
    use super::{Opened, HOT_IN_TEST};
    use std::time::{Duration, Instant};

    #[test]
    fn hot_blocks_rest_twice_as_long_up_to_the_cap() {
        let rest = Duration::from_millis(3);
        HOT_IN_TEST.set(20);
        let o = |hot| Opened { at: Instant::now(), hot };
        assert_eq!(o(0).rest(rest), rest);
        assert_eq!(o(1).rest(rest), Duration::from_millis(6));
        assert_eq!(o(2).rest(rest), Duration::from_millis(12));
        // Capped at the most.
        assert_eq!(o(3).rest(rest), Duration::from_millis(20));
        assert_eq!(o(16).rest(rest), Duration::from_millis(20));
        // No rest at all: none for hot blocks either.
        assert_eq!(o(5).rest(Duration::ZERO), Duration::ZERO);
        HOT_IN_TEST.set(0);
    }
}

#[cfg(test)]
mod claims_tests {
    use super::Claims;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Two threads never hold the claim of one block at once, whatever else they claim.
    #[test]
    fn a_block_is_claimed_by_one_thread_at_a_time() {
        static INSIDE: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        const BLOCK: usize = 0x7123_4567;
        let threads: Vec<_> = (0..6)
            .map(|t| {
                std::thread::spawn(move || {
                    for i in 0..2_000 {
                        // Sometimes with a lower and a higher block too, always in order.
                        let blocks: Vec<usize> = match (t + i) % 3 {
                            0 => vec![BLOCK],
                            1 => vec![BLOCK - 1, BLOCK],
                            _ => vec![BLOCK, BLOCK + 1 + t],
                        };
                        let _claims = Claims::wait_for(&blocks);
                        let now = INSIDE.fetch_add(1, Ordering::SeqCst) + 1;
                        MOST.fetch_max(now, Ordering::SeqCst);
                        std::hint::spin_loop();
                        INSIDE.fetch_sub(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(MOST.load(Ordering::SeqCst), 1);
        assert!(!super::BUSY.any(BLOCK - 1, BLOCK + 8), "every claim let go");
    }
}

#[cfg(test)]
mod loose_tests {
    //! (`DILIH_FAULT_UNLOCKED`) The bits of a loose opening and their settling, on guards of the
    //! test's own and blocks far from any memory of other tests (no protection is changed).
    use super::{
        ALIAS_SEEN, BESIDE, Blocks, Guards, LOOSE, LOOSE_DONE, LOOSE_TOLD, LooseOpen, PROTECTED, PUBLISHED, again_loose_at,
        loose_unsettled, settle_list, took_over,
    };
    use std::time::{Duration, Instant};

    /// Guards of a test's own, empty.
    macro_rules! own_guards {
        () => {
            Guards {
                protected: Blocks::new(),
                clean: Blocks::new(),
                absent: Blocks::new(),
                held: Blocks::new(),
                foreign: std::collections::BTreeSet::new(),
                kernel: Vec::new(),
                changing: Vec::new(),
                aliased: Blocks::new(),
                opened: std::sync::Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())),
            }
        };
    }

    /// Guarded and clean, as an asking leaves it: in the notes and by its bits.
    fn guarded(g: &Guards, block: usize) {
        g.protected.insert(block);
        g.clean.insert(block);
        PROTECTED.set(block);
        PUBLISHED.set(block);
    }

    /// What a fault does to the bits before its change of protection (`open_loose`).
    fn taken_loose(block: usize, others: &[usize]) {
        assert_eq!(LOOSE.set_was(block), Some(false), "the block is this fault's");
        assert_eq!(LOOSE.set_was(block), Some(true), "and no other fault's");
        for &other in others {
            LOOSE_TOLD.set(other);
            BESIDE.set(other);
        }
        BESIDE.set(block);
        for &other in others {
            PUBLISHED.clear(other);
        }
        PUBLISHED.clear(block);
    }

    #[test]
    fn only_a_change_from_read_only_opens_the_block() {
        use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_READONLY, PAGE_READWRITE};
        assert!(took_over(true, PAGE_READONLY));
        assert!(!took_over(true, PAGE_READWRITE), "writable already: a guard after it is kept");
        assert!(!took_over(false, PAGE_READONLY), "refused: nothing changed");
        assert!(!took_over(false, PAGE_EXECUTE_READ));
    }

    /// Settled, a block opened loose is as the locked way leaves it: neither guarded nor clean,
    /// nor known by its bits; the other view of its page stays read-only and is not clean; the
    /// block rests from the fault's moment; no bit of the opening is left.
    #[test]
    fn a_settled_opening_takes_the_guards_notes() {
        static G: Guards = own_guards!();
        const B: usize = 0x7300_0040;
        const OTHER: usize = 0x7300_0100;
        guarded(&G, B);
        guarded(&G, OTHER);
        G.alias(B);
        G.alias(OTHER);
        taken_loose(B, &[OTHER]);
        LOOSE_DONE.set(B);
        assert!(loose_unsettled(B, B + 1) && loose_unsettled(OTHER, OTHER + 1));
        assert!(loose_unsettled(B - 3, OTHER + 1), "a range holding them");
        assert!(!PUBLISHED.any(B, B + 1) && !PUBLISHED.any(OTHER, OTHER + 1));
        let at = Instant::now() - Duration::from_millis(1);
        settle_list(&G, vec![LooseOpen { block: B, at, others: vec![OTHER], took: true }]);
        assert!(!G.protected.contains(B) && !G.clean.contains(B) && !PROTECTED.any(B, B + 1) && !PUBLISHED.any(B, B + 1));
        assert!(G.protected.contains(OTHER) && PROTECTED.any(OTHER, OTHER + 1), "the other view stays read-only");
        assert!(!G.clean.contains(OTHER) && !PUBLISHED.any(OTHER, OTHER + 1), "and is not clean");
        assert!(!G.aliased.contains(B) && !ALIAS_SEEN.any(B, B + 1));
        assert!(G.aliased.contains(OTHER) && ALIAS_SEEN.any(OTHER, OTHER + 1));
        assert!(!loose_unsettled(B, B + 1) && !loose_unsettled(OTHER, OTHER + 1) && !LOOSE_DONE.any(B, B + 1));
        assert!(G.opened.lock().unwrap().get(&B).is_some_and(|o| o.at == at), "rests from the fault's moment");
        // Told as written once more by the next asking (its `BESIDE` bit), as a block put in
        // beside its guard.
        assert!(BESIDE.take(B) && BESIDE.take(OTHER));
        G.unalias(OTHER);
        PROTECTED.clear(OTHER);
    }

    /// A fault that found its block writable already did not open it: whatever guarded it after
    /// keeps it (notes, bits, protection), and only the opening's own bits go.
    #[test]
    fn an_opening_that_found_the_block_writable_keeps_the_guard_after_it() {
        static G: Guards = own_guards!();
        const B: usize = 0x7300_0200;
        taken_loose(B, &[]);
        // The guard that was making it read-only meanwhile.
        guarded(&G, B);
        settle_list(&G, vec![LooseOpen { block: B, at: Instant::now(), others: Vec::new(), took: false }]);
        assert!(G.protected.contains(B) && G.clean.contains(B) && PROTECTED.any(B, B + 1));
        assert!(!loose_unsettled(B, B + 1));
        assert!(G.opened.lock().unwrap().get(&B).is_none(), "not noted opened: it is guarded");
        BESIDE.clear(B);
        PROTECTED.clear(B);
        PUBLISHED.clear(B);
    }

    /// An opening settled after a later one the locked way noted already does not move its rest
    /// back.
    #[test]
    fn a_later_opening_keeps_its_moment() {
        static G: Guards = own_guards!();
        const B: usize = 0x7300_0300;
        let later = Instant::now();
        let earlier = later - Duration::from_millis(2);
        G.opened_at(B, later);
        G.opened_at(B, earlier);
        assert!(G.opened.lock().unwrap().get(&B).is_some_and(|o| o.at == later));
    }

    /// A write sent back on the bits' word alone, four times in a row at one address; then the
    /// locked way. Another address starts again.
    #[test]
    fn a_write_is_sent_back_four_times_then_goes_the_locked_way() {
        const AT: usize = 0x7300_0400 * super::BLOCK + 8;
        let now = Instant::now();
        for _ in 0..4 {
            assert!(again_loose_at(AT, now));
        }
        assert!(!again_loose_at(AT, now));
        assert!(again_loose_at(AT, now), "counted anew after going the locked way");
        assert!(again_loose_at(AT + 64, now), "another address");
        for _ in 0..3 {
            assert!(again_loose_at(AT + 64, now));
        }
        assert!(again_loose_at(AT + 64, now + Duration::from_millis(5)), "long after the last: counted anew");
    }

    /// Of threads that try to open one block at once, one at a time owns it.
    #[test]
    fn one_fault_owns_a_block_until_settled() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static INSIDE: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        static OWNED: AtomicUsize = AtomicUsize::new(0);
        const B: usize = 0x7300_0500;
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(|| {
                    for _ in 0..2_000 {
                        if LOOSE.set_was(B) == Some(false) {
                            let now = INSIDE.fetch_add(1, SeqCst) + 1;
                            MOST.fetch_max(now, SeqCst);
                            OWNED.fetch_add(1, SeqCst);
                            std::hint::spin_loop();
                            INSIDE.fetch_sub(1, SeqCst);
                            LOOSE.clear(B);
                        }
                    }
                });
            }
        });
        assert_eq!(MOST.load(SeqCst), 1);
        assert!(OWNED.load(SeqCst) > 0 && !LOOSE.any(B, B + 1));
    }
}

#[cfg(test)]
mod clean_words_tests {
    use super::Blocks;

    /// `Blocks::all` says what counting the range's blocks says: full and
    /// part words, ranges across a piece's end and into pieces never made,
    /// empty ranges.
    #[test]
    fn all_says_what_the_count_says() {
        let blocks = Box::new(Blocks::new());
        let piece = 1usize << 16;
        let base = 5 * piece - 300;
        blocks.insert_all(base..base + 600);
        blocks.remove(base + 450);
        let mut seed = 0x0123_4567_89AB_CDEF_u64;
        for _ in 0..5000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let first = base - 70 + (seed % 800) as usize;
            let last = first + (seed >> 32) as usize % 300;
            let count = blocks.range(first..last).count() == last - first;
            assert_eq!(blocks.all(first, last), count, "{first}..{last}");
        }
        assert!(blocks.all(base + 10, base + 10));
        assert!(blocks.all(base, base + 450) && !blocks.all(base, base + 451));
        assert!(!blocks.all(7 * piece, 7 * piece + 1));
    }
}
