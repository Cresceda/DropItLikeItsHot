//! (`DILIH_HW_RT_TX_SPAN=1`, live: off unless `1`; `verify`) Whether a geometry's transform can be
//! read, from what Windows said of the pages for the geometry before it.
//!
//! `read_geometries` runs on the title's threads (its BLAS builds and rehydrations) and asked
//! Windows once per geometry whether the 48 bytes of its transform are mapped: 1.59 ms a frame of
//! `NtQueryVirtualMemory` there (AO187). The answer names a whole run of pages, and the transforms
//! of one batch lie beside each other.
//!
//! On: the run Windows named (its start and end) is kept for the rest of the title's call, with
//! `watch::changes()` as read before the question. A later transform that lies whole inside it is
//! readable without a question while that count is the same and even: the runtime neither began nor
//! ended a change of what title memory shows since Windows answered. Only "readable" is kept; a
//! transform outside the run, a run that ends inside the transform, and "not readable" go the old
//! way. Books-only views are made real per transform as before.
//!
//! Not covered by the count: a protection the title or the runtime sets to no access or to a guard
//! page without a change of mapping. The old check had the same gap between its question and the
//! read; here the gap is as long as the title's call. `verify` asks every time all the same, uses
//! that answer and counts the kept answers that differ (must be 0).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const OFF: u64 = 0;
const ON: u64 = 1;
const VERIFY: u64 = 2;

/// Read per transform: each answer stands alone, and a kept run is only used under the checks above
/// whatever the switch said when it was kept.
static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_HW_RT_TX_SPAN", mode_of);

/// `DILIH_HW_RT_TX_SPAN`'s value: `1` on, `verify`, anything else (and unset) off.
fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

/// Since the start: 0 answered from the kept run, 1 asked of Windows (on or verify), 2 (verify)
/// kept answers compared, 3 of them that differ.
static N: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// What the answers come from (the tests have their own).
pub(super) trait Os {
    /// `watch::changes()`.
    fn changes(&self) -> u64;
    /// Books-only views in the range made real.
    fn make_real(&self, addr: u64, len: u64);
    /// `region_at`.
    fn region(&self, addr: u64) -> Option<(u64, u64)>;
    /// `title_readable`.
    fn whole(&self, addr: u64, len: u64) -> bool;
}

struct Real;

impl Os for Real {
    fn changes(&self) -> u64 {
        crate::watch::changes()
    }
    fn make_real(&self, addr: u64, len: u64) {
        crate::watch::soft_make_real(addr as usize, len as usize, crate::watch::SOFT_BY_OUR_WRITE);
    }
    fn region(&self, addr: u64) -> Option<(u64, u64)> {
        super::region_at(addr)
    }
    fn whole(&self, addr: u64, len: u64) -> bool {
        super::title_readable(addr, len)
    }
}

/// The run of readable pages one call of the title's last asked Windows about (`hi` 0: none), and
/// `watch::changes()` before that question.
#[derive(Default)]
pub(super) struct Span {
    lo: u64,
    hi: u64,
    changes: u64,
}

impl Span {
    /// `title_readable(addr, len)`.
    pub(super) fn readable(&mut self, addr: u64, len: u64) -> bool {
        self.readable_in(MODE.get(), addr, len, &Real)
    }

    fn readable_in(&mut self, mode: u64, addr: u64, len: u64, os: &dyn Os) -> bool {
        let end = addr.saturating_add(len);
        if mode == OFF || addr == 0 || len == 0 {
            return os.whole(addr, len);
        }
        let now = os.changes();
        os.make_real(addr, len);
        if self.hi != 0 && now == self.changes && now.is_multiple_of(2) && addr >= self.lo && end <= self.hi {
            if mode == VERIFY {
                N[2].fetch_add(1, Relaxed);
                let real = os.whole(addr, len);
                if !real {
                    N[3].fetch_add(1, Relaxed);
                    tracing::error!(addr, "DILIH_HW_RT_TX_SPAN=verify: a transform inside the kept run is not readable");
                }
                return real;
            }
            N[0].fetch_add(1, Relaxed);
            return true;
        }
        N[1].fetch_add(1, Relaxed);
        self.hi = 0;
        match os.region(addr) {
            None => false,
            Some((lo, hi)) if hi >= end => {
                // Kept only if no change of mapping began or ended around the question.
                if now.is_multiple_of(2) && os.changes() == now {
                    *self = Span { lo, hi, changes: now };
                }
                true
            }
            // The run ends inside the transform: every run asked about, as before.
            Some(_) => os.whole(addr, len),
        }
    }
}

/// The line beside the other native RT lines (totals since the start, as theirs).
pub(super) fn line() {
    let n: [u64; 4] = std::array::from_fn(|i| N[i].load(Relaxed));
    if let Some(text) = line_text(MODE.get(), n) {
        tracing::info!("{text}");
    }
}

