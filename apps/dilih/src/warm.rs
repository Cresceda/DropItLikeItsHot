//! `dilih warm`: host pipelines made ahead of a run (`known_pipelines`), in
//! processes of their own: a compiler that crashes or hangs costs one pipeline.
//!
//! What is made is the driver's to keep, in its own cache on disk. With
//! `--library` (off unless given) it is also written into the host pipeline
//! library a run loads from: each process writes the pipelines it made as a
//! piece of its own before it ends, and one more process puts those pieces
//! into one ([`merge_pieces`]). A run after a change of the translator then
//! loads these pipelines at its start instead of making each again (run AO28,
//! 2026-12-03, began with "no host pipeline library yet" right after a
//! warm-up of 3,867).

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use dilih_hle::known_pipelines as known;

/// Pipelines a process makes before another takes its place: the compiler's
/// and the translations' memory goes with it.
const AT_ONCE: usize = 40;
/// A pipeline that takes longer is taken for one the compiler hangs on.
const LONGEST: Duration = Duration::from_secs(180);

/// As the runs count one that takes long.
const SLOW_MS: f64 = 1000.0;

/// AMD's driver keeps a program's compiled pipelines in a small, fixed number
/// of cache files, one per process that has a device open (ten, as measured
/// elsewhere on an RX 9070 XT): a process past them reads the cache but keeps
/// nothing it compiles, while the warm still writes its pipelines down as
/// made, so no later warm makes them again and the run compiles them at first
/// use. With the parent's own device, eight children leave one file spare
/// (for a child that crashed and has not exited yet).
const AMD_PROCESSES_MOST: usize = 8;

/// The most warm children at once: `DILIH_WARM_JOBS_MOST` (a number; `0`: no
/// cap), else [`AMD_PROCESSES_MOST`] on an AMD card (`vendor`) and no cap on
/// any other.
fn processes_most(vendor: Option<u32>) -> Option<usize> {
    let asked = std::env::var("DILIH_WARM_JOBS_MOST").ok().and_then(|v| v.trim().parse::<usize>().ok());
    match asked {
        Some(0) => None,
        Some(n) => Some(n),
        None => (vendor == Some(0x1002)).then_some(AMD_PROCESSES_MOST),
    }
}

/// How many children a warm runs at once, and the count asked for when the
/// cap took it lower: `asked` (`--jobs`), else [`default_jobs`] of the
/// `cores`; both at most `cap`.
fn processes(asked: Option<usize>, cores: usize, cap: Option<usize>) -> (usize, Option<usize>) {
    let wanted = asked.unwrap_or_else(|| default_jobs(cores)).max(1);
    match cap {
        Some(most) if wanted > most.max(1) => (most.max(1), asked.filter(|&n| n > most.max(1))),
        _ => (wanted, None),
    }
}

fn folder() -> Result<PathBuf> {
    let cfg = dilih_core::Config::load()?;
    Ok(cfg.cache_subdir("shaders")?.with_file_name("pipelines"))
}

/// What a process the warm-up started is given: the pipelines to make
/// (numbers with commas between, or `@` and a file of them); and, for
/// `--library`, the warm-up's tag and whether this is the process that puts
/// the pieces into one.
pub struct Started {
    pub these: String,
    pub tag: Option<String>,
    pub merge: bool,
}

