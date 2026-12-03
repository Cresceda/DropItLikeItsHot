//! The submit recorder and its bench (`DILIH_SUBMIT_RECORD`, `dilih
//! replay-bench`; README "Submit bench").
//!
//! A game run writes down what the submitting thread is given to do with
//! title memory: each submission's steps (refreshes of host copies, ranges
//! shaders write, the title's buffer copies, fills, the places of work of
//! ours), the pages the write watch and the guards said were written, with
//! their bytes as they were when asked, what shaders wrote that was put into
//! title memory, and the presents. [`play`] runs it again without the title:
//! the same title memory (write-watched, guarded views or neither, as the
//! copies found it), copies of it in the PC's memory, the recorded writes put
//! in before each submission, and each submission prepared by the host's own
//! code (`crate::host::bench`): its asking of the write watch, the refreshes,
//! copies and snapshots. Nothing goes to the card. The `DILIH_*` switches of
//! the bench's process apply, so an A/B of a change to that work is two
//! bench runs.
//!
//! The recording is game data: it goes to `%LOCALAPPDATA%\dilih\submit-rec`
//! (or the folder given), never into a repository, never on drive D:.
//!
//! What is not recorded or not replayed is listed in `info.txt` and in the
//! bench's report (stage 1: textures, preludes, the heap mirror, the card's
//! copies and their compares, the copy-back).

pub(crate) mod play;
pub(crate) mod wire;
#[cfg(test)]
mod tests;

pub use play::{Options, play};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use wire::{PAGE, Put, live};

const BLOCK: usize = 64 << 10;

const UNKNOWN: u8 = 0;
const OFF: u8 = 1;
const ARMED: u8 = 2;
const RECORDING: u8 = 3;
const DONE: u8 = 4;
const PLAYING: u8 = 5;

static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);

fn state() -> u8 {
    match STATE.load(Relaxed) {
        UNKNOWN => init(),
        s => s,
    }
}

/// Whether the hooks count (recording, or a bench playing).
#[inline]
pub(crate) fn on() -> bool {
    matches!(state(), RECORDING | PLAYING)
}

/// Whether a recording is being written.
#[inline]
pub(crate) fn recording() -> bool {
    state() == RECORDING
}

/// The time now, if the hooks count.
#[inline]
pub(crate) fn clock() -> Option<Instant> {
    on().then(Instant::now)
}

/// Counted by the hooks since they were last taken, by [`live`] index.
static COUNTS: [AtomicU64; live::N] = [const { AtomicU64::new(0) }; live::N];

fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

/// The counts since the last call (a bench, per frame; a recording, per line).
pub(crate) fn take_counts() -> [u64; live::N] {
    std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed))
}

/// A bench plays: the hooks count, nothing is written.
pub(crate) fn playing() {
    STATE.store(PLAYING, Relaxed);
}

// ---------------------------------------------------------------------------
// Hooks.

/// The write watch answered (`crate::watch`): 64 KiB pages by number, each
/// with its written 4 KiB parts; `asked` is when the kernel was called.
pub(crate) fn answered(pages: &[(usize, u16)], asked: Instant) {
    count(live::ASKS, 1);
    count(live::ASK_NS, asked.elapsed().as_nanos() as u64);
    count(live::ASKED_PAGES, pages.iter().map(|p| u64::from(p.1.count_ones())).sum());
    if !recording() {
        return;
    }
    let started = Instant::now();
    with(|r| {
        let at = r.pages_begin();
        for &(page, parts) in pages {
            for part in 0..16 {
                if parts & (1 << part) != 0 {
                    r.page(page * BLOCK + part * PAGE, false);
                }
            }
        }
        r.pages_end(at);
    });
    let ns = started.elapsed().as_nanos() as u64;
    count(live::RECORDER_NS, ns);
    count(live::RECORDER_ASK_NS, ns);
}

/// Faulted blocks not yet looked at (block number + 1; 0: empty).
static FAULTED: [AtomicUsize; 4096] = [const { AtomicUsize::new(0) }; 4096];
static FAULT_HEAD: AtomicUsize = AtomicUsize::new(0);

