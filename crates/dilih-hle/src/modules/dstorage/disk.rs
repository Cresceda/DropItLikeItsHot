//! (`DILIH_DSTORAGE_DISK_CACHE_GB=N`, off unless set or 0) Decoded results
//! of compressed storage requests kept on disk across runs, at most N GB:
//! `<DILIH_CACHE_DIR or %LOCALAPPDATA%\dilih\cache>\dstorage\data.bin` and
//! `index.bin`. While the camera turns, 77-96 % of the requests are pieces
//! decoded before (AO232/AO236/AO237); a piece found here is read and copied,
//! not read from the title's file nor inflated nor unpacked.
//!
//! **Key**: the source file (its path, size and time written, so an updated
//! game finds nothing old), offset, sizes and compression, and [`VERSION`].
//!
//! **Never on the frame's way** (unlike `DILIH_DSTORAGE_SAME`, AO256: that
//! took one lock for every request on every worker and hashed the
//! destination, the title's memory, after every write): a lookup only tries
//! the index's lock (busy: a miss) and never reads the destination; a miss
//! decodes as before; a result to keep is copied into a bounded queue (full:
//! dropped) for one thread below normal priority that writes it.
//!
//! **Kept**: `data.bin` is written round, from the start again once the next
//! result would pass the cap; what that overwrites is let go first.
//! `index.bin` is saved every 30 s (written aside, then renamed over), its
//! checksum and every entry's bounds checked on start; a result's own hash
//! is checked on every hit, so a torn or overwritten one is a miss.
//! No writing while the cache's drive has under 20 GB free (the page file's
//! room).
//!
//! Line every 5 s while on (`dilih_hle::modules::dstorage::disk`): hits and
//! their MB, misses, MB written, the decoding ms the hits saved (as it took
//! when they were kept), the lookups' 99th percentile, drops.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::cpu;
use super::stages::{self, S};

/// Raise when inflating or BCPack unpacking changes what it writes: results
/// kept under the old number are then never found.
const VERSION: u64 = 1;
/// No writing below this much free room on the cache's drive.
const MIN_FREE: u64 = 20 << 30;
/// The queue to the writing thread: at most this many results and bytes.
const QUEUE_ITEMS: usize = 64;
const QUEUE_BYTES: usize = 64 << 20;
const LINE_EVERY: Duration = Duration::from_secs(5);
const SAVE_EVERY: Duration = Duration::from_secs(30);

fn gb() -> u64 {
    static GB: OnceLock<u64> = OnceLock::new();
    *GB.get_or_init(|| {
        std::env::var("DILIH_DSTORAGE_DISK_CACHE_GB")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    })
}

pub(super) fn on() -> bool {
    gb() > 0
}

fn first16(hash: &blake3::Hash) -> [u8; 16] {
    let mut out = [0; 16];
    out.copy_from_slice(&hash.as_bytes()[..16]);
    out
}

fn le<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&b[at..at + N]);
    out
}

/// A file's identity across runs (0: none, or the cache off): its path,
/// size and time written, from the handle's metadata (nothing is read).
pub(super) fn ident(path: &str, file: &std::fs::File) -> u64 {
    if !on() {
        return 0;
    }
    let Ok(meta) = file.metadata() else {
        return 0;
    };
    let written = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let mut h = blake3::Hasher::new();
    h.update(path.to_lowercase().as_bytes());
    h.update(&meta.len().to_le_bytes());
    h.update(&written.map_or(0, |d| d.as_nanos() as u64).to_le_bytes());
    u64::from_le_bytes(le(h.finalize().as_bytes(), 0)) | 1
}

/// The key a request's result is kept under, if the cache is on and its
/// file has an identity.
pub(super) fn key(ident: u64, k: &cpu::Key) -> Option<u128> {
    if ident == 0 || !on() {
        return None;
    }
    let mut h = blake3::Hasher::new();
    for v in [
        VERSION,
        ident,
        k.offset,
        u64::from(k.source),
        k.options,
        u64::from(k.destination),
        u64::from(k.intermediate),
    ] {
        h.update(&v.to_le_bytes());
    }
    Some(u128::from_le_bytes(first16(&h.finalize())))
}

