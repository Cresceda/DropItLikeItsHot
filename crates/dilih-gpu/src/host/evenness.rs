//! How evenly frames come out: an `evenness:` line at info every 5 s, in
//! every build.
//!
//! The frame-rate line gives the average; a run with a good average can
//! still stutter, frames alternating short and long, or stopping for a few
//! hundred milliseconds now and then. So every Present call is stamped, and
//! of the intervals between them the line gives:
//!
//! * the mean, median, 95th and 99th percentile and longest interval;
//! * *uneven*: the share of frames whose interval is 10 ms or more off the
//!   one before (33, 33, 33 ms is even; 20, 46, 20, 46 is not, at the same
//!   mean), and the mean change between neighbours;
//! * *hitches*: intervals over twice the median and over 50 ms, with when
//!   they ended (seconds since the first present), to line up with the log.
//!
//! Present calls are not images on the screen. After each call the swap
//! chain's `GetFrameStatistics` names the last present shown, the refresh
//! it was first shown at, and a refresh with the performance counter at it.
//! From two such samples: new images shown, refreshes that showed no new
//! image, presents replaced before they were shown (*dropped*; not counted
//! when presents may tear, where such a present tears instead), the longest
//! any image stayed, and the refresh period. Where DXGI does not answer (a
//! window the compositor draws, on some drivers) the line says so.
//!
//! Cost: a clock read and one DXGI query per present, and one line in 5 s.

use std::time::{Duration, Instant};

/// How often a line is logged.
const EVERY: Duration = Duration::from_secs(5);
/// An interval this far off the one before makes a frame uneven.
const UNEVEN_MS: f32 = 10.0;
/// A hitch: an interval over this many medians and over [`HITCH_MS`].
const HITCH_MEDIANS: f32 = 2.0;
const HITCH_MS: f32 = 50.0;
/// Hitches named on a line at most.
const NAMED: usize = 8;

/// What `GetFrameStatistics` said after a present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Screen {
    /// The number of the last present shown, among the swap chain's.
    pub present: u32,
    /// The refresh it was first shown at.
    pub present_refresh: u32,
    /// A refresh, and the performance counter at it.
    pub sync_refresh: u32,
    pub sync_qpc: i64,
}

/// The intervals and screen samples of the 5 s being counted.
#[derive(Default)]
struct Window {
    began: Option<Instant>,
    /// Each interval (ms) and when it ended (s since the first present).
    intervals: Vec<(f32, f64)>,
    uneven: u32,
    change_sum: f64,
    changes: u32,
    /// Samples with a new present on screen, refreshes that showed nothing
    /// new, presents dropped, the most refreshes one image stayed.
    images: u32,
    idle: u32,
    dropped: u32,
    longest_refreshes: u32,
    /// Counter ticks over refreshes, for the refresh period.
    ticks: i64,
    refreshes: u32,
}

/// The meter of one swap chain.
pub(super) struct Evenness {
    qpc_hz: f64,
    first: Option<Instant>,
    last: Option<Instant>,
    last_interval: Option<f32>,
    last_screen: Option<Screen>,
    window: Window,
}

impl Evenness {
    /// With the performance counter's ticks a second.
    pub(super) fn new(qpc_hz: i64) -> Evenness {
        Evenness {
            qpc_hz: qpc_hz.max(1) as f64,
            first: None,
            last: None,
            last_interval: None,
            last_screen: None,
            window: Window::default(),
        }
    }

