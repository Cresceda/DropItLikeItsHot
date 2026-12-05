//! Compiled host pipelines kept on disk, and the title pipelines worth
//! starting early (decision 0007, "Pipeline cache").
//!
//! 1. Every host pipeline goes into the host's pipeline library, named by
//!    a hash of all that its host description holds (the translated
//!    shaders' code, which changes when a translation does, our root
//!    signature, the graphics state). The library is saved under the cache
//!    folder; the host refuses a library of another adapter or driver, and
//!    an entry whose description differs, so neither is ever used.
//! 2. The title pipelines a run drew or dispatched with are listed by a key
//!    known when the title creates them (their shader containers and
//!    graphics state); the next run hands those to the workers at
//!    creation, during loading.
//!
//! Library calls overlap: the host documents the library as safe to use
//! from several threads ("The pipeline library is thread-safe to use, and
//! will internally synchronize as necessary", `CreatePipelineLibrary`,
//! Thread Safety), with one exception kept here: two loads of the same
//! pipeline are made one after the other ([`same_name`]). Under one lock of
//! ours for every call, the eight workers made pipelines one at a time:
//! 87 to 96 of 110 looks at each worker found it waiting for that lock
//! (run 49), and an earlier run's 2,300 pipelines, all in the library, were
//! still being loaded 46 s into the opening cutscene.
//! `DILIH_LIBRARY_LOCK=1`: one call at a time, as before.
//!
//! The library's file is mapped, not read into memory ([`Blob`]): the host
//! keeps pointing into the bytes it was made from for as long as it lives,
//! and read into a buffer they were 1,352 MB of the process's own memory
//! for the whole run (run 60), all of it in physical memory. Mapped, the
//! pages are the file's: only those the host reads are in memory, and the
//! system can drop them without writing them anywhere. A save writes the
//! new library through a mapping of the new file in the same way (a buffer
//! of the library's size was made, filled and written out at each save).
//! `DILIH_LIBRARY_MAP=0`: read and written through buffers, as before.
//!
//! The mapped file's handle stays open for as long as the mapping lives
//! ([`holds`]). A save renames the new library over the file this run has
//! mapped, and with the handle closed Windows then gives up the old file's
//! contents: every page of the mapping that is not in memory at that
//! moment, or leaves memory later (the trim below, or Windows taking pages
//! back), reads as zeros from then on. The host's library reads such pages
//! as stored pipelines; the driver, handed a pipeline of zeros, removes the
//! device with DXGI_ERROR_DRIVER_INTERNAL_ERROR (runs 72, 73 and 82, each
//! within 5 ms of the first library call after a save and a trim; and the
//! library run 77 saved from such pages was refused by run 78). Measured
//! with a 64 MB file written past the system's cache, mapped and replaced:
//! 16,352 of 16,384 pages read zeros with the handle closed, none with it
//! open (the test below). `DILIH_LIBRARY_HANDLE=0`: closed, as before.
//!
//! Saving. The main file is only read while the title plays. Pipelines met
//! for the first time are stored in a fresh library of their own; while the
//! title is idle or loading ([`keep_watch`]) and at the run's end, a save
//! takes that library and writes it as a piece (`host-pipelines-*.add`):
//! only the new pipelines, on a thread at background priority. Loads look
//! in the main file, then the pieces, then what this run stored. At a run's
//! end the main file may be written anew with what that run used ([`tidy`],
//! when the index beside it shows that next to nothing recent runs used
//! would be lost): stale pipelines (of earlier translations) go, and the
//! pieces with them. `DILIH_PSO_SAVE_PLAY=1`: the whole library written
//! while the title plays, at most every 20 s, as before ([`save_in_play`]).
//!
//! One library per translation. Every pipeline's name holds its translated
//! code, so a change of the translator or of a switch it reads makes every
//! name new, and the old library's pipelines are never loaded again: kept
//! in one file they grew it to 3.9 GB, most of it stale, and only a tidy at
//! a clean exit (rare: runs are mostly stopped hard) let them go. The files
//! are kept in a folder of the translation's own (`library-<key>`,
//! [`library_dir`]); only that folder is opened, the libraries of the last
//! other translations are kept on disk for a switch back, older ones are
//! removed at the start ([`sweep`]). `DILIH_PSO_KEYED=0`: one library in
//! the cache folder for every translation, as before;
//! `DILIH_PSO_KEYS_KEPT=<n>` (default 1): other translations' folders kept.
//!
//! Within a translation the index says in which run each file (the main
//! file, each piece) was last loaded from or written; at the start a file
//! no run loaded from in [`KEEP_RUNS`] runs is removed, and past
//! `DILIH_PSO_LIBRARY_MB` (default 2048; `0`: no cap) the least recently
//! used files go too, the most recent one always kept ([`to_drop`]). No
//! file is written again for it. `DILIH_PSO_PRUNE=0`: nothing removed.
//!
//! The warm-up (`dilih warm`) makes its pipelines for the driver's own cache
//! and keeps none here; asked to (`--library`), its processes write what
//! they make as pieces of this library too, which a run's start loads like
//! its own ([`warm`]).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{HSTRING, Interface, PCWSTR};

