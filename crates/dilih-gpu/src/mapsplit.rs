//! Where the time inside the title's memory mapping calls goes
//! (`DILIH_MAP_SPLIT`, on unless `0`): a line every 5 s, log target
//! `dilih_gpu::mapsplit`.
//!
//! **Why.** The smoothness line names "the title's memory mapping calls" as
//! the worst frame's cause (AO146: 16 windows, 3,036 ms, one frame of 1,113
//! ms) and the frame log says how much of a frame's mapping time lay in "our
//! notes", but nothing said which step: the wait for the runtime's views
//! lock, the wait for readers in place, which Windows call, or which of the
//! notes (the guards' lock, protection changes, the views' record, the
//! descriptor ranges, ray tracing's tables). `DILIH_REMAP_METER=1` splits a
//! call by its Windows calls and logs under the runtime's target, which the
//! runs' log filter leaves out, and never ran in a game.
//!
//! **What is counted.** A mapping call of the title's (`XMemMapPhysicalPages`,
//! its scatter form, the GPU view's copies of mappings) is one [`Call`], begun
//! by the runtime (`dilih-hle` `xmem.rs`) on the calling thread; a call inside
//! another counts into the outer one. Each [`Step`] inside it adds its time
//! to the thread's call: no lock, no atomic until the call ends. At its end
//! the call's steps go into the window's sums, and the longest call of the
//! window is kept with its own split. Calls made by our own thread that
//! applies deferred unmappings (`DILIH_MAP_DEFER`, [`worker_thread`]) are
//! summed apart: they are off the title's threads.
//!
//! **Cost.** Two `Instant`s a step (about 50 ns), the thread's processor time
//! read at a call's begin and end (two short system calls a call), and some
//! twenty atomic adds at its end: under a microsecond a call, against 13 us
//! for the cheapest calls seen. The line is put together on a thread of its
//! own ("dilih-mapsplit"), which also watches the PC's commit
//! ([`crate::commitahead`]): nothing of it runs on a title thread.
//!
//! **The line.** Calls, pages and time on the title's threads, how much of
//! it the threads ran (the rest they waited: locks, the kernel, page-ins);
//! each step's time, count, longest and how many took over a millisecond; the
//! notes split; calls over 5, 50 and 100 ms; the longest call with its kind,
//! address, pages and steps; the calls of our own thread; how long the pool
//! discard held the views lock; our hard faults against every process's; the
//! PC's commit left and each growth of the page files in the window.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// A step of a mapping call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Step {
    /// Waiting for the runtime's views lock (`xmem.rs` `PHYSICAL`).
    TableWait,
    /// Waiting for readers of title memory in place (the mapping lock).
    ReadersWait,
    /// `UnmapViewOfFile2`.
    Unmap,
    /// `VirtualFree` that cuts a placeholder.
    Split,
    /// `MapViewOfFile3`.
    Map,
    /// `VirtualAlloc(MEM_COMMIT)` of section pages.
    Commit,
    /// Our notes of the change, all of them (the steps below are parts).
    Notes,
    /// Notes: waiting for the guards' lock.
    GuardsWait,
    /// Notes: guards opened (`VirtualProtect` and their records).
    Protect,
    /// Notes: waiting for the views' record (`inplace`'s lock).
    ViewsWait,
    /// Notes: the views' record.
    Views,
    /// Notes: the descriptor pass's ranges and the hooked heap.
    Descriptor,
    /// Notes: title memory in place let go.
    InPlace,
    /// Notes: texture read-back tickets.
    Texback,
    /// Notes: ray tracing's tables.
    Hwrt,
    /// Notes: memory really unmapped (host copies and windows let go).
    Unmapped,
    /// The change let go (the guards' list of blocks changing).
    LetGo,
}

/// Steps there are.
pub const STEPS: usize = 17;
/// The steps that are parts of [`Step::Notes`].
const NOTE_PARTS: std::ops::RangeInclusive<usize> = Step::GuardsWait as usize..=Step::Unmapped as usize;
/// The steps a call's time is made of (the rest is "the rest").
const TOP: [Step; 8] =
    [Step::TableWait, Step::ReadersWait, Step::Unmap, Step::Split, Step::Map, Step::Commit, Step::Notes, Step::LetGo];