pub fn run(jobs: Option<usize>, limit: Option<usize>, again: bool, used: bool, library: bool, started: Option<Started>) -> Result<()> {
    let dir = folder()?;
    if let Some(started) = started {
        return make(&dir, &started);
    }
    let began = Instant::now();
    dilih_hle::known_pipelines::use_translations(dir.with_file_name("shaders"));
    let fingerprint = known::fingerprint();
    let done_file = dir.join("warm-done.txt");
    let bad_file = dir.join("warm-bad.txt");
    let keys = known::keys(&dir);
    let listed = std::fs::read_to_string(&done_file).unwrap_or_default();
    let mut done: HashSet<&str> = HashSet::new();
    for line in listed.lines() {
        if let Some((of, key)) = line.split_once(' ')
            && of == fingerprint
        {
            done.insert(key);
        }
    }
    let bad = std::fs::read_to_string(&bad_file).unwrap_or_default();
    let bad: HashSet<&str> = bad.lines().filter_map(|l| l.split(' ').next()).collect();
    let early = std::fs::read_to_string(dir.join("early-pipelines.txt")).unwrap_or_default();
    let early: HashSet<&str> = early.lines().collect();
    // (`DILIH_WARM_COMPUTE=1`, off unless given) With `--used`, every compute pipeline the title
    // ever created too: run AO218 (owner driving) stood 2 to 4 s at each of four compute
    // pipelines no earlier run had used (the launcher's DILIH_COMPUTE_FIRST waits up to 10 s).
    let compute = if used && std::env::var_os("DILIH_WARM_COMPUTE").is_some_and(|v| v == "1") {
        known::compute(&dir)
    } else {
        Vec::new()
    };
    // Those earlier runs drew with first, the others in no order (by key).
    let mut all: Vec<usize> = (0..keys.len())
        .filter(|&n| {
            let key = keys[n].as_str();
            let wanted = !used || early.contains(key) || compute.get(n) == Some(&true);
            (again || !done.contains(key)) && !bad.contains(key) && wanted
        })
        .collect();
    all.sort_by_key(|&n| (!early.contains(keys[n].as_str()), &keys[n]));
    // Within those and within the rest, the ones an earlier pass or run found slow first, the
    // longest first (from Darner's DARNER_PRELOAD_SCHEDULE): a slow one met last held the
    // warm-up's tail on one process. `DILIH_WARM_SLOW_FIRST=0`: by key, as before.
    let slow_text = std::fs::read_to_string(dir.join("slow-pipelines.txt")).unwrap_or_default();
    let slow_ms = recorded_ms(&slow_text);
    if std::env::var_os("DILIH_WARM_SLOW_FIRST").is_none_or(|v| v != "0") {
        let split = all.partition_point(|&n| early.contains(keys[n].as_str()));
        let (head, tail) = all.split_at_mut(split);
        let ms = |&n: &usize| slow_ms.get(keys[n].as_str()).copied();
        let (a, b) = (slow_first(head, ms), slow_first(tail, ms));
        if a + b > 0 {
            println!("slow first: {a} of those earlier runs drew with and {b} others took 1 s or more before; they go first, the longest first");
        }
    }
    all.truncate(limit.unwrap_or(usize::MAX));
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let cap = processes_most(known::host_vendor());
    let (jobs, asked) = processes(jobs, cores, cap);
    if let Some(asked) = asked {
        println!("{asked} processes asked for; {jobs} at once, the most whose work this card's driver keeps (DILIH_WARM_JOBS_MOST)");
    }
    println!(
        "{} pipelines known, {} made before ({fingerprint}), {} bad; {} to make, {jobs} processes",
        keys.len(),
        done.len(),
        bad.len(),
        all.len()
    );
    // A warm-up of this translation and driver that stopped before its end (Skip, Cancel, a
    // crash): this one goes on from what it made (`warm-done.txt`).
    let running_file = dir.join("warm-running.txt");
    if std::fs::read_to_string(&running_file).is_ok_and(|t| t.split_whitespace().next() == Some(fingerprint.as_str())) && !all.is_empty() {
        println!("resuming: an earlier warm-up stopped before its end; this one goes on from where it stood ({} made before, {} left)", done.len(), all.len());
    }
    let _ = std::fs::write(&running_file, format!("{fingerprint} {}\n", all.len()));
    let pace = std::fs::read_to_string(dir.join(PACE_FILE)).ok().and_then(|t| t.trim().parse::<f64>().ok());
    let (minutes, mb) = estimate(&all, |n| slow_ms.get(keys[n].as_str()).copied(), pace, jobs);
    if !all.is_empty() {
        println!(
            "estimate: about {minutes:.0} min on {jobs} processes and about {:.1} GB more in the graphics driver's cache{} (a guess: {} ms a pipeline that is not slow{}, {} KB a pipeline)",
            mb / 1024.0,
            if library { ", as much again in the host pipeline library" } else { "" },
            pace.unwrap_or(DEFAULT_PACE_MS).round(),
            if pace.is_some() { " as the last warm-up measured" } else { "" },
            PIPELINE_KB
        );
    }
    // (`--library`) This warm-up's tag, in the names of the pieces its
    // processes write; the pipelines a host pipeline was made for; and the
    // pieces written (how many, their pipelines, their bytes).
    let tag = library.then(|| {
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        format!("{ms:x}{:x}", std::process::id())
    });
    if tag.is_some() {
        println!("library: what is made is also written into the host pipeline library, a piece per process");
    }
    let made_well = Mutex::new(Vec::<usize>::new());
    let pieces = Mutex::new((0usize, 0u64, 0u64));
    let chunks: Vec<&[usize]> = all.chunks(AT_ONCE).collect();
    let next = AtomicUsize::new(0);
    let slot_next = AtomicUsize::new(0);
    let state = Mutex::new((Vec::<f64>::new(), 0usize, 0usize));
    let done_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&done_file)?);
    // (Read back by the runs: these are made beside the others, not before.)
    let slow_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(dir.join("slow-pipelines.txt"))?);
    let bad_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&bad_file)?);
    std::thread::scope(|s| {
        for _ in 0..jobs.min(chunks.len()) {
            s.spawn(|| {
                // (The launcher's CPU-load presets and pause, `crate::gate`.)
                let slot = slot_next.fetch_add(1, Ordering::Relaxed);
                while let Some(&chunk) = {
                    crate::gate::wait_turn(slot, jobs);
                    chunks.get(next.fetch_add(1, Ordering::Relaxed))
                } {
                    let mut rest = chunk;
                    while !rest.is_empty() {
                        let each = |n: usize, ms: f64, there: bool| {
                            if ms >= SLOW_MS {
                                let _ = writeln!(lock(&slow_out), "\n{} {ms:.0}", keys[n]);
                            }
                            let mut state = lock(&state);
                            state.0.push(ms);
                            state.1 += usize::from(!there);
                            let count = state.0.len();
                            if count.is_multiple_of(report_every(all.len())) || count == all.len() {
                                println!("{count} of {}, {:.0} s", all.len(), began.elapsed().as_secs_f64());
                            }
                            drop(state);
                            let _ = writeln!(lock(&done_out), "{fingerprint} {}", keys[n]);
                            if there && tag.is_some() {
                                lock(&made_well).push(n);
                            }
                        };
                        let piece = |pipelines: u64, bytes: u64| {
                            let mut pieces = lock(&pieces);
                            *pieces = (pieces.0 + 1, pieces.1 + pipelines, pieces.2 + bytes);
                        };
                        let (made, ended) = child(rest, tag.as_deref(), each, piece);
                        rest = &rest[made.min(rest.len())..];
                        match (ended, rest.split_first()) {
                            (Some(why), Some((&n, after))) => {
                                // The one it was at.
                                println!("pipeline {n} {}: {why}", keys[n]);
                                let _ = writeln!(lock(&bad_out), "{} {why}", keys[n]);
                                lock(&state).2 += 1;
                                rest = after;
                            }
                            _ => break,
                        }
                    }
                }
            });
        }
    });
    let (mut times, refused, crashed) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    // Ended: no longer one to resume; and the pace of the pipelines that were not slow, for the
    // next estimate.
    let _ = std::fs::remove_file(&running_file);
    let fast: Vec<f64> = times.iter().copied().filter(|&ms| ms < SLOW_MS).collect();
    if fast.len() >= 100 {
        let _ = std::fs::write(dir.join(PACE_FILE), format!("{:.1}\n", fast.iter().sum::<f64>() / fast.len() as f64));
    }
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times.get((times.len() as f64 * q) as usize).copied().unwrap_or(0.0);
    println!(
        "{} made in {:.0} s ({refused} have no host pipeline, {crashed} ended their process); ms each: median {:.1}, p90 {:.1}, p99 {:.1}, most {:.0}, sum {:.0} s",
        times.len(),
        began.elapsed().as_secs_f64(),
        at(0.5),
        at(0.9),
        at(0.99),
        times.last().copied().unwrap_or(0.0),
        times.iter().sum::<f64>() / 1e3
    );
    if let Some(tag) = &tag {
        let made = made_well.into_inner().unwrap_or_else(|e| e.into_inner());
        merge_pieces(&dir, tag, &made, pieces.into_inner().unwrap_or_else(|e| e.into_inner()));
    }
    Ok(())
}

