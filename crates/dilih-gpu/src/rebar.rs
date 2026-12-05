//! Resizable BAR the way Darner uses it (`DILIH_REBAR`; off unless set):
//! card memory the CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`) for two kinds of
//! memory that the CPU only writes and the card reads every frame.
//!
//! Ported from Darner (tyr0nsur/Darner, GPL-3.0), rewritten:
//! - List scratch (root constant buffers, the constant buffers of rebuilt
//!   descriptor tables, rectangle vertices, the indirect clamp's job
//!   tables): the pooled chunks of the host's lists are made in card memory
//!   the CPU maps instead of upload memory in the PC's (Darner's
//!   `DARNER_SCRATCH_CARD`, its PR #198 by Andreww2009, after upstream PR
//!   #4332 by mstrmoos). The CPU writes them through the bus as it wrote
//!   upload memory; shaders read them from the card's own memory instead of
//!   across the bus, at every draw that binds them (`crate::host::cardscratch`).
//! - Title buffers in write-combined memory that shaders cannot write (made
//!   without unordered access): one copy, in card memory the CPU maps,
//!   instead of a buffer in the PC's memory or two sides (Darner's
//!   `DARNER_WC_BAR=3`, "smart"). Our `DILIH_WC_BAR=1` took every
//!   write-combined buffer: on 2026-12-02 it gave 15.0 fps against 13.4 once
//!   (submitting thread 33.6 -> 24.4 ms) and hung on a black screen at the
//!   world's load the next time; run AO96 (2026-12-03) did not hang, but the
//!   picture went washed white at 106-142 s and black from 160 s, copying
//!   back down from 5.5 to 0.9 ms. `DILIH_WC_BAR=1` is the smart rule now;
//!   the old "every one" rule is gone (2026-12-03). A write-combined buffer that shaders write
//!   may hold what the title reads back (exposure: `DILIH_WC_NO_BACK`'s first
//!   run took every one and the cutscenes went near black), so here it keeps
//!   its copy-back unless `DILIH_WC_NO_BACK` leaves its writes on the card
//!   anyway ([`wc_bar_takes`]).
//!
//! What Darner also does with card memory the CPU maps, and DILIH has had
//! already: the graphics heap's mirror (`DILIH_HEAP_TWIN`, on by default)
//! and windows outside buffers (`DILIH_WINDOWS_BAR_MB`; the launcher sets
//! 4096 on cards of 12 GB and more). Not part of this switch. Send buffers
//! there (`DILIH_SEND_BAR`) were removed on 2026-12-03: filling them took
//! the submitting thread 8-9 ms a frame instead of 3 (runs card-3 against
//! card-1), as stores through the bus cost more than stores into the PC's
//! memory.
//!
//! What it never does: read card memory the CPU maps. A read of such a
//! mapping crosses the bus a few bytes at a time, uncached. The paths are
//! argued where the memory is written (`Shadow::bar_copy` in
//! `crate::shadow`, `crate::host::cardscratch`).
//!
//! Without card memory the CPU can map (Resizable BAR off in the firmware, a
//! driver without GPU upload heaps, or Windows before 11 24H2) nothing
//! changes: it is said once at the start, and scratch and copies are made as
//! without the switch. A buffer that cannot be made there (the card past 80 %
//! of its budget, or the driver refusing) falls back the same way, counted.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::host::Host;

/// Where the submitting thread's copies come from and go to (`DILIH_COPY_KINDS`).
pub(crate) mod kinds;

/// What `DILIH_REBAR` turns on: unset or `0` nothing; `scratch` or `copies`
/// one of the two (to tell which one a broken picture comes from); any other
/// value both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Parts {
    pub(crate) scratch: bool,
    pub(crate) copies: bool,
}

fn parts_of(value: Option<&str>) -> Parts {
    match value.map(str::trim) {
        None | Some("" | "0") => Parts::default(),
        Some("scratch") => Parts { scratch: true, copies: false },
        Some("copies") => Parts { scratch: false, copies: true },
        Some(_) => Parts { scratch: true, copies: true },
    }
}

