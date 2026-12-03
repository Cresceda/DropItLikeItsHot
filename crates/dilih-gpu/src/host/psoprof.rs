//! `DILIH_PSO_PROF=1` (any build; off by default): the card's time by
//! pipeline. A host list's title draws and dispatches are cut into runs: a
//! run is one title pipeline's commands back to back (or one title copy,
//! clear, resolve or wait), and one GPU timestamp is written where each run
//! starts and one at the list's close. A run's time is from its stamp to the
//! next one: its commands, and the layer's own work for them up to the next
//! run (tables, refreshes, argument clamps, structure builds, barriers).
//! Every list's stamps are resolved at its close into memory the CPU reads
//! and read at its reset, when every submission of it has run: nothing
//! waits for them. Every 5 s, the 15 pipelines that took the card longest,
//! per frame, by program names and shader hashes; the longest single run;
//! the families (names without group and hash) that add up most.
//!
//! What it costs, on: one timestamp per run (a few hundred to a few thousand
//! a frame, against one per command with `DILIH_PASS_TIMES`; on cards that
//! finish earlier work before writing a stamp, runs side by side are made
//! one after the other at each stamp), and 64 KiB of query heap and
//! read-back memory per host list that records with it on. Off: a flag read
//! per draw, dispatch and title copy.
//!
//! What is not timed: lists of the layer's own (preludes, sends, fetches),
//! runs past [`ROOM`] in one list (one run holds them all, counted), and the
//! earlier runs of a list submitted more than once before its reset (only
//! its last is read).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

/// Run stamps per list; the query after them is the close.
const ROOM: u32 = 4095;
const QUERIES: u32 = ROOM + 1;
/// How often the line is made.
const EVERY: Duration = Duration::from_secs(5);
/// Pipelines and families on the line.
const TOP: usize = 15;
const TOP_FAMILIES: usize = 8;

/// `DILIH_PSO_PROF=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_PSO_PROF").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "pipeline profile on (DILIH_PSO_PROF=1): a GPU timestamp where each run of one pipeline's commands starts \
                 in a title list; top {TOP} pipelines by card time every {} s",
                EVERY.as_secs()
            );
        }
        on
    })
}

/// What a run is made of.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Class {
    Draw,
    Compute,
    Mesh,
    /// A title copy, clear, resolve or wait.
    Title,
    /// Every run past the list's [`ROOM`].
    Overflow,
}

impl Class {
    fn word(self) -> &'static str {
        match self {
            Class::Draw => "draw",
            Class::Compute => "compute",
            Class::Mesh => "mesh",
            Class::Title => "title",
            Class::Overflow => "overflow",
        }
    }
}

struct Run {
    key: usize,
    class: Class,
    name: Arc<str>,
}

/// A list's stamps.
pub(crate) struct Runs {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    runs: Vec<Run>,
    /// Runs resolved at the close, to be read at the reset.
    resolved: u32,
    /// Runs that would have started past the room.
    missed: u64,
}

// SAFETY: free-threaded objects, used behind the list's lock.
unsafe impl Send for Runs {}

/// A list's slot: not made yet, made, or could not be made.
pub(crate) type Slot = Mutex<Option<Option<Runs>>>;

fn make() -> Option<Runs> {
    let host = super::host()?;
    let mut heap: Option<ID3D12QueryHeap> = None;
    // SAFETY: plain object creation.
    unsafe {
        host.device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: QUERIES,
                    NodeMask: 0,
                },
                &mut heap,
            )
            .ok()?;
    }
    let back = host.read_back_buffer(u64::from(QUERIES) * 8)?;
    Some(Runs {
        heap: heap?,
        back,
        runs: Vec::new(),
        resolved: 0,
        missed: 0,
    })
}

