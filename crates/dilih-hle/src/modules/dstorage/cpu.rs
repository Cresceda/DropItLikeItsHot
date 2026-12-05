//! What storage requests cost the processor, and the switches that keep it
//! off the frame's cores (run AO97, panning: 3,450 requests a second,
//! 110 MB read and 233 MB written; 63 ms of processor time a frame on the
//! 16 workers, most of it BCPack unpacking and zlib inflating, while the
//! frame waited for our submitting thread).
//!
//! All off unless set:
//! - `DILIH_DSTORAGE_PRIORITY=below` (or `lowest`): a worker inflates and
//!   unpacks below normal priority, so the title's threads, ours that
//!   translate lists and the submitting thread (above normal) go first.
//!   Only the arithmetic runs lowered, into a buffer of the worker's own:
//!   reads, page writes and the scheduler's lock stay at normal priority
//!   (a lowered thread that holds a lock others wait for holds them all up).
//!   (Tidewalk runs its whole workers at -1 by default; see CREDITS.md.)
//! - `DILIH_DSTORAGE_LATE_DECODERS=N`: while the title's frame has run past
//!   `DILIH_DSTORAGE_LATE_MS` (34 unless set), at most N requests inflate or
//!   unpack at once; the others wait, each at most
//!   `DILIH_DSTORAGE_LATE_HOLD_MS` (50 unless set), then go on anyway. All
//!   three live.
//! - `DILIH_DSTORAGE_CACHE_MB=N`: the last N MB of decompressed results
//!   are kept by file, offset and sizes; a request for the same source is
//!   copied from there, neither read nor decompressed again.
//!
//! Any of them makes a request decompress into the worker's own buffer and
//! copy that into its destination (one copy more, under a tenth of the
//! decompression's time); with none set, it decompresses straight into the
//! destination, as before. On a bad stream the staged way leaves the
//! destination unwritten, where the direct way left what it had written.
//!
//! On the streaming line (`dilih_gpu::streamlog`) every second: the
//! requests' mean and longest time from the title's submit to done, to a
//! worker's start, the time held back for late frames, the time inflating
//! and unpacking, and the requests whose source was decompressed in the last
//! 30 to 60 s already (the count says whether the cache can save anything).

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hash};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok())
}

/// `DILIH_DSTORAGE_PRIORITY`: the priority a worker decompresses at; `None`
/// (unset, `normal`, anything else) leaves it as it is.
///
/// Live (`dilih_gpu::live`): a request reads it as its decompressing begins
/// ([`lowered`]) and gives its thread back normal priority by what it set, so
/// a change between the two is no harm; a request staged or not by
/// [`staged`] decompresses whole either way.
fn priority() -> Option<i32> {
    static PRIORITY: dilih_gpu::live::Switch =
        dilih_gpu::live::Switch::new("DILIH_DSTORAGE_PRIORITY", |v| match v.map(str::trim) {
            Some("below" | "-1") => 1,
            Some("lowest" | "-2") => 2,
            _ => 0,
        });
    static TOLD: OnceLock<()> = OnceLock::new();
    let p = match PRIORITY.get() {
        1 => -1,
        2 => -2,
        _ => return None,
    };
    TOLD.get_or_init(|| {
        tracing::info!(priority = p, "dstorage: workers inflate and unpack below normal priority (DILIH_DSTORAGE_PRIORITY)");
    });
    Some(p)
}

/// `DILIH_DSTORAGE_LATE_DECODERS` and its times.
struct Late {
    decoders: usize,
    late_ms: u64,
    hold: Duration,
}

/// Live (`dilih_gpu::live`), the number of decoders and both times (the
/// times live since the camera-turn work: the usual frame with DLSS Quality
/// and ray reconstruction is 35-46 ms, past the 34 ms the limit was made
/// for): a request reads them once, as it asks for its place ([`permit`]),
/// and gives its place back by what it took, so the count of those
/// decompressing stays right across a change; at worst a request waits by
/// the old numbers.
fn late() -> Option<Late> {
    static DECODERS: dilih_gpu::live::Switch =
        dilih_gpu::live::Switch::new("DILIH_DSTORAGE_LATE_DECODERS", dilih_gpu::live::number);
    static LATE_MS: dilih_gpu::live::Switch =
        dilih_gpu::live::Switch::new("DILIH_DSTORAGE_LATE_MS", |v| v.and_then(|v| v.trim().parse().ok()).unwrap_or(34));
    static HOLD_MS: dilih_gpu::live::Switch =
        dilih_gpu::live::Switch::new("DILIH_DSTORAGE_LATE_HOLD_MS", |v| v.and_then(|v| v.trim().parse().ok()).unwrap_or(50));
    static TOLD: OnceLock<()> = OnceLock::new();
    let decoders = DECODERS.get() as usize;
    if decoders == 0 {
        return None;
    }
    let (late_ms, hold_ms) = (LATE_MS.get(), HOLD_MS.get());
    TOLD.get_or_init(|| {
        tracing::info!(
            decoders,
            late_ms,
            hold_ms,
            "dstorage: while a frame runs late, few requests decompress at once (DILIH_DSTORAGE_LATE_DECODERS)"
        );
    });
    Some(Late { decoders, late_ms, hold: Duration::from_millis(hold_ms) })
}

