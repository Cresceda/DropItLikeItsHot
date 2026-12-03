//! What a one-shot bake found of the textures it picks by index, and two
//! changes to how the pass ahead of it judges a texture's memory.
//!
//! Runs AO15a and AO15b (same build): the main character's arms went black,
//! the arm hair still drawn over them, and stayed so for the rest of the run.
//! Both times right after the title's idle camera (the letterboxed shots it
//! shows when the pad is left alone: AO15a 145-225 s, black from 227 s; AO15b
//! 370-392 s, black at 404 s). In AO15a a decoration bake ran at 225.4 s, the
//! moment the idle camera gave back the normal one ("flushed deferred texture
//! stand-ins before decoration bake", frame 7054). The idle camera shows the
//! character from afar and the title streams his larger texture levels out;
//! the close-up after it bakes his skin again while they stream back. What a
//! bake samples stays in the baked texture for good.
//!
//! The pass ahead of a bake (`crate::draw`, `State::early_textures`) judged a
//! texture's memory by the runtime's record of the views it mapped alone
//! (`crate::texture::mapped_bytes`; asking the host about partial answers,
//! `DILIH_MAPPED_CHECK=1`, is off for the frame's passes: it costs). That
//! record has missed memory that was there (run-100: 52,004 uploads "not all
//! mapped" against 72 when the host was asked). A source found in part was
//! uploaded in part, and one found away let go of what its slot showed: the
//! bake read nothing there.
//!
//! - `DILIH_BAKE_MAPPED_CHECK` (on; `=0` as before): during a bake's pass a
//!   partial answer of the views is checked with the host ([`ask_host`]).
//! - `DILIH_BAKE_KEEP_AWAY` (on; `=0` as before): during a bake's pass a slot
//!   whose texture's memory is away keeps what it showed (its texture's last
//!   upload) rather than being let go to null ([`let_go`]); the next pass of
//!   the frame lets it go as before if it is still away.
//! - Always: one line per bake pass that met a source not all there or ran out
//!   of its budget ("a bake met textures picked by index not all there"), and
//!   the first [`FIRST_SAID`] passes whatever they met, with the bake's
//!   programs and target, so a run shows whether the black skin's bake had its
//!   sources ([`Census`]).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `DILIH_BAKE_MAPPED_CHECK` (on unless `0`).
pub(crate) fn mapped_check_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_BAKE_MAPPED_CHECK"))
}

/// `DILIH_BAKE_KEEP_AWAY` (on unless `0`).
pub(crate) fn keep_away_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_BAKE_KEEP_AWAY"))
}

/// Whether a partial answer of the runtime's views (`there` of `len` bytes)
/// is checked with the host: always with `DILIH_MAPPED_CHECK=1` (`always`),
/// and during a bake's pass (`baking`) with `DILIH_BAKE_MAPPED_CHECK` on
/// (`bake_check`). A whole answer is never asked again.
pub(crate) fn ask_host(there: u64, len: u64, always: bool, baking: bool, bake_check: bool) -> bool {
    there < len && (always || (baking && bake_check))
}

/// Whether a slot whose texture's memory is away is let go (made null after
/// the usual wait) by this pass: not during a bake's pass (`baking`) with
/// `DILIH_BAKE_KEEP_AWAY` on (`keep`).
pub(crate) fn let_go(baking: bool, keep: bool) -> bool {
    !(baking && keep)
}

/// Bake passes said whatever they met.
pub(crate) const FIRST_SAID: u64 = 8;

/// Lines said for passes that met something, before only every
/// [`LATER_EVERY`]th is.
pub(crate) const MOST_SAID: u64 = 256;

/// Past [`MOST_SAID`]: one line of this many passes that met something.
pub(crate) const LATER_EVERY: u64 = 64;

/// What one bake's pass met of the slots due to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Census {
    /// Slots taken out of the queue for the pass: every slot of the heap due
    /// now or in the next frames, not only the bake's sources (which a bake
    /// picks by index from constants: not known here).
    pub due: u64,
    /// Textures uploaded for the bake (forced, its list run before the draw).
    pub uploaded: u64,
    /// Textures whose host copy held their memory's bytes already.
    pub same: u64,
    /// Slots looked at again whose memory had not changed since their upload.
    pub unchanged: u64,
    /// Textures the host renders to or writes (targets, the bake's own
    /// outputs): nothing to upload.
    pub own: u64,
    /// Textures draws read through tables: uploaded by those draws.
    pub tabled: u64,
    /// Uploads handed to the copy queue ahead of the lists.
    pub ahead: u64,
    /// Slots whose view could not be made for the bake (left as they were).
    pub no_view: u64,
    /// Textures without a host copy (refused, or no memory for one).
    pub no_copy: u64,
    /// Slots refused for want of room on the card.
    pub refused: u64,
    /// Sources whose memory was away (nothing mapped).
    pub away: u64,
    /// Of them, slots that kept what they showed ([`let_go`]).
    pub kept: u64,
    /// Sources uploaded with part of their memory mapped.
    pub partly: u64,
    /// Sources mapped in part, no more than at their last look: left for later.
    pub later: u64,
    /// Partial answers of the views the host found more of ([`ask_host`]).
    pub host_more: u64,
    /// The pass stopped short (its time or bytes, or memory refused).
    pub cut: bool,
    /// How long the pass took, microseconds.
    pub us: u64,
}