/// `DILIH_REBAR`, read once; not given, `DILIH_GPU_UPLOAD=1` asks for both parts.
pub(crate) fn asked() -> Parts {
    static PARTS: OnceLock<Parts> = OnceLock::new();
    *PARTS.get_or_init(|| {
        let given = std::env::var("DILIH_REBAR").ok();
        parts_of(given.as_deref().or(crate::gpuupload::on().then_some("1")))
    })
}

/// Whether the lists' scratch is made in card memory the CPU maps: asked,
/// and the host can map it ([`Host::mapped_card_memory`], which says so once).
pub(crate) fn scratch(host: &Host) -> bool {
    asked().scratch && host.mapped_card_memory()
}

/// Which write-combined title buffers get one copy in card memory the CPU
/// maps (`DILIH_WC_BAR`, else `DILIH_REBAR`).
///
/// Darner's `2`, every write-combined buffer (our old `DILIH_WC_BAR=1`, then
/// `=all`), was removed on 2026-12-03: run AO96 went washed white at 106-142 s
/// and black from 160 s, as what shaders wrote in buffers the title reads
/// back never came back. `all` now reads as off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WcBar {
    Off,
    /// `DILIH_WC_BAR=1`, `3` or `smart`, and `DILIH_REBAR` with
    /// `DILIH_WC_BAR` unset: those shaders cannot write, and those whose
    /// writes `DILIH_WC_NO_BACK` leaves on the card (Darner's `3`).
    Smart,
}

/// [`WcBar`] from `DILIH_WC_BAR`'s value; unset, `DILIH_REBAR`'s copies
/// decide. A value given wins, `0` included.
pub(crate) fn wc_bar_of(value: Option<&str>, rebar_copies: bool) -> WcBar {
    match value.map(str::trim) {
        Some("1" | "3" | "smart") => WcBar::Smart,
        Some(_) => WcBar::Off,
        None if rebar_copies => WcBar::Smart,
        None => WcBar::Off,
    }
}

/// [`wc_bar_of`] for this run, read once.
pub(crate) fn wc_bar() -> WcBar {
    static MODE: OnceLock<WcBar> = OnceLock::new();
    *MODE.get_or_init(|| wc_bar_of(std::env::var("DILIH_WC_BAR").ok().as_deref(), asked().copies))
}

/// Whether a write-combined title buffer of `len` bytes, made with unordered
/// access or not (`uav`), gets its one copy in card memory the CPU maps
/// under `mode`. `left_from`: the least length whose shader writes stay on
/// the card anyway (`DILIH_WC_NO_BACK`'s cutoff; `None` with it off).
///
/// Shaders write the copy of a buffer made with unordered access, and the
/// title may read what they wrote: copied back, that is a read of the
/// mapping (through the bus) or wrong. So such a buffer is never taken unless
/// its writes stay on the card anyway.
pub(crate) fn wc_bar_takes(mode: WcBar, uav: bool, len: u64, left_from: Option<u64>) -> bool {
    match mode {
        WcBar::Off => false,
        WcBar::Smart => !uav || left_from.is_some_and(|least| len >= least),
    }
}

/// Whether a new buffer of `size` bytes in card memory the CPU maps leaves a
/// fifth of the card's budget free (`video`: budget, in use, as
/// `Host::video_memory` gives them; unknown: yes), as the card sides of
/// copies and windows in such memory do.
pub(crate) fn card_room(video: Option<[u64; 4]>, size: u64) -> bool {
    match video {
        Some([budget, used, ..]) if budget > 0 => used.saturating_add(size) <= budget / 10 * 8,
        _ => true,
    }
}

