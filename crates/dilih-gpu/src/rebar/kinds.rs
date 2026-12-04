//! (`DILIH_COPY_KINDS=1`, live; off unless set) Where the submitting thread's copies of title
//! memory come from and go to: the refreshes of host copies (`Batch::update`) and the bytes
//! shaders wrote that are merged back into title memory, split by the title memory's kind and
//! by the copy's place. This is the size of what a design without a copy could remove: on the
//! console the title's CPU and the GPU share one pool, and the only title memory that could
//! live in card memory the CPU maps with no copy at all is memory the title's CPU never reads
//! (reads of such a mapping cross the bus uncached).
//!
//! Kinds of title memory ([`Memory`], found once per copy, at its first address):
//! - the graphics heap (`crate::heap_twin::contains`, or the lock meter's heap segments): its
//!   mirror is in card memory already with `DILIH_HEAP_TWIN` (on by default);
//! - pages the title keeps in its GPU view only (`crate::pagekinds` with `DILIH_PAGE_KINDS` or
//!   `DILIH_GPU_ONLY`, or the lock meter's page bits): the title's CPU cannot read them;
//! - write-combined memory (the title asked for it so; on the console the CPU reads it only
//!   very slowly, so it does not);
//! - cached memory: the title's CPU may read it.
//!
//! Places ([`Dest`]): a buffer in the PC's memory the card reads over the bus; a copy with two
//! sides (the CPU's in the PC's memory, the card's in its own, changes sent up); one copy in
//! card memory the CPU maps (`DILIH_REBAR`'s write-combined copies); a window in card memory
//! the CPU maps (`DILIH_WINDOWS_BAR_MB`); in place (the card reads title memory itself: no
//! copy). Each split again by holder: a title buffer's copy, or a window outside buffers.
//!
//! Each row's time is split in parts ([`part`]): asking the write watch, walking the copy's
//! pages, taking the bytes, the rest. (A row's "MB in ms" is not a copy's speed: AO165's cached
//! windows in card memory read 1.2 MB a ms, with the asking and its waits in the time.)
//!
//! Costs nothing with the switch off (one atomic load per refresh).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static S: crate::live::Switch = crate::live::Switch::new("DILIH_COPY_KINDS", crate::live::set_not_zero);

/// Whether the split is counted now.
#[inline]
pub(crate) fn on() -> bool {
    S.on()
}

/// The kind of title memory a copy holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Memory {
    Heap = 0,
    GpuOnly = 1,
    WriteCombined = 2,
    Cached = 3,
}
const MEMORIES: usize = 4;
const MEMORY_NAMES: [&str; MEMORIES] = ["graphics heap", "GPU-only pages", "write-combined", "cached"];

impl Memory {
    /// From the number [`Memory::code`] gave (0: not known yet).
    pub(crate) fn of_code(code: u8) -> Option<Memory> {
        match code {
            1 => Some(Memory::Heap),
            2 => Some(Memory::GpuOnly),
            3 => Some(Memory::WriteCombined),
            4 => Some(Memory::Cached),
            _ => None,
        }
    }

    /// A number for an atomic, never 0.
    pub(crate) fn code(self) -> u8 {
        self as u8 + 1
    }

    /// The kind from what is known of the copy's first address: in the graphics heap, GPU-only
    /// (the title's CPU view does not show it), write-combined; else cached.
    pub(crate) fn classify(heap: bool, gpu_only: bool, write_combined: bool) -> Memory {
        if heap {
            Memory::Heap
        } else if gpu_only {
            Memory::GpuOnly
        } else if write_combined {
            Memory::WriteCombined
        } else {
            Memory::Cached
        }
    }
}

/// Where a copy's bytes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dest {
    Pc = 0,
    TwoSided = 1,
    BarCopy = 2,
    BarWindow = 3,
    InPlace = 4,
}
const DESTS: usize = 5;
const DEST_NAMES: [&str; DESTS] = [
    "in the PC's memory",
    "two sides (sent up)",
    "one copy in card memory the CPU maps",
    "a window in card memory the CPU maps",
    "in place (no copy)",
];

impl Dest {
    /// From the copy's shape.
    pub(crate) fn of(in_place: bool, mapped: bool, window: bool, two_sided: bool) -> Dest {
        match (in_place, mapped, window, two_sided) {
            (true, ..) => Dest::InPlace,
            (false, true, true, _) => Dest::BarWindow,
            (false, true, false, _) => Dest::BarCopy,
            (false, false, _, true) => Dest::TwoSided,
            _ => Dest::Pc,
        }
    }
}

/// A copy's class: memory, holder (window or buffer), place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Class {
    pub(crate) memory: Memory,
    pub(crate) window: bool,
    pub(crate) dest: Dest,
}

const ROWS: usize = MEMORIES * 2 * DESTS;

