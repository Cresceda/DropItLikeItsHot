//! The GPU profiler's table (`LARP_GPU_PROF=1`, off by default): where the
//! card's time goes, by pipeline and kind of work, ranked.
//!
//! The timing is the card's time sums (`crate::cardzones`, as with
//! `LARP_CARD_TIMES`): a timestamp on the host list wherever its work
//! becomes another kind, read back when the list has run, nothing waited
//! for. With the profiler a draw's stretch is named by its pipeline and its
//! targets (size and formats), a dispatch's by its pipeline (with the
//! groups it ran and the first one's dimensions), pipelines that trace rays
//! or run a replacement's code are tagged, and the title's copies and
//! clears of targets have stretches of their own. Every ten seconds the
//! log gets a header line (the window, the time timed against the frame's,
//! the totals by kind) and the heaviest rows, one a line, tab-separated
//! for `xcl-harness/gpuprof_report.py`.

use std::sync::Mutex;
use std::time::Instant;

/// The rows logged a window: the rest are in the kind totals only.
const ROWS: usize = 300;

/// What the profiler's window is: ten seconds.
const WINDOW_S: f64 = 10.0;

/// At each report of the card's time: the seconds since the last window
/// ended when they are [`WINDOW_S`] or more (a new window begins), else
/// `None`. The first call begins the first window.
pub(crate) fn window() -> Option<f64> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let Some(then) = *last else {
        *last = Some(now);
        return None;
    };
    let secs = now.duration_since(then).as_secs_f64();
    // A little short of ten: the reports come every five seconds and not to the millisecond.
    (secs >= WINDOW_S - 0.5).then(|| {
        *last = Some(now);
        secs
    })
}

/// One kind of work's time in a window, per frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub(crate) name: String,
    pub(crate) ms: f64,
    pub(crate) stretches: f64,
    pub(crate) calls: f64,
    pub(crate) longest: f64,
    pub(crate) groups: f64,
    pub(crate) dims: [u32; 3],
}

impl Row {
    /// The row of `sum`, over `frames`, its ticks in milliseconds by `ms`.
    pub(crate) fn of(name: String, sum: &crate::cardzones::Sum, frames: f64, ms: impl Fn(u64) -> f64) -> Self {
        Row {
            name,
            ms: ms(sum.ticks) / frames,
            stretches: sum.stretches as f64 / frames,
            calls: sum.calls as f64 / frames,
            longest: ms(sum.longest),
            groups: sum.groups as f64 / frames,
            dims: sum.dims,
        }
    }
}

/// The kind of work a stretch's name says it is.
pub(crate) fn kind(name: &str) -> &'static str {
    let traces = name.contains("[traces]");
    if name.starts_with("draws") {
        if traces { "raster, traces rays" } else { "raster" }
    } else if name.starts_with("dispatches") {
        if traces { "compute, traces rays" } else { "compute" }
    } else if name.starts_with("layer: ray-tracing structure builds") || name.starts_with("layer: position copies for the builds")
    {
        "ray-tracing structure builds"
    } else if name.starts_with("layer: DLSS") || name.starts_with("layer: upscaler") {
        "upscaler (DLSS, Ray Reconstruction, FSR)"
    } else if name.starts_with("copies and clears") {
        "copies and clears (the title's)"
    } else if name.starts_with("list start") {
        "list start (before a draw or dispatch)"
    } else if name.starts_with("layer: ") {
        "layer, other"
    } else {
        "other"
    }
}

