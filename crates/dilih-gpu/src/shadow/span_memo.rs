//! (`DILIH_FIND_SPAN`, live: off unless `1`; `verify`) The host copy of a range of title
//! memory, remembered by the thread that found it for every ask the same lookup must
//! answer the same way.
//!
//! Why: [`super::found`] and `loose_found` remember an answer by the ask itself (address
//! and bytes). The title places its per-draw buffers at addresses that move every frame,
//! so a view of one is an ask nobody made before, and each goes through the buffers' lock
//! and index, and outside buffer objects through the windows' lock and tree as well
//! (AO187/AO191: 2.8 ms a frame of the translating threads for the views new to their
//! recording, some 12,000 a frame). Nearly all of them lie in a few copies.
//!
//! **What is remembered.** With the answer, the asks that have it for certain while
//! neither map changes ([`Span`]):
//!
//! - The lookup takes the last title buffer, in the map's order, of those that start at
//!   or below the ask's address and end at or after its end
//!   (`find_index::holder`). Between the start of the last buffer at or below the address
//!   (`lo`) and the start of the first above it (`hi`), every address sees the same
//!   buffers at or below it. So for an ask in `[lo, hi)`:
//!   - a **buffer's copy** is the answer again if the ask ends inside that buffer
//!     (`end_most`) and past the end of every buffer that comes after it in that set
//!     (`end_over`: none of those can hold it, and the buffer keeps its place among the
//!     64 the lookup regards);
//!   - **no buffer** holds it if it ends at or after the end of an ask no buffer held
//!     (whatever held the longer one would have held that one).
//! - Outside buffers a window is named by the ask's cell alone where the lookup has one
//!   window to a cell of the grid (`loose`: not for asks that pick among several, tails
//!   and `find_any` on a finer grid, which are not remembered): the same window for every
//!   ask of the same kind that begins in that cell and ends in the window's last one.
//!
//! No flag on the buffers' map is needed: the neighbours are read under the map's lock
//! when the answer is remembered, and the memo is void once the map's count of changes
//! moves, as [`super::found`]'s is (any buffer that comes, goes or gets its copy counts).
//!
//! **Handing out** follows [`super::found`] and `loose_found`: the copy is taken (its count
//! raised), then the counts are read again; whoever lets a copy go counts first and then
//! looks whether anyone holds it. A window's ask is noted on it as `loose` notes it.
//!
//! **`verify`**: every answer the memo would give is also looked up as without it; the two
//! must be the same copy (differences are counted and logged, must be 0) and the lookup's
//! own answer is returned.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Weak};

use super::{Entry, Shadow};

static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_FIND_SPAN", mode_of);

pub(super) const OFF: u8 = 0;
pub(super) const ON: u8 = 1;
pub(super) const VERIFY: u8 = 2;

/// `DILIH_FIND_SPAN`'s value: `1` on, `verify`, anything else (and unset) off.
/// On by default since run AO198 (2026-12-04, live 3-way, 4 rounds): verify 0 differences, 87 % of asks answered
/// from a remembered span, CPU a translated call 3.11 -> 3.07 us, frames over 50 ms 304 -> 272; picture clean.
fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        None | Some("1") => u64::from(ON),
        Some("verify") => u64::from(VERIFY),
        _ => u64::from(OFF),
    }
}

/// The mode now.
pub(super) fn mode() -> u8 {
    #[cfg(test)]
    if let Some(mode) = TEST_MODE.with(std::cell::Cell::get) {
        return mode;
    }
    MODE.get() as u8
}