const NAMES: [&str; STEPS] = [
    "waiting for the runtime's views lock",
    "waiting for readers in place",
    "UnmapViewOfFile2",
    "placeholder cuts (VirtualFree)",
    "MapViewOfFile3",
    "commits (VirtualAlloc)",
    "our notes",
    "waiting for the guards' lock",
    "opening guards (VirtualProtect)",
    "waiting for the views' record",
    "the views' record",
    "descriptor ranges",
    "in place let go",
    "read-back tickets",
    "ray tracing's tables",
    "really unmapped (copies and windows let go)",
    "letting the change go",
];

/// `DILIH_MAP_SPLIT`: on unless `0`.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_MAP_SPLIT").ok().is_none_or(|v| v.trim() != "0"))
}

/// One thread's call under way: per step ns, count, longest, over 1 ms.
struct Cur {
    ns: [u64; STEPS],
    n: [u32; STEPS],
    max: [u64; STEPS],
    over: [u32; STEPS],
}

impl Cur {
    const fn new() -> Cur {
        Cur { ns: [0; STEPS], n: [0; STEPS], max: [0; STEPS], over: [0; STEPS] }
    }

    fn add(&mut self, step: Step, ns: u64) {
        let i = step as usize;
        self.ns[i] += ns;
        self.n[i] += 1;
        self.max[i] = self.max[i].max(ns);
        self.over[i] += u32::from(ns >= 1_000_000);
    }
}

thread_local! {
    /// A call of this thread is under way.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// This thread is ours (it applies deferred unmappings).
    static OURS: Cell<bool> = const { Cell::new(false) };
    /// [`Notes`] held by this thread.
    static NOTES_DEPTH: Cell<u32> = const { Cell::new(0) };
    static CUR: RefCell<Cur> = const { RefCell::new(Cur::new()) };
}

/// By whose thread (the title's, ours) and step: count, ns, longest, over 1 ms.
static STEP: [[[AtomicU64; 4]; STEPS]; 2] = [const { [const { [const { AtomicU64::new(0) }; 4] }; STEPS] }; 2];
/// By whose thread: calls, pages, ns, ns the thread ran, over 5 ms, over 50 ms,
/// over 100 ms, ns in the calls over 100 ms.
static CALLS: [[AtomicU64; 8]; 2] = [const { [const { AtomicU64::new(0) }; 8] }; 2];
/// The pool discard's holds of the runtime's views lock: count, ns, longest.
static HELD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Mapping calls of the title's threads under way (or waiting to begin).
static IN_CALLS: AtomicU32 = AtomicU32::new(0);
/// The longest call of the window, and its time for the cheap look.
static LONGEST_NS: AtomicU64 = AtomicU64::new(0);
static LONGEST: Mutex<Option<Longest>> = Mutex::new(None);

/// The longest call of a window.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Longest {
    pub kind: &'static str,
    pub at: usize,
    pub pages: usize,
    pub ns: u64,
    /// The thread's processor time in it (kernel and user).
    pub ran_ns: u64,
    pub steps: [u64; STEPS],
    /// When it ended, in ms since the first call.
    pub end_ms: u64,
    pub ours: bool,
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// This thread's processor time so far (kernel and user), in ns.
fn thread_ran_ns() -> u64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
        let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut a, mut b, mut k, mut u) = (z, z, z, z);
        // SAFETY: out pointers of ours, the current thread.
        if unsafe { GetThreadTimes(GetCurrentThread(), &mut a, &mut b, &mut k, &mut u) } == 0 {
            return 0;
        }
        let t = |f: FILETIME| ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) * 100;
        t(k) + t(u)
    }
    #[cfg(not(windows))]
    0
}

/// A mapping call of the title's under way on this thread.
pub struct Call {
    kind: &'static str,
    at: usize,
    pages: usize,
    started: Instant,
    ran: u64,
}

/// A mapping call `kind` at `at` of `pages` pages begins on this thread.
/// `None` with the meter off, or inside another call of this thread (its
/// steps count into that one).
pub fn begin(kind: &'static str, at: usize, pages: usize) -> Option<Call> {
    if !on() || ACTIVE.get() {
        return None;
    }
    ACTIVE.set(true);
    CUR.with_borrow_mut(|c| *c = Cur::new());
    if !OURS.get() {
        IN_CALLS.fetch_add(1, Relaxed);
    }
    #[cfg(not(test))]
    helper();
    Some(Call { kind, at, pages, started: Instant::now(), ran: thread_ran_ns() })
}

