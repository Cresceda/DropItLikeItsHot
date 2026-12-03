//! (`DILIH_BAKE_TRACE=1`, off; `=2` with the terrain's page writes too) The
//! textures a bake draw may pick, and those one frame's draws may pick every
//! few seconds, against what the host holds of them and against the moments
//! of their memory.
//!
//! Why. A bake's pass looks at every due slot of the heap and says which
//! were not all there (`crate::bakemap`, `crate::bakesrc`): 31 times "memory
//! away, the slot shows nothing" in run AO26. Three things could be behind
//! such a line, and nothing logged told them apart:
//!
//! - the slot is none of the bake's (the pass serves the heap, not the draw);
//! - its memory was never mapped, or was unmapped long before;
//! - an order of events: the title mapped it after we looked, or unmapped it
//!   before we did. The pass reads when the draw is translated: at the
//!   title's call, or with lists written down (`crate::list::thin`) on a
//!   thread of ours some time after it, in both cases before the list has
//!   run and so before the fence behind it is set (`crate::queue::behind`:
//!   a signal goes behind the queue's submissions in the line). A source the
//!   title keeps mapped until its fence is therefore there when we read; one
//!   it maps between its draw call and its submission may not be.
//!
//! What it writes down, only with the switch:
//!
//! - [`mapped`], [`unmapped`]: when each 64 KiB page of title memory was last
//!   mapped and last unmapped (the ledger; `crate::inplace`, `crate::watch`).
//! - [`title_submitted`], [`title_signalled`], [`fence_set`]: when the title
//!   submitted a list, asked for a fence, and when the fence reached the
//!   value.
//! - [`bake`]: at a bake draw, once its pass's uploads have run, the slots the
//!   draw names (`crate::draw`, `State::named_slots`: the textures its tables
//!   hold, and every word of its small buffers and constants that is the
//!   number of a slot with a texture view: a guess, a number may name one by
//!   chance) and the slots the pass met not all there. Each as a [`Source`]:
//!   the texture, the view, how much is mapped, a letter a level for bytes,
//!   zeros or pages away ([`letters`]), what the host slot shows, whether the
//!   host copy holds what the memory holds now, and the ledger. Said when
//!   the fence behind the bake's list is set, or two seconds later
//!   ([`frame`]): one line for the bake with its moments, one for each source
//!   that is not whole ([`fault`], [`away_kind`]), one naming the whole ones.
//! - [`census_frame`]: every five seconds the draws of one frame are looked
//!   at the same way (each slot once), and the sources not whole are said
//!   with the programs of the draws that name them: for what no bake draws
//!   (a wall panel that stays black).
//!
//! Costs with the switch: a lock and a few map entries at every mapping
//! call; at the census frame a read of some words per draw and of up to
//! [`CLOSE_BYTES`] of texture memory.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use dilih_formats::texture::Layout;

/// `DILIH_BAKE_TRACE`: 0 (unset or anything else) off, 1 on, 2 with the
/// terrain virtual texture's page writes among the bakes.
fn level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| match std::env::var("DILIH_BAKE_TRACE").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

/// Whether anything is written down.
pub(crate) fn on() -> bool {
    level() != 0
}

/// Whether the terrain's page writes are traced as bakes too.
pub(crate) fn page_writes() -> bool {
    level() == 2
}

/// Microseconds since the first call; never 0.
pub(crate) fn now_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64 + 1
}

/// The ledger's page: the runtime maps and unmaps title memory by these.
const PAGE: u64 = 64 << 10;
/// A change of more bytes than this is kept as a range, not page by page
/// (an allocation of address space), and so many of them at most.
const WIDE: u64 = 1 << 32;
const WIDE_MOST: usize = 256;

/// When a page was last mapped and last unmapped (microseconds, [`now_us`];
/// 0: never since the start).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Page {
    mapped: u64,
    unmapped: u64,
}

/// What the ledger says of a range of title memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Times {
    /// The last time a page of it was mapped, and the last time one was
    /// unmapped (0: none since the start).
    pub mapped: u64,
    pub unmapped: u64,
    /// Its pages; those never mapped since the start; those whose last
    /// change was an unmapping (or that were never mapped).
    pub pages: u32,
    pub never: u32,
    pub away: u32,
}

/// When the title's memory was last mapped and unmapped.
#[derive(Default)]
struct Ledger {
    pages: HashMap<u64, Page>,
    /// Changes of more than [`WIDE`] bytes: start, end, when, whether a mapping.
    wide: VecDeque<(u64, u64, u64, bool)>,
}

impl Ledger {
    /// `[at, at + len)` was mapped (`map`) or unmapped at `us`.
    fn note(&mut self, at: u64, len: u64, us: u64, map: bool) {
        if len == 0 {
            return;
        }
        if len > WIDE {
            if self.wide.len() >= WIDE_MOST {
                self.wide.pop_front();
            }
            self.wide.push_back((at, at.saturating_add(len), us, map));
            return;
        }
        for page in at / PAGE..=(at.saturating_add(len) - 1) / PAGE {
            let p = self.pages.entry(page).or_default();
            if map {
                p.mapped = us;
            } else {
                p.unmapped = us;
            }
        }
    }

    /// What is known of `[at, at + len)`.
    fn times(&self, at: u64, len: u64) -> Times {
        let mut t = Times::default();
        if len == 0 {
            return t;
        }
        for page in at / PAGE..=(at.saturating_add(len) - 1) / PAGE {
            let mut p = self.pages.get(&page).copied().unwrap_or_default();
            let (from, to) = (page * PAGE, (page + 1).saturating_mul(PAGE));
            for &(start, end, us, map) in &self.wide {
                if start < to && from < end {
                    if map {
                        p.mapped = p.mapped.max(us);
                    } else {
                        p.unmapped = p.unmapped.max(us);
                    }
                }
            }
            t.pages += 1;
            t.mapped = t.mapped.max(p.mapped);
            t.unmapped = t.unmapped.max(p.unmapped);
            t.never += u32::from(p.mapped == 0);
            t.away += u32::from(p.unmapped >= p.mapped);
        }
        t
    }
}

static LEDGER: Mutex<Option<Ledger>> = Mutex::new(None);

