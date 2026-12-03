//! `DILIH_FRAME_CSV=<path>` (any build, off by default): a CSV file with one
//! row per frame (from one present of the title's to the next).
//!
//! Columns: the frame's number, when it ended (seconds since the first row),
//! its length; the frame log's totals over it (`crate::framelog`: the
//! title's present and submit calls, submissions, preparing them, title
//! memory copies, texture refreshes, waiting for the card, copying back,
//! the card idle, pipeline waits, the title's frame waits and fence waits,
//! uploads) and draws; then each stage of [`super::stages::STAGES`] (ms,
//! inclusive of the spans inside it, summed over threads); then processor
//! time by thread group ([`super::threads`]), read once a second with
//! `GetThreadTimes` and written on the row of the frame that closed the
//! second as ms per frame over it (empty on the other rows: the system's
//! thread times move in steps of a clock tick, 15.6 ms, too coarse for a
//! single frame). Beside it, `<path>.threads.csv` has each thread's
//! processor time once a second.
//!
//! What it costs: at each present, some 60 atomic reads and a row handed to
//! a thread of ours, which formats and writes it (buffered); a span's start
//! and end read the clock.

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use super::stages::STAGES;
use super::threads::GROUPS;
use crate::framelog::T;

/// The frame log's totals in the row: column name, total, divisor (µs to
/// ms: 1000; counts: 1; bytes to MB: 1e6).
const TOTALS: &[(&str, T, f64)] = &[
    ("present_ms", T::PresentUs, 1e3),
    ("execute_ms", T::ExecuteUs, 1e3),
    ("submissions", T::Submissions, 1.0),
    ("preparing_ms", T::PrepareUs, 1e3),
    ("copies_ms", T::CopyUs, 1e3),
    ("copies_mb", T::CopyBytes, 1e6),
    ("textures_ms", T::RefreshUs, 1e3),
    ("gpu_wait_ms", T::CardWaitUs, 1e3),
    ("copy_back_ms", T::CopyBackUs, 1e3),
    ("copy_back_mb", T::CopyBackBytes, 1e6),
    ("card_idle_ms", T::CardIdleUs, 1e3),
    ("pipeline_wait_ms", T::PipelineWaitUs, 1e3),
    ("frame_wait_ms", T::PaceUs, 1e3),
    ("fence_wait_ms", T::FenceWaitUs, 1e3),
    ("uploads", T::Uploads, 1.0),
];

/// Columns before the totals: frame, t_s, frame_ms.
const LEAD: usize = 3;
/// The values a row carries (the processor columns are the writer's).
pub const VALUES: usize = TOTALS.len() + 1 + STAGES.len();

/// One frame's numbers: [`LEAD`] then [`TOTALS`], draws, [`STAGES`] (ms).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub frame: u64,
    pub at_s: f64,
    pub ms: f64,
    pub values: [f64; VALUES],
}

impl Row {
    /// A value of the row by its column name (for Tracy's plots).
    pub fn get(&self, column: &str) -> Option<f64> {
        if column == "frame_ms" {
            return Some(self.ms);
        }
        let i = TOTALS.iter().position(|t| t.0 == column).or_else(|| (column == "draws").then_some(TOTALS.len()))?;
        Some(self.values[i])
    }
}

/// `DILIH_FRAME_CSV`'s path, if set.
fn path() -> Option<&'static std::path::Path> {
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| std::env::var_os("DILIH_FRAME_CSV").filter(|v| !v.is_empty()).map(Into::into)).as_deref()
}

/// Whether the CSV is written. Read at every span: a flag after the first.
#[inline(always)]
pub fn on() -> bool {
    static ON: AtomicBool = AtomicBool::new(false);
    static READ: AtomicBool = AtomicBool::new(false);
    if READ.load(Relaxed) {
        return ON.load(Relaxed);
    }
    let on = path().is_some();
    ON.store(on, Relaxed);
    READ.store(true, Relaxed);
    on
}

/// A field as CSV has it: quoted when it holds a comma, a quote or a line
/// break.
pub fn field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// The header line (no line break).
pub fn header() -> String {
    let mut line = String::from("frame,t_s,frame_ms");
    for (name, ..) in TOTALS {
        line.push(',');
        line.push_str(name);
    }
    line.push_str(",draws");
    for stage in STAGES {
        line.push(',');
        line.push_str(&field(&format!("{stage} ms")));
    }
    for group in GROUPS {
        let _ = write!(line, ",cpu_{group}_ms");
    }
    line
}

