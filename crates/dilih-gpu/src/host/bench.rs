//! The submit bench's side in the host (`crate::subrec`): a submission's
//! steps written down as it is about to be prepared, the run's line, and a
//! recorded submission prepared again by the same code with nothing sent to
//! the card.
//!
//! [`prepare`] follows [`super::Host::submit`] from "gathering what to ask about" to
//! the snapshots, leaving out what needs the card or the title (flights,
//! steps done on the card, preludes, uploads claimed). Keep the two in step:
//! a change there that the bench should see goes here too.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{Batch, Deferred, HostList, SPLIT, Split, Step, ahead_of_writes, digest, overlap, refresh_front};
use crate::shadow::Shadow;
use crate::subrec::wire::{self, live};

/// What the recording knows a copy by.
fn key(copy: &Arc<Shadow>) -> crate::subrec::CopyKey {
    let (start, len) = copy.span();
    let flags = [
        (copy.carded(), wire::F_CARD),
        (copy.is_guarded(), wire::F_GUARDED),
        (copy.unwatched(), wire::F_UNWATCHED),
        (copy.in_place(), wire::F_IN_PLACE),
        (copy.tiled(), wire::F_TILED),
        (copy.bar_copy(), wire::F_BAR),
    ]
    .iter()
    .filter(|f| f.0)
    .fold(0, |all, f| all | f.1);
    (copy.id(), start as usize, len as usize, flags)
}

/// Writes down the steps of `runs` (`DILIH_SUBMIT_RECORD`); `taken`: the
/// copies and fills done on the card.
pub(super) fn record(number: u64, runs: &[&HostList], parts: &[usize], taken: impl Fn(&HostList, usize) -> bool) {
    let mut sub = crate::subrec::Sub::new(number, parts);
    for list in runs {
        sub.list();
        let deferred = list.deferred();
        for (i, step) in deferred.copies.iter().enumerate() {
            match step {
                Step::Refresh(copy, at, n) => sub.refresh(key(copy), *at, *n),
                Step::GpuWrite(copy, at, n) => sub.write(key(copy), *at, *n),
                Step::Copy(..) | Step::Fill(..) if taken(list, i) => sub.taken(),
                &Step::Copy(dst, src, n) => sub.title_copy(dst, src, n),
                &Step::Fill(_, src, n, _) => sub.fill(src, n),
                Step::Run(_) => sub.run(),
                &Step::Host(_, (from, to)) => sub.host(from, to),
                Step::Texture(_) => sub.texture(),
                Step::Plane(..) => sub.plane(),
                Step::Placed(p) => sub.placed(p.len),
            }
        }
    }
    crate::subrec::submitted(sub);
}

/// The run's line (`DILIH_SUBMIT_RECORD`): the submitting thread's parts
/// before the line takes them, and the copies' and textures' per frame.
pub(super) fn live(frames: f64, copy_ms: f64, copy_mb: f64, texture_ms: f64) {
    let mut values = [0u64; live::N];
    for (i, part) in [(live::ASK, 0), (live::FIND, 8), (live::UNDER, 1), (live::STEPS, 2), (live::SNAPSHOTS, 3)] {
        values[i] = SPLIT[part].load(Ordering::Relaxed);
    }
    values[live::COPY_US] = (copy_ms * 1e3 * frames) as u64;
    values[live::COPY_BYTES] = (copy_mb * 1e6 * frames) as u64;
    values[live::TEXTURE_US] = (texture_ms * 1e3 * frames) as u64;
    crate::subrec::live_line(frames, values);
}

/// The submitting thread's parts as counted so far: asking, finding what to
/// ask, title bytes under flights' writes, the lists' steps, snapshots
/// (nanoseconds; the bench takes differences).
pub(crate) fn parts() -> [u64; 5] {
    [0, 8, 1, 2, 3].map(|i| SPLIT[i].load(Ordering::Relaxed))
}

/// The copies' time (microseconds, on all threads) and bytes so far.
pub(crate) fn copies() -> [u64; 2] {
    [0, 1].map(|i| super::PREPARING[i].load(Ordering::Relaxed))
}

/// A recorded step with the bench's copies and addresses.
pub(crate) enum BenchStep {
    Refresh(Arc<Shadow>, usize, usize),
    Write(Arc<Shadow>, usize, usize),
    Copy(usize, usize, usize),
    /// Into the bench's scratch memory (destination, source, bytes).
    Fill(usize, usize, usize),
    Run,
    Host(usize, usize),
}

/// Host lists the bench's submissions are given in.
pub(crate) struct Bench {
    lists: Vec<HostList>,
}

impl Bench {
    /// Needs the host's device: its lists are D3D12 lists, never sent.
    pub(crate) fn new() -> Result<Bench, String> {
        super::host().ok_or("no D3D12 device for the host's lists")?;
        Ok(Bench { lists: Vec::new() })
    }

