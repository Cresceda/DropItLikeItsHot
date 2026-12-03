//! The texture slots are walked, a few a frame, and one that shows something
//! other than the title's view of a texture that is there, with nothing on
//! its way, is made due again (`DILIH_SLOT_AUDIT`, on; `=0` off).
//!
//! A slot shaders pick by index is brought up to date by the texture pass
//! (`crate::draw`, `State::heap_textures`) when it is due, and is due when
//! the title writes it or its memory changes. Between a write and the slot
//! showing its texture lie the queue, the upload, a stand-in (the neutral
//! texture, or the view the slot showed before) and the moment the upload
//! has run. Every way out of that which leaves the stand-in in place and the
//! slot out of the queue is a texture missing, flat (a normal map's stand-in
//! is gray) or at a smaller level for good: nothing asks about a slot picked
//! by index again. The ways known are closed where they were found
//! (`crate::requeue`, `crate::filled`); this is the net under them, and it
//! counts what it catches, so a run says whether there are more.
//!
//! [`suspect`]: the slot holds a view of a texture the title placed in
//! memory, its host slot was made from another record or from none, the
//! queue does not hold it and no draw read it through a table lately. A slot
//! is like that for a few frames whenever its upload is on its way, so it is
//! made due only when a second look, [`PATIENCE`] frames and
//! [`PATIENCE_MS`] later, finds it so with the same record ([`Walk::look`])
//! and some of the texture's memory is mapped. The pass then looks at it as
//! at any due slot; what it cannot make stays as it is, and is found again a
//! round later.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `DILIH_SLOT_AUDIT` (on unless `0`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_SLOT_AUDIT"))
}

/// Slots looked at in one call.
pub(crate) const A_CALL: usize = 1024;

/// How long a slot is found suspect before it is made due: frames, and
/// milliseconds (both: uploads on a queue of their own take time, not frames).
pub(crate) const PATIENCE: u64 = 30;
pub(crate) const PATIENCE_MS: u64 = 1000;

/// The most suspects remembered between looks; past it the oldest go (they
/// are found again).
const MOST: usize = 8192;

/// Whether a slot is not showing what the title's record says and nothing is
/// going to change that: `record` the title's record of it now (0: no view),
/// `shown` the record the host slot was made from (0: none, it shows nothing
/// or a stand-in), `queued` whether the texture queue holds it, `tabled`
/// whether a draw read it through a table lately (that draw makes it).
pub(crate) fn suspect(record: u64, shown: u64, queued: bool, tabled: bool) -> bool {
    record != 0 && shown != record && !queued && !tabled
}

/// Where the walk is, and the suspects of earlier looks.
#[derive(Default)]
pub(crate) struct Walk {
    /// Slots of textures that start at or past this address are next.
    pub(crate) next: u64,
    /// Suspects: the record the slot held, and when it was first found so
    /// (frame, milliseconds).
    seen: HashMap<u32, (u64, u64, u64)>,
}

impl Walk {
    /// The walk looks at `slot`, whose title record is `record`, at `frame`
    /// and `ms`; `suspect`: [`suspect`]. True once it has been a suspect with
    /// that record for [`PATIENCE`] frames and [`PATIENCE_MS`]: the caller
    /// makes it due if its memory is there, and it starts over here.
    pub(crate) fn look(&mut self, slot: u32, record: u64, suspect: bool, frame: u64, ms: u64) -> bool {
        if !suspect {
            self.seen.remove(&slot);
            return false;
        }
        match self.seen.get(&slot) {
            Some(&(was, since, since_ms)) if was == record => {
                let stuck = frame >= since + PATIENCE && ms >= since_ms + PATIENCE_MS;
                if stuck {
                    self.seen.remove(&slot);
                }
                stuck
            }
            _ => {
                if self.seen.len() >= MOST {
                    self.seen.clear();
                }
                self.seen.insert(slot, (record, frame, ms));
                false
            }
        }
    }

    /// Suspects remembered now.
    pub(crate) fn suspects(&self) -> usize {
        self.seen.len()
    }
}

/// Since the start: slots looked at; found suspect at a look; made due
/// again; of those, ones that showed nothing (the others showed another
/// view); left as they were because none of their memory was mapped.
pub(crate) static N: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// A slot was made due again: a line for the first and for every power of
/// two of them. `shown`: what it showed; `shape`: its texture.
pub(crate) fn made_due(slot: u32, shown: u64, shape: &str, first: u32, mapped: u64, len: u64, frame: u64) {
    N[3].fetch_add(u64::from(shown == 0), Relaxed);
    let n = N[2].fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(
            frame,
            slot,
            showed = if shown == 0 { "nothing, or a stand-in" } else { "an earlier view" },
            texture = shape,
            from_level = first,
            mapped,
            of = len,
            made_due_so_far = n,
            showed_nothing_so_far = N[3].load(Relaxed),
            looked_at_so_far = N[0].load(Relaxed),
            "a texture slot did not show the title's view of a texture that is there, the queue did not hold it and no draw read it lately: made due again (DILIH_SLOT_AUDIT)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_is_suspect_when_it_shows_another_record_and_nothing_is_on_its_way() {
        // Made from the title's record: fine.
        assert!(!suspect(7, 7, false, false));
        // No view in the title's slot: nothing to show.
        assert!(!suspect(0, 5, false, false));
        // Shows nothing, or an earlier view: suspect unless the queue holds
        // it or a draw read it through a table lately.
        assert!(suspect(7, 0, false, false));
        assert!(suspect(7, 5, false, false));
        assert!(!suspect(7, 0, true, false));
        assert!(!suspect(7, 5, false, true));
    }

    #[test]
    fn a_suspect_is_made_due_only_after_the_patience_in_frames_and_time() {
        let mut walk = Walk::default();
        assert!(!walk.look(3, 7, true, 100, 10_000));
        assert_eq!(walk.suspects(), 1);
        // Frames passed, not the time; the time, not the frames.
        assert!(!walk.look(3, 7, true, 100 + PATIENCE, 10_000 + PATIENCE_MS - 1));
        assert!(!walk.look(3, 7, true, 100 + PATIENCE - 1, 10_000 + PATIENCE_MS));
        // Both: made due, and it starts over.
        assert!(walk.look(3, 7, true, 100 + PATIENCE, 10_000 + PATIENCE_MS));
        assert_eq!(walk.suspects(), 0);
        assert!(!walk.look(3, 7, true, 200, 20_000));
    }

    #[test]
    fn a_slot_that_is_fine_again_or_written_again_starts_over() {
        let mut walk = Walk::default();
        assert!(!walk.look(3, 7, true, 100, 0));
        // Its upload ran: no suspect any more.
        assert!(!walk.look(3, 7, false, 110, 500));
        assert_eq!(walk.suspects(), 0);
        assert!(!walk.look(3, 7, true, 120, 1000));
        // Written with another view meanwhile: counted from that look.
        assert!(!walk.look(3, 8, true, 120 + PATIENCE, 1000 + PATIENCE_MS));
        assert!(!walk.look(3, 8, true, 120 + 2 * PATIENCE - 1, 1000 + 2 * PATIENCE_MS));
        assert!(walk.look(3, 8, true, 120 + 2 * PATIENCE, 1000 + 2 * PATIENCE_MS));
    }

    #[test]
    fn the_suspects_remembered_are_bounded() {
        let mut walk = Walk::default();
        for slot in 0..(MOST as u32 + 10) {
            walk.look(slot, 1, true, 0, 0);
        }
        assert!(walk.suspects() <= MOST);
        assert!(walk.suspects() >= 10);
    }
}