    /// A present called at `at`; `screen` what DXGI said after it,
    /// `tearing` whether it may tear. The line, when 5 s are up.
    pub(super) fn present(&mut self, at: Instant, screen: Option<Screen>, tearing: bool) -> Option<String> {
        let first = *self.first.get_or_insert(at);
        let w = &mut self.window;
        let began = *w.began.get_or_insert(at);
        if let Some(last) = self.last.replace(at) {
            let ms = at.saturating_duration_since(last).as_secs_f32() * 1e3;
            w.intervals.push((ms, at.saturating_duration_since(first).as_secs_f64()));
            if let Some(before) = self.last_interval.replace(ms) {
                let change = (ms - before).abs();
                w.uneven += u32::from(change >= UNEVEN_MS);
                w.change_sum += f64::from(change);
                w.changes += 1;
            }
        }
        if let Some(now) = screen.filter(|s| s.sync_qpc != 0) {
            if let Some(before) = self.last_screen {
                // (Differences, wrapping; one that is huge means DXGI started over.)
                let fair = |n: u32| n < 1 << 20;
                let refreshes = now.sync_refresh.wrapping_sub(before.sync_refresh);
                if refreshes > 0 && fair(refreshes) {
                    w.ticks += now.sync_qpc - before.sync_qpc;
                    w.refreshes += refreshes;
                }
                let presents = now.present.wrapping_sub(before.present);
                let spanned = now.present_refresh.wrapping_sub(before.present_refresh);
                if presents > 0 && fair(presents) && fair(spanned) {
                    w.images += presents.min(spanned.max(1));
                    w.idle += spanned.saturating_sub(presents);
                    if !tearing {
                        w.dropped += presents.saturating_sub(spanned);
                    }
                    w.longest_refreshes = w.longest_refreshes.max(spanned.div_ceil(presents));
                }
            }
            self.last_screen = Some(now);
        }
        if at.saturating_duration_since(began) < EVERY {
            return None;
        }
        let w = std::mem::take(&mut self.window);
        Some(line(&w, at.saturating_duration_since(began).as_secs_f64(), self.qpc_hz))
    }
}