/// A guard took a write at `at` (in the fault handler: no allocation, no lock).
pub(crate) fn faulted(at: usize) {
    // (The state as it is: nothing is set up in a fault.)
    let state = STATE.load(Relaxed);
    if state != RECORDING && state != PLAYING {
        return;
    }
    count(live::FAULTS, 1);
    if state == RECORDING {
        let i = FAULT_HEAD.fetch_add(1, Relaxed);
        FAULTED[i % FAULTED.len()].store(at / BLOCK + 1, Relaxed);
    }
}

/// What shaders wrote is in title memory at `[at, at + len)`
/// (`crate::knownwrites::landed`).
#[inline]
pub(crate) fn landed(at: usize, len: usize) {
    if len == 0 || !recording() {
        return;
    }
    let started = Instant::now();
    with(|r| r.landed(at, len));
    count(live::RECORDER_NS, started.elapsed().as_nanos() as u64);
}

/// A prelude made between the lists' steps took since `t` (`crate::host`).
#[inline]
pub(crate) fn prelude_took(t: Option<Instant>) {
    if let Some(t) = t {
        count(live::PRELUDE_NS, t.elapsed().as_nanos() as u64);
    }
}

/// A frame was presented.
pub(crate) fn presented() {
    match state() {
        ARMED => arm_tick(),
        RECORDING => {
            let finish = with(|r| {
                let us = r.started.elapsed().as_micros() as u64;
                r.chunk.u8(wire::E_PRESENT);
                r.chunk.u64(us);
                r.frames += 1;
                r.cut();
                us as f64 / 1e6 >= r.seconds || STOP.load(Relaxed) != 0
            });
            if finish == Some(true) {
                finish_recording();
            }
        }
        _ => {}
    }
}

/// The run's line: `values` holds the host's parts ([`live`] up to
/// `TEXTURE_US`) over `frames`; the hooks' counts are added.
pub(crate) fn live_line(frames: f64, mut values: [u64; live::N]) {
    if !recording() {
        return;
    }
    let counts = take_counts();
    values[live::PRELUDE_NS..].copy_from_slice(&counts[live::PRELUDE_NS..]);
    with(|r| {
        wire::put_live(&mut r.chunk, frames, &values);
        r.cut();
    });
}

/// What a submission's steps name of a copy: its id, start, bytes, flags.
pub(crate) type CopyKey = (u64, usize, usize, u8);

/// A submission's steps as they are gone over (`crate::host::bench::record`).
pub(crate) struct Sub {
    started: Instant,
    sub: wire::Submission,
    copies: HashMap<u64, (usize, usize, u8)>,
    /// Per copy, the hull of its refreshes: where faulted blocks are looked at.
    hulls: HashMap<u64, (usize, usize)>,
    extras: Vec<(usize, usize)>,
}

impl Sub {
    pub(crate) fn new(number: u64, parts: &[usize]) -> Sub {
        Sub {
            started: Instant::now(),
            sub: wire::Submission { number, parts: parts.to_vec(), lists: Vec::new() },
            copies: HashMap::new(),
            hulls: HashMap::new(),
            extras: Vec::new(),
        }
    }

    pub(crate) fn list(&mut self) {
        self.sub.lists.push(Vec::new());
    }

    fn step(&mut self, step: wire::Step) {
        if self.sub.lists.is_empty() {
            self.list();
        }
        if let Some(list) = self.sub.lists.last_mut() {
            list.push(step);
        }
    }

    fn copy(&mut self, (id, start, len, flags): CopyKey) {
        self.copies.insert(id, (start, len, flags));
    }

    pub(crate) fn refresh(&mut self, copy: CopyKey, at: usize, len: usize) {
        self.copy(copy);
        let hull = self.hulls.entry(copy.0).or_insert((at, at + len));
        *hull = (hull.0.min(at), hull.1.max(at + len));
        self.step(wire::Step::Refresh(copy.0, at, len));
    }

    pub(crate) fn write(&mut self, copy: CopyKey, at: usize, len: usize) {
        self.copy(copy);
        self.step(wire::Step::Write(copy.0, at, len));
    }

