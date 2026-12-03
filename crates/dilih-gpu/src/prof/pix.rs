//! `DILIH_PIX_MARKERS=1` (any build, off by default): named passes in a PIX
//! GPU capture. In each host list that records the title's commands, a run
//! of one pipeline family's draws and dispatches (the program names without
//! their group and hash: `CS_ScreenProbes_TraceRays…`, ~1,000
//! `material:CS_RaytracingResolve_xxxxxxxx` are one family), or of one kind
//! of title copy, clear, resolve or wait, stands between
//! `ID3D12GraphicsCommandList::BeginEvent` and `EndEvent` (the plain UTF-16
//! form PIX reads, no WinPixEventRuntime needed). The runs are cut where
//! `DILIH_PSO_PROF` cuts its own (`HostList::prof_mark`); a
//! list's last run ends at its close.
//!
//! What it costs: off, a flag read per pipeline run; on, the label of each
//! new pipeline in a run and a marker pair per family run (markers are free
//! to the card without a tool attached).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;

/// `BeginEvent`'s metadata for a NUL-terminated UTF-16 string.
const UNICODE: u32 = 0;
/// Longest event name, in characters.
const LONGEST: usize = 200;

/// `DILIH_PIX_MARKERS=1`.
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_PIX_MARKERS").is_some_and(|v| v == "1");
        if on {
            tracing::info!("PIX markers on (DILIH_PIX_MARKERS=1): an event around each pipeline family's run in our lists");
        }
        on
    })
}

/// A host list's open run: what started it (a pipeline, or a title
/// command's name) and its family's hash (0: no event open). Recorded by one
/// thread at a time.
#[derive(Default)]
pub(crate) struct Slot {
    key: AtomicUsize,
    family: AtomicU64,
}

/// The event's name for a program label: its family as the pipeline profile
/// has it (no group, name hash or shader hashes), at most [`LONGEST`]
/// characters.
fn family(label: &str) -> String {
    let mut out = crate::host::psoprof::family(label);
    if let Some((cut, _)) = out.char_indices().nth(LONGEST) {
        out.truncate(cut);
    }
    out
}

/// FNV-1a of `text`, never 0.
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)) | 1
}

/// What a run does now: where it moves to a new family, the open event (if
/// any) ends and one named for the family begins. `key` 0 is never a run.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Nothing,
    Begin { end_first: bool },
}

/// The state change for a run of `key` whose family hashes to `id` (looked
/// up only when `key` changed).
pub(crate) fn step(slot: &Slot, key: usize, id: impl FnOnce() -> u64) -> Step {
    if slot.key.swap(key, Relaxed) == key {
        return Step::Nothing;
    }
    let id = id();
    let was = slot.family.swap(id, Relaxed);
    if was == id {
        return Step::Nothing;
    }
    Step::Begin { end_first: was != 0 }
}

/// A run of `key` (a title pipeline, or a title command's name) is about to
/// be recorded into `list`; `label` is its program label.
#[inline]
pub(crate) fn mark(slot: &Slot, list: &ID3D12GraphicsCommandList, key: usize, label: impl FnOnce() -> std::sync::Arc<str>) {
    if !on() {
        return;
    }
    let mut name = String::new();
    let step = step(slot, key, || {
        name = family(&label());
        hash(&name)
    });
    if let Step::Begin { end_first } = step {
        let text: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: an open list; the text is copied when recorded.
        unsafe {
            if end_first {
                list.EndEvent();
            }
            list.BeginEvent(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32);
        }
    }
}

/// `list` is about to close: its open event ends.
#[inline]
pub(crate) fn close(slot: &Slot, list: &ID3D12GraphicsCommandList) {
    if !on() {
        return;
    }
    slot.key.store(0, Relaxed);
    if slot.family.swap(0, Relaxed) != 0 {
        // SAFETY: an open list with an event begun in it.
        unsafe { list.EndEvent() };
    }
}

/// The list was reset: nothing is open in it.
#[inline]
pub(crate) fn reset(slot: &Slot) {
    slot.key.store(0, Relaxed);
    slot.family.store(0, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_as_the_pipelines_have_them_give_one_name_a_family() {
        let one = family("billboard_nobump:CS_RaytracingResolve_a56bfb9c [compute 0123456789abcdef]");
        let other = family("cloth_default:CS_RaytracingResolve_0123abcd [compute fedcba9876543210]");
        assert_eq!(one, "CS_RaytracingResolve");
        assert_eq!(one, other);
        assert_eq!(family("title copy_buffer_region"), "title copy_buffer_region");
        assert_eq!(family(&"x".repeat(500)).len(), LONGEST);
    }

    #[test]
    fn an_event_begins_where_the_family_changes() {
        let slot = Slot::default();
        let (a, b) = (hash("CS_A"), hash("CS_B"));
        assert_eq!(step(&slot, 0x10, || a), Step::Begin { end_first: false });
        // The same pipeline again: not even looked up.
        assert_eq!(step(&slot, 0x10, || panic!("looked up")), Step::Nothing);
        // Another pipeline of the same family: the event goes on.
        assert_eq!(step(&slot, 0x20, || a), Step::Nothing);
        // Another family: the event ends and another begins.
        assert_eq!(step(&slot, 0x30, || b), Step::Begin { end_first: true });
        // After a reset nothing is open.
        reset(&slot);
        assert_eq!(step(&slot, 0x30, || b), Step::Begin { end_first: false });
        assert_ne!(hash(""), 0);
    }
}