impl Census {
    /// Whether the bake may have sampled a source that was not all there.
    pub(crate) fn missing(&self) -> bool {
        self.away > 0
            || self.partly > 0
            || self.later > 0
            || self.no_view > 0
            || self.no_copy > 0
            || self.refused > 0
            || self.cut
    }

    /// Due slots none of the counts took (the rest of a pass cut short).
    pub(crate) fn unaccounted(&self) -> u64 {
        let taken = self.uploaded
            + self.same
            + self.unchanged
            + self.own
            + self.tabled
            + self.ahead
            + self.no_view
            + self.no_copy
            + self.refused
            + self.away
            + self.later;
        self.due.saturating_sub(taken)
    }
}

/// Whether the `n`th bake pass (from 1) is said, with `said` lines said so far
/// for passes that met something.
pub(crate) fn worth_saying(n: u64, census: &Census, said: u64) -> bool {
    n <= FIRST_SAID || (census.missing() && (said < MOST_SAID || said.is_multiple_of(LATER_EVERY)))
}

/// The line's fields after its programs and target.
pub(crate) fn describe(c: &Census) -> String {
    format!(
        "due {} (the heap's, not only the bake's sources); uploaded (forced) {} of them in part {}, already up to date {}, looked at again unchanged {}, the host's own {}, read through tables {}, to the copy queue {}; NOT THERE: memory away {} ({} kept what they showed), in part and left for later {}, no view {}, no host copy {}, refused for room {}, cut short {} ({} not looked at); found whole by the host {}; {:.1} ms",
        c.due,
        c.uploaded,
        c.partly,
        c.same,
        c.unchanged,
        c.own,
        c.tabled,
        c.ahead,
        c.away,
        c.kept,
        c.later,
        c.no_view,
        c.no_copy,
        c.refused,
        c.cut,
        c.unaccounted(),
        c.host_more,
        c.us as f64 / 1000.0
    )
}

thread_local! {
    /// The census of the bake pass this thread is running, and of the last
    /// it ran once that is over.
    static NOW: std::cell::Cell<Option<Census>> = const { std::cell::Cell::new(None) };
}

/// A bake's pass begins on this thread.
pub(crate) fn begin() {
    NOW.set(Some(Census::default()));
}

/// Counts into the census of the bake pass this thread runs, if any.
pub(crate) fn note(f: impl FnOnce(&mut Census)) {
    if let Some(mut c) = NOW.get() {
        f(&mut c);
        NOW.set(Some(c));
    }
}

/// Since the start: bake passes, of them ones that met something, lines said
/// for those, slots kept by [`let_go`], partial answers the host found more of.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// A slot kept what it showed during a bake ([`let_go`]).
pub(crate) fn kept() {
    COUNTS[3].fetch_add(1, Relaxed);
    note(|c| c.kept += 1);
}

/// The host found more of a partial answer during a bake ([`ask_host`]).
pub(crate) fn host_found_more() {
    COUNTS[4].fetch_add(1, Relaxed);
    note(|c| c.host_more += 1);
}

