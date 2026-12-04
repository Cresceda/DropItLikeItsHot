//! The PC's commit kept ahead of need (`DILIH_COMMIT_AHEAD`; off unless
//! set; a live switch), and the watch of it for the mapping calls' line
//! (`crate::mapsplit`).
//!
//! **Why.** In AO146 every mapping-call freeze over 200 ms lies in a 5 s
//! window in which the PC's commit was nearly used up and Windows grew the
//! page files by about 1 GB (`memory by owner`: 1,761 MB of commit left at
//! 76 s, 716 at 91 s, 183 at 167 s, and the page files 34,290 -> 35,320 ->
//! 36,352 -> 37,382 -> 38,411 -> 39,440 MB at those times; after the last
//! growth, with 1.4-2.4 GB left, no such freeze came again). A thread whose
//! allocation needs commit that is not there waits until the page file has
//! grown; it holds what it holds meanwhile (the process heap's lock, the
//! address-space lock), and the title's mapping call and our notes of it,
//! which allocate and change protections, wait behind it. That reading is
//! inferred from the timing; the mapping calls' line now says each growth
//! and when, so a run confirms or refutes it.
//!
//! **What it does.** On the thread that says the mapping calls' line, ten
//! times a second:
//! - *Growth ahead.* While less than `low` MB of commit is left, it asks for
//!   a pagefile-backed section (`SEC_COMMIT`, never mapped: commit only, no
//!   RAM, no address space of ours) a little larger than what is left.
//!   Windows grows the page file to grant it, with this thread waiting and
//!   no lock of the process held; the section is closed at once and the
//!   room stays.
//! - *A cushion.* Up to `cushion` MB of such sections are kept while more
//!   than `low` is left beside them. When less than half of `low` is left a
//!   piece (256 MB) is given back at once: a `CloseHandle`, no waiting.
//!
//! `DILIH_COMMIT_AHEAD=1`: `low` 2048, `cushion` 1024. `=<low>` or
//! `=<low>,<cushion>` in MB. `0` or unset: nothing is asked for and the
//! cushion is let go.
//!
//! **Cost.** The page files end up to `low + cushion` MB larger than the run
//! needed (disk space on their drive). A request Windows refuses (the page
//! files at their most, the disk full) is not made again for 30 s.
//!
//! **Not verified.** Nothing of this ran in the game. Whether room made by a
//! section that is closed stays (Windows may take a page file back down when
//! commit falls) is counted in the line: "growth that did not hold".

use std::time::Instant;

/// The watching thread's period (`crate::mapsplit`'s helper).
pub(crate) const TICK_MS: u64 = 100;
/// A piece of the cushion, in MB.
const PIECE_MB: u64 = 256;
/// What a growth request asks for past what is left, in MB.
const PAST_MB: u64 = 256;
/// A refused request is made again this much later at the earliest (ms).
const REFUSED_MS: u64 = 30_000;
/// A growth that did not hold: the next request this much later (ms).
const NOT_HELD_MS: u64 = 5_000;

/// What the watch saw in a window (for the mapping calls' line).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Seen {
    pub left_mb: u64,
    pub least_left_mb: u64,
    pub limit_mb: u64,
    /// Each growth of the commit limit (the page files): when (ms since the
    /// first mapping call), by how many MB.
    pub grew: Vec<(u64, u64)>,
}

/// [`Seen`] in words; `began_ms`: when the window began.
pub(crate) fn seen_text(s: &Seen, began_ms: u64) -> String {
    let mut text = format!("the PC's commit left {} MB of {} (least {} in the window)", s.left_mb, s.limit_mb, s.least_left_mb);
    if s.grew.is_empty() {
        text.push_str("; the page files did not grow");
    } else {
        let grew: Vec<String> =
            s.grew.iter().map(|&(at, mb)| format!("{mb} MB {:.1} s into the window", at.saturating_sub(began_ms) as f64 / 1e3)).collect();
        text.push_str(&format!("; the page files grew {}", grew.join(", ")));
    }
    text
}