/// Since the last line: list scratch handed out of chunks in card memory
/// (bytes); chunks made there and the nanoseconds that took; asks that fell
/// back to upload memory (no room, or not made). Then, since the start:
/// chunks alive, their bytes, of which spare.
pub(crate) static SCRATCH: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
pub(crate) const S_BYTES: usize = 0;
pub(crate) const S_MADE: usize = 1;
pub(crate) const S_MADE_NS: usize = 2;
pub(crate) const S_FELL_BACK: usize = 3;
pub(crate) const S_ALIVE: usize = 4;
pub(crate) const S_ALIVE_BYTES: usize = 5;
pub(crate) const S_SPARE_BYTES: usize = 6;

/// Since the last line: write-combined copies made in card memory, and
/// those turned down for room (they get a copy as without the switch);
/// refreshes written into such copies, their bytes and nanoseconds; bytes
/// of shader and copy writes declared in them and left on the card. Then,
/// since the start: such copies alive and their bytes. Last, since the last
/// line: bytes refreshed into such copies after the card wrote them (title
/// memory's pages stored over what the card wrote there).
pub(crate) static COPIES: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
pub(crate) const C_MADE: usize = 0;
pub(crate) const C_REFUSED: usize = 1;
pub(crate) const C_REFRESHES: usize = 2;
pub(crate) const C_REFRESH_BYTES: usize = 3;
pub(crate) const C_REFRESH_NS: usize = 4;
pub(crate) const C_LEFT_BYTES: usize = 5;
pub(crate) const C_ALIVE: usize = 6;
pub(crate) const C_ALIVE_BYTES: usize = 7;
pub(crate) const C_OVER_BYTES: usize = 8;
/// Since the last line: title copies (`Step::Copy`) into such a copy that the
/// card would have done (`DILIH_COPIES_IN_PLACE`, `DILIH_CARD_STEPS`), done on
/// the CPU into title memory instead ([`copy_kept_off_card`]).
pub(crate) const C_KEPT_OFF: usize = 9;
/// Since the last line: such copies let go after the card was declared to
/// write them, to be made again with two sides (`crate::shadow::bar_copies_let_go`).
pub(crate) const C_LET_GO: usize = 10;

/// A title copy into a write-combined buffer whose one copy is in card memory
/// the CPU maps is done on the CPU, into title memory, instead of on the card.
///
/// Run AO146 (2026-12-03, the first with the copies on) warned once that the
/// card wrote such a buffer, one made without unordered access (4 KiB, 1,376
/// bytes written): only a copy can, and what it wrote stayed on the card,
/// never seen by the title. The smart rule cannot know at the copy's making
/// that a copy will write the buffer, so the copy steps that would write it on
/// the card turn it down here, and the title's copy runs as without them.
pub(crate) fn copy_kept_off_card() {
    COPIES[C_KEPT_OFF].fetch_add(1, Relaxed);
}

/// The card was declared to write `[address, address + len)` of a
/// write-combined title buffer's one copy in card memory the CPU maps
/// (`start`, `len`: the buffer; `uav`: made with unordered access). It stays
/// there: copied back, it would be read through the bus. The smart rule
/// takes buffers made without unordered access, but the title's console
/// descriptors need not follow that flag (run AO146: a 4 KiB buffer written
/// at the load, no title copy on the card then), and if the title's CPU read
/// what was written, the picture would show it as AO96's did: counted for the
/// line, the first buffer said with its place, and the copy let go at the
/// frame's end to be made again with two sides
/// (`crate::shadow::bar_copies_let_go`), so later writes come back.
pub(crate) fn left_on_card(start: u64, buffer_len: u64, uav: bool, len: u64) {
    COPIES[C_LEFT_BYTES].fetch_add(len, Relaxed);
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(
            start = format_args!("{start:#x}"),
            len = buffer_len,
            uav,
            written = len,
            "ReBAR (DILIH_REBAR): the card writes a write-combined title buffer whose one copy is in card memory the CPU maps; \
             these writes are not copied back, and its copy is let go at the frame's end to be made again with two sides; \
             if the title reads them the picture breaks (DILIH_REBAR=scratch leaves such copies out); the 5 s line counts them"
        );
    }
}