// Index.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    off: u64,
    len: u32,
    /// What decoding it took when it was kept.
    decode_us: u32,
    /// Its bytes' hash (BLAKE3's first 16 bytes).
    hash: [u8; 16],
}

#[derive(Default)]
struct Index {
    map: HashMap<u128, Entry>,
    by_off: BTreeMap<u64, u128>,
    /// Where the next result goes.
    head: u64,
    bytes: u64,
    dirty: bool,
}

const MAGIC: &[u8; 8] = b"DLDCIDX1";
const HEADER: usize = 24;
const ENTRY_BYTES: usize = 48;

impl Index {
    /// Where `len` bytes go: at the head, or at the start once they would
    /// pass `cap`; the entries they overwrite are let go.
    fn place(&mut self, len: u64, cap: u64) -> Option<u64> {
        if len == 0 || len > cap {
            return None;
        }
        let off = if self.head + len > cap { 0 } else { self.head };
        let end = off + len;
        // The one starting before `off` may reach into it; then those inside.
        let before = self.by_off.range(..off).next_back().map(|(_, k)| *k);
        let inside: Vec<u128> = self.by_off.range(off..end).map(|(_, k)| *k).collect();
        for key in before.into_iter().chain(inside) {
            if self
                .map
                .get(&key)
                .is_some_and(|e| e.off + u64::from(e.len) > off && e.off < end)
            {
                self.remove(key);
            }
        }
        self.head = end;
        self.dirty = true;
        Some(off)
    }

    fn insert(&mut self, key: u128, e: Entry) {
        self.remove(key);
        self.map.insert(key, e);
        self.by_off.insert(e.off, key);
        self.bytes += u64::from(e.len);
        self.dirty = true;
    }

    fn remove(&mut self, key: u128) {
        if let Some(e) = self.map.remove(&key) {
            self.by_off.remove(&e.off);
            self.bytes -= u64::from(e.len);
            self.dirty = true;
        }
    }

    /// `MAGIC`, head, count, the entries, then the first 16 bytes of
    /// BLAKE3 of all that.
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER + self.map.len() * ENTRY_BYTES + 16);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.head.to_le_bytes());
        out.extend_from_slice(&(self.map.len() as u64).to_le_bytes());
        for (key, e) in &self.map {
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&e.off.to_le_bytes());
            out.extend_from_slice(&e.len.to_le_bytes());
            out.extend_from_slice(&e.decode_us.to_le_bytes());
            out.extend_from_slice(&e.hash);
        }
        let sum = first16(&blake3::hash(&out));
        out.extend_from_slice(&sum);
        out
    }

    /// A saved index, if whole; entries past `data_len` or `cap` left out.
    fn decode(bytes: &[u8], data_len: u64, cap: u64) -> Option<Index> {
        let (body, sum) = bytes.split_at(bytes.len().checked_sub(16)?);
        if body.len() < HEADER || &body[..8] != MAGIC || first16(&blake3::hash(body)) != sum {
            return None;
        }
        let head = u64::from_le_bytes(le(body, 8));
        let count = u64::from_le_bytes(le(body, 16));
        let entries = body.len() - HEADER;
        if !entries.is_multiple_of(ENTRY_BYTES) || (entries / ENTRY_BYTES) as u64 != count {
            return None;
        }
        let mut index = Index {
            head: if head <= cap { head } else { 0 },
            ..Index::default()
        };
        for at in (HEADER..body.len()).step_by(ENTRY_BYTES) {
            let e = Entry {
                off: u64::from_le_bytes(le(body, at + 16)),
                len: u32::from_le_bytes(le(body, at + 24)),
                decode_us: u32::from_le_bytes(le(body, at + 28)),
                hash: le(body, at + 32),
            };
            let fits = e
                .off
                .checked_add(u64::from(e.len))
                .is_some_and(|end| end <= data_len.min(cap));
            if e.len > 0 && fits && !index.by_off.contains_key(&e.off) {
                index.insert(u128::from_le_bytes(le(body, at)), e);
            }
        }
        index.dirty = false;
        Some(index)
    }
}

