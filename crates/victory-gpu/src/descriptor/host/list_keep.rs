//! The list views of a thread's last recordings, kept
//! (`VICTORY_LIST_VIEWS_KEEP=<n>`; 0, the default: as before).
//!
//! Why: a thread keeps the descriptors it made for one recording of a list
//! ([`ListViews`], keyed by the recording's number and the record's words)
//! and let go of all of them whenever it made a view for another recording.
//! The threads that translate lists (`crate::list::thin`, 8 to 12 of them)
//! take up a recording's pieces in turn, whichever is free, so a thread that
//! comes back to a recording has mostly been at another one since: each
//! view the recording's fresh tables hold was made again (a view table
//! lookup, `super::make_twinned`: one or two host descriptors, a map entry),
//! and what was known of it (`Listed`: brought up to date at an epoch of the
//! list, noted in a title slot) was done again with it. With `n`, a thread
//! keeps the views of the last `n` recordings it left besides its current
//! one, each in a heap of its own; the least recently left is let go of
//! first, and its heap holds the next recording's.
//!
//! Why that is safe: a recording's number is drawn once from a counter and
//! dropped when the list is reset or its tables are given back
//! (`crate::draw::State`), so a kept set is only ever found by the
//! recording it was made for, and holds what that recording's own earlier
//! pieces made. Only one thread at a time translates a recording (it is in
//! the line once, `scheduled`). A thread could always pick a recording up
//! again with its views as it left them, however long it was away and
//! whatever other threads did meanwhile (other recordings, other pieces of
//! this one), if it translated nothing else in between: a thread that
//! waited. Keeping makes that so after other recordings too; it adds no
//! state a view is used in that a thread could not reach before, as each
//! kept set is in a heap and a map of its own that only its recording's
//! pieces write. Of what is known of a view, the epoch it was brought up to
//! date at is the list's ([`crate::host::HostList::epoch`], numbers no other
//! list has) and stays as it was; the title slot it was noted in
//! (`Listed::tabled`) is forgotten when the views are brought back, so the
//! first draw after that notes the slot and makes it in place again as a
//! view made anew would.
//!
//! Cost: a heap of [`ListViews::SLOTS`] descriptors per kept set (made the
//! first time it is needed, then used again), and the host resources the
//! kept views name stay referenced until their set is let go of.
//!
//! Counters (the `VICTORY_THIN` line's "list views per frame"): only while
//! views are kept (at `n = 0` a switch is the clear it was, and
//! the line is not written).

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::ListViews;

/// The most recordings' views a thread keeps besides its current one.
const MOST: usize = 16;

/// How many recordings' views a thread keeps besides its current one
/// (`VICTORY_LIST_VIEWS_KEEP`).
pub(crate) fn keep() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST_KEEP.get() {
        return n;
    }
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let n = keep_asked(std::env::var("VICTORY_LIST_VIEWS_KEEP").ok().as_deref());
        if n > 0 {
            tracing::info!(n, "the list views of a thread's last recordings are kept (VICTORY_LIST_VIEWS_KEEP)");
        }
        n
    })
}

/// `VICTORY_LIST_VIEWS_KEEP`'s value: 0 if unset or not a number, at most
/// [`MOST`].
fn keep_asked(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(0usize).min(MOST)
}

thread_local! {
    /// The views this thread keeps of recordings it left, least recently
    /// left first.
    static KEPT: RefCell<Vec<ListViews>> = const { RefCell::new(Vec::new()) };
    /// The last recordings this thread made list views for, the current one
    /// first (0: none).
    static RECENT: RefCell<[u64; RECENT_COUNT]> = const { RefCell::new([0; RECENT_COUNT]) };
    /// The current recording is one this thread was at before, and its views
    /// were not kept: what it makes it may have made before.
    static AGAIN: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static TEST_KEEP: Cell<Option<usize>> = const { Cell::new(None) };
}

const RECENT_COUNT: usize = 32;