/// A command of the run `(key, class)` is about to be recorded into `list`,
/// before the layer's work for it: a new run starts here unless the last
/// one is the same.
pub(crate) fn mark(
    slot: &Slot,
    list: &ID3D12GraphicsCommandList,
    key: usize,
    class: Class,
    name: impl FnOnce() -> Arc<str>,
) {
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(r) = slot.get_or_insert_with(make).as_mut() else {
        return;
    };
    if r.runs
        .last()
        .is_some_and(|last| last.key == key && last.class == class)
    {
        return;
    }
    let i = r.runs.len() as u32;
    if i >= ROOM {
        r.missed += 1;
        return;
    }
    let run = if i + 1 == ROOM {
        Run {
            key: usize::MAX,
            class: Class::Overflow,
            name: Arc::from(format!("every run past the list's {ROOM}")),
        }
    } else {
        Run {
            key,
            class,
            name: name(),
        }
    };
    // SAFETY: an open list and our heap.
    unsafe { list.EndQuery(&r.heap, D3D12_QUERY_TYPE_TIMESTAMP, i) };
    r.runs.push(run);
}

/// The list is about to close: the close's stamp, and all resolved.
pub(crate) fn close(slot: &Slot, list: &ID3D12GraphicsCommandList) {
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(r)) = slot.as_mut() else { return };
    let n = r.runs.len() as u32;
    if n == 0 {
        r.resolved = 0;
        return;
    }
    // SAFETY: an open list, our heap and read-back buffer (room for every
    // query).
    unsafe {
        list.EndQuery(&r.heap, D3D12_QUERY_TYPE_TIMESTAMP, ROOM);
        list.ResolveQueryData(&r.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, n, &r.back, 0);
        list.ResolveQueryData(
            &r.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            ROOM,
            1,
            &r.back,
            u64::from(ROOM) * 8,
        );
    }
    r.resolved = n;
}

/// Of one pipeline (or title method) since the last line.
#[derive(Default, Clone, Copy)]
struct Took {
    runs: u64,
    ticks: u64,
    longest: u64,
}

#[derive(Default)]
struct Sums {
    by: HashMap<(Class, Arc<str>), Took>,
    /// Lists read, and the ticks from their first stamp to their close.
    lists: u64,
    spans: u64,
    /// Runs past the room; runs whose stamps were not there.
    missed: u64,
    empty: u64,
    /// The longest list (ticks), and its longest run (ticks, name).
    longest_list: u64,
    longest_list_run: (u64, Option<(Class, Arc<str>)>),
}

static SUMS: Mutex<Option<Sums>> = Mutex::new(None);

/// Each run's ticks, from its stamp to the next run's (the last one's to
/// the close); `None` where a stamp is missing (0: not written, the list
/// did not run) or goes backwards.
fn durations(starts: &[u64], close: u64) -> Vec<Option<u64>> {
    (0..starts.len())
        .map(|i| {
            let a = starts[i];
            let b = starts.get(i + 1).copied().unwrap_or(close);
            (a != 0 && b != 0 && b >= a).then(|| b - a)
        })
        .collect()
}

/// Every submission of the list has run (its reset): its stamps are read.
pub(crate) fn reset(slot: &Slot) {
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(r)) = slot.as_mut() else { return };
    let n = std::mem::take(&mut r.resolved) as usize;
    let runs = std::mem::take(&mut r.runs);
    let missed = std::mem::take(&mut r.missed);
    let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let sums = sums.get_or_insert_with(Sums::default);
    sums.missed += missed;
    if n == 0 || runs.len() < n {
        return;
    }
    let mut data = std::ptr::null_mut();
    // SAFETY: a read-back buffer the finished list resolved into; written
    // back to zeros so that a list reset without having run reads none.
    let (starts, close) = unsafe {
        if r.back.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let at = data.cast::<u64>();
        let starts = std::slice::from_raw_parts(at, n).to_vec();
        let close = at.add(ROOM as usize).read();
        std::ptr::write_bytes(at, 0, n);
        std::ptr::write_bytes(at.add(ROOM as usize), 0, 1);
        r.back.Unmap(0, None);
        (starts, close)
    };
    if starts[0] != 0 && close >= starts[0] {
        let span = close - starts[0];
        sums.lists += 1;
        sums.spans += span;
        sums.longest_list = sums.longest_list.max(span);
    }
    let mut list_longest: (u64, Option<(Class, Arc<str>)>) = (0, None);
    for (run, ticks) in runs.into_iter().take(n).zip(durations(&starts, close)) {
        let Some(t) = ticks else {
            sums.empty += 1;
            continue;
        };
        if t >= list_longest.0 {
            list_longest = (t, Some((run.class, run.name.clone())));
        }
        let e = sums.by.entry((run.class, run.name)).or_default();
        e.runs += 1;
        e.ticks += t;
        e.longest = e.longest.max(t);
    }
    if list_longest.0 >= sums.longest_list_run.0 {
        sums.longest_list_run = list_longest;
    }
}