/// `DILIH_DSTORAGE_CACHE_MB` in bytes; 0: no cache.
fn cache_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let mb = number("DILIH_DSTORAGE_CACHE_MB").unwrap_or(0).min(4096) as usize;
        if mb > 0 {
            tracing::info!(mb, "dstorage: decompressed results kept for requests of the same source (DILIH_DSTORAGE_CACHE_MB)");
        }
        mb << 20
    })
}

/// Whether a request decompresses into the worker's own buffer first (any
/// switch above on, or `DILIH_DSTORAGE_DISK_CACHE_GB`).
pub(super) fn staged() -> bool {
    #[cfg(test)]
    if TEST_STAGED.get().is_some() {
        return true;
    }
    priority().is_some() || late().is_some() || cache_limit() > 0 || super::disk::on()
}

#[cfg(test)]
thread_local! {
    /// Tests: this thread's requests staged, with a cache of this many bytes.
    pub(super) static TEST_STAGED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Tests that use the one cache take turns.
#[cfg(test)]
pub(super) static CACHE_TESTS: Mutex<()> = Mutex::new(());

/// The cache's limit for the calling thread's requests.
fn limit() -> usize {
    #[cfg(test)]
    if let Some(bytes) = TEST_STAGED.get() {
        return bytes;
    }
    cache_limit()
}

/// Decompressing work in progress (late frames' limit), and its signal.
static DECODING: Mutex<usize> = Mutex::new(0);
static FREED: Condvar = Condvar::new();

/// A place among the requests that decompress at once ([`permit`]).
pub(super) struct Permit(bool);

impl Drop for Permit {
    fn drop(&mut self) {
        if self.0 {
            *DECODING.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
            FREED.notify_one();
        }
    }
}

/// Waits, while the title's frame runs late, until fewer than
/// `DILIH_DSTORAGE_LATE_DECODERS` requests decompress (at most the hold
/// time); returns the place and the microseconds waited.
pub(super) fn permit() -> (Permit, u64) {
    let Some(late) = late() else {
        return (Permit(false), 0);
    };
    let started = Instant::now();
    let mut decoding = DECODING.lock().unwrap_or_else(|e| e.into_inner());
    while *decoding >= late.decoders && dilih_gpu::frame::ms_into_frame() >= late.late_ms {
        let left = late.hold.saturating_sub(started.elapsed());
        if left.is_zero() {
            break;
        }
        decoding = FREED
            .wait_timeout(decoding, left.min(Duration::from_millis(2)))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    *decoding += 1;
    (Permit(true), started.elapsed().as_micros() as u64)
}

/// The calling thread below normal priority until dropped
/// (`DILIH_DSTORAGE_PRIORITY`).
pub(super) struct Lowered(bool);

pub(super) fn lowered() -> Lowered {
    #[cfg(windows)]
    if let Some(p) = priority() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        // SAFETY: the calling thread's own priority.
        return Lowered(unsafe { SetThreadPriority(GetCurrentThread(), p) } != 0);
    }
    Lowered(false)
}

impl Drop for Lowered {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.0 {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_NORMAL};
            // SAFETY: as above.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
        }
    }
}

/// What decides a compressed request's result: its file (by the file
/// object's own number, never reused), where and how much it reads, how it
/// is compressed, and the sizes it decompresses to.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct Key {
    pub file: u64,
    pub offset: u64,
    pub source: u32,
    pub options: u64,
    pub destination: u32,
    pub intermediate: u32,
}

/// Sources decompressed lately, by their keys' hashes: this stretch's and
/// the last one's (30 s each).
struct Seen {
    now: HashSet<u64>,
    before: HashSet<u64>,
    since: Instant,
}

const SEEN_STRETCH: Duration = Duration::from_secs(30);

fn hash(key: &Key) -> u64 {
    static STATE: OnceLock<std::collections::hash_map::RandomState> = OnceLock::new();
    STATE.get_or_init(Default::default).hash_one(key)
}

/// Notes a decompressed source; whether it was decompressed in the last 30
/// to 60 s already.
pub(super) fn seen_again(key: &Key) -> bool {
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let h = hash(key);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(|| Seen { now: HashSet::new(), before: HashSet::new(), since: Instant::now() });
    if seen.since.elapsed() >= SEEN_STRETCH {
        seen.before = std::mem::take(&mut seen.now);
        seen.since = Instant::now();
    }
    let again = seen.before.contains(&h);
    !seen.now.insert(h) || again
}

