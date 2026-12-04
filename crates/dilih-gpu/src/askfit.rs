//! How far apart two ranges of one submission may lie and still be asked
//! about in one write-watch call, from what the calls are measured to cost
//! (`DILIH_ASK_COST`, on by default; with `=0` the fixed gap of
//! `DILIH_AHEAD_GAP_KB` stands).
//!
//! A `GetWriteWatch` call with reset costs three things: a fixed part (the
//! call, the address space's lock, the flush of translations when anything
//! is reset), a part for every 64 KiB page of the range it walks, and a part
//! for every 4 KiB page it finds written and resets. Asking about two ranges
//! `g` pages apart in one call walks the `g` pages between them (and resets
//! what was written there); asking twice pays the fixed part once more. So
//! one call is cheaper while
//!
//! `g * (walk + reset * found_per_page) < call`.
//!
//! The three parts are fitted by least squares to the calls themselves,
//! every call weighing a little less with each later one (the title's memory
//! changes with the scene: a street asks about many times what an interior
//! does). Until enough calls are in, and whenever the switch is off, the
//! fixed gap is used.
//!
//! **`DILIH_ASK_FIT_ROBUST`** (live; unset or `0` off, `1` on, `verify`): the fit above
//! believes every call's time. In AO146 a few calls a second stood for milliseconds (behind
//! the address space's lock: the title's mapping calls, hard page faults), and least squares
//! over a quarter of a second of calls put that on the fixed part: "139.8 us a call, 0.000
//! us a page walked" where the quiet fit is 1 to 2 us a call and 0.06 us a page. A walk that
//! costs nothing makes the gap its cap (32 MiB), so in just those seconds every asking walked
//! (and reset) tens of MiB between its ranges: the submitting thread's asking went from 5 to
//! 15-70 ms a frame. The robust fit is a second fit beside the first: a call's time counts at
//! most [`CLIP`] times what the fit expects of it plus [`CLIP_FLOOR`] (a call that stood
//! behind a lock says nothing of what calls cost), the fit keeps some two seconds of calls
//! and not a quarter, and a refit that cannot tell the walk's cost (under [`WALK_LEAST`] a
//! page) keeps the gap of before and never opens it. `1` asks over the robust gap; `verify`
//! asks over the old one and says both, with how often they lay a factor of two apart. No
//! gap is wrong: the gap only chooses between one kernel call and two, and every range is
//! asked about either way.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// What one call is fitted to cost, in nanoseconds: `call + walk * 64 KiB
/// pages walked + reset * 4 KiB pages found written`; and the written pages
/// found per page walked, over the same calls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Fit {
    pub call: f64,
    pub walk: f64,
    pub reset: f64,
    pub found_per_page: f64,
}

/// Before the fit: 40 us a call, 0.1 us a page walked, 1.4 us a page reset
/// (the figures the notes on the fixed gap give).
pub(crate) const START: Fit = Fit { call: 40_000.0, walk: 100.0, reset: 1_400.0, found_per_page: 0.0 };

/// The weight a call keeps at each later one: some two thousand calls (a few
/// seconds of play) make the fit.
const KEEP: f64 = 1.0 - 1.0 / 2048.0;

/// Calls before the fit is believed.
const READY: u64 = 256;

/// What the fit is held to: the fixed part 1 us to 2 ms, the others at most
/// 50 us a page.
const CALL_RANGE: (f64, f64) = (1_000.0, 2_000_000.0);
const PAGE_MOST: f64 = 50_000.0;

/// The weighted sums of the least-squares fit of `t ~ x . parts`, with
/// `x = [1, pages walked, pages found]`: `xx` the sums of `x x^T`, `xt` of
/// `x t`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sums {
    xx: [[f64; 3]; 3],
    xt: [f64; 3],
    calls: u64,
}

impl Sums {
    pub(crate) const fn new() -> Sums {
        Sums { xx: [[0.0; 3]; 3], xt: [0.0; 3], calls: 0 }
    }

