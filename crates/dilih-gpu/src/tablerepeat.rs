//! How much of a rebuilt descriptor table is the same as a table built
//! before (`DILIH_TABLE_REPEAT_COUNT=1`; live, off unless `1`). A count,
//! nothing else: no table is made differently.
//!
//! Why: making tables anew for draws (`State::build_slots`) is about 28 ms
//! of processor time a frame on the translating threads (AO187), for some
//! 18,000 tables (AO190). The guess to test: in a rebuilt table only the
//! constant buffer slots are new (the title gives every draw fresh constant
//! addresses), and its view slots hold the records an earlier table held. If
//! so, the view slots could be copied in one batch from that table and only
//! the constants made. This says how often that is so, and where the
//! earlier table is, before any of it is built.
//!
//! What is counted, for each table made anew (not one the list made before
//! and found again), over the slots built for it (`DILIH_TABLE_NAMED_ONLY`:
//! those the program reads):
//! - **Its slots by what their records say** ([`RecordClass`]): constant
//!   buffers; views of resources (an entry of the views' table: the same
//!   view has the same record while its resource lives); views of placed
//!   memory (the address is in the record: a buffer the title placed
//!   elsewhere is another record); empty ones.
//! - **Why it is rebuilt**: only for its constant buffers (it lies in the
//!   host's heap and would be used in place had they bound in the graphics
//!   heap's mirror, `DILIH_CBV_ALIGN`), and of those which constant kept it
//!   from that; or because it reaches past the host heap's slots; or for a
//!   view of halves.
//! - **Whether its view slots are a table's built before**, at two levels:
//!   1. *the same views*: every slot that is no constant buffer holds the
//!      same record in the same place (and constant buffers lie in the same
//!      places, whatever their addresses);
//!   2. *but for placed addresses*: as 1, a view of placed memory counted
//!      the same if its shape is (any address).
//!
//!   Looked up earlier in the table's own recording (that table's slots are
//!   still the list's), in its own frame (any list), and in the last 1, 2
//!   and 8 frames; and, for level 1, at the same title handle.
//! - **Views new to their recording** (a record the recording had in no
//!   table before: the ones a view is made for, `make_twinned`, the costly
//!   part), by kind, and whether the same record was in a table of the
//!   frames before; and how many of them lie in tables found above.
//!
//! Cost: a pass over the table's records (already read for its hash), two
//! to three probes of a shared table a view slot and up to five a table,
//! and a lock every [`BATCH`] tables. The line says what it cost. Memory,
//! from the first use on: [`crate::listrepeat::SLOTS`] words (8 MiB).
//!
//! Live: read per table made. Tables made while it was off are not in the
//! table of those seen, so the first frames after it comes on count low.

use crate::descriptor::RecordClass;
use crate::listrepeat::{Seen, mix};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

static COUNT: crate::live::Switch = crate::live::Switch::new("DILIH_TABLE_REPEAT_COUNT", crate::live::one);

/// Whether rebuilt tables are counted (read per table made).
#[inline]
pub(crate) fn on() -> bool {
    COUNT.on()
}

/// Kinds of slots: empty, constant buffer, view of a resource, view of
/// placed memory.
const EMPTY: usize = 0;
const CONSTANT: usize = 1;
const RESOURCE: usize = 2;
const PLACED: usize = 3;
/// The two kinds of views among them, as [`Tally::new`] numbers them.
const VIEWS: usize = 2;

/// Levels of sameness (the module's text).
const SAME_VIEWS: usize = 0;
const BUT_FOR_ADDRESSES: usize = 1;
const LEVELS: usize = 2;

/// Where an earlier table was found, nearest first: in the table's own
/// recording, its own frame, the frame before, two before, up to eight.
const WHERE: usize = 5;
/// The frames looked back for the last four of them.
const BACK: [u64; 4] = [0, 1, 2, 8];
const NOWHERE: usize = WHERE;

/// A table a list rebuilt for one of these reasons (more than one may hold).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Why {
    /// A constant buffer of it does not bind in the mirror (or none does:
    /// `DILIH_CBV_ALIGN` off).
    pub(crate) constants: bool,
    /// It reaches past the slots the host's heap has.
    pub(crate) span: bool,
    /// A view of halves gets an unsigned twin.
    pub(crate) half: bool,
    /// Its constant buffers that do not bind in the mirror because their
    /// address is not 256-byte placed, and because they lie outside it
    /// (`crate::heap_twin::constants_why`).
    pub(crate) unaligned: u32,
    pub(crate) outside: u32,
    /// The title slot the table begins at, and the title slots the host's
    /// heap has in place (`HostHeap::count`).
    pub(crate) index: u32,
    pub(crate) in_place: u32,
}