fn ledger_note(at: usize, len: usize, map: bool) {
    if !on() {
        return;
    }
    let us = now_us();
    let mut ledger = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    ledger.get_or_insert_with(Ledger::default).note(at as u64, len as u64, us, map);
}

/// The runtime mapped title memory `[at, at + len)`, or gave it to the title.
pub(crate) fn mapped(at: usize, len: usize) {
    ledger_note(at, len, true);
}

/// The runtime is about to unmap title memory `[at, at + len)`, or the title
/// frees it.
pub(crate) fn unmapped(at: usize, len: usize) {
    ledger_note(at, len, false);
}

/// What the ledger says of `[at, at + len)` now.
pub(crate) fn times_of(at: u64, len: u64) -> Times {
    let ledger = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    ledger.as_ref().map_or_else(Times::default, |ledger| ledger.times(at, len))
}

/// In a key ([`Bake::key`]): it is a list's address, not the number of a
/// recording ([`list_key`]).
const LIST: u64 = 1 << 63;

/// The key of a host list the title records into itself (no recording of
/// `crate::list::thin`): submitted after its draws were read.
pub(crate) fn list_key(list: usize) -> u64 {
    LIST | list as u64
}

/// The title submitted the list or recording `key` on `queue`, at `us`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Submit {
    key: u64,
    queue: usize,
    us: u64,
}

/// The title asked `queue` to set `fence` to `value`, at `us`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Signal {
    queue: usize,
    fence: usize,
    value: u64,
    us: u64,
}

/// The moments of a bake's list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Moments {
    /// The title submitted it: on which queue, and when.
    pub submit: Option<(usize, u64)>,
    /// The first signal the title asked of that queue from then on: the
    /// fence, the value, and when it asked. It goes behind the list in the
    /// line, so the fence is set when the list has run.
    pub signal: Option<(usize, u64, u64)>,
    /// When that fence reached the value.
    pub set: Option<u64>,
}

impl Moments {
    fn submitted(&mut self, key: u64, s: &Submit) {
        if self.submit.is_none() && s.key == key {
            self.submit = Some((s.queue, s.us));
        }
    }

    fn signalled(&mut self, s: &Signal) {
        if let (Some((queue, us)), None) = (self.submit, self.signal)
            && s.queue == queue
            && s.us >= us
        {
            self.signal = Some((s.fence, s.value, s.us));
        }
    }

    fn fence_set(&mut self, fence: usize, value: u64, us: u64) {
        if let (Some((of, at_least, _)), None) = (self.signal, self.set)
            && of == fence
            && value >= at_least
        {
            self.set = Some(us);
        }
    }
}

/// What the host has of a source's texture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Held {
    /// The title's level the host copy's level 0 is.
    pub base: u32,
    /// The title's level it is shown from (`crate::filled`; 0: its own).
    pub shown_from: u32,
    /// Uploads recorded into it.
    pub uploads: u32,
    /// Whether it was filled from the bytes the memory holds now (`None`:
    /// not looked at, or never filled).
    pub holds: Option<bool>,
}

/// A texture a draw may pick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Source {
    pub slot: u32,
    /// Where the draw names it (empty: it does not).
    pub from: String,
    /// The texture and the view, in words.
    pub what: String,
    /// The level its view starts at.
    pub first: u32,
    /// The bytes of title memory its view's first level is read from in the
    /// first slice shown, or all of its memory: (address, bytes). For the
    /// ledger. (0, 0): a texture with no memory of the title's.
    pub span: (u64, u64),
    /// Bytes of its memory mapped, of how many.
    pub mapped: u64,
    pub len: u64,
    /// A letter a level from the view's first on ([`letters`]); empty: not
    /// looked at.
    pub levels: String,
    /// Whether the host slot shows the title's view (`None`: nothing).
    pub shows: Option<bool>,
    pub held: Option<Held>,
    /// What else is known, in words.
    pub more: String,
    /// The ledger of [`Source::span`] when it was looked at, and when that
    /// was ([`now_us`]).
    pub before: Times,
    pub looked_us: u64,
    /// The bake's pass met it not all there.
    pub met: bool,
}

/// One letter for each level a view shows, from level `first` on, of the
/// slices `slices` (the first, how many) of a texture of `layout` whose
/// memory was read as `tiled` (pages that are away as zeros): `b` every
/// slice has bytes there, `z` every slice has zeros and the pages are there,
/// `m` some slices have zeros, `a` pages of it are away
/// (`there(start, bytes)`: whether they are mapped), `?` not read. The last
/// letter is the block the smallest levels share. Empty for a layout whose
/// levels cannot be told apart (`crate::filled::slices_of`).
pub(crate) fn letters(
    layout: &Layout,
    first: u32,
    slices: (u32, u32),
    tiled: &[u8],
    mut there: impl FnMut(usize, usize) -> bool,
) -> String {
    let Some((count, stride)) = crate::filled::slices_of(layout, true) else {
        return String::new();
    };
    let from = (slices.0 as usize).min(count.saturating_sub(1));
    let to = from.saturating_add(slices.1.max(1) as usize).min(count);
    let mut out = String::new();
    for (_, start, len) in crate::filled::level_spans_in(layout, first, true) {
        let (mut zeros, mut away, mut unread) = (0, false, false);
        for slice in from..to {
            let at = slice * stride + start;
            match tiled.get(at..at.saturating_add(len)) {
                None => unread = true,
                Some(_) if !there(at, len) => away = true,
                Some(bytes) => zeros += usize::from(crate::filled::all_zero(bytes)),
            }
        }
        out.push(if unread {
            '?'
        } else if away {
            'a'
        } else if zeros == to - from {
            'z'
        } else if zeros > 0 {
            'm'
        } else {
            'b'
        });
    }
    out
}