fn row(c: Class) -> usize {
    (c.memory as usize * 2 + usize::from(c.window)) * DESTS + c.dest as usize
}

fn class_of(row: usize) -> (usize, bool, usize) {
    (row / (2 * DESTS), (row / DESTS) % 2 == 1, row % DESTS)
}

/// Per row, since the last line: refreshes, those that took nothing, bytes taken, nanoseconds.
const F_REFRESHES: usize = 0;
const F_EMPTY: usize = 1;
const F_BYTES: usize = 2;
const F_NS: usize = 3;
const FIELDS: usize = 4;
static REFRESH: [AtomicU64; ROWS * FIELDS] = [const { AtomicU64::new(0) }; ROWS * FIELDS];
/// Per row, since the last line: bytes shaders wrote merged back into title memory.
static BACK: [AtomicU64; ROWS] = [const { AtomicU64::new(0) }; ROWS];

/// The submission's own steps that copy title memory on the CPU (beside refreshes): the
/// title's buffer copies (`Step::Copy`), fills of our memory from it (`Step::Fill`, those not
/// gathered for the threads), copies placed in the lists and other steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepKind {
    Copy = 0,
    Fill = 1,
    Placed = 2,
    Other = 3,
}
const STEP_KINDS: usize = 4;
const STEP_NAMES: [&str; STEP_KINDS] =
    ["the title's buffer copies run on the CPU", "fills", "copies placed in lists", "other steps of ours"];
/// Per kind of step, since the last line: steps, bytes, nanoseconds.
static STEPS: [AtomicU64; STEP_KINDS * 3] = [const { AtomicU64::new(0) }; STEP_KINDS * 3];

/// A step of kind `k` copied `bytes` of title memory in `ns`.
pub(crate) fn step(k: StepKind, bytes: u64, ns: u64) {
    let at = k as usize * 3;
    STEPS[at].fetch_add(1, Relaxed);
    STEPS[at + 1].fetch_add(bytes, Relaxed);
    STEPS[at + 2].fetch_add(ns, Relaxed);
}

/// The parts of a refresh's time ([`part`]): asking the write watch (the journal's answer, the
/// kernel or the guards where it has none, and the waits for their locks), walking the copy's
/// pages for those to take (its lock and the notes; the taking not counted), and taking the
/// bytes (the copy itself; where it is spread over threads, the time it took, not their sum).
/// What is left of a refresh's time is its beginning: the ranges shaders are writing, the
/// chunks' numbers, the ledger's filter.
pub(crate) const P_ASK: usize = 0;
pub(crate) const P_WALK: usize = 1;
pub(crate) const P_TAKE: usize = 2;
const PARTS: usize = 3;
/// Per row, since the last line: nanoseconds of each part.
static PART_NS: [AtomicU64; ROWS * PARTS] = [const { AtomicU64::new(0) }; ROWS * PARTS];

thread_local! {
    /// The parts of the refresh this thread is in, until [`refreshed`] takes them.
    static IN_REFRESH: std::cell::Cell<[u64; PARTS]> = const { std::cell::Cell::new([0; PARTS]) };
}

/// `ns` of part `p` of the refresh this thread is in (nothing with the switch off).
pub(crate) fn part(p: usize, ns: u64) {
    if on() {
        IN_REFRESH.with(|c| {
            let mut parts = c.get();
            parts[p] += ns;
            c.set(parts);
        });
    }
}

/// A refresh begins on this thread: parts left by one that told no row (a refresh made outside
/// the batch) are not its own.
pub(crate) fn begin() {
    if on() {
        IN_REFRESH.set([0; PARTS]);
    }
}

/// A refresh of a copy of class `c` took `bytes` in `ns`.
pub(crate) fn refreshed(c: Class, bytes: u64, ns: u64) {
    let at = row(c) * FIELDS;
    REFRESH[at + F_REFRESHES].fetch_add(1, Relaxed);
    if bytes == 0 {
        REFRESH[at + F_EMPTY].fetch_add(1, Relaxed);
    }
    REFRESH[at + F_BYTES].fetch_add(bytes, Relaxed);
    REFRESH[at + F_NS].fetch_add(ns, Relaxed);
    let parts = IN_REFRESH.replace([0; PARTS]);
    // (The walk's clock ran over the taking.)
    let parts = [parts[P_ASK], parts[P_WALK].saturating_sub(parts[P_TAKE]), parts[P_TAKE]];
    for (p, ns) in parts.into_iter().enumerate() {
        PART_NS[row(c) * PARTS + p].fetch_add(ns, Relaxed);
    }
}

/// `bytes` shaders wrote in a copy of class `c` went back into title memory.
pub(crate) fn copied_back(c: Class, bytes: u64) {
    if bytes > 0 {
        BACK[row(c)].fetch_add(bytes, Relaxed);
    }
}