impl Call {
    /// The pages the call changes, once known.
    pub fn pages(&mut self, pages: usize) {
        self.pages = pages;
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let ran = thread_ran_ns().saturating_sub(self.ran);
        ACTIVE.set(false);
        NOTES_DEPTH.set(0);
        let ours = OURS.get();
        if !ours {
            IN_CALLS.fetch_sub(1, Relaxed);
        }
        let who = usize::from(ours);
        let steps = CUR.with_borrow(|c| {
            for i in 0..STEPS {
                if c.n[i] != 0 {
                    let s = &STEP[who][i];
                    s[0].fetch_add(u64::from(c.n[i]), Relaxed);
                    s[1].fetch_add(c.ns[i], Relaxed);
                    s[2].fetch_max(c.max[i], Relaxed);
                    s[3].fetch_add(u64::from(c.over[i]), Relaxed);
                }
            }
            c.ns
        });
        let c = &CALLS[who];
        c[0].fetch_add(1, Relaxed);
        c[1].fetch_add(self.pages as u64, Relaxed);
        c[2].fetch_add(ns, Relaxed);
        c[3].fetch_add(ran.min(ns), Relaxed);
        if ns >= 5_000_000 {
            c[4].fetch_add(1, Relaxed);
        }
        if ns >= 50_000_000 {
            c[5].fetch_add(1, Relaxed);
        }
        if ns >= 100_000_000 {
            c[6].fetch_add(1, Relaxed);
            c[7].fetch_add(ns, Relaxed);
        }
        if ns > LONGEST_NS.load(Relaxed) {
            let mut longest = LONGEST.lock().unwrap_or_else(|e| e.into_inner());
            if longest.as_ref().is_none_or(|l| ns > l.ns) {
                LONGEST_NS.store(ns, Relaxed);
                *longest = Some(Longest {
                    kind: self.kind,
                    at: self.at,
                    pages: self.pages,
                    ns,
                    ran_ns: ran.min(ns),
                    steps,
                    end_ms: epoch().elapsed().as_millis() as u64,
                    ours,
                });
            }
        }
    }
}

/// `ns` of `step` in this thread's call, if one is under way.
pub fn add(step: Step, ns: u64) {
    if ACTIVE.get() {
        CUR.with_borrow_mut(|c| c.add(step, ns));
    }
}

/// For [`stop`]: now, inside a call of this thread; else nothing (and no
/// clock read).
#[inline]
pub fn start() -> Option<Instant> {
    ACTIVE.get().then(Instant::now)
}

/// The time since [`start`] is `step`'s.
#[inline]
pub fn stop(step: Step, started: Option<Instant>) {
    if let Some(started) = started {
        add(step, started.elapsed().as_nanos() as u64);
    }
}

/// `step` until dropped.
pub struct Span(Step, Option<Instant>);

/// `step` from now until what this returns is dropped.
#[inline]
pub fn span(step: Step) -> Span {
    Span(step, start())
}

impl Drop for Span {
    fn drop(&mut self) {
        stop(self.0, self.1);
    }
}

/// Runs `f`, a Windows call of a mapping, as `step`: in this thread's call,
/// or (a thread of the pool that maps side by side, `DILIH_MAP_THREADS`) in
/// the window's sums alone.
pub fn sys<T>(step: Step, f: impl FnOnce() -> T) -> T {
    if !on() {
        return f();
    }
    let started = Instant::now();
    let done = f();
    let ns = started.elapsed().as_nanos() as u64;
    if ACTIVE.get() {
        CUR.with_borrow_mut(|c| c.add(step, ns));
    } else {
        let s = &STEP[usize::from(OURS.get())][step as usize];
        s[0].fetch_add(1, Relaxed);
        s[1].fetch_add(ns, Relaxed);
        s[2].fetch_max(ns, Relaxed);
        s[3].fetch_add(u64::from(ns >= 1_000_000), Relaxed);
    }
    done
}

/// Our notes of a change of mapping, until dropped: the outermost on a
/// thread is [`Step::Notes`]; the parts inside are steps of their own.
pub struct Notes(Option<Instant>, bool);

/// See [`Notes`]. Nothing outside a call of this thread.
#[inline]
pub fn notes() -> Notes {
    if !ACTIVE.get() {
        return Notes(None, false);
    }
    let depth = NOTES_DEPTH.get();
    NOTES_DEPTH.set(depth + 1);
    Notes((depth == 0).then(Instant::now), true)
}

impl Drop for Notes {
    fn drop(&mut self) {
        if self.1 && ACTIVE.get() {
            NOTES_DEPTH.set(NOTES_DEPTH.get().saturating_sub(1));
            stop(Step::Notes, self.0);
        }
    }
}