/// This thread makes a view for `recording`, and its views are another
/// recording's: they are let go of (n = 0, as before), or kept and those
/// kept of `recording` brought back.
pub(super) fn switch(views: &mut ListViews, recording: u64) {
    let n = keep();
    if n == 0 {
        // As before: what was made for the recording left is let go of.
        // (And nothing else, no note or count: the counters are
        // kept only while views are kept, as 8 to 12 threads would write
        // them on every switch and view made.)
        views.recording = recording;
        #[cfg(feature = "diagnostics")]
        let_go_counted(views.made.len());
        views.made.clear();
        return;
    }
    let since = note_recent(recording);
    let switched = KEPT.with(|kept| switch_in(views, &mut kept.borrow_mut(), recording, n, ListViews::new));
    STATS[SWITCHES].fetch_add(1, Relaxed);
    STATS[since.map_or(NEW_HERE, back_after)].fetch_add(1, Relaxed);
    if switched == Switched::BroughtBack {
        STATS[BROUGHT_BACK].fetch_add(1, Relaxed);
    }
    AGAIN.set(since.is_some() && switched != Switched::BroughtBack);
}

/// When a view is begun to be made: now if views are kept (for the cost of
/// one, [`made`]).
pub(super) fn began() -> Option<std::time::Instant> {
    (keep() > 0).then(std::time::Instant::now)
}

