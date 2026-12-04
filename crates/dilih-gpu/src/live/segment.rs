//! A segment of the run between two changes of the live switches: its frame
//! times, and the frame-rate line's seconds that lie wholly in it.

use std::time::{Duration, Instant};

/// At most this many frame times are kept for one segment (a long one keeps
/// its first ones).
const MOST_FRAMES: usize = 1 << 20;

/// One second of the frame-rate line, per frame (`super::second`).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Window {
    pub frames: f64,
    pub preparing: f64,
    pub copies: f64,
    pub draws: f64,
    /// Processor time of all threads in the second (not per frame), ms.
    pub cpu_ms: Option<f64>,
    /// The submitting thread's (frames, work, stands), per frame.
    pub submit: Option<(f64, f64, f64)>,
}

/// Sums over the seconds counted.
#[derive(Clone, Copy, Debug, Default)]
struct Sums {
    windows: u32,
    frames: f64,
    preparing: f64,
    copies: f64,
    draws: f64,
    cpu_frames: f64,
    cpu_ms: f64,
    submit_frames: f64,
    busy: f64,
    stood: f64,
}

pub(super) struct Segment {
    number: u64,
    began: Instant,
    /// Frames and seconds before this are left out (the settling).
    measured_from: Instant,
    settle: Duration,
    last: Instant,
    frames: Vec<f32>,
    sums: Sums,
}

/// The frame times' figures, ms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Frames {
    pub count: usize,
    pub mean: f64,
    pub median: f64,
    pub p90: f64,
    pub p99: f64,
    pub worst: f64,
    /// Frames over 50 ms: the owner's long-frame line since 2026-12-04.
    pub over50: usize,
    pub over100: usize,
    pub over200: usize,
    /// Their sum, s.
    pub seconds: f64,
}

/// A segment, ended.
#[derive(Clone, Copy, Debug)]
pub(super) struct Report {
    pub number: u64,
    pub seconds: f64,
    pub settle: f64,
    pub frames: Frames,
    pub windows: u32,
    /// Per frame, over the seconds counted: preparing, copies, draws,
    /// processor time of all threads, the submitting thread's work and stands.
    pub preparing: Option<f64>,
    pub copies: Option<f64>,
    pub draws: Option<f64>,
    pub cpu: Option<f64>,
    pub busy: Option<f64>,
    pub stood: Option<f64>,
}

impl Segment {
    pub(super) fn new(number: u64, now: Instant, settle: Duration) -> Self {
        Segment {
            number,
            began: now,
            measured_from: now + settle,
            settle,
            last: now,
            frames: Vec::new(),
            sums: Sums::default(),
        }
    }

    /// A frame ended at `now`: counted if it began after the settling.
    pub(super) fn frame(&mut self, now: Instant) {
        if self.last >= self.measured_from && self.frames.len() < MOST_FRAMES {
            self.frames.push((now - self.last).as_secs_f32() * 1000.0);
        }
        self.last = now;
    }

    /// The frame-rate line's second that began at `began` ended: counted if
    /// it lies wholly in the segment, after the settling.
    pub(super) fn window(&mut self, began: Instant, w: Window) {
        if began < self.measured_from || w.frames <= 0.0 {
            return;
        }
        let s = &mut self.sums;
        s.windows += 1;
        s.frames += w.frames;
        s.preparing += w.preparing * w.frames;
        s.copies += w.copies * w.frames;
        s.draws += w.draws * w.frames;
        if let Some(cpu) = w.cpu_ms {
            s.cpu_frames += w.frames;
            s.cpu_ms += cpu;
        }
        if let Some((frames, busy, stood)) = w.submit.filter(|s| s.0 > 0.0) {
            s.submit_frames += frames;
            s.busy += busy * frames;
            s.stood += stood * frames;
        }
    }

    /// Ends the segment at `now`.
    pub(super) fn close(&mut self, now: Instant) -> Report {
        let s = self.sums;
        let per = |sum: f64, frames: f64| (frames > 0.0).then(|| sum / frames);
        Report {
            number: self.number,
            seconds: (now - self.began).as_secs_f64(),
            settle: self.settle.as_secs_f64(),
            frames: summarize(&mut self.frames),
            windows: s.windows,
            preparing: per(s.preparing, s.frames),
            copies: per(s.copies, s.frames),
            draws: per(s.draws, s.frames),
            cpu: per(s.cpu_ms, s.cpu_frames),
            busy: per(s.busy, s.submit_frames),
            stood: per(s.stood, s.submit_frames),
        }
    }
}

/// The frame at fraction `q` of the sorted `ms` (nearest rank).
fn rank(sorted: &[f32], q: f64) -> f64 {
    let n = sorted.len();
    let at = ((q * n as f64).ceil() as usize).clamp(1, n) - 1;
    f64::from(sorted[at])
}

/// The figures of frame times `ms` (sorted here).
pub(super) fn summarize(ms: &mut [f32]) -> Frames {
    if ms.is_empty() {
        return Frames::default();
    }
    ms.sort_by(f32::total_cmp);
    let sum: f64 = ms.iter().map(|&m| f64::from(m)).sum();
    Frames {
        count: ms.len(),
        mean: sum / ms.len() as f64,
        median: rank(ms, 0.5),
        p90: rank(ms, 0.9),
        p99: rank(ms, 0.99),
        worst: f64::from(ms[ms.len() - 1]),
        over50: ms.iter().filter(|&&m| m > 50.0).count(),
        over100: ms.iter().filter(|&&m| m > 100.0).count(),
        over200: ms.iter().filter(|&&m| m > 200.0).count(),
        seconds: sum / 1000.0,
    }
}

/// `value` to one decimal, `-` when not known.
fn opt(value: Option<f64>) -> String {
    value.map_or_else(|| "-".into(), |v| format!("{v:.1}"))
}

/// The segment's line: `live segment N LABEL [NAME=value ...]: key value, ...`.
pub(super) fn line(r: &Report, label: &str, values: &str) -> String {
    let f = &r.frames;
    format!(
        "live segment {} {} [{}]: secs {:.1}, measured {:.1}, frames {}, mean {:.1}, median {:.1}, p90 {:.1}, p99 {:.1}, \
         worst {:.1}, over50 {}, over100 {}, over200 {}, busy {}, stood {}, preparing {}, copies {}, cpu {}, draws {}, windows {} \
         (frame ms; busy to draws per frame over the frame-rate line's seconds wholly in the segment; the first {:.1} s left out)",
        r.number,
        if label.is_empty() { "-" } else { label },
        values,
        r.seconds,
        f.seconds,
        f.count,
        f.mean,
        f.median,
        f.p90,
        f.p99,
        f.worst,
        f.over50,
        f.over100,
        f.over200,
        opt(r.busy),
        opt(r.stood),
        opt(r.preparing),
        opt(r.copies),
        opt(r.cpu),
        r.draws.map_or_else(|| "-".into(), |d| format!("{d:.0}")),
        r.windows,
        r.settle
    )
}