    pub(crate) fn title_copy(&mut self, dst: usize, src: usize, len: usize) {
        self.extras.extend([(dst, len), (src, len)]);
        self.step(wire::Step::Copy(dst, src, len));
    }

    pub(crate) fn fill(&mut self, src: usize, len: usize) {
        self.extras.push((src, len));
        self.step(wire::Step::Fill(src, len));
    }

    pub(crate) fn run(&mut self) {
        self.step(wire::Step::Run);
    }

    pub(crate) fn host(&mut self, from: usize, to: usize) {
        if from < to {
            self.extras.push((from, to - from));
        }
        self.step(wire::Step::Host(from, to));
    }

    pub(crate) fn texture(&mut self) {
        self.step(wire::Step::Texture);
    }

    pub(crate) fn plane(&mut self) {
        self.step(wire::Step::Plane);
    }

    pub(crate) fn placed(&mut self, len: usize) {
        self.step(wire::Step::Placed(len));
    }

    pub(crate) fn taken(&mut self) {
        self.step(wire::Step::Taken);
    }
}

/// A submission's steps are all gone over: written down, after the pages of
/// guarded blocks it refreshes that were written since they were last seen.
pub(crate) fn submitted(sub: Sub) {
    count(live::SUBMISSIONS, 1);
    let started = sub.started;
    with(|r| {
        for (&id, &(start, len, flags)) in &sub.copies {
            r.copy(id, start, len, flags);
        }
        for &(at, len) in &sub.extras {
            r.extra(at, len);
        }
        r.faults(&sub.hulls);
        sub.sub.put(&mut r.chunk);
        r.submissions += 1;
        r.cut();
    });
    count(live::RECORDER_NS, started.elapsed().as_nanos() as u64);
}

// ---------------------------------------------------------------------------
// The recorder.

/// Set by the writer when the recording is to end (room, size, backlog).
static STOP: AtomicU8 = AtomicU8::new(0);

struct Rec {
    /// Bytes kept free on the drive.
    keep: u64,
    root: PathBuf,
    folder: PathBuf,
    /// Seconds after the first present the recording starts at, and how long it lasts.
    at: f64,
    seconds: f64,
    first_present: Option<Instant>,
    looked_for_go: Option<Instant>,
    started: Instant,
    chunk: Vec<u8>,
    copies_out: Vec<u8>,
    copies: HashMap<u64, u8>,
    /// 64 KiB blocks of title memory the recording keeps pages of.
    covered: HashSet<usize>,
    /// The hash of each 4 KiB page last written down.
    hashes: HashMap<usize, u64>,
    pending_faults: HashSet<usize>,
    fault_tail: usize,
    writer: Option<std::sync::mpsc::Sender<Out>>,
    backlog: std::sync::Arc<AtomicU64>,
    frames: u64,
    submissions: u64,
    notes: Notes,
}

#[derive(Default)]
struct Notes {
    outside: u64,
    unreadable: u64,
    faults_lost: u64,
    landed_bytes: u64,
    page_bytes: u64,
    touches: u64,
}

enum Out {
    Chunk(Vec<u8>, Vec<u8>),
    End(String),
}

static REC: Mutex<Option<Rec>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Rec) -> T) -> Option<T> {
    let mut rec = REC.lock().unwrap_or_else(|e| e.into_inner());
    rec.as_mut().map(f)
}

fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn init() -> u8 {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(value) = std::env::var_os("DILIH_SUBMIT_RECORD").filter(|v| !v.is_empty() && v != "0") else {
            let _ = STATE.compare_exchange(UNKNOWN, OFF, Relaxed, Relaxed);
            return;
        };
        let root = if value == "1" { default_root() } else { Some(PathBuf::from(value)) };
        let at = env_f64("DILIH_SUBMIT_RECORD_AT", 120.0);
        let seconds = env_f64("DILIH_SUBMIT_RECORD_SECONDS", 30.0);
        match root.ok_or_else(|| "LOCALAPPDATA is not set".to_owned()).and_then(|root| arm(&root, at, seconds)) {
            Ok(folder) => tracing::info!(
                folder = %folder.display(),
                "submit recorder (DILIH_SUBMIT_RECORD): {seconds:.0} s from {at:.0} s after the first present, or when a file `go` appears in the folder's parent; game data, never to be committed or copied off this PC"
            ),
            Err(e) => {
                tracing::warn!("submit recorder (DILIH_SUBMIT_RECORD): not recording: {e}");
                let _ = STATE.compare_exchange(UNKNOWN, OFF, Relaxed, Relaxed);
            }
        }
    });
    match STATE.load(Relaxed) {
        UNKNOWN => OFF,
        s => s,
    }
}