/// This thread is ours: its mapping calls (deferred unmappings applied) are
/// summed apart from the title's.
pub fn worker_thread() {
    OURS.set(true);
}

/// Runs `f` with this thread counted as ours (see [`worker_thread`]), then as
/// it was: for a deferred unmapping a title thread applies itself.
pub fn as_ours<T>(ours: bool, f: impl FnOnce() -> T) -> T {
    let was = OURS.replace(ours);
    let done = f();
    OURS.set(was);
    done
}

/// Mapping calls of the title's threads under way now (0 with the meter
/// off): for work of ours that can wait for a moment without one
/// (`DILIH_MAP_DISCARD_YIELD`).
pub fn calls_under_way() -> u32 {
    IN_CALLS.load(Relaxed)
}

/// The pool discard held the runtime's views lock for `ns`.
pub fn table_held(ns: u64) {
    HELD[0].fetch_add(1, Relaxed);
    HELD[1].fetch_add(ns, Relaxed);
    HELD[2].fetch_max(ns, Relaxed);
}

/// (`DILIH_SECTION_PAGES`, the runtime's `xmem`) Physical-page sections made since the start of
/// split allocations, and the pages of each (0: one section an allocation).
static SECTIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The runtime made `made` more sections of `pages` pages each.
pub fn sections(made: u64, pages: u64) {
    SECTIONS[0].fetch_add(made, Relaxed);
    SECTIONS[1].store(pages, Relaxed);
}

/// What a window counted.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Window {
    pub secs: f64,
    pub calls: [[u64; 8]; 2],
    pub steps: [[[u64; 4]; STEPS]; 2],
    pub longest: Option<Longest>,
    pub held: [u64; 3],
    /// When the window began, in ms since the first call.
    pub began_ms: u64,
    pub free_mb: u64,
    /// Hard faults in the window: ours, every process's (`None`: not known).
    pub hard: Option<(u64, u64)>,
    /// Our memory now, MB: private commit, of it in RAM, the working set,
    /// commit of sections we share (`None`: not known).
    pub ours: Option<[u64; 4]>,
    pub commit: crate::commitahead::Seen,
    /// [`SECTIONS`]: made since the start, pages each.
    pub sections: [u64; 2],
}