/// Why a source is not whole on the host, the first reason that holds;
/// `None`: nothing found wrong with it.
pub(crate) fn fault(s: &Source) -> Option<&'static str> {
    match s.shows {
        None => return Some("the slot shows nothing"),
        Some(false) => return Some("the slot shows something else than the title's view"),
        Some(true) => {}
    }
    match s.levels.chars().next() {
        Some('a') => return Some("the view's first level: pages away"),
        Some('z') => return Some("the view's first level: zeros"),
        Some('m') => return Some("the view's first level: zeros in some slices"),
        Some(_) => {}
        // Not looked at closely.
        None if s.len != 0 && s.mapped == 0 => return Some("memory away"),
        None if s.mapped < s.len => return Some("in part"),
        None => {}
    }
    match s.held {
        Some(Held { holds: Some(false), .. }) => Some("the host copy does not hold what the memory holds now"),
        Some(held) if held.shown_from > s.first => Some("shown from a later level than the view's first"),
        _ => None,
    }
}

/// Whether what is wrong with a source is memory that is away: its view's
/// first level's pages, or, not looked at closely, some of its memory.
fn is_away(s: &Source) -> bool {
    s.span.1 != 0 && (s.levels.starts_with('a') || s.levels.is_empty() && s.mapped < s.len)
}

/// Microseconds before the read within which an unmapping counts as close
/// to it.
const CLOSE_US: u64 = 100_000;

/// Of a source whose memory is away: when it went, against the read at
/// `read_us`, from the ledger when it was looked at (`before`) and when the
/// line is written (`after`).
pub(crate) fn away_kind(before: Times, after: Times, read_us: u64) -> &'static str {
    if before.mapped.max(after.mapped) > read_us {
        "MAPPED AFTER THE READ"
    } else if before.mapped == 0 {
        "NEVER MAPPED"
    } else if before.unmapped >= before.mapped {
        if read_us.saturating_sub(before.unmapped) <= CLOSE_US { "UNMAPPED WITHIN 100 MS BEFORE THE READ" } else { "UNMAPPED LONG BEFORE THE READ" }
    } else {
        "SOME PAGES AWAY, THE LAST CHANGE A MAPPING"
    }
}

/// `us` against `read_us`, in milliseconds with its sign.
fn rel(us: u64, read_us: u64) -> String {
    format!("{:+.1} ms", (us as f64 - read_us as f64) / 1000.0)
}

/// The ledger's words for a source: its last mapping and unmapping against
/// the read, and what came since it was looked at.
pub(crate) fn ledger_text(before: Times, after: Times, read_us: u64) -> String {
    let mut text = match (before.mapped, before.unmapped) {
        (0, 0) => "neither mapped nor unmapped since the start".to_owned(),
        (mapped, 0) => format!("last mapped {}, never unmapped", rel(mapped, read_us)),
        (0, unmapped) => format!("never mapped, last unmapped {}", rel(unmapped, read_us)),
        (mapped, unmapped) => format!("last mapped {}, last unmapped {}", rel(mapped, read_us), rel(unmapped, read_us)),
    };
    let _ = write!(text, " ({} of {} pages never mapped, {} away by the ledger)", before.never, before.pages, before.away);
    match (after.mapped > before.mapped, after.unmapped > before.unmapped) {
        (false, false) => text.push_str("; nothing since"),
        (mapped, unmapped) => {
            if mapped {
                let _ = write!(text, "; mapped again {}", rel(after.mapped, read_us));
            }
            if unmapped {
                let _ = write!(text, "; unmapped {}", rel(after.unmapped, read_us));
            }
        }
    }
    text
}

/// A source in words: what it is, what is mapped, its levels, what the host
/// has, and the ledger against the read at `read_us`.
pub(crate) fn source_text(s: &Source, after: Times, read_us: u64) -> String {
    let mut text = format!("slot {}: {}", s.slot, s.what);
    if s.len != 0 {
        let _ = write!(text, "; memory {:#x}, {} of {} bytes mapped", s.span.0, s.mapped, s.len);
    }
    if !s.levels.is_empty() {
        let _ = write!(text, "; levels from {} on: {} (b bytes, z zeros, m zeros in some slices, a pages away)", s.first, s.levels);
    }
    text.push_str(match s.shows {
        None => "; host: the slot shows nothing",
        Some(false) => "; host: the slot shows something else",
        Some(true) => "; host: the slot shows the title's view",
    });
    match s.held {
        None => text.push_str(", no host copy"),
        Some(held) => {
            let _ = write!(text, ", copy from level {}", held.base);
            if held.shown_from != 0 {
                let _ = write!(text, " shown from level {}", held.shown_from);
            }
            let _ = write!(
                text,
                ", {} uploads, holds what the memory holds now: {}",
                held.uploads,
                match held.holds {
                    Some(true) => "yes",
                    Some(false) => "NO",
                    None => "not known",
                }
            );
        }
    }
    if !s.more.is_empty() {
        let _ = write!(text, ", {}", s.more);
    }
    if s.span.1 != 0 {
        let _ = write!(text, "; ledger: {}", ledger_text(s.before, after, read_us));
    }
    if !s.from.is_empty() {
        let _ = write!(text, "; named at {}", s.from);
    }
    if s.met {
        text.push_str("; the pass met it not all there");
    }
    text
}

/// A bake draw whose sources were looked at.
#[derive(Debug, Default)]
pub(crate) struct Bake {
    pub frame: u64,
    /// When its pass began to read ([`now_us`]), and when its uploads had run
    /// and the sources were looked at.
    pub read_us: u64,
    pub done_us: u64,
    /// The recording the draw is in (`crate::list::thin`), or [`list_key`].
    pub key: u64,
    /// Its programs and target, in words.
    pub what: String,
    /// Slots the draw names; of them textures its tables hold.
    pub named: usize,
    pub tabled: usize,
    /// Slots the pass met not all there; whether the pass ran.
    pub met: usize,
    pub ran: bool,
    pub sources: Vec<Source>,
    pub id: u64,
    pub moments: Moments,
}

