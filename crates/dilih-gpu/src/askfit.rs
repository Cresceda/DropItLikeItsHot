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
        let x = [1.0, pages as f64, found as f64];
        let t = ns as f64;
        for i in 0..3 {
            self.xt[i] = self.xt[i] * KEEP + x[i] * t;
            for j in 0..3 {
                self.xx[i][j] = self.xx[i][j] * KEEP + x[i] * x[j];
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

/// One call that answered: `pages` walked, `found` written, `ns`.
pub(crate) fn sample(pages: u64, found: u64, ns: u64) {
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
         ranges up to {} KiB apart asked together ({calls} calls fitted; DILIH_ASK_COST {})",
        fit.call / 1e3,
        fit.walk / 1e3,
        fit.reset / 1e3,
        fit.found_per_page,
        gap * 64,
        if on() { "on" } else { "off" },
    );
}

/// The gap to ask over, in 64 KiB pages: the fit's when on and ready, else
/// `fixed`.
pub(crate) fn gap(fixed: usize) -> usize {
    if !on() {
        return fixed;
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