/// The switch: `low` in its low half, `cushion` in its high half (MB).
fn read(text: Option<&str>) -> u64 {
    let Some(text) = text.map(str::trim) else { return 0 };
    let (low, cushion) = match text {
        "" | "0" | "off" => return 0,
        "1" | "on" => (2048, 1024),
        _ => {
            let mut parts = text.split(',').map(|p| p.trim().parse::<u64>());
            match (parts.next(), parts.next()) {
                (Some(Ok(low)), None) if low > 1 => (low, 1024),
                (Some(Ok(low)), Some(Ok(cushion))) if low > 1 => (low, cushion),
                _ => return 0,
            }
        }
    };
    low.min(u64::from(u32::MAX)) | cushion.min(1 << 20) << 32
}

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_COMMIT_AHEAD", read);

/// The switch's value now: MB to keep free, MB of cushion.
fn setting() -> (u64, u64) {
    let v = SWITCH.get();
    (v & 0xffff_ffff, v >> 32)
}

/// What the steering asks of Windows.
pub(crate) trait Sys {
    /// The commit limit and what is left of it, in MB.
    fn commit(&mut self) -> (u64, u64);
    /// Commit of `mb` MB asked for and let go at once; whether it was granted.
    fn probe(&mut self, mb: u64) -> bool;
    /// A piece of `mb` MB taken and kept; whether it was granted.
    fn take(&mut self, mb: u64) -> bool;
    /// The piece taken last given back.
    fn give_back(&mut self);
}

/// Windows.
#[derive(Default)]
pub(crate) struct Pc {
    pieces: Vec<isize>,
}

#[cfg(windows)]
impl Pc {
    /// A pagefile-backed section of `mb` MB, committed, mapped nowhere.
    fn section(mb: u64) -> Option<isize> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE, SEC_COMMIT};
        let bytes = mb << 20;
        // SAFETY: no file, no name, no security attributes: commit alone.
        let handle = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, (bytes >> 32) as u32, bytes as u32, std::ptr::null())
        };
        (!handle.is_null()).then_some(handle as isize)
    }

    fn close(handle: isize) {
        // SAFETY: a section handle of ours, closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(handle as _) };
    }
}

#[cfg(windows)]
impl Sys for Pc {
    fn commit(&mut self) -> (u64, u64) {
        use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
        // SAFETY: plain data the call fills in.
        let mut info: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
        info.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
        // SAFETY: a sized structure.
        if unsafe { K32GetPerformanceInfo(&mut info, info.cb) } == 0 {
            return (0, 0);
        }
        let mb = |pages: usize| (pages as u64 * info.PageSize as u64) >> 20;
        (mb(info.CommitLimit), mb(info.CommitLimit.saturating_sub(info.CommitTotal)))
    }

    fn probe(&mut self, mb: u64) -> bool {
        Self::section(mb).map(Self::close).is_some()
    }

    fn take(&mut self, mb: u64) -> bool {
        Self::section(mb).map(|h| self.pieces.push(h)).is_some()
    }

    fn give_back(&mut self) {
        if let Some(handle) = self.pieces.pop() {
            Self::close(handle);
        }
    }
}

#[cfg(not(windows))]
impl Sys for Pc {
    fn commit(&mut self) -> (u64, u64) {
        (0, 0)
    }
    fn probe(&mut self, _: u64) -> bool {
        false
    }
    fn take(&mut self, _: u64) -> bool {
        false
    }
    fn give_back(&mut self) {}
}

/// The watch and the steering, on one thread.
pub(crate) struct State<S: Sys = Pc> {
    sys: S,
    /// Pieces of the cushion held.
    held: u64,
    last_limit_mb: u64,
    seen: Seen,
    /// No growth request before this (ms).
    wait_until_ms: u64,
    /// Since the last line: growth requests, of them refused, that did not
    /// hold, MB grown by them, ms in them, the longest; pieces given back,
    /// taken.
    n: [u64; 8],
    /// Whether the switch was ever on (the line is said from then on).
    acted: bool,
}

const REQUESTS: usize = 0;
const REFUSED: usize = 1;
const NOT_HELD: usize = 2;
const GROWN_MB: usize = 3;
const REQUEST_MS: usize = 4;
const LONGEST_MS: usize = 5;
const GIVEN_BACK: usize = 6;
const TAKEN: usize = 7;

impl State<Pc> {
    pub(crate) fn new() -> Self {
        Self::with(Pc::default())
    }