/// Decompressed results, oldest first out.
struct Cache {
    map: HashMap<Key, Arc<[u8]>>,
    order: VecDeque<Key>,
    bytes: usize,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// The result kept for `key`, if the cache is on and holds it.
pub(super) fn cached(key: &Key) -> Option<Arc<[u8]>> {
    if limit() == 0 {
        return None;
    }
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.map.get(key).cloned()
}

/// Keeps `bytes` as `key`'s result, letting the oldest go past the limit.
pub(super) fn keep(key: Key, bytes: &[u8]) {
    keep_within(key, bytes, limit());
}

fn keep_within(key: Key, bytes: &[u8], limit: usize) {
    if limit == 0 || bytes.len() > limit / 4 {
        return;
    }
    let kept: Arc<[u8]> = Arc::from(bytes);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(|| Cache { map: HashMap::new(), order: VecDeque::new(), bytes: 0 });
    if let Some(old) = cache.map.insert(key, kept) {
        cache.bytes -= old.len();
    } else {
        cache.order.push_back(key);
    }
    cache.bytes += bytes.len();
    while cache.bytes > limit {
        let Some(oldest) = cache.order.pop_front() else {
            break;
        };
        if let Some(gone) = cache.map.remove(&oldest) {
            cache.bytes -= gone.len();
        }
    }
}

/// A worker's buffers, kept from request to request (each up to
/// [`KEEP`]): the source read from a file, the zlib-inflated BCPack stream,
/// BCPack's lane records, and the staged result.
#[derive(Default)]
pub(super) struct Scratch {
    pub source: Vec<u8>,
    pub packed: Vec<u8>,
    pub records: Vec<u8>,
    pub out: Vec<u8>,
}

/// The most a buffer keeps between requests (a request's mean is about
/// 32 KB read, 70 KB written).
const KEEP: usize = 1 << 20;

thread_local! {
    static SCRATCH: std::cell::Cell<Scratch> = std::cell::Cell::new(Scratch::default());
}

impl Scratch {
    /// The calling thread's buffers (empty ones if they are out already).
    pub(super) fn take() -> Scratch {
        SCRATCH.take()
    }

    /// Hands the buffers back, letting go of any grown past [`KEEP`].
    pub(super) fn give_back(mut self) {
        for v in [&mut self.source, &mut self.packed, &mut self.records, &mut self.out] {
            if v.capacity() > KEEP {
                *v = Vec::new();
            }
        }
        SCRATCH.set(self);
    }
}

/// `v`'s first `n` bytes, grown with zeros if it is shorter (bytes past
/// what a fill writes keep what they held: only the written part is read).
pub(super) fn first(v: &mut Vec<u8>, n: usize) -> &mut [u8] {
    if v.len() < n {
        v.resize(n, 0);
    }
    &mut v[..n]
}

/// What the last request on this thread cost ([`super::execute`]), for the
/// streaming line.
#[derive(Clone, Copy, Default)]
pub(super) struct Costs {
    pub held_us: u64,
    pub decode_ns: u64,
    pub repeat: bool,
    pub cached: bool,
}

thread_local! {
    pub(super) static COSTS: std::cell::Cell<Costs> = const { std::cell::Cell::new(Costs { held_us: 0, decode_ns: 0, repeat: false, cached: false }) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(offset: u64) -> Key {
        Key { file: 1, offset, source: 10, options: 1, destination: 20, intermediate: 0 }
    }

    #[test]
    fn the_cache_lets_the_oldest_go() {
        let _turn = CACHE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let limit = 64;
        for k in 0..6u64 {
            keep_within(key(1000 + k), &[k as u8; 16], limit);
        }
        let cache = CACHE.lock().unwrap();
        let cache = cache.as_ref().unwrap();
        assert!(cache.bytes <= limit);
        assert!(!cache.map.contains_key(&key(1000)) && !cache.map.contains_key(&key(1001)));
        assert_eq!(&*cache.map[&key(1005)], &[5u8; 16]);
        assert_eq!(cache.order.len(), cache.map.len());
    }

    #[test]
    fn a_source_is_seen_again_by_its_whole_key() {
        let a = Key { file: 7, offset: 4096, source: 100, options: 3, destination: 200, intermediate: 150 };
        assert!(!seen_again(&a));
        assert!(seen_again(&a));
        assert!(!seen_again(&Key { file: 8, ..a }));
        assert!(!seen_again(&Key { offset: 8192, ..a }));
        assert!(!seen_again(&Key { destination: 201, ..a }));
    }

    #[test]
    fn scratch_buffers_are_kept_up_to_a_limit() {
        let mut s = Scratch::take();
        first(&mut s.source, 1000).fill(7);
        first(&mut s.out, KEEP + 1).fill(1);
        s.give_back();
        let s = Scratch::take();
        assert_eq!(&s.source[..1000], &[7; 1000][..]);
        assert_eq!(s.out.capacity(), 0);
        s.give_back();
    }
}