/// (`--library`) After the processes that made the pipelines: one more makes
/// `made` again, out of the pieces they wrote, and puts those pieces into
/// one piece of the library (`known::merge_library`); what came of it is
/// said. If it fails the pieces stay as they are, and a run loads them one
/// by one.
fn merge_pieces(dir: &Path, tag: &str, made: &[usize], pieces: (usize, u64, u64)) {
    println!("library: {} pieces written ({} pipelines, {} MB)", pieces.0, pieces.1, pieces.2 >> 20);
    if made.is_empty() {
        println!("library: nothing was made, so there is nothing to put into the library");
        return;
    }
    // In a file: thousands of numbers are too many for a command line.
    let file = dir.join(format!("warm-merge-{tag}.txt"));
    let list: Vec<String> = made.iter().map(usize::to_string).collect();
    if let Err(e) = std::fs::write(&file, list.join("\n")) {
        println!("library: the pieces were not put into one ({e}); a run loads them as they are");
        return;
    }
    let these = format!("@{}", file.display());
    let mut said = None;
    let ended = process(&["warm", "--these", these.as_str(), "--library-tag", tag, "--merge"], |line| {
        if line.starts_with("merge") {
            said = Some(line.to_owned());
        }
    });
    let _ = std::fs::remove_file(&file);
    match (ended, said.as_deref().and_then(merged)) {
        (Some(None), Some(text)) => println!("library: {text}"),
        (ended, _) => {
            let why = match (ended, said) {
                (None, _) => "its process could not be started".to_owned(),
                (Some(Some(why)), _) => why,
                (Some(None), Some(said)) => said,
                (Some(None), None) => "its process said nothing of it".to_owned(),
            };
            println!("library: the pieces were not put into one ({why}); a run loads them as they are");
        }
    }
}