    /// Prepares a submission of `lists` as [`prepare`] does; then what the
    /// steps declared that shaders write is done with, as if the card wrote
    /// nothing.
    pub(crate) fn submit(&mut self, number: u64, parts: &[usize], lists: &[Vec<BenchStep>]) -> Result<(), String> {
        let host = super::host().ok_or("no D3D12 device")?;
        while self.lists.len() < lists.len() {
            self.lists.push(host.make_list().map_err(|e| format!("a host list: {e}"))?);
        }
        for (list, steps) in self.lists.iter().zip(lists) {
            for step in steps {
                match step {
                    BenchStep::Refresh(copy, at, n) => list.defer_refresh(copy, *at, *n),
                    BenchStep::Write(copy, at, n) => list.defer_gpu_write(copy, *at, *n),
                    &BenchStep::Copy(dst, src, n) => list.defer_copy(dst as *mut u8, src as *const u8, n),
                    &BenchStep::Fill(dst, src, n) => list.defer_fill(dst as *mut u8, src as *const u8, n),
                    BenchStep::Run => list.defer(|| {}),
                    &BenchStep::Host(from, to) if from < to => list.defer_host_read(from, to - from, || {}),
                    BenchStep::Host(..) => list.defer_host(|| {}),
                }
            }
        }
        let runs: Vec<&HostList> = self.lists[..lists.len()].iter().collect();
        prepare(&runs, parts, number);
        let mut written: HashMap<usize, (Arc<Shadow>, Vec<(usize, usize)>)> = HashMap::new();
        for step in lists.iter().flatten() {
            if let BenchStep::Write(copy, at, n) = step {
                let entry = written.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), Vec::new()));
                entry.1.push((*at, *at + *n));
            }
        }
        for (copy, mut ranges) in written.into_values() {
            ranges.sort_unstable();
            ranges.dedup();
            copy.copy_back_done(&ranges);
        }
        for list in runs {
            *list.deferred() = Deferred::default();
        }
        Ok(())
    }
}