/// A refresh wrote `bytes` into a copy in card memory the CPU maps, in
/// `ns` nanoseconds.
pub(crate) fn refreshed(bytes: usize, ns: u64) {
    COPIES[C_REFRESHES].fetch_add(1, Relaxed);
    COPIES[C_REFRESH_BYTES].fetch_add(bytes as u64, Relaxed);
    COPIES[C_REFRESH_NS].fetch_add(ns, Relaxed);
}

/// The start's line, once the host knows whether the CPU can map the card's
/// memory (`supported`): what the switch does on this PC, or why it does
/// nothing. Nothing when the switch is off.
pub(crate) fn said_at_start(supported: bool, budget: Option<u64>) {
    let parts = asked();
    if !parts.scratch && !parts.copies && wc_bar() == WcBar::Off {
        return;
    }
    tracing::info!("{}", start_text(parts, wc_bar(), supported, budget, windows_build()));
}

fn start_text(parts: Parts, wc: WcBar, supported: bool, budget: Option<u64>, build: Option<u32>) -> String {
    let asked = match (parts.scratch, parts.copies) {
        (true, true) => "DILIH_REBAR=1",
        (true, false) => "DILIH_REBAR=scratch",
        (false, true) => "DILIH_REBAR=copies",
        (false, false) => "DILIH_WC_BAR",
    };
    if !supported {
        let why = match build {
            Some(b) if b < 26_100 => format!(
                "this Windows is build {b}, and GPU upload heaps need Windows 11 24H2 (build 26100) as well as Resizable BAR"
            ),
            _ => "Resizable BAR is off in the firmware (Above 4G Decoding and Re-Size BAR), or the driver has no GPU upload heaps"
                .to_owned(),
        };
        return format!(
            "ReBAR ({asked}, Darner's way): the CPU cannot map the card's memory ({why}); list scratch stays in upload \
             memory and write-combined buffers get their copies as without the switch. Without it the graphics heap's \
             mirror is missing too, and Darner's players' logs lost the card about three times as often an hour"
        );
    }
    let budget = budget.map_or_else(|| "not known".to_owned(), |b| format!("{} MB", b >> 20));
    let scratch = if parts.scratch {
        "list scratch in card memory the CPU maps (spare kept up to 192 MiB, new chunks while the card is under 80 % of its budget)"
    } else {
        "list scratch in upload memory"
    };
    let copies = match wc {
        WcBar::Off => "write-combined buffers as without it",
        WcBar::Smart => "write-combined title buffers shaders cannot write one copy there (DILIH_WC_BAR=smart)",
    };
    format!("ReBAR ({asked}, Darner's way): the CPU maps the card's memory; {scratch}; {copies}; the card's budget {budget}")
}

/// The Windows build number, from the kernel (`GetVersionEx` lies to
/// programs without a manifest).
pub(crate) fn windows_build() -> Option<u32> {
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    // SAFETY: a plain structure the call fills, its size set.
    unsafe {
        let mut info: OSVERSIONINFOW = std::mem::zeroed();
        info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        (RtlGetVersion(&raw mut info) >= 0).then_some(info.dwBuildNumber)
    }
}

/// The line every 5 s (the frame-rate line's turn), over `frames` frames:
/// nothing while neither part has done anything.
pub(crate) fn line(frames: f64) {
    if !asked().scratch && wc_bar() == WcBar::Off {
        return;
    }
    let take = |a: &[AtomicU64], i: usize| a[i].swap(0, Relaxed);
    let now = |a: &[AtomicU64], i: usize| a[i].load(Relaxed);
    let scratch = [
        take(&SCRATCH, S_BYTES),
        take(&SCRATCH, S_MADE),
        take(&SCRATCH, S_MADE_NS),
        take(&SCRATCH, S_FELL_BACK),
        now(&SCRATCH, S_ALIVE),
        now(&SCRATCH, S_ALIVE_BYTES),
        now(&SCRATCH, S_SPARE_BYTES),
    ];
    let copies = [
        take(&COPIES, C_MADE),
        take(&COPIES, C_REFUSED),
        take(&COPIES, C_REFRESHES),
        take(&COPIES, C_REFRESH_BYTES),
        take(&COPIES, C_REFRESH_NS),
        take(&COPIES, C_LEFT_BYTES),
        now(&COPIES, C_ALIVE),
        now(&COPIES, C_ALIVE_BYTES),
        take(&COPIES, C_OVER_BYTES),
        take(&COPIES, C_KEPT_OFF),
        take(&COPIES, C_LET_GO),
    ];
    if let Some(text) = line_text(frames, scratch, copies) {
        tracing::info!("{text}");
    }
}