fn take() -> Window {
    let swap = |a: &AtomicU64| a.swap(0, Relaxed);
    let longest = LONGEST.lock().unwrap_or_else(|e| e.into_inner()).take();
    LONGEST_NS.store(0, Relaxed);
    Window {
        calls: std::array::from_fn(|w| std::array::from_fn(|i| swap(&CALLS[w][i]))),
        steps: std::array::from_fn(|w| std::array::from_fn(|s| std::array::from_fn(|i| swap(&STEP[w][s][i])))),
        longest,
        held: std::array::from_fn(|i| swap(&HELD[i])),
        sections: [SECTIONS[0].load(Relaxed), SECTIONS[1].load(Relaxed)],
        ..Default::default()
    }
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// A step's part of the line: its name, ms, count, longest, over 1 ms.
fn step_text(step: usize, s: &[u64; 4]) -> String {
    let mut text = format!("{} {:.1} in {}", NAMES[step], ms(s[1]), s[0]);
    if s[2] >= 1_000_000 {
        text.push_str(&format!(" (longest {:.1}, {} over 1 ms)", ms(s[2]), s[3]));
    }
    text
}

/// The notes' parts that took any time, and the rest of the notes.
fn notes_text(ns: &dyn Fn(usize) -> u64, part: &dyn Fn(usize) -> String) -> String {
    let mut parts: Vec<String> = NOTE_PARTS.filter(|&i| ns(i) != 0).map(part).collect();
    let rest = ns(Step::Notes as usize).saturating_sub(NOTE_PARTS.map(ns).sum());
    parts.push(format!("the rest of the notes {:.1}", ms(rest)));
    parts.join(", ")
}

/// The line of `w`.
pub(crate) fn text(w: &Window) -> String {
    let (c, s) = (&w.calls[0], &w.steps[0]);
    let top: u64 = TOP.iter().map(|&t| s[t as usize][1]).sum();
    let mut line = format!(
        "mapping calls by step (DILIH_MAP_SPLIT), last {:.1} s: {} calls of the title's threads, {} pages, {:.1} ms (the threads ran {:.1} ms of it; the rest they waited: locks, the kernel, page-ins); by step, ms: ",
        w.secs,
        c[0],
        c[1],
        ms(c[2]),
        ms(c[3])
    );
    let steps: Vec<String> = TOP
        .iter()
        .map(|&t| {
            let i = t as usize;
            let mut text = step_text(i, &s[i]);
            if t == Step::Notes {
                text.push_str(&format!(" [{}]", notes_text(&|i| s[i][1], &|i| step_text(i, &s[i]))));
            }
            text
        })
        .collect();
    line.push_str(&steps.join("; "));
    line.push_str(&format!(
        "; the rest of the calls (the runtime's books, views kept in the books, what no step counts) {:.1}; calls over 5 ms {}, over 50 ms {}, over 100 ms {} ({:.0} ms in them)",
        ms(c[2].saturating_sub(top)),
        c[4],
        c[5],
        c[6],
        ms(c[7])
    ));
    match &w.longest {
        Some(l) => {
            let mut parts: Vec<String> = TOP
                .iter()
                .filter(|&&t| l.steps[t as usize] != 0)
                .map(|&t| {
                    let i = t as usize;
                    let mut text = format!("{} {:.1}", NAMES[i], ms(l.steps[i]));
                    if t == Step::Notes {
                        text.push_str(&format!(" [{}]", notes_text(&|i| l.steps[i], &|i| format!("{} {:.1}", NAMES[i], ms(l.steps[i])))));
                    }
                    text
                })
                .collect();
            let top: u64 = TOP.iter().map(|&t| l.steps[t as usize]).sum();
            parts.push(format!("the rest {:.1}", ms(l.ns.saturating_sub(top))));
            line.push_str(&format!(
                "; the longest call: {}{} at {:#x}, {} pages, {:.1} ms, ended {:.1} s into the window (its thread ran {:.1} ms): {}",
                l.kind,
                if l.ours { " (on our own thread)" } else { "" },
                l.at,
                l.pages,
                ms(l.ns),
                l.end_ms.saturating_sub(w.began_ms) as f64 / 1e3,
                ms(l.ran_ns),
                parts.join(", ")
            ));
        }
        None => line.push_str("; the longest call: none"),
    }
    let o = &w.calls[1];
    let o_sys: u64 = [Step::Unmap, Step::Split, Step::Map, Step::Commit].iter().map(|&t| w.steps[1][t as usize][1]).sum();
    line.push_str(&format!(
        "; off the title's threads (deferred unmappings, DILIH_MAP_DEFER): {} calls, {} pages, {:.1} ms (Windows calls {:.1}, notes {:.1}; calls over 50 ms {})",
        o[0],
        o[1],
        ms(o[2]),
        ms(o_sys),
        ms(w.steps[1][Step::Notes as usize][1]),
        o[5]
    ));
    line.push_str(&format!(
        "; the pool discard held the views lock {} times, {:.1} ms (longest {:.1}; DILIH_MAP_DISCARD_YIELD)",
        w.held[0],
        ms(w.held[1]),
        ms(w.held[2])
    ));
    match w.hard {
        Some((ours, all)) => line.push_str(&format!("; hard faults: ours {ours}, every process's {all}")),
        None => line.push_str("; hard faults: not known"),
    }
    if let Some([private, private_in_ram, ws, shared]) = w.ours {
        line.push_str(&format!(
            "; our memory: {private} MB private commit, {private_in_ram} MB of it in RAM, {} MB not (never touched, compressed or in the page file); working set {ws} MB; sections' commit {shared} MB",
            private.saturating_sub(private_in_ram)
        ));
    }
    line.push_str(&format!("; free RAM {} MB; {}", w.free_mb, crate::commitahead::seen_text(&w.commit, w.began_ms)));
    // (`DILIH_SECTION_PAGES`) Each Windows call's mean, the measure smaller sections change.
    let us = |t: Step| {
        let [n, ns, ..] = w.steps[0][t as usize];
        if n == 0 { 0.0 } else { ns as f64 / n as f64 / 1e3 }
    };
    line.push_str(&format!("; per call MapViewOfFile3 {:.1} us, UnmapViewOfFile2 {:.1} us; physical-page sections: ", us(Step::Map), us(Step::Unmap)));
    match w.sections {
        [_, 0] => line.push_str("one an allocation (DILIH_SECTION_PAGES off)"),
        [made, pages] => line.push_str(&format!("{made} made, {} MB each (DILIH_SECTION_PAGES={pages})", pages / 16)),
    }
    line
}

/// Hard faults since the start: this process's, and every process's
/// (`SYSTEM_PROCESS_INFORMATION`'s `HardFaultCount`, a u32 each).
#[cfg(windows)]
fn hard_faults(buffer: &mut Vec<u8>) -> Option<(u64, u64)> {
    use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
    /// `SystemProcessInformation`.
    const PROCESSES: i32 = 5;
    /// Offsets in an entry: the next entry, the hard faults, the process id.
    const NEXT: usize = 0;
    const HARD: usize = 0x10;
    const PID: usize = 0x50;
    if buffer.is_empty() {
        buffer.resize(1 << 20, 0);
    }
    let mut wrote = 0u32;
    let mut read = false;
    for _ in 0..4 {
        // SAFETY: a buffer of the size given and a valid out pointer.
        let status = unsafe { NtQuerySystemInformation(PROCESSES, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut wrote) };
        if status >= 0 {
            read = true;
            break;
        }
        // (`STATUS_INFO_LENGTH_MISMATCH`: more processes and threads than fit.)
        if status != 0xC000_0004u32 as i32 || buffer.len() >= 64 << 20 {
            return None;
        }
        buffer.resize((wrote as usize).max(buffer.len()) * 2, 0);
        wrote = 0;
    }
    if !read || wrote == 0 {
        return None;
    }
    let me = std::process::id() as usize;
    let u32_at = |at: usize| buffer.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (mut ours, mut all, mut at) = (None, 0u64, 0usize);
    loop {
        let hard = u32_at(at + HARD)?;
        let pid = buffer.get(at + PID..at + PID + 8).map(|b| usize::from_le_bytes(b.try_into().unwrap_or([0; 8])))?;
        all += u64::from(hard);
        if pid == me {
            ours = Some(u64::from(hard));
        }
        let next = u32_at(at + NEXT)? as usize;
        if next == 0 {
            break;
        }
        at += next;
    }
    ours.map(|ours| (ours, all))
}

#[cfg(not(windows))]
fn hard_faults(_: &mut Vec<u8>) -> Option<(u64, u64)> {
    None
}

/// Our process's memory in MB: private commit, private working set, working
/// set, shared commit (`PROCESS_MEMORY_COUNTERS_EX2`, Windows 10 22H2 on).
#[cfg(windows)]
fn our_memory() -> Option<[u64; 4]> {
    use windows_sys::Win32::System::ProcessStatus::K32GetProcessMemoryInfo;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    #[repr(C)]
    #[derive(Default)]
    struct Ex2 {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota: [usize; 4],
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
        private_working_set: usize,
        shared_commit: u64,
    }
    let mut c = Ex2 { cb: size_of::<Ex2>() as u32, ..Default::default() };
    // SAFETY: a structure of the size given, laid out as the call's EX2 form.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), std::ptr::from_mut(&mut c).cast(), c.cb) } == 0 {
        return None;
    }
    let mb = |bytes: usize| bytes as u64 >> 20;
    Some([mb(c.private_usage), mb(c.private_working_set), mb(c.working_set), c.shared_commit >> 20])
}