/// The lines of a bake: one of its own with its moments, one for each source
/// not whole, one naming the whole ones. `after`: the ledger of each source
/// now.
pub(crate) fn bake_lines(b: &Bake, after: &[Times]) -> Vec<String> {
    let after_of = |i: usize| after.get(i).copied().unwrap_or_default();
    let faults: Vec<Option<&'static str>> = b.sources.iter().map(fault).collect();
    let not_whole = faults.iter().flatten().count();
    let mut head = format!(
        "bake {} (DILIH_BAKE_TRACE): frame {}, {}; its pass began to read at {:.1} ms and the sources were looked at {} from then{}; ",
        b.id,
        b.frame,
        b.what,
        b.read_us as f64 / 1000.0,
        rel(b.done_us, b.read_us),
        if b.ran { "" } else { " (the pass did not run: served already, or out of time)" },
    );
    match b.moments.submit {
        None => head.push_str("the title's submission of its list was not seen"),
        Some((queue, us)) => {
            let _ = write!(head, "the title submitted its list {} from the read (queue {queue:#x})", rel(us, b.read_us));
            match b.moments.signal {
                None => head.push_str(", no signal on that queue seen after it"),
                Some((fence, value, us)) => {
                    let _ = write!(head, ", asked for fence {fence:#x} = {value} {}", rel(us, b.read_us));
                    match b.moments.set {
                        Some(us) => {
                            let _ = write!(head, ", and it was set {}", rel(us, b.read_us));
                        }
                        None => head.push_str(", not set in two seconds"),
                    }
                }
            }
        }
    }
    let _ = write!(
        head,
        "; the draw names {} slots ({} textures in its tables, the rest by words of its buffers and constants: a guess), the pass met {} not all there; \
         looked at {}: {} whole, {} not",
        b.named,
        b.tabled,
        b.met,
        b.sources.len(),
        b.sources.len() - not_whole,
        not_whole
    );
    let mut lines = vec![head];
    let mut whole = Vec::new();
    for (i, (s, fault)) in b.sources.iter().zip(&faults).enumerate() {
        let Some(fault) = fault else {
            whole.push(format!("{} ({})", s.slot, s.what.split(';').next().unwrap_or("")));
            continue;
        };
        let kind = if is_away(s) { format!(" [{}]", away_kind(s.before, after_of(i), b.read_us)) } else { String::new() };
        let named = if s.from.is_empty() { "NOT NAMED BY THE DRAW" } else { "NAMED BY THE DRAW" };
        lines.push(format!("bake {} source NOT WHOLE ({fault}){kind}, {named}: {}", b.id, source_text(s, after_of(i), b.read_us)));
    }
    if !whole.is_empty() {
        lines.push(format!("bake {} sources whole: slots {}", b.id, whole.join(", ")));
    }
    lines
}

/// Submissions and signals kept for a bake read after them.
const SUBMITS: usize = 1024;
const SIGNALS: usize = 256;
/// Microseconds a bake waits for its fence before it is said without one.
const WAIT_US: u64 = 2_000_000;

struct Book {
    submits: VecDeque<Submit>,
    signals: VecDeque<Signal>,
    bakes: Vec<Bake>,
}

static BOOK: Mutex<Book> = Mutex::new(Book { submits: VecDeque::new(), signals: VecDeque::new(), bakes: Vec::new() });
/// Bakes in [`BOOK`] not said yet.
static WAITING: AtomicUsize = AtomicUsize::new(0);
/// Bakes looked at since the start.
static BAKES: AtomicU64 = AtomicU64::new(0);

fn book() -> std::sync::MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title submitted the list or recording `key` on `queue`
/// ([`list_key`], `crate::list::thin`).
pub(crate) fn title_submitted(queue: usize, key: u64) {
    let s = Submit { key, queue, us: now_us() };
    let mut book = book();
    if book.submits.len() >= SUBMITS {
        book.submits.pop_front();
    }
    book.submits.push_back(s);
    for bake in &mut book.bakes {
        bake.moments.submitted(bake.key, &s);
    }
}

/// The title asked `queue` to set `fence` to `value`.
pub(crate) fn title_signalled(queue: usize, fence: usize, value: u64) {
    let s = Signal { queue, fence, value, us: now_us() };
    let mut book = book();
    if book.signals.len() >= SIGNALS {
        book.signals.pop_front();
    }
    book.signals.push_back(s);
    for bake in &mut book.bakes {
        bake.moments.signalled(&s);
    }
}

/// A title fence reached `value` (`crate::fence::set`).
pub(crate) fn fence_set(fence: usize, value: u64) {
    if WAITING.load(Relaxed) == 0 {
        return;
    }
    let us = now_us();
    for bake in &mut book().bakes {
        bake.moments.fence_set(fence, value, us);
    }
}

/// A bake's sources were looked at: kept until the fence behind its list is
/// set ([`frame`] says it). What the title did with the list before (one
/// written down and translated after its submission) is found in what was
/// kept.
pub(crate) fn bake(mut bake: Bake) {
    bake.id = BAKES.fetch_add(1, Relaxed) + 1;
    let mut book = book();
    if bake.key & LIST == 0 {
        for s in &book.submits {
            bake.moments.submitted(bake.key, s);
        }
    }
    for s in &book.signals {
        bake.moments.signalled(s);
    }
    book.bakes.push(bake);
    WAITING.store(book.bakes.len(), Relaxed);
}

/// Milliseconds between two frames whose draws are looked at, the bytes of
/// texture memory read in one for slots nothing was found wrong with at
/// first sight, and the most lines one writes.
const CENSUS_MS: u64 = 5000;
pub(crate) const CLOSE_BYTES: u64 = 128 << 20;
const CENSUS_LINES: usize = 48;
/// Draws named with a source, at most.
const NAMERS: usize = 4;

/// A source one frame's draws name that is not whole.
struct Drawn {
    source: Source,
    fault: &'static str,
    namers: Vec<String>,
    draws: u32,
}

#[derive(Default)]
struct Census {
    /// The slots looked at in this frame: `None` nothing wrong (or being
    /// looked at).
    seen: HashMap<u32, Option<Drawn>>,
    draws: u64,
    named: u64,
    close: u64,
    close_bytes: u64,
    /// What was last said of a slot ([`said_print`]): said again when it
    /// changes.
    said: HashMap<u32, u64>,
}

static CENSUS: Mutex<Option<Census>> = Mutex::new(None);
/// When the next census frame may begin (`crate::host::coarse_ms`), and the
/// frame of the one under way (`u64::MAX`: none).
static CENSUS_AT: AtomicU64 = AtomicU64::new(0);
static CENSUS_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

fn census() -> std::sync::MutexGuard<'static, Option<Census>> {
    CENSUS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the draws of `frame` are looked at: one frame every
