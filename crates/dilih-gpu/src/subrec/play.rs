//! `dilih replay-bench`: a submit recording run again (`super`).
//!
//! Title memory is made where the recording had it if those addresses are
//! free (else moved, cluster by cluster, 4 MiB aligned): write-watched,
//! guarded views or plain memory, as the copies found it. Copies are made
//! in the PC's memory when a step first names them (with a card side where
//! the run had one; copies in place or on tiled images are left out, their
//! refreshes cost nothing there). Events are taken in order: pages and what
//! shaders wrote go into title memory, each submission is prepared by
//! `crate::host::bench`, and a present ends a frame. The first frames warm
//! the copies up and are not counted.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use super::wire::{self, Event, PAGE, live};
use crate::host::bench::{Bench, BenchStep};
use crate::shadow::Shadow;

const BLOCK: usize = 64 << 10;
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// What `dilih replay-bench` asks for.
#[derive(Clone, Debug)]
pub struct Options {
    /// Frames counted after the warm-up (`None`: all that follow).
    pub frames: Option<usize>,
    /// Frames played first and not counted.
    pub warm: usize,
    /// A file for one line per counted frame.
    pub csv: Option<PathBuf>,
    /// Play even if the memory it takes looks short.
    pub force: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { frames: None, warm: 30, csv: None, force: false }
    }
}

/// How title memory is made, by what the copies found there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// Not write-watched (the kernel refuses to say): copied whole.
    Plain,
    Watched,
    /// A view of a section, guarded by us.
    View,
}

impl Kind {
    fn of(flags: u8) -> Kind {
        if flags & wire::F_GUARDED != 0 {
            Kind::View
        } else if flags & wire::F_UNWATCHED != 0 {
            Kind::Plain
        } else {
            Kind::Watched
        }
    }

    /// Two copies over one block: a guard wins, then the write watch.
    fn with(self, other: Kind) -> Kind {
        self.max(other)
    }
}

/// A stretch of title memory as recorded, of one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Region {
    pub(crate) start: usize,
    pub(crate) len: usize,
    pub(crate) kind: Kind,
}

/// Whether a copy is left out of the replay (in place, on a tiled image).
fn left_out(flags: u8) -> bool {
    flags & (wire::F_IN_PLACE | wire::F_TILED) != 0
}

/// The regions the table's copies and extra ranges need, in 64 KiB blocks.
pub(crate) fn plan(table: &wire::Table) -> Vec<Region> {
    let mut blocks: BTreeMap<usize, Kind> = BTreeMap::new();
    let mut put = |start: usize, len: usize, kind: Kind| {
        if len == 0 {
            return;
        }
        for block in start / BLOCK..(start + len).div_ceil(BLOCK) {
            blocks.entry(block).and_modify(|k| *k = k.with(kind)).or_insert(kind);
        }
    };
    for c in table.copies.values().filter(|c| !left_out(c.first)) {
        put(c.start, c.len, Kind::of(c.last));
    }
    for &(start, len) in &table.extras {
        put(start, len, Kind::Plain);
    }
    let mut regions: Vec<Region> = Vec::new();
    for (block, kind) in blocks {
        match regions.last_mut() {
            Some(r) if r.kind == kind && r.start + r.len == block * BLOCK => r.len += BLOCK,
            _ => regions.push(Region { start: block * BLOCK, len: BLOCK, kind }),
        }
    }
    regions
}

/// Title memory made for the replay, and where recorded addresses went.
struct Memory {
    /// Clusters of touching regions: recorded start, end, the replay's start.
    moved: Vec<(usize, usize, usize)>,
    bytes: usize,
    relocated: usize,
}

impl Memory {
    fn make(regions: &[Region]) -> Result<Memory> {
        let mut clusters: Vec<Vec<Region>> = Vec::new();
        for &r in regions {
            match clusters.last_mut() {
                Some(c) if c.last().is_some_and(|l| l.start + l.len == r.start) => c.push(r),
                _ => clusters.push(vec![r]),
            }
        }
        let mut memory = Memory { moved: Vec::new(), bytes: 0, relocated: 0 };
        for cluster in clusters {
            let (start, end) = (cluster[0].start, cluster.last().map_or(0, |l| l.start + l.len));
            let base = place(&cluster).with_context(|| format!("title memory {start:#x}..{end:#x}"))?;
            if base != start {
                memory.relocated += 1;
            }
            memory.bytes += end - start;
            memory.moved.push((start, end, base));
        }
        Ok(memory)
    }