/// A number with up to three decimals, without trailing zeros.
fn number(out: &mut String, v: f64) {
    if !v.is_finite() {
        return;
    }
    if v == v.trunc() && v.abs() < 1e15 {
        let _ = write!(out, "{}", v as i64);
        return;
    }
    let start = out.len();
    let _ = write!(out, "{v:.3}");
    let trimmed = out[start..].trim_end_matches('0').trim_end_matches('.').len();
    out.truncate(start + trimmed);
    if &out[start..] == "-0" {
        out.truncate(start);
        out.push('0');
    }
}

/// A row's line (no line break); `cpu`: the processor columns, if this row
/// carries them (ms per frame by group, in [`GROUPS`]' order).
pub fn line(row: &Row, cpu: Option<&[f64]>) -> String {
    let mut out = String::with_capacity(16 * (LEAD + VALUES + GROUPS.len()));
    let _ = write!(out, "{}", row.frame);
    out.push(',');
    number(&mut out, row.at_s);
    out.push(',');
    number(&mut out, row.ms);
    for v in row.values {
        out.push(',');
        number(&mut out, v);
    }
    for g in 0..GROUPS.len() {
        out.push(',');
        if let Some(v) = cpu.and_then(|c| c.get(g)) {
            number(&mut out, *v);
        }
    }
    out
}

/// The row of a frame from totals read at its end and at the end of the
/// frame before (`totals`, `before`: in [`TOTALS`]' order, then draws),
/// stage nanoseconds (`stages_ns`, [`STAGES`]' order), its length and when
/// it ended.
pub fn row(frame: u64, at_s: f64, ms: f64, totals: &[u64], before: &[u64], stages_ns: &[u64]) -> Row {
    let mut values = [0.0; VALUES];
    for (i, v) in values.iter_mut().enumerate().take(TOTALS.len() + 1) {
        let scale = TOTALS.get(i).map_or(1.0, |t| t.2);
        *v = totals[i].wrapping_sub(before[i]) as i64 as f64 / scale;
    }
    for (i, ns) in stages_ns.iter().enumerate().take(STAGES.len()) {
        values[TOTALS.len() + 1 + i] = *ns as f64 / 1e6;
    }
    Row { frame, at_s, ms, values }
}

/// The present thread's state between frames.
struct Last {
    first: Instant,
    at: Instant,
    totals: Vec<u64>,
    frame: u64,
}

fn totals_now() -> Vec<u64> {
    TOTALS
        .iter()
        .map(|t| crate::framelog::total(t.1))
        .chain([crate::draw::drawn()])
        .collect()
}

/// A frame ended (the title presented): its row (none for the first
/// present, which has no frame before it).
pub(super) fn frame() -> Option<Row> {
    static LAST: std::sync::Mutex<Option<Last>> = std::sync::Mutex::new(None);
    let now = Instant::now();
    let totals = totals_now();
    let stages_ns = super::stages::take();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = last.as_mut() else {
        *last = Some(Last { first: now, at: now, totals, frame: 0 });
        return None;
    };
    l.frame += 1;
    let r = row(
        l.frame,
        (now - l.first).as_secs_f64(),
        (now - l.at).as_secs_f64() * 1e3,
        &totals,
        &l.totals,
        &stages_ns,
    );
    l.at = now;
    l.totals = totals;
    Some(r)
}

/// Hands a row to the writing thread (started at the first).
pub(super) fn send(row: Row) {
    static SENDER: OnceLock<Option<std::sync::Mutex<Sender<Row>>>> = OnceLock::new();
    let sender = SENDER.get_or_init(|| {
        let path = path()?;
        let (tx, rx) = channel();
        let threads = threads_path(path);
        let file = match std::fs::File::create(path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "no frame CSV (DILIH_FRAME_CSV)");
                return None;
            }
        };
        let spawned = std::thread::Builder::new().name("dilih-frame-csv".into()).spawn(move || write(file, &threads, rx));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no frame CSV: no thread to write it (DILIH_FRAME_CSV)");
            return None;
        }
        tracing::info!(path = %path.display(), "a row per frame goes to the frame CSV (DILIH_FRAME_CSV)");
        Some(std::sync::Mutex::new(tx))
    });
    if let Some(tx) = sender {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(row);
    }
}

/// `<path>.threads.csv` beside the frame CSV.
pub fn threads_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".threads.csv");
    p.into()
}