/// Title slots a step of [`Tally::past`].
const STEP: u32 = 1 << 16;
/// Steps kept (the last holds every table further on): 2^21 title slots.
const STEPS: usize = 32;

/// What was counted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tally {
    tables: u64,
    /// Slots built, by kind.
    slots: [u64; 4],
    /// Tables with a constant buffer; of them with nothing else.
    with_constants: u64,
    constants_alone: u64,
    /// Tables without a view (the two above included): nothing to look up.
    without_views: u64,
    /// Rebuilt only for their constants; of them with a constant not
    /// 256-byte placed, with one outside the mirror (and none unplaced),
    /// for another reason; then past the heap's slots, for halves, and
    /// with none of the three reasons.
    only_constants: u64,
    only_unaligned: u64,
    only_outside: u64,
    only_other: u64,
    span: u64,
    half: u64,
    no_reason: u64,
    /// Of those past the heap's slots: with a constant buffer that does not
    /// bind in the mirror either (rebuilt wherever the table lies); and by
    /// the title slot they begin at, in steps of [`STEP`], all of them and
    /// those without such a constant. The most title slots a host heap had
    /// in place.
    span_constants: u64,
    past: [u64; STEPS],
    past_alone: [u64; STEPS],
    in_place: u64,
    /// Views new to their recording, by kind (resource, placed); and those
    /// whose record was in a table of this frame / 1 / 2 / up to 8 before.
    new: [u64; VIEWS],
    new_seen: [[u64; 4]; VIEWS],
    /// Tables with views whose view slots were an earlier table's, by level
    /// and where the nearest was: tables, their view slots, their views new
    /// to the recording.
    found: [[[u64; 3]; WHERE]; LEVELS],
    /// The same views at the same title handle: this frame / 1 / 2 / 8.
    at_handle: [u64; 4],
    ns: u64,
}

impl Tally {
    fn merge(&mut self, o: &Tally) {
        let Tally {
            tables,
            slots,
            with_constants,
            constants_alone,
            without_views,
            only_constants,
            only_unaligned,
            only_outside,
            only_other,
            span,
            half,
            no_reason,
            span_constants,
            past,
            past_alone,
            in_place,
            new,
            new_seen,
            found,
            at_handle,
            ns,
        } = self;
        *tables += o.tables;
        slots.iter_mut().zip(o.slots).for_each(|(a, b)| *a += b);
        *with_constants += o.with_constants;
        *constants_alone += o.constants_alone;
        *without_views += o.without_views;
        *only_constants += o.only_constants;
        *only_unaligned += o.only_unaligned;
        *only_outside += o.only_outside;
        *only_other += o.only_other;
        *span += o.span;
        *half += o.half;
        *no_reason += o.no_reason;
        *span_constants += o.span_constants;
        past.iter_mut().zip(o.past).for_each(|(a, b)| *a += b);
        past_alone.iter_mut().zip(o.past_alone).for_each(|(a, b)| *a += b);
        *in_place = (*in_place).max(o.in_place);
        new.iter_mut().zip(o.new).for_each(|(a, b)| *a += b);
        for (a, b) in new_seen.iter_mut().zip(o.new_seen) {
            a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
        }
        for (a, b) in found.iter_mut().flatten().zip(o.found.iter().flatten()) {
            a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
        }
        at_handle.iter_mut().zip(o.at_handle).for_each(|(a, b)| *a += b);
        *ns += o.ns;
    }
}

/// The first of [`BACK`] that `age` frames back lies within.
#[inline]
fn back(age: Option<u64>) -> Option<usize> {
    let age = age?;
    BACK.iter().position(|&frames| age <= frames)
}

/// One slot of a table: its place in the table, its record, and whether it
/// is made as the unsigned twin of a view of halves.
pub(crate) type Slot = (u32, [u32; 3], bool);