    /// One call: `pages` 64 KiB pages walked, `found` 4 KiB pages found
    /// written, `ns` nanoseconds.
    pub(crate) fn add(&mut self, pages: u64, found: u64, ns: u64) {
        self.add_kept(pages, found, ns, KEEP);
    }

    /// [`Sums::add`], every earlier call keeping `keep` of its weight.
    fn add_kept(&mut self, pages: u64, found: u64, ns: u64, keep: f64) {
        let x = [1.0, pages as f64, found as f64];
        let t = ns as f64;
        for i in 0..3 {
            self.xt[i] = self.xt[i] * keep + x[i] * t;
            for j in 0..3 {
                self.xx[i][j] = self.xx[i][j] * keep + x[i] * x[j];
            }
        }
        self.calls += 1;
    }

    pub(crate) fn calls(&self) -> u64 {
        self.calls
    }

    /// The fit, held to [`CALL_RANGE`] and [`PAGE_MOST`]. [`START`] before
    /// [`READY`] calls. When the calls cannot tell the three parts apart
    /// (none found anything written): the fixed part and the walk alone;
    /// when not even those (all calls alike): their mean as the fixed part.
    pub(crate) fn fit(&self) -> Fit {
        let weight = self.xx[0][0];
        if self.calls < READY || weight <= 0.0 {
            return START;
        }
        let found_per_page = if self.xx[0][1] > 0.0 { self.xx[0][2] / self.xx[0][1] } else { 0.0 };
        let held = |call: f64, walk: f64, reset: f64| Fit {
            call: call.clamp(CALL_RANGE.0, CALL_RANGE.1),
            walk: walk.clamp(0.0, PAGE_MOST),
            reset: reset.clamp(0.0, PAGE_MOST),
            found_per_page,
        };
        if let Some([call, walk, reset]) = solve(self.xx, self.xt) {
            return held(call, walk, reset);
        }
        let two = [[self.xx[0][0], self.xx[0][1]], [self.xx[1][0], self.xx[1][1]]];
        if let Some([call, walk]) = solve(two, [self.xt[0], self.xt[1]]) {
            return held(call, walk, START.reset);
        }
        held(self.xt[0] / weight, START.walk, START.reset)
    }
}

/// `a x = b` by elimination with the largest pivot; `None` when `a` is
/// singular for practical purposes (or the answer is not finite).
fn solve<const N: usize>(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    let scale = a.iter().flatten().fold(0.0f64, |m, v| m.max(v.abs()));
    if !(scale > 0.0 && scale.is_finite()) {
        return None;
    }
    for col in 0..N {
        let pivot = (col..N).max_by(|&i, &k| a[i][col].abs().total_cmp(&a[k][col].abs()))?;
        if a[pivot][col].abs() <= scale * 1e-10 {
            return None;
        }
        a.swap(col, pivot);
        b.swap(col, pivot);
        for row in col + 1..N {
            let by = a[row][col] / a[col][col];
            for k in col..N {
                a[row][k] -= by * a[col][k];
            }
            b[row] -= by * b[col];
        }
    }
    let mut x = [0.0; N];
    for row in (0..N).rev() {
        let rest: f64 = (row + 1..N).map(|k| a[row][k] * x[k]).sum();
        x[row] = (b[row] - rest) / a[row][row];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

impl Fit {
    /// The widest gap in 64 KiB pages over which one call is cheaper than
    /// two; at most `longest`.
    pub(crate) fn gap(&self, longest: usize) -> usize {
        let per_page = self.walk + self.reset * self.found_per_page;
        if per_page <= 0.0 {
            return longest;
        }
        let pages = (self.call / per_page).floor();
        if pages >= longest as f64 { longest } else { pages.max(0.0) as usize }
    }
}

/// The widest gap the fit may give: 32 MiB in 64 KiB pages.
const LONGEST: usize = (32 << 20) / (64 << 10);

static SUMS: Mutex<Sums> = Mutex::new(Sums::new());

/// The fitted gap (`usize::MAX`: none yet), refitted every 64 calls.
static GAP: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Whether the gap comes from the fit now (`DILIH_ASK_COST`, on by default; `=0` turns it off; with
/// `DILIH_AB` naming it, on and off in turn).
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_ASK_COST") {
        return on;
    }
    learning()
}

/// Whether calls are timed and fitted: the switch is on, or `DILIH_AB`
/// names it (so the fit is ready when its phases turn it on).
pub(crate) fn learning() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        let named = crate::ab::bit("DILIH_ASK_COST").is_some();
        #[cfg(not(feature = "diagnostics"))]
        let named = false;
        let on = named || crate::switch::default_on("DILIH_ASK_COST");
        if on {
            tracing::info!("write-watch: ranges asked about together over the gap their measured cost gives (DILIH_ASK_COST)");
        }
        on
    })
}