    /// Where `[at, at + len)` is in the replay, if all of it was made.
    fn range(&self, at: usize, len: usize) -> Option<usize> {
        let i = self.moved.partition_point(|m| m.1 <= at);
        let &(start, end, base) = self.moved.get(i)?;
        (start <= at && at.checked_add(len)? <= end).then(|| base + (at - start))
    }
}

/// Makes a cluster at its recorded address if it is free, else somewhere
/// free (4 MiB aligned); its start in the replay.
fn place(cluster: &[Region]) -> Result<usize> {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree};
    let start = cluster[0].start;
    let size = cluster.iter().map(|r| r.len).sum::<usize>();
    if make_all(cluster, start).is_ok() {
        return Ok(start);
    }
    for _ in 0..8 {
        // SAFETY: a reservation of our own, let go at once: its place is what is asked.
        let base = unsafe {
            let at = VirtualAlloc(std::ptr::null(), size + (4 << 20), MEM_RESERVE, PAGE_NOACCESS) as usize;
            if at == 0 {
                bail!("no room for {} MB of address space", size >> 20);
            }
            VirtualFree(at as *mut _, 0, MEM_RELEASE);
            at.next_multiple_of(4 << 20)
        };
        if make_all(cluster, base).is_ok() {
            return Ok(base);
        }
    }
    bail!("could not be made")
}

/// Makes each region of `cluster` with the cluster at `base`; what was made
/// is given back if one fails.
fn make_all(cluster: &[Region], base: usize) -> Result<()> {
    let start = cluster[0].start;
    let mut made = Vec::new();
    for r in cluster {
        match make(r.kind, base + (r.start - start), r.len) {
            Ok(m) => made.push(m),
            Err(e) => {
                for m in made {
                    unmake(m);
                }
                return Err(e);
            }
        }
    }
    // Told to the watch as the runtime tells it, once all is there.
    for (r, &(_, section)) in cluster.iter().zip(&made) {
        let at = base + (r.start - start);
        match section {
            Some(section) => {
                crate::title_memory_section(section, r.len as u64, true);
                crate::title_memory_remapped(at, r.len);
                crate::title_memory_view(at, r.len, section, 0);
            }
            None => crate::title_memory_allocated(at, r.len),
        }
    }
    Ok(())
}

/// Title memory of `kind` at `at`: its address and, of a view, its section.
fn make(kind: Kind, at: usize, len: usize) -> Result<(usize, Option<usize>)> {
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_RESERVE, MapViewOfFileEx, PAGE_READWRITE, VirtualAlloc,
    };
    // SAFETY: memory and sections of our own, at an address nobody holds (or refused).
    unsafe {
        match kind {
            Kind::View => {
                let section = CreateFileMappingW(
                    -1isize as _,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    (len >> 32) as u32,
                    len as u32,
                    std::ptr::null(),
                );
                if section.is_null() {
                    bail!("no section of {} MB", len >> 20);
                }
                let view = MapViewOfFileEx(section, FILE_MAP_WRITE, 0, 0, len, at as *const _).Value as usize;
                if view != at {
                    windows_sys::Win32::Foundation::CloseHandle(section);
                    bail!("a view at {at:#x} is refused");
                }
                Ok((at, Some(section as usize)))
            }
            Kind::Watched | Kind::Plain => {
                let watch = if kind == Kind::Watched { MEM_WRITE_WATCH } else { 0 };
                let got = VirtualAlloc(at as *const _, len, MEM_RESERVE | MEM_COMMIT | watch, PAGE_READWRITE) as usize;
                if got != at {
                    bail!("memory at {at:#x} is refused");
                }
                Ok((at, None))
            }
        }
    }
}

fn unmake((at, section): (usize, Option<usize>)) {
    use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, MEM_RELEASE, UnmapViewOfFile, VirtualFree};
    // SAFETY: what `make` made, nothing else holds it.
    unsafe {
        match section {
            Some(section) => {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ });
                windows_sys::Win32::Foundation::CloseHandle(section as _);
            }
            None => {
                VirtualFree(at as *mut _, 0, MEM_RELEASE);
            }
        }
    }
}