    /// One look, and with the switch on one step of the steering.
    pub(crate) fn tick(&mut self, now_ms: u64) {
        let (low, cushion) = setting();
        self.step(now_ms, low, cushion);
    }
}

impl<S: Sys> State<S> {
    pub(crate) fn with(sys: S) -> Self {
        State { sys, held: 0, last_limit_mb: 0, seen: Seen { least_left_mb: u64::MAX, ..Default::default() }, wait_until_ms: 0, n: [0; 8], acted: false }
    }

    /// The limit and what is left, noted for the window; a growth of the
    /// limit noted with its time.
    fn look(&mut self, now_ms: u64) -> (u64, u64) {
        let (limit, left) = self.sys.commit();
        if limit == 0 {
            return (0, 0);
        }
        if self.last_limit_mb != 0 && limit >= self.last_limit_mb + 8 && self.seen.grew.len() < 32 {
            self.seen.grew.push((now_ms, limit - self.last_limit_mb));
        }
        self.last_limit_mb = limit;
        (self.seen.left_mb, self.seen.limit_mb) = (left, limit);
        self.seen.least_left_mb = self.seen.least_left_mb.min(left);
        (limit, left)
    }

    /// One step: keep `low` MB of commit free and `cushion` MB in hand
    /// (`low` 0: off, the cushion let go).
    pub(crate) fn step(&mut self, now_ms: u64, low: u64, cushion: u64) {
        let (limit, mut left) = self.look(now_ms);
        if low == 0 {
            while self.held != 0 {
                self.sys.give_back();
                self.held -= 1;
                self.n[GIVEN_BACK] += 1;
            }
            return;
        }
        self.acted = true;
        if limit == 0 {
            return;
        }
        // Short now: a piece of the cushion back at once, for whoever asks next.
        if left < low / 2 && self.held != 0 {
            self.sys.give_back();
            self.held -= 1;
            self.n[GIVEN_BACK] += 1;
            left += PIECE_MB;
        }
        // Less than wanted: a request that cannot fit, so the page file grows
        // while this thread waits and nobody else does.
        if left < low && now_ms >= self.wait_until_ms {
            let asked = Instant::now();
            let granted = self.sys.probe(left + PAST_MB);
            let took = asked.elapsed().as_millis() as u64;
            self.n[REQUESTS] += 1;
            self.n[REQUEST_MS] += took;
            self.n[LONGEST_MS] = self.n[LONGEST_MS].max(took);
            if granted {
                let (after, left_after) = self.look(now_ms);
                self.n[GROWN_MB] += after.saturating_sub(limit);
                if left_after < left + PAST_MB / 2 {
                    // The room went again (taken by others, or the file was
                    // taken back down): not asked for at every look.
                    self.n[NOT_HELD] += 1;
                    self.wait_until_ms = now_ms + NOT_HELD_MS;
                }
                left = left_after;
            } else {
                self.n[REFUSED] += 1;
                self.wait_until_ms = now_ms + REFUSED_MS;
            }
        }
        // The cushion, a piece a look, while enough stays free beside it.
        if self.held * PIECE_MB < cushion && left >= low + PIECE_MB && self.sys.take(PIECE_MB) {
            self.held += 1;
            self.n[TAKEN] += 1;
        }
    }

    /// What the watch saw since the last call.
    pub(crate) fn take_seen(&mut self) -> Seen {
        let seen = std::mem::take(&mut self.seen);
        (self.seen.left_mb, self.seen.limit_mb, self.seen.least_left_mb) = (seen.left_mb, seen.limit_mb, u64::MAX);
        seen
    }

    /// The line, once the switch was on; counts since the last one.
    pub(crate) fn line(&mut self) -> Option<String> {
        if !self.acted {
            return None;
        }
        let n = std::mem::take(&mut self.n);
        Some(self.line_of(&n, setting()))
    }