/// (`DILIH_ASK_FIT_ROBUST`) 0 off, 1 on, 2 verify.
static ROBUST: crate::live::Switch = crate::live::Switch::new("DILIH_ASK_FIT_ROBUST", robust_mode);

fn robust_mode(text: Option<&str>) -> u64 {
    // On by default since run AO163 (2026-12-03, live A/B 5 rounds: submit thread busy -2.4 ms, preparing
    // -2.5 ms, copies -1.6 ms; AO162 verify clean); `=0` turns it off.
    match text.map(str::trim) {
        None | Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    }
}

/// A call's time counts at most this many times what the robust fit expects of it, plus
/// [`CLIP_FLOOR`] nanoseconds.
const CLIP: f64 = 4.0;
const CLIP_FLOOR: f64 = 20_000.0;
/// The weight a call keeps in the robust fit: some sixteen thousand calls, two seconds of play.
const ROBUST_KEEP: f64 = 1.0 - 1.0 / 16384.0;
/// A fitted walk under this many nanoseconds a 64 KiB page is not believed (sixteen page
/// table entries are read for each): the gap stays as it was.
const WALK_LEAST: f64 = 4.0;

/// The robust fit: its sums, the fit and gap of its last refit (`usize::MAX`: none yet), and
/// counts for the line: calls clipped, refits that kept the gap, refits compared with the
/// plain gap and those a factor of two apart.
struct Robust {
    sums: Sums,
    fit: Fit,
    gap: usize,
    clipped: u64,
    kept: u64,
    refits: u64,
    apart: u64,
}

impl Robust {
    const fn new() -> Robust {
        Robust { sums: Sums::new(), fit: START, gap: usize::MAX, clipped: 0, kept: 0, refits: 0, apart: 0 }
    }

    /// One call; whether it was a refit.
    fn add(&mut self, pages: u64, found: u64, ns: u64) -> bool {
        let most = CLIP * (self.fit.call + self.fit.walk * pages as f64 + self.fit.reset * found as f64) + CLIP_FLOOR;
        let ns = if ns as f64 > most {
            self.clipped += 1;
            most as u64
        } else {
            ns
        };
        self.sums.add_kept(pages, found, ns, ROBUST_KEEP);
        let calls = self.sums.calls();
        if calls < READY || !calls.is_multiple_of(64) {
            return false;
        }
        let fit = self.sums.fit();
        if fit.walk < WALK_LEAST {
            // The calls do not tell what a page costs: the gap of before, the parts of before
            // (a clip from a fit not believed would let anything in).
            self.kept += 1;
        } else {
            self.fit = fit;
            self.gap = fit.gap(LONGEST);
        }
        true
    }

    /// At a refit: the plain fit's gap beside this one's.
    fn compare(&mut self, plain: usize) {
        if self.gap == usize::MAX || plain == usize::MAX {
            return;
        }
        self.refits += 1;
        if plain.max(1) > 2 * self.gap.max(1) || self.gap.max(1) > 2 * plain.max(1) {
            self.apart += 1;
        }
    }
}