/// What the process that merges says at its end, for the warm-up's last
/// line: `merged` and the new piece's pipelines and bytes, the pieces it
/// takes the place of, the pipelines out of those pieces, those the merge
/// made itself and those it loaded in all, then the translation's folder.
/// `None` if `line` is not that.
fn merged(line: &str) -> Option<String> {
    let mut words = line.splitn(8, ' ');
    if words.next() != Some("merged") {
        return None;
    }
    let mut number = || words.next()?.parse::<u64>().ok();
    let (pipelines, bytes, pieces, carried, made, loaded) = (number()?, number()?, number()?, number()?, number()?, number()?);
    let folder = Path::new(words.next()?).file_name()?.to_string_lossy().into_owned();
    Some(format!(
        "{pipelines} pipelines in one new piece ({} MB) of {folder}: {carried} out of this warm-up's {pieces} pieces (removed), \
         {made} the merge made itself; {} more are in the library already. A run's start now loads them: its log's \
         \"host pipelines all made\" lines should count them under loaded, not made",
        bytes >> 20,
        loaded.saturating_sub(carried)
    ))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Has a process make `these` (for `--library` with the warm-up's `tag`: it
/// then writes them as a piece, and `piece` is told the piece's pipelines
/// and bytes); how many it made, and how it ended if not well.
fn child(
    these: &[usize],
    tag: Option<&str>,
    mut each: impl FnMut(usize, f64, bool),
    mut piece: impl FnMut(u64, u64),
) -> (usize, Option<String>) {
    let list: Vec<String> = these.iter().map(usize::to_string).collect();
    let list = list.join(",");
    let mut args = vec!["warm", "--these", list.as_str()];
    if let Some(tag) = tag {
        args.extend(["--library-tag", tag]);
    }
    let mut made = 0;
    let ended = process(&args, |line| {
        let mut words = line.split(' ');
        match words.next() {
            Some("made") => {
                if let (Some(n), Some(ms), Some(there)) = (words.next(), words.next(), words.next())
                    && let (Ok(n), Ok(ms)) = (n.parse(), ms.parse())
                {
                    made += 1;
                    each(n, ms, there == "1");
                }
            }
            Some("piece") => {
                let mut number = || words.next().and_then(|w| w.parse::<u64>().ok());
                if let (Some(pipelines), Some(bytes)) = (number(), number()) {
                    piece(pipelines, bytes);
                }
            }
            _ => {}
        }
    });
    match ended {
        // Not started, or ended well: these are done with.
        None | Some(None) => (these.len(), None),
        Some(why) => (made, why),
    }
}

/// Starts this executable with `args`, at idle priority, and hands each line
/// it prints to `line`. `None` if it could not be started; else how it ended
/// if not well (killed here after [`LONGEST`] without a line: hung).
fn process(args: &[&str], mut line: impl FnMut(&str)) -> Option<Option<String>> {
    let spawned = std::env::current_exe().and_then(|exe| {
        use std::os::windows::process::CommandExt;
        const IDLE_PRIORITY_CLASS: u32 = 0x40;
        Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(IDLE_PRIORITY_CLASS)
            .spawn()
    });
    let mut process = spawned.ok()?;
    let out = process.stdout.take()?;
    let process = Mutex::new(process);
    let (heard, over) = (Mutex::new(Instant::now()), AtomicBool::new(false));
    let hung = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                if lock(&heard).elapsed() > LONGEST {
                    hung.store(true, Ordering::Relaxed);
                    let _ = lock(&process).kill();
                    return;
                }
            }
        });
        for text in BufReader::new(out).lines().map_while(Result::ok) {
            *lock(&heard) = Instant::now();
            line(&text);
        }
        over.store(true, Ordering::Relaxed);
    });
    let status = lock(&process).wait();
    if status.as_ref().is_ok_and(|s| s.success()) {
        return Some(None);
    }
    Some(Some(if hung.load(Ordering::Relaxed) {
        format!("hung for {} s", LONGEST.as_secs())
    } else {
        status.map_or_else(|e| e.to_string(), |s| format!("{s}"))
    }))
}