    fn line_of(&self, n: &[u64; 8], (low, cushion): (u64, u64)) -> String {
        format!(
            "commit ahead (DILIH_COMMIT_AHEAD: keep {low} MB of the PC's commit free, a cushion of {cushion} MB{}), last 5 s: {} MB left of {}; \
             the page file asked to grow ahead {} times ({} refused, {} whose room did not stay), {} MB grown, {} ms on this thread (longest {}); \
             cushion {} MB in hand, {} pieces given back, {} taken",
            if low == 0 { "; off now" } else { "" },
            self.seen.left_mb,
            self.seen.limit_mb,
            n[REQUESTS],
            n[REFUSED],
            n[NOT_HELD],
            n[GROWN_MB],
            n[REQUEST_MS],
            n[LONGEST_MS],
            self.held * PIECE_MB,
            n[GIVEN_BACK],
            n[TAKEN]
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PC whose page file grows by 1 GB steps up to a most.
    struct Fake {
        limit: u64,
        used: u64,
        most: u64,
        held: Vec<u64>,
        probes: Vec<u64>,
        /// Room made by a probe goes again when it is closed.
        shrinks: bool,
    }

    impl Fake {
        fn new(limit: u64, used: u64, most: u64) -> Fake {
            Fake { limit, used, most, held: Vec::new(), probes: Vec::new(), shrinks: false }
        }

        fn grant(&mut self, mb: u64) -> bool {
            while self.used + mb > self.limit {
                if self.limit + 1024 > self.most {
                    return false;
                }
                self.limit += 1024;
            }
            true
        }
    }

    impl Sys for Fake {
        fn commit(&mut self) -> (u64, u64) {
            (self.limit, self.limit - self.used)
        }
        fn probe(&mut self, mb: u64) -> bool {
            self.probes.push(mb);
            let before = self.limit;
            let granted = self.grant(mb);
            if self.shrinks {
                self.limit = before;
            }
            granted
        }
        fn take(&mut self, mb: u64) -> bool {
            if !self.grant(mb) {
                return false;
            }
            self.used += mb;
            self.held.push(mb);
            true
        }
        fn give_back(&mut self) {
            self.used -= self.held.pop().expect("a piece is held");
        }
    }

    #[test]
    fn the_switch_reads_what_to_keep_free_and_the_cushion() {
        let of = |text| {
            let v = read(Some(text));
            (v & 0xffff_ffff, v >> 32)
        };
        assert_eq!(read(None), 0);
        assert_eq!(of("0"), (0, 0));
        assert_eq!(of("off"), (0, 0));
        assert_eq!(of("1"), (2048, 1024));
        assert_eq!(of(" 3072 "), (3072, 1024));
        assert_eq!(of("4096, 0"), (4096, 0));
        assert_eq!(of("1024,2048"), (1024, 2048));
        assert_eq!(of("words"), (0, 0));
    }

    /// Plenty of commit: nothing is asked to grow; the cushion is taken a
    /// piece a look and no further than asked, and never where less than
    /// `low` would stay.
    #[test]
    fn the_cushion_is_taken_only_while_enough_stays_free() {
        let mut s = State::with(Fake::new(40_000, 30_000, 60_000));
        for now in 0..20 {
            s.step(now * 100, 2048, 1024);
        }
        assert_eq!(s.held, 4);
        assert_eq!(s.sys.used, 31_024);
        assert!(s.sys.probes.is_empty(), "nothing asked to grow with 9 GB left");
        // 2,200 left: a piece more would leave less than `low` plus a piece.
        let mut s = State::with(Fake::new(40_000, 37_800, 60_000));
        s.step(0, 2048, 1024);
        assert_eq!(s.held, 0);
    }

    /// The title commits: once less than `low` is left the page file is made
    /// to grow by a request past what is left, with the cushion untouched;
    /// under half of `low` a piece of the cushion goes back at once.
    #[test]
    fn short_of_commit_the_page_file_grows_ahead_and_the_cushion_goes_back() {
        let mut s = State::with(Fake::new(40_000, 30_000, 60_000));
        for now in 0..10 {
            s.step(now * 100, 2048, 1024);
        }
        assert_eq!(s.held, 4);
        // The title takes 8 GB: 976 MB left.
        s.sys.used += 8000;
        s.step(1000, 2048, 1024);
        assert_eq!(s.held, 3, "a piece given back: under half of low was left");
        assert_eq!(s.sys.probes, vec![976 + 256 + 256], "asked for what is left and a little more");
        assert_eq!(s.sys.limit, 41_024, "the page file grew");
        let (_, left) = s.sys.commit();
        assert!(left >= 2048, "{left} MB left after the growth");
        assert_eq!(s.n[GROWN_MB], 1024);
        // The growth is in the window's notes for the mapping calls' line.
        let seen = s.take_seen();
        assert_eq!(seen.grew, vec![(1000, 1024)]);
        assert_eq!(seen.least_left_mb, 976);
        // Enough again: the cushion comes back, a piece a look.
        s.sys.used -= 2000;
        s.step(1100, 2048, 1024);
        assert_eq!(s.held, 4);
        assert_eq!(s.sys.probes.len(), 1, "nothing more asked");
    }

    /// The page files at their most: the request is refused and not made
    /// again for 30 s; the cushion still goes back piece by piece.
    #[test]
    fn a_refused_growth_is_not_asked_again_at_once() {
        let mut s = State::with(Fake::new(40_000, 39_500, 40_000));
        s.held = 0;
        s.step(0, 2048, 1024);
        assert_eq!((s.n[REQUESTS], s.n[REFUSED]), (1, 1));
        for now in 1..100 {
            s.step(now * 100, 2048, 1024);
        }
        assert_eq!(s.n[REQUESTS], 1, "not again within 30 s");
        s.step(REFUSED_MS, 2048, 1024);
        assert_eq!(s.n[REQUESTS], 2);
    }

    /// Room that goes again when the request is closed: counted, and asked
    /// for once in five seconds, not at every look.
    #[test]
    fn growth_that_does_not_hold_is_counted_and_not_repeated_every_look() {
        let mut fake = Fake::new(40_000, 39_000, 60_000);
        fake.shrinks = true;
        let mut s = State::with(fake);
        for now in 0..40 {
            s.step(now * 100, 2048, 0);
        }
        assert_eq!(s.n[REQUESTS], 1);
        assert_eq!(s.n[NOT_HELD], 1);
        s.step(NOT_HELD_MS, 2048, 0);
        assert_eq!(s.n[REQUESTS], 2);
    }

    /// Turned off while the title runs: the cushion is let go.
    #[test]
    fn off_lets_the_cushion_go() {
        let mut s = State::with(Fake::new(40_000, 30_000, 60_000));
        for now in 0..10 {
            s.step(now * 100, 2048, 1024);
        }
        assert_eq!(s.sys.used, 31_024);
        s.step(1000, 0, 0);
        assert_eq!((s.held, s.sys.used), (0, 30_000));
        assert!(s.sys.probes.is_empty());
    }

    #[test]
    fn the_lines_say_what_was_seen_and_done() {
        let seen = Seen { left_mb: 361, least_left_mb: 120, limit_mb: 48_000, grew: vec![(11_000, 1030), (13_500, 1029)] };
        assert_eq!(
            seen_text(&seen, 10_000),
            "the PC's commit left 361 MB of 48000 (least 120 in the window); the page files grew 1030 MB 1.0 s into the window, 1029 MB 3.5 s into the window"
        );
        assert!(seen_text(&Seen::default(), 0).ends_with("the page files did not grow"));
        let mut s = State::with(Fake::new(40_000, 39_000, 60_000));
        s.step(0, 2048, 1024);
        let n = s.n;
        let line = s.line_of(&n, (2048, 1024));
        assert!(line.contains("keep 2048 MB of the PC's commit free, a cushion of 1024 MB"), "{line}");
        assert!(line.contains("the page file asked to grow ahead 1 times (0 refused, 0 whose room did not stay), 1024 MB grown"), "{line}");
    }

    /// On this PC: Windows grants a small section that is mapped nowhere and
    /// takes it back, and says its commit limit.
    #[cfg(windows)]
    #[test]
    fn windows_grants_commit_alone_and_takes_it_back() {
        let mut pc = Pc::default();
        let (limit, left) = pc.commit();
        assert!(limit > 0 && left <= limit, "{left} of {limit}");
        if left < 1024 {
            return; // (not on a PC this short of commit: the test would make its page file grow)
        }
        assert!(pc.probe(16));
        assert!(pc.take(16));
        assert_eq!(pc.pieces.len(), 1);
        pc.give_back();
        assert!(pc.pieces.is_empty());
    }
}