/// Counts the table at title handle `table`, made anew in `recording` (the
/// list's recording, never 0) in `frame`, with the slots built for it.
fn count(seen: &Seen, tally: &mut Tally, recording: u64, frame: u64, table: u64, slots: impl Iterator<Item = Slot>, why: Why) {
    // (Never the same for two kinds of hash, nor for a recording and a frame.)
    const TABLE: [u64; LEVELS] = [0x243F_6A88_85A3_08D3, 0x1319_8A2E_0370_7344];
    const IN_RECORDING: u64 = 0xA409_3822_299F_31D0;
    const RECORD: u64 = 0x082E_FA98_EC4E_6C89;
    const AT_HANDLE: u64 = 0x4528_21E6_38D0_1377;
    let mut hash = TABLE;
    let mut kinds = [0u64; 4];
    // Views new to the recording, and of them those seen in the frames before.
    let mut new = [0u64; VIEWS];
    let mut new_seen = [[0u64; 4]; VIEWS];
    for (k, words, half) in slots {
        let class = crate::descriptor::record_class(words);
        let record = u64::from(words[1]) << 32 | u64::from(words[2]);
        let place = u64::from(k) << 8 | u64::from(half) << 4;
        let (kind, same, shape) = match class {
            RecordClass::Empty => (EMPTY, 0, 0),
            RecordClass::Constant => (CONSTANT, 0, 0),
            RecordClass::Entry => (RESOURCE, record, record),
            RecordClass::Placed(shape) => (PLACED, record, u64::from(shape)),
        };
        kinds[kind] += 1;
        hash[SAME_VIEWS] = mix(mix(hash[SAME_VIEWS], place | kind as u64), same);
        hash[BUT_FOR_ADDRESSES] = mix(mix(hash[BUT_FOR_ADDRESSES], place | kind as u64), shape);
        if kind == RESOURCE || kind == PLACED {
            let view = kind - RESOURCE;
            let key = mix(RECORD ^ kind as u64, record);
            // In a table of this recording before: its view is the list's already.
            if seen.seen(mix(key ^ IN_RECORDING, recording), frame).is_none() {
                new[view] += 1;
                if let Some(within) = back(seen.seen(key, frame)) {
                    new_seen[view][within] += 1;
                }
            } else {
                // (Kept current for the frames after.)
                seen.seen(key, frame);
            }
        }
    }
    tally.tables += 1;
    tally.slots.iter_mut().zip(kinds).for_each(|(a, b)| *a += b);
    tally.new.iter_mut().zip(new).for_each(|(a, b)| *a += b);
    for (a, b) in tally.new_seen.iter_mut().zip(new_seen) {
        a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
    }
    let views = kinds[RESOURCE] + kinds[PLACED];
    if kinds[CONSTANT] != 0 {
        tally.with_constants += 1;
        if views == 0 {
            tally.constants_alone += 1;
        }
    }
    if why.constants && !why.span && !why.half {
        tally.only_constants += 1;
        if why.unaligned != 0 {
            tally.only_unaligned += 1;
        } else if why.outside != 0 {
            tally.only_outside += 1;
        } else {
            tally.only_other += 1;
        }
    }
    tally.span += u64::from(why.span);
    if why.span {
        let step = ((why.index / STEP) as usize).min(STEPS - 1);
        tally.past[step] += 1;
        if why.constants {
            tally.span_constants += 1;
        } else {
            tally.past_alone[step] += 1;
        }
        tally.in_place = tally.in_place.max(u64::from(why.in_place));
    }
    tally.half += u64::from(why.half);
    tally.no_reason += u64::from(!why.constants && !why.span && !why.half);
    if views == 0 {
        tally.without_views += 1;
        return;
    }
    let new_views = new[0] + new[1];
    for (level, &hash) in hash.iter().enumerate() {
        let in_recording = seen.seen(mix(hash ^ IN_RECORDING, recording), frame).is_some();
        let within = back(seen.seen(hash, frame));
        let nearest = if in_recording { 0 } else { within.map_or(NOWHERE, |w| w + 1) };
        if let Some(found) = tally.found[level].get_mut(nearest) {
            found[0] += 1;
            found[1] += views;
            found[2] += new_views;
        }
    }
    if let Some(within) = back(seen.seen(mix(hash[SAME_VIEWS] ^ AT_HANDLE, table), frame)) {
        tally.at_handle[within] += 1;
    }
}

/// So many tables of a thread are counted before they go to the book.
const BATCH: u64 = 64;

thread_local! {
    static OWN: std::cell::RefCell<Tally> = std::cell::RefCell::new(Tally::default());
}

fn book() -> MutexGuard<'static, Tally> {
    static BOOK: OnceLock<Mutex<Tally>> = OnceLock::new();
    BOOK.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