/// The family of a run's name: what is before the shader hashes (` [`),
/// each stage's program name without its group in front (`group:`) and the
/// hash at its end (`_` and 8 hex digits). The ~1,000 material shaders of
/// one program add up to one line.
pub(crate) fn family(name: &str) -> String {
    let names = name.split(" [").next().unwrap_or(name);
    names
        .split(" + ")
        .map(|part| {
            let part = part.rsplit(':').next().unwrap_or(part);
            match part.rsplit_once('_') {
                Some((head, tail))
                    if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    head
                }
                _ => part,
            }
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// The card's timestamp ticks per millisecond.
fn ticks_per_ms() -> f64 {
    static TICKS_PER_MS: OnceLock<f64> = OnceLock::new();
    *TICKS_PER_MS.get_or_init(|| {
        // SAFETY: a plain query.
        super::host()
            .and_then(|h| unsafe { h.queue.GetTimestampFrequency() }.ok())
            .unwrap_or(1) as f64
            / 1000.0
    })
}

/// Frames since the last line, and when it was.
static WINDOW: Mutex<(Option<Instant>, f64)> = Mutex::new((None, 0.0));

/// For the frame lines (every second, `frames` since the last call): every
/// [`EVERY`], the profile.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let (frames, secs) = {
        let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let since = *w.0.get_or_insert_with(Instant::now);
        w.1 += frames;
        if since.elapsed() < EVERY {
            return;
        }
        let frames = std::mem::take(&mut w.1);
        w.0 = Some(Instant::now());
        (frames.max(1.0), since.elapsed().as_secs_f64())
    };
    let Some(sums) = SUMS.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let per_ms = ticks_per_ms().max(1e-9);
    let ms = |ticks: u64| ticks as f64 / per_ms / frames;
    let once = |ticks: u64| ticks as f64 / per_ms;
    let timed: u64 = sums.by.values().map(|t| t.ticks).sum();
    let runs: u64 = sums.by.values().map(|t| t.runs).sum();
    let share = |t: u64| 100.0 * t as f64 / timed.max(1) as f64;
    let longest = match &sums.longest_list_run.1 {
        Some((class, name)) => format!(
            "{:.2} ms, {} {}",
            once(sums.longest_list_run.0),
            class.word(),
            clip(name)
        ),
        None => "none".to_owned(),
    };
    tracing::info!(
        "pipeline profile per frame (DILIH_PSO_PROF, {secs:.1} s, {frames:.0} frames): {:.2} ms of the card's time in {:.0} runs \
         over {:.1} lists ({:.2} ms from their first run to their close); a run is one pipeline's commands back to back \
         with the layer's work for them; the longest list {:.2} ms, the longest run in one {longest}; \
         {:.1} runs past a list's {ROOM} (in its overflow run), {:.1} without stamps",
        ms(timed),
        runs as f64 / frames,
        sums.lists as f64 / frames,
        ms(sums.spans),
        once(sums.longest_list),
        sums.missed as f64 / frames,
        sums.empty as f64 / frames,
    );
    let mut by: Vec<(&(Class, Arc<str>), &Took)> = sums.by.iter().collect();
    by.sort_by(|a, b| b.1.ticks.cmp(&a.1.ticks).then_with(|| a.0.1.cmp(&b.0.1)));
    for (rank, ((class, name), t)) in by.iter().take(TOP).enumerate() {
        tracing::info!(
            "  pipeline #{}: {:.2} ms a frame ({:.1} %) in {:.1} runs, {:.3} ms each, the longest {:.2} ms: {} {}",
            rank + 1,
            ms(t.ticks),
            share(t.ticks),
            t.runs as f64 / frames,
            once(t.ticks) / t.runs.max(1) as f64,
            once(t.longest),
            class.word(),
            clip(name)
        );
    }
    let mut families: HashMap<(Class, String), (Took, u64)> = HashMap::new();
    for ((class, name), t) in &sums.by {
        let e = families.entry((*class, family(name))).or_default();
        e.0.runs += t.runs;
        e.0.ticks += t.ticks;
        e.0.longest = e.0.longest.max(t.longest);
        e.1 += 1;
    }
    let mut families: Vec<_> = families.into_iter().collect();
    families.sort_by(|a, b| {
        b.1.0
            .ticks
            .cmp(&a.1.0.ticks)
            .then_with(|| a.0.1.cmp(&b.0.1))
    });
    for ((class, name), (t, pipelines)) in families.into_iter().take(TOP_FAMILIES) {
        tracing::info!(
            "  pipeline family: {:.2} ms a frame ({:.1} %) in {:.1} runs of {pipelines} pipelines, the longest run {:.2} ms: {} {}",
            ms(t.ticks),
            share(t.ticks),
            t.runs as f64 / frames,
            once(t.longest),
            class.word(),
            clip(&name)
        );
    }
}