/// [`CENSUS_MS`], the one whose draw asks first.
pub(crate) fn census_frame(frame: u64) -> bool {
    if !on() {
        return false;
    }
    let under_way = CENSUS_FRAME.load(Relaxed);
    if under_way != u64::MAX {
        return under_way == frame;
    }
    let now = crate::host::coarse_ms();
    let at = CENSUS_AT.load(Relaxed);
    if now < at || CENSUS_AT.compare_exchange(at, now + CENSUS_MS, Relaxed, Relaxed).is_err() {
        return false;
    }
    // (What a draw of the last one's frame noted after its lines were
    // written is not this frame's.)
    if let Some(census) = census().as_mut() {
        census.seen.clear();
    }
    CENSUS_FRAME.store(frame, Relaxed);
    true
}

/// A draw of the census frame names `slots`: counted, and those nobody has
/// looked at in this frame are given back to be looked at
/// ([`census_slot`]). `namer(slot)`: the draw and where it names the slot,
/// asked only for a slot found not whole before.
pub(crate) fn census_draw(slots: &[u32], namer: impl Fn(u32) -> String) -> Vec<u32> {
    let mut guard = census();
    let census = guard.get_or_insert_with(Census::default);
    census.draws += 1;
    census.named += slots.len() as u64;
    let mut fresh = Vec::new();
    for &slot in slots {
        match census.seen.get_mut(&slot) {
            None => {
                census.seen.insert(slot, None);
                fresh.push(slot);
            }
            Some(None) => {}
            Some(Some(drawn)) => {
                drawn.draws += 1;
                if drawn.namers.len() < NAMERS {
                    let namer = namer(slot);
                    if !drawn.namers.contains(&namer) {
                        drawn.namers.push(namer);
                    }
                }
            }
        }
    }
    fresh
}

/// Whether a slot with `bytes` of memory that nothing was found wrong with
/// at first sight is looked at closely in this census frame (its memory
/// read): while fewer than [`CLOSE_BYTES`] were.
pub(crate) fn census_close(bytes: u64) -> bool {
    let mut guard = census();
    let census = guard.get_or_insert_with(Census::default);
    if census.close_bytes >= CLOSE_BYTES {
        return false;
    }
    census.close += 1;
    census.close_bytes += bytes;
    true
}

/// What the look at a slot [`census_draw`] gave back found: a source not
/// whole (with the draw that names it), or nothing wrong.
pub(crate) fn census_slot(source: Source, namer: String) {
    let Some(fault) = fault(&source) else {
        return;
    };
    let mut guard = census();
    let census = guard.get_or_insert_with(Census::default);
    census.seen.insert(source.slot, Some(Drawn { source, fault, namers: vec![namer], draws: 1 }));
}

/// A print of what is said of a source, to say it again only when it
/// changes.
fn said_print(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, b| (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)) | 1
}

/// The lines of a census frame that is over: one with its counts, and one
/// for each source not whole of which something new is to be said (up to
/// [`CENSUS_LINES`]).
fn census_lines(census: &mut Census, frame: u64) -> Vec<String> {
    let mut drawn: Vec<Drawn> = census.seen.drain().filter_map(|(_, drawn)| drawn).collect();
    drawn.sort_by_key(|d| d.source.slot);
    let mut lines = Vec::new();
    let (mut new, mut same) = (0, 0);
    for d in &drawn {
        // (Without the ledger's times, which move: the state.)
        let state = format!("{} {} {} {} {:?} {:?}", d.fault, d.source.what, d.source.mapped, d.source.levels, d.source.shows, d.source.held);
        let print = said_print(&state);
        if census.said.get(&d.source.slot) == Some(&print) {
            same += 1;
            continue;
        }
        new += 1;
        if lines.len() >= CENSUS_LINES {
            continue;
        }
        census.said.insert(d.source.slot, print);
        // (The read is the look itself: no pass reads for these draws.)
        let read = d.source.looked_us;
        let kind = if is_away(&d.source) { format!(" [{}]", away_kind(d.source.before, d.source.before, read)) } else { String::new() };
        lines.push(format!(
            "a drawn source NOT WHOLE ({}){kind} (DILIH_BAKE_TRACE): {}; named by {} draws of frame {frame}: {}",
            d.fault,
            source_text(&d.source, d.source.before, read),
            d.draws,
            d.namers.join(" | ")
        ));
    }
    lines.insert(
        0,
        format!(
            "drawn sources of frame {frame} (DILIH_BAKE_TRACE): {} draws looked at, {} slot names; {} slots not whole: {} new or changed ({} said below), {} as said before; \
             {} slots with nothing wrong at first sight read closely ({:.1} MB)",
            census.draws,
            census.named,
            drawn.len(),
            new,
            lines.len(),
            same,
            census.close,
            census.close_bytes as f64 / (1 << 20) as f64
        ),
    );
    (census.draws, census.named, census.close, census.close_bytes) = (0, 0, 0, 0);
    lines
}

/// A frame ends (`crate::frame`): the census frame that is over is said, and
/// the bakes whose fence is set, or that have waited [`WAIT_US`].
pub(crate) fn frame() {
    if !on() {
        return;
    }
    let under_way = CENSUS_FRAME.load(Relaxed);
    if under_way != u64::MAX && crate::frame::current() > under_way {
        let lines = census().as_mut().map(|census| census_lines(census, under_way)).unwrap_or_default();
        CENSUS_FRAME.store(u64::MAX, Relaxed);
        for line in lines {
            tracing::info!("{line}");
        }
    }
    if WAITING.load(Relaxed) == 0 {
        return;
    }
    let now = now_us();
    let ready: Vec<Bake> = {
        let mut book = book();
        let (ready, waiting) = std::mem::take(&mut book.bakes)
            .into_iter()
            .partition(|b| b.moments.set.is_some() || now.saturating_sub(b.read_us) > WAIT_US);
        book.bakes = waiting;
        WAITING.store(book.bakes.len(), Relaxed);
        ready
    };
    for bake in ready {
        let after: Vec<Times> = bake.sources.iter().map(|s| times_of(s.span.0, s.span.1)).collect();
        for line in bake_lines(&bake, &after) {
            tracing::info!("{line}");
        }
    }
}