#[cfg(test)]
thread_local! {
    /// [`mode`] for the tests of one thread.
    pub(crate) static TEST_MODE: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// The kind of ask a window answers: without a length, and one that may take any window.
type Kind = (bool, bool);

/// An answer and the asks that have it: those of `[address, end)` with `lo <= address <
/// hi` and `end_over < end <= end_most`, while the maps' counts are `counts`.
struct Span {
    lo: u64,
    hi: u64,
    end_over: u64,
    end_most: u64,
    /// A window's kind of ask; `None`: a title buffer's copy, the answer to every kind.
    window: Option<Kind>,
    /// The buffers' count of changes, and for a window the windows' (else 0).
    counts: (u64, u64),
    copy: Weak<Shadow>,
}

impl Span {
    fn holds(&self, address: u64, end: u64, kind: Kind) -> bool {
        (self.lo..self.hi).contains(&address)
            && self.end_over < end
            && end <= self.end_most
            && self.window.is_none_or(|k| k == kind)
    }
}

/// Sets of the memo, by the ask's 4 MiB cell, and spans a set.
const SETS: usize = 128;
const WAYS: usize = 4;

thread_local! {
    /// The spans this thread remembers, and where the next goes in each set.
    static SPANS: std::cell::RefCell<(Vec<Option<Span>>, Vec<u8>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

/// The set of an ask: by its 4 MiB cell (a window's whole span; a buffer's span is found
/// again once per cell of it that is asked about).
fn set_of(address: u64) -> usize {
    (((address >> 22).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 57) as usize % SETS
}

/// The counts a span of this kind is valid under, now.
fn counts_now(window: bool) -> (u64, u64) {
    let buffers = super::BUFFERS_CHANGED.load(Ordering::SeqCst);
    (buffers, if window { super::loose_found::LOOSE_CHANGED.load(Ordering::SeqCst) } else { 0 })
}

/// The copy this thread remembers for the ask `[address, end)` of `kind`, if the maps
/// did not change since. A window's ask is noted on it unless `quiet` (`verify`: the
/// lookup that follows notes it).
pub(super) fn found(address: u64, end: u64, kind: Kind, quiet: bool) -> Option<Arc<Shadow>> {
    let hit = SPANS.with_borrow(|(spans, _)| {
        let set = spans.get(set_of(address) * WAYS..set_of(address) * WAYS + WAYS)?;
        set.iter().flatten().find_map(|s| {
            (s.holds(address, end, kind) && s.counts == counts_now(s.window.is_some()))
                .then(|| s.copy.upgrade().map(|copy| (copy, s.window.is_some(), s.counts)))
                .flatten()
        })
    });
    let Some((copy, window, counts)) = hit else {
        count(MISS);
        return None;
    };
    // Whoever takes a map to let a copy go that nobody holds finds it held now, or had
    // counted before: then it is not handed out.
    std::sync::atomic::fence(Ordering::SeqCst);
    if counts_now(window) != counts {
        count(MISS);
        return None;
    }
    count(if window { HIT_WINDOW } else { HIT_BUFFER });
    if window && !quiet {
        super::note_window_ask(&copy, address, end, kind.0);
    }
    Some(copy)
}

fn remember(address: u64, span: Span) {
    count(REMEMBERED);
    SPANS.with_borrow_mut(|(spans, next)| {
        if spans.is_empty() {
            spans.resize_with(SETS * WAYS, || None);
            next.resize(SETS, 0);
        }
        let set = set_of(address);
        let ways = &mut spans[set * WAYS..set * WAYS + WAYS];
        // In place of a span of the same answer and kind that holds the same address
        // (an ask that ended lower: the new one says more), else the oldest.
        let same = ways.iter().position(|s| {
            s.as_ref().is_some_and(|s| {
                s.window == span.window && (s.lo..s.hi).contains(&address) && Weak::ptr_eq(&s.copy, &span.copy)
            })
        });
        let at = same.unwrap_or_else(|| {
            let at = usize::from(next[set]) % WAYS;
            next[set] = next[set].wrapping_add(1);
            at
        });
        ways[at] = Some(span);
    });
}

/// The start of the last buffer at or below `address` (0: none) and of the first above
/// it (`u64::MAX`: none): between them every address has the same buffers at or below it.
/// `map` is the buffers', its lock held.
pub(super) fn between(map: &BTreeMap<(u64, usize), Entry>, address: u64) -> (u64, u64) {
    let at = (address, usize::MAX);
    let lo = map.range(..=at).next_back().map_or(0, |(key, _)| key.0);
    let hi = map.range((Bound::Excluded(at), Bound::Unbounded)).next().map_or(u64::MAX, |(key, _)| key.0);
    (lo, hi)
}

/// Buffers after the answer's, at or below the ask, looked at for their ends when an
/// answer is remembered; with more the answer is not remembered.
const AFTER: usize = 16;

/// The span of asks answered by the buffer `key` (ending at `buffer_end`), the answer
/// to the ask at `address`: see the module. `None`: too many buffers lie after it.
fn buffer_span(
    map: &BTreeMap<(u64, usize), Entry>,
    key: (u64, usize),
    buffer_end: u64,
    address: u64,
) -> Option<(u64, u64, u64, u64)> {
    let (lo, hi) = between(map, address);
    let mut end_over = 0;
    let mut seen = 0;
    for (_, entry) in map.range((Bound::Excluded(key), Bound::Included((address, usize::MAX)))) {
        seen += 1;
        if seen > AFTER {
            return None;
        }
        end_over = end_over.max(entry.end);
    }
    Some((lo, hi, end_over, buffer_end))
}

/// Remembers `copy`, the copy of the title buffer `key` the lookup answered the ask at
/// `address` with while the buffers' count was `changed`. `map` is the buffers', its
/// lock held since the answer was found.
pub(super) fn remember_buffer(
    map: &BTreeMap<(u64, usize), Entry>,
    key: (u64, usize),
    buffer_end: u64,
    address: u64,
    changed: u64,
    copy: &Arc<Shadow>,
) {
    let Some((lo, hi, end_over, end_most)) = buffer_span(map, key, buffer_end, address) else {
        count(NOT_REMEMBERED);
        return;
    };
    remember(address, Span { lo, hi, end_over, end_most, window: None, counts: (changed, 0), copy: Arc::downgrade(copy) });
}

/// The grid the window of an ask of `kind` is named on, if the lookup names it by the
/// ask's cell alone (`loose`).
fn grid_of(kind: Kind) -> Option<u64> {
    let (unsized_ask, any) = kind;
    if unsized_ask {
        (!super::tails()).then_some(super::WINDOW)
    } else {
        (!(any && super::fine())).then(super::window)
    }
}

/// The span of asks of one kind answered by the window `(start, bytes)` on a grid of
/// `grid` bytes, the answer to the ask `[address, end)` that no buffer held, where
/// `between` is [`between`] of the ask: see the module. `None`: not the window the
/// ask's cell names.
fn window_span(
    (start, bytes): (u64, u64),
    grid: u64,
    address: u64,
    end: u64,
    between: (u64, u64),
) -> Option<(u64, u64, u64, u64)> {
    if super::window_of(address, end, grid) != (start, bytes) {
        return None;
    }
    let last = start + bytes;
    Some((between.0.max(start), between.1.min(start + grid), (end - 1).max(last - grid), last))
}

/// Remembers `window`, the window the lookup answered the ask `[address, end)` of `kind`
/// with, which no buffer held: `between` and `counts` (both maps' counts of changes) were
/// read under the buffers' lock, before the windows' map was looked at.
pub(super) fn remember_window(
    address: u64,
    end: u64,
    kind: Kind,
    between: (u64, u64),
    counts: (u64, u64),
    window: &Arc<Shadow>,
) {
    let span = grid_of(kind).and_then(|grid| window_span(window.span(), grid, address, end, between));
    let Some((lo, hi, end_over, end_most)) = span else {
        count(NOT_REMEMBERED);
        return;
    };
    remember(address, Span { lo, hi, end_over, end_most, window: Some(kind), counts, copy: Arc::downgrade(window) });
}

/// `verify`: the memo's answer `memo` beside the lookup's own, `real`, for one ask.
pub(super) fn verified(address: u64, end: u64, memo: &Arc<Shadow>, real: Option<&Arc<Shadow>>) {
    count(VERIFIED);
    if real.is_some_and(|real| Arc::ptr_eq(real, memo)) {
        return;
    }
    let n = DIFFERED.fetch_add(1, Relaxed);
    if n < 16 {
        tracing::error!(
            address = format_args!("{address:#x}"),
            end = format_args!("{end:#x}"),
            memo = ?memo.span(),
            lookup = ?real.map(|s| s.span()),
            "DILIH_FIND_SPAN=verify: the memo's copy is not the lookup's"
        );
    }
}

const HIT_BUFFER: usize = 0;
const HIT_WINDOW: usize = 1;
const MISS: usize = 2;
const REMEMBERED: usize = 3;
const NOT_REMEMBERED: usize = 4;
const VERIFIED: usize = 5;
const N: usize = 6;

static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
/// `verify`'s differences since the start (must be 0).
static DIFFERED: AtomicU64 = AtomicU64::new(0);

fn count(what: usize) {
    COUNTS[what].fetch_add(1, Relaxed);
}

/// For tests: hits (buffers', windows'), misses, verified, and verify's differences
/// since the start.
#[cfg(test)]
pub(crate) fn counts() -> (u64, u64, u64, u64, u64) {
    (
        COUNTS[HIT_BUFFER].load(Relaxed),
        COUNTS[HIT_WINDOW].load(Relaxed),
        COUNTS[MISS].load(Relaxed),
        COUNTS[VERIFIED].load(Relaxed),
        DIFFERED.load(Relaxed),
    )
}

fn text(mode: u8, c: [f64; N], differed: u64) -> String {
    let asks = (c[HIT_BUFFER] + c[HIT_WINDOW] + c[MISS]).max(1.0);
    format!(
        "host copies found by span, per frame (DILIH_FIND_SPAN={}: live): of {:.0} asks no thread remembered by the ask itself, \
         {:.0} answered from a remembered span of a title buffer's copy and {:.0} of a window ({:.1} %), {:.0} looked up; \
         {:.0} spans remembered, {:.0} answers not remembered (many buffers behind the answer's, or a window picked among \
         several); verify: {:.0} checked against the lookup ({differed} differences since the start: must be 0)",
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        asks,
        c[HIT_BUFFER],
        c[HIT_WINDOW],
        (c[HIT_BUFFER] + c[HIT_WINDOW]) / asks * 100.0,
        c[MISS],
        c[REMEMBERED],
        c[NOT_REMEMBERED],
        c[VERIFIED],
    )
}

/// The frame line (with the other frame lines of `dilih_gpu::list::thin`); nothing while
/// the switch is off and nothing was counted.
pub(crate) fn line(frames: f64) {
    let mode = mode();
    let frames = frames.max(1.0);
    let c: [f64; N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames);
    if mode == OFF && c.iter().all(|&n| n == 0.0) {
        return;
    }
    tracing::info!(target: "dilih_gpu::list::thin", "{}", text(mode, c, DIFFERED.load(Relaxed)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(end: u64) -> Entry {
        Entry { end, uav: true, shadow: None }
    }

    #[test]
    fn the_switch_is_off_unless_one_or_verify() {
        assert_eq!(mode_of(None), u64::from(ON));
        assert_eq!(mode_of(Some("0")), u64::from(OFF));
        assert_eq!(mode_of(Some("on")), u64::from(OFF));
        assert_eq!(mode_of(Some(" 1 ")), u64::from(ON));
        assert_eq!(mode_of(Some("verify")), u64::from(VERIFY));
    }

    /// Every ask a buffer's span holds is answered by that buffer in the lookup's own
    /// walk, and every ask a no-buffer span holds by none: over buffers inside buffers,
    /// buffers sharing a start, and runs of more than 64.
    #[test]
    fn a_span_holds_only_asks_the_walk_answers_the_same() {
        let mut seed = 0x1234_5678_9ABC_DEF1_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let base = 0x7d00_0000_0000_u64;
        let (mut buffers, mut none, mut held) = (0u32, 0u32, 0u32);
        for round in 0..60 {
            let mut map: BTreeMap<(u64, usize), Entry> = BTreeMap::new();
            // Big buffers with small ones inside, some sharing a start; later rounds
            // with long runs of small ones (the walk's bound of 64 decides).
            let many = if round < 30 { 40 } else { 400 };
            for _ in 0..many {
                let id = 1 + (next() % 5) as usize;
                let start = base + (next() % 2048) * 64;
                let len = match next() % if round < 30 { 6 } else { 200 } {
                    0 => 64 << 10,
                    1 => 4 << 10,
                    _ => 64 + (next() % 8) * 64,
                };
                map.insert((start, id), entry(start + len));
            }
            for _ in 0..400 {
                let address = base + next() % (2048 * 64 + 4096);
                let end = address + 1 + next() % 512;
                let answer = super::super::find_index::walk(&map, address, end);
                let between = between(&map, address);
                let span = match answer {
                    Some(key) => {
                        let Some(span) = buffer_span(&map, key, map[&key].end, address) else { continue };
                        buffers += 1;
                        span
                    }
                    // (No buffer: asks in the same gap that end at or after this one.)
                    None => {
                        none += 1;
                        (between.0, between.1, end - 1, u64::MAX)
                    }
                };
                let span =
                    Span { lo: span.0, hi: span.1, end_over: span.2, end_most: span.3, window: None, counts: (0, 0), copy: Weak::new() };
                assert!(span.holds(address, end, (false, false)), "its own ask");
                for _ in 0..40 {
                    let a = address.saturating_sub(300) + next() % 600;
                    let e = a + 1 + next() % 1024;
                    if span.holds(a, e, (false, false)) {
                        held += 1;
                        assert_eq!(
                            super::super::find_index::walk(&map, a, e),
                            answer,
                            "round {round}: ask {a:#x}..{e:#x} in the span of {address:#x}..{end:#x}"
                        );
                    }
                }
            }
        }
        assert!(buffers > 1000 && none > 1000 && held > 10_000, "{buffers} {none} {held}");
    }

    /// A window's span: the asks of its cell that end in its last cell, inside the gap
    /// between the buffers around the ask, ending at or after an ask no buffer held.
    #[test]
    fn a_windows_span_is_its_cells_asks() {
        const G: u64 = 4 << 20;
        let cell = 0x7d00_0040_0000_u64;
        // One cell's window, no buffers anywhere.
        let span = window_span((cell, G), G, cell + 0x1000, cell + 0x1400, (0, u64::MAX)).expect("the cell's window");
        assert_eq!(span, (cell, cell + G, cell + 0x13ff, cell + G));
        // An ask across the line names a window of two cells: this one is not it.
        assert_eq!(window_span((cell, G), G, cell + G - 16, cell + G + 16, (0, u64::MAX)), None);
        let two = window_span((cell, 2 * G), G, cell + G - 16, cell + G + 16, (0, u64::MAX)).expect("two cells");
        assert_eq!(two, (cell, cell + G, cell + G + 15, cell + 2 * G));
        // Every ask the span holds names the same window.
        for (a, e) in [(cell, cell + G + 16), (cell + G - 1, cell + 2 * G), (cell + 5, cell + G + 1)] {
            let s = Span { lo: two.0, hi: two.1, end_over: two.2, end_most: two.3, window: Some((false, false)), counts: (0, 0), copy: Weak::new() };
            assert_eq!(s.holds(a, e, (false, false)), e > cell + G + 15, "{a:#x}..{e:#x}");
            assert_eq!(super::super::window_of(a, e, G), (cell, 2 * G));
            assert!(!s.holds(a, e, (true, false)), "another kind of ask");
        }
        // Buffers around the ask bound it: one that starts in the cell above the ask,
        // one below.
        let bounded = window_span((cell, G), G, cell + 0x1000, cell + 0x1400, (cell + 0x800, cell + 0x8000)).expect("bounded");
        assert_eq!(bounded, (cell + 0x800, cell + 0x8000, cell + 0x13ff, cell + G));
        // A finer grid: the window's first cell only.
        let fine = window_span((cell, 1 << 20), 1 << 20, cell + 16, cell + 32, (0, u64::MAX)).expect("fine");
        assert_eq!(fine, (cell, cell + (1 << 20), cell + 31, cell + (1 << 20)));
    }

    /// On the host: asks that share an answer get it from the memo, the same copy the
    /// lookup gives; a buffer that comes or goes voids it; `verify` finds no difference.
    #[test]
    fn the_memo_answers_as_the_lookup_does() {
        if crate::host::host().is_none() {
            return; // no host GPU
        }
        struct Mode;
        impl Drop for Mode {
            fn drop(&mut self) {
                TEST_MODE.with(|t| t.set(None));
            }
        }
        let _mode = Mode;
        let mode = |m: u8| TEST_MODE.with(|t| t.set(Some(m)));
        const G: u64 = 4 << 20;
        // A whole 4 MiB cell of memory of our own (never given back: copies may read it).
        let memory: &'static mut [u8] = vec![0u8; 3 * G as usize].leak();
        let cell = (memory.as_ptr() as u64).next_multiple_of(G);
        let find = |at: u64, len: u64| super::super::find(cell + at, len).expect("a copy");
        let plain = |at: u64, len: u64| {
            mode(OFF);
            let copy = find(at, len);
            mode(ON);
            copy
        };
        let same = |a: &Arc<Shadow>, b: &Arc<Shadow>| Arc::ptr_eq(a, b);
        mode(ON);
        // Outside buffers: the cell's window, for every ask of the kind that ends later.
        // (The ask that makes a copy changes the map: the next one is the first remembered.)
        let window = find(0x1000, 256);
        assert_eq!(window.span(), (cell, G));
        assert!(same(&find(0x1000, 256), &window));
        let before = counts();
        assert!(same(&find(0x3000, 64), &window));
        assert!(counts().1 > before.1, "a later ask of the cell is answered from the span");
        assert!(same(&plain(0x3000, 64), &window));
        // One that ends lower, and one without a length, are looked up (and are the window's too).
        let before = counts();
        assert!(same(&find(16, 16), &window));
        assert!(same(&find(0x3000, 1), &window));
        assert_eq!(counts().1, before.1);
        // A title buffer comes over part of the cell: nothing remembered holds.
        super::super::register(0x5151, cell + 0x2000, 0x1000);
        let big = find(0x2010, 64);
        assert!(!same(&big, &window));
        assert!(same(&find(0x2010, 64), &big));
        let before = counts();
        assert!(same(&find(0x2100, 32), &big));
        assert!(counts().0 > before.0, "an ask inside the same buffer is answered from the span");
        assert!(same(&plain(0x2100, 32), &big));
        // Beside and across the buffer: the window.
        assert!(same(&find(0x3000, 64), &window));
        assert!(same(&find(0x3800, 64), &window));
        assert!(same(&find(0x1000, 0x1800), &window));
        assert!(same(&find(0x2f00, 0x200), &window));
        // A small buffer inside the big one: asks it holds are its own, those that end
        // past it the big one's.
        super::super::register(0x5252, cell + 0x2400, 0x100);
        let small = find(0x2410, 16);
        assert!(!same(&small, &big) && !same(&small, &window));
        assert!(same(&find(0x2410, 16), &small));
        assert!(same(&find(0x2480, 0x200), &big));
        let before = counts();
        assert!(same(&find(0x24f0, 0x20), &big));
        assert!(same(&find(0x2420, 0x10), &small));
        assert!(counts().0 >= before.0 + 2);
        assert!(same(&find(0x2100, 32), &big));
        assert!(same(&find(0x23f0, 0x40), &big));
        for (at, len) in [(0x24f0, 0x20), (0x2420, 0x10), (0x2100, 32), (0x23f0, 0x40), (0x3800, 64)] {
            assert!(same(&find(at, len), &plain(at, len)), "{at:#x}+{len:#x}");
        }
        // `verify`: every remembered answer checked against the lookup.
        mode(VERIFY);
        let before = counts();
        // (Asks not made before: the thread remembers those by themselves, before the spans.)
        for (at, len) in [(0x24f4, 0x20), (0x2424, 0x10), (0x2104, 32), (0x23f4, 0x40), (0x3804, 64), (0x2f04, 0x200)] {
            assert!(same(&find(at, len), &plain(at, len)), "{at:#x}+{len:#x}");
            mode(VERIFY);
        }
        let after = counts();
        assert!(after.3 >= before.3 + 4, "{before:?} {after:?}");
        assert_eq!(after.4, 0, "no difference");
        // The buffers go: the window again.
        mode(ON);
        super::super::unregister(0x5252, cell + 0x2400);
        super::super::unregister(0x5151, cell + 0x2000);
        assert!(same(&find(0x2010, 64), &window));
        assert!(same(&find(0x2420, 0x10), &window));
    }

    #[test]
    fn the_line_names_every_count() {
        let c: [f64; N] = std::array::from_fn(|i| 100.0 + i as f64);
        let line = text(ON, c, 0);
        assert!(line.contains("DILIH_FIND_SPAN=1"), "{line}");
        for i in [HIT_BUFFER, HIT_WINDOW, MISS, REMEMBERED, NOT_REMEMBERED, VERIFIED] {
            assert!(line.contains(&format!("{}", 100 + i)), "count {i}: {line}");
        }
        assert!(text(VERIFY, c, 3).contains("3 differences"));
    }
}