/// The bake pass on this thread is over: its line, when [`worth_saying`].
/// `programs` the bake's shader hashes, `target` its first target's size.
pub(crate) fn end(frame: u64, programs: &str, target: Option<(u64, u32)>, page_write: bool) {
    let Some(c) = NOW.take() else {
        return;
    };
    let n = COUNTS[0].fetch_add(1, Relaxed) + 1;
    let said = if c.missing() {
        COUNTS[1].fetch_add(1, Relaxed);
        COUNTS[2].load(Relaxed)
    } else {
        0
    };
    if !worth_saying(n, &c, said) {
        return;
    }
    if c.missing() {
        COUNTS[2].fetch_add(1, Relaxed);
    }
    let target = target.map_or_else(|| "none".to_owned(), |(w, h)| format!("{w}x{h}"));
    tracing::info!(
        frame,
        bake = n,
        kind = if page_write { "terrain page write" } else { "decoration" },
        programs,
        target = %target,
        met_missing_so_far = COUNTS[1].load(Relaxed),
        kept_so_far = COUNTS[3].load(Relaxed),
        host_more_so_far = COUNTS[4].load(Relaxed),
        mapped_check = mapped_check_on(),
        keep_away = keep_away_on(),
        "a bake met textures picked by index not all there, or its pass ran (DILIH_BAKE_MAPPED_CHECK, DILIH_BAKE_KEEP_AWAY): {}",
        describe(&c)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_answer_is_asked_of_the_host_during_a_bake_alone() {
        assert!(ask_host(10, 20, false, true, true));
        assert!(!ask_host(10, 20, false, false, true));
        assert!(!ask_host(10, 20, false, true, false));
        assert!(ask_host(10, 20, true, false, false));
        // A whole answer never.
        assert!(!ask_host(20, 20, true, true, true));
        assert!(!ask_host(30, 20, true, true, true));
    }

    #[test]
    fn a_slot_away_keeps_what_it_showed_only_during_a_bake_with_the_switch() {
        assert!(!let_go(true, true));
        assert!(let_go(true, false));
        assert!(let_go(false, true));
        assert!(let_go(false, false));
    }

    #[test]
    fn missing_is_any_source_not_all_there_or_a_cut_pass() {
        let mut c = Census { due: 5, uploaded: 5, ..Census::default() };
        assert!(!c.missing());
        c.kept = 1;
        assert!(!c.missing(), "kept alone is counted with away");
        let cases: [fn(&mut Census); 7] = [
            |c| c.away = 1,
            |c| c.partly = 1,
            |c| c.later = 1,
            |c| c.no_view = 1,
            |c| c.no_copy = 1,
            |c| c.refused = 1,
            |c| c.cut = true,
        ];
        for f in cases {
            let mut d = c;
            f(&mut d);
            assert!(d.missing());
        }
    }

    #[test]
    fn the_first_passes_are_said_then_those_that_met_something_within_a_count() {
        let clean = Census { due: 3, uploaded: 3, ..Census::default() };
        let short = Census { due: 3, uploaded: 2, away: 1, ..Census::default() };
        assert!(worth_saying(1, &clean, 0));
        assert!(worth_saying(FIRST_SAID, &clean, 0));
        assert!(!worth_saying(FIRST_SAID + 1, &clean, 0));
        assert!(worth_saying(FIRST_SAID + 1, &short, 0));
        assert!(worth_saying(1000, &short, MOST_SAID - 1));
        assert!(!worth_saying(1000, &short, MOST_SAID + 1));
        assert!(worth_saying(1000, &short, MOST_SAID + LATER_EVERY - MOST_SAID % LATER_EVERY));
    }

    #[test]
    fn the_census_reads_in_the_line() {
        let c = Census {
            due: 20,
            uploaded: 6,
            same: 2,
            unchanged: 3,
            own: 1,
            tabled: 1,
            ahead: 0,
            no_view: 1,
            no_copy: 0,
            refused: 0,
            away: 2,
            kept: 2,
            partly: 1,
            later: 1,
            host_more: 3,
            cut: true,
            us: 2500,
        };
        assert_eq!(c.unaccounted(), 3);
        assert_eq!(
            describe(&c),
            "due 20 (the heap's, not only the bake's sources); uploaded (forced) 6 of them in part 1, already up to date 2, looked at again unchanged 3, the host's own 1, read through tables 1, to the copy queue 0; NOT THERE: memory away 2 (2 kept what they showed), in part and left for later 1, no view 1, no host copy 0, refused for room 0, cut short true (3 not looked at); found whole by the host 3; 2.5 ms"
        );
    }

    #[test]
    fn a_full_count_leaves_nothing_unaccounted() {
        let c = Census { due: 4, uploaded: 1, same: 1, unchanged: 1, own: 1, ..Census::default() };
        assert_eq!(c.unaccounted(), 0);
        assert!(!c.missing());
    }

    #[test]
    fn notes_count_only_inside_a_bake_pass() {
        note(|c| c.due += 1);
        assert_eq!(NOW.get(), None);
        begin();
        note(|c| c.due += 2);
        kept();
        host_found_more();
        let c = NOW.get().unwrap();
        assert_eq!((c.due, c.kept, c.host_more), (2, 1, 1));
        end(0, "test", None, false);
        assert_eq!(NOW.get(), None);
    }
}