#[cfg(not(windows))]
fn our_memory() -> Option<[u64; 4]> {
    None
}

fn free_mb() -> u64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data the call fills in.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a sized structure.
        unsafe { GlobalMemoryStatusEx(&mut m) };
        m.ullAvailPhys >> 20
    }
    #[cfg(not(windows))]
    0
}

/// Starts the thread that says the line and watches the PC's commit (once).
#[cfg_attr(test, allow(dead_code))]
fn helper() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        epoch();
        let _ = std::thread::Builder::new().name("dilih-mapsplit".into()).spawn(|| {
            let mut began = Instant::now();
            let mut buffer = Vec::new();
            let mut hard_before = hard_faults(&mut buffer);
            let mut ahead = crate::commitahead::State::new();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(crate::commitahead::TICK_MS));
                ahead.tick(epoch().elapsed().as_millis() as u64);
                let secs = began.elapsed().as_secs_f64();
                if secs < 5.0 {
                    continue;
                }
                let began_ms = epoch().elapsed().as_millis() as u64 - (secs * 1e3) as u64;
                began = Instant::now();
                let mut w = take();
                let commit = ahead.take_seen();
                let hard_now = hard_faults(&mut buffer);
                w.hard = match (hard_before, hard_now) {
                    (Some(b), Some(n)) => Some((n.0.wrapping_sub(b.0) & 0xffff_ffff, n.1.saturating_sub(b.1))),
                    _ => None,
                };
                hard_before = hard_now;
                if let Some(text) = ahead.line() {
                    tracing::info!(target: "dilih_gpu::commitahead", "{text}");
                }
                if w.calls[0][0] + w.calls[1][0] + w.held[0] == 0 && commit.grew.is_empty() {
                    continue;
                }
                (w.secs, w.began_ms, w.free_mb, w.commit, w.ours) = (secs, began_ms, free_mb(), commit, our_memory());
                tracing::info!("{}", text(&w));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A call's steps land in the window by step, the notes' parts apart
    /// from the notes, a call inside another in the outer one, and the
    /// longest call keeps its own split.
    #[test]
    fn a_call_is_split_by_step_and_the_longest_is_kept() {
        // (Another test's calls may be in the sums: this test's own thread
        // is counted as ours, which nothing else in the tests is.)
        let before = CALLS[1][0].load(Relaxed);
        as_ours(true, || {
            let mut call = begin("XMemMapPhysicalPages", 0x1_0000, 1).expect("the meter is on and no call under way");
            assert!(begin("inner", 0, 1).is_none(), "a call inside another counts into the outer one");
            call.pages(3);
            add(Step::TableWait, 2_000_000);
            sys(Step::Unmap, || std::thread::sleep(std::time::Duration::from_millis(2)));
            {
                let _notes = notes();
                add(Step::GuardsWait, 4_000_000);
                {
                    // (A note inside a note: not the notes' time twice.)
                    let _inner = notes();
                    let _span = span(Step::Views);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(call);
        });
        assert!(start().is_none(), "no call under way: no clock read");
        assert_eq!(CALLS[1][0].load(Relaxed), before + 1);
        let s = |step: Step| STEP[1][step as usize][1].load(Relaxed);
        assert!(s(Step::TableWait) >= 2_000_000);
        assert!(s(Step::Unmap) >= 2_000_000);
        assert!(s(Step::Notes) >= 2_000_000 && s(Step::Notes) < 40_000_000, "the notes once: {}", s(Step::Notes));
        assert!(s(Step::Views) >= 1_000_000);
        assert!(s(Step::GuardsWait) >= 4_000_000);
        let longest = LONGEST.lock().unwrap().clone().expect("a call was the longest");
        if longest.kind == "XMemMapPhysicalPages" && longest.ours {
            assert_eq!(longest.pages, 3);
            assert!(longest.ns >= 60_000_000);
            assert!(longest.steps[Step::Unmap as usize] >= 2_000_000);
            assert!(longest.ran_ns <= longest.ns);
        }
        assert!(CALLS[1][5].load(Relaxed) >= 1, "a call over 50 ms");
    }

    /// Calls of the title's threads under way are counted while they are.
    #[test]
    fn calls_under_way_are_counted_for_who_would_wait() {
        std::thread::spawn(|| {
            let before = calls_under_way();
            let call = begin("XMemMapPhysicalPagesScatter", 0, 0).expect("on");
            assert_eq!(calls_under_way(), before + 1);
            drop(call);
            assert_eq!(calls_under_way(), before);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_line_names_every_step_and_the_longest_call() {
        let mut w = Window { secs: 5.0, began_ms: 10_000, free_mb: 551, hard: Some((120, 1182)), ours: Some([26_300, 14_100, 16_900, 5_900]), ..Default::default() };
        w.calls[0] = [2000, 2800, 1_200_000_000, 80_000_000, 9, 2, 1, 1_113_000_000];
        w.calls[1] = [300, 300, 40_000_000, 30_000_000, 0, 0, 0, 0];
        w.steps[0][Step::Unmap as usize] = [900, 60_000_000, 2_500_000, 3];
        w.steps[0][Step::Map as usize] = [1100, 20_000_000, 400_000, 0];
        w.steps[0][Step::Notes as usize] = [4000, 1_100_000_000, 1_090_000_000, 2];
        w.steps[0][Step::GuardsWait as usize] = [4000, 1_050_000_000, 1_049_000_000, 1];
        w.steps[0][Step::Protect as usize] = [800, 30_000_000, 900_000, 0];
        w.steps[1][Step::Unmap as usize] = [300, 25_000_000, 300_000, 0];
        let mut steps = [0; STEPS];
        steps[Step::Notes as usize] = 1_100_000_000;
        steps[Step::GuardsWait as usize] = 1_049_000_000;
        steps[Step::Map as usize] = 300_000;
        w.longest = Some(Longest {
            kind: "XMemMapPhysicalPagesScatter",
            at: 0x4_2000_0000,
            pages: 64,
            ns: 1_113_000_000,
            ran_ns: 12_000_000,
            steps,
            end_ms: 11_200,
            ours: false,
        });
        w.held = [12, 80_000_000, 30_200_000];
        w.commit = crate::commitahead::Seen { left_mb: 361, least_left_mb: 120, limit_mb: 48_000, grew: vec![(11_000, 1030)] };
        let line = text(&w);
        for part in [
            "last 5.0 s: 2000 calls of the title's threads, 2800 pages, 1200.0 ms (the threads ran 80.0 ms of it",
            "UnmapViewOfFile2 60.0 in 900 (longest 2.5, 3 over 1 ms)",
            "MapViewOfFile3 20.0 in 1100;",
            "our notes 1100.0 in 4000 (longest 1090.0, 2 over 1 ms) [waiting for the guards' lock 1050.0 in 4000 (longest 1049.0, 1 over 1 ms), opening guards (VirtualProtect) 30.0 in 800, the rest of the notes 20.0]",
            "the rest of the calls (the runtime's books, views kept in the books, what no step counts) 20.0",
            "calls over 5 ms 9, over 50 ms 2, over 100 ms 1 (1113 ms in them)",
            "the longest call: XMemMapPhysicalPagesScatter at 0x420000000, 64 pages, 1113.0 ms, ended 1.2 s into the window (its thread ran 12.0 ms): MapViewOfFile3 0.3, our notes 1100.0 [waiting for the guards' lock 1049.0, the rest of the notes 51.0], the rest 12.7",
            "off the title's threads (deferred unmappings, DILIH_MAP_DEFER): 300 calls, 300 pages, 40.0 ms (Windows calls 25.0, notes 0.0",
            "the pool discard held the views lock 12 times, 80.0 ms (longest 30.2",
            "hard faults: ours 120, every process's 1182",
            "our memory: 26300 MB private commit, 14100 MB of it in RAM, 12200 MB not (never touched, compressed or in the page file); working set 16900 MB; sections' commit 5900 MB",
            "free RAM 551 MB",
            "the page files grew 1030 MB 1.0 s into the window",
            "per call MapViewOfFile3 18.2 us, UnmapViewOfFile2 66.7 us; physical-page sections: one an allocation",
        ] {
            assert!(line.contains(part), "{part:?} not in {line}");
        }
        w.sections = [390, 256];
        let line = text(&w);
        assert!(line.contains("physical-page sections: 390 made, 16 MB each (DILIH_SECTION_PAGES=256)"), "{line}");
    }

    /// On this PC: our process is among those Windows lists, and its hard
    /// faults are no more than every process's.
    #[cfg(windows)]
    #[test]
    fn our_hard_faults_are_read_from_the_process_list() {
        let mut buffer = Vec::new();
        let (ours, all) = hard_faults(&mut buffer).expect("the process list is read and holds us");
        assert!(ours <= all, "{ours} of {all}");
        let (again, _) = hard_faults(&mut buffer).expect("read again");
        assert!(again >= ours, "a running total");
    }

    /// On this PC: Windows gives the larger form of the process's memory
    /// counts, and they hang together.
    #[cfg(windows)]
    #[test]
    fn our_memory_is_read_with_its_private_part_in_ram() {
        let [private, private_in_ram, ws, _shared] = our_memory().expect("the EX2 form is given");
        assert!(private > 0 && ws > 0);
        assert!(private_in_ram <= ws, "{private_in_ram} of {ws}");
    }

    /// The meter's cost on a call with four steps: under two microseconds.
    #[test]
    fn a_metered_call_costs_about_a_microsecond() {
        std::thread::spawn(|| {
            worker_thread();
            let n = 20_000;
            let started = Instant::now();
            for _ in 0..n {
                let call = begin("bench", 0, 1);
                for step in [Step::Unmap, Step::Map] {
                    sys(step, || ());
                }
                let _notes = notes();
                let _span = span(Step::Views);
                drop(call);
            }
            let each = started.elapsed().as_nanos() as f64 / f64::from(n);
            println!("a metered call of four steps: {each:.0} ns");
            assert!(each < 20_000.0, "{each} ns a call");
        })
        .join()
        .unwrap();
    }
}