/// [`super::Host::submit`]'s preparing of `runs`, from the asking to the snapshots,
/// counted into [`SPLIT`] as there.
fn prepare(runs: &[&HostList], parts: &[usize], number: u64) {
    let ask_spans = |runs: &[&HostList]| digest::spans(runs, Shadow::asked_ahead);
    crate::shadow::preparing(number);
    // (`DILIH_ASK_FIRST`) Begun ahead of the steps and waited for before them, as there.
    let asked_first = crate::watch::first().then(|| crate::watch::ask_first(ask_spans(runs)));
    if let Some(first) = &asked_first {
        first.wait();
    }
    let mut batch = Batch::default();
    let split = Split::begin();
    if crate::watch::once() {
        let ranges = ask_spans(runs);
        SPLIT[8].fetch_add(split.so_far(), Ordering::Relaxed);
        match asked_first {
            Some(_) => {
                use crate::watch::ASKED_FIRST;
                ASKED_FIRST[0].fetch_add(1, Ordering::Relaxed);
                if crate::watch::ask_more(&ranges) {
                    ASKED_FIRST[2].fetch_add(1, Ordering::Relaxed);
                }
            }
            None => crate::watch::ask_once(&ranges),
        }
        if crate::watch::ask_once_guards() != 0 {
            crate::watch::ask_once_guarded(&digest::spans(runs, Shadow::is_guarded));
        }
        split.part(0);
    }
    split.part(1);
    if refresh_front() {
        batch.refresh_front(runs, parts);
    } else if ahead_of_writes() {
        batch.refresh_ahead(runs, |_, _| false);
    }
    batch.submission = number;
    for list in runs {
        if batch.front_task.is_some() && batch.owes(list) {
            batch.join_front(overlap::TWICE);
        }
        list.run_deferred(&mut batch, &[], |_| false);
    }
    batch.join_front(overlap::END);
    batch.fill();
    batch.flush();
    crate::watch::ask_once_end();
    split.part(2);
    crate::shadow::take_snapshots();
    split.part(3);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_RESERVE, MapViewOfFile, PAGE_READWRITE, VirtualAlloc,
    };

    const MB: usize = 1 << 20;

    /// Title memory of the test's own: write-watched, or a guarded view.
    fn title(len: usize, view: bool) -> usize {
        // SAFETY: plain allocations, told to the watch as the runtime tells them.
        unsafe {
            if view {
                let section =
                    CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, len as u32, std::ptr::null());
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len).Value as usize;
                crate::title_memory_section(section as usize, len as u64, true);
                crate::title_memory_remapped(at, len);
                crate::title_memory_view(at, len, section as usize, 0);
                at
            } else {
                let at = VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | 0x20_0000, PAGE_READWRITE) as usize;
                crate::title_memory_allocated(at, len);
                at
            }
        }
    }

    fn memory(len: usize) -> *mut u8 {
        // SAFETY: a plain allocation.
        unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() }
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n
        }
    }

    /// A run of made-up frames recorded as a game run is (the title writes,
    /// each submission is prepared and then written down, a line every ten
    /// frames), then played: the replay asks the write watch, takes the same
    /// pages and copies as many bytes as the run did.
    #[test]
    fn a_recording_plays_back_the_same_work() {
        let Some(host) = super::super::host() else {
            eprintln!("no D3D12 device: skipped");
            return;
        };
        crate::safecopy::on();
        let dir = tempfile::tempdir().unwrap();
        let folder = crate::subrec::arm_kept(dir.path(), 0.0, 1e9, 0).unwrap();
        crate::subrec::begin();
        assert!(crate::subrec::recording());

        let regions = [title(4 * MB, false), title(2 * MB, true)];
        let copies = [
            Shadow::unbacked(regions[0] as u64, memory(4 * MB), 4 * MB as u64, false),
            Shadow::unbacked(regions[1] as u64, memory(2 * MB), 2 * MB as u64, false),
            Shadow::unbacked((regions[0] + MB) as u64, memory(MB), MB as u64, true),
        ];
        let lists = [host.make_list().unwrap(), host.make_list().unwrap()];
        let mut random = Random(0x5eed_1234_9876_4321);
        let mut number = 1_000_000;
        for frame in 0..60 {
            for _ in 0..3 {
                for _ in 0..12 {
                    let region = random.below(2);
                    let len = if region == 0 { 4 * MB } else { 2 * MB };
                    let at = regions[region] + random.below(len - 64);
                    for i in 0..1 + random.below(48) {
                        // SAFETY: title memory of the test's own.
                        unsafe { ((at + i) as *mut u8).write_volatile(random.below(256) as u8) };
                    }
                }
                for list in &lists {
                    for (i, copy) in copies.iter().enumerate() {
                        let (start, len) = copy.span();
                        let from = random.below(len as usize / 2);
                        list.defer_refresh(copy, start as usize + from, len as usize - from);
                        if i == 2 && random.below(3) == 0 {
                            list.defer_gpu_write(copy, start as usize + from, 4096);
                        }
                    }
                }
                number += 1;
                let runs: Vec<&HostList> = lists.iter().collect();
                prepare(&runs, &[], number);
                record(number, &runs, &[], |_, _| false);
                for copy in &copies[2..] {
                    let mut ranges = Vec::new();
                    for list in &runs {
                        for step in &list.deferred().copies {
                            if let Step::GpuWrite(_, at, n) = step {
                                ranges.push((*at, *at + *n));
                            }
                        }
                    }
                    ranges.sort_unstable();
                    ranges.dedup();
                    copy.copy_back_done(&ranges);
                }
                for list in &runs {
                    *list.deferred() = Deferred::default();
                }
            }
            crate::subrec::presented();
            if frame % 10 == 9 {
                // As the run's line has them: taken once a line.
                let [copy_us, copy_bytes] = [0, 1].map(|i| super::super::PREPARING[i].swap(0, Ordering::Relaxed));
                live(10.0, copy_us as f64 / 1e3 / 10.0, copy_bytes as f64 / 1e6 / 10.0, 0.0);
                for i in [0, 1, 2, 3, 8] {
                    SPLIT[i].store(0, Ordering::Relaxed);
                }
            }
        }
        crate::subrec::finish_recording();
        let info = folder.join("info.txt");
        let began = std::time::Instant::now();
        while !std::fs::read_to_string(&info).unwrap_or_default().contains("complete=1") {
            assert!(began.elapsed().as_secs() < 30, "the writer did not finish");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let options = crate::subrec::Options { frames: None, warm: 10, csv: Some(dir.path().join("frames.csv")), force: true };
        let played = crate::subrec::play::run(&folder, &options).unwrap();
        eprintln!("{}", played.text);
        let row = |name: &str| played.compared.iter().find(|r| r.0 == name).map(|r| (r.1, r.2)).unwrap();
        // The same submissions, write-watch calls and pages, and the same bytes copied.
        let (run, replay) = row("submissions");
        assert_eq!(run, replay);
        let (run, replay) = row("write-watch calls");
        assert!((run - replay).abs() <= 0.1 * run.max(1.0), "write-watch calls: run {run}, replay {replay}");
        let (run, replay) = row("  4 KiB pages they answered");
        assert!((run - replay).abs() <= 0.1 * run.max(1.0), "pages answered: run {run}, replay {replay}");
        let (run, replay) = row("copied (MB)");
        assert!(run > 0.0 && (run - replay).abs() <= 0.1 * run, "copied: run {run} MB, replay {replay} MB");
        let (run, replay) = row("guard faults");
        assert!(run > 0.0 && (run - replay).abs() <= 0.2 * run, "guard faults: run {run}, replay {replay}");
        assert!(std::fs::read_to_string(dir.path().join("frames.csv")).unwrap().lines().count() == 51);
    }
}