/// `%LOCALAPPDATA%\dilih\submit-rec`.
fn default_root() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(base).join("dilih").join("submit-rec"))
}

/// Why a folder may not hold a recording: on drive D:, or in a repository.
fn refused(root: &Path) -> Option<String> {
    let text = root.to_string_lossy().to_ascii_lowercase();
    if text.starts_with("d:") || text.starts_with(r"\\?\d:") {
        return Some(format!("{} is on drive D:", root.display()));
    }
    let full = if root.is_absolute() { root.to_path_buf() } else { std::env::current_dir().ok()?.join(root) };
    full.ancestors()
        .find(|a| a.join(".git").exists())
        .map(|a| format!("{} is inside the repository {}", root.display(), a.display()))
}

/// Free bytes on the drive of `path`.
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: a terminated path and a place for the answer.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } != 0;
    ok.then_some(free)
}

fn keep_bytes() -> u64 {
    (env_f64("DILIH_SUBMIT_RECORD_KEEP_GB", 40.0).max(0.0) * 1e9) as u64
}

fn most_bytes() -> u64 {
    (env_f64("DILIH_SUBMIT_RECORD_GB", 10.0).max(0.1) * 1e9) as u64
}

/// Makes the recording's folder under `root` and waits for the time to start.
fn arm(root: &Path, at: f64, seconds: f64) -> Result<PathBuf, String> {
    arm_kept(root, at, seconds, keep_bytes())
}

/// [`arm`], keeping `keep` bytes free on the drive (the writer stops short of them).
pub(crate) fn arm_kept(root: &Path, at: f64, seconds: f64, keep: u64) -> Result<PathBuf, String> {
    if let Some(why) = refused(root) {
        return Err(why);
    }
    std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let free = free_bytes(root).unwrap_or(0);
    if free < keep + (2 << 30) {
        return Err(format!(
            "{:.1} GB free on the drive of {}, {:.0} GB to be kept (DILIH_SUBMIT_RECORD_KEEP_GB)",
            free as f64 / 1e9,
            root.display(),
            keep as f64 / 1e9
        ));
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let folder = root.join(format!("rec-{stamp}"));
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut info = String::from(
        "# Submit recording (DILIH_SUBMIT_RECORD): game data. Never commit it, never copy it off this PC.\n",
    );
    info.push_str(&format!("made: {stamp} (unix seconds)\nexe: {}\n", std::env::current_exe().unwrap_or_default().display()));
    info.push_str(&format!("from {at} s after the first present, for {seconds} s\nswitches:\n"));
    let mut vars: Vec<(String, String)> = std::env::vars().filter(|(k, _)| k.starts_with("DILIH_")).collect();
    vars.sort();
    for (k, v) in vars {
        info.push_str(&format!("  {k}={v}\n"));
    }
    std::fs::write(folder.join("info.txt"), info).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut rec = REC.lock().unwrap_or_else(|e| e.into_inner());
    *rec = Some(Rec {
        keep,
        root: root.to_path_buf(),
        folder: folder.clone(),
        at,
        seconds,
        first_present: None,
        looked_for_go: None,
        started: Instant::now(),
        chunk: Vec::with_capacity(wire::CHUNK + (1 << 20)),
        copies_out: Vec::new(),
        copies: HashMap::new(),
        covered: HashSet::new(),
        hashes: HashMap::new(),
        pending_faults: HashSet::new(),
        fault_tail: FAULT_HEAD.load(Relaxed),
        writer: None,
        backlog: std::sync::Arc::default(),
        frames: 0,
        submissions: 0,
        notes: Notes::default(),
    });
    STOP.store(0, Relaxed);
    STATE.store(ARMED, Relaxed);
    Ok(folder)
}

/// Armed, at a present: starts when the time has come or `go` is there.
fn arm_tick() {
    let start = with(|r| {
        let now = Instant::now();
        let first = *r.first_present.get_or_insert(now);
        if now.duration_since(first).as_secs_f64() >= r.at {
            return true;
        }
        if r.looked_for_go.is_none_or(|t| now.duration_since(t).as_secs() >= 1) {
            r.looked_for_go = Some(now);
            return r.root.join("go").exists();
        }
        false
    });
    if start == Some(true) {
        begin();
    }
}

/// The recording begins (the writer is started).
pub(crate) fn begin() {
    let started = with(|r| {
        let (send, take) = std::sync::mpsc::channel::<Out>();
        let (folder, backlog, keep) = (r.folder.clone(), r.backlog.clone(), r.keep);
        match std::thread::Builder::new().name("dilih-submit-rec".into()).spawn(move || write_out(&folder, &take, &backlog, keep)) {
            Ok(_) => {
                r.writer = Some(send);
                r.started = Instant::now();
                r.fault_tail = FAULT_HEAD.load(Relaxed);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "submit recorder: no thread to write with; not recording");
                false
            }
        }
    });
    if started == Some(true) {
        take_counts();
        STATE.store(RECORDING, Relaxed);
        tracing::info!("submit recorder: recording");
    } else {
        STATE.store(DONE, Relaxed);
    }
}