/// [`line`]'s words, from the counts as [`SCRATCH`] and [`COPIES`] hold
/// them; `None` when nothing was there to say.
fn line_text(frames: f64, scratch: [u64; 7], copies: [u64; 11]) -> Option<String> {
    if scratch.iter().all(|&n| n == 0) && copies.iter().all(|&n| n == 0) {
        return None;
    }
    let frames = frames.max(1.0);
    let mb = |b: u64| b as f64 / 1e6;
    let [s_bytes, s_made, s_ns, s_back, s_alive, s_alive_bytes, s_spare] = scratch;
    let [c_made, c_refused, c_refreshes, c_bytes, c_ns, c_left, c_alive, c_alive_bytes, c_over, c_kept_off, c_let_go] = copies;
    Some(format!(
        "ReBAR (DILIH_REBAR, Darner's way) per frame: list scratch written to card memory {:.2} MB ({} chunks there, {:.0} MB, \
         {:.0} MB of it spare; {s_made} made in {:.1} ms, {s_back} asks fell back to upload memory since the last line); \
         write-combined copies in card memory {c_alive} ({:.0} MB; {c_made} made, {c_refused} turned down for room since \
         the last line): {:.2} MB refreshed into them in {:.2} ms ({:.0} refreshes, none of them sent on the card or \
         compared), {:.2} MB of card writes declared in them left on the card (not copied back: should be 0 under the \
          smart rule), {:.2} MB refreshed over what the card wrote, {:.1} title copies into them done on the CPU instead \
         of the card, {c_let_go} let go since the last line to be made again with two sides (the card wrote them)",
        mb(s_bytes) / frames,
        s_alive,
        mb(s_alive_bytes),
        mb(s_spare),
        s_ns as f64 / 1e6,
        mb(c_alive_bytes),
        mb(c_bytes) / frames,
        c_ns as f64 / 1e6 / frames,
        c_refreshes as f64 / frames,
        mb(c_left) / frames,
        mb(c_over) / frames,
        c_kept_off as f64 / frames,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_says_which_parts() {
        assert_eq!(parts_of(None), Parts::default());
        assert_eq!(parts_of(Some("0")), Parts::default());
        assert_eq!(parts_of(Some(" ")), Parts::default());
        assert_eq!(parts_of(Some("1")), Parts { scratch: true, copies: true });
        assert_eq!(parts_of(Some("on")), Parts { scratch: true, copies: true });
        assert_eq!(parts_of(Some("scratch")), Parts { scratch: true, copies: false });
        assert_eq!(parts_of(Some("copies")), Parts { scratch: false, copies: true });
    }

    #[test]
    fn wc_bar_given_wins_over_rebar() {
        assert_eq!(wc_bar_of(None, false), WcBar::Off);
        assert_eq!(wc_bar_of(None, true), WcBar::Smart);
        // `1` is the safe rule now (AO96 broke the picture with every one); `all`, the old one, is gone.
        assert_eq!(wc_bar_of(Some("1"), false), WcBar::Smart);
        assert_eq!(wc_bar_of(Some("all"), true), WcBar::Off);
        assert_eq!(wc_bar_of(Some("smart"), false), WcBar::Smart);
        assert_eq!(wc_bar_of(Some("3"), false), WcBar::Smart);
        // `0` given: off, whatever `DILIH_REBAR` asks.
        assert_eq!(wc_bar_of(Some("0"), true), WcBar::Off);
    }

    #[test]
    fn smart_keeps_buffers_shaders_write_two_sided() {
        let mb = 1 << 20;
        // What shaders cannot write: any size.
        assert!(wc_bar_takes(WcBar::Smart, false, 256, None));
        assert!(wc_bar_takes(WcBar::Smart, false, 512 * mb, None));
        // What they write: only where `DILIH_WC_NO_BACK` leaves the writes on the card anyway.
        assert!(!wc_bar_takes(WcBar::Smart, true, 64 * mb, None));
        assert!(!wc_bar_takes(WcBar::Smart, true, mb, Some(4 * mb)));
        assert!(wc_bar_takes(WcBar::Smart, true, 4 * mb, Some(4 * mb)));
        assert!(wc_bar_takes(WcBar::Smart, true, 16, Some(0)));
        // Off: none.
        assert!(!wc_bar_takes(WcBar::Off, false, 16, Some(0)));
    }

    #[test]
    fn a_fifth_of_the_budget_stays_free() {
        let gb = 1u64 << 30;
        assert!(card_room(None, gb));
        assert!(card_room(Some([0, 0, 0, 0]), gb));
        assert!(card_room(Some([10 * gb, 7 * gb, 0, 0]), gb));
        assert!(!card_room(Some([10 * gb, 7 * gb + 1, 0, 0]), gb));
        assert!(!card_room(Some([10 * gb, u64::MAX, 0, 0]), 1));
    }

    #[test]
    fn the_start_says_why_nothing_changes() {
        let both = Parts { scratch: true, copies: true };
        let text = start_text(both, WcBar::Smart, false, None, Some(22_631));
        assert!(text.contains("cannot map") && text.contains("build 22631") && text.contains("26100"), "{text}");
        let text = start_text(both, WcBar::Smart, false, None, Some(26_200));
        assert!(text.contains("Resizable BAR is off"), "{text}");
        let text = start_text(both, WcBar::Smart, true, Some(15_209 << 20), Some(26_200));
        assert!(text.contains("DILIH_REBAR=1") && text.contains("15209 MB") && text.contains("smart"), "{text}");
        let text = start_text(Parts { scratch: true, copies: false }, WcBar::Off, true, None, None);
        assert!(text.contains("DILIH_REBAR=scratch") && text.contains("as without it"), "{text}");
    }

    #[test]
    fn the_line_is_per_frame_and_quiet_when_idle() {
        assert_eq!(line_text(150.0, [0; 7], [0; 11]), None);
        let text = line_text(
            100.0,
            [200_000_000, 3, 4_500_000, 2, 40, 41_943_040, 8_388_608],
            [1, 0, 1_000, 50_000_000, 30_000_000, 2_000_000, 12, 96_000_000, 0, 50, 1],
        )
        .expect("something to say");
        // 200 MB over 100 frames; 50 MB, 30 ms and 1,000 refreshes over 100 frames.
        assert!(text.contains("2.00 MB (40 chunks there, 42 MB, 8 MB of it spare; 3 made in 4.5 ms, 2 asks"), "{text}");
        assert!(text.contains("copies in card memory 12 (96 MB; 1 made, 0 turned down"), "{text}");
        assert!(text.contains("0.50 MB refreshed into them in 0.30 ms (10 refreshes"), "{text}");
        // Card writes that never come back show, per frame.
        assert!(text.contains("0.02 MB of card writes declared in them left on the card"), "{text}");
        // Title copies into them turned away from the card, per frame.
        assert!(text.contains("0.5 title copies into them done on the CPU instead of the card"), "{text}");
        assert!(text.contains("1 let go since the last line to be made again with two sides"), "{text}");
    }

    #[test]
    fn the_windows_build_is_read() {
        // Any Windows this runs on has a build number past XP's.
        assert!(windows_build().is_some_and(|b| b > 2600));
    }
}
