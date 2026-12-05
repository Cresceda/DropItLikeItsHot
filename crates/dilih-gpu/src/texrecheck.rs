//! `DILIH_TEX_RECHECK=1` (off by default): whole-content rechecks of textures picked by index
//! after their upload. Ported from OP-lite's `VICTORY_TEX_RECHECK` (`texrecheck.rs`, GPL-3.0).
//!
//! Such a texture is uploaded once and then looked at five times (`draw.rs` `RECHECK_FRAMES`,
//! 4..400 frames) by a 48 KiB sample (start, middle, end; whole only with `DILIH_RECHECK_ON` and
//! pages shown elsewhere, up to 8 MiB). The title writes its memory through other views of its
//! pages, which no guard or write-watch reports; a level streamed in after the five looks, or
//! written between the three sample windows, kept the bytes of the first upload (black, or the
//! far level) for the rest of the run.
//!
//! Here every texture uploaded whole is kept in a list, and a worker thread hashes ALL of its
//! bytes (read through the kernel: pages not there read as zeros) 4, 12, 40, 120 and 400 frames
//! after its upload or its last change, then every `DILIH_TEX_RECHECK_TAIL` frames (400 unless
//! set) for as long as the slot shows it. A changed one is made due in the next texture pass,
//! whose own check (`texture::unchanged`) and byte budget then upload it. The worker hashes at
//! most `DILIH_TEX_RECHECK_MB` (64 unless set) MB per frame; what is due past that waits for the
//! next frame. A texture found changed at three looks in a row is backed off and not made due
//! (it changes all the time) until a look finds it as it was.
//!
//! Line every 5 s (`texture rechecks, last 5 s`), also with the switch off when the sampled
//! looks found untold changes.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};

const STEPS: [u64; 5] = [4, 12, 40, 120, 400];
/// Most textures kept at once.
const MOST: usize = 1 << 18;
const CHUNK: usize = 1 << 20;
/// Changed looks in a row after which a texture is one that changes at every look.
const NOISY: u8 = 3;

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_TEX_RECHECK").is_ok_and(|v| v.trim() == "1"))
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default).max(1)
}

fn budget() -> u64 {
    static MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MB.get_or_init(|| number("DILIH_TEX_RECHECK_MB", 64)) << 20
}

fn tail() -> u64 {
    static T: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *T.get_or_init(|| number("DILIH_TEX_RECHECK_TAIL", 400))
}

fn wait(step: u8) -> u64 {
    STEPS.get(usize::from(step)).copied().unwrap_or_else(tail)
}

/// (heap, slot)
type Key = (usize, u32);

#[derive(Default)]
struct Entry {
    at: u64,
    len: u64,
    /// Changed looks in a row.
    streak: u8,
    /// Made due by this recheck; its pass has not uploaded it yet.
    pending: bool,
    looks: u32,
    /// 0: not hashed yet (the next look takes it as the uploaded content).
    hash: u128,
    step: u8,
    due: u64,
    generation: u64,
}

impl Entry {
    /// A whole hash `print` of its memory: whether it is to be made due (changed, and not noisy).
    /// Counts what it found.
    fn look(&mut self, print: u128) -> bool {
        self.looks += 1;
        if self.hash == 0 {
            (self.hash, self.step) = (print, 0);
            return false;
        }
        if self.hash == print {
            self.streak = 0;
            self.step = (self.step + 1).min(STEPS.len() as u8);
            return false;
        }
        self.hash = print;
        self.streak = self.streak.saturating_add(1);
        COUNTS[1].fetch_add(1, Relaxed);
        if self.streak >= NOISY {
            COUNTS[13].fetch_add(1, Relaxed);
            self.step = (self.step + 1).min(STEPS.len() as u8);
            return false;
        }
        (self.step, self.pending) = (0, true);
        COUNTS[4].fetch_add(self.len, Relaxed);
        true
    }
}

#[derive(Default)]
struct State {
    entries: HashMap<Key, Entry>,
    order: BTreeSet<(u64, usize, u32)>,
    /// Slots found changed, for their heap's next pass.
    changed: Vec<Key>,
    frame: u64,
    ticks: u64,
    generation: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static TICK: Condvar = Condvar::new();

/// Since the last line: [0] looks (whole hashes), [1] found changed, [2] bytes hashed, [3] ns
/// hashing, [4] bytes made due, [5] frames whose budget ran out, [7] refused (list full), [8]
/// slots made due, [9] looks at memory not all mapped, [10] made due and found the same by the
/// pass (a false alarm), [11] made due and uploaded again, [12] their bytes, [13] changes not
/// made due (noisy), [14] all-zero looks at look 3 or later.
static COUNTS: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];
/// The sampled recheck's untold changes (`draw.rs` warning): all, by its looks 0..4, bytes.
static UNTOLD: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The sampled recheck (`draw.rs`) found a texture of `bytes` changed at its look `looks`.
pub(crate) fn untold(looks: u8, bytes: u64) {
    UNTOLD[0].fetch_add(1, Relaxed);
    UNTOLD[1 + usize::from(looks).min(4)].fetch_add(1, Relaxed);
    UNTOLD[6].fetch_add(bytes, Relaxed);
}