fn line_text(mode: u64, n: [u64; 4]) -> Option<String> {
    if mode == OFF && n.iter().all(|&v| v == 0) {
        return None;
    }
    Some(format!(
        "native RT transform spans (DILIH_HW_RT_TX_SPAN={}: live), since the start: {} transforms readable by the run \
         Windows named for one before, {} asked of Windows; verify: {} kept answers compared, {} differences (must be 0)",
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        n[0],
        n[1],
        n[2],
        n[3],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Readable runs, the change count, and the questions asked.
    struct Fake {
        runs: Vec<(u64, u64)>,
        changes: Cell<u64>,
        /// The count moves on by this at every `region` (a change of mapping around the question).
        moves: u64,
        asked: Cell<u32>,
        made_real: Cell<u32>,
    }

    impl Fake {
        fn new(runs: &[(u64, u64)]) -> Fake {
            Fake { runs: runs.to_vec(), changes: Cell::new(4), moves: 0, asked: Cell::new(0), made_real: Cell::new(0) }
        }
        fn len(&self, addr: u64) -> u64 {
            let mut cur = addr;
            while let Some(&(_, hi)) = self.runs.iter().find(|&&(lo, hi)| lo <= cur && cur < hi) {
                cur = hi;
            }
            cur - addr
        }
    }

    impl Os for Fake {
        fn changes(&self) -> u64 {
            self.changes.get()
        }
        fn make_real(&self, _: u64, _: u64) {
            self.made_real.set(self.made_real.get() + 1);
        }
        fn region(&self, addr: u64) -> Option<(u64, u64)> {
            self.asked.set(self.asked.get() + 1);
            self.changes.set(self.changes.get() + self.moves);
            self.runs.iter().copied().find(|&(lo, hi)| lo <= addr && addr < hi)
        }
        fn whole(&self, addr: u64, len: u64) -> bool {
            self.asked.set(self.asked.get() + 1);
            len > 0 && addr != 0 && self.len(addr) >= len
        }
    }

    #[test]
    fn the_switch_reads_off_on_and_verify() {
        assert_eq!(mode_of(None), OFF);
        assert_eq!(mode_of(Some("0")), OFF);
        assert_eq!(mode_of(Some(" 1 ")), ON);
        assert_eq!(mode_of(Some("verify")), VERIFY);
    }

    #[test]
    fn every_answer_is_the_old_one_and_a_run_is_asked_about_once() {
        // Two runs side by side, a hole, a third run.
        let os = Fake::new(&[(0x1000, 0x3000), (0x3000, 0x4000), (0x8000, 0x9000)]);
        let asks = [0x1000, 0x1030, 0x2fd0, 0x2ff0, 0x3000, 0x3fd0, 0x3ff0, 0x5000, 0x8000, 0x8030, 0x1060, 0, 0x8fd1];
        for mode in [OFF, ON, VERIFY] {
            let mut span = Span::default();
            for &addr in &asks {
                assert_eq!(span.readable_in(mode, addr, 48, &os), os.whole(addr, 48), "{mode} {addr:#x}");
            }
            assert!(!span.readable_in(mode, 0x1000, 0, &os));
        }
        // On: the second transform of a run costs no question.
        let os = Fake::new(&[(0x1000, 0x3000)]);
        let mut span = Span::default();
        for k in 0..100 {
            assert!(span.readable_in(ON, 0x1000 + 48 * k, 48, &os));
        }
        assert_eq!(os.asked.get(), 1);
        // (Books-only views are still made real for each.)
        assert_eq!(os.made_real.get(), 100);
    }

    #[test]
    fn a_change_of_mapping_ends_the_kept_run() {
        let mut os = Fake::new(&[(0x1000, 0x3000)]);
        let mut span = Span::default();
        assert!(span.readable_in(ON, 0x1000, 48, &os));
        // Unmapped by a change that is done: asked again, and told no.
        os.runs.clear();
        os.changes.set(6);
        assert!(!span.readable_in(ON, 0x1030, 48, &os));
        assert_eq!(os.asked.get(), 2);
        // A change under way (odd), or one that began or ended around the question: nothing kept.
        for (start, moves) in [(7, 0), (8, 1), (8, 2)] {
            let mut os = Fake::new(&[(0x1000, 0x3000)]);
            os.changes.set(start);
            os.moves = moves;
            let mut span = Span::default();
            assert!(span.readable_in(ON, 0x1000, 48, &os));
            assert!(span.readable_in(ON, 0x1030, 48, &os));
            assert_eq!(os.asked.get(), 2, "{start} {moves}");
        }
    }

    #[test]
    fn verify_asks_all_the_same_and_counts_what_differs() {
        let mut os = Fake::new(&[(0x1000, 0x3000)]);
        let mut span = Span::default();
        let differences = N[3].load(Relaxed);
        assert!(span.readable_in(VERIFY, 0x1000, 48, &os));
        assert!(span.readable_in(VERIFY, 0x1030, 48, &os));
        assert_eq!(os.asked.get(), 2);
        assert_eq!(N[3].load(Relaxed), differences);
        // Gone with no change counted: the kept answer is wrong, the answer used is Windows'.
        os.runs.clear();
        assert!(!span.readable_in(VERIFY, 0x1060, 48, &os));
        assert_eq!(N[3].load(Relaxed), differences + 1);
    }

    #[test]
    fn the_line_names_the_mode_and_is_left_out_when_off_and_unused() {
        assert_eq!(line_text(OFF, [0; 4]), None);
        let text = line_text(ON, [900, 100, 0, 0]).unwrap();
        assert!(text.contains("(DILIH_HW_RT_TX_SPAN=1: live), since the start: 900 transforms readable"), "{text}");
        assert!(text.ends_with("100 asked of Windows; verify: 0 kept answers compared, 0 differences (must be 0)"), "{text}");
    }
}