/// The recording ends: what is held goes out, and the notes.
pub(crate) fn finish_recording() {
    if STATE.swap(DONE, Relaxed) != RECORDING {
        return;
    }
    let report = with(|r| {
        r.send();
        let n = &r.notes;
        let text = format!(
            "frames={}\nsubmissions={}\npage_bytes={}\npages_touched={}\nlanded_bytes={}\n\
             pages_outside_copies={}\npages_unreadable={}\nfaulted_blocks_lost={}\nseconds={:.1}\n",
            r.frames,
            r.submissions,
            n.page_bytes,
            n.touches,
            n.landed_bytes,
            n.outside,
            n.unreadable,
            n.faults_lost,
            r.started.elapsed().as_secs_f64()
        );
        if let Some(w) = r.writer.take() {
            let _ = w.send(Out::End(text.clone()));
        }
        (r.folder.clone(), text)
    });
    if let Some((folder, text)) = report {
        tracing::info!(folder = %folder.display(), "submit recorder: done ({})", text.replace('\n', " "));
    }
}

/// The writer: deflates chunks and appends them, the copies' table first;
/// stops the recording when room, size or backlog say so.
fn write_out(folder: &Path, take: &std::sync::mpsc::Receiver<Out>, backlog: &AtomicU64, keep: u64) {
    use std::io::Write;
    let open = |name: &str| std::fs::OpenOptions::new().create(true).append(true).open(folder.join(name));
    let (Ok(mut steps), Ok(mut copies)) = (open("steps.bin"), open("copies.bin")) else {
        tracing::warn!(folder = %folder.display(), "submit recorder: cannot write the recording");
        STOP.store(1, Relaxed);
        return;
    };
    let mut ok = steps.write_all(wire::MAGIC).is_ok();
    let (mut raw, mut packed) = (0u64, 8u64);
    let most = most_bytes();
    let mut why = String::new();
    while let Ok(out) = take.recv() {
        match out {
            Out::Chunk(chunk, table) => {
                backlog.fetch_sub(chunk.len() as u64, Relaxed);
                if !ok || !why.is_empty() {
                    continue;
                }
                let data = wire::pack(&chunk);
                ok = copies.write_all(&table).is_ok() && steps.write_all(&data).is_ok();
                raw += chunk.len() as u64;
                packed += data.len() as u64;
                if !ok {
                    why = "a write failed".into();
                } else if packed >= most {
                    why = format!("{:.1} GB written (DILIH_SUBMIT_RECORD_GB)", packed as f64 / 1e9);
                } else if free_bytes(folder).is_some_and(|f| f < keep) {
                    why = format!("under {:.0} GB free (DILIH_SUBMIT_RECORD_KEEP_GB)", keep as f64 / 1e9);
                }
                if !why.is_empty() {
                    tracing::warn!("submit recorder: ends early: {why}");
                    STOP.store(1, Relaxed);
                }
            }
            Out::End(text) => {
                let _ = steps.flush();
                let _ = copies.flush();
                let mut info = std::fs::read_to_string(folder.join("info.txt")).unwrap_or_default();
                info.push_str(&text);
                info.push_str(&format!("raw_bytes={raw}\npacked_bytes={packed}\n"));
                if !why.is_empty() {
                    info.push_str(&format!("ended_early={why}\n"));
                }
                info.push_str("complete=1\n");
                let _ = std::fs::write(folder.join("info.txt"), info);
                return;
            }
        }
    }
}