static ROBUST_FIT: Mutex<Robust> = Mutex::new(Robust::new());
/// The robust gap (`usize::MAX`: none yet).
static ROBUST_GAP: AtomicUsize = AtomicUsize::new(usize::MAX);

/// For the line: the robust fit's part (empty with the switch off).
fn robust_text() -> String {
    let mode = ROBUST.get();
    if mode == 0 {
        return String::new();
    }
    let r = ROBUST_FIT.lock().unwrap_or_else(|e| e.into_inner());
    format!(
        "; robust fit (DILIH_ASK_FIT_ROBUST={}): {:.1} us a call, {:.3} us a page walked, {:.2} us a page reset, ranges up to {} KiB apart{}; {} calls'          times clipped, {} refits kept the gap of before (the walk's cost not told), the two gaps a factor of two apart at {} of {} refits",
        if mode == 1 { "1" } else { "verify" },
        r.fit.call / 1e3,
        r.fit.walk / 1e3,
        r.fit.reset / 1e3,
        if r.gap == usize::MAX { 0 } else { r.gap * 64 },
        if mode == 1 { " (used)" } else { " (not used)" },
        r.clipped,
        r.kept,
        r.apart,
        r.refits,
    )
}

/// One call that answered: `pages` walked, `found` written, `ns`.
pub(crate) fn sample(pages: u64, found: u64, ns: u64) {
    if ROBUST.get() != 0 {
        let mut r = ROBUST_FIT.lock().unwrap_or_else(|e| e.into_inner());
        if r.add(pages, found, ns) {
            ROBUST_GAP.store(r.gap, Relaxed);
            r.compare(GAP.load(Relaxed));
        }
    }
    let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    sums.add(pages, found, ns);
    let calls = sums.calls();
    if calls < READY || !calls.is_multiple_of(64) {
        return;
    }
    let fit = sums.fit();
    drop(sums);
    let gap = fit.gap(LONGEST);
    GAP.store(gap, Relaxed);
    tell(fit, gap, calls);
}

/// The fit at info every 5 s or so.
fn tell(fit: Fit, gap: usize, calls: u64) {
    static TOLD: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if told.is_some_and(|at| now.saturating_duration_since(at).as_secs() < 5) {
        return;
    }
    *told = Some(now);
    drop(told);
    tracing::info!(
        "write-watch cost: {:.1} us a call, {:.3} us a 64 KiB page walked, {:.2} us a 4 KiB page reset, {:.3} written pages per page walked; \
         ranges up to {} KiB apart asked together ({calls} calls fitted; DILIH_ASK_COST {}){}",
        fit.call / 1e3,
        fit.walk / 1e3,
        fit.reset / 1e3,
        fit.found_per_page,
        gap * 64,
        if on() { "on" } else { "off" },
        robust_text(),
    );
}