fn seen() -> &'static Seen {
    static SEEN: OnceLock<Seen> = OnceLock::new();
    SEEN.get_or_init(|| Seen::new(crate::listrepeat::SLOTS))
}

/// A table at title handle `table` was made anew for a draw of `recording`
/// with the slots `slots` built (call it only when [`on`]).
pub(crate) fn rebuilt(recording: u64, table: u64, slots: impl Iterator<Item = Slot>, why: Why) {
    let began = std::time::Instant::now();
    OWN.with_borrow_mut(|own| {
        count(seen(), own, recording, crate::frame::current(), table, slots, why);
        own.ns += began.elapsed().as_nanos() as u64;
        if own.tables >= BATCH {
            book().merge(&std::mem::take(own));
        }
    });
}

/// This thread's counts so far, in the book (tests).
#[cfg(test)]
pub(crate) fn settle() {
    OWN.with_borrow_mut(|own| book().merge(&std::mem::take(own)));
}

/// Tables counted so far and not yet printed (tests).
#[cfg(test)]
pub(crate) fn tables_counted() -> u64 {
    book().tables
}

/// Tables a draw was refused for want of dynamic slots (the draw is dropped),
/// since the last line. Counted whatever the switch.
static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A draw found no dynamic slots for a table of it (`State::tables`).
pub(crate) fn refused() {
    REFUSED.fetch_add(1, Relaxed);
}

fn share(part: u64, whole: u64) -> f64 {
    100.0 * part as f64 / whole.max(1) as f64
}

/// The lines of `tally` over `frames` frames.
fn lines(tally: &Tally, frames: f64) -> Vec<String> {
    let f = frames.max(1.0);
    let per = |n: u64| n as f64 / f;
    let t = tally;
    let with_views = t.tables - t.without_views;
    let view_slots = t.slots[RESOURCE] + t.slots[PLACED];
    let new_views = t.new[0] + t.new[1];
    let mut out = vec![
        format!(
            "tables rebuilt, per frame (DILIH_TABLE_REPEAT_COUNT=1: live): {:.0} tables of {:.0} slots built: {:.0} constant buffers, {:.0} views of resources, {:.0} views of placed memory, {:.0} empty; {:.0} tables hold a constant buffer, {:.0} of them no view, {:.0} tables hold views; counting cost {:.2} ms a frame on the translating threads",
            per(t.tables),
            per(t.slots.iter().sum()),
            per(t.slots[CONSTANT]),
            per(t.slots[RESOURCE]),
            per(t.slots[PLACED]),
            per(t.slots[EMPTY]),
            per(t.with_constants),
            per(t.constants_alone),
            per(with_views),
            t.ns as f64 / 1e6 / f,
        ),
        format!(
            "tables rebuilt, why: {:.0} a frame ({:.1} %) only for their constant buffers (used in place had those bound in the mirror): {:.0} with one not 256-byte placed, {:.0} with all placed and one outside the mirror, {:.0} otherwise (DILIH_CBV_ALIGN off, or no constant there); {:.0} reach past the host heap's slots; {:.0} for a view of halves; {:.0} for none of these",
            per(t.only_constants),
            share(t.only_constants, t.tables),
            per(t.only_unaligned),
            per(t.only_outside),
            per(t.only_other),
            per(t.span),
            per(t.half),
            per(t.no_reason),
        ),
    ];
    for (level, what) in [
        (SAME_VIEWS, "the same views in the same slots (any constant buffers)"),
        (BUT_FOR_ADDRESSES, "the same views but for the addresses of placed memory"),
    ] {
        // Cumulative: found at most so far away.
        let mut sums = [[0u64; 3]; WHERE];
        let mut so_far = [0u64; 3];
        for (sum, found) in sums.iter_mut().zip(t.found[level]) {
            so_far.iter_mut().zip(found).for_each(|(a, b)| *a += b);
            *sum = so_far;
        }
        let row = |of: usize, whole: u64| sums.map(|s| format!("{:.1}", share(s[of], whole))).join(" / ");
        out.push(format!(
            "tables rebuilt, {what} as a table built before: earlier in their own recording / in their own frame / in the last 1 / 2 / 8 frames {} tables a frame, {} % of the tables with views, {} % of their view slots, {} % of the views new to their recording",
            sums.map(|s| format!("{:.0}", per(s[0]))).join(" / "),
            row(0, with_views),
            row(1, view_slots),
            row(2, new_views),
        ));
    }
    if t.span != 0 {
        // Up to the last step that holds a table.
        let last = t.past.iter().rposition(|&n| n != 0).map_or(0, |i| i + 1);
        let row = |steps: &[u64; STEPS]| steps[..last].iter().map(|&n| format!("{:.0}", per(n))).collect::<Vec<_>>().join(" ");
        out.push(format!(
            "tables rebuilt, past the host heap's slots (the title's first {} are in place): {:.0} a frame, {:.0} of them with a constant buffer that does not bind in the mirror either (rebuilt wherever they lie), {:.0} used in place in a heap that had their slots; by the title slot they begin at, in steps of {STEP} from 0: all {}; those used in place then {}",
            t.in_place,
            per(t.span),
            per(t.span_constants),
            per(t.span - t.span_constants),
            row(&t.past),
            row(&t.past_alone),
        ));
    }
    let mut at_handle = t.at_handle;
    for i in 1..at_handle.len() {
        at_handle[i] += at_handle[i - 1];
    }
    out.push(format!(
        "tables rebuilt, the same views at the same title handle as a table built before: in their own frame / in the last 1 / 2 / 8 frames {} tables a frame, {} % of the tables with views",
        at_handle.map(|n| format!("{:.0}", per(n))).join(" / "),
        at_handle.map(|n| format!("{:.1}", share(n, with_views))).join(" / "),
    ));
    let seen_row = |view: usize| {
        let mut sum = 0;
        t.new_seen[view]
            .map(|n| {
                sum += n;
                format!("{:.1}", share(sum, t.new[view]))
            })
            .join(" / ")
    };
    out.push(format!(
        "tables rebuilt, views new to their recording: {:.0} a frame of {:.0} view slots ({:.1} %): {:.0} of resources, {:.0} of placed memory; the same record was in a table earlier in their own frame / in the last 1 / 2 / 8 frames: of resources {} %, of placed memory {} %",
        per(new_views),
        per(view_slots),
        share(new_views, view_slots),
        per(t.new[0]),
        per(t.new[1]),
        seen_row(0),
        seen_row(1),
    ));
    out
}

