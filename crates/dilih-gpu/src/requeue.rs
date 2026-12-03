//! Slots the texture pass let go of with their texture not up to date stay
//! in its queue: `DILIH_NO_COPY_RETRY` (on; `=0` as before) and
//! `DILIH_TABLED_REMAP` (off; `=1` on).
//!
//! The pass over the textures picked by index (`crate::draw`,
//! `State::heap_textures`) takes a slot out of its queue once it has looked
//! at it, "until the slot is written again". Two of its ways out left the
//! texture as it was, for good, where nothing wrote the slot again (a title
//! writes a streamed texture's slot once and then only maps its memory):
//!
//! - **No host copy.** A slot whose texture got no host copy at that look
//!   because the card or the PC had no memory for one at that moment, and
//!   which is to be asked for again (`crate::resource::retrying`, with
//!   `DILIH_TEXTURE_RETRY`), went the way of a render target's, which has
//!   nothing to upload: done. A draw that reads a slot through a table asks
//!   again and makes the copy then; a shader that picks the slot by index
//!   asks nobody, and the slot stayed null: black. With
//!   `DILIH_NO_COPY_RETRY` such a slot is looked at again, with the queue's
//!   back-off ([`no_copy`]). One the host refused for good is done, as
//!   before. (By reading: no run's log has a refused host texture. AO19's
//!   bakes met up to 16 slots "without a host copy" a pass; the line of
//!   `crate::bakesrc` names them from now on.)
//! - **Read through a table lately.** Memory mapped, unmapped or written
//!   under a slot makes it due again, unless a draw read the slot through a
//!   table in the last 240 frames: such a draw checks the texture at every
//!   submission that samples it. When that draw is not drawn any more and
//!   shaders still pick the slot by index (or a bake does, once), nothing
//!   checked: the texture kept what it held when the table was last read.
//!   With `DILIH_TABLED_REMAP` such a slot is due a few frames on, as a
//!   write of it is ([`due_after_change`]); a table read in between takes it
//!   out again, as before. And the pass uploads a texture itself whose
//!   staging buffer no list has used for some frames ([`takes_over`]):
//!   before, it left it to the draws that had stopped. Off until measured:
//!   how many slots a frame it adds to the queue is not known.
//!
//! (`crate::filled`'s watch covers, whatever these switches say, the textures
//! known to lack a level.)

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `DILIH_NO_COPY_RETRY` (on unless `0`).
pub(crate) fn no_copy_retry() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_NO_COPY_RETRY"))
}

/// `DILIH_TABLED_REMAP` (off unless set and not `0`).
pub(crate) fn tabled_remap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_TABLED_REMAP"))
}

/// What the pass does with a slot whose texture has no host copy now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoCopy {
    /// Nothing to upload, ever (a buffer's view, or a texture the host
    /// writes): out of the queue, as before.
    Done,
    /// A texture the title fills: looked at again.
    Again,
}

/// [`NoCopy`] for a slot whose view is of a resource that `title_fills`
/// (`crate::resource::title_fills`: a texture, no target, depth or unordered
/// access) and whose host copy is to be asked for again (`retrying`:
/// `crate::resource::retrying`), with `DILIH_NO_COPY_RETRY` `on`.
pub(crate) fn no_copy(on: bool, title_fills: bool, retrying: bool) -> NoCopy {
    if on && title_fills && retrying { NoCopy::Again } else { NoCopy::Done }
}

/// The frame from which a slot under memory that changed in `frame` is due:
/// the next, or for one a draw read through a table lately (`tabled`) `grace`
/// frames on with `DILIH_TABLED_REMAP` `on` and not at all without.
pub(crate) fn due_after_change(on: bool, tabled: bool, frame: u64, grace: u64) -> Option<u64> {
    match (tabled, on) {
        (false, _) => Some(frame + 1),
        (true, true) => Some(frame + grace),
        (true, false) => None,
    }
}

/// Whether the pass uploads a texture itself that has a staging buffer
/// (`staged`: draws read it through a table and upload it): with
/// `DILIH_TABLED_REMAP` `on`, when no list has used that buffer lately
/// (`idle`).
pub(crate) fn takes_over(on: bool, staged: bool, idle: bool) -> bool {
    on && staged && idle
}

/// Since the start: slots looked at again for want of a host copy
/// ([`no_copy`]); slots read through a table lately made due by a change of
/// their memory ([`due_after_change`]); textures the pass took over from
/// their draws ([`takes_over`]).
pub(crate) static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Counts `n` of kind `i` ([`N`]).
pub(crate) fn count(i: usize, n: u64) {
    if n != 0 {
        N[i].fetch_add(n, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_without_a_host_copy_is_looked_at_again_if_the_title_fills_its_texture() {
        assert_eq!(no_copy(true, true, true), NoCopy::Again);
        // Refused for good: asking again makes none.
        assert_eq!(no_copy(true, true, false), NoCopy::Done);
        // A buffer's view or a texture the host writes: nothing to upload.
        assert_eq!(no_copy(true, false, true), NoCopy::Done);
        // The switch off: as before.
        assert_eq!(no_copy(false, true, true), NoCopy::Done);
        assert_eq!(no_copy(false, false, false), NoCopy::Done);
    }

    #[test]
    fn memory_changed_under_a_tabled_slot_makes_it_due_after_the_grace() {
        // Not a table's: the next frame, whatever the switch.
        assert_eq!(due_after_change(false, false, 100, 8), Some(101));
        assert_eq!(due_after_change(true, false, 100, 8), Some(101));
        // A table's lately: left to its draws without the switch, due after
        // the frames a write of it waits with it.
        assert_eq!(due_after_change(false, true, 100, 8), None);
        assert_eq!(due_after_change(true, true, 100, 8), Some(108));
    }

    #[test]
    fn the_pass_takes_over_only_a_staging_buffer_nothing_uses() {
        assert!(takes_over(true, true, true));
        assert!(!takes_over(true, true, false), "a list used it lately: its draws upload it");
        assert!(!takes_over(true, false, true), "none to take over");
        assert!(!takes_over(false, true, true), "the switch is off");
    }

    #[test]
    fn counts_add_up() {
        let before = N[2].load(Relaxed);
        count(2, 0);
        count(2, 3);
        assert_eq!(N[2].load(Relaxed) - before, 3);
    }
}