/// A cheap hash of a page.
fn page_hash(bytes: &[u8]) -> u64 {
    let mut h = 0x9E37_79B9_7F4A_7C15u64;
    for w in bytes.chunks_exact(8) {
        let v = u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
        h = (h.rotate_left(23) ^ v).wrapping_mul(0x2545_F491_4F6C_DD1D);
    }
    h ^ (h >> 29)
}

/// Copies `len` bytes of title memory; false if a page is not there.
fn read_title(dst: *mut u8, src: usize, len: usize) -> bool {
    if crate::safecopy::on() {
        // SAFETY: `dst` is ours; title memory is read through the safe copy.
        unsafe { crate::safecopy::copy(dst, src as *const u8, len) }
    } else {
        // SAFETY: as the host reads it without the safe copy.
        unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst, len) };
        true
    }
}

impl Rec {
    /// Sends the chunk if it is full, or `STOP`s if the writer falls behind.
    fn cut(&mut self) {
        if self.chunk.len() >= wire::CHUNK {
            self.send();
        }
    }

    fn send(&mut self) {
        if self.chunk.is_empty() && self.copies_out.is_empty() {
            return;
        }
        let chunk = std::mem::replace(&mut self.chunk, Vec::with_capacity(wire::CHUNK + (1 << 20)));
        let table = std::mem::take(&mut self.copies_out);
        let queued = self.backlog.fetch_add(chunk.len() as u64, Relaxed) + chunk.len() as u64;
        if queued > 1 << 30 && STOP.swap(1, Relaxed) == 0 {
            tracing::warn!("submit recorder: the writer is 1 GB behind; the recording ends");
        }
        if let Some(w) = &self.writer {
            let _ = w.send(Out::Chunk(chunk, table));
        }
    }

    fn cover(&mut self, at: usize, len: usize) {
        if len == 0 {
            return;
        }
        for block in at / BLOCK..(at + len).div_ceil(BLOCK) {
            self.covered.insert(block);
        }
    }

    fn copy(&mut self, id: u64, start: usize, len: usize, flags: u8) {
        if self.copies.insert(id, flags) == Some(flags) {
            return;
        }
        if flags & (wire::F_IN_PLACE | wire::F_TILED) == 0 {
            self.cover(start, len);
        }
        wire::put_copy(&mut self.copies_out, id, start, len, flags);
    }

    fn extra(&mut self, at: usize, len: usize) {
        if len == 0 || (at / BLOCK..(at + len).div_ceil(BLOCK)).all(|b| self.covered.contains(&b)) {
            return;
        }
        self.cover(at, len);
        wire::put_extra(&mut self.copies_out, at, len);
    }

    /// An [`wire::E_PAGES`] event begins: where its count goes.
    fn pages_begin(&mut self) -> usize {
        self.chunk.u8(wire::E_PAGES);
        let at = self.chunk.len();
        self.chunk.u32(0);
        at
    }

    /// The event ends: its count is written, or it is taken out if empty.
    fn pages_end(&mut self, at: usize) {
        let n = self.pages_in(at + 4).unwrap_or(0);
        if n == 0 {
            self.chunk.truncate(at - 1);
            return;
        }
        self.chunk[at..at + 4].copy_from_slice(&(n as u32).to_le_bytes());
        self.cut();
    }