/// For the frame lines (beside `list::thin`'s).
pub(crate) fn line(frames: f64) {
    let refused = REFUSED.swap(0, Relaxed);
    if refused != 0 {
        tracing::warn!(
            target: "dilih_gpu::list::thin",
            "tables refused for want of dynamic slots: {:.1} a frame (their draws are dropped; DILIH_TITLE_IN_PLACE leaves fewer, DILIH_DYNAMIC_SLOTS asks for more)",
            refused as f64 / frames.max(1.0)
        );
    }
    static EVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let on = on();
    if !on && !EVER.load(Relaxed) {
        return;
    }
    EVER.store(on, Relaxed);
    let tally = std::mem::take(&mut *book());
    if tally.tables == 0 {
        return;
    }
    for line in lines(&tally, frames) {
        tracing::info!(target: "dilih_gpu::list::thin", "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: u32 = u32::from_le_bytes(*b"vVIE");

    fn resource(i: u32) -> [u32; 3] {
        [TAG, i, 7]
    }

    fn constant(address: u32) -> [u32; 3] {
        [TAG, address, 1 << 30 | 0x80]
    }

    /// (Shape in the bits above the address' 40.)
    fn placed(shape: u32, address: u32) -> [u32; 3] {
        [TAG, address, 2 << 30 | shape << 8]
    }

    fn table(records: &[[u32; 3]]) -> Vec<Slot> {
        records.iter().enumerate().map(|(k, &words)| (k as u32, words, false)).collect()
    }

    const CONSTANTS: Why = Why { constants: true, span: false, half: false, unaligned: 1, outside: 0, index: 0, in_place: 0 };

    fn one(seen: &Seen, recording: u64, frame: u64, handle: u64, slots: &[Slot], why: Why) -> Tally {
        let mut tally = Tally::default();
        count(seen, &mut tally, recording, frame, handle, slots.iter().copied(), why);
        tally
    }

    /// Where the table was found at `level` (`NOWHERE`: not).
    fn nearest(tally: &Tally, level: usize) -> usize {
        tally.found[level].iter().position(|f| f[0] == 1).unwrap_or(NOWHERE)
    }

    #[test]
    fn records_are_classed_by_their_words() {
        use crate::descriptor::record_class;
        assert_eq!(record_class([0, 5, 7]), RecordClass::Empty);
        assert_eq!(record_class(resource(5)), RecordClass::Entry);
        assert_eq!(record_class(constant(0x1000)), RecordClass::Constant);
        assert_eq!(record_class(placed(3, 0x4000)), RecordClass::Placed(3));
        assert_eq!(record_class(placed(3, 0x8000)), RecordClass::Placed(3));
        // (What the title's calls write is classed so.)
        let mut slot = [0u32; 8];
        let at = slot.as_mut_ptr() as u64;
        crate::descriptor::record(at, crate::descriptor::View::Constant(0x7000_1230, 256));
        assert_eq!(record_class(crate::descriptor::record_at(at).unwrap()), RecordClass::Constant);
    }

    #[test]
    fn a_table_is_found_by_its_views_whatever_its_constants() {
        let seen = Seen::new(1 << 12);
        let first = table(&[constant(0x100), resource(1), resource(2), placed(4, 0x9000)]);
        let t = one(&seen, 1, 10, 0xA000, &first, CONSTANTS);
        assert_eq!((t.tables, t.slots), (1, [0, 1, 2, 1]));
        assert_eq!((t.with_constants, t.constants_alone, t.without_views), (1, 0, 0));
        assert_eq!(t.new, [2, 1]);
        assert_eq!([nearest(&t, SAME_VIEWS), nearest(&t, BUT_FOR_ADDRESSES)], [NOWHERE; 2]);
        // Other constants, the same views: found in its own recording, at both levels;
        // none of its views is new to the recording.
        let again = table(&[constant(0x200), resource(1), resource(2), placed(4, 0x9000)]);
        let t = one(&seen, 1, 10, 0xB000, &again, CONSTANTS);
        assert_eq!([nearest(&t, SAME_VIEWS), nearest(&t, BUT_FOR_ADDRESSES)], [0, 0]);
        assert_eq!(t.found[SAME_VIEWS][0], [1, 3, 0]);
        assert_eq!((t.new, t.at_handle), ([0, 0], [0; 4]));
        // Another recording of the same frame: in its own frame, the views new to it
        // (and seen in the frame).
        let t = one(&seen, 2, 10, 0xB000, &again, CONSTANTS);
        assert_eq!([nearest(&t, SAME_VIEWS), nearest(&t, BUT_FOR_ADDRESSES)], [1, 1]);
        assert_eq!(t.found[SAME_VIEWS][1], [1, 3, 3]);
        assert_eq!((t.new, t.new_seen), ([2, 1], [[2, 0, 0, 0], [1, 0, 0, 0]]));
        assert_eq!(t.at_handle, [1, 0, 0, 0]);
        // The placed memory elsewhere: the same only but for addresses; that view is
        // new and was in no table.
        let moved = table(&[constant(0x300), resource(1), resource(2), placed(4, 0xA000)]);
        let t = one(&seen, 3, 11, 0xC000, &moved, CONSTANTS);
        assert_eq!([nearest(&t, SAME_VIEWS), nearest(&t, BUT_FOR_ADDRESSES)], [NOWHERE, 2]);
        assert_eq!(t.found[BUT_FOR_ADDRESSES][2], [1, 3, 3]);
        assert_eq!((t.new, t.new_seen), ([2, 1], [[0, 2, 0, 0], [0; 4]]));
        // Another shape, a view in another slot, a constant where a view was, one view
        // more: other tables.
        for other in [
            table(&[constant(0x300), resource(1), resource(2), placed(5, 0x9000)]),
            table(&[constant(0x300), resource(2), resource(1), placed(4, 0x9000)]),
            table(&[resource(1), constant(0x300), resource(2), placed(4, 0x9000)]),
            table(&[constant(0x300), resource(1), resource(2), placed(4, 0x9000), resource(3)]),
        ] {
            let t = one(&seen, 4, 11, 0xD000, &other, CONSTANTS);
            assert_eq!([nearest(&t, SAME_VIEWS), nearest(&t, BUT_FOR_ADDRESSES)], [NOWHERE; 2], "{other:?}");
        }
        // The unsigned twin of a view is another slot.
        let mut twin = again.clone();
        twin[1].2 = true;
        let t = one(&seen, 4, 11, 0xD000, &twin, CONSTANTS);
        assert_eq!(nearest(&t, SAME_VIEWS), NOWHERE);
    }

    #[test]
    fn tables_are_found_in_the_frames_before() {
        let seen = Seen::new(1 << 12);
        let views = |n: u32| table(&[constant(n), resource(100 + n), resource(200 + n)]);
        // Table `n` is built in frame 20 and again `n` frames later.
        for n in [1, 2, 3, 8, 9] {
            one(&seen, u64::from(n), 20, 0x1000, &views(n), CONSTANTS);
        }
        for (n, level, handle) in [(1, 2, Some(1)), (2, 3, Some(2)), (3, 4, Some(3)), (8, 4, Some(3)), (9, NOWHERE, None)] {
            let t = one(&seen, 50 + u64::from(n), 20 + u64::from(n), 0x1000, &views(n), CONSTANTS);
            assert_eq!(nearest(&t, SAME_VIEWS), level, "{n} frames later");
            assert_eq!(t.at_handle.iter().position(|&a| a == 1), handle, "{n} frames later");
            // (Its views are new to the recording, and were seen as long ago.)
            assert_eq!(t.new, [2, 0]);
            assert_eq!(t.new_seen[0].iter().sum::<u64>(), if level == NOWHERE { 0 } else { 2 });
        }
        // At another handle: found, but not there.
        one(&seen, 70, 40, 0x1000, &views(30), CONSTANTS);
        let t = one(&seen, 71, 41, 0x2000, &views(30), CONSTANTS);
        assert_eq!((nearest(&t, SAME_VIEWS), t.at_handle), (2, [0; 4]));
    }

    #[test]
    fn reasons_and_tables_without_views() {
        let seen = Seen::new(1 << 10);
        let mut tally = Tally::default();
        let mut add = |records: &[[u32; 3]], why: Why| count(&seen, &mut tally, 1, 5, 0x1000, table(records).into_iter(), why);
        add(&[constant(1)], CONSTANTS);
        add(&[constant(2), [0, 0, 0]], Why { unaligned: 0, outside: 2, ..CONSTANTS });
        add(&[constant(3), resource(1)], Why { unaligned: 0, ..CONSTANTS });
        add(&[constant(4), resource(2)], Why { span: true, index: 3 * STEP + 5, in_place: 500_000, ..CONSTANTS });
        add(&[resource(3)], Why { half: true, ..Why::default() });
        add(&[resource(4)], Why::default());
        // Past the heap's slots with constants that bind: in place in a larger heap.
        add(&[constant(5), resource(5)], Why { span: true, constants: false, unaligned: 0, index: 9 * STEP, in_place: 400_000, ..CONSTANTS });
        add(&[resource(6)], Why { span: true, index: u32::MAX, ..Why::default() });
        assert_eq!((tally.span, tally.span_constants, tally.in_place), (3, 1, 500_000));
        assert_eq!((tally.past[3], tally.past[9], tally.past[STEPS - 1]), (1, 1, 1));
        assert_eq!((tally.past_alone[3], tally.past_alone[9], tally.past_alone[STEPS - 1]), (0, 1, 1));
        let text = lines(&tally, 1.0);
        let past = text.iter().find(|l| l.contains("past the host heap's slots (the title's first 500000 are in place)")).unwrap();
        assert!(past.contains("3 a frame, 1 of them with a constant buffer"), "{past}");
        assert!(past.contains("2 used in place in a heap that had their slots"), "{past}");
        assert!(past.contains("in steps of 65536 from 0: all 0 0 0 1 0 0 0 0 0 1"), "{past}");
        assert!(past.contains("those used in place then 0 0 0 0 0 0 0 0 0 1"), "{past}");
        (tally.span, tally.past, tally.past_alone, tally.span_constants, tally.in_place) = (1, [0; STEPS], [0; STEPS], 0, 0);
        tally.tables -= 2;
        tally.slots[CONSTANT] -= 1;
        tally.with_constants -= 1;
        assert_eq!(tally.tables, 6);
        assert_eq!((tally.with_constants, tally.constants_alone, tally.without_views), (4, 2, 2));
        assert_eq!((tally.only_constants, tally.only_unaligned, tally.only_outside, tally.only_other), (3, 1, 1, 1));
        assert_eq!((tally.span, tally.half, tally.no_reason), (1, 1, 1));
        // Tables without views are looked up nowhere.
        assert_eq!(tally.found.iter().flatten().map(|f| f[0]).sum::<u64>(), 0);
        let mut two = tally.clone();
        two.merge(&tally);
        assert_eq!((two.tables, two.slots[CONSTANT], two.only_constants, two.span), (12, 8, 6, 2));
    }

    #[test]
    fn the_lines_say_shares_per_frame() {
        let mut t = Tally { tables: 200, slots: [10, 300, 400, 200], with_constants: 180, constants_alone: 20, without_views: 40, ..Tally::default() };
        (t.only_constants, t.only_unaligned, t.only_outside, t.only_other) = (150, 100, 40, 10);
        (t.span, t.half, t.no_reason) = (30, 4, 16);
        t.new = [100, 100];
        t.new_seen = [[10, 40, 10, 20], [0, 5, 0, 5]];
        t.found[SAME_VIEWS] = [[40, 150, 0], [8, 30, 20], [32, 120, 60], [0, 0, 0], [16, 60, 20]];
        t.found[BUT_FOR_ADDRESSES] = [[80, 300, 0], [0, 0, 0], [40, 150, 100], [0, 0, 0], [0, 0, 0]];
        t.at_handle = [4, 12, 0, 16];
        t.ns = 3_000_000;
        let lines = lines(&t, 2.0);
        assert_eq!(lines.len(), 7);
        assert!(lines[0].contains("100 tables of 455 slots built: 150 constant buffers, 200 views of resources, 100 views of placed memory, 5 empty"), "{}", lines[0]);
        assert!(lines[0].contains("90 tables hold a constant buffer, 10 of them no view, 80 tables hold views; counting cost 1.50 ms"), "{}", lines[0]);
        assert!(lines[1].contains("why: 75 a frame (75.0 %) only for their constant buffers"), "{}", lines[1]);
        assert!(lines[1].contains("50 with one not 256-byte placed, 20 with all placed and one outside the mirror, 5 otherwise"), "{}", lines[1]);
        assert!(lines[1].contains("15 reach past the host heap's slots; 2 for a view of halves; 8 for none of these"), "{}", lines[1]);
        assert!(lines[2].contains("the same views in the same slots (any constant buffers) as a table built before"), "{}", lines[2]);
        assert!(lines[2].contains("20 / 24 / 40 / 40 / 48 tables a frame, 25.0 / 30.0 / 50.0 / 50.0 / 60.0 % of the tables with views"), "{}", lines[2]);
        assert!(lines[2].contains("25.0 / 30.0 / 50.0 / 50.0 / 60.0 % of their view slots, 0.0 / 10.0 / 40.0 / 40.0 / 50.0 % of the views new"), "{}", lines[2]);
        assert!(lines[3].contains("but for the addresses of placed memory as a table built before"), "{}", lines[3]);
        assert!(lines[3].contains("40 / 40 / 60 / 60 / 60 tables a frame, 50.0 / 50.0 / 75.0 / 75.0 / 75.0 %"), "{}", lines[3]);
        assert!(lines[4].contains("past the host heap's slots"), "{}", lines[4]);
        assert!(lines[5].contains("2 / 8 / 8 / 16 tables a frame, 2.5 / 10.0 / 10.0 / 20.0 % of the tables with views"), "{}", lines[5]);
        assert!(lines[6].contains("100 a frame of 300 view slots (33.3 %): 50 of resources, 50 of placed memory"), "{}", lines[6]);
        assert!(lines[6].contains("of resources 10.0 / 50.0 / 60.0 / 80.0 %, of placed memory 0.0 / 5.0 / 5.0 / 10.0 %"), "{}", lines[6]);
    }

    /// What the count costs on one thread: a frame of 18,000 tables of five
    /// slots, three in four with the views of a table of the frame before.
    /// `cargo test -p dilih-gpu --release --lib table_repeat_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a timing"]
    fn table_repeat_cost() {
        let seen = Seen::new(crate::listrepeat::SLOTS);
        let frames = 20u64;
        let mut tally = Tally::default();
        let began = std::time::Instant::now();
        for frame in 0..frames {
            for n in 0..18_000u32 {
                let moves = if n % 4 == 0 { frame as u32 * 100_000 } else { 0 };
                let slots = [
                    (0, constant(frame as u32 * 18_000 + n), false),
                    (1, resource(n % 3000), false),
                    (2, resource(5000 + n + moves), false),
                    (3, placed(n % 16, frame as u32 * 0x10_0000 + n * 256), false),
                    (4, resource(n % 700), false),
                ];
                count(&seen, &mut tally, frame * 256 + u64::from(n % 230), frame, 0x1000 + u64::from(n) * 160, slots.into_iter(), CONSTANTS);
            }
        }
        let ms = began.elapsed().as_secs_f64() * 1000.0 / frames as f64;
        println!("{ms:.2} ms a frame for {} tables a frame", tally.tables / frames);
        for line in lines(&tally, frames as f64) {
            println!("{line}");
        }
    }
}