/// Memory of the bench's own (copies, scratch), never given back.
fn own(len: usize) -> Result<*mut u8> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    // SAFETY: a plain allocation.
    let at = unsafe { VirtualAlloc(std::ptr::null(), len.max(1), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    if at.is_null() {
        bail!("no memory for {} MB", len >> 20);
    }
    Ok(at.cast())
}

/// Physical memory free now.
fn free_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a structure of the size it says.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return u64::MAX;
    }
    status.ullAvailPhys
}

/// The recording in `folder`: the folder itself, or its newest `rec-*`.
fn recording_in(folder: &Path) -> Result<PathBuf> {
    if folder.join("steps.bin").exists() {
        return Ok(folder.to_path_buf());
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
        .with_context(|| format!("{}", folder.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("steps.bin").exists())
        .collect();
    found.sort();
    found.pop().with_context(|| format!("no recording (steps.bin) in {}", folder.display()))
}

/// One frame as the bench played it: the host's parts and copies, the
/// hooks' counts, the bench's own time putting writes in.
#[derive(Clone, Copy, Default)]
struct Frame {
    /// Asking, finding, under flights, the lists' steps, snapshots (ns).
    parts: [u64; 5],
    /// Copies: microseconds on all threads, bytes.
    copies: [u64; 2],
    counts: [u64; live::N],
    submissions: u64,
    steps: u64,
    apply_ns: u64,
}

impl Frame {
    /// The submitting thread's time, as the run's line has it.
    fn total_ns(&self) -> u64 {
        self.parts[0] + self.parts[2] + self.parts[3] + self.parts[4]
    }
}

/// What was not played, by kind.
#[derive(Default)]
struct Skipped {
    textures: u64,
    planes: u64,
    placed: u64,
    taken: u64,
    in_place: u64,
    unknown_copy: u64,
    outside: u64,
    pages_outside: u64,
}

/// The copies by recorded id.
struct Copies<'a> {
    table: &'a wire::Table,
    made: HashMap<u64, Option<Arc<Shadow>>>,
    bytes: usize,
    late: (u64, usize),
}

impl Copies<'_> {
    fn get(&mut self, id: u64, memory: &Memory, warm: bool, skipped: &mut Skipped) -> Result<Option<Arc<Shadow>>> {
        if let Some(made) = self.made.get(&id) {
            if made.is_none() {
                skipped.in_place += 1;
            }
            return Ok(made.clone());
        }
        let Some(info) = self.table.copies.get(&id) else {
            skipped.unknown_copy += 1;
            return Ok(None);
        };
        let copy = if left_out(info.first) {
            skipped.in_place += 1;
            None
        } else if let Some(at) = memory.range(info.start, info.len) {
            let data = own(info.len)?;
            self.bytes += info.len;
            if !warm {
                self.late.0 += 1;
                self.late.1 += info.len;
            }
            Some(Shadow::unbacked(at as u64, data, info.len as u64, info.first & wire::F_CARD != 0))
        } else {
            skipped.outside += 1;
            None
        };
        self.made.insert(id, copy.clone());
        Ok(copy)
    }
}

/// Puts a page into title memory: its bytes, or one byte as it was.
fn put_page(at: usize, bytes: Option<&[u8]>) {
    // SAFETY: title memory the bench made; a guard's fault is taken by the
    // watch's handler, as the title's are.
    unsafe {
        match bytes {
            Some(bytes) => std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, PAGE),
            None => {
                let p = at as *mut u8;
                p.write_volatile(p.read_volatile());
            }
        }
    }
}

/// What shaders wrote, put in as the host lands it: told, the pages that
/// differ written, told again.
fn put_landed(at: usize, bytes: &[u8]) {
    crate::watch::landing(at, bytes.len());
    let mut from = 0;
    while from < bytes.len() {
        let n = (PAGE - (at + from) % PAGE).min(bytes.len() - from);
        // SAFETY: title memory the bench made, as above.
        unsafe {
            let now = std::slice::from_raw_parts((at + from) as *const u8, n);
            if now != &bytes[from..from + n] {
                std::ptr::copy_nonoverlapping(bytes[from..].as_ptr(), (at + from) as *mut u8, n);
            }
        }
        from += n;
    }
    crate::knownwrites::landed(at, bytes.len());
}