/// The numbers among `words` that `is_slot` says are slots with a texture
/// view, each once, with the place of the first word that holds it. 0 names
/// none.
pub(crate) fn names(words: &[u32], mut is_slot: impl FnMut(u32) -> bool) -> Vec<(usize, u32)> {
    let mut out: Vec<(usize, u32)> = Vec::new();
    for (i, &word) in words.iter().enumerate() {
        if word != 0 && !out.iter().any(|&(_, slot)| slot == word) && is_slot(word) {
            out.push((i, word));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dilih_formats::texture::{Desc, Dimension, Swizzle};

    #[test]
    fn the_ledger_keeps_the_last_mapping_and_unmapping_of_each_page() {
        let mut ledger = Ledger::default();
        let at = 0x10_0000_0000u64;
        // Nothing known: every page never mapped, and away.
        assert_eq!(ledger.times(at, 3 * PAGE), Times { mapped: 0, unmapped: 0, pages: 3, never: 3, away: 3 });
        assert_eq!(ledger.times(at, 0), Times::default());
        // Two pages mapped at 100, the second unmapped at 200.
        ledger.note(at, 2 * PAGE, 100, true);
        ledger.note(at + PAGE, PAGE, 200, false);
        assert_eq!(ledger.times(at, 3 * PAGE), Times { mapped: 100, unmapped: 200, pages: 3, never: 1, away: 2 });
        assert_eq!(ledger.times(at, PAGE), Times { mapped: 100, unmapped: 0, pages: 1, never: 0, away: 0 });
        // A range that begins and ends inside pages touches both.
        assert_eq!(ledger.times(at + PAGE - 1, 2).pages, 2);
        assert_eq!(ledger.times(at + PAGE, 1), Times { mapped: 100, unmapped: 200, pages: 1, never: 0, away: 1 });
        // Mapped again: no page of it away.
        ledger.note(at + PAGE, PAGE, 300, true);
        assert_eq!(ledger.times(at, 2 * PAGE), Times { mapped: 300, unmapped: 200, pages: 2, never: 0, away: 0 });
        // A change of no bytes changes nothing.
        ledger.note(at, 0, 400, false);
        assert_eq!(ledger.times(at, PAGE).unmapped, 0);
    }

    #[test]
    fn a_wide_change_is_kept_as_a_range() {
        let mut ledger = Ledger::default();
        let at = 0x40_0000_0000u64;
        ledger.note(at, 2 * WIDE, 50, true);
        assert!(ledger.pages.is_empty());
        assert_eq!(ledger.times(at + WIDE, PAGE), Times { mapped: 50, unmapped: 0, pages: 1, never: 0, away: 0 });
        assert_eq!(ledger.times(at - PAGE, PAGE).never, 1);
        // A page's own change after it stands beside it.
        ledger.note(at + WIDE, PAGE, 60, false);
        assert_eq!(ledger.times(at + WIDE, PAGE), Times { mapped: 50, unmapped: 60, pages: 1, never: 0, away: 1 });
        // The oldest ranges go when there are too many.
        for i in 0..WIDE_MOST as u64 {
            ledger.note(0, 2 * WIDE, 70 + i, false);
        }
        assert_eq!(ledger.wide.len(), WIDE_MOST);
        assert_eq!(ledger.times(at + WIDE, PAGE).mapped, 0);
    }

    #[test]
    fn a_bakes_moments_are_its_lists_submission_the_signal_after_it_and_that_fences_value() {
        let key = 41;
        let mut m = Moments::default();
        // A signal with no submission known says nothing.
        m.signalled(&Signal { queue: 7, fence: 9, value: 3, us: 10 });
        assert_eq!(m, Moments::default());
        // Another list's submission neither; then its own.
        m.submitted(key, &Submit { key: 40, queue: 7, us: 20 });
        m.submitted(key, &Submit { key, queue: 7, us: 30 });
        m.submitted(key, &Submit { key, queue: 8, us: 35 });
        assert_eq!(m.submit, Some((7, 30)));
        // A signal on another queue, and one from before the submission: not its fence.
        m.signalled(&Signal { queue: 8, fence: 9, value: 4, us: 40 });
        m.signalled(&Signal { queue: 7, fence: 9, value: 4, us: 25 });
        assert_eq!(m.signal, None);
        m.signalled(&Signal { queue: 7, fence: 9, value: 5, us: 50 });
        m.signalled(&Signal { queue: 7, fence: 9, value: 6, us: 60 });
        assert_eq!(m.signal, Some((9, 5, 50)));
        // Another fence, and a value before its own: not yet.
        m.fence_set(10, 99, 70);
        m.fence_set(9, 4, 71);
        assert_eq!(m.set, None);
        m.fence_set(9, 6, 80);
        m.fence_set(9, 7, 90);
        assert_eq!(m.set, Some(80));
        // A list's key is told from a recording's number.
        assert_ne!(list_key(41), 41);
        assert_eq!(list_key(41) & !LIST, 41);
    }

    fn array(depth: u32) -> Layout {
        let desc = Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth,
            mips: 8,
            element_bytes: 16,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        Layout::new(&desc).unwrap()
    }

    #[test]
    fn a_letter_a_level_tells_bytes_zeros_and_pages_away() {
        // Three slices of 393,216 bytes: the shared block, level 1, level 0.
        let layout = array(3);
        let stride = 393_216usize;
        let mut tiled = vec![0u8; layout.size as usize];
        let fill = |tiled: &mut [u8], slice: usize, start: usize, len: usize| tiled[slice * stride + start..slice * stride + start + len].fill(7);
        for slice in 0..3 {
            fill(&mut tiled, slice, 0, 65_536);
        }
        // Only the smallest levels: level 0 and 1 are zeros.
        assert_eq!(letters(&layout, 0, (0, 3), &tiled, |_, _| true), "zzb");
        // Their pages away.
        assert_eq!(letters(&layout, 0, (0, 3), &tiled, |start, _| start % stride == 0), "aab");
        // A view from level 1 says nothing of level 0; one inside the shared block is one letter.
        assert_eq!(letters(&layout, 1, (0, 3), &tiled, |_, _| true), "zb");
        assert_eq!(letters(&layout, 5, (0, 3), &tiled, |_, _| true), "b");
        // Level 1 written in the second slice alone: some slices.
        fill(&mut tiled, 1, 65_536, 65_536);
        assert_eq!(letters(&layout, 0, (0, 3), &tiled, |_, _| true), "zmb");
        // A view of that slice alone sees bytes; of the third, zeros.
        assert_eq!(letters(&layout, 1, (1, 1), &tiled, |_, _| true), "bb");
        assert_eq!(letters(&layout, 1, (2, 1), &tiled, |_, _| true), "zb");
        // Slices past the texture's are its last.
        assert_eq!(letters(&layout, 1, (9, 4), &tiled, |_, _| true), "zb");
        // A buffer that ends early is not read there.
        assert_eq!(letters(&layout, 0, (0, 3), &tiled[..2 * stride], |_, _| true), "???");
        // One slice, whole.
        let one = array(1);
        assert_eq!(letters(&one, 0, (0, 1), &vec![1u8; one.size as usize], |_, _| true), "bbb");
        // A volume: no letters.
        let volume = Desc {
            dimension: Dimension::Tex3d,
            width: 64,
            height: 64,
            depth: 8,
            mips: 4,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        let volume = Layout::new(&volume).unwrap();
        assert_eq!(letters(&volume, 0, (0, 1), &vec![1u8; volume.size as usize], |_, _| true), "");
    }

    fn source() -> Source {
        Source {
            slot: 35378,
            from: "table 1+56 word 12".into(),
            what: "512x512 format 83 levels 8, 3 layers; array view, 7 levels from 1, 3 slices from 0".into(),
            first: 1,
            span: (0x7000_0000, 65_536),
            mapped: 393_216,
            len: 1_179_648,
            levels: "bb".into(),
            shows: Some(true),
            held: Some(Held { base: 0, shown_from: 0, uploads: 2, holds: Some(true) }),
            more: String::new(),
            before: Times { mapped: 1_000, unmapped: 0, pages: 1, never: 0, away: 0 },
            looked_us: 2_000,
            met: false,
        }
    }

    #[test]
    fn a_source_is_whole_unless_something_is_found() {
        let whole = source();
        assert_eq!(fault(&whole), None);
        let with = |change: &dyn Fn(&mut Source)| {
            let mut s = source();
            change(&mut s);
            fault(&s)
        };
        assert_eq!(with(&|s| s.shows = None), Some("the slot shows nothing"));
        assert_eq!(with(&|s| s.shows = Some(false)), Some("the slot shows something else than the title's view"));
        assert_eq!(with(&|s| s.levels = "ab".into()), Some("the view's first level: pages away"));
        assert_eq!(with(&|s| s.levels = "zb".into()), Some("the view's first level: zeros"));
        assert_eq!(with(&|s| s.levels = "mb".into()), Some("the view's first level: zeros in some slices"));
        // A later level away is none of the view's first.
        assert_eq!(with(&|s| s.levels = "ba".into()), None);
        assert_eq!(with(&|s| s.held = Some(Held { holds: Some(false), ..Held::default() })), Some("the host copy does not hold what the memory holds now"));
        assert_eq!(with(&|s| s.held = Some(Held { shown_from: 2, ..Held::default() })), Some("shown from a later level than the view's first"));
        // Shown from the view's own first level: nothing.
        assert_eq!(with(&|s| s.held = Some(Held { shown_from: 1, ..Held::default() })), None);
        // Not looked at closely: by what is mapped.
        assert_eq!(with(&|s| (s.levels, s.mapped) = (String::new(), 0)), Some("memory away"));
        assert_eq!(with(&|s| s.levels = String::new()), Some("in part"));
        assert_eq!(with(&|s| (s.levels, s.mapped) = (String::new(), s.len)), None);
        // A texture with no memory of the title's.
        assert_eq!(with(&|s| (s.levels, s.mapped, s.len, s.held) = (String::new(), 0, 0, None)), None);
    }

    #[test]
    fn memory_that_is_away_is_told_by_when_it_went() {
        let t = |mapped: u64, unmapped: u64| Times { mapped, unmapped, pages: 1, never: u32::from(mapped == 0), away: u32::from(unmapped >= mapped) };
        let read = 10_000_000;
        assert_eq!(away_kind(t(0, 0), t(0, 0), read), "NEVER MAPPED");
        assert_eq!(away_kind(t(0, 500), t(0, 500), read), "NEVER MAPPED");
        assert_eq!(away_kind(t(1_000, 2_000), t(1_000, 2_000), read), "UNMAPPED LONG BEFORE THE READ");
        assert_eq!(away_kind(t(1_000, read - 99_000), t(1_000, read - 99_000), read), "UNMAPPED WITHIN 100 MS BEFORE THE READ");
        // Mapped after we read: between the read and the look, or by the time the line is written.
        assert_eq!(away_kind(t(read + 5, 2_000), t(read + 5, 2_000), read), "MAPPED AFTER THE READ");
        assert_eq!(away_kind(t(1_000, 2_000), t(read + 900, 2_000), read), "MAPPED AFTER THE READ");
        assert_eq!(away_kind(t(3_000, 2_000), t(3_000, 2_000), read), "SOME PAGES AWAY, THE LAST CHANGE A MAPPING");
    }

    #[test]
    fn the_ledgers_words_are_against_the_read() {
        let before = Times { mapped: 4_000, unmapped: 9_500, pages: 6, never: 2, away: 6 };
        assert_eq!(
            ledger_text(before, before, 10_000),
            "last mapped -6.0 ms, last unmapped -0.5 ms (2 of 6 pages never mapped, 6 away by the ledger); nothing since"
        );
        let after = Times { mapped: 12_300, ..before };
        assert!(ledger_text(before, after, 10_000).ends_with("; mapped again +2.3 ms"));
        let after = Times { mapped: 12_300, unmapped: 15_000, ..before };
        assert!(ledger_text(before, after, 10_000).ends_with("; mapped again +2.3 ms; unmapped +5.0 ms"));
        let never = Times { pages: 3, never: 3, away: 3, ..Times::default() };
        assert!(ledger_text(never, never, 10_000).starts_with("neither mapped nor unmapped since the start (3 of 3 pages never mapped"));
        assert!(ledger_text(Times { mapped: 9_000, ..never }, never, 10_000).starts_with("last mapped -1.0 ms, never unmapped"));
        assert!(ledger_text(Times { unmapped: 9_000, ..never }, never, 10_000).starts_with("never mapped, last unmapped -1.0 ms"));
    }

    #[test]
    fn a_bake_reads_as_its_moments_and_its_sources_not_whole() {
        let mut away = source();
        (away.slot, away.levels, away.mapped) = (96602, "aab".into(), 0);
        away.from = String::new();
        away.met = true;
        away.before = Times { mapped: 1_000_000, unmapped: 2_000_000, pages: 3, never: 0, away: 3 };
        let b = Bake {
            frame: 5713,
            read_us: 160_500_000,
            done_us: 160_506_600,
            key: 12,
            what: "decoration d4111a6e6ea49d91+c0a7fe77b1862e10, target 2048x2048".into(),
            named: 14,
            tabled: 9,
            met: 3,
            ran: true,
            sources: vec![source(), away],
            id: 7,
            moments: Moments { submit: Some((0x1a0, 160_497_000)), signal: Some((0x2b0, 4711, 160_501_000)), set: Some(160_509_800) },
        };
        let after = [b.sources[0].before, b.sources[1].before];
        let lines = bake_lines(&b, &after);
        assert_eq!(lines.len(), 3, "{lines:#?}");
        assert_eq!(
            lines[0],
            "bake 7 (DILIH_BAKE_TRACE): frame 5713, decoration d4111a6e6ea49d91+c0a7fe77b1862e10, target 2048x2048; its pass began to read at 160500.0 ms and \
             the sources were looked at +6.6 ms from then; the title submitted its list -3.0 ms from the read (queue 0x1a0), asked for fence 0x2b0 = 4711 +1.0 ms, \
             and it was set +9.8 ms; the draw names 14 slots (9 textures in its tables, the rest by words of its buffers and constants: a guess), the pass met 3 not \
             all there; looked at 2: 1 whole, 1 not"
        );
        assert!(
            lines[1].starts_with(
                "bake 7 source NOT WHOLE (the view's first level: pages away) [UNMAPPED LONG BEFORE THE READ], NOT NAMED BY THE DRAW: slot 96602: 512x512 format 83"
            ),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains("; memory 0x70000000, 0 of 1179648 bytes mapped; levels from 1 on: aab ("), "{}", lines[1]);
        assert!(lines[1].contains("host: the slot shows the title's view, copy from level 0, 2 uploads, holds what the memory holds now: yes"), "{}", lines[1]);
        assert!(lines[1].contains("; ledger: last mapped -159500.0 ms, last unmapped -158500.0 ms (0 of 3 pages never mapped, 3 away by the ledger); nothing since"));
        assert!(lines[1].ends_with("; the pass met it not all there"), "{}", lines[1]);
        assert_eq!(lines[2], "bake 7 sources whole: slots 35378 (512x512 format 83 levels 8, 3 layers)");
        // No submission seen, the pass not run.
        let alone = Bake { moments: Moments::default(), ran: false, sources: Vec::new(), ..b };
        let lines = bake_lines(&alone, &[]);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("from then (the pass did not run: served already, or out of time); the title's submission of its list was not seen; the draw names"));
        assert!(lines[0].ends_with("looked at 0: 0 whole, 0 not"));
    }

    #[test]
    fn a_fence_not_set_and_a_signal_not_seen_are_said() {
        let mut b = Bake { read_us: 1_000, done_us: 1_000, moments: Moments { submit: Some((1, 2_000)), ..Moments::default() }, ..Bake::default() };
        assert!(bake_lines(&b, &[])[0].contains("the title submitted its list +1.0 ms from the read (queue 0x1), no signal on that queue seen after it;"));
        b.moments.signal = Some((2, 3, 2_500));
        assert!(bake_lines(&b, &[])[0].contains(", asked for fence 0x2 = 3 +1.5 ms, not set in two seconds;"));
    }

    #[test]
    fn words_that_are_slot_numbers_are_named_once() {
        let words = [0, 7, 0x3f80_0000, 12, 7, 0, 99, 12];
        let found = names(&words, |slot| slot == 7 || slot == 12 || slot == 0);
        assert_eq!(found, vec![(1, 7), (3, 12)]);
        assert!(names(&[], |_| true).is_empty());
        assert!(names(&words, |_| false).is_empty());
    }

    #[test]
    fn a_census_says_a_source_once_until_it_changes() {
        let mut census = Census::default();
        let drawn = |levels: &str| {
            let mut s = source();
            s.levels = levels.into();
            let fault = fault(&s).unwrap();
            Drawn { source: s, fault, namers: vec!["programs a+b (table 1+56 word 12)".into()], draws: 3 }
        };
        census.seen.insert(35378, Some(drawn("zb")));
        census.seen.insert(4, None);
        (census.draws, census.named, census.close, census.close_bytes) = (2000, 9000, 5, 3 << 20);
        let lines = census_lines(&mut census, 600);
        assert_eq!(lines.len(), 2, "{lines:#?}");
        assert_eq!(
            lines[0],
            "drawn sources of frame 600 (DILIH_BAKE_TRACE): 2000 draws looked at, 9000 slot names; 1 slots not whole: 1 new or changed (1 said below), 0 as said \
             before; 5 slots with nothing wrong at first sight read closely (3.0 MB)"
        );
        assert!(lines[1].starts_with("a drawn source NOT WHOLE (the view's first level: zeros) (DILIH_BAKE_TRACE): slot 35378: 512x512 format 83"), "{}", lines[1]);
        assert!(lines[1].ends_with("; named by 3 draws of frame 600: programs a+b (table 1+56 word 12)"), "{}", lines[1]);
        assert!(census.seen.is_empty());
        // The same again: counted, not said.
        census.seen.insert(35378, Some(drawn("zb")));
        let lines = census_lines(&mut census, 900);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("1 slots not whole: 0 new or changed (0 said below), 1 as said before"), "{}", lines[0]);
        // Changed: said.
        census.seen.insert(35378, Some(drawn("ab")));
        assert_eq!(census_lines(&mut census, 1200).len(), 2);
    }
}