/// The gap to ask over, in 64 KiB pages: the fit's when on and ready, else
/// `fixed`.
pub(crate) fn gap(fixed: usize) -> usize {
    if !on() {
        return fixed;
    }
    // (`DILIH_ASK_FIT_ROBUST=1`) The robust fit's gap, once it has one.
    if ROBUST.get() == 1 {
        match ROBUST_GAP.load(Relaxed) {
            usize::MAX => {}
            gap => return gap,
        }
    }
    match GAP.load(Relaxed) {
        usize::MAX => fixed,
        gap => gap,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fit_recovers_the_three_parts() {
        let mut sums = Sums::new();
        // 30 us a call, 0.2 us a page walked, 1.5 us a page reset.
        for i in 0..4000u64 {
            let pages = 1 + (i * 37) % 300;
            let found = (i * 13) % 50;
            sums.add(pages, found, 30_000 + 200 * pages + 1_500 * found);
        }
        let fit = sums.fit();
        assert!((fit.call - 30_000.0).abs() < 50.0, "{fit:?}");
        assert!((fit.walk - 200.0).abs() < 1.0, "{fit:?}");
        assert!((fit.reset - 1_500.0).abs() < 2.0, "{fit:?}");
    }

    #[test]
    fn too_few_calls_give_the_start() {
        let mut sums = Sums::new();
        for _ in 0..READY - 1 {
            sums.add(10, 1, 50_000);
        }
        assert_eq!(sums.fit(), START);
    }

    #[test]
    fn calls_that_found_nothing_fit_the_call_and_the_walk() {
        let mut sums = Sums::new();
        for i in 0..2000u64 {
            let pages = 1 + (i * 17) % 200;
            sums.add(pages, 0, 20_000 + 300 * pages);
        }
        let fit = sums.fit();
        assert!((fit.call - 20_000.0).abs() < 50.0, "{fit:?}");
        assert!((fit.walk - 300.0).abs() < 1.0, "{fit:?}");
        assert_eq!(fit.reset, START.reset);
        assert_eq!(fit.found_per_page, 0.0);
    }

    #[test]
    fn calls_all_alike_give_their_mean_as_the_call() {
        let mut sums = Sums::new();
        for _ in 0..1000 {
            sums.add(4, 0, 60_000);
        }
        let fit = sums.fit();
        assert!((fit.call - 60_000.0).abs() < 1.0, "{fit:?}");
    }

    #[test]
    fn the_fit_is_held_to_its_bounds() {
        let mut sums = Sums::new();
        // Negative walk (dearer for smaller ranges): held at 0.
        for i in 0..2000u64 {
            let pages = 1 + (i * 17) % 200;
            sums.add(pages, 0, 200_000u64.saturating_sub(500 * pages));
        }
        let fit = sums.fit();
        assert_eq!(fit.walk, 0.0, "{fit:?}");
        assert!(fit.call >= CALL_RANGE.0 && fit.call <= CALL_RANGE.1);
    }

    #[test]
    fn the_gap_is_where_walking_costs_a_call() {
        // 40 us a call; 0.1 us a page walked plus 1.4 us * 0.02 written: 312 pages.
        let fit = Fit { call: 40_000.0, walk: 100.0, reset: 1_400.0, found_per_page: 0.02 };
        assert_eq!(fit.gap(10_000), 312);
        assert_eq!(fit.gap(128), 128);
        let dear = Fit { call: 1_000.0, walk: 5_000.0, reset: 0.0, found_per_page: 0.0 };
        assert_eq!(dear.gap(128), 0);
        let free = Fit { call: 1_000.0, walk: 0.0, reset: 0.0, found_per_page: 0.0 };
        assert_eq!(free.gap(128), 128);
        // Written memory between the ranges makes the gap much shorter.
        let written = Fit { found_per_page: 1.0, ..fit };
        assert!(written.gap(10_000) < fit.gap(10_000) / 10);
    }

    /// Calls as AO146's quiet seconds fit them: 1.5 us a call, 0.06 us a page, 0.3 us a reset.
    fn quiet(i: u64) -> (u64, u64, u64) {
        let pages = 1 + (i * 37) % 300;
        let found = (i * 13) % 20;
        (pages, found, 1_500 + 60 * pages + 300 * found)
    }

    #[test]
    fn the_robust_switch_reads_0_1_and_verify() {
        assert_eq!(robust_mode(None), 1);
        assert_eq!(robust_mode(Some("0")), 0);
        assert_eq!(robust_mode(Some(" 1 ")), 1);
        assert_eq!(robust_mode(Some("verify")), 2);
        assert_eq!(robust_mode(Some("2")), 0);
    }

    #[test]
    fn the_robust_fit_agrees_with_the_plain_one_on_quiet_calls() {
        let (mut plain, mut robust) = (Sums::new(), Robust::new());
        for i in 0..40_000u64 {
            let (pages, found, ns) = quiet(i);
            plain.add(pages, found, ns);
            robust.add(pages, found, ns);
        }
        let fit = plain.fit();
        assert!((robust.fit.call - fit.call).abs() < 100.0 && (robust.fit.walk - fit.walk).abs() < 2.0, "{:?} {fit:?}", robust.fit);
        assert_eq!(robust.gap, fit.gap(LONGEST));
        assert_eq!(robust.clipped, 0);
        assert_eq!(robust.kept, 0);
    }

    #[test]
    fn calls_that_stood_behind_a_lock_open_the_plain_gap_and_not_the_robust_one() {
        let (mut plain, mut robust) = (Sums::new(), Robust::new());
        for i in 0..40_000u64 {
            let (pages, found, ns) = quiet(i);
            plain.add(pages, found, ns);
            robust.add(pages, found, ns);
        }
        let before = robust.gap;
        // Then one call in 41 stands up to 5 ms (the address space's lock), as under load.
        let mut widest = 0;
        for i in 0..40_000u64 {
            let (pages, found, mut ns) = quiet(i);
            if i % 41 == 0 {
                ns += 5_000_000 / (1 + pages / 8);
            }
            plain.add(pages, found, ns);
            robust.add(pages, found, ns);
            if i % 64 == 0 {
                widest = widest.max(plain.fit().gap(LONGEST));
                assert!(robust.gap <= 2 * before + 1, "robust gap {} at call {i} (before {before})", robust.gap);
            }
        }
        // The plain fit puts the stands on the call and loses the walk: its gap goes to the cap.
        assert_eq!(widest, LONGEST, "the plain fit's widest gap");
        assert!(robust.clipped > 0);
    }

    #[test]
    fn a_walk_the_calls_cannot_tell_keeps_the_gap_of_before() {
        let mut robust = Robust::new();
        for i in 0..20_000u64 {
            let (pages, found, ns) = quiet(i);
            robust.add(pages, found, ns);
        }
        let (gap, fit) = (robust.gap, robust.fit);
        // Then (the earlier calls forgotten) dearer for smaller ranges: the walk fits
        // negative, held at 0.
        robust.sums = Sums::new();
        for i in 0..200_000u64 {
            let pages = 1 + (i * 17) % 200;
            robust.add(pages, 0, 20_000u64.saturating_sub(60 * pages));
        }
        assert!(robust.kept > 0);
        assert_eq!(robust.gap, gap);
        assert_eq!(robust.fit, fit);
    }

    #[test]
    fn calls_that_really_cost_more_move_the_robust_fit() {
        let mut robust = Robust::new();
        for i in 0..20_000u64 {
            let (pages, found, ns) = quiet(i);
            robust.add(pages, found, ns);
        }
        // Every call ten times dearer from now on (not a few of them): the clip rises with
        // the fit, refit by refit.
        for i in 0..400_000u64 {
            let (pages, found, ns) = quiet(i);
            robust.add(pages, found, ns * 10);
        }
        assert!((robust.fit.call - 15_000.0).abs() < 1_500.0, "{:?}", robust.fit);
        assert!((robust.fit.walk - 600.0).abs() < 60.0, "{:?}", robust.fit);
    }

    #[test]
    fn gaps_a_factor_of_two_apart_are_counted() {
        let mut robust = Robust::new();
        robust.compare(100);
        assert_eq!((robust.refits, robust.apart), (0, 0));
        robust.gap = 20;
        robust.compare(30);
        robust.compare(41);
        robust.compare(9);
        robust.compare(usize::MAX);
        assert_eq!((robust.refits, robust.apart), (3, 2));
    }

    #[test]
    fn elimination_solves_and_refuses_singular_systems() {
        let x = solve([[2.0, 1.0], [1.0, 3.0]], [5.0, 10.0]).unwrap();
        assert!((x[0] - 1.0).abs() < 1e-12 && (x[1] - 3.0).abs() < 1e-12, "{x:?}");
        // Needs a row swap (zero first pivot).
        let x = solve([[0.0, 1.0], [1.0, 0.0]], [2.0, 3.0]).unwrap();
        assert_eq!(x, [3.0, 2.0]);
        assert!(solve([[1.0, 2.0], [2.0, 4.0]], [1.0, 2.0]).is_none());
        assert!(solve([[0.0; 3]; 3], [0.0; 3]).is_none());
    }
}