/// The pipelines a started process is to make: numbers with commas between,
/// or `@` and the file that holds them (a line each).
fn numbers(these: &str) -> Result<Vec<usize>> {
    let text = match these.strip_prefix('@') {
        Some(file) => std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?,
        None => these.to_owned(),
    };
    text.split(|c: char| c == ',' || c.is_whitespace()).filter(|n| !n.is_empty()).map(|n| n.parse().context("--these")).collect()
}

/// What such a process does.
fn make(dir: &Path, started: &Started) -> Result<()> {
    let these = numbers(&started.these)?;
    let cfg = dilih_core::Config::load()?;
    dilih_hle::known_pipelines::use_translations(cfg.cache_subdir("shaders")?);
    // (`--library`) What it makes is its piece of the library; or, in the
    // process that comes last, comes out of the others' pieces and goes
    // into one. Not where the library takes no pieces.
    let library = started.tag.as_deref().is_some_and(|tag| {
        if started.merge { known::library_merger(dir.to_owned(), tag) } else { known::library_writer(dir.to_owned(), tag) }
    });
    let mut out = std::io::stdout();
    known::make(dir, &these, |n, came| {
        let told = match came {
            None => {
                // (Paused by the launcher: a line a second, so the warm-up's watch does not take it for hung.)
                crate::gate::hold_while_paused(|| {
                    let _ = writeln!(out, "paused").and_then(|()| out.flush());
                });
                writeln!(out, "at {n}")
            }
            Some((ms, there)) => writeln!(out, "made {n} {ms:.2} {}", u8::from(there)),
        };
        if told.and_then(|()| out.flush()).is_err() {
            // Whoever asked is gone.
            std::process::exit(1);
        }
    });
    if library && started.merge {
        let _ = match known::merge_library() {
            Ok(Some(m)) => {
                writeln!(out, "merged {} {} {} {} {} {} {}", m.pipelines, m.bytes, m.pieces, m.carried, m.made, m.loaded, m.folder.display())
            }
            Ok(None) => writeln!(out, "merge: nothing to do"),
            Err(why) => writeln!(out, "merge failed: {why}"),
        };
    } else if library {
        // The piece is whole on the disk before this is said.
        let _ = match known::write_library_piece() {
            Ok(Some((_, pipelines, bytes))) => writeln!(out, "piece {pipelines} {bytes}"),
            Ok(None) => Ok(()),
            Err(why) => writeln!(out, "no piece: {why}"),
        };
    } else if started.merge {
        let _ = writeln!(out, "merge: this library takes no pieces (DILIH_PSO_SAVE_PLAY=1)");
    }
    // Without what a run's end does (nothing more to save, the host's threads).
    let _ = out.flush();
    std::process::exit(0)
}

