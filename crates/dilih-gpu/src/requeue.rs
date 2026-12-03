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
//!
//! `DILIH_PART_RECHECK=1` (off): a third way out. A texture mapped in part is
//! uploaded with what is there, and looked at again every few seconds; while
//! no more of it is mapped than at that upload it is "left as it is",
//! whatever the title has written into the pages that were mapped since (it
//! maps pages before their bytes are written, and nothing tells of a write of
//! its own). With the switch such a look also asks whether the host copy was
//! filled from the bytes the memory holds now ([`part`]), and the texture is
//! uploaded again where it was not. (Runs AO26 and AO27 had 2 to 22 textures
//! in part at a time; the look reads each, a megabyte or so, once in about
//! four seconds.)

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

/// `DILIH_RECHECK_ON`: frames between the looks at a texture picked by index
/// after the last of its five looks found its memory as it was at its upload
/// (0, unset or anything else: none, the slot leaves the queue as before; `1`:
/// 600; a number from 60 on: that many).
///
/// The five looks come 4, 12, 40, 120 and 400 frames apart, 576 frames after
/// the upload in all, for a title that writes a texture's view first and
/// fills its memory later with nothing to tell of it. In runs AO26, AO27 and
/// AO30 they found a texture changed 93, 98 and 67 times (one seen through
/// several slots is found once for each); 88 of AO27's 98 at the last look,
/// 576 to 616 frames after the upload. One written later than that kept what
/// its memory held at its upload for the rest of the run. (With the switch a
/// look also reads all of a texture whose pages are shown at other addresses
/// too: `crate::texture::fingerprint`.)
fn parse_recheck_on(value: Option<&str>) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(1) => 600,
        Some(frames) if frames >= 60 => frames,
        _ => 0,
    }
}

pub(crate) fn recheck_on() -> u64 {
    static FRAMES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FRAMES.get_or_init(|| {
        let frames = parse_recheck_on(std::env::var("DILIH_RECHECK_ON").ok().as_deref());
        if frames != 0 {
            tracing::info!(
                frames,
                "a texture picked by index is looked at again every so many frames after its five looks (DILIH_RECHECK_ON)"
            );
        }
        frames
    })
}

/// After the `looks`-th look at a slot uploaded whole found its memory
/// unchanged: the frames until the next look and that look's number, or
/// `None` when the slot leaves the queue. `schedule` holds the looks'
/// distances, each from the one before; past it there is a look every `on`
/// frames if that is not 0, all with the number of the schedule's length.
pub(crate) fn next_look(schedule: &[u64], looks: u8, on: u64) -> Option<(u64, u8)> {
    let next = usize::from(looks) + 1;
    match schedule.get(next) {
        Some(&wait) => Some((wait, next as u8)),
        None => (on != 0).then_some((on, schedule.len().min(usize::from(u8::MAX)) as u8)),
    }
}

/// `DILIH_PART_RECHECK` (off unless `1`).
pub(crate) fn part_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_PART_RECHECK").is_some_and(|v| v == "1"))
}

/// What the pass does with a slot whose texture is mapped in part, with no
/// more of it mapped than at its last upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// Left as it is and looked at again later, as before.
    Later,
    /// Uploaded again: its host copy holds other bytes than the memory does.
    Again,
}

/// [`Part`] with `DILIH_PART_RECHECK` `on`: `differs` is asked only then
/// (`crate::texture::held_differs`: it reads the texture).
pub(crate) fn part(on: bool, differs: impl FnOnce() -> bool) -> Part {
    if on && differs() { Part::Again } else { Part::Later }
}

/// A texture in part was uploaded again for what was written into it
/// ([`Part::Again`]): counted, and a line for the first sixteen and every
/// power of two.
pub(crate) fn part_again(slot: u32, shape: &str, mapped: u64, len: u64, frame: u64) {
    let n = N[3].fetch_add(1, Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        tracing::info!(
            slot,
            shape,
            mapped,
            len,
            frame,
            so_far = n,
            "a texture mapped in part holds other bytes than at its last upload, with no more of it mapped: uploaded again (DILIH_PART_RECHECK)"
        );
    }
}

/// Since the start: slots looked at again for want of a host copy
/// ([`no_copy`]); slots read through a table lately made due by a change of
/// their memory ([`due_after_change`]); textures the pass took over from
/// their draws ([`takes_over`]); textures in part uploaded again for what
/// was written into them ([`part_again`]).
pub(crate) static N: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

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
    fn the_looks_end_with_their_schedule_unless_the_switch_keeps_them_on() {
        const SCHEDULE: [u64; 5] = [4, 12, 40, 120, 400];
        // The first look is due 4 frames after the upload (number 0); each next one by the schedule.
        assert_eq!(next_look(&SCHEDULE, 0, 0), Some((12, 1)));
        assert_eq!(next_look(&SCHEDULE, 3, 0), Some((400, 4)));
        // After the fifth the slot leaves the queue, as before.
        assert_eq!(next_look(&SCHEDULE, 4, 0), None);
        // With the switch: on and on, every look numbered as past the schedule.
        assert_eq!(next_look(&SCHEDULE, 3, 600), Some((400, 4)));
        assert_eq!(next_look(&SCHEDULE, 4, 600), Some((600, 5)));
        assert_eq!(next_look(&SCHEDULE, 5, 600), Some((600, 5)));
        assert_eq!(next_look(&SCHEDULE, 5, 0), None);
        // The switch: off unless 1 (600 frames) or a number of frames from 60 on.
        assert_eq!(parse_recheck_on(None), 0);
        assert_eq!(parse_recheck_on(Some("0")), 0);
        assert_eq!(parse_recheck_on(Some("yes")), 0);
        assert_eq!(parse_recheck_on(Some("30")), 0);
        assert_eq!(parse_recheck_on(Some("1")), 600);
        assert_eq!(parse_recheck_on(Some(" 240 ")), 240);
    }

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
    fn a_texture_in_part_is_uploaded_again_only_with_the_switch_and_other_bytes() {
        assert_eq!(part(true, || true), Part::Again);
        assert_eq!(part(true, || false), Part::Later);
        // Off: left as it is, and the texture is not read.
        assert_eq!(part(false, || unreachable!("not asked with the switch off")), Part::Later);
        let before = N[3].load(Relaxed);
        part_again(7, "512x512 format 83 levels 8, 3 layers", 393_216, 1_179_648, 100);
        assert_eq!(N[3].load(Relaxed) - before, 1);
    }

    #[test]
    fn counts_add_up() {
        let before = N[2].load(Relaxed);
        count(2, 0);
        count(2, 3);
        assert_eq!(N[2].load(Relaxed) - before, 3);
    }
}