/// The line every 5 s, over `frames` frames: nothing with the switch off or nothing counted.
pub(crate) fn line(frames: f64) {
    let refresh: Vec<u64> = REFRESH.iter().map(|a| a.swap(0, Relaxed)).collect();
    let back: Vec<u64> = BACK.iter().map(|a| a.swap(0, Relaxed)).collect();
    let steps: Vec<u64> = STEPS.iter().map(|a| a.swap(0, Relaxed)).collect();
    let parts: Vec<u64> = PART_NS.iter().map(|a| a.swap(0, Relaxed)).collect();
    if !on() {
        return;
    }
    if let Some(text) = line_text(frames, &refresh, &back, &steps, &parts) {
        tracing::info!("{text}");
    }
}

/// [`line`]'s words: the totals by kind of memory first, then every row that moved something,
/// the most bytes first.
fn line_text(frames: f64, refresh: &[u64], back: &[u64], steps: &[u64], parts: &[u64]) -> Option<String> {
    if refresh.iter().all(|&n| n == 0) && back.iter().all(|&n| n == 0) && steps.iter().all(|&n| n == 0) {
        return None;
    }
    let frames = frames.max(1.0);
    let mb = |b: u64| b as f64 / 1e6 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let field = |r: usize, f: usize| refresh[r * FIELDS + f];
    let all_bytes: u64 = (0..ROWS).map(|r| field(r, F_BYTES)).sum();
    let all_ns: u64 = (0..ROWS).map(|r| field(r, F_NS)).sum();
    let all_back: u64 = back.iter().sum();
    let by_memory: Vec<String> = (0..MEMORIES)
        .filter_map(|m| {
            let rows = (0..ROWS).filter(|&r| class_of(r).0 == m);
            let (bytes, ns, backed) = rows.fold((0, 0, 0), |(b, n, k), r| (b + field(r, F_BYTES), n + field(r, F_NS), k + back[r]));
            (bytes + ns + backed > 0).then(|| {
                format!("{} {:.2} MB in {:.2} ms, {:.2} MB back", MEMORY_NAMES[m], mb(bytes), ms(ns), mb(backed))
            })
        })
        .collect();
    let mut rows: Vec<usize> = (0..ROWS).filter(|&r| field(r, F_REFRESHES) > 0 || back[r] > 0).collect();
    rows.sort_by_key(|&r| std::cmp::Reverse((field(r, F_BYTES), back[r])));
    let rows: Vec<String> = rows
        .into_iter()
        .map(|r| {
            let (m, window, d) = class_of(r);
            let [ask, walk, take] = [P_ASK, P_WALK, P_TAKE].map(|p| parts[r * PARTS + p]);
            format!(
                "{} {}s {}: {:.2} MB in {:.2} ms (asking {:.2}, walking {:.2}, taking {:.2}, the rest {:.2}; {:.0} refreshes, {:.0} took nothing), {:.2} MB back",
                MEMORY_NAMES[m],
                if window { "window" } else { "buffer" },
                DEST_NAMES[d],
                mb(field(r, F_BYTES)),
                ms(field(r, F_NS)),
                ms(ask),
                ms(walk),
                ms(take),
                ms(field(r, F_NS).saturating_sub(ask + walk + take)),
                field(r, F_REFRESHES) as f64 / frames,
                field(r, F_EMPTY) as f64 / frames,
                mb(back[r]),
            )
        })
        .collect();
    let steps: Vec<String> = (0..STEP_KINDS)
        .filter(|&k| steps[k * 3] > 0)
        .map(|k| {
            format!("{} {:.2} MB in {:.2} ms ({:.0})", STEP_NAMES[k], mb(steps[k * 3 + 1]), ms(steps[k * 3 + 2]), steps[k * 3] as f64 / frames)
        })
        .collect();
    let steps = if steps.is_empty() { "none".to_owned() } else { steps.join(", ") };
    Some(format!(
        "copies by title memory per frame (DILIH_COPY_KINDS): refreshes took {:.2} MB in {:.2} ms, shaders' writes put back {:.2} MB; \
         by kind: {}; steps beside refreshes: {steps}; by kind, holder and place: {}",
        mb(all_bytes),
        ms(all_ns),
        mb(all_back),
        by_memory.join(", "),
        rows.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_kinds_are_ranked_and_coded() {
        assert_eq!(Memory::classify(true, true, true), Memory::Heap);
        assert_eq!(Memory::classify(false, true, true), Memory::GpuOnly);
        assert_eq!(Memory::classify(false, false, true), Memory::WriteCombined);
        assert_eq!(Memory::classify(false, false, false), Memory::Cached);
        for m in [Memory::Heap, Memory::GpuOnly, Memory::WriteCombined, Memory::Cached] {
            assert_ne!(m.code(), 0);
            assert_eq!(Memory::of_code(m.code()), Some(m));
        }
        assert_eq!(Memory::of_code(0), None);
    }

    #[test]
    fn places_follow_the_copy_shape() {
        assert_eq!(Dest::of(true, true, true, true), Dest::InPlace);
        assert_eq!(Dest::of(false, true, true, false), Dest::BarWindow);
        assert_eq!(Dest::of(false, true, false, false), Dest::BarCopy);
        assert_eq!(Dest::of(false, false, false, true), Dest::TwoSided);
        assert_eq!(Dest::of(false, false, true, true), Dest::TwoSided);
        assert_eq!(Dest::of(false, false, true, false), Dest::Pc);
    }

    #[test]
    fn a_refreshes_parts_go_to_its_row_and_the_walk_is_less_the_taking() {
        crate::live::set_for_test("DILIH_COPY_KINDS", Some("1"));
        // (A row no other test and no copy of a test uses.)
        let c = Class { memory: Memory::GpuOnly, window: true, dest: Dest::InPlace };
        let at = row(c) * PARTS;
        let before: Vec<u64> = (0..PARTS).map(|p| PART_NS[at + p].load(Relaxed)).collect();
        part(P_ASK, 700);
        part(P_TAKE, 300);
        part(P_WALK, 1_000);
        part(P_ASK, 50);
        refreshed(c, 4096, 5_000);
        let now: Vec<u64> = (0..PARTS).map(|p| PART_NS[at + p].load(Relaxed) - before[p]).collect();
        assert_eq!(now, [750, 700, 300]);
        // Taken: the next refresh of the thread begins at nothing.
        refreshed(c, 0, 10);
        let again: Vec<u64> = (0..PARTS).map(|p| PART_NS[at + p].load(Relaxed) - before[p]).collect();
        assert_eq!(again, [750, 700, 300]);
        crate::live::set_for_test("DILIH_COPY_KINDS", None);
    }

    #[test]
    fn rows_round_trip() {
        for m in [Memory::Heap, Memory::GpuOnly, Memory::WriteCombined, Memory::Cached] {
            for window in [false, true] {
                for d in [Dest::Pc, Dest::TwoSided, Dest::BarCopy, Dest::BarWindow, Dest::InPlace] {
                    let r = row(Class { memory: m, window, dest: d });
                    assert!(r < ROWS);
                    assert_eq!(class_of(r), (m as usize, window, d as usize));
                }
            }
        }
    }

    #[test]
    fn the_line_is_per_frame_biggest_first_and_quiet_when_idle() {
        assert_eq!(line_text(10.0, &[0; ROWS * FIELDS], &[0; ROWS], &[0; STEP_KINDS * 3], &[0; ROWS * PARTS]), None);
        let mut refresh = [0u64; ROWS * FIELDS];
        let mut back = [0u64; ROWS];
        let cached_two = row(Class { memory: Memory::Cached, window: false, dest: Dest::TwoSided });
        let wc_window = row(Class { memory: Memory::WriteCombined, window: true, dest: Dest::Pc });
        refresh[cached_two * FIELDS..cached_two * FIELDS + FIELDS].copy_from_slice(&[400, 100, 20_000_000, 40_000_000]);
        refresh[wc_window * FIELDS..wc_window * FIELDS + FIELDS].copy_from_slice(&[1_000, 900, 80_000_000, 20_000_000]);
        back[cached_two] = 3_000_000;
        let mut steps = [0u64; STEP_KINDS * 3];
        steps[..3].copy_from_slice(&[50, 5_000_000, 3_000_000]);
        let mut parts = [0u64; ROWS * PARTS];
        parts[cached_two * PARTS..cached_two * PARTS + PARTS].copy_from_slice(&[20_000_000, 5_000_000, 10_000_000]);
        let text = line_text(10.0, &refresh, &back, &steps, &parts).expect("something to say");
        assert!(text.contains("steps beside refreshes: the title's buffer copies run on the CPU 0.50 MB in 0.30 ms (5);"), "{text}");
        assert!(text.contains("refreshes took 10.00 MB in 6.00 ms, shaders' writes put back 0.30 MB"), "{text}");
        assert!(text.contains("write-combined 8.00 MB in 2.00 ms, 0.00 MB back, cached 2.00 MB in 4.00 ms, 0.30 MB back"), "{text}");
        let wc = text
            .find("write-combined windows in the PC's memory: 8.00 MB in 2.00 ms (asking 0.00, walking 0.00, taking 0.00, the rest 2.00; 100 refreshes, 90 took nothing)")
            .expect(&text);
        let cached = text
            .find("cached buffers two sides (sent up): 2.00 MB in 4.00 ms (asking 2.00, walking 0.50, taking 1.00, the rest 0.50; 40 refreshes, 10 took nothing), 0.30 MB back")
            .expect(&text);
        assert!(wc < cached, "{text}");
    }
}