// Store.

struct Store {
    dir: PathBuf,
    cap: u64,
    index: Mutex<Index>,
    /// `data.bin` for overlapped reads: the workers read it side by side.
    reader: std::fs::File,
    /// `data.bin` for the writing thread.
    data: std::fs::File,
}

impl Store {
    fn open(dir: &Path, cap: u64) -> io::Result<Store> {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        std::fs::create_dir_all(dir)?;
        let path = dir.join("data.bin");
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let data = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(share)
            .open(&path)?;
        if data.metadata()?.len() > cap {
            data.set_len(cap)?;
        }
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(&path)?;
        let data_len = data.metadata()?.len();
        let index = std::fs::read(dir.join("index.bin"))
            .ok()
            .and_then(|b| Index::decode(&b, data_len, cap))
            .unwrap_or_default();
        Ok(Store {
            dir: dir.to_path_buf(),
            cap,
            index: Mutex::new(index),
            reader,
            data,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `key`'s result into `out`: its length and decoding time, if kept
    /// whole and it fits. Never waits for the index's lock.
    #[cfg(test)]
    fn get(&self, key: u128, out: &mut [u8]) -> Option<(usize, u32)> {
        self.read(key, self.find(key)?, out)
    }

    /// `key`'s entry, if kept. Never waits for the index's lock.
    fn find(&self, key: u128) -> Option<Entry> {
        self.index.try_lock().ok()?.map.get(&key).copied()
    }

    /// `e`, `key`'s entry, read into `out` and checked against its hash.
    fn read(&self, key: u128, e: Entry, out: &mut [u8]) -> Option<(usize, u32)> {
        let n = e.len as usize;
        let out = out.get_mut(..n)?;
        let t = stages::start();
        let read = super::read_overlapped(&self.reader, out, e.off).ok();
        let h = stages::start();
        let good = read == Some(n) && first16(&blake3::hash(out)) == e.hash;
        if good {
            if let (Some(t), Some(h)) = (t, h) {
                stages::add(S::HitRead, (h - t).as_nanos() as u64);
                stages::end(S::HitHash, Some(h));
            }
            return Some((n, e.decode_us));
        }
        // Torn (a crash) or overwritten since the index was saved.
        COUNTS[BAD].fetch_add(1, Relaxed);
        if let Ok(mut index) = self.index.try_lock()
            && index.map.get(&key) == Some(&e)
        {
            index.remove(key);
        }
        None
    }

    /// Keeps `bytes` as `key`'s result (the writing thread only); whether
    /// they were written.
    fn write(&self, key: u128, bytes: &[u8], decode_us: u32) -> io::Result<bool> {
        let len =
            u32::try_from(bytes.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let off = {
            let mut index = self.lock();
            if index.map.contains_key(&key) {
                return Ok(false);
            }
            let Some(off) = index.place(u64::from(len), self.cap) else {
                return Ok(false);
            };
            off
        };
        write_all_at(&self.data, bytes, off)?;
        let hash = first16(&blake3::hash(bytes));
        self.lock().insert(
            key,
            Entry {
                off,
                len,
                decode_us,
                hash,
            },
        );
        Ok(true)
    }

    /// Saves the index if it changed: written aside, then renamed over.
    fn save(&self) -> io::Result<()> {
        let bytes = {
            let mut index = self.lock();
            if !index.dirty {
                return Ok(());
            }
            index.dirty = false;
            index.encode()
        };
        let tmp = self.dir.join("index.tmp");
        let saved = std::fs::write(&tmp, &bytes)
            .and_then(|()| std::fs::rename(&tmp, self.dir.join("index.bin")));
        if saved.is_err() {
            self.lock().dirty = true;
        }
        saved
    }
}

fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut off: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let n = file.seek_write(bytes, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
        off += n as u64;
    }
    Ok(())
}

// The one cache.

const HITS: usize = 0;
const MISSES: usize = 1;
const HIT_BYTES: usize = 2;
const SAVED_US: usize = 3;
const WRITTEN: usize = 4;
const DROPS: usize = 5;
const NO_ROOM: usize = 6;
const BAD: usize = 7;
const ERRORS: usize = 8;
static COUNTS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
/// Lookups by their microseconds' bit length (bucket i: under 2^i us).
static LOOKUP: [AtomicU64; 24] = [const { AtomicU64::new(0) }; 24];

struct Item {
    key: u128,
    bytes: Vec<u8>,
    decode_us: u32,
}

struct Global {
    /// Set once the writing thread has opened the store.
    store: OnceLock<Store>,
    tx: SyncSender<Item>,
    queued: AtomicUsize,
    /// The drive has room (`MIN_FREE`).
    room: AtomicBool,
}

fn global() -> Option<&'static Global> {
    static GLOBAL: OnceLock<Option<Global>> = OnceLock::new();
    GLOBAL
        .get_or_init(|| {
            if !on() {
                return None;
            }
            let (tx, rx) = sync_channel(QUEUE_ITEMS);
            if let Err(error) = std::thread::Builder::new()
                .name("dilih-dstorage-disk".into())
                .spawn(move || writer(rx))
            {
                tracing::warn!(%error, "dstorage: the disk cache's thread did not start");
                return None;
            }
            Some(Global {
                store: OnceLock::new(),
                tx,
                queued: AtomicUsize::new(0),
                room: AtomicBool::new(true),
            })
        })
        .as_ref()
}

fn dir() -> PathBuf {
    std::env::var_os("DILIH_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || {
                std::env::var_os("LOCALAPPDATA")
                    .map_or_else(std::env::temp_dir, PathBuf::from)
                    .join("dilih")
                    .join("cache")
            },
            PathBuf::from,
        )
        .join("dstorage")
}

/// `key`'s kept result into `out`: its length. A miss (not kept, the store
/// not open yet, the index busy, a bad entry) costs no wait.
pub(super) fn get(key: u128, out: &mut [u8]) -> Option<usize> {
    read(find(key)?, out)
}

/// A lookup that found its entry, for [`read`].
pub(super) struct Found {
    key: u128,
    entry: Entry,
    store: &'static Store,
    started: Instant,
}

/// `key`'s entry, if kept (a miss is counted here).
pub(super) fn find(key: u128) -> Option<Found> {
    let g = global()?;
    let started = Instant::now();
    let found = g.store.get().and_then(|store| {
        Some(Found {
            key,
            entry: store.find(key)?,
            store,
            started,
        })
    });
    if found.is_none() {
        looked(started, None);
    }
    found
}

/// A found entry's result into `out`: its length (`None`: a miss, a bad entry or too long).
pub(super) fn read(f: Found, out: &mut [u8]) -> Option<usize> {
    let found = f.store.read(f.key, f.entry, out);
    looked(f.started, found)
}

/// Counts a lookup that began at `started`.
fn looked(started: Instant, found: Option<(usize, u32)>) -> Option<usize> {
    let us = started.elapsed().as_micros() as u64;
    LOOKUP[(64 - us.leading_zeros() as usize).min(LOOKUP.len() - 1)].fetch_add(1, Relaxed);
    let Some((n, decode_us)) = found else {
        COUNTS[MISSES].fetch_add(1, Relaxed);
        stages::end(S::Miss, stages::on().then_some(started));
        return None;
    };
    COUNTS[HITS].fetch_add(1, Relaxed);
    COUNTS[HIT_BYTES].fetch_add(n as u64, Relaxed);
    COUNTS[SAVED_US].fetch_add(u64::from(decode_us), Relaxed);
    Some(n)
}

/// Hands `bytes`, `key`'s decoded result, to the writing thread; dropped if
/// its queue is full or the drive short of room.
pub(super) fn put(key: u128, bytes: &[u8], decode_ns: u64) {
    let Some(g) = global() else {
        return;
    };
    let Some(store) = g.store.get() else {
        return;
    };
    if bytes.is_empty()
        || bytes.len() as u64 > store.cap / 16
        || store
            .index
            .try_lock()
            .is_ok_and(|i| i.map.contains_key(&key))
    {
        return;
    }
    if !g.room.load(Relaxed) {
        COUNTS[NO_ROOM].fetch_add(1, Relaxed);
        return;
    }
    if g.queued.fetch_add(bytes.len(), Relaxed) + bytes.len() > QUEUE_BYTES {
        g.queued.fetch_sub(bytes.len(), Relaxed);
        COUNTS[DROPS].fetch_add(1, Relaxed);
        return;
    }
    let item = Item {
        key,
        bytes: bytes.to_vec(),
        decode_us: (decode_ns / 1000).min(u64::from(u32::MAX)) as u32,
    };
    if g.tx.try_send(item).is_err() {
        g.queued.fetch_sub(bytes.len(), Relaxed);
        COUNTS[DROPS].fetch_add(1, Relaxed);
    }
}

fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: a NUL-terminated path and our own out value.
    (unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } != 0)
        .then_some(free)
}