fn key(heap: &crate::descriptor::host::HostHeap, slot: u32) -> Key {
    (heap as *const _ as usize, slot)
}

/// Slot `slot` of `heap` was uploaded whole from title memory `[at, at + len)` in `frame`
/// (`same`: the pass found its host copy holding those bytes and uploaded nothing).
pub(crate) fn track(heap: &crate::descriptor::host::HostHeap, slot: u32, at: u64, len: u64, frame: u64, same: bool) {
    if !on() || len == 0 {
        return;
    }
    let k = key(heap, slot);
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(State::default);
    st.generation += 1;
    let generation = st.generation;
    if let Some(e) = st.entries.get_mut(&k) {
        st.order.remove(&(e.due, k.0, k.1));
        if std::mem::take(&mut e.pending) {
            if same {
                COUNTS[10].fetch_add(1, Relaxed);
            } else {
                COUNTS[11].fetch_add(1, Relaxed);
                COUNTS[12].fetch_add(len, Relaxed);
            }
        }
        if (e.at, e.len) != (at, len) {
            *e = Entry { at, len, ..Entry::default() };
        }
        // Same memory: the hash that made it due is about what went up.
        e.step = 0;
        e.due = if e.hash == 0 { frame } else { frame + STEPS[0] };
        e.generation = generation;
        st.order.insert((e.due, k.0, k.1));
    } else {
        if st.entries.len() >= MOST {
            COUNTS[7].fetch_add(1, Relaxed);
            return;
        }
        st.entries.insert(k, Entry { at, len, due: frame, generation, ..Entry::default() });
        st.order.insert((frame, k.0, k.1));
    }
}

/// Slot `slot`'s texture went (streamed out, or the slot shows another).
pub(crate) fn untrack(heap: &crate::descriptor::host::HostHeap, slot: u32) {
    if !on() {
        return;
    }
    let k = key(heap, slot);
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(st) = g.as_mut()
        && let Some(e) = st.entries.remove(&k)
    {
        st.order.remove(&(e.due, k.0, k.1));
    }
}

/// Once a texture pass: wakes the worker for `frame`, makes the slots of `heap` it found changed
/// due, and writes the line every 5 s.
pub(crate) fn tick(heap: &crate::descriptor::host::HostHeap, frame: u64) {
    line();
    if !on() {
        return;
    }
    static WORKER: std::sync::Once = std::sync::Once::new();
    WORKER.call_once(|| {
        let _ = std::thread::Builder::new().name("dilih-tex-recheck".into()).spawn(worker);
    });
    let me = heap as *const _ as usize;
    let mut slots = Vec::new();
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.get_or_insert_with(State::default);
        if st.frame != frame {
            st.frame = frame;
            st.ticks += 1;
            TICK.notify_one();
        }
        st.changed.retain(|&(h, slot)| {
            if h == me {
                slots.push(slot);
            }
            h != me
        });
    }
    if !slots.is_empty() {
        COUNTS[8].fetch_add(heap.texture_slots_rechecked(&mut slots, frame) as u64, Relaxed);
    }
}

/// A hash of all of `[at, at + len)`, read through the kernel, and whether it is all zeros.
fn hash(at: u64, len: u64, read: &mut Vec<u8>) -> (u128, bool) {
    read.resize(CHUNK, 0);
    let (mut print, mut zero, mut done) = (0u128, true, 0u64);
    while done < len {
        let n = (len - done).min(CHUNK as u64) as usize;
        read[..n].fill(0);
        crate::host::copy_mapped(read.as_mut_ptr(), (at + done) as *const u8, n, false);
        let (digest, any) = crate::texture::digest_and_any(&read[..n]);
        print = print.rotate_left(37) ^ digest.0;
        zero &= !any;
        done += n as u64;
    }
    // Never 0: that means "not hashed yet".
    (print | 1, zero)
}