fn ms(ns: f64) -> f64 {
    ns / 1e6
}

/// Mean, median, p99 and largest of `v`.
fn spread(mut v: Vec<f64>) -> [f64; 4] {
    if v.is_empty() {
        return [0.0; 4];
    }
    v.sort_by(f64::total_cmp);
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    [v.iter().sum::<f64>() / v.len() as f64, at(0.5), at(0.99), v[v.len() - 1]]
}

/// Plays the recording in `folder` (or its newest under it) and returns the report.
pub fn play(folder: &Path, options: &Options) -> Result<String> {
    Ok(run(folder, options)?.text)
}

/// A replay's report, and its comparison with the recorded run by row:
/// (name, the run's, the replay's), per frame.
pub(crate) struct Played {
    pub(crate) text: String,
    #[cfg_attr(not(test), expect(dead_code, reason = "the tests read it"))]
    pub(crate) compared: Vec<(&'static str, f64, f64)>,
}

pub(crate) fn run(folder: &Path, options: &Options) -> Result<Played> {
    let folder = recording_in(folder)?;
    let table = wire::Table::read(&std::fs::read(folder.join("copies.bin")).context("copies.bin")?);
    let regions = plan(&table);
    let title_bytes: usize = regions.iter().map(|r| r.len).sum();
    let copy_bytes: usize = table.copies.values().filter(|c| !left_out(c.first)).map(|c| c.len).sum();
    let need = (title_bytes + copy_bytes) as u64;
    let free = free_memory();
    if need + (4 << 30) > free && !options.force {
        bail!(
            "the replay takes up to {:.1} GB of memory ({:.1} GB title memory, {:.1} GB copies) and {:.1} GB is free; \
             close something or pass --force",
            need as f64 / 1e9,
            title_bytes as f64 / 1e9,
            copy_bytes as f64 / 1e9,
            free as f64 / 1e9
        );
    }
    // The fault handler and the safe copy, as the run has them.
    crate::safecopy::on();
    let mut bench = Bench::new().map_err(anyhow::Error::msg)?;
    let memory = Memory::make(&regions)?;
    super::playing();
    let mut copies = Copies { table: &table, made: HashMap::new(), bytes: 0, late: (0, 0) };
    let mut skipped = Skipped::default();
    let mut scratch: (*mut u8, usize) = (std::ptr::null_mut(), 0);

    let file = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(folder.join("steps.bin")).context("steps.bin")?);
    let mut chunks = wire::Chunks::new(file)?;
    let mut raw = Vec::new();
    let mut frames: Vec<Frame> = Vec::new();
    let mut frame = Frame::default();
    // Lines of the run: (frame index after it, frames it covers, values).
    let mut lines: Vec<(usize, f64, Vec<u64>)> = Vec::new();
    let end = options.frames.map(|n| options.warm + n);
    let began = Instant::now();
    super::take_counts();
    // (`DILIH_COPY_FANOUT`) Its counters over the counted frames.
    let mut counted_from = (options.warm == 0).then(Instant::now);
    crate::shadow::fanout::take_counts();
    crate::shadow::fanout::take_where();
    crate::shadow::handoff::take();
    'chunks: while chunks.next(&mut raw)? {
        let mut g = wire::Get::new(&raw);
        while let Some(event) = Event::next(&mut g) {
            let Ok(event) = event else {
                bail!("a cut or unknown event in steps.bin");
            };
            let warm = frames.len() < options.warm;
            match event {
                Event::Pages(pages) => {
                    let t = Instant::now();
                    for (at, bytes) in pages {
                        match memory.range(at, PAGE) {
                            Some(at) => put_page(at, bytes),
                            None => skipped.pages_outside += 1,
                        }
                    }
                    frame.apply_ns += t.elapsed().as_nanos() as u64;
                }
                Event::Landed(at, bytes) => {
                    let t = Instant::now();
                    match memory.range(at, bytes.len()) {
                        Some(at) => put_landed(at, bytes),
                        None => skipped.pages_outside += 1,
                    }
                    frame.apply_ns += t.elapsed().as_nanos() as u64;
                }
                Event::Submit(sub) => {
                    let mut lists = Vec::with_capacity(sub.lists.len());
                    for list in &sub.lists {
                        let mut steps = Vec::with_capacity(list.len());
                        for &step in list {
                            frame.steps += 1;
                            let played = match step {
                                wire::Step::Refresh(id, at, n) | wire::Step::Write(id, at, n) => {
                                    let copy = copies.get(id, &memory, warm, &mut skipped)?;
                                    let at = copy.as_ref().and(memory.range(at, n.max(1)));
                                    match (copy, at) {
                                        (Some(copy), Some(at)) if matches!(step, wire::Step::Refresh(..)) => {
                                            Some(BenchStep::Refresh(copy, at, n))
                                        }
                                        (Some(copy), Some(at)) => Some(BenchStep::Write(copy, at, n)),
                                        _ => None,
                                    }
                                }
                                wire::Step::Copy(dst, src, n) => match (memory.range(dst, n), memory.range(src, n)) {
                                    (Some(dst), Some(src)) => Some(BenchStep::Copy(dst, src, n)),
                                    _ => {
                                        skipped.outside += 1;
                                        None
                                    }
                                },
                                wire::Step::Fill(src, n) => {
                                    if scratch.1 < n {
                                        scratch = (own(n.next_multiple_of(BLOCK))?, n.next_multiple_of(BLOCK));
                                    }
                                    match memory.range(src, n) {
                                        Some(src) => Some(BenchStep::Fill(scratch.0 as usize, src, n)),
                                        None => {
                                            skipped.outside += 1;
                                            None
                                        }
                                    }
                                }
                                wire::Step::Run => Some(BenchStep::Run),
                                wire::Step::Host(from, to) if from < to => match memory.range(from, to - from) {
                                    Some(from2) => Some(BenchStep::Host(from2, from2 + (to - from))),
                                    None => Some(BenchStep::Host(0, 0)),
                                },
                                wire::Step::Host(..) => Some(BenchStep::Host(0, 0)),
                                wire::Step::Texture => {
                                    skipped.textures += 1;
                                    None
                                }
                                wire::Step::Plane => {
                                    skipped.planes += 1;
                                    None
                                }
                                wire::Step::Placed(_) => {
                                    skipped.placed += 1;
                                    None
                                }
                                wire::Step::Taken => {
                                    skipped.taken += 1;
                                    None
                                }
                            };
                            steps.extend(played);
                        }
                        lists.push(steps);
                    }
                    let (parts, copied) = (crate::host::bench::parts(), crate::host::bench::copies());
                    bench.submit(sub.number, &sub.parts, &lists).map_err(anyhow::Error::msg)?;
                    let (parts2, copied2) = (crate::host::bench::parts(), crate::host::bench::copies());
                    for i in 0..5 {
                        frame.parts[i] += parts2[i] - parts[i];
                    }
                    for i in 0..2 {
                        frame.copies[i] += copied2[i] - copied[i];
                    }
                    frame.submissions += 1;
                }
                Event::Present(_) => {
                    frame.counts = super::take_counts();
                    frames.push(std::mem::take(&mut frame));
                    if frames.len() == options.warm {
                        crate::shadow::fanout::take_counts();
                        crate::shadow::fanout::take_where();
                        crate::shadow::handoff::take();
                        counted_from = Some(Instant::now());
                    }
                    if end.is_some_and(|end| frames.len() >= end) {
                        break 'chunks;
                    }
                }
                Event::Live(n, values) => lines.push((frames.len(), n, values)),
            }
        }
    }
    let wall = began.elapsed();
    let fanned = crate::shadow::fanout::take_counts();
    let fanned_where = crate::shadow::fanout::take_where();
    let handoff = crate::shadow::handoff::take();
    let counted = &frames[options.warm.min(frames.len())..];
    if counted.is_empty() {
        bail!("the recording has {} frames, no more than the {} warm-up frames", frames.len(), options.warm);
    }
    if let Some(csv) = &options.csv {
        let mut text = String::from("frame,total_ms,ask_ms,find_ms,steps_ms,snapshots_ms,copy_ms_all_threads,copy_mb,asks,asked_pages,ask_ms_kernel,faults,submissions,apply_ms\n");
        for (i, f) in counted.iter().enumerate() {
            text.push_str(&format!(
                "{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{:.3},{},{},{:.3}\n",
                options.warm + i,
                ms(f.total_ns() as f64),
                ms(f.parts[0] as f64),
                ms(f.parts[1] as f64),
                ms(f.parts[3] as f64),
                ms(f.parts[4] as f64),
                f.copies[0] as f64 / 1e3,
                f.copies[1] as f64 / 1e6,
                f.counts[live::ASKS],
                f.counts[live::ASKED_PAGES],
                ms(f.counts[live::ASK_NS] as f64),
                f.counts[live::FAULTS],
                f.submissions,
                ms(f.apply_ns as f64),
            ));
        }
        std::fs::write(csv, text).with_context(|| format!("{}", csv.display()))?;
    }

    let mut out = String::new();
    let info = std::fs::read_to_string(folder.join("info.txt")).unwrap_or_default();
    let recorded_frames = info.lines().find_map(|l| l.strip_prefix("frames=")).unwrap_or("?");
    out.push_str(&format!("submit bench: {}\n", folder.display()));
    out.push_str(&format!(
        "recording: {recorded_frames} frames{}; played {} frames ({} warm-up, {} counted) in {:.1} s\n",
        if info.contains("complete=1") { "" } else { " (not finished: info.txt has no end)" },
        frames.len(),
        options.warm.min(frames.len()),
        counted.len(),
        wall.as_secs_f64()
    ));
    out.push_str(&format!(
        "title memory: {} regions, {:.2} GB ({} clusters moved); copies made {} ({:.2} GB), {} of them after the warm-up ({:.1} MB)\n",
        regions.len(),
        memory.bytes as f64 / 1e9,
        memory.relocated,
        copies.made.values().filter(|c| c.is_some()).count(),
        copies.bytes as f64 / 1e9,
        copies.late.0,
        copies.late.1 as f64 / 1e6
    ));
    out.push_str("\nper counted frame                                      mean      p50      p99      max\n");
    let row = |out: &mut String, name: &str, v: Vec<f64>| {
        let [mean, p50, p99, max] = spread(v);
        out.push_str(&format!("  {name:<50} {mean:>8.2} {p50:>8.2} {p99:>8.2} {max:>8.2}\n"));
    };
    let of = |f: fn(&Frame) -> f64| counted.iter().map(f).collect::<Vec<f64>>();
    row(&mut out, "submitting thread, preparing (ms)", of(|f| ms(f.total_ns() as f64)));
    row(&mut out, "  asking the write watch (ms)", of(|f| ms(f.parts[0] as f64)));
    row(&mut out, "    of it finding what to ask (ms)", of(|f| ms(f.parts[1] as f64)));
    row(&mut out, "  the lists' steps: refreshes, copies, flushes (ms)", of(|f| ms(f.parts[3] as f64)));
    row(&mut out, "  snapshots (ms)", of(|f| ms(f.parts[4] as f64)));
    row(&mut out, "copy work, all threads (ms)", of(|f| f.copies[0] as f64 / 1e3));
    row(&mut out, "copied (MB)", of(|f| f.copies[1] as f64 / 1e6));
    row(&mut out, "write-watch calls", of(|f| f.counts[live::ASKS] as f64));
    row(&mut out, "  4 KiB pages they answered", of(|f| f.counts[live::ASKED_PAGES] as f64));
    row(&mut out, "  their time in the kernel (ms)", of(|f| ms(f.counts[live::ASK_NS] as f64)));
    row(&mut out, "guard faults", of(|f| f.counts[live::FAULTS] as f64));
    row(&mut out, "submissions", of(|f| f.submissions as f64));
    row(&mut out, "steps", of(|f| f.steps as f64));
    row(&mut out, "bench: putting the title's writes in (ms, not counted)", of(|f| ms(f.apply_ns as f64)));
    out.push_str("  the card: nothing sent (stage 1: no lists run, no card idle time)\n");
    let secs = counted_from.map_or(0.0, |t| t.elapsed().as_secs_f64());
    out.push_str(&format!("  {}\n", crate::shadow::fanout::text(&fanned, counted.len() as f64, secs)));
    let w = crate::shadow::fanout::where_text(&fanned_where, counted.len() as f64);
    if !w.is_empty() {
        out.push_str(&format!("  {w}\n"));
    }
    let h = crate::shadow::handoff::text(&handoff, counted.len() as f64);
    if !h.is_empty() {
        out.push_str(&format!("  {h}\n"));
    }
    let s = &skipped;
    out.push_str(&format!(
        "not played: texture refreshes {}, movie planes {}, copies at their place {}, steps done on the card {}, \
         steps of copies in place or tiled {}, of copies not in the table {}, outside title memory made {}, pages outside {}\n",
        s.textures, s.planes, s.placed, s.taken, s.in_place, s.unknown_copy, s.outside, s.pages_outside
    ));

    // The run's lines that lie wholly in the counted frames, against the same frames played.
    let from = options.warm;
    let covered: Vec<&(usize, f64, Vec<u64>)> =
        lines.iter().filter(|(at, n, v)| v.len() >= live::N && *at <= frames.len() && (*at as f64 - n) >= from as f64).collect();
    if covered.is_empty() {
        out.push_str("\nno line of the recorded run lies wholly in the counted frames: nothing to compare with\n");
        return Ok(Played { text: out, compared: Vec::new() });
    }
    let mut run = [0f64; live::N];
    let mut run_frames = 0.0f64;
    let mut played = Frame::default();
    let mut played_frames = 0.0f64;
    for (at, n, v) in &covered {
        run_frames += n;
        for i in 0..live::N {
            run[i] += v[i] as f64;
        }
        let first = (*at as f64 - n).round().max(0.0) as usize;
        for f in &frames[first..*at] {
            played_frames += 1.0;
            for i in 0..5 {
                played.parts[i] += f.parts[i];
            }
            for i in 0..2 {
                played.copies[i] += f.copies[i];
            }
            for i in 0..live::N {
                played.counts[i] += f.counts[i];
            }
            played.submissions += f.submissions;
        }
    }
    let (rf, pf) = (run_frames.max(1.0), played_frames.max(1.0));
    out.push_str(&format!(
        "\nagainst the recorded run: {} of its lines, {:.0} frames                 run   replay\n",
        covered.len(),
        run_frames
    ));
    let mut compared = Vec::new();
    let mut cmp = |name: &'static str, recorded: f64, replay: f64| {
        out.push_str(&format!("  {name:<58} {recorded:>8.2} {replay:>8.2}\n"));
        compared.push((name, recorded, replay));
    };
    let p = |i: usize| played.parts[i] as f64 / pf / 1e6;
    let r = |i: usize| run[i] / rf;
    cmp("asking the write watch (ms)", r(live::ASK) / 1e6, p(0));
    cmp("  the run's, less the recorder's reads in its answers (ms)", (r(live::ASK) - r(live::RECORDER_ASK_NS)).max(0.0) / 1e6, p(0));
    cmp("  of it finding what to ask (ms)", r(live::FIND) / 1e6, p(1));
    cmp("the lists' steps, the run's less its preludes (ms)", (r(live::STEPS) - r(live::PRELUDE_NS)) / 1e6, p(3));
    cmp("snapshots (ms)", r(live::SNAPSHOTS) / 1e6, p(4));
    cmp("copy work, all threads (ms)", r(live::COPY_US) / 1e3, played.copies[0] as f64 / pf / 1e3);
    cmp("copied (MB)", r(live::COPY_BYTES) / 1e6, played.copies[1] as f64 / pf / 1e6);
    cmp("write-watch calls", r(live::ASKS), played.counts[live::ASKS] as f64 / pf);
    cmp("  4 KiB pages they answered", r(live::ASKED_PAGES), played.counts[live::ASKED_PAGES] as f64 / pf);
    cmp("  their time in the kernel (ms)", r(live::ASK_NS) / 1e6, played.counts[live::ASK_NS] as f64 / pf / 1e6);
    cmp("guard faults", r(live::FAULTS), played.counts[live::FAULTS] as f64 / pf);
    cmp("submissions", r(live::SUBMISSIONS), played.submissions as f64 / pf);
    out.push_str(&format!(
        "  (the run: its preludes {:.2} ms, texture refreshes on all threads {:.2} ms, the recorder's own time {:.2} ms a frame)\n",
        r(live::PRELUDE_NS) / 1e6,
        r(live::TEXTURE_US) / 1e3,
        r(live::RECORDER_NS) / 1e6
    ));
    Ok(Played { text: out, compared })
}