    /// The entries from `from` to the chunk's end.
    fn pages_in(&self, mut from: usize) -> Option<usize> {
        let mut n = 0;
        while from < self.chunk.len() {
            let kind = *self.chunk.get(from + 8)?;
            from += 9 + if kind == wire::P_BYTES { PAGE } else { 0 };
            n += 1;
        }
        Some(n)
    }

    /// The page at `at` into the open pages event: its bytes, or a touch if
    /// they are what was last written down (`always`: bytes).
    fn page(&mut self, at: usize, always: bool) {
        if !self.covered.contains(&(at / BLOCK)) {
            self.notes.outside += 1;
            return;
        }
        let entry = self.chunk.len();
        self.chunk.u64(at as u64);
        self.chunk.u8(wire::P_BYTES);
        let bytes = self.chunk.len();
        self.chunk.resize(bytes + PAGE, 0);
        if !read_title(self.chunk[bytes..].as_mut_ptr(), at, PAGE) {
            self.chunk.truncate(entry);
            self.notes.unreadable += 1;
            return;
        }
        let hash = page_hash(&self.chunk[bytes..]);
        if self.hashes.insert(at / PAGE, hash) == Some(hash) && !always {
            self.chunk.truncate(bytes);
            self.chunk[bytes - 1] = wire::P_TOUCH;
            self.notes.touches += 1;
        } else {
            self.notes.page_bytes += PAGE as u64;
        }
    }

    fn landed(&mut self, at: usize, len: usize) {
        let entry = self.chunk.len();
        self.chunk.u8(wire::E_LANDED);
        self.chunk.u64(at as u64);
        self.chunk.u32(len as u32);
        let bytes = self.chunk.len();
        self.chunk.resize(bytes + len, 0);
        if !read_title(self.chunk[bytes..].as_mut_ptr(), at, len) {
            self.chunk.truncate(entry);
            self.notes.unreadable += 1;
            return;
        }
        self.notes.landed_bytes += len as u64;
        // What later writes are compared with: the pages as landed.
        let mut page = [0u8; PAGE];
        for p in at / PAGE..(at + len).div_ceil(PAGE) {
            if read_title(page.as_mut_ptr(), p * PAGE, PAGE) {
                self.hashes.insert(p, page_hash(&page));
            }
        }
        self.cut();
    }

    /// The blocks guards took writes in since the last look: the pages of
    /// those inside `hulls` (the submission's refreshes) are written down;
    /// the others wait for a submission that refreshes them.
    fn faults(&mut self, hulls: &HashMap<u64, (usize, usize)>) {
        let head = FAULT_HEAD.load(Relaxed);
        if head - self.fault_tail > FAULTED.len() {
            self.notes.faults_lost += (head - self.fault_tail - FAULTED.len()) as u64;
            self.fault_tail = head - FAULTED.len();
        }
        while self.fault_tail < head {
            let block = FAULTED[self.fault_tail % FAULTED.len()].swap(0, Relaxed);
            self.fault_tail += 1;
            if block != 0 && self.covered.contains(&(block - 1)) {
                self.pending_faults.insert(block - 1);
            }
        }
        if self.pending_faults.is_empty() {
            return;
        }
        let due: Vec<usize> = self
            .pending_faults
            .iter()
            .copied()
            .filter(|&b| hulls.values().any(|&(from, to)| from < (b + 1) * BLOCK && b * BLOCK < to))
            .collect();
        if due.is_empty() {
            return;
        }
        let at = self.pages_begin();
        for block in due {
            self.pending_faults.remove(&block);
            let before = self.notes.page_bytes;
            let entries = self.chunk.len();
            for part in 0..BLOCK / PAGE {
                self.page(block * BLOCK + part * PAGE, false);
            }
            // Nothing changed: one touch makes the replay's guard take a write.
            if self.notes.page_bytes == before {
                self.chunk.truncate(entries);
                self.chunk.u64((block * BLOCK) as u64);
                self.chunk.u8(wire::P_TOUCH);
            }
        }
        self.pages_end(at);
    }
}