/// The `q` quantile of `sorted` (nearest rank).
fn quantile(sorted: &[f32], q: f64) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn line(w: &Window, secs: f64, qpc_hz: f64) -> String {
    let mut sorted: Vec<f32> = w.intervals.iter().map(|&(ms, _)| ms).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    let n = sorted.len();
    let mean = if n == 0 { 0.0 } else { sorted.iter().map(|&v| f64::from(v)).sum::<f64>() / n as f64 };
    let median = quantile(&sorted, 0.5);
    let mut hitches = 0;
    let mut named = Vec::new();
    for &(ms, at) in &w.intervals {
        if ms > HITCH_MS && ms > HITCH_MEDIANS * median {
            hitches += 1;
            if named.len() < NAMED {
                named.push(format!("{at:.2}s:{ms:.0}ms"));
            }
        }
    }
    let uneven = if w.changes == 0 { 0.0 } else { 100.0 * f64::from(w.uneven) / f64::from(w.changes) };
    let change = if w.changes == 0 { 0.0 } else { w.change_sum / f64::from(w.changes) };
    let screen = if w.refreshes > 0 {
        let period = w.ticks as f64 / qpc_hz * 1e3 / f64::from(w.refreshes);
        format!(
            "screen: {} new images, {} refreshes without one, {} dropped, longest on screen {:.1} ms, refresh {period:.2} ms",
            w.images,
            w.idle,
            w.dropped,
            f64::from(w.longest_refreshes) * period
        )
    } else {
        "screen: DXGI gave no frame statistics".to_owned()
    };
    format!(
        "evenness: {n} intervals in {secs:.1} s, mean {mean:.1} ms, median {median:.1}, p95 {:.1}, p99 {:.1}, longest {:.1}; \
         uneven {uneven:.0}% (10 ms or more off the one before), mean change {change:.1} ms; hitches {hitches}{}; {screen}",
        quantile(&sorted, 0.95),
        quantile(&sorted, 0.99),
        sorted.last().copied().unwrap_or(0.0),
        if named.is_empty() { String::new() } else { format!(" ({})", named.join(", ")) },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Presents `intervals` ms apart; the lines logged.
    fn feed(meter: &mut Evenness, intervals: impl IntoIterator<Item = f64>) -> Vec<String> {
        let mut at = Instant::now();
        let mut lines: Vec<String> = meter.present(at, None, false).into_iter().collect();
        for ms in intervals {
            at += Duration::from_secs_f64(ms / 1e3);
            lines.extend(meter.present(at, None, false));
        }
        lines
    }

    fn after<'a>(line: &'a str, label: &str) -> &'a str {
        let rest = &line[line.find(label).unwrap_or_else(|| panic!("no {label:?} in {line}")) + label.len()..];
        rest.split([' ', ',', ';', '%']).next().unwrap()
    }

    #[test]
    fn even_frames_are_even() {
        let lines = feed(&mut Evenness::new(10_000_000), std::iter::repeat_n(33.3, 160));
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(after(&lines[0], "uneven "), "0");
        assert_eq!(after(&lines[0], "hitches "), "0");
        assert!(lines[0].contains("DXGI gave no frame statistics"));
    }

    #[test]
    fn alternating_frames_are_all_uneven() {
        let lines = feed(&mut Evenness::new(10_000_000), (0..200).map(|i| if i % 2 == 0 { 20.0 } else { 46.0 }));
        assert_eq!(after(&lines[0], "uneven "), "100");
        assert_eq!(after(&lines[0], "mean change "), "26.0");
        assert_eq!(after(&lines[0], "p95 "), "46.0");
    }

    #[test]
    fn a_long_interval_is_a_hitch_and_named() {
        let mut intervals = vec![16.7; 100];
        intervals.push(200.0);
        intervals.extend([16.7; 250]);
        let lines = feed(&mut Evenness::new(10_000_000), intervals);
        assert_eq!(after(&lines[0], "hitches "), "1");
        assert!(lines[0].contains(":200ms)"), "{}", lines[0]);
        assert_eq!(after(&lines[0], "longest "), "200.0");
        // Twice a slow median but under 50 ms: no hitch.
        let mut intervals = vec![22.0; 100];
        intervals.push(48.0);
        intervals.extend([22.0; 200]);
        let lines = feed(&mut Evenness::new(10_000_000), intervals);
        assert_eq!(after(&lines[0], "hitches "), "0");
    }

    #[test]
    fn quantiles_take_the_nearest_rank() {
        let sorted: Vec<f32> = (1..=100).map(|v| v as f32).collect();
        assert_eq!(quantile(&sorted, 0.5), 50.0);
        assert_eq!(quantile(&sorted, 0.95), 95.0);
        assert_eq!(quantile(&sorted, 1.0), 100.0);
        assert_eq!(quantile(&[], 0.5), 0.0);
        assert_eq!(quantile(&[7.0], 0.99), 7.0);
    }

    #[test]
    fn screen_samples_give_images_idle_refreshes_drops_and_the_period() {
        // A 60 Hz screen, a million ticks a second. First two presents a
        // refresh (one of each pair dropped), then one every three refreshes.
        let hz = 1_000_000i64;
        let mut meter = Evenness::new(hz);
        let start = Instant::now();
        let (mut present, mut refresh) = (0u32, 500u32);
        let mut line = None;
        for i in 0..400u32 {
            if i < 20 {
                present += 2;
                refresh += 1;
            } else {
                present += 1;
                refresh += 3;
            }
            let screen = Screen { present, present_refresh: refresh, sync_refresh: refresh, sync_qpc: i64::from(refresh) * hz / 60 };
            let at = start + Duration::from_millis(u64::from(16 * i));
            line = line.or(meter.present(at, Some(screen), false));
        }
        let line = line.expect("a line in 6.4 s");
        assert_eq!(after(&line, "refresh "), "16.67");
        assert!(line.contains(" 19 dropped"), "{line}");
        assert!(line.contains("longest on screen 50.0 ms"), "{line}");
        // Each sample of one present in three refreshes: two without a new image.
        let idle: u32 = line.split("new images, ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
        assert!(idle >= 2 * 280, "{line}");
        // With tearing nothing is counted as dropped.
        let mut meter = Evenness::new(hz);
        let mut line = None;
        let (mut present, mut refresh) = (0u32, 500u32);
        for i in 0..400u32 {
            present += 2;
            refresh += 1;
            let screen = Screen { present, present_refresh: refresh, sync_refresh: refresh, sync_qpc: i64::from(refresh) * hz / 60 };
            line = line.or(meter.present(start + Duration::from_millis(u64::from(16 * i)), Some(screen), true));
        }
        assert!(line.unwrap().contains(" 0 dropped"));
    }
}