/// The last warm-up's mean ms for a pipeline that was not slow (one line).
const PACE_FILE: &str = "warm-pace.txt";
/// The estimate's ms for a pipeline that is not slow before any warm-up measured one.
/// shortcut: a guess; the first warm-up on a PC writes the real figure into [`PACE_FILE`].
const DEFAULT_PACE_MS: f64 = 60.0;
/// The bytes a made pipeline takes on the disk, in KB: the host pipeline library measured
/// 327,155,712 bytes for 3,867 pipelines (85 KB each, 2026-12-03); the driver's cache is taken to
/// be as large.
const PIPELINE_KB: f64 = 85.0;

/// The milliseconds `slow-pipelines.txt` (`text`) holds for each key (lines `<key> <ms>`; a key
/// may be there more than once: the longest counts). Lines that do not read are left out.
fn recorded_ms(text: &str) -> std::collections::HashMap<&str, f64> {
    let mut ms = std::collections::HashMap::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(key), Some(value)) = (words.next(), words.next()) else { continue };
        let Ok(value) = value.parse::<f64>() else { continue };
        if value.is_finite() {
            let at = ms.entry(key).or_insert(value);
            *at = at.max(value);
        }
    }
    ms
}

/// Puts the items with a recorded time first, the longest first; the others keep their order
/// after them, and so do items of the same time (a stable sort). How many have a time.
fn slow_first<T>(items: &mut [T], ms: impl Fn(&T) -> Option<f64>) -> usize {
    items.sort_by(|a, b| match (ms(a), ms(b)) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    items.iter().take_while(|item| ms(item).is_some()).count()
}

/// The warm-up of `all` on `jobs` processes, in minutes, and the disk it takes, in MB: each slow
/// one as long as recorded (`slow`), the others `pace` ms each (else [`DEFAULT_PACE_MS`]).
fn estimate(all: &[usize], slow: impl Fn(usize) -> Option<f64>, pace: Option<f64>, jobs: usize) -> (f64, f64) {
    let pace = pace.filter(|p| p.is_finite() && *p > 0.0).unwrap_or(DEFAULT_PACE_MS);
    let ms: f64 = all.iter().map(|&n| slow(n).unwrap_or(pace)).sum();
    (ms / jobs.max(1) as f64 / 60_000.0, all.len() as f64 * PIPELINE_KB / 1024.0)
}

/// Processes at once without `--jobs`: every logical core but two, which
/// stay for the system and whatever else runs (each process compiles one
/// pipeline at a time, at idle priority); at least one.
fn default_jobs(cores: usize) -> usize {
    cores.saturating_sub(2).max(1)
}

/// How often the "N of M" progress line is printed: about every 1% of the
/// pipelines to make, at most every 1,000 (the launcher's progress bar reads
/// these lines; a few hundred to make would otherwise show nothing until the
/// end).
fn report_every(total: usize) -> usize {
    (total / 100).clamp(1, 1000)
}

#[cfg(test)]
mod tests {
    use super::{default_jobs, estimate, merged, numbers, processes, recorded_ms, report_every, slow_first};

    #[test]
    fn recorded_times_keep_the_longest_and_skip_bad_lines() {
        let ms = recorded_ms("\nab 1500\ncd 2000\nab 4000\nnot-a-time x\nlonely\nef nan\n");
        assert_eq!(ms.len(), 2);
        assert_eq!(ms["ab"], 4000.0);
        assert_eq!(ms["cd"], 2000.0);
    }

    #[test]
    fn known_slow_go_first_longest_first_and_the_rest_keep_their_order() {
        let mut items = [("a", None), ("b", Some(2000.0)), ("c", None), ("d", Some(9000.0)), ("e", Some(2000.0)), ("f", Some(1000.0))];
        assert_eq!(slow_first(&mut items, |i| i.1), 4);
        let names: Vec<&str> = items.iter().map(|i| i.0).collect();
        assert_eq!(names, ["d", "b", "e", "f", "a", "c"]);
        let mut plain = [3, 1, 2];
        assert_eq!(slow_first(&mut plain, |_| None), 0);
        assert_eq!(plain, [3, 1, 2]);
    }

    #[test]
    fn the_estimate_adds_the_slow_ones_and_the_pace_over_the_processes() {
        // 2 slow ones of 30 s and 90 s, 998 others at 60 ms, on 2 processes: (120 + 59.88) / 2 s.
        let all: Vec<usize> = (0..1000).collect();
        let slow = |n: usize| match n {
            0 => Some(30_000.0),
            1 => Some(90_000.0),
            _ => None,
        };
        let (minutes, mb) = estimate(&all, slow, Some(60.0), 2);
        assert!((minutes - 179.88 / 2.0 / 60.0).abs() < 1e-9, "{minutes}");
        assert!((mb - 1000.0 * 85.0 / 1024.0).abs() < 1e-9, "{mb}");
        // No pace measured yet, a bad one, no processes: the default, at least one.
        assert_eq!(estimate(&all[2..3], |_| None, None, 0).0, estimate(&all[2..3], |_| None, Some(f64::NAN), 1).0);
    }

    /// A started process is given its pipelines on the command line, or in a
    /// file when they are many.
    #[test]
    fn a_started_process_reads_its_pipelines_from_the_line_or_a_file() {
        assert_eq!(numbers("3,1,20").unwrap(), [3, 1, 20]);
        assert_eq!(numbers("7").unwrap(), [7]);
        assert!(numbers("").unwrap().is_empty());
        assert!(numbers("3,x").is_err());
        let file = std::env::temp_dir().join(format!("dilih-warm-numbers-{}.txt", std::process::id()));
        std::fs::write(&file, "12\n5\n\n4096\n").unwrap();
        assert_eq!(numbers(&format!("@{}", file.display())).unwrap(), [12, 5, 4096]);
        let _ = std::fs::remove_file(&file);
        assert!(numbers(&format!("@{}", file.display())).is_err(), "no such file");
    }

    /// The last line of a warm-up with `--library` says what the merge's
    /// process reported.
    #[test]
    fn the_merges_report_is_said_in_words() {
        let said = merged(r"merged 3867 327155712 97 3850 17 3867 C:\Users\a b\cache\pipelines\library-97d3b516464ebaaa").unwrap();
        assert!(said.starts_with("3867 pipelines in one new piece (312 MB) of library-97d3b516464ebaaa: 3850 out of this warm-up's 97 pieces (removed), 17 the merge made itself; 17 more are in the library already."), "{said}");
        // Other lines of that process are not it.
        assert_eq!(merged("made 12 3.50 1"), None);
        assert_eq!(merged("merge failed: the disk is full"), None);
        assert_eq!(merged("merged 1 2 3"), None);
    }

    #[test]
    fn progress_is_reported_about_every_percent_and_at_most_every_thousand() {
        assert_eq!(report_every(0), 1);
        assert_eq!(report_every(50), 1);
        assert_eq!(report_every(300), 3);
        assert_eq!(report_every(25_000), 250);
        assert_eq!(report_every(83_579), 835);
        assert_eq!(report_every(500_000), 1000);
    }

    #[test]
    fn processes_default_to_the_cores_less_two() {
        assert_eq!(default_jobs(16), 14);
        assert_eq!(default_jobs(8), 6);
        assert_eq!(default_jobs(3), 1);
        assert_eq!(default_jobs(2), 1);
        assert_eq!(default_jobs(1), 1);
    }

    #[test]
    fn warm_processes_stay_within_the_cap() {
        // No cap: as before.
        assert_eq!(processes(None, 24, None), (22, None));
        assert_eq!(processes(Some(20), 24, None), (20, None));
        // An AMD card's cap: the default and an explicit count both held to it.
        assert_eq!(processes(None, 24, Some(8)), (8, None));
        assert_eq!(processes(Some(12), 24, Some(8)), (8, Some(12)));
        assert_eq!(processes(Some(4), 24, Some(8)), (4, None));
        assert_eq!(processes(None, 1, Some(8)), (1, None));
    }
}