pub(crate) mod warm;

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps the pipeline library and the early list in `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder the library is kept in.
pub(super) fn folder() -> Option<PathBuf> {
    DIR.get().cloned()
}

/// Whether each translation has a library of its own ([`library_dir`]). On
/// by default; `DILIH_PSO_KEYED=0`: one library for all, as before.
fn keyed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_PSO_KEYED"))
}

/// The other translations' libraries kept on disk (never loaded):
/// `DILIH_PSO_KEYS_KEPT=<n>`, default 1 (the one before, for a switch back).
fn keys_kept() -> usize {
    std::env::var("DILIH_PSO_KEYS_KEPT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1)
}

/// Whether stale files are removed at the start (`None`: not), and the
/// size past which the least recently used go ([`to_drop`]):
/// `DILIH_PSO_PRUNE=0` keeps every file; `DILIH_PSO_LIBRARY_MB=<n>`
/// (default 2048; `0`: no cap).
fn prune_cap() -> Option<Option<u64>> {
    if !crate::switch::default_on("DILIH_PSO_PRUNE") {
        return None;
    }
    // Unset: the low-VRAM profile's (2048; 1024 on a tight card or a PC of
    // 16 GB or less, `crate::lowvram`).
    let mb = std::env::var("DILIH_PSO_LIBRARY_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(crate::lowvram::caps().pso_library_mb);
    Some((mb > 0).then_some(mb << 20))
}

/// A translation's folder in the cache folder: `library-` and the start of
/// its key.
const KEY_PREFIX: &str = "library-";
/// In a translation's folder: when a run last opened it (ms since 1970).
const OPENED_FILE: &str = "opened";

fn key_folder(key: &[u8; 32]) -> String {
    let hex: String = key[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{KEY_PREFIX}{hex}")
}

/// The folder the library's files are kept in: the current translation's
/// own in the cache folder ([`keyed`]), else the cache folder itself.
fn library_dir() -> Option<&'static std::path::Path> {
    static AT: OnceLock<Option<PathBuf>> = OnceLock::new();
    AT.get_or_init(|| {
        let dir = DIR.get()?;
        if !keyed() {
            return Some(dir.clone());
        }
        let name = key_folder(&crate::shader_cache::translation());
        let at = dir.join(&name);
        if std::fs::create_dir_all(&at).is_err() {
            return Some(dir.clone());
        }
        let _ = std::fs::write(at.join(OPENED_FILE), run_stamp().to_string());
        sweep(dir, &name, keys_kept());
        Some(at)
    })
    .as_deref()
}

/// Removes from the cache folder `dir` the library files kept there before
/// each translation had a folder (their pipelines mostly of translations
/// gone), and the other translations' folders but the `keep` opened last;
/// `current` is this run's.
fn sweep(dir: &std::path::Path, current: &str, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let (mut removed, mut bytes) = (0usize, 0u64);
    let mut others: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let path = entry.path();
        if name.starts_with(KEY_PREFIX) && path.is_dir() {
            if name != current {
                let opened = std::fs::read_to_string(path.join(OPENED_FILE))
                    .ok()
                    .and_then(|t| t.trim().parse().ok())
                    .unwrap_or(0);
                others.push((opened, path));
            }
        } else if is_library_file(&name) && path.is_file() {
            let len = entry.metadata().map_or(0, |m| m.len());
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
                bytes += len;
            }
        }
    }
    others.sort_by(|a, b| b.cmp(a));
    for (_, path) in others.into_iter().skip(keep) {
        let len = folder_bytes(&path);
        if std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
            bytes += len;
        }
    }
    tracing::info!(
        folder = current,
        removed,
        removed_mb = bytes >> 20,
        other_translations_kept = keep,
        "host pipeline library: this translation's own (DILIH_PSO_KEYED=0: one for all, as before; \
         DILIH_PSO_KEYS_KEPT=<n>: other translations kept on disk)"
    );
}

/// Whether a file of the cache folder is one of the library's (the main
/// file, the one waiting to replace it, the index, a piece, their staging
/// files), not one of the lists beside them.
fn is_library_file(name: &str) -> bool {
    name.starts_with(PIECE_PREFIX) || name.starts_with("host-pipelines.")
}

fn folder_bytes(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

/// Host pipelines created, loaded from the library, and title pipelines
/// started at creation, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);
pub(crate) static EARLY: AtomicU64 = AtomicU64::new(0);
/// For the memory lines: the bytes of the library's files (the main file
/// and the pieces), kept while the library lives, and the bytes the last
/// save wrote (new pipelines only, or a tidy's main file; with
/// `DILIH_PSO_SAVE_PLAY=1` the whole library, at most every 20 s).
pub(crate) static BLOB: AtomicU64 = AtomicU64::new(0);
pub(crate) static SAVED: AtomicU64 = AtomicU64::new(0);

/// Whether the library's file is mapped ([`Blob`]) and saved through a
/// mapping. On by default; `DILIH_LIBRARY_MAP=0` uses buffers, as before.
fn mapped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_LIBRARY_MAP").is_none_or(|v| v != "0"))
}

/// Whether the mapped library file's handle is kept open while it is
/// mapped (see the module's notes: without it a save in the same run turns
/// the mapping's pages into zeros as they leave memory). On by default;
/// `DILIH_LIBRARY_HANDLE=0` closes it after mapping, as before.
fn holds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_LIBRARY_HANDLE").is_none_or(|v| v != "0"))
}

/// A whole file mapped into memory: read-only (the library's file) or
/// writable (the file a save fills). Unmapped when dropped.
struct Mapped {
    at: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
    /// The file, for a mapping made by [`Mapped::open`] ([`holds`]): open
    /// until after the view is unmapped, so that the file a rename took
    /// the name from keeps its contents for the view.
    _file: Option<std::fs::File>,
}

impl Mapped {
    /// Maps `file` (`len` bytes, not zero) for reading, or for reading and
    /// writing.
    fn map(file: &std::fs::File, len: usize, write: bool) -> Option<Mapped> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READONLY, PAGE_READWRITE,
        };
        if len == 0 {
            return None;
        }
        // SAFETY: a file we hold open; the view keeps the file's pages
        // after the mapping object and the file are closed.
        let at = unsafe {
            let mapping = CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                if write { PAGE_READWRITE } else { PAGE_READONLY },
                0,
                0,
                std::ptr::null(),
            );
            if mapping.is_null() {
                return None;
            }
            let at = MapViewOfFile(mapping, if write { FILE_MAP_WRITE } else { FILE_MAP_READ }, 0, 0, 0);
            CloseHandle(mapping);
            at
        };
        (!at.Value.is_null()).then_some(Mapped { at, len, _file: None })
    }

    /// The file at `path`, mapped for reading; `None` if it is not there,
    /// is empty or cannot be mapped.
    fn open(path: &std::path::Path) -> Option<Mapped> {
        Mapped::open_holding(path, holds())
    }

    /// As [`Mapped::open`]; `hold` says whether the file stays open with
    /// the mapping.
    fn open_holding(path: &std::path::Path, hold: bool) -> Option<Mapped> {
        // Opened as the standard library opens a file to read: others may
        // read, write, rename and delete it meanwhile, so a save still
        // renames the new library over this one.
        let file = std::fs::File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        let mut mapped = Mapped::map(&file, len, false)?;
        if hold {
            mapped._file = Some(file);
        }
        Some(mapped)
    }

    /// A new file of `len` bytes at `path` (replacing what is there),
    /// mapped for writing.
    fn create(path: &std::path::Path, len: usize) -> Option<Mapped> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .ok()?;
        file.set_len(len as u64).ok()?;
        Mapped::map(&file, len, true)
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the view holds `len` readable bytes until dropped.
        unsafe { std::slice::from_raw_parts(self.at.Value.cast(), self.len) }
    }

    /// Only for a view made by [`Mapped::create`].
    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: a writable view of `len` bytes, ours alone.
        unsafe { std::slice::from_raw_parts_mut(self.at.Value.cast(), self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: our view.
        unsafe { windows_sys::Win32::System::Memory::UnmapViewOfFile(self.at) };
    }
}

/// The bytes a library is made from: the host reads them for as long as
/// the library lives, so they are kept beside it.
enum Blob {
    /// No file (an empty library).
    None,
    /// The file read into memory (`DILIH_LIBRARY_MAP=0`, tests, or a file
    /// that could not be mapped).
    Held(Vec<u8>),
    /// The file itself, mapped.
    Mapped(Mapped),
}

impl Blob {
    /// The library file in `dir`: a library a save left beside it
    /// ([`NEXT_FILE`]) takes its place first.
    fn of(dir: &std::path::Path) -> Blob {
        take_next(dir);
        let path = dir.join(LIBRARY_FILE);
        if mapped()
            && let Some(file) = Mapped::open(&path)
        {
            return Blob::Mapped(file);
        }
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => Blob::Held(bytes),
            _ => Blob::None,
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Blob::None => &[],
            Blob::Held(bytes) => bytes,
            Blob::Mapped(file) => file.bytes(),
        }
    }
}

/// The mapped library file's view (address, bytes; 0: not mapped), when a
/// pipeline was last loaded from the library (`crate::host::now_ms`), and
/// whether the view's pages were let go since ([`trim`]).
static VIEW: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
/// The pieces' mapped views, for [`trim_cold_pieces`].
static PIECE_VIEWS: Mutex<Vec<Arc<PieceUse>>> = Mutex::new(Vec::new());
/// (`DILIH_LIBRARY_TRIM_PIECES=<s>`, live; off unless given; `1`: 60) Cold pieces' pages go:
/// a piece no load has reached (hit or miss: a load asks each piece in turn) for that many
/// seconds, and not let go since. AO239 held 2,330 pieces, 3,223 MB of files in all, mapped (no
/// commit), whose pages read at their loads stayed in the working set. AO250's `=1` (every
/// piece and the main file at once after each burst) gave the least RAM but frames over 50 ms
/// 172 a minute against about 125, a worst of 173 ms: pages let go that the next loads read
/// again. Now only what has gone unused for the time.
static TRIM_PIECES: crate::live::Switch = crate::live::Switch::new("DILIH_LIBRARY_TRIM_PIECES", crate::live::number);

/// A mapped piece's view and when a load last reached it and when its pages were last let go
/// (`crate::host::now_ms`; 0 never).
struct PieceUse {
    at: usize,
    len: usize,
    touched: AtomicU64,
    trimmed: AtomicU64,
}

/// Which pieces of `uses` (touched, trimmed, ms) are cold at `now` for `cold_ms`: no load since
/// that long and not let go since their last load.
fn cold(uses: &[(u64, u64)], now: u64, cold_ms: u64) -> Vec<usize> {
    (0..uses.len()).filter(|&i| now.saturating_sub(uses[i].0) >= cold_ms && uses[i].1 <= uses[i].0).collect()
}

/// (`DILIH_LIBRARY_TRIM_PIECES`) Once every 5 s, from [`trim`]: the cold pieces' pages go, on a
/// thread of their own.
fn trim_cold_pieces() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let secs = TRIM_PIECES.get();
    let now = crate::host::now_ms();
    if secs == 0 || now < LAST.load(Ordering::Relaxed) + 5_000 {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    let cold_ms = if secs == 1 { 60_000 } else { secs.min(3600) * 1000 };
    let views: Vec<Arc<PieceUse>> = lock(&PIECE_VIEWS).clone();
    let uses: Vec<(u64, u64)> =
        views.iter().map(|v| (v.touched.load(Ordering::Relaxed), v.trimmed.load(Ordering::Relaxed))).collect();
    let going: Vec<Arc<PieceUse>> = cold(&uses, now, cold_ms).into_iter().map(|i| views[i].clone()).collect();
    if going.is_empty() {
        return;
    }
    for v in &going {
        v.trimmed.store(now.max(1), Ordering::Relaxed);
    }
    let work = move || {
        let bytes: usize = going.iter().map(|v| v.len).sum();
        for v in &going {
            // SAFETY: a piece's view lives as long as the library, which is never dropped;
            // unlocking pages that are not locked takes them out of the working set.
            unsafe { windows_sys::Win32::System::Memory::VirtualUnlock(v.at as *const _, v.len) };
        }
        TRIMMED_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
        crate::host::trail(|| format!("pipeline library: {} cold pieces' mapped pages let go ({bytes} bytes)", going.len()));
    };
    let _ = std::thread::Builder::new().name("dilih-library-trim-pieces".into()).spawn(work);
}
static LOADED_AT: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicBool = AtomicBool::new(false);
/// The bytes of the view let go so far, for the memory line.
pub(crate) static TRIMMED_BYTES: AtomicU64 = AtomicU64::new(0);
/// When the view's pages were last let go (`crate::host::now_ms`), and how
/// often and when a save of this run last renamed a new library over the
/// mapped file: for [`removal_note`].
static TRIMMED_AT: AtomicU64 = AtomicU64::new(0);
static REPLACED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The library calls running now: thread, what (load, make, store,
/// serialise), the pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Whether the pipeline this thread makes has static samplers
    /// ([`with_static_samplers`]).
    static STATIC_SAMPLERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The pipelines this thread makes while the guard lives have static samplers
/// (`samplers`). With `DILIH_SAMPLERS_MADE=1` (default off) they are made every
/// run, never loaded from or stored in the library.
///
/// Why: the driver keeps static samplers in a table of its own and compiles their
/// places in that table into the pipeline. A pipeline loaded from the library in
/// another process keeps the places of the process that stored it; where that
/// process made static samplers in another order, they are other samplers (other
/// filters, address modes, levels, comparisons). Their case: PS_CompositeNMB
/// loaded so read its colour-grading tables unfiltered, posterized light (bands);
/// made in the run, smooth. shortcut: such pipelines are compiled every run (the
/// driver's own cache keeps that quick).
pub(crate) fn with_static_samplers(samplers: bool) -> StaticSamplers {
    StaticSamplers(STATIC_SAMPLERS.replace(samplers))
}

/// See [`with_static_samplers`]; the setting before it comes back on drop.
pub(crate) struct StaticSamplers(bool);

impl Drop for StaticSamplers {
    fn drop(&mut self) {
        STATIC_SAMPLERS.set(self.0);
    }
}

/// `DILIH_SAMPLERS_MADE=1`: see [`with_static_samplers`].
fn samplers_made() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_SAMPLERS_MADE").is_some_and(|v| v == "1"))
}

/// Pipelines with static samplers: loaded from the library (each one may read
/// through other samplers than its own), made, made because of the switch.
static WITH_SAMPLERS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static SAMPLERS_SAID: AtomicU64 = AtomicU64::new(u64::MAX);

/// For the frame lines: the counts since the start, when they changed.
pub(crate) fn samplers_line() {
    let v: [u64; 3] = std::array::from_fn(|i| WITH_SAMPLERS[i].load(Ordering::Relaxed));
    let sum = v[0] << 42 ^ v[1] << 21 ^ v[2];
    if SAMPLERS_SAID.swap(sum, Ordering::Relaxed) == sum {
        return;
    }
    tracing::info!(
        "pipelines with static samplers since the start (DILIH_SAMPLERS_MADE={}): {} loaded from the library (may sample through another run's samplers), {} made, of them {} kept out of the library by the switch",
        u8::from(samplers_made()),
        v[0],
        v[1] + v[2],
        v[2],
    );
}

/// Names the pipeline this thread makes next.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// A library call of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the library calls
/// running at that moment, whether this run replaced the mapped file and
/// let its pages go, and how many pages of the mapping read as zeros now.
/// A library holds no page of zeros (the 259 MB one of run 83 has no run of
/// 2,048 zero bytes): each such page is one whose contents were lost (see
/// the module's notes), and a pipeline stored there is what the driver was
/// handed.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipeline library: ");
    {
        let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if calls.is_empty() {
            text.push_str("no call running");
        }
        for (i, (thread, what, name, since)) in calls.iter().enumerate() {
            let _ = write!(
                text,
                "{}{what} of {name} running for {:.1} ms on thread {thread}",
                if i == 0 { "" } else { ", " },
                now.saturating_sub(*since) as f64 / 1000.0
            );
        }
    }
    let (at, len) = (VIEW[0].load(Ordering::Relaxed), VIEW[1].load(Ordering::Relaxed));
    if at == 0 {
        text.push_str("; its file is not mapped");
        return text;
    }
    let ago = |ms: u64| crate::host::now_ms().saturating_sub(ms) as f64 / 1000.0;
    let _ = write!(
        text,
        "; its file is mapped ({len} bytes), the handle {}",
        if holds() { "kept open" } else { "closed (DILIH_LIBRARY_HANDLE=0)" }
    );
    match REPLACED[0].load(Ordering::Relaxed) {
        0 => text.push_str("; this run has not replaced the file"),
        n => {
            let _ = write!(
                text,
                "; this run replaced the file under the mapping {n} times, last {:.1} s ago",
                ago(REPLACED[1].load(Ordering::Relaxed))
            );
        }
    }
    if TRIMMED_BYTES.load(Ordering::Relaxed) > 0 {
        let _ = write!(text, "; its pages were last let go {:.1} s ago", ago(TRIMMED_AT.load(Ordering::Relaxed)));
    }
    // Within two seconds: pages not in memory come from the disk.
    let started = std::time::Instant::now();
    // SAFETY: the view lives as long as the library, which is never dropped.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
    let (mut zero, mut looked, mut first) = (0u64, 0u64, None);
    for (n, page) in bytes.chunks(4096).enumerate() {
        if n % 4096 == 0 && started.elapsed() > std::time::Duration::from_secs(2) {
            break;
        }
        looked += 1;
        if page.iter().all(|&b| b == 0) {
            zero += 1;
            if first.is_none() {
                first = Some(n);
            }
        }
    }
    let _ = write!(text, "; {zero} of the {looked} pages looked at read as zeros now");
    if let Some(first) = first {
        let _ = write!(text, " (the first is page {first}): the library's contents were lost there");
    }
    text
}

/// Lets the mapped library file's pages go from the process's memory once
/// no pipeline has been loaded for ten seconds. The host reads nearly the
/// whole file while the early pipelines load (run 65: all 1,490 MB of it
/// were in the process's memory a minute in, and 1,300 MB still at the
/// end, on a PC with 2 GB free); after that it reads the file again only
/// when a new pipeline loads. Pages let go stay in Windows' file cache
/// while nothing else wants the memory, and come back on the next read.
/// Called once a second by the sweep; does its work on a thread of its own
/// (hundreds of thousands of pages), once after each burst of loads.
/// `DILIH_LIBRARY_TRIM=0`: the pages stay until Windows takes them.
pub(crate) fn trim() {
    static ON: OnceLock<bool> = OnceLock::new();
    let (at, len) = (VIEW[0].load(Ordering::Relaxed), VIEW[1].load(Ordering::Relaxed));
    trim_cold_pieces();
    if at == 0
        || TRIMMED.load(Ordering::Relaxed)
        || !*ON.get_or_init(|| std::env::var_os("DILIH_LIBRARY_TRIM").is_none_or(|v| v != "0"))
    {
        return;
    }
    let quiet_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
    if crate::host::now_ms() < LOADED_AT.load(Ordering::Relaxed) + quiet_ms
        || TRIMMED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let work = move || {
        // SAFETY: the view lives as long as the library, which is never
        // dropped. Unlocking pages that are not locked fails, as expected,
        // and takes them out of the working set: the documented way to let
        // pages of a mapped file go.
        unsafe { windows_sys::Win32::System::Memory::VirtualUnlock(at as *const _, len) };
        TRIMMED_BYTES.fetch_add(len as u64, Ordering::Relaxed);
        TRIMMED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
        crate::host::trail(|| format!("pipeline library: the mapped file's pages let go from memory ({len} bytes)"));
    };
    if std::thread::Builder::new().name("dilih-library-trim".into()).spawn(work).is_err() {
        TRIMMED.store(false, Ordering::Relaxed);
    }
}

/// A library made from bytes on disk, kept beside those bytes: the host
/// reads them for as long as the library lives.
struct Part {
    library: ID3D12PipelineLibrary1,
    _blob: Blob,
    /// Its file's name in the library's folder (empty: no file), and the
    /// pipelines loaded from it in this run: for the index's last use of
    /// each file ([`to_drop`]).
    file: String,
    hits: AtomicU64,
    /// (`dilih warm --library`, the process that merges) One of the
    /// warm-up's own pieces: a pipeline loaded from it is stored again, for
    /// the piece that takes their place ([`warm`]). Never in a run.
    carry: bool,
    /// (`DILIH_LIBRARY_TRIM_PIECES`) A mapped piece's view and its last use.
    used: Option<Arc<PieceUse>>,
}

impl Part {
    fn new(library: ID3D12PipelineLibrary1, blob: Blob, file: &str) -> Part {
        Part { library, _blob: blob, file: file.to_owned(), hits: AtomicU64::new(0), carry: false, used: None }
    }
}

struct Library {
    /// For the empty libraries new pipelines go into ([`Library::take_fresh`])
    /// and the one a tidy writes ([`tidy`]).
    device: ID3D12Device1,
    /// The main file's library. With `DILIH_PSO_SAVE_PLAY=1` new pipelines
    /// are stored in it too, and the whole of it is written at each save.
    main: Part,
    /// The host refused the main file (another adapter or driver, damage):
    /// nothing in it can be used again.
    main_refused: bool,
    /// The pieces written after the main file, oldest first: only loaded
    /// from ([`begin`]).
    pieces: Vec<Part>,
    /// Where new pipelines are stored until a save takes it; held for reading
    /// by each store, so a save takes it only between stores.
    fresh: RwLock<ID3D12PipelineLibrary1>,
    /// The fresh libraries saves took in this run: still loaded from.
    taken: Mutex<Vec<Taken>>,
    /// Pipelines stored since the last save (in `fresh`; with
    /// `DILIH_PSO_SAVE_PLAY=1`, in `main`).
    added: AtomicU64,
    /// (`DILIH_PSO_SAVE_PLAY=1`) Stores share it and a save takes it alone:
    /// the size the library asks for must still be its size when it is
    /// written out.
    saving: RwLock<()>,
}

/// A fresh library a save took ([`Library::take_fresh`]).
struct Taken {
    library: ID3D12PipelineLibrary1,
    /// Written as a piece, or into the main file by a tidy.
    on_disk: bool,
}

// SAFETY: D3D12 objects are free-threaded, and the library synchronises
// its own calls (see the module's notes); what it does not, two loads of
// one name, is serialised by `same_name`.
unsafe impl Send for Library {}
// SAFETY: as above; the other fields are atomics and locks.
unsafe impl Sync for Library {}

impl Library {
    /// The pipeline named `name` from the main file, else from the pieces,
    /// else from what this run stored; the main file's answer if none has it.
    fn load(
        &self,
        load: &impl Fn(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
        name: PCWSTR,
    ) -> windows::core::Result<ID3D12PipelineState> {
        let refused = match load(&self.main.library, name) {
            Ok(pso) => {
                self.main.hits.fetch_add(1, Ordering::Relaxed);
                return Ok(pso);
            }
            Err(e) => e,
        };
        if save_in_play() {
            return Err(refused);
        }
        for piece in &self.pieces {
            // (`DILIH_LIBRARY_TRIM_PIECES`) Reached: its index was read, hit or miss.
            if let Some(used) = &piece.used {
                used.touched.store(crate::host::now_ms(), Ordering::Relaxed);
            }
            if let Ok(pso) = load(&piece.library, name) {
                piece.hits.fetch_add(1, Ordering::Relaxed);
                if piece.carry {
                    warm::carry(self, name, &pso);
                }
                return Ok(pso);
            }
        }
        let taken: Vec<ID3D12PipelineLibrary1> =
            lock(&self.taken).iter().map(|t| t.library.clone()).collect();
        let fresh = self.fresh.read().unwrap_or_else(|e| e.into_inner()).clone();
        for library in taken.iter().chain([&fresh]) {
            if let Ok(pso) = load(library, name) {
                return Ok(pso);
            }
        }
        Err(refused)
    }

    /// Stores `pso` as `name` where new pipelines go; whether it was taken
    /// (a name already stored is refused, which leaves the library as it was).
    fn store(&self, name: PCWSTR, pso: &ID3D12PipelineState) -> bool {
        if save_in_play() {
            let _stores = self.saving.read().unwrap_or_else(|e| e.into_inner());
            // SAFETY: a live pipeline.
            let stored = unsafe { self.main.library.StorePipeline(name, pso) }.is_ok();
            if stored {
                self.added.fetch_add(1, Ordering::Relaxed);
            }
            return stored;
        }
        let fresh = self.fresh.read().unwrap_or_else(|e| e.into_inner());
        // SAFETY: as above.
        let stored = unsafe { fresh.StorePipeline(name, pso) }.is_ok();
        if stored {
            self.added.fetch_add(1, Ordering::Relaxed);
        }
        stored
    }

    /// Takes the fresh library if pipelines were stored in it, leaving an
    /// empty one in its place: what it holds is a piece to write. Nothing is
    /// stored in it afterwards, so its size holds while it is written.
    fn take_fresh(&self) {
        let mut fresh = self.fresh.write().unwrap_or_else(|e| e.into_inner());
        if self.added.load(Ordering::Relaxed) == 0 {
            return;
        }
        let Ok(empty) = make_library(&self.device, &[]) else { return };
        self.added.store(0, Ordering::Relaxed);
        let full = std::mem::replace(&mut *fresh, empty);
        lock(&self.taken).push(Taken { library: full, on_disk: false });
    }

    /// Whether pipelines or lists wait to be written.
    fn pending(&self) -> bool {
        self.added.load(Ordering::Relaxed) > 0
            || USED_CHANGED.load(Ordering::Relaxed)
            || lock(&self.taken).iter().any(|t| !t.on_disk)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Held by a load of the pipeline named `name`: loads of the same name
/// wait for each other (the host's one exception to the library's thread
/// safety: such a load may change that pipeline's entry). Names share 64
/// locks, so two different names seldom wait.
fn same_name(name: &str) -> MutexGuard<'static, ()> {
    static LOADING: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
    let at = name.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(usize::from(b)));
    LOADING[at % LOADING.len()].lock().unwrap_or_else(|e| e.into_inner())
}

/// With `DILIH_LIBRARY_LOCK=1`: held by every library call, as before.
fn one_call() -> Option<MutexGuard<'static, ()>> {
    static ON: OnceLock<bool> = OnceLock::new();
    static CALLING: Mutex<()> = Mutex::new(());
    ON.get_or_init(|| std::env::var_os("DILIH_LIBRARY_LOCK").is_some_and(|v| v == "1"))
        .then(|| CALLING.lock().unwrap_or_else(|e| e.into_inner()))
}

const LIBRARY_FILE: &str = "host-pipelines.bin";
/// A saved library that could not replace [`LIBRARY_FILE`] while this run
/// had it mapped (a system that refuses to replace a mapped file): the next
/// start renames it over the library first ([`Blob::of`]).
const NEXT_FILE: &str = "host-pipelines.next";
const EARLY_FILE: &str = "early-pipelines.txt";
/// Title pipelines listed for an early start, at most.
const EARLY_MAX: usize = 100_000;

/// `DILIH_PSO_SAVE_PLAY=1`: the whole library is written while the title
/// plays, by the pipeline workers at most every 20 s and at the end, as
/// before. Off (the default): only new pipelines are written, as pieces of
/// their own, while the title is idle or loading and at the end
/// ([`keep_watch`], [`save_at_end`]).
///
/// Why: each save wrote every pipeline the library holds. With some 800 MB
/// of them, a run wrote that every 20 s while new pipelines kept coming
/// (testers' logs: "host pipeline library saved bytes=796459468" again and
/// again), some 2.4 GB a minute, and the store lock was held for the
/// seconds each one took.
fn save_in_play() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_PSO_SAVE_PLAY").is_some_and(|v| v == "1"))
}

/// A new library from `bytes` (none: an empty one).
fn make_library(device: &ID3D12Device1, bytes: &[u8]) -> windows::core::Result<ID3D12PipelineLibrary1> {
    // SAFETY: the bytes outlive the library (kept beside it).
    unsafe { device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(bytes)?.cast() }
}

fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            let device = crate::host::host()?.device.cast::<ID3D12Device1>().ok()?;
            // (`dilih warm --library`) A process of the warm-up has a library
            // of its own kind, and is no run to this one.
            if let Some(library) = warm::open_for(&device) {
                return library;
            }
            let dir = library_dir();
            // Stale files are removed before the main file is mapped.
            let index = dir.filter(|_| !save_in_play()).map(prepare);
            let blob = dir.map_or(Blob::None, Blob::of);
            let mut library = open(&device, blob);
            if let (Some(library), Some(dir), Some(index)) = (library.as_mut(), dir, index) {
                begin(&device, dir, library, index);
            }
            if library.is_none() {
                tracing::warn!("no host pipeline library: pipelines are not kept");
            }
            library
        })
        .as_ref()
}

/// The library in `blob`, or an empty one if the host rejects the blob (an
/// adapter or driver change, damage).
fn open(device: &ID3D12Device1, blob: Blob) -> Option<Library> {
    let (main, main_refused) = open_main(device, blob)?;
    Some(Library {
        device: device.clone(),
        main,
        main_refused,
        pieces: Vec::new(),
        fresh: RwLock::new(make_library(device, &[]).ok()?),
        taken: Mutex::new(Vec::new()),
        added: AtomicU64::new(0),
        saving: RwLock::new(()),
    })
}

/// The main file's library, and whether the host refused it (then empty).
fn open_main(device: &ID3D12Device1, blob: Blob) -> Option<(Part, bool)> {
    if blob.bytes().is_empty() {
        tracing::info!("no host pipeline library yet; starting an empty one");
        return Some((Part::new(make_library(device, &[]).ok()?, Blob::None, ""), false));
    }
    match make_library(device, blob.bytes()) {
        Ok(library) => {
            let bytes = blob.bytes().len();
            BLOB.store(bytes as u64, Ordering::Relaxed);
            tracing::info!(bytes, mapped = matches!(blob, Blob::Mapped(_)), "host pipeline library loaded");
            if let Blob::Mapped(file) = &blob {
                VIEW[1].store(file.len, Ordering::Relaxed);
                VIEW[0].store(file.at.Value as usize, Ordering::Relaxed);
                LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
            }
            Some((Part::new(library, blob, LIBRARY_FILE), false))
        }
        Err(e) => {
            tracing::info!(error = %e, "host pipeline library rejected; starting an empty one");
            // The rejected bytes are let go (a mapped file is unmapped)
            // before the empty library is made: nothing reads them any more.
            drop(blob);
            Some((Part::new(make_library(device, &[]).ok()?, Blob::None, ""), true))
        }
    }
}

/// A piece's library; `None` if the file is not there or the host refuses
/// it.
fn open_piece(device: &ID3D12Device1, path: &std::path::Path) -> Option<Part> {
    let blob = if mapped()
        && let Some(file) = Mapped::open(path)
    {
        Blob::Mapped(file)
    } else {
        match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => Blob::Held(bytes),
            _ => return None,
        }
    };
    let library = make_library(device, blob.bytes()).ok()?;
    BLOB.fetch_add(blob.bytes().len() as u64, Ordering::Relaxed);
    let used = match &blob {
        Blob::Mapped(file) => {
            let used = Arc::new(PieceUse {
                at: file.at.Value as usize,
                len: file.len,
                touched: AtomicU64::new(crate::host::now_ms()),
                trimmed: AtomicU64::new(0),
            });
            lock(&PIECE_VIEWS).push(used.clone());
            Some(used)
        }
        _ => None,
    };
    let file = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let mut part = Part::new(library, blob, file);
    part.used = used;
    Some(part)
}

/// The start of a run that writes pieces, with this run's index
/// ([`prepare`]): the pieces loaded, and the watch for quiet moments
/// started.
fn begin(device: &ID3D12Device1, dir: &std::path::Path, library: &mut Library, mut index: Index) {
    if library.main_refused {
        // Of another adapter or driver: nothing in it is used again.
        let _ = std::fs::remove_file(dir.join(LIBRARY_FILE));
        index.forget();
    }
    // (Those a tidy put into the main file went in `prepare`.)
    let (to_load, _) = sort_pieces(file_names(dir), &index.covers);
    let mut refused = 0;
    for name in to_load {
        match open_piece(device, &dir.join(&name)) {
            Some(part) => library.pieces.push(part),
            None => {
                refused += 1;
                let _ = std::fs::remove_file(dir.join(&name));
            }
        }
    }
    tracing::info!(
        pieces = library.pieces.len(),
        removed_as_refused = refused,
        run = index.run,
        runs_counted = index.runs(),
        pipelines_listed = index.names.len(),
        "host pipeline library: new pipelines are written as pieces while the title is idle or loading and at the end, \
         never during play (DILIH_PSO_SAVE_PLAY=1: the whole library every 20 s, as before)"
    );
    *lock(&INDEX) = Some(index);
    crate::loadphase::mark(crate::loadphase::Phase::Library);
    keep_watch();
}

/// The names of the files in `dir`.
fn file_names(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default()
}

/// Before the library is opened: this run's index (the one on disk with
/// this run counted), the pieces a tidy put into the main file removed,
/// and the files no recent run loaded from, or past the cap, removed
/// ([`to_drop`]).
fn prepare(dir: &std::path::Path) -> Index {
    take_next(dir);
    let main_bytes = std::fs::metadata(dir.join(LIBRARY_FILE)).map_or(0, |m| m.len());
    let on_disk = std::fs::read_to_string(dir.join(INDEX_FILE)).ok().and_then(|t| Index::read(&t));
    let mut index = Index::begin(on_disk, main_bytes > 0);
    let (pieces, covered) = sort_pieces(file_names(dir), &index.covers);
    for name in &covered {
        let _ = std::fs::remove_file(dir.join(name));
    }
    let mut files: Vec<(String, u64)> = pieces
        .into_iter()
        .map(|name| {
            let bytes = std::fs::metadata(dir.join(&name)).map_or(0, |m| m.len());
            (name, bytes)
        })
        .collect();
    if main_bytes > 0 {
        files.push((LIBRARY_FILE.to_owned(), main_bytes));
    }
    // Files the index does not know yet (of a build before it kept them):
    // used now, as far as it can tell.
    index.files.retain(|name, _| files.iter().any(|(f, _)| f == name));
    for (name, _) in &files {
        index.files.entry(name.clone()).or_insert(index.run);
    }
    let Some(cap) = prune_cap() else { return index };
    let gone = to_drop(&files, &index.files, index.run, cap);
    let mut bytes = 0;
    for name in &gone {
        if std::fs::remove_file(dir.join(name)).is_ok() {
            bytes += files.iter().find(|(f, _)| f == name).map_or(0, |f| f.1);
            index.files.remove(name);
            if name == LIBRARY_FILE {
                index.legacy = false;
            }
        }
    }
    tracing::info!(
        files = files.len(),
        mb = files.iter().map(|f| f.1).sum::<u64>() >> 20,
        removed = gone.len(),
        removed_mb = bytes >> 20,
        cap_mb = cap.map_or(0, |c| c >> 20),
        "host pipeline library: files no run loaded from in {KEEP_RUNS} runs, then the least recently used past the cap, \
         removed (DILIH_PSO_PRUNE=0: none; DILIH_PSO_LIBRARY_MB=<n>: the cap, 0 none)"
    );
    index
}

/// Of the library's `files` (name, bytes), those to remove at the start of
/// run `run`, by the run each was last loaded from or written in (`last`):
/// those of no run in the last [`KEEP_RUNS`], then, from the most recently
/// used on, each that would take the rest past `cap` bytes. The most
/// recently used file is always kept: one past the cap alone (the main file
/// a tidy wrote) is loaded, not removed and made again in every run.
fn to_drop(
    files: &[(String, u64)],
    last: &std::collections::HashMap<String, u64>,
    run: u64,
    cap: Option<u64>,
) -> Vec<String> {
    let mut gone = Vec::new();
    let mut live: Vec<(u64, &str, u64)> = Vec::new();
    for (name, bytes) in files {
        let at = last.get(name).copied().unwrap_or(run);
        if at + KEEP_RUNS <= run {
            gone.push(name.clone());
        } else {
            live.push((at, name.as_str(), *bytes));
        }
    }
    let Some(cap) = cap else { return gone };
    // Most recent first; of one run, the main file, then the later pieces.
    live.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(a.1)));
    let mut total = 0;
    for (n, (_, name, bytes)) in live.into_iter().enumerate() {
        if n > 0 && total + bytes > cap {
            gone.push(name.to_owned());
        } else {
            total += bytes;
        }
    }
    gone
}

/// A library a save left beside the main file ([`NEXT_FILE`]) takes its
/// place.
fn take_next(dir: &std::path::Path) {
    let next = dir.join(NEXT_FILE);
    if next.exists() && std::fs::rename(&next, dir.join(LIBRARY_FILE)).is_err() {
        tracing::warn!("the host pipeline library saved last could not take the old one's place");
    }
}

/// A pipeline's name in the library: the hash of what its host
/// description holds.
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex()[..32].to_owned()
}

/// The pipeline named `name`: loaded from the library by `load` if it is
/// there with the same description, else made by `create` and stored.
pub(crate) fn pipeline(
    name: &str,
    load: impl Fn(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
    create: impl FnOnce() -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let wide = HSTRING::from(name);
    let samplers = STATIC_SAMPLERS.get();
    let Some(library) = library().filter(|_| !(samplers && samplers_made())) else {
        MADE.fetch_add(1, Ordering::Relaxed);
        if samplers {
            WITH_SAMPLERS[if samplers_made() { 2 } else { 1 }].fetch_add(1, Ordering::Relaxed);
        }
        // (`DILIH_COMPILE_ADMIT`) A driver compile starts only with the
        // memory for it (`crate::compileadmit`).
        let _admitted = crate::compileadmit::begin();
        return super::driver_guard::in_driver(create);
    };
    let began = std::time::Instant::now();
    let loaded = {
        let _all = one_call();
        let _one = same_name(name);
        let _call = call("load", name);
        library.load(&load, PCWSTR(wide.as_ptr()))
    };
    // The load read the library's file (see `trim`).
    LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
    TRIMMED.store(false, Ordering::Relaxed);
    let refused = match loaded {
        Ok(pso) => {
            LOADED.fetch_add(1, Ordering::Relaxed);
            if samplers {
                WITH_SAMPLERS[0].fetch_add(1, Ordering::Relaxed);
            }
            crate::host::trail(|| {
                let label = LABEL.with(|l| l.borrow().clone());
                format!("pipeline library: loaded {label} in {:.1} ms", began.elapsed().as_secs_f64() * 1e3)
            });
            note_kept(name, &pso);
            return Ok(pso);
        }
        Err(e) => e,
    };
    // Compiled outside any lock: compiles take up to seconds.
    let pso = {
        // (`DILIH_COMPILE_ADMIT`) Only with the memory for it.
        let _admitted = crate::compileadmit::begin();
        let _call = call("make", name);
        super::driver_guard::in_driver(create)?
    };
    MADE.fetch_add(1, Ordering::Relaxed);
    if samplers {
        WITH_SAMPLERS[1].fetch_add(1, Ordering::Relaxed);
    }
    crate::host::trail(|| {
        let label = LABEL.with(|l| l.borrow().clone());
        format!(
            "pipeline library: made {label} in {:.1} ms (the library did not load it: {refused})",
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    let stored = {
        let _all = one_call();
        let _call = call("store", name);
        library.store(PCWSTR(wide.as_ptr()), &pso)
    };
    if stored {
        note_kept(name, &pso);
    }
    Ok(pso)
}

/// The host pipelines this run loaded from the library or stored in it, by
/// name: what a tidy writes ([`tidy`]). They are the host pipelines the
/// title's pipelines keep for the whole run, so holding them costs nothing.
static KEPT: Mutex<Option<std::collections::HashMap<String, ID3D12PipelineState>>> = Mutex::new(None);

/// A pipeline named `name` is in the library and this run used it.
fn note_kept(name: &str, pso: &ID3D12PipelineState) {
    // (A process of the warm-up tidies nothing and writes no index: it lets
    // each pipeline go when it is made, as it always did.)
    if save_in_play() || DIR.get().is_none() || warm::role().is_some() {
        return;
    }
    {
        let mut kept = lock(&KEPT);
        let kept = kept.get_or_insert_with(Default::default);
        if kept.contains_key(name) {
            return;
        }
        kept.insert(name.to_owned(), pso.clone());
    }
    if let Some(index) = lock(&INDEX).as_mut() {
        index.mark(name);
    }
}

fn kept_count() -> usize {
    lock(&KEPT).as_ref().map_or(0, |k| k.len())
}

// ---- Pieces, the index and the tidy -------------------------------------

/// A piece: the pipelines one save took from the fresh library, written as
/// a library of their own; never written again, removed once a tidy has put
/// what runs still use into the main file. Named by this run's start and a
/// count, both fixed-width, so names sort as they were written.
const PIECE_PREFIX: &str = "host-pipelines-";
const PIECE_SUFFIX: &str = ".add";

fn is_piece(name: &str) -> bool {
    name.starts_with(PIECE_PREFIX) && name.ends_with(PIECE_SUFFIX)
}

fn piece_name(stamp: u64, n: u64) -> String {
    format!("{PIECE_PREFIX}{stamp:012x}-{n:06}{PIECE_SUFFIX}")
}

/// When this run started, in ms since 1970: the first part of its pieces'
/// names.
fn run_stamp() -> u64 {
    static STAMP: OnceLock<u64> = OnceLock::new();
    *STAMP.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    })
}

/// Of the files named `names`, the pieces to load (oldest first) and those
/// a tidy already put into the main file (named up to `covers`).
fn sort_pieces(names: Vec<String>, covers: &str) -> (Vec<String>, Vec<String>) {
    let mut pieces: Vec<String> = names.into_iter().filter(|n| is_piece(n)).collect();
    pieces.sort();
    pieces.into_iter().partition(|n| covers.is_empty() || n.as_str() > covers)
}

/// Which pipelines the files hold and in which run each was last used,
/// beside the library: what a tidy may leave out. Text, a line each:
/// `run N`, `first N` (the first run counted), `legacy 0|1` (the main file
/// holds pipelines written before there was an index), `covers <piece>`
/// (the last piece a tidy put into the main file), `name <name> <run>`.
const INDEX_FILE: &str = "host-pipelines.index";
const INDEX_HEAD: &str = "dilih host pipeline index 1";

static INDEX: Mutex<Option<Index>> = Mutex::new(None);

#[derive(Debug, Default, PartialEq)]
struct Index {
    /// This run's number.
    run: u64,
    first: u64,
    legacy: bool,
    covers: String,
    names: std::collections::HashMap<String, u64>,
    /// The run each of the library's files was last loaded from or written
    /// in ([`to_drop`]).
    files: std::collections::HashMap<String, u64>,
}

/// A pipeline not used in this many runs is stale: no run asks for it any
/// more (its translation changed, or the place it was drawn in is gone).
const KEEP_RUNS: u64 = 5;
/// Runs the index must have counted before a tidy: before that, which
/// pipelines the runs use is not known well enough to leave any out.
const MIN_RUNS: u64 = 3;
/// Pieces from which a tidy is due.
const MAX_PIECES: usize = 12;

impl Index {
    fn read(text: &str) -> Option<Index> {
        let mut lines = text.lines();
        if lines.next()?.trim() != INDEX_HEAD {
            return None;
        }
        let mut index = Index::default();
        for line in lines {
            let mut words = line.split(' ');
            match (words.next(), words.next(), words.next()) {
                (Some("run"), Some(n), None) => index.run = n.parse().unwrap_or(0),
                (Some("first"), Some(n), None) => index.first = n.parse().unwrap_or(0),
                (Some("legacy"), Some(v), None) => index.legacy = v == "1",
                (Some("covers"), Some(piece), None) => index.covers = piece.to_owned(),
                (Some("name"), Some(name), Some(run)) => {
                    if let Ok(run) = run.parse() {
                        index.names.insert(name.to_owned(), run);
                    }
                }
                (Some("file"), Some(name), Some(run)) => {
                    if let Ok(run) = run.parse() {
                        index.files.insert(name.to_owned(), run);
                    }
                }
                _ => {}
            }
        }
        Some(index)
    }

    fn text(&self) -> String {
        use std::fmt::Write;
        let mut text = format!(
            "{INDEX_HEAD}\nrun {}\nfirst {}\nlegacy {}\ncovers {}\n",
            self.run,
            self.first,
            u8::from(self.legacy),
            self.covers
        );
        let mut files: Vec<(&String, &u64)> = self.files.iter().collect();
        files.sort();
        for (name, run) in files {
            let _ = writeln!(text, "file {name} {run}");
        }
        let mut names: Vec<(&String, &u64)> = self.names.iter().collect();
        names.sort();
        for (name, run) in names {
            let _ = writeln!(text, "name {name} {run}");
        }
        text
    }

    /// This run's index: the one on disk with this run counted, or a new one
    /// (`legacy` if a main file is there already).
    fn begin(on_disk: Option<Index>, main_there: bool) -> Index {
        match on_disk {
            Some(mut index) => {
                index.run += 1;
                if index.first == 0 || index.first > index.run {
                    index.first = index.run;
                }
                index
            }
            None => Index { run: 1, first: 1, legacy: main_there, ..Index::default() },
        }
    }

    /// Nothing on disk is usable any more (the host refused the main file).
    fn forget(&mut self) {
        self.names.clear();
        self.files.remove(LIBRARY_FILE);
        self.legacy = false;
        self.first = self.run;
    }

    /// The runs counted, this one with them.
    fn runs(&self) -> u64 {
        self.run.saturating_sub(self.first) + 1
    }

    /// This run used the pipeline named `name`.
    fn mark(&mut self, name: &str) {
        match self.names.get_mut(name) {
            Some(run) => *run = self.run,
            None => {
                self.names.insert(name.to_owned(), self.run);
            }
        }
    }

    /// What a tidy at this run's end would leave out, for [`tidy_due`].
    fn shape(&self, used: usize, pieces: usize) -> Shape {
        let (mut stale, mut recent_absent) = (0, 0);
        for &run in self.names.values() {
            if run + KEEP_RUNS <= self.run {
                stale += 1;
            } else if run != self.run {
                recent_absent += 1;
            }
        }
        Shape { runs: self.runs(), used, recent_absent, stale, listed: self.names.len(), pieces, legacy: self.legacy }
    }

    /// After a tidy: the files hold what this run used, and nothing else.
    fn tidied(&mut self, covers: String) {
        let run = self.run;
        self.names.retain(|_, r| *r == run);
        self.files.insert(LIBRARY_FILE.to_owned(), run);
        self.legacy = false;
        if covers > self.covers {
            self.covers = covers;
        }
    }
}

/// What the files hold against what this run used.
#[derive(Debug, Clone, Copy)]
struct Shape {
    /// Runs the index counted, this one with them.
    runs: u64,
    /// Pipelines this run used ([`KEPT`]).
    used: usize,
    /// Pipelines used in one of the last [`KEEP_RUNS`] runs, not in this one:
    /// what a tidy would lose that a run still wants.
    recent_absent: usize,
    /// Pipelines not used in [`KEEP_RUNS`] runs.
    stale: usize,
    listed: usize,
    pieces: usize,
    legacy: bool,
}

/// Whether the main file is written anew at this run's end with what this
/// run used ([`tidy`]): when that loses next to nothing a recent run used
/// (the early start loads every pipeline earlier runs drew with, so a run
/// that reached the world uses nearly all of them), and there is something
/// to gain: pieces piling up, stale pipelines, or a main file of unknown
/// contents.
fn tidy_due(s: &Shape) -> bool {
    if s.runs < MIN_RUNS || s.used == 0 {
        return false;
    }
    if s.recent_absent > (s.used / 50).max(32) {
        return false;
    }
    s.legacy || s.pieces >= MAX_PIECES || s.stale >= (s.listed / 5).max(64)
}

/// Whether this run's end tidies the library: `DILIH_PSO_TIDY=0` never,
/// `=1` at every end, unset when [`tidy_due`] says so; never with less free
/// memory than the library's files and 1 GiB more (the new library is
/// built in memory).
fn tidy_wanted(library: &Library) -> bool {
    let used = kept_count();
    let pieces = library.pieces.len() + lock(&library.taken).len();
    let Some(shape) = lock(&INDEX).as_ref().map(|i| i.shape(used, pieces)) else { return false };
    let switch = std::env::var("DILIH_PSO_TIDY").ok();
    let due = match switch.as_deref().map(str::trim) {
        Some("0") => false,
        Some("1") => used > 0,
        _ => tidy_due(&shape),
    };
    let need = BLOB.load(Ordering::Relaxed) + (1 << 30);
    let free = crate::host::available_physical_ram();
    let room = free.is_none_or(|f| f >= need);
    tracing::info!(
        ?shape,
        due,
        room,
        free_mb = free.map_or(0, |f| f >> 20),
        "host pipeline library: tidy at the end (DILIH_PSO_TIDY=0 never, =1 always)"
    );
    due && room
}

/// Writes the main file anew with the pipelines this run used, and nothing
/// else: pipelines no recent run asked for are left out, and the pieces,
/// whose pipelines it holds now, are removed at the next start. Whether it
/// was written.
fn tidy(dir: &std::path::Path, library: &Library) -> bool {
    let kept: Vec<(String, ID3D12PipelineState)> = lock(&KEPT)
        .as_ref()
        .map(|k| k.iter().map(|(name, pso)| (name.clone(), pso.clone())).collect())
        .unwrap_or_default();
    let Ok(whole) = make_library(&library.device, &[]) else { return false };
    let mut stored = 0usize;
    for (name, pso) in &kept {
        let wide = HSTRING::from(name.as_str());
        // SAFETY: a live pipeline, into a library of ours alone.
        if unsafe { whole.StorePipeline(PCWSTR(wide.as_ptr()), pso) }.is_ok() {
            stored += 1;
        }
    }
    // SAFETY: a plain query.
    let size = unsafe { whole.GetSerializedSize() };
    let tmp = dir.join(LIBRARY_FILE).with_extension("tmp");
    {
        let _call = call("serialise", "the pipelines this run used");
        if let Err(e) = serialise(&whole, &tmp, size) {
            tracing::warn!(error = %e, "host pipeline library not tidied");
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
    }
    drop(whole);
    if let Err(e) = replace_library(dir, &tmp) {
        tracing::warn!(error = %e, "host pipeline library not tidied");
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if !dir.join(NEXT_FILE).exists() && VIEW[0].load(Ordering::Relaxed) != 0 {
        REPLACED[1].store(crate::host::now_ms(), Ordering::Relaxed);
        REPLACED[0].fetch_add(1, Ordering::Relaxed);
    }
    // Every piece there now: those of earlier runs, and this run's.
    let names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    let covers = sort_pieces(names, "").0.pop().unwrap_or_default();
    for taken in lock(&library.taken).iter_mut() {
        taken.on_disk = true;
    }
    if let Some(index) = lock(&INDEX).as_mut() {
        index.tidied(covers);
    }
    SAVED.store(size as u64, Ordering::Relaxed);
    tracing::info!(
        bytes = size,
        pipelines = stored,
        files_before = BLOB.load(Ordering::Relaxed),
        "host pipeline library tidied: the main file holds what this run used"
    );
    true
}

/// Writes each fresh library taken and not yet on disk as a piece of its
/// own; the bytes written.
fn write_pieces(dir: &std::path::Path, library: &Library) -> u64 {
    /// Pieces up to this size are written from memory, at the thread's
    /// (background) I/O priority; larger ones (a first run's) through a
    /// mapping of the file, not as that much more memory.
    const IN_MEMORY: usize = 64 << 20;
    static COUNT: AtomicU64 = AtomicU64::new(0);
    library.take_fresh();
    let waiting: Vec<(usize, ID3D12PipelineLibrary1)> = lock(&library.taken)
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.on_disk)
        .map(|(at, t)| (at, t.library.clone()))
        .collect();
    let mut bytes = 0;
    for (at, piece) in waiting {
        let path = dir.join(piece_name(run_stamp(), COUNT.fetch_add(1, Ordering::Relaxed)));
        let written = {
            let _all = one_call();
            let _call = call("serialise", "new pipelines");
            // SAFETY: a plain query; nothing is stored in a taken library.
            let size = unsafe { piece.GetSerializedSize() };
            let result = if size <= IN_MEMORY || !mapped() {
                let mut buffer = vec![0u8; size];
                // SAFETY: a buffer of the size the library asks for.
                unsafe { piece.Serialize(&mut buffer) }
                    .map_err(|e| std::io::Error::other(e.to_string()))
                    .and_then(|()| write_atomically(&path, &buffer))
            } else {
                let tmp = path.with_extension("tmp");
                let result = serialise(&piece, &tmp, size).and_then(|()| std::fs::rename(&tmp, &path));
                if result.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                result
            };
            result.map(|()| size)
        };
        match written {
            Ok(size) => {
                if let Some(taken) = lock(&library.taken).get_mut(at) {
                    taken.on_disk = true;
                }
                if let (Some(index), Some(name)) = (lock(&INDEX).as_mut(), path.file_name().and_then(|n| n.to_str())) {
                    index.files.insert(name.to_owned(), index.run);
                }
                bytes += size as u64;
                crate::host::trail(|| format!("pipeline library: a piece of {size} bytes written"));
            }
            Err(e) => tracing::warn!(error = %e, "new host pipelines not written (tried again at the next save)"),
        }
    }
    bytes
}

/// Writes the index, if this run used a pipeline: a run that used none
/// (one that ended early) is not counted. The files this run loaded from
/// are marked as used in it first.
fn write_index(dir: &std::path::Path, library: &Library) {
    if kept_count() == 0 {
        return;
    }
    if let Some(index) = lock(&INDEX).as_mut() {
        for part in std::iter::once(&library.main).chain(&library.pieces) {
            if !part.file.is_empty() && part.hits.load(Ordering::Relaxed) > 0 {
                index.files.insert(part.file.clone(), index.run);
            }
        }
    }
    let text = lock(&INDEX).as_ref().map(Index::text);
    if let Some(text) = text
        && let Err(e) = write_atomically(&dir.join(INDEX_FILE), text.as_bytes())
    {
        tracing::warn!(error = %e, "host pipeline index not written");
    }
}

/// One writer of the library's files at a time: the save at the end, the
/// watch's, a worker's (`DILIH_PSO_SAVE_PLAY=1`); they share staging files.
static WRITING: Mutex<()> = Mutex::new(());

/// New pipelines written as pieces, then the index and the lists; with
/// `tidy_too`, the main file written anew first if [`tidy_wanted`] says so.
fn save_pieces(tidy_too: bool) {
    let _one = lock(&WRITING);
    let (Some(lists), Some(dir), Some(library)) = (DIR.get(), library_dir(), library()) else { return };
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::warn!(error = %e, "host pipeline library not saved");
        return;
    }
    // The fresh library is taken first, so a tidy holds every pipeline
    // stored until now (as a piece, those stored later).
    library.take_fresh();
    let tidied = tidy_too && tidy_wanted(library) && tidy(dir, library);
    let bytes = write_pieces(dir, library);
    if bytes > 0 {
        SAVED.store(bytes, Ordering::Relaxed);
    }
    write_index(dir, library);
    if !USED_CHANGED.swap(false, Ordering::Relaxed) && bytes == 0 && !tidied {
        return;
    }
    match write_lists(lists) {
        Ok(early) => tracing::info!(
            bytes,
            tidied,
            early,
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipeline library: new pipelines saved"
        ),
        Err(e) => tracing::warn!(error = %e, "host pipeline lists not saved"),
    }
}

/// The run's end: new pipelines, the index and the lists, and a tidy if
/// one is due.
fn save_at_end() {
    save_pieces(true);
}

/// Title pipelines created since the start (counted at creation): many in a
/// second means the title is loading.
pub(crate) static CREATED: AtomicU64 = AtomicU64::new(0);

/// Presents in a second below which the title is taken to be idle (paused
/// without drawing, minimised, held up by a load).
const IDLE_FRAMES: u64 = 2;
/// Title pipelines created in a second from which it is taken to be loading
/// (it creates some 84,000 while it loads, few while it plays).
const LOADING_CREATED: u64 = 200;
/// Quiet seconds in a row before a save, and the least time between saves.
const QUIET_SECONDS: u32 = 2;
const SAVE_GAP: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether a second with `frames` presents and `created` title pipelines
/// created is a quiet one: the title idle or loading.
fn quiet(frames: u64, created: u64) -> bool {
    frames < IDLE_FRAMES || created >= LOADING_CREATED
}

/// A thread of its own, at background priority (its disk and memory
/// requests go behind the title's), that looks once a second whether the
/// title is idle or loading, and then writes what waits ([`save_pieces`]).
fn keep_watch() {
    let watch = || {
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
        let counts = || (crate::queue::presents_so_far(), CREATED.load(Ordering::Relaxed));
        let mut seen = counts();
        let (mut calm, mut last) = (0u32, std::time::Instant::now());
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now = counts();
            calm = if quiet(now.0.saturating_sub(seen.0), now.1.saturating_sub(seen.1)) { calm + 1 } else { 0 };
            seen = now;
            if calm >= QUIET_SECONDS
                && last.elapsed() >= SAVE_GAP
                && library().is_some_and(Library::pending)
            {
                save_pieces(false);
                last = std::time::Instant::now();
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("dilih-library-watch".into()).spawn(watch) {
        tracing::warn!(error = %e, "no watch for quiet moments: new host pipelines are written at the end only");
    }
}

// ---- The whole library, saved during play (`DILIH_PSO_SAVE_PLAY=1`) ------

/// When [`save`] last wrote (or looked at writing) the library.
static LAST_SAVE: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// A save running on [`save_due`]'s thread.
static SAVING_NOW: AtomicBool = AtomicBool::new(false);

/// (`DILIH_PSO_SAVE_PLAY=1`) Called once a second by the host's sweep: a library with pipelines not yet written is saved on a
/// thread of its own once that many seconds passed since the last save. Without it a save came only
/// from a pipeline worker after a make, at most every 20 s, and at a clean exit: pipelines made in
/// the last 20 s before the watchdog ends a run were never written (run-49: 18 made at 355 s, last
/// save 341 s, run ended at 360 s; the next run made them again, 3.7 s of waits in one frame).
/// Without the switch the watch thread saves ([`keep_watch`]).
pub(crate) fn save_due() {
    if !save_in_play() {
        return;
    }
    static S: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let secs = *S.get_or_init(|| {
        let s = std::env::var("DILIH_LIBRARY_SAVE_S").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0u64);
        tracing::info!(
            "host pipeline library: written {} (DILIH_LIBRARY_SAVE_S={s})",
            if s == 0 { "by the workers at most every 20 s and at exit, as before" } else { "when pipelines wait to be written and the last save is that many seconds old" }
        );
        s
    });
    let pending = library().map_or(0, |l| l.added.load(Ordering::Relaxed));
    if secs == 0 || pending == 0 && !USED_CHANGED.load(Ordering::Relaxed) {
        return;
    }
    if LAST_SAVE.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(secs)) {
        return;
    }
    if SAVING_NOW.swap(true, Ordering::Relaxed) {
        return;
    }
    let work = || {
        save(true);
        SAVING_NOW.store(false, Ordering::Relaxed);
    };
    if std::thread::Builder::new().name("dilih-library-save".into()).spawn(work).is_err() {
        SAVING_NOW.store(false, Ordering::Relaxed);
    }
}

/// A save: `now` at the run's end (and the sweep's, with the switch),
/// otherwise a pipeline worker's. Without `DILIH_PSO_SAVE_PLAY=1` only the
/// end's does anything ([`save_at_end`]): during play the watch thread
/// writes, and only while the title is idle or loading.
///
/// With the switch: writes the library and the early list if pipelines
/// were added since the last save and `SAVE_EVERY` has passed (or `now`).
pub(crate) fn save(now: bool) {
    if !save_in_play() {
        if now {
            save_at_end();
        }
        return;
    }
    const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(20);
    let (Some(_), Some(_)) = (DIR.get(), library()) else { return };
    {
        let mut last = LAST_SAVE.lock().unwrap_or_else(|e| e.into_inner());
        if !now && last.is_some_and(|t| t.elapsed() < SAVE_EVERY) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    if !now && async_save() {
        if SAVING_NOW.swap(true, Ordering::AcqRel) {
            ASYNC_SAVES[1].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let work = || {
            /// The flag is let go however the save ends.
            struct Done;
            impl Drop for Done {
                fn drop(&mut self) {
                    SAVING_NOW.store(false, Ordering::Release);
                }
            }
            let _done = Done;
            write_now();
        };
        if std::thread::Builder::new().name("dilih-library-save".into()).spawn(work).is_ok() {
            ASYNC_SAVES[0].fetch_add(1, Ordering::Relaxed);
            return;
        }
        SAVING_NOW.store(false, Ordering::Release);
    }
    write_now();
}

/// Whether a save that is not forced runs on a thread of its own instead of
/// the pipeline worker that asked for it: the serialisation holds the
/// library's store lock for as long as it writes (a second and more for a 1
/// GB library), and the worker's other pipelines wait behind it.
fn async_save() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_ASYNC_PSO_SAVE"))
}

/// Saves [`async_save`] sent to a thread of their own, and those left out
/// because one was still writing.
pub(crate) static ASYNC_SAVES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`save`]'s writing, at once (`DILIH_PSO_SAVE_PLAY=1`).
fn write_now() {
    // One writer at a time: the thread of [`async_save`], a worker's, the
    // exit's; they share the staging file.
    let _one = lock(&WRITING);
    let (Some(lists), Some(dir), Some(library)) = (DIR.get(), library_dir(), library()) else { return };
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::warn!(error = %e, "host pipeline library not saved");
        return;
    }
    let tmp = dir.join(LIBRARY_FILE).with_extension("tmp");
    // The bytes of the library written to `tmp`; 0 when no pipeline was
    // added: the library on disk is then what it was, and only the early
    // list is written (a title pipeline first drawn with wrote all 1,352 MB
    // of the library again: run 60's second save).
    let bytes = {
        let _all = one_call();
        // No store between asking the size and writing; loads go on.
        let _alone = library.saving.write().unwrap_or_else(|e| e.into_inner());
        let added = library.added.load(Ordering::Relaxed);
        if !USED_CHANGED.swap(false, Ordering::Relaxed) && added == 0 {
            return;
        }
        if added == 0 {
            0
        } else {
            // SAFETY: a plain query.
            let size = unsafe { library.main.library.GetSerializedSize() };
            let _call = call("serialise", "the whole library");
            if let Err(e) = serialise(&library.main.library, &tmp, size) {
                tracing::warn!(error = %e, "host pipeline library not serialised");
                let _ = std::fs::remove_file(&tmp);
                return;
            }
            library.added.store(0, Ordering::Relaxed);
            SAVED.store(size as u64, Ordering::Relaxed);
            size
        }
    };
    let library_written = if bytes > 0 { replace_library(dir, &tmp) } else { Ok(()) };
    if bytes > 0 && library_written.is_ok() {
        // The index no longer says what the main file holds: the next run
        // that writes pieces starts a new one.
        let _ = std::fs::remove_file(dir.join(INDEX_FILE));
        // In place unless the system refused and the new one waits beside it.
        let in_place = !dir.join(NEXT_FILE).exists();
        if in_place && VIEW[0].load(Ordering::Relaxed) != 0 {
            REPLACED[1].store(crate::host::now_ms(), Ordering::Relaxed);
            REPLACED[0].fetch_add(1, Ordering::Relaxed);
        }
        crate::host::trail(|| {
            format!(
                "pipeline library: saved {bytes} bytes, {}",
                if in_place { "renamed over the library's file" } else { "left beside the library's file for the next start" }
            )
        });
    }
    match library_written.and_then(|()| write_lists(lists)) {
        Ok(early) => tracing::info!(
            bytes,
            early,
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipeline library saved"
        ),
        Err(e) => tracing::warn!(error = %e, "host pipeline library not saved"),
    }
}

/// Writes the slow list and the early list; the early list's length.
fn write_lists(dir: &std::path::Path) -> std::io::Result<usize> {
    // Through `used`: a process that asked for none yet (`dilih shaders`)
    // must not write the earlier runs' list over with nothing.
    let used: Vec<String> = used().iter().flatten().cloned().collect();
    let slow: Vec<String> = slow_ones().iter().flatten().map(|(key, ms)| format!("{key} {ms}")).collect();
    write_atomically(&dir.join(SLOW_FILE), slow.join("\n").as_bytes())?;
    write_atomically(&dir.join(EARLY_FILE), used.join("\n").as_bytes())?;
    if variants_on() {
        let text = variants().as_ref().map(variants_text).unwrap_or_default();
        write_atomically(&dir.join(VARIANTS_FILE), text.as_bytes())?;
    }
    Ok(used.len())
}

/// Writes the library's `size` serialised bytes to the file `tmp`: through
/// a mapping of that file, so that the bytes are the file's pages and not
/// 1.3 GB more of the process's own memory for the seconds a save takes;
/// through a buffer where the file cannot be mapped (and with
/// `DILIH_LIBRARY_MAP=0`).
fn serialise(library: &ID3D12PipelineLibrary1, tmp: &std::path::Path, size: usize) -> std::io::Result<()> {
    let failed = |e: windows::core::Error| std::io::Error::other(e.to_string());
    if mapped()
        && let Some(mut file) = Mapped::create(tmp, size)
    {
        // SAFETY: a buffer of the size the library asks for.
        return unsafe { library.Serialize(file.bytes_mut()) }.map_err(failed);
    }
    let mut bytes = vec![0u8; size];
    // SAFETY: a buffer of the size the library asks for.
    unsafe { library.Serialize(&mut bytes) }.map_err(failed)?;
    std::fs::write(tmp, &bytes)
}

/// Renames the written library `tmp` over the library's file in `dir`. This
/// run may have that file mapped: Windows 11 replaces a mapped file, and
/// the mapping goes on reading the old one for as long as a handle on it
/// is open ([`holds`]; with none, only the pages in memory at that moment
/// stay: the rest read as zeros). Where a system refuses, the new library
/// is left beside it as [`NEXT_FILE`] for the next start.
fn replace_library(dir: &std::path::Path, tmp: &std::path::Path) -> std::io::Result<()> {
    std::fs::rename(tmp, dir.join(LIBRARY_FILE)).or_else(|_| std::fs::rename(tmp, dir.join(NEXT_FILE)))
}

/// Writes `bytes` to a temporary file beside `path`, then renames it over
/// `path`: a reader never sees a part. Serialised so concurrent worker and
/// shutdown saves do not race on the same staging file or target rename.
fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::AtomicU64;
    static WRITING: Mutex<()> = Mutex::new(());
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp-{}-{n}", std::process::id()));
    let tmp = path.with_file_name(name);
    let res = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// How long each title pipeline that took long to make took, in ms (beside
/// the early list; a key may be there more than once).
const SLOW_FILE: &str = "slow-pipelines.txt";
/// A pipeline that takes this long is one ([`slow`]).
pub(crate) const SLOW_MS: u64 = 1000;
static SLOW: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

fn slow_ones() -> std::sync::MutexGuard<'static, Option<std::collections::HashMap<String, u64>>> {
    let mut slow = SLOW.lock().unwrap_or_else(|e| e.into_inner());
    if slow.is_none() {
        let listed = DIR.get().and_then(|d| std::fs::read_to_string(d.join(SLOW_FILE)).ok()).unwrap_or_default();
        *slow = Some(
            listed
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter_map(|(key, ms)| Some((key.to_owned(), ms.parse().ok()?)))
                .collect(),
        );
    }
    slow
}

/// Whether making the title pipeline with `key` took [`SLOW_MS`] in this or
/// an earlier run.
pub(crate) fn slow(key: &str) -> bool {
    slow_ones().as_ref().is_some_and(|s| s.contains_key(key))
}

/// The title pipeline with `key` took `ms` to make.
pub(crate) fn note_time(key: &str, ms: u64) {
    if ms < SLOW_MS {
        return;
    }
    let mut slow = slow_ones();
    let known = slow.get_or_insert_default().entry(key.to_owned()).or_insert(0);
    if ms > *known {
        *known = ms;
        // With the next save of the early list.
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

/// Title pipeline keys requested by draws or dispatches (this run and the last).
static USED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static USED_CHANGED: AtomicBool = AtomicBool::new(false);

fn used() -> std::sync::MutexGuard<'static, Option<HashSet<String>>> {
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    if used.is_none() {
        let listed = DIR
            .get()
            .and_then(|d| std::fs::read_to_string(d.join(EARLY_FILE)).ok())
            .unwrap_or_default();
        let set: HashSet<String> = listed.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
        tracing::info!(pipelines = set.len(), "title pipelines to start early");
        *used = Some(set);
    }
    used
}

/// Whether the title pipeline with `key` was requested in this or an earlier run.
///
/// `DILIH_EARLY_ALL=1`: every title pipeline is started at creation,
/// requested before or not, so that the driver's own cache holds it for
/// later runs.
pub(crate) fn wanted_early(key: &str) -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    if *ALL.get_or_init(|| std::env::var_os("DILIH_EARLY_ALL").is_some_and(|v| v == "1")) {
        return true;
    }
    used().as_ref().is_some_and(|s| s.contains(key))
}

/// Whether `key` is on the early list itself (`DILIH_EARLY_ALL` aside).
pub(crate) fn listed(key: &str) -> bool {
    used().as_ref().is_some_and(|s| s.contains(key))
}

/// Beside the early list: the render target formats each title pipeline
/// was drawn into that it does not declare (one line each: its key, then
/// the nine formats as `make::variant` has them), so that the next run
/// makes those variants at the title's creation as it makes the pipeline
/// itself ([`variants_of`]). Each variant is in the early list and the
/// pipeline book by its own key too, so `dilih warm --used` makes them: the
/// warm-up made only the title's own pipelines, and a run after it still
/// compiled 1,300 to 1,500 pipelines at their first draws.
const VARIANTS_FILE: &str = "early-variants.txt";

type Variants = std::collections::HashMap<String, Vec<[u32; 9]>>;
static VARIANTS: Mutex<Option<Variants>> = Mutex::new(None);

/// Whether the variants drawn are listed, booked and made early
/// ([`VARIANTS_FILE`]). On by default; `DILIH_PSO_VARIANTS=0`: none of it,
/// as before.
pub(crate) fn variants_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_PSO_VARIANTS"))
}

fn variants() -> MutexGuard<'static, Option<Variants>> {
    let mut listed = lock(&VARIANTS);
    if listed.is_none() {
        let text = DIR.get().and_then(|d| std::fs::read_to_string(d.join(VARIANTS_FILE)).ok()).unwrap_or_default();
        let read = read_variants(&text);
        tracing::info!(
            pipelines = read.len(),
            variants = read.values().map(Vec::len).sum::<usize>(),
            "title pipeline variants to make early (DILIH_PSO_VARIANTS=0: none)"
        );
        *listed = Some(read);
    }
    listed
}

fn read_variants(text: &str) -> Variants {
    let mut all = Variants::new();
    for line in text.lines() {
        let Some((key, formats)) = line.split_once(' ') else { continue };
        let numbers: Vec<u32> = formats.split(',').filter_map(|f| f.trim().parse().ok()).collect();
        if let Ok(formats) = <[u32; 9]>::try_from(numbers) {
            let of = all.entry(key.to_owned()).or_default();
            if !of.contains(&formats) {
                of.push(formats);
            }
        }
    }
    all
}

fn variants_text(all: &Variants) -> String {
    let mut lines: Vec<String> = all
        .iter()
        .flat_map(|(key, list)| {
            list.iter().map(move |f| {
                let f: Vec<String> = f.iter().map(u32::to_string).collect();
                format!("{key} {}", f.join(","))
            })
        })
        .collect();
    lines.sort();
    lines.join("\n")
}

/// A draw into views of `formats` made a variant of the title pipeline with
/// `key` (`make::variant`).
pub(crate) fn note_variant(key: &str, formats: &[u32; 9]) {
    if !variants_on() {
        return;
    }
    let mut listed = variants();
    let all = listed.get_or_insert_with(Variants::new);
    let count: usize = all.values().map(Vec::len).sum();
    let of = all.entry(key.to_owned()).or_default();
    if count < EARLY_MAX && !of.contains(formats) {
        of.push(*formats);
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

/// The formats of the variants earlier runs drew the title pipeline with
/// `key` into.
pub(crate) fn variants_of(key: &str) -> Vec<[u32; 9]> {
    if !variants_on() {
        return Vec::new();
    }
    variants().as_ref().and_then(|all| all.get(key).cloned()).unwrap_or_default()
}

/// A draw or dispatch requested the title pipeline with `key`.
pub(crate) fn note_used(key: &str) {
    let mut used = used();
    let set = used.get_or_insert_with(HashSet::new);
    if set.len() < EARLY_MAX && set.insert(key.to_owned()) {
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cold_pieces_are_those_unused_for_the_time_and_not_let_go_since() {
        // (touched, trimmed): used at 100 s; at 10 s and let go at 80; at 10 s, let go at 5.
        let uses = [(100_000, 0), (10_000, 80_000), (10_000, 5_000), (50_000, 0)];
        assert_eq!(super::cold(&uses, 120_000, 60_000), vec![2, 3]);
        assert!(super::cold(&uses, 120_000, 3_600_000).is_empty());
    }

    use super::*;

    #[test]
    fn names_change_with_what_goes_into_the_pipeline() {
        let a = name("graphics", b"root", &[b"vs", b"ps"], "state");
        assert_eq!(a, name("graphics", b"root", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps2"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps"], "state2"));
        assert_ne!(a, name("graphics", b"root2", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("mesh", b"root", &[b"vs", b"ps"], "state"));
        // Parts do not run into each other.
        assert_ne!(a, name("graphics", b"root", &[b"vsp", b"s"], "state"));
    }

    #[test]
    fn a_rejected_blob_gives_an_empty_library() {
        let Some(device) = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device1>().ok()) else {
            return; // no host GPU here
        };
        let library = open(&device, Blob::Held(b"not a pipeline library".repeat(16))).expect("an empty library");
        // SAFETY: a plain query on a live library.
        assert!(unsafe { library.main.library.GetSerializedSize() } > 0);
        assert!(matches!(library.main._blob, Blob::None));
        assert!(library.main_refused);
    }

    #[test]
    fn the_index_reads_back_what_it_wrote() {
        let mut index = Index::begin(None, true);
        assert_eq!((index.run, index.first, index.legacy), (1, 1, true));
        index.mark("aa");
        index.mark("bb");
        index.covers = piece_name(0x1234, 7);
        let text = index.text();
        assert!(text.starts_with(INDEX_HEAD));
        assert_eq!(Index::read(&text), Some(index));
        // Another file, or a damaged head: no index.
        assert_eq!(Index::read("something else\nrun 3"), None);
        // Lines it does not know are passed over.
        let read = Index::read(&format!("{INDEX_HEAD}\nrun 4\nname x\nname y 2\nodd line\n")).unwrap();
        assert_eq!(read.run, 4);
        assert_eq!(read.names.len(), 1);
        assert_eq!(read.names["y"], 2);
    }

    #[test]
    fn each_run_is_counted_and_marks_what_it_used() {
        let mut index = Index::begin(None, false);
        index.mark("a");
        index.mark("b");
        let mut index = Index::begin(Index::read(&index.text()), true);
        assert_eq!((index.run, index.first, index.legacy), (2, 1, false), "a main file written with an index is not legacy");
        assert_eq!(index.runs(), 2);
        index.mark("a");
        assert_eq!(index.names["a"], 2);
        assert_eq!(index.names["b"], 1);
        index.forget();
        assert!(index.names.is_empty());
        assert_eq!(index.runs(), 1);
    }

    #[test]
    fn the_shape_tells_stale_from_recently_used() {
        let mut index = Index { run: 10, first: 1, ..Index::default() };
        for (name, run) in [("now", 10), ("last", 9), ("four_ago", 6), ("five_ago", 5), ("old", 1)] {
            index.names.insert(name.to_owned(), run);
        }
        let s = index.shape(1, 3);
        assert_eq!((s.runs, s.listed, s.pieces), (10, 5, 3));
        // Used within the last five runs but not in this one.
        assert_eq!(s.recent_absent, 2);
        assert_eq!(s.stale, 2);
        index.tidied(piece_name(5, 0));
        assert_eq!(index.names.len(), 1);
        assert_eq!(index.covers, piece_name(5, 0));
        // An older piece never moves `covers` back.
        index.tidied(piece_name(4, 9));
        assert_eq!(index.covers, piece_name(5, 0));
    }

    #[test]
    fn a_tidy_waits_for_enough_runs_and_loses_next_to_nothing() {
        let shape = Shape { runs: 5, used: 3000, recent_absent: 0, stale: 0, listed: 3000, pieces: 2, legacy: false };
        assert!(!tidy_due(&shape), "nothing to gain");
        assert!(tidy_due(&Shape { legacy: true, ..shape }), "a main file of unknown contents");
        assert!(tidy_due(&Shape { pieces: MAX_PIECES, ..shape }), "pieces piling up");
        assert!(tidy_due(&Shape { stale: 800, listed: 3800, ..shape }), "a fifth stale");
        assert!(!tidy_due(&Shape { stale: 63, listed: 100, used: 37, ..shape }), "too few stale to bother");
        // Too early to know what the runs use.
        assert!(!tidy_due(&Shape { runs: MIN_RUNS - 1, legacy: true, ..shape }));
        // A short run (the menus): much a recent run used would be lost.
        assert!(!tidy_due(&Shape { recent_absent: 900, legacy: true, ..shape }));
        assert!(tidy_due(&Shape { recent_absent: 60, legacy: true, ..shape }), "2% of 3,000 may go");
        assert!(!tidy_due(&Shape { used: 0, legacy: true, ..shape }));
    }

    #[test]
    fn pieces_sort_as_written_and_covered_ones_are_told_apart() {
        assert!(is_piece(&piece_name(1, 2)));
        assert!(!is_piece(LIBRARY_FILE));
        assert!(!is_piece(&format!("{}.tmp-12-0", piece_name(1, 2))));
        assert!(!is_piece("host-pipelines.tmp"));
        assert!(piece_name(0xff, 999_999) < piece_name(0x100, 0));
        assert!(piece_name(7, 9) < piece_name(7, 10));
        let names = vec![
            piece_name(3, 0),
            "early-pipelines.txt".to_owned(),
            piece_name(1, 1),
            piece_name(1, 0),
            LIBRARY_FILE.to_owned(),
            piece_name(2, 0),
        ];
        let (load, covered) = sort_pieces(names.clone(), "");
        assert_eq!(load, [piece_name(1, 0), piece_name(1, 1), piece_name(2, 0), piece_name(3, 0)]);
        assert!(covered.is_empty());
        let (load, covered) = sort_pieces(names, &piece_name(1, 1));
        assert_eq!(load, [piece_name(2, 0), piece_name(3, 0)]);
        assert_eq!(covered, [piece_name(1, 0), piece_name(1, 1)]);
    }

    #[test]
    fn idle_or_loading_seconds_are_quiet() {
        assert!(quiet(0, 0), "nothing presented");
        assert!(quiet(1, 0));
        assert!(!quiet(60, 0), "playing");
        assert!(!quiet(30, 20), "playing, a few new pipelines");
        assert!(quiet(30, 2_000), "a loading screen creating pipelines");
    }

    #[test]
    fn files_no_recent_run_used_go_then_the_oldest_past_the_cap() {
        let mb = 1u64 << 20;
        let files: Vec<(String, u64)> = vec![
            (LIBRARY_FILE.to_owned(), 900 * mb),
            (piece_name(1, 0), 300 * mb),
            (piece_name(2, 0), 200 * mb),
            (piece_name(3, 0), 100 * mb),
            (piece_name(4, 0), 50 * mb),
        ];
        let last: std::collections::HashMap<String, u64> = [
            (LIBRARY_FILE, 10),
            (piece_name(1, 0).as_str(), 5), // not used in five runs
            (piece_name(2, 0).as_str(), 8),
            (piece_name(3, 0).as_str(), 9),
        ]
        .into_iter()
        .map(|(n, r)| (n.to_owned(), r))
        .collect();
        // No cap: only the stale one (a file the index does not know is new).
        assert_eq!(to_drop(&files, &last, 10, None), [piece_name(1, 0)]);
        // 1,100 MB: the main file (used last), the unknown piece (now), then the
        // piece of run 9 fits; that of run 8 does not.
        assert_eq!(to_drop(&files, &last, 10, Some(1100 * mb)), [piece_name(1, 0), piece_name(2, 0)]);
        // A cap below the most recently used file alone keeps that file (of
        // one run, the main file first).
        let gone = to_drop(&files, &last, 10, Some(10 * mb));
        assert!(!gone.contains(&LIBRARY_FILE.to_owned()), "the most recently used is kept");
        assert_eq!(gone.len(), 4);
        // The main file is stale too once no run loaded from it in five runs.
        assert!(to_drop(&files, &last, 15, None).contains(&LIBRARY_FILE.to_owned()));
    }

    #[test]
    fn the_index_keeps_when_each_file_was_used() {
        let mut index = Index::begin(None, true);
        index.files.insert(piece_name(1, 2), 1);
        index.files.insert(LIBRARY_FILE.to_owned(), 1);
        let back = Index::read(&index.text()).unwrap();
        assert_eq!(back, index);
        let mut next = Index::begin(Some(back), true);
        next.tidied(piece_name(1, 2));
        assert_eq!(next.files[LIBRARY_FILE], 2, "a tidy writes the main file in this run");
        next.forget();
        assert!(!next.files.contains_key(LIBRARY_FILE));
    }

    #[test]
    fn the_start_removes_files_no_recent_run_loaded_from() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join(LIBRARY_FILE), b"main").unwrap();
        for n in 0..3 {
            std::fs::write(d.join(piece_name(7, n)), b"piece").unwrap();
        }
        // A piece a tidy put into the main file, and one of no recent run.
        let mut index = Index { run: 20, first: 1, covers: piece_name(7, 0), ..Index::default() };
        index.files.insert(LIBRARY_FILE.to_owned(), 19);
        index.files.insert(piece_name(7, 1), 12);
        index.files.insert("gone-meanwhile".to_owned(), 20);
        std::fs::write(d.join(INDEX_FILE), index.text()).unwrap();
        let index = prepare(d);
        assert_eq!(index.run, 21);
        assert!(d.join(LIBRARY_FILE).exists());
        assert!(!d.join(piece_name(7, 0)).exists(), "covered by the main file");
        if prune_cap().is_some() {
            assert!(!d.join(piece_name(7, 1)).exists(), "stale");
            assert!(!index.files.contains_key(&piece_name(7, 1)));
        }
        assert!(d.join(piece_name(7, 2)).exists(), "unknown to the index: kept, as of this run");
        assert_eq!(index.files.get(&piece_name(7, 2)), Some(&21));
        assert!(!index.files.contains_key("gone-meanwhile"));
    }

    #[test]
    fn the_sweep_keeps_this_translation_and_the_last_others() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for (name, opened) in [("library-aa", 5), ("library-bb", 9), ("library-cc", 7), ("library-dd", 1)] {
            std::fs::create_dir(d.join(name)).unwrap();
            std::fs::write(d.join(name).join(OPENED_FILE), opened.to_string()).unwrap();
            std::fs::write(d.join(name).join(LIBRARY_FILE), b"x").unwrap();
        }
        // The files of one library for all translations, and the lists beside them.
        for name in [LIBRARY_FILE, NEXT_FILE, INDEX_FILE, &piece_name(1, 0), "host-pipelines.tmp"] {
            std::fs::write(d.join(name), b"old").unwrap();
        }
        for name in [EARLY_FILE, SLOW_FILE, VARIANTS_FILE, "known-pipelines.bin", "warm-done.txt"] {
            std::fs::write(d.join(name), b"list").unwrap();
        }
        sweep(d, "library-dd", 1);
        let mut left = file_names(d);
        left.sort();
        assert_eq!(
            left,
            [EARLY_FILE, VARIANTS_FILE, "known-pipelines.bin", "library-bb", "library-dd", SLOW_FILE, "warm-done.txt"]
        );
        sweep(d, "library-dd", 0);
        assert!(!d.join("library-bb").exists());
        assert!(d.join("library-dd").join(LIBRARY_FILE).exists(), "this run's own is never removed");
    }

    #[test]
    fn variants_read_back_as_written() {
        let mut all = Variants::new();
        all.insert("k1".to_owned(), vec![[1, 2, 0, 0, 0, 0, 0, 0, 40], [3, 0, 0, 0, 0, 0, 0, 0, 0]]);
        all.insert("k2".to_owned(), vec![[28; 9]]);
        let text = variants_text(&all);
        assert_eq!(read_variants(&text), all);
        // Damaged lines and repeats are passed over.
        let read = read_variants(&format!("{text}\nk3 1,2\nk4\nk2 28,28,28,28,28,28,28,28,28\n"));
        assert_eq!(read, all);
        assert_eq!(key_folder(&[0xab; 32]), "library-abababababababab");
    }

    /// A mapped file reads as the file's bytes, a file written through a
    /// mapping holds what was written, and the library's file can be
    /// replaced while it is mapped (or the new one waits as the next).
    #[test]
    fn the_library_file_is_mapped_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        assert!(matches!(Blob::of(dir.path()), Blob::None), "no file yet");
        std::fs::write(&path, b"").unwrap();
        assert!(matches!(Blob::of(dir.path()), Blob::None), "an empty file");
        let old: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        std::fs::write(&path, &old).unwrap();
        let blob = Blob::of(dir.path());
        assert!(matches!(blob, Blob::Mapped(_)) || !mapped());
        assert_eq!(blob.bytes(), &old[..]);
        // A save while the old file is mapped.
        let tmp = path.with_extension("tmp");
        let new: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        {
            let mut file = Mapped::create(&tmp, new.len()).expect("a new file, mapped");
            file.bytes_mut().copy_from_slice(&new);
        }
        assert_eq!(std::fs::read(&tmp).unwrap(), new);
        replace_library(dir.path(), &tmp).unwrap();
        assert!(!tmp.exists());
        // The mapping still reads the old library.
        assert_eq!(blob.bytes(), &old[..]);
        drop(blob);
        // The next start reads the new one, wherever the save left it.
        assert_eq!(Blob::of(dir.path()).bytes(), &new[..]);
        assert!(!dir.path().join(NEXT_FILE).exists());
    }

    /// The bytes at `at` of the pattern the test below writes.
    fn pattern(at: usize, out: &mut [u8]) {
        for (i, word) in out.chunks_exact_mut(4).enumerate() {
            let v = ((at / 4 + i) as u32).wrapping_mul(2_654_435_761).wrapping_add(1);
            word.copy_from_slice(&v.to_le_bytes());
        }
    }

    /// A file of `len` bytes (whole MiB) of [`pattern`], written past the
    /// system's cache: none of its pages is in memory afterwards. False
    /// where the folder's file system does not take such writes.
    fn write_uncached(path: &std::path::Path, len: usize) -> bool {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH
        const UNCACHED: u32 = 0x2000_0000 | 0x8000_0000;
        const CHUNK: usize = 1 << 20;
        let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(UNCACHED)
            .open(path)
        else {
            return false;
        };
        // Such writes want a buffer on a sector boundary.
        let mut store = vec![0u8; CHUNK + 4096];
        let start = store.as_ptr().align_offset(4096);
        for at in (0..len).step_by(CHUNK) {
            let chunk = &mut store[start..start + CHUNK];
            pattern(at, chunk);
            if file.write_all(chunk).is_err() {
                return false;
            }
        }
        true
    }

    /// The device loss of runs 72, 73 and 82: the library's file is
    /// replaced while it is mapped, and pages of the mapping that were not
    /// in memory then are read afterwards (in the runs: pages the trim let
    /// go and Windows gave to something else). With the file's handle kept
    /// open they still read as the old file. (With it closed, as before,
    /// all but the first few read as zeros on the PC this was found on.)
    #[test]
    fn a_replaced_library_file_still_reads_from_the_disk() {
        const LEN: usize = 8 << 20;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        if !write_uncached(&path, LEN) {
            return; // no uncached writes here: nothing to show
        }
        let mapped = Mapped::open_holding(&path, true).expect("the file, mapped");
        // A save: the new library, renamed over the mapped one.
        let tmp = path.with_extension("tmp");
        {
            let mut file = Mapped::create(&tmp, LEN).expect("a new file, mapped");
            file.bytes_mut().fill(0xEE);
        }
        replace_library(dir.path(), &tmp).unwrap();
        // Every page of the old mapping, read for the first time now.
        let mut expected = vec![0u8; 4096];
        for (page, bytes) in mapped.bytes().chunks(4096).enumerate() {
            pattern(page * 4096, &mut expected);
            assert!(bytes == &expected[..], "page {page} of the replaced library no longer reads as the old file");
        }
    }

    #[test]
    fn concurrent_write_atomically_never_fails_or_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("host-pipelines.bin");
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let target = target.clone();
                std::thread::spawn(move || {
                    let payload = vec![b'a' + t as u8; 4096];
                    for _ in 0..30 {
                        write_atomically(&target, &payload).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let final_bytes = std::fs::read(&target).unwrap();
        assert_eq!(final_bytes.len(), 4096);
        assert!(final_bytes.iter().all(|&b| b == final_bytes[0]));
    }
}