/// The writing thread: opens the store, then writes what comes, checks the
/// drive's room, says the line and saves the index.
fn writer(rx: Receiver<Item>) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: this thread's own priority. It never holds a lock the workers wait for (they only try it).
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    let Some(g) = global() else {
        return;
    };
    let (dir, cap) = (dir(), gb().saturating_mul(1 << 30));
    let store = match Store::open(&dir, cap) {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "dstorage: the disk cache could not be opened; off");
            return;
        }
    };
    tracing::info!(
        dir = %dir.display(),
        gb = gb(),
        kept = store.lock().map.len(),
        "dstorage: decoded results kept on disk across runs (DILIH_DSTORAGE_DISK_CACHE_GB)"
    );
    let store = g.store.get_or_init(|| store);
    let check_room = || {
        g.room.store(
            free_bytes(&dir).is_none_or(|free| free >= MIN_FREE),
            Relaxed,
        )
    };
    check_room();
    let (mut line_at, mut saved_at) = (Instant::now(), Instant::now());
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(item) => {
                g.queued.fetch_sub(item.bytes.len(), Relaxed);
                match store.write(item.key, &item.bytes, item.decode_us) {
                    Ok(true) => {
                        COUNTS[WRITTEN].fetch_add(item.bytes.len() as u64, Relaxed);
                    }
                    Ok(false) => {}
                    Err(error) => {
                        if COUNTS[ERRORS].fetch_add(1, Relaxed) == 0 {
                            tracing::warn!(%error, "dstorage: writing to the disk cache failed");
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if line_at.elapsed() >= LINE_EVERY {
            line_at = Instant::now();
            check_room();
            line(store);
        }
        if saved_at.elapsed() >= SAVE_EVERY {
            saved_at = Instant::now();
            if let Err(error) = store.save() {
                tracing::warn!(%error, "dstorage: saving the disk cache's index failed");
            }
        }
    }
}

/// The lookups' 99th percentile: the bucket's bound, in microseconds.
fn p99_us(buckets: &[u64]) -> u64 {
    let total: u64 = buckets.iter().sum();
    let mut seen = 0;
    for (i, n) in buckets.iter().enumerate() {
        seen += n;
        if seen * 100 >= total * 99 {
            return 1 << i;
        }
    }
    0
}

fn line(store: &Store) {
    let [
        hits,
        misses,
        hit_bytes,
        saved_us,
        written,
        drops,
        no_room,
        bad,
        errors,
    ] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    let lookups: [u64; 24] = std::array::from_fn(|i| LOOKUP[i].swap(0, Relaxed));
    if hits + misses + written + drops + no_room + bad + errors == 0 {
        return;
    }
    let (kept, bytes) = {
        let index = store.lock();
        (index.map.len(), index.bytes)
    };
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    tracing::info!(
        "dstorage disk cache, last 5 s: {hits} hits ({:.1} MB), {misses} misses, {:.1} MB written, \
         decoding saved {:.1} ms, lookup p99 under {} us, dropped {drops} (queue full) {no_room} (under 20 GB free), \
         {bad} bad, {errors} write errors; {kept} kept, {:.2} GB",
        mb(hit_bytes),
        mb(written),
        saved_us as f64 / 1000.0,
        p99_us(&lookups),
        bytes as f64 / (1 << 30) as f64,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(off: u64, len: u32) -> Entry {
        Entry {
            off,
            len,
            decode_us: 7,
            hash: [off as u8; 16],
        }
    }

    #[test]
    fn writing_round_lets_what_it_overwrites_go() {
        let mut index = Index::default();
        for (key, len) in [(1, 40), (2, 40)] {
            let off = index.place(len, 100).unwrap();
            index.insert(key, entry(off, len as u32));
        }
        assert_eq!(
            (index.map[&1].off, index.map[&2].off, index.head),
            (0, 40, 80)
        );
        // 80 + 30 passes 100: from the start, over key 1 only.
        assert_eq!(index.place(30, 100), Some(0));
        assert!(!index.map.contains_key(&1) && index.map.contains_key(&2));
        index.insert(3, entry(0, 30));
        // 30..50 overlaps key 2 (40..80); key 3 (0..30) ends where it starts.
        assert_eq!(index.place(20, 100), Some(30));
        assert!(!index.map.contains_key(&2) && index.map.contains_key(&3));
        assert_eq!(index.bytes, 30);
        // One that starts before the head and reaches past it goes too.
        index.head = 10;
        assert_eq!(index.place(5, 100), Some(10));
        assert!(index.map.is_empty() && index.by_off.is_empty() && index.bytes == 0);
        assert_eq!(index.place(101, 100), None);
    }

    #[test]
    fn a_saved_index_is_taken_back_whole_or_not_at_all() {
        let mut index = Index::default();
        for key in 0..5u128 {
            let off = index.place(100, 1000).unwrap();
            index.insert(key, entry(off, 100));
        }
        let saved = index.encode();
        let back = Index::decode(&saved, 1000, 1000).unwrap();
        assert_eq!(back.map, index.map);
        assert_eq!((back.head, back.bytes, back.dirty), (500, 500, false));
        // Damaged, cut short, empty: none.
        let mut bad = saved.clone();
        bad[HEADER + 3] ^= 1;
        assert!(Index::decode(&bad, 1000, 1000).is_none());
        assert!(Index::decode(&saved[..saved.len() - 1], 1000, 1000).is_none());
        assert!(Index::decode(&[], 1000, 1000).is_none());
        // Data cut short (a crash), or a smaller cap: the entries past it go.
        assert_eq!(Index::decode(&saved, 250, 1000).unwrap().map.len(), 2);
        let smaller = Index::decode(&saved, 1000, 300).unwrap();
        assert_eq!((smaller.map.len(), smaller.head), (3, 0));
    }

    #[test]
    fn the_store_keeps_results_across_runs_and_misses_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let a: Vec<u8> = (0..3000).map(|i| (i * 7) as u8).collect();
        let b = vec![9u8; 2000];
        {
            let store = Store::open(dir.path(), 1 << 20).unwrap();
            assert!(store.write(1, &a, 500).unwrap());
            assert!(store.write(2, &b, 300).unwrap());
            assert!(!store.write(1, &a, 500).unwrap(), "kept already");
            let mut out = vec![0u8; 4096];
            assert_eq!(store.get(1, &mut out), Some((3000, 500)));
            assert_eq!(&out[..3000], &a[..]);
            assert_eq!(store.get(1, &mut [0u8; 100]), None, "does not fit");
            store.save().unwrap();
            // Written after the save: lost with the run, never wrong.
            assert!(store.write(3, &b, 1).unwrap());
        }
        let store = Store::open(dir.path(), 1 << 20).unwrap();
        let mut out = vec![0u8; 4096];
        assert_eq!(store.get(2, &mut out), Some((2000, 300)));
        assert_eq!(&out[..2000], &b[..]);
        assert_eq!(store.get(3, &mut out), None);
        // Result 1's bytes changed on disk: a miss, and let go.
        let data = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("data.bin"))
            .unwrap();
        write_all_at(&data, &[0xff], 10).unwrap();
        assert_eq!(store.get(1, &mut out), None);
        assert!(!store.lock().map.contains_key(&1));
        drop(store);
        // A damaged index: an empty cache that works.
        std::fs::write(dir.path().join("index.bin"), b"junk").unwrap();
        let store = Store::open(dir.path(), 1 << 20).unwrap();
        assert!(store.lock().map.is_empty());
        assert!(store.write(4, &a, 1).unwrap());
        assert_eq!(store.get(4, &mut out).map(|(n, _)| n), Some(3000));
    }

    /// (`DILIH_DSTORAGE_HIT_DIRECT`) A hit read straight into an address
    /// destination leaves the bytes the copy path leaves; a bad entry is a
    /// miss that wrote only within its length (decoding writes all of it).
    #[test]
    fn a_hit_read_into_the_destination_gives_the_copy_paths_bytes() {
        use super::super::{Request, ZLIB, hit_into, into_destination, stages};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), 1 << 20).unwrap();
        let a: Vec<u8> = (0..5000).map(|i| (i * 13 + i / 7) as u8).collect();
        assert!(store.write(1, &a, 9).unwrap());
        let request = |destination: &mut Vec<u8>| Request {
            options: ZLIB,
            destination: destination.as_mut_ptr().cast(),
            page_offset: 0,
            destination_size: destination.len() as u32,
            source: std::ptr::null(),
            offset: 0,
            source_size: 100,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let size = 6000;
        let mut copy = vec![0xee; size];
        let mut staged = vec![0; size];
        let n = store.get(1, &mut staged).unwrap().0;
        into_destination(&request(&mut copy), size, |out| {
            out[..n].copy_from_slice(&staged[..n]);
            Ok(n)
        })
        .unwrap();
        stages::TEST_ON.set(true);
        let mut direct = vec![0xee; size];
        assert!(hit_into(&request(&mut direct), size, None, |out| store
            .get(1, out)
            .map(|(n, _)| n)));
        let counted = stages::mine();
        stages::TEST_ON.set(false);
        assert_eq!(direct, copy);
        assert_eq!(
            (&direct[..5000], &direct[5000..]),
            (&a[..], &[0xee; 1000][..])
        );
        for s in [
            stages::S::HitRead,
            stages::S::HitHash,
            stages::S::Fill,
            stages::S::Open,
            stages::S::Noted,
        ] {
            assert!(counted[s as usize] > 0, "stage {}", s as usize);
        }
        let data = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("data.bin"))
            .unwrap();
        write_all_at(&data, &[0xff], 10).unwrap();
        let mut bad = vec![0xee; size];
        assert!(!hit_into(&request(&mut bad), size, None, |out| store
            .get(1, out)
            .map(|(n, _)| n)));
        assert!(bad[5000..].iter().all(|&b| b == 0xee));
        assert!(
            !hit_into(&request(&mut bad), size, None, |out| store
                .get(1, out)
                .map(|(n, _)| n)),
            "let go"
        );
    }

    #[test]
    fn p99_is_the_bound_of_the_bucket_that_reaches_it() {
        let mut b = [0u64; 24];
        b[3] = 98;
        b[10] = 2;
        assert_eq!(p99_us(&b), 1 << 10);
        b[3] = 990;
        assert_eq!(p99_us(&b), 1 << 3);
    }
}