/// A view was made, begun at `began` ([`began`]: none unless views are
/// kept, and then nothing is counted).
pub(super) fn made(began: Option<std::time::Instant>) {
    let Some(began) = began else { return };
    STATS[MADE].fetch_add(1, Relaxed);
    if AGAIN.get() {
        STATS[MADE_AGAIN].fetch_add(1, Relaxed);
    }
    STATS[MADE_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    STATS[MADE_TIMED].fetch_add(1, Relaxed);
}

/// `views` list views were let go of (a set cleared), for the tables line
/// (`crate::diag::tables`: a set kept is still in the table).
#[cfg(feature = "diagnostics")]
fn let_go_counted(views: usize) {
    crate::diag::tables::add(crate::diag::tables::LIST_VIEWS, crate::diag::tables::REMOVE, views as u64);
}

/// Notes `recording` as this thread's current one: how many others it made
/// views for since it last did for that one (`None`: not among its last
/// [`RECENT_COUNT`]).
fn note_recent(recording: u64) -> Option<usize> {
    RECENT.with(|recent| {
        let mut recent = recent.borrow_mut();
        let found = recent.iter().position(|&r| r == recording);
        recent.copy_within(0..found.unwrap_or(RECENT_COUNT - 1), 1);
        recent[0] = recording;
        found
    })
}

/// What a thread's views of a recording are to [`switch_in`] (a trait for
/// the tests, which need no device).
pub(super) trait Views {
    fn recording(&self) -> u64;
    fn holds_none(&self) -> bool;
    /// Lets go of what it holds; it holds `recording`'s views from now on.
    fn begin(&mut self, recording: u64);
    /// It is the thread's current set again.
    fn brought_back(&mut self);
}

impl Views for ListViews {
    fn recording(&self) -> u64 {
        self.recording
    }

    fn holds_none(&self) -> bool {
        self.made.is_empty()
    }

    fn begin(&mut self, recording: u64) {
        self.recording = recording;
        #[cfg(feature = "diagnostics")]
        let_go_counted(self.made.len());
        self.made.clear();
        self.stint = Stint::default();
    }

    fn brought_back(&mut self) {
        for made in self.made.values_mut() {
            made.listed.tabled = None;
        }
        self.stint.brought_back(self.made.len());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Switched {
    /// What it held was let go of, as before (nothing kept, nothing to
    /// keep, or no heap for another set).
    Cleared,
    /// The views kept of the recording are the current ones again.
    BroughtBack,
    /// The views of the recording left are kept; the new one begins with
    /// none, in a set let go of or made.
    Began,
}

/// [`switch`] with `n` kept at most, `kept` least recently left first;
/// `fresh` makes another set.
pub(super) fn switch_in<V: Views>(
    current: &mut V,
    kept: &mut Vec<V>,
    recording: u64,
    n: usize,
    fresh: impl FnOnce() -> Option<V>,
) -> Switched {
    if n == 0 {
        current.begin(recording);
        return Switched::Cleared;
    }
    if let Some(at) = kept.iter().position(|v| v.recording() == recording) {
        let mut left = kept.remove(at);
        std::mem::swap(current, &mut left);
        current.brought_back();
        put_back(kept, left);
        return Switched::BroughtBack;
    }
    if current.recording() == 0 || current.holds_none() {
        current.begin(recording);
        return Switched::Cleared;
    }
    let spare = if kept.len() >= n {
        // The least recently left (more than one only if `n` was lowered).
        let over = kept.len() + 1 - n;
        kept.drain(..over).last()
    } else {
        fresh()
    };
    let Some(mut spare) = spare else {
        current.begin(recording);
        return Switched::Cleared;
    };
    spare.begin(recording);
    put_back(kept, std::mem::replace(current, spare));
    Switched::Began
}

/// Keeps `left` as the most recently left, or as the first to go if it
/// holds nothing.
fn put_back<V: Views>(kept: &mut Vec<V>, left: V) {
    if left.recording() == 0 || left.holds_none() {
        kept.insert(0, left);
    } else {
        kept.push(left);
    }
}

/// Of a thread's views of a recording: which of those made before they were
/// last brought back were used again since (each a view not made again).
#[derive(Default)]
pub(crate) struct Stint {
    /// Slots below this were made before (0: they were never brought back).
    before: u32,
    /// Those used again, a bit for each (slot / 2).
    used: Vec<u64>,
}

impl Stint {
    fn brought_back(&mut self, views: usize) {
        self.before = (2 * views).min(ListViews::SLOTS as usize) as u32;
        self.used.clear();
        self.used.resize(views.div_ceil(64), 0);
    }

    /// The view at slot `at` is copied for a table.
    #[inline]
    pub(super) fn reused(&mut self, at: u32) {
        if at < self.before {
            self.first_use(at);
        }
    }

    fn first_use(&mut self, at: u32) {
        let pair = (at / 2) as usize;
        if let Some(word) = self.used.get_mut(pair / 64)
            && *word & 1 << (pair % 64) == 0
        {
            *word |= 1 << (pair % 64);
            STATS[REUSED].fetch_add(1, Relaxed);
        }
    }

    /// How many views made before were used again since.
    #[cfg(test)]
    fn reused_count(&self) -> u32 {
        self.used.iter().map(|w| w.count_ones()).sum()
    }
}

/// Since the last frame-rate line: switches of a thread to another
/// recording; of them, to one not among its last [`RECENT_COUNT`], and
/// back to one after 1, 2, 3-4, 5-8 and more others; kept views brought
/// back; views made, and made in a recording the thread was at before
/// without its views kept (made again, at most); views brought back used
/// again (not made again); the nanoseconds of the views made while views
/// are kept, and how many those are.
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
const SWITCHES: usize = 0;
const NEW_HERE: usize = 1;
const BACK_AFTER: [usize; 5] = [2, 3, 4, 5, 6];
const BROUGHT_BACK: usize = 7;
const MADE: usize = 8;
const MADE_AGAIN: usize = 9;
const REUSED: usize = 10;
const MADE_NS: usize = 11;
const MADE_TIMED: usize = 12;

/// The [`STATS`] entry of a switch back after `others` other recordings.
fn back_after(others: usize) -> usize {
    BACK_AFTER[match others {
        0 | 1 => 0,
        2 => 1,
        3..=4 => 2,
        5..=8 => 3,
        _ => 4,
    }]
}

/// For the frame-rate line (`crate::list::thin::line`).
pub(crate) fn line(frames: f64) {
    let s: [u64; 13] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    if s[SWITCHES] == 0 {
        return;
    }
    let per = |i: usize| s[i] as f64 / frames;
    let us = if s[MADE_TIMED] > 0 { s[MADE_NS] as f64 / s[MADE_TIMED] as f64 / 1000.0 } else { 0.0 };
    let [b1, b2, b4, b8, far] = BACK_AFTER.map(per);
    tracing::info!(
        "list views per frame (VICTORY_LIST_VIEWS_KEEP={}): {:.1} switches of a thread to another recording: \
         {:.1} to one new to the thread, back to one after 1 other {b1:.1}, 2 {b2:.1}, 3-4 {b4:.1}, 5-8 {b8:.1}, more {far:.1}; \
         kept views brought back {:.1}; views made {:.1}, {:.1} of them in a recording the thread was at before \
         without its views kept (made again, at most); views brought back used again {:.1} (not made again); \
         a view made in {us:.2} us (timed while views are kept): about {:.0} us a frame saved",
        keep(),
        per(SWITCHES),
        per(NEW_HERE),
        per(BROUGHT_BACK),
        per(MADE),
        per(MADE_AGAIN),
        per(REUSED),
        per(REUSED) * us
    );
}

#[cfg(test)]
mod tests {
    use super::super::{HostHeap, LIST_VIEWS, View, list_views, listed_view, note_listed};
    use super::*;

    /// A thread's views of a recording, without a device: the record words
    /// it holds, and how often it was brought back.
    #[derive(Debug, Default)]
    struct Fake {
        recording: u64,
        words: Vec<u32>,
        brought_back: u32,
        id: u32,
    }

    impl Views for Fake {
        fn recording(&self) -> u64 {
            self.recording
        }
        fn holds_none(&self) -> bool {
            self.words.is_empty()
        }
        fn begin(&mut self, recording: u64) {
            self.recording = recording;
            self.words.clear();
        }
        fn brought_back(&mut self) {
            self.brought_back += 1;
        }
    }

    /// Switches `current` to `recording` with `n` kept, and has it hold
    /// `word` (made, or found).
    fn visit(current: &mut Fake, kept: &mut Vec<Fake>, recording: u64, n: usize, word: u32) -> (Switched, bool) {
        static IDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(100);
        let switched = if current.recording == recording {
            None
        } else {
            let fresh = || Some(Fake { id: IDS.fetch_add(1, Relaxed), ..Fake::default() });
            Some(switch_in(current, kept, recording, n, fresh))
        };
        let found = current.words.contains(&word);
        if !found {
            current.words.push(word);
        }
        assert!(kept.len() <= n, "at most {n} kept");
        assert!(kept.iter().all(|k| k.recording != recording), "the current recording is not among the kept");
        (switched.unwrap_or(Switched::Cleared), found)
    }

    #[test]
    fn the_switch_reads_a_count_and_is_off_by_default() {
        assert_eq!(keep_asked(None), 0);
        assert_eq!(keep_asked(Some("")), 0);
        assert_eq!(keep_asked(Some("x")), 0);
        assert_eq!(keep_asked(Some("-1")), 0);
        assert_eq!(keep_asked(Some("0")), 0);
        assert_eq!(keep_asked(Some(" 4 ")), 4);
        assert_eq!(keep_asked(Some("1000")), MOST);
    }

    /// n = 0: every switch lets go of what was made, as before.
    #[test]
    fn with_none_kept_each_switch_lets_go_as_before() {
        let (mut current, mut kept) = (Fake::default(), Vec::new());
        assert_eq!(visit(&mut current, &mut kept, 1, 0, 7), (Switched::Cleared, false));
        assert_eq!(visit(&mut current, &mut kept, 1, 0, 7), (Switched::Cleared, true));
        assert_eq!(visit(&mut current, &mut kept, 2, 0, 7), (Switched::Cleared, false));
        assert_eq!(visit(&mut current, &mut kept, 1, 0, 7), (Switched::Cleared, false), "made again");
        assert!(kept.is_empty());
        assert_eq!(current.id, 0, "one set, used again in place");
    }

    /// A recording comes back to the views it made; another recording
    /// never finds them, even with the same record words.
    #[test]
    fn views_are_brought_back_only_to_their_recording() {
        let (mut current, mut kept) = (Fake::default(), Vec::new());
        visit(&mut current, &mut kept, 1, 2, 7);
        visit(&mut current, &mut kept, 1, 2, 8);
        assert_eq!(visit(&mut current, &mut kept, 2, 2, 7), (Switched::Began, false), "not recording 1's");
        assert_eq!(visit(&mut current, &mut kept, 3, 2, 8), (Switched::Began, false), "not 1's nor 2's");
        assert_eq!(visit(&mut current, &mut kept, 1, 2, 8), (Switched::BroughtBack, true));
        assert_eq!(current.words, [7, 8]);
        assert_eq!(current.brought_back, 1);
        assert_eq!(visit(&mut current, &mut kept, 2, 2, 7), (Switched::BroughtBack, true));
        assert_eq!(current.words, [7]);
        // A recording new to the thread: begins with nothing.
        assert_eq!(visit(&mut current, &mut kept, 4, 2, 7), (Switched::Began, false));
        assert_eq!(current.words, [7]);
    }

    /// The least recently left recording is let go of first, and its set
    /// holds the next one's.
    #[test]
    fn the_least_recently_left_is_let_go_of_first() {
        let (mut current, mut kept) = (Fake::default(), Vec::new());
        visit(&mut current, &mut kept, 1, 2, 1);
        visit(&mut current, &mut kept, 2, 2, 2);
        visit(&mut current, &mut kept, 3, 2, 3);
        assert_eq!(kept.iter().map(|k| k.recording).collect::<Vec<_>>(), [1, 2]);
        let first = kept[0].id;
        // Back to 1: 2 is now the least recently left.
        assert_eq!(visit(&mut current, &mut kept, 1, 2, 1), (Switched::BroughtBack, true));
        assert_eq!(kept.iter().map(|k| k.recording).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(current.id, first);
        visit(&mut current, &mut kept, 4, 2, 4);
        assert_eq!(kept.iter().map(|k| k.recording).collect::<Vec<_>>(), [3, 1], "2 let go of");
        assert_eq!(visit(&mut current, &mut kept, 2, 2, 2), (Switched::Began, false), "made again");
        assert_eq!(visit(&mut current, &mut kept, 1, 2, 1), (Switched::BroughtBack, true));
        // Sets were made for the first n + 1 recordings only.
        let mut ids: Vec<u32> = kept.iter().map(|k| k.id).chain([current.id]).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 3);
        // n lowered: the oldest go at the next new recording.
        visit(&mut current, &mut kept, 5, 1, 5);
        assert_eq!(kept.iter().map(|k| k.recording).collect::<Vec<_>>(), [1]);
    }

    /// Nothing is kept of a recording that made nothing, nor before the
    /// first; with no set to be had, as before.
    #[test]
    fn empty_sets_are_not_kept_and_no_heap_is_as_before() {
        let (mut current, mut kept) = (Fake::default(), Vec::new());
        // From none.
        assert_eq!(switch_in(&mut current, &mut kept, 1, 2, || None::<Fake>), Switched::Cleared);
        assert!(kept.is_empty());
        // From one that made nothing.
        assert_eq!(switch_in(&mut current, &mut kept, 2, 2, || None::<Fake>), Switched::Cleared);
        assert!(kept.is_empty());
        current.words.push(9);
        // No set to be had: let go of in place.
        assert_eq!(switch_in(&mut current, &mut kept, 3, 2, || None::<Fake>), Switched::Cleared);
        assert!(kept.is_empty() && current.words.is_empty() && current.recording == 3);
        // An empty set brought back from goes first.
        current.words.push(9);
        let fresh = || Some(Fake::default());
        assert_eq!(switch_in(&mut current, &mut kept, 4, 2, fresh), Switched::Began);
        assert_eq!(switch_in(&mut current, &mut kept, 3, 2, fresh), Switched::BroughtBack);
        assert!(current.words.contains(&9));
        assert_eq!(kept[0].recording, 4);
        assert!(kept[0].words.is_empty());
    }

    /// How many other recordings a thread was at since it last was at one.
    #[test]
    fn a_thread_notes_how_long_ago_it_was_at_a_recording() {
        // (A thread of its own: the notes are this thread's.)
        std::thread::spawn(|| {
            assert_eq!(note_recent(1), None);
            assert_eq!(note_recent(2), None);
            assert_eq!(note_recent(3), None);
            assert_eq!(note_recent(1), Some(2));
            assert_eq!(note_recent(3), Some(1));
            assert_eq!(note_recent(2), Some(2));
            for r in 10..10 + RECENT_COUNT as u64 {
                note_recent(r);
            }
            assert_eq!(note_recent(10), Some(RECENT_COUNT - 1));
            assert_eq!(note_recent(2), None, "too long ago");
            assert_eq!(back_after(1), BACK_AFTER[0]);
            assert_eq!(back_after(4), BACK_AFTER[2]);
            assert_eq!(back_after(31), BACK_AFTER[4]);
        })
        .join()
        .unwrap();
    }

    /// The views brought back that are used again, each once.
    #[test]
    fn views_used_again_after_being_brought_back_are_counted_once() {
        let mut stint = Stint::default();
        stint.reused(0);
        assert_eq!(stint.reused_count(), 0, "never brought back");
        stint.brought_back(3);
        stint.reused(2);
        stint.reused(2);
        stint.reused(4);
        stint.reused(6);
        stint.reused(200);
        assert_eq!(stint.reused_count(), 2, "slots 2 and 4 once; 6 on were made since");
        stint.brought_back(70);
        stint.reused(138);
        assert_eq!(stint.reused_count(), 1);
    }

    /// Two views a test can make without the title: placed 2D and 2D-array
    /// shader views of no memory yet (the grey stand-in).
    fn stand_in_words() -> Option<([u32; 3], [u32; 3])> {
        let resource = [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0];
        let words = |dimension: u32| {
            let mut desc = [0u32; 16];
            desc[1] = dimension;
            let [i, generation] = super::super::super::words_for(View::Placed(false, resource, desc));
            [super::super::VIEW_TAG, i, generation]
        };
        (std::env::var_os("VICTORY_UNPLACED_NEUTRAL").is_none_or(|v| v != "0")).then(|| (words(4), words(5)))
    }

    /// What this thread holds now: its recording, its views' slots by
    /// words, its heap's start, how many sets it keeps.
    fn held(words: &[[u32; 3]]) -> (u64, Vec<Option<u32>>, usize, usize) {
        let kept = KEPT.with(|k| k.borrow().len());
        LIST_VIEWS.with(|v| {
            let v = v.borrow();
            let v = v.as_ref().unwrap();
            (v.recording, words.iter().map(|w| v.made.get(w).map(|m| m.at)).collect(), v.start, kept)
        })
    }

    fn descriptor(at: windows::Win32::Graphics::Direct3D12::D3D12_CPU_DESCRIPTOR_HANDLE) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        assert!(crate::host::read_into(at.ptr as *const u8, &mut bytes));
        bytes
    }

    /// Through `make_listed` on the device: with none kept (the default),
    /// a recording a thread comes back to makes its views again in the one
    /// set, as before; with some kept, it finds those it made, in its own
    /// heap, as they were, copies them, and forgets the title slots they
    /// were noted in; a new recording finds none of them; one let go of
    /// makes them again.
    #[test]
    // (DILIH) Its two views are the fork's grey stand-ins for views of no
    // memory (`VICTORY_UNPLACED_NEUTRAL`), which DILIH does not make: here
    // `make_listed` declines them, so the fixture cannot be built.
    #[ignore = "needs the fork's VICTORY_UNPLACED_NEUTRAL stand-in views"]
    fn make_listed_brings_back_a_recordings_own_views_only() {
        let run = |n: Option<usize>| {
            std::thread::spawn(move || {
                TEST_KEEP.set(n);
                let Some(heap) = HostHeap::new(false, 8) else {
                    return; // no host GPU
                };
                let Some((a, b)) = stand_in_words() else { return };
                assert!(list_views());
                let index = heap.dynamic(4).expect("dynamic slots");
                // (Numbers of this thread's own: its views are its own.)
                let (one, two, three) = (11, 12, 13);
                assert!(heap.make_listed(one, a, index).is_some(), "the stand-in is made");
                assert!(heap.make_listed(one, b, index + 1).is_some());
                let (_, at, start_one, _) = held(&[a, b]);
                assert_eq!(at, [Some(0), Some(2)]);
                let made_b = LIST_VIEWS.with(|v| descriptor(v.borrow().as_ref().unwrap().slot(2)));
                let mut listed = heap.make_listed(one, b, index + 1).unwrap();
                listed.tabled = Some((5, true));
                listed.ready = (77, 0, false);
                note_listed(one, b, listed);
                // Another recording, with the same record.
                assert!(heap.make_listed(two, b, index + 2).is_some());
                let (_, at, start_two, kept) = held(&[a, b]);
                assert_eq!(at, [None, Some(0)], "recording two made its own");
                assert!(listed_view(one, b).is_none(), "one's views are not the current ones");
                // Back to recording one.
                let found = heap.make_listed(one, b, index + 3).unwrap();
                let (recording, at, start, kept_after) = held(&[a, b]);
                assert_eq!(recording, one);
                match n.unwrap_or(0) {
                    0 => {
                        assert_eq!(start_two, start_one, "one set");
                        assert_eq!((kept, kept_after), (0, 0));
                        assert_eq!(at, [None, Some(0)], "made again");
                        assert_eq!(found.tabled, None);
                        assert_eq!(found.ready, (0, 0, false));
                    }
                    _ => {
                        assert_ne!(start_two, start_one, "a heap of its own");
                        assert_eq!(start, start_one, "its own heap again");
                        assert_eq!((kept, kept_after), (1, 1));
                        assert_eq!(at, [Some(0), Some(2)], "as it made them");
                        assert_eq!(found.tabled, None, "the title slot is forgotten");
                        assert_eq!(found.ready, (77, 0, false), "the list's epoch is kept");
                        let (slot, copied) = LIST_VIEWS.with(|v| {
                            let v = v.borrow();
                            let v = v.as_ref().unwrap();
                            (descriptor(v.slot(2)), v.stint.reused_count())
                        });
                        assert_eq!(slot, made_b, "the descriptor as recording one made it");
                        assert_eq!(descriptor(heap.cpu(index + 3)), made_b, "copied from it");
                        assert_eq!(copied, 1);
                        assert!(listed_view(one, b).is_some() && listed_view(two, b).is_none());
                    }
                }
                // A third recording: none of one's views, whatever is kept.
                assert!(heap.make_listed(three, a, index).is_some());
                assert_eq!(held(&[a, b]).1, [Some(0), None]);
                if n == Some(1) {
                    // One kept: two was let go of when three began, and
                    // its set holds three; one is kept, two made anew.
                    assert!(heap.make_listed(two, b, index).is_some());
                    assert_eq!(held(&[a, b]).1, [None, Some(0)], "two made again");
                    assert!(heap.make_listed(one, a, index).is_some());
                    assert_eq!(held(&[a, b]).1, [Some(0), None], "one was let go of in turn: made anew");
                }
                // SAFETY: a plain device query.
                assert!(unsafe { crate::host::host().unwrap().device.GetDeviceRemovedReason() }.is_ok());
            })
            .join()
            .unwrap()
        };
        run(None);
        run(Some(0));
        run(Some(1));
        run(Some(2));
    }
}