/// The writing thread: rows as they come, the threads' processor time once
/// a second; flushed each second.
fn write(file: std::fs::File, threads_path: &std::path::Path, rx: Receiver<Row>) {
    use std::io::Write;
    let mut out = std::io::BufWriter::with_capacity(1 << 16, file);
    let _ = writeln!(out, "{}", header());
    let mut threads_out = std::fs::File::create(threads_path).ok().map(|f| std::io::BufWriter::with_capacity(1 << 14, f));
    if let Some(t) = threads_out.as_mut() {
        let _ = writeln!(t, "{}", super::threads::HEADER);
    }
    let mut sampler = super::threads::Sampler::new();
    let mut second = Instant::now();
    let mut frames_in_second = 0u32;
    let first = Instant::now();
    while let Ok(row) = rx.recv() {
        frames_in_second += 1;
        let cpu = if second.elapsed().as_secs_f64() >= 1.0 {
            second = Instant::now();
            let sample = sampler.sample();
            if let Some(t) = threads_out.as_mut() {
                for line in super::threads::lines(first.elapsed().as_secs_f64(), &sample.threads) {
                    let _ = writeln!(t, "{line}");
                }
                let _ = t.flush();
            }
            let per_frame: Vec<f64> = sample.groups.iter().map(|ms| ms / f64::from(frames_in_second.max(1))).collect();
            frames_in_second = 0;
            Some(per_frame)
        } else {
            None
        };
        let text = line(&row, cpu.as_deref());
        if writeln!(out, "{text}").is_err() || (cpu.is_some() && out.flush().is_err()) {
            tracing::warn!("the frame CSV could not be written further (DILIH_FRAME_CSV)");
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_with_commas_or_quotes_are_quoted() {
        assert_eq!(field("plain"), "plain");
        assert_eq!(field("the heaps' records, early"), "\"the heaps' records, early\"");
        assert_eq!(field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn numbers_keep_three_decimals_at_most() {
        let s = |v: f64| {
            let mut o = String::new();
            number(&mut o, v);
            o
        };
        assert_eq!(s(16.0), "16");
        assert_eq!(s(16.6667), "16.667");
        assert_eq!(s(0.5), "0.5");
        assert_eq!(s(0.0001), "0");
        assert_eq!(s(-0.0001), "0");
        assert_eq!(s(f64::NAN), "");
    }

    #[test]
    fn header_and_row_have_as_many_fields() {
        // Split on commas outside quotes.
        let count = |line: &str| {
            let mut quoted = false;
            1 + line
                .chars()
                .filter(|&c| {
                    if c == '"' {
                        quoted = !quoted;
                    }
                    c == ',' && !quoted
                })
                .count()
        };
        let h = header();
        assert!(h.starts_with("frame,t_s,frame_ms,present_ms,"));
        assert!(h.contains(",draws,submit: the submission lock ms,"));
        assert!(h.contains(",\"landing: looking through copies, beside the fetch ms\","));
        assert!(h.ends_with(&format!("cpu_{}_ms", GROUPS[GROUPS.len() - 1])));
        let r = Row { frame: 7, at_s: 1.25, ms: 16.5, values: [1.0; VALUES] };
        assert_eq!(count(&h), count(&line(&r, None)));
        let cpu = vec![2.0; GROUPS.len()];
        assert_eq!(count(&h), count(&line(&r, Some(&cpu))));
        assert!(line(&r, None).starts_with("7,1.25,16.5,1,1,"));
        assert!(line(&r, None).ends_with(&",".repeat(GROUPS.len())));
        assert!(line(&r, Some(&cpu)).ends_with(",2,2"));
    }

    #[test]
    fn a_row_holds_the_differences_of_the_totals_and_the_stages_in_ms() {
        let n = TOTALS.len() + 1;
        let mut before = vec![0u64; n];
        let mut totals = vec![0u64; n];
        before[0] = 1_000; // present: µs
        totals[0] = 3_500;
        totals[2] = 4; // submissions: a count
        totals[5] = 2_000_000; // copies: bytes
        totals[n - 1] = 1234; // draws
        let mut stages_ns = vec![0u64; STAGES.len()];
        stages_ns[0] = 1_500_000;
        let r = row(3, 2.0, 16.0, &totals, &before, &stages_ns);
        assert_eq!(r.get("present_ms"), Some(2.5));
        assert_eq!(r.get("submissions"), Some(4.0));
        assert_eq!(r.get("copies_mb"), Some(2.0));
        assert_eq!(r.get("draws"), Some(1234.0));
        assert_eq!(r.get("frame_ms"), Some(16.0));
        assert_eq!(r.get("no such column"), None);
        assert_eq!(r.values[n], 1.5);
        // A total that went down (put right after the fact) reads negative.
        let r = row(4, 2.0, 16.0, &before, &totals, &stages_ns);
        assert_eq!(r.get("present_ms"), Some(-2.5));
    }

    #[test]
    fn the_threads_file_sits_beside_the_csv() {
        assert_eq!(threads_path(std::path::Path::new("C:/t/frames.csv")), std::path::PathBuf::from("C:/t/frames.csv.threads.csv"));
    }
}