fn worker() {
    let mut read = Vec::new();
    let mut seen = 0u64;
    loop {
        let frame = {
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let st = g.get_or_insert_with(State::default);
                if st.ticks != seen {
                    seen = st.ticks;
                    break st.frame;
                }
                g = TICK.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        };
        let budget = budget();
        let mut spent = 0u64;
        loop {
            let (k, at, len, generation) = {
                let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
                let st = g.get_or_insert_with(State::default);
                let Some(&(due, h, slot)) = st.order.first() else { break };
                if due > frame {
                    break;
                }
                if spent >= budget {
                    COUNTS[5].fetch_add(1, Relaxed);
                    break;
                }
                st.order.pop_first();
                let Some(e) = st.entries.get(&(h, slot)) else { continue };
                ((h, slot), e.at, e.len, e.generation)
            };
            // Not all there (streaming in, or out): hashed all the same, the missing pages as
            // zeros; a change makes it due, and the pass uploads what is there.
            if crate::texture::mapped_bytes(at as *const u8, len as usize) < len {
                COUNTS[9].fetch_add(1, Relaxed);
            }
            let began = std::time::Instant::now();
            spent += len;
            let (print, zero) = hash(at, len, &mut read);
            COUNTS[0].fetch_add(1, Relaxed);
            COUNTS[2].fetch_add(len, Relaxed);
            COUNTS[3].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let st = g.get_or_insert_with(State::default);
            // (Tracked again or let go while it was hashed: that answer is about other bytes.)
            if let Some(e) = st.entries.get_mut(&k)
                && e.generation == generation
            {
                if zero && e.looks >= 2 {
                    COUNTS[14].fetch_add(1, Relaxed);
                }
                let due = e.look(print);
                e.due = frame + wait(e.step);
                st.order.insert((e.due, k.0, k.1));
                if due {
                    st.changed.push(k);
                }
            }
        }
    }
}

/// The "texture rechecks" line, every 5 s: while the switch is on, or when the sampled recheck
/// found untold changes.
fn line() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if now.saturating_sub(last) < 5000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let u: [u64; 7] = std::array::from_fn(|i| UNTOLD[i].swap(0, Relaxed));
    if !on() && u[0] == 0 {
        return;
    }
    let c: [u64; 15] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    let (tracked, noisy) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0), |st| {
        (st.entries.len(), st.entries.values().filter(|e| e.streak >= NOISY).count())
    });
    tracing::info!(
        "texture rechecks, last 5 s: untold changes found by the sampled recheck {} ({} MB; at its looks 0-4: {:?}); \
         DILIH_TEX_RECHECK{}: {} textures tracked, {} hashed whole ({} MB, {:.1} ms), {} found changed ({} MB made due), \
         {} slots made due: {} uploaded again ({} MB), {} false alarms (host copy held the bytes); {} changes not made due \
         (noisy; {} such textures now); {} looks at memory not all mapped; {} all-zero later looks; {} frames out of the \
         {} MB/frame budget; {} refused (list full)",
        u[0],
        u[6] >> 20,
        &u[1..6],
        if on() { "=1" } else { " off" },
        tracked,
        c[0],
        c[2] >> 20,
        c[3] as f64 / 1e6,
        c[1],
        c[4] >> 20,
        c[8],
        c[11],
        c[12] >> 20,
        c[10],
        c[13],
        noisy,
        c[9],
        c[14],
        c[5],
        budget() >> 20,
        c[7],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_make_due_only_real_changes_and_back_off_noisy_ones() {
        let mut e = Entry { len: 100, ..Entry::default() };
        // The first look takes the content as uploaded.
        assert!(!e.look(5));
        assert_eq!(e.step, 0);
        // Same: waits longer next time.
        assert!(!e.look(5));
        assert_eq!(e.step, 1);
        // Changed: made due, back to the shortest wait.
        assert!(e.look(7));
        assert!(e.pending);
        assert_eq!(e.step, 0);
        // Changes at every look: the third in a row is not made due.
        assert!(e.look(9));
        assert!(!e.look(11));
        assert_eq!(e.streak, NOISY);
        // Found as it was: the streak ends.
        assert!(!e.look(11));
        assert_eq!(e.streak, 0);
        assert!(e.look(13));
    }

    #[test]
    fn steps_then_tail() {
        assert_eq!(wait(0), 4);
        assert_eq!(wait(4), 400);
        assert_eq!(wait(5), tail());
    }

    #[test]
    fn whole_hash_sees_a_change_anywhere() {
        let mut bytes = vec![0u8; 3 * CHUNK + 123];
        let mut read = Vec::new();
        let at = bytes.as_ptr() as u64;
        let len = bytes.len() as u64;
        let (zero_print, zero) = hash(at, len, &mut read);
        assert!(zero);
        assert_ne!(zero_print, 0);
        // A byte between where a sampled look would read.
        bytes[CHUNK + CHUNK / 2] = 1;
        let (print, zero) = hash(bytes.as_ptr() as u64, len, &mut read);
        assert!(!zero);
        assert_ne!(print, zero_print);
        assert_eq!(hash(bytes.as_ptr() as u64, len, &mut read).0, print);
    }
}