/// The table's lines: a header, a line per kind, the heaviest [`ROWS`]
/// rows (`rows` sorted heaviest first). `between`: the time a frame on the
/// queues between their lists (no timestamp covers it: idle, or lists
/// that take none); `full`: marks a frame not taken, their list full.
pub(crate) fn lines(frames: f64, secs: f64, rows: &mut [Row], between: f64, full: f64) -> Vec<String> {
    rows.sort_by(|a, b| b.ms.total_cmp(&a.ms).then_with(|| a.name.cmp(&b.name)));
    let timed: f64 = rows.iter().map(|r| r.ms).sum();
    let frame = secs * 1e3 / frames.max(1.0);
    let pct = |ms: f64| if timed > 0.0 { ms * 100.0 / timed } else { 0.0 };
    let mut kinds: Vec<(&'static str, f64, f64)> = Vec::new();
    for r in rows.iter() {
        let k = kind(&r.name);
        match kinds.iter_mut().find(|(n, ..)| *n == k) {
            Some(e) => (e.1, e.2) = (e.1 + r.ms, e.2 + r.calls),
            None => kinds.push((k, r.ms, r.calls)),
        }
    }
    kinds.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut out = vec![format!(
        "gpuprof window: {secs:.1} s, {frames:.0} frames, {frame:.2} ms a frame by the clock; timed {timed:.2} ms a frame \
         ({:.0}% of the frame) in {} kinds of work, between lists {between:.2} ms (idle, or lists without timestamps), \
         {full:.1} marks not taken (list full)",
        if frame > 0.0 { timed * 100.0 / frame } else { 0.0 },
        rows.len(),
    )];
    out.extend(kinds.iter().map(|(k, ms, calls)| format!("gpuprof kind\t{ms:.4}\t{:.2}\t{calls:.1}\t{k}", pct(*ms))));
    out.extend(rows.iter().take(ROWS).enumerate().map(|(i, r)| {
        format!(
            "gpuprof row\t{}\t{:.4}\t{:.2}\t{:.2}\t{:.1}\t{:.3}\t{}x{}x{}\t{:.0}\t{}\t{}",
            i + 1,
            r.ms,
            pct(r.ms),
            r.stretches,
            r.calls,
            r.longest,
            r.dims[0],
            r.dims[1],
            r.dims[2],
            r.groups,
            kind(&r.name),
            r.name
        )
    }));
    out
}

/// Logs a window's table ([`lines`]).
pub(crate) fn log(frames: f64, secs: f64, mut rows: Vec<Row>, between: f64, full: f64) {
    for line in lines(frames, secs, &mut rows, between, full) {
        tracing::info!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, ms: f64, calls: f64) -> Row {
        Row { name: name.to_owned(), ms, stretches: 1.0, calls, longest: ms, groups: 0.0, dims: [0; 3] }
    }

    #[test]
    fn kinds_by_name() {
        assert_eq!(kind("draws: vertex a + pixel b @ 1707x960 f10 d40"), "raster");
        assert_eq!(kind("draws: mesh a + pixel b [traces] @ 1707x960 f10"), "raster, traces rays");
        assert_eq!(kind("dispatches: compute a [traces] [replaced]"), "compute, traces rays");
        assert_eq!(kind("dispatches: compute a (compute queue)"), "compute");
        assert_eq!(kind("layer: ray-tracing structure builds"), "ray-tracing structure builds");
        assert_eq!(kind("layer: DLSS (Ray Reconstruction's guides and the evaluation)"), "upscaler (DLSS, Ray Reconstruction, FSR)");
        assert_eq!(kind("copies and clears (the title's)"), "copies and clears (the title's)");
        assert_eq!(kind("layer: preludes"), "layer, other");
        assert_eq!(kind("list start, before a draw or dispatch"), "list start (before a draw or dispatch)");
    }

    #[test]
    fn table_ranks_and_totals() {
        let mut rows = vec![
            row("dispatches: compute a", 1.0, 2.0),
            row("draws: vertex v + pixel p @ 10x10 f10", 3.0, 40.0),
            row("dispatches: compute b [traces]", 4.0, 1.0),
            row("draws: vertex v + pixel q @ 10x10 f10", 2.0, 10.0),
        ];
        // 100 frames in 2.5 s: 25 ms a frame; 10 ms timed is 40% of it.
        let out = lines(100.0, 2.5, &mut rows, 1.5, 0.0);
        assert!(out[0].starts_with("gpuprof window: 2.5 s, 100 frames, 25.00 ms a frame"), "{}", out[0]);
        assert!(out[0].contains("timed 10.00 ms a frame (40% of the frame) in 4 kinds"), "{}", out[0]);
        assert!(out[0].contains("between lists 1.50 ms"), "{}", out[0]);
        // Kinds, heaviest first: raster 5 ms (50%, 50 calls), traced compute 4, compute 1.
        assert_eq!(out[1], "gpuprof kind\t5.0000\t50.00\t50.0\traster");
        assert_eq!(out[2], "gpuprof kind\t4.0000\t40.00\t1.0\tcompute, traces rays");
        assert_eq!(out[3], "gpuprof kind\t1.0000\t10.00\t2.0\tcompute");
        // Rows ranked by time.
        let ranked: Vec<&str> = out[4..].iter().map(|l| l.rsplit('\t').next().unwrap()).collect();
        assert_eq!(
            ranked,
            [
                "dispatches: compute b [traces]",
                "draws: vertex v + pixel p @ 10x10 f10",
                "draws: vertex v + pixel q @ 10x10 f10",
                "dispatches: compute a"
            ]
        );
        assert!(out[4].starts_with("gpuprof row\t1\t4.0000\t40.00\t1.00\t1.0\t4.000\t0x0x0\t0\tcompute, traces rays\t"));
    }

    #[test]
    fn rows_are_capped() {
        let mut rows: Vec<Row> = (0..ROWS + 5).map(|i| row(&format!("dispatches: compute {i}"), 1.0, 1.0)).collect();
        let out = lines(1.0, 1.0, &mut rows, 0.0, 0.0);
        assert_eq!(out.iter().filter(|l| l.starts_with("gpuprof row")).count(), ROWS);
        // The kind total holds every row, logged or not.
        assert!(out[1].starts_with(&format!("gpuprof kind\t{:.4}\t100.00", (ROWS + 5) as f64)), "{}", out[1]);
    }
}