/// A name cut for the log.
fn clip(name: &str) -> String {
    name.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::{durations, family};

    #[test]
    fn a_run_lasts_to_the_next_stamp_and_the_last_to_the_close() {
        assert_eq!(
            durations(&[100, 150, 400], 1000),
            vec![Some(50), Some(250), Some(600)]
        );
        assert_eq!(durations(&[100], 100), vec![Some(0)]);
        assert!(durations(&[], 5).is_empty());
    }

    #[test]
    fn missing_or_backward_stamps_time_nothing() {
        // A list that did not run: all zeros.
        assert_eq!(durations(&[0, 0], 0), vec![None, None]);
        // A stamp missing in the middle spoils the run before it and its own.
        assert_eq!(durations(&[100, 0, 300], 500), vec![None, None, Some(200)]);
        // Backwards.
        assert_eq!(durations(&[300, 200], 400), vec![None, Some(200)]);
        // No close.
        assert_eq!(durations(&[100, 200], 0), vec![Some(100), None]);
    }

    #[test]
    fn families_leave_out_group_hash_and_shader_hashes() {
        assert_eq!(
            family("billboard_nobump:CS_RaytracingResolve_a56bfb9c [compute 0123456789abcdef]"),
            "CS_RaytracingResolve"
        );
        assert_eq!(
            family("cloth_default:CS_RaytracingResolve_0123abcd [compute fedcba9876543210]"),
            "CS_RaytracingResolve"
        );
        assert_eq!(
            family("vertex 0602c2384acbb3b2 + pixel a78d088fa55aa495"),
            "vertex 0602c2384acbb3b2 + pixel a78d088fa55aa495"
        );
        assert_eq!(
            family("title copy_buffer_region"),
            "title copy_buffer_region"
        );
        assert_eq!(
            family(
                "lighting:VS_Quad_00ff00ff + lighting:PS_Sun_deadbeef [vertex 1111111111111111, pixel 2222222222222222]"
            ),
            "VS_Quad + PS_Sun"
        );
    }
}
