//! (`DILIH_TITLE_WAITS`, on unless `0`) What the title's threads wait for,
//! thread by thread, beside the processor time they work (`crate::threadcpu`,
//! which gives the line "title threads" every 5 s from these counts).
//!
//! Why. The title's busiest thread sets a floor under the frame time however
//! fast our side gets: what it works is the title's, what it waits for may be
//! ours. The processor time alone (`DILIH_THREAD_CPU`) cannot tell a thread
//! that waits for our present from one that waits for its own workers.
//!
//! What is counted, per thread (time and calls):
//! - on us: the title's Present call (it returns once the frame before is
//!   sent, `queue::behind`), a blocking fence wait of ours, and a wait of the
//!   title's own on an event or a word one of our fences sets (the event
//!   handed to `SetEventOnCompletion`, the fence's value at its GPU address);
//!   the frame clock's waits (`crate::frame`: the title's pacing); the
//!   handler of a write to a guarded block (`crate::watch`: processor time,
//!   so inside the work);
//! - its own: locks already held (with `DILIH_TITLE_WAITS=2` only: critical
//!   sections, slim reader/writer locks: a try first, so a lock taken at once costs one more call and is
//!   not timed), waits on its events, semaphores, threads, conditions,
//!   addresses and completion ports (time-outs of 0, polls, are not timed),
//!   sleeps of a millisecond or more (a frame limiter of its own would show
//!   here) and yields (`Sleep(0)`, `SwitchToThread`), with the processor time
//!   between yields that follow closely: spinning, which looks like work
//!   ([`park`]; `DILIH_SPIN_PARK=1` puts such a thread to sleep).
//!
//! How. The title's imports of those functions are bound to wrappers here
//! ([`import`], from `dilih-hle`'s host policy, as `crate::titlewrite`'s
//! are): each times the real call and adds it to the calling thread's slot.
//! A slot is a thread's own (no lock); the sampling thread reads them all.
//! With `DILIH_TITLE_WAITS=0` nothing is wrapped and nothing is counted.

mod park;

pub(crate) use park::fence_moved;

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// Whether the title's waits are counted (`DILIH_TITLE_WAITS`, on unless `0`). Read once, at the
/// title's binding ([`import`]); [`add`] counts only once it has been read.
pub(crate) fn on() -> bool {
    *ON.get_or_init(|| crate::switch::default_on("DILIH_TITLE_WAITS"))
}
static ON: OnceLock<bool> = OnceLock::new();

/// What a thread's time went to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// In the title's Present call.
    Present = 0,
    /// In a fence wait of ours, or on an event or a word a fence of ours sets.
    Fence,
    /// In the frame clock's waits.
    Frame,
    /// In the handler of a write to a guarded block (processor time).
    Faults,
    /// For a lock already held.
    Lock,
    /// On its own events, semaphores, threads, conditions, addresses, ports.
    Wait,
    /// Sleeps of a millisecond or more.
    Sleep,
    /// `Sleep(0)`, `SleepEx(0)`, `SwitchToThread` (processor time, mostly).
    Yield,
    /// Between yields that follow each other closely: processor time spent
    /// spinning ([`park`]).
    Spin,
}
pub(crate) const KINDS: usize = 9;

struct Slot {
    id: AtomicU32,
    ns: [AtomicU64; KINDS],
    n: [AtomicU64; KINDS],
}

impl Slot {
    const fn new() -> Self {
        Self { id: AtomicU32::new(0), ns: [const { AtomicU64::new(0) }; KINDS], n: [const { AtomicU64::new(0) }; KINDS] }
    }
}

/// Threads beyond this many are not counted (the title has some forty).
const SLOTS: usize = 256;
static SLOT: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];
static TAKEN: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// This thread's slot (`usize::MAX`: none yet).
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

fn this_thread() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

fn slot() -> Option<&'static Slot> {
    MINE.try_with(|mine| {
        let mut at = mine.get();
        if at == usize::MAX {
            at = TAKEN.fetch_add(1, Relaxed);
            if let Some(slot) = SLOT.get(at) {
                slot.id.store(this_thread(), Relaxed);
            }
            mine.set(at);
        }
        SLOT.get(at)
    })
    .ok()
    .flatten()
}

/// `ns` of `kind` on this thread.
pub(crate) fn add(kind: Kind, ns: u64) {
    if ON.get() != Some(&true) {
        return;
    }
    if let Some(slot) = slot() {
        slot.ns[kind as usize].fetch_add(ns, Relaxed);
        slot.n[kind as usize].fetch_add(1, Relaxed);
    }
}

/// One thread's totals since it was first counted.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Totals {
    pub(crate) ns: [u64; KINDS],
    pub(crate) n: [u64; KINDS],
}

impl Totals {
    /// What was added since `before`.
    pub(crate) fn since(&self, before: &Totals) -> Totals {
        Totals {
            ns: std::array::from_fn(|k| self.ns[k].saturating_sub(before.ns[k])),
            n: std::array::from_fn(|k| self.n[k].saturating_sub(before.n[k])),
        }
    }
}

/// Every counted thread's totals, by thread id (a thread id used again by a later thread adds up).
pub(crate) fn totals() -> std::collections::HashMap<u32, Totals> {
    let mut all = std::collections::HashMap::new();
    for slot in SLOT.iter().take(TAKEN.load(Relaxed).min(SLOTS)) {
        let id = slot.id.load(Relaxed);
        if id == 0 {
            continue;
        }
        let t: &mut Totals = all.entry(id).or_default();
        for k in 0..KINDS {
            t.ns[k] += slot.ns[k].load(Relaxed);
            t.n[k] += slot.n[k].load(Relaxed);
        }
    }
    all
}

/// Events and words our fences set ([`note_ours`]), so that the title's
/// waits on them count as waits on us.
const OURS: usize = 256;
static OURS_SET: [AtomicUsize; OURS] = [const { AtomicUsize::new(0) }; OURS];

/// `at` (an event handle, a fence's value) is set by one of our fences.
pub(crate) fn note_ours(at: usize) {
    if at == 0 || ON.get() != Some(&true) {
        return;
    }
    for entry in &OURS_SET {
        match entry.compare_exchange(0, at, Relaxed, Relaxed) {
            Ok(_) => return,
            Err(held) if held == at => return,
            Err(_) => {}
        }
    }
}

fn set_by_us(at: usize) -> bool {
    at != 0 && OURS_SET.iter().take_while(|e| e.load(Relaxed) != 0).any(|e| e.load(Relaxed) == at)
}

/// Runs `call` and adds its time as `kind`; what the caller may ask
/// `GetLastError` about stays.
#[inline]
fn timed<T>(kind: Kind, call: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    let began = Instant::now();
    let result = call();
    // SAFETY: plain queries of this thread's own.
    unsafe {
        let error = GetLastError();
        add(kind, began.elapsed().as_nanos() as u64);
        SetLastError(error);
    }
    result
}

fn of_object(at: *mut c_void) -> Kind {
    if set_by_us(at as usize) { Kind::Fence } else { Kind::Wait }
}

type H = *mut c_void;

/// The wrapped functions: name, the real one (as the title's binding found it).
const NAMES: [&str; 14] = [
    "WaitForSingleObject",
    "WaitForSingleObjectEx",
    "WaitForMultipleObjects",
    "WaitForMultipleObjectsEx",
    "Sleep",
    "SleepEx",
    "SwitchToThread",
    "EnterCriticalSection",
    "AcquireSRWLockExclusive",
    "AcquireSRWLockShared",
    "SleepConditionVariableSRW",
    "SleepConditionVariableCS",
    "WaitOnAddress",
    "GetQueuedCompletionStatus",
];
static REAL: [AtomicUsize; 14] = [const { AtomicUsize::new(0) }; 14];
/// `TryEnterCriticalSection`, `TryAcquireSRWLockExclusive`, `TryAcquireSRWLockShared`.
static TRY: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

macro_rules! real {
    ($i:expr, $t:ty) => {
        // SAFETY: REAL[$i] holds the function named NAMES[$i], set before its wrapper was handed out.
        unsafe { std::mem::transmute::<usize, $t>(REAL[$i].load(Relaxed)) }
    };
}

mod wrappers {
    use super::*;

    pub(super) unsafe extern "system" fn wait_one(h: H, ms: u32) -> u32 {
        let real = real!(0, unsafe extern "system" fn(H, u32) -> u32);
        // SAFETY: the title's own call (so below).
        if ms == 0 { unsafe { real(h, ms) } } else { timed(of_object(h), || unsafe { real(h, ms) }) }
    }

    pub(super) unsafe extern "system" fn wait_one_ex(h: H, ms: u32, alertable: i32) -> u32 {
        let real = real!(1, unsafe extern "system" fn(H, u32, i32) -> u32);
        if ms == 0 { unsafe { real(h, ms, alertable) } } else { timed(of_object(h), || unsafe { real(h, ms, alertable) }) }
    }

    fn first(count: u32, handles: *const H) -> Kind {
        // SAFETY: the caller passes `count` handles.
        let any = |i: u32| unsafe { *handles.add(i as usize) };
        if !handles.is_null() && (0..count.min(64)).any(|i| set_by_us(any(i) as usize)) { Kind::Fence } else { Kind::Wait }
    }

    pub(super) unsafe extern "system" fn wait_many(count: u32, handles: *const H, all: i32, ms: u32) -> u32 {
        let real = real!(2, unsafe extern "system" fn(u32, *const H, i32, u32) -> u32);
        if ms == 0 {
            unsafe { real(count, handles, all, ms) }
        } else {
            timed(first(count, handles), || unsafe { real(count, handles, all, ms) })
        }
    }

    pub(super) unsafe extern "system" fn wait_many_ex(count: u32, handles: *const H, all: i32, ms: u32, alertable: i32) -> u32 {
        let real = real!(3, unsafe extern "system" fn(u32, *const H, i32, u32, i32) -> u32);
        if ms == 0 {
            unsafe { real(count, handles, all, ms, alertable) }
        } else {
            timed(first(count, handles), || unsafe { real(count, handles, all, ms, alertable) })
        }
    }

    pub(super) unsafe extern "system" fn sleep(ms: u32) {
        let real = real!(4, unsafe extern "system" fn(u32));
        if ms == 0 {
            park::yielding(|| unsafe { real(ms) });
        } else {
            timed(Kind::Sleep, || unsafe { real(ms) })
        }
    }

    pub(super) unsafe extern "system" fn sleep_ex(ms: u32, alertable: i32) -> u32 {
        let real = real!(5, unsafe extern "system" fn(u32, i32) -> u32);
        if ms == 0 && alertable == 0 {
            park::yielding(|| unsafe { real(ms, alertable) }).unwrap_or(0)
        } else {
            timed(if ms == 0 { Kind::Yield } else { Kind::Sleep }, || unsafe { real(ms, alertable) })
        }
    }

    pub(super) unsafe extern "system" fn switch_to_thread() -> i32 {
        let real = real!(6, unsafe extern "system" fn() -> i32);
        park::yielding(|| unsafe { real() }).unwrap_or(1)
    }

    /// `try` (a `Try...` function of one pointer) first; if it did not take the lock, `real`, timed.
    fn lock(lock: H, try_at: usize, real: unsafe extern "system" fn(H)) {
        if try_at != 0 {
            // SAFETY: `TryEnterCriticalSection` (a BOOL) or a `TryAcquireSRWLock*` (a BOOLEAN): one
            // pointer in; the low byte of the result is non-zero when taken.
            let taken = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(H) -> u32>(try_at)(lock) } & 0xff;
            if taken != 0 {
                return;
            }
        }
        timed(Kind::Lock, || unsafe { real(lock) });
    }

    pub(super) unsafe extern "system" fn enter_critical_section(cs: H) {
        lock(cs, TRY[0].load(Relaxed), real!(7, unsafe extern "system" fn(H)));
    }

    pub(super) unsafe extern "system" fn acquire_srw_exclusive(srw: H) {
        lock(srw, TRY[1].load(Relaxed), real!(8, unsafe extern "system" fn(H)));
    }

    pub(super) unsafe extern "system" fn acquire_srw_shared(srw: H) {
        lock(srw, TRY[2].load(Relaxed), real!(9, unsafe extern "system" fn(H)));
    }

    pub(super) unsafe extern "system" fn sleep_cv_srw(cv: H, srw: H, ms: u32, flags: u32) -> i32 {
        let real = real!(10, unsafe extern "system" fn(H, H, u32, u32) -> i32);
        timed(Kind::Wait, || unsafe { real(cv, srw, ms, flags) })
    }

    pub(super) unsafe extern "system" fn sleep_cv_cs(cv: H, cs: H, ms: u32) -> i32 {
        let real = real!(11, unsafe extern "system" fn(H, H, u32) -> i32);
        timed(Kind::Wait, || unsafe { real(cv, cs, ms) })
    }

    pub(super) unsafe extern "system" fn wait_on_address(at: H, compare: H, size: usize, ms: u32) -> i32 {
        let real = real!(12, unsafe extern "system" fn(H, H, usize, u32) -> i32);
        if ms == 0 { unsafe { real(at, compare, size, ms) } } else { timed(of_object(at), || unsafe { real(at, compare, size, ms) }) }
    }

    pub(super) unsafe extern "system" fn queued_completion(port: H, bytes: H, key: H, overlapped: H, ms: u32) -> i32 {
        let real = real!(13, unsafe extern "system" fn(H, H, H, H, u32) -> i32);
        if ms == 0 {
            unsafe { real(port, bytes, key, overlapped, ms) }
        } else {
            timed(Kind::Wait, || unsafe { real(port, bytes, key, overlapped, ms) })
        }
    }
}

fn wrapper(i: usize) -> usize {
    use wrappers::*;
    match i {
        0 => wait_one as *const () as usize,
        1 => wait_one_ex as *const () as usize,
        2 => wait_many as *const () as usize,
        3 => wait_many_ex as *const () as usize,
        4 => sleep as *const () as usize,
        5 => sleep_ex as *const () as usize,
        6 => switch_to_thread as *const () as usize,
        7 => enter_critical_section as *const () as usize,
        8 => acquire_srw_exclusive as *const () as usize,
        9 => acquire_srw_shared as *const () as usize,
        10 => sleep_cv_srw as *const () as usize,
        11 => sleep_cv_cs as *const () as usize,
        12 => wait_on_address as *const () as usize,
        13 => queued_completion as *const () as usize,
        _ => 0,
    }
}

/// The `Try...` functions of the locks, from the system, once.
fn find_tries() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        let names = [c"TryEnterCriticalSection", c"TryAcquireSRWLockExclusive", c"TryAcquireSRWLockShared"];
        for dll in [c"kernelbase.dll", c"kernel32.dll"] {
            // SAFETY: NUL-terminated names of modules every process has.
            let module = unsafe { GetModuleHandleA(dll.as_ptr().cast()) };
            if module.is_null() {
                continue;
            }
            for (at, name) in TRY.iter().zip(names) {
                // SAFETY: as above.
                if at.load(Relaxed) == 0
                    && let Some(f) = unsafe { GetProcAddress(module, name.as_ptr().cast()) }
                {
                    at.store(f as *const () as usize, Relaxed);
                }
            }
        }
    });
}

/// What the title's import `name`, found at `address`, is bound to: our
/// wrapper of it when it is one of those counted ([`NAMES`]) and its switch is
/// on, else the address itself.
pub fn import(name: &str, address: usize) -> usize {
    let Some(i) = NAMES.iter().position(|n| *n == name) else {
        return address;
    };
    // (The parks stand in the yields' wrappers, counted or not.)
    let wanted = on() && (!LOCKS.contains(&i) || locks_on()) || YIELDS.contains(&i) && park::on();
    if address == 0 || !wanted {
        return address;
    }
    bind(i, address)
}

/// The yields' and the locks' places in [`NAMES`].
const YIELDS: std::ops::Range<usize> = 4..7;
const LOCKS: std::ops::Range<usize> = 7..10;

/// `DILIH_TITLE_WAITS=2`: the title's locks too (every one it takes costs a call more).
fn locks_on() -> bool {
    static LOCKS_ON: OnceLock<bool> = OnceLock::new();
    *LOCKS_ON.get_or_init(|| std::env::var("DILIH_TITLE_WAITS").is_ok_and(|v| v.trim() == "2"))
}

fn bind(i: usize, address: usize) -> usize {
    find_tries();
    // The first binding's function is the one called (every import of a name is the same function).
    let _ = REAL[i].compare_exchange(0, address, Relaxed, Relaxed);
    static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !TOLD.swap(true, Relaxed) {
        tracing::info!(
            locks = locks_on(),
            park = park::on(),
            "the title's waits, sleeps and yields are timed by thread (DILIH_TITLE_WAITS=0: not, 2: its locks too; DILIH_SPIN_PARK=1: spins put to sleep)"
        );
    }
    wrapper(i)
}

/// A title thread's part in the frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    Presents,
    FrameWaits,
    Other,
}

/// One title thread over the window: processor time and waits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Thread {
    pub(crate) id: u32,
    pub(crate) role: Role,
    pub(crate) cpu_us: u64,
    pub(crate) waits: Totals,
}

/// ms a frame of `ns` over `frames`.
fn per_frame(ns: u64, frames: u64) -> f64 {
    ns as f64 / 1e6 / frames.max(1) as f64
}

/// Processor time that is neither spinning nor yielding, in microseconds.
fn real_us(cpu_us: u64, w: &Totals) -> u64 {
    cpu_us.saturating_sub((w.ns[Kind::Spin as usize] + w.ns[Kind::Yield as usize]) / 1000)
}

/// The split of one thread or group, per frame: work, waits on us, its own waits, the rest of the
/// wall clock (`threads` threads' worth of it).
fn split(cpu_us: u64, w: &Totals, threads: usize, seconds: f64, frames: u64) -> String {
    let ms = |k: Kind| per_frame(w.ns[k as usize], frames);
    let n = |k: Kind| w.n[k as usize] as f64 / frames.max(1) as f64;
    let work = cpu_us as f64 / 1e3 / frames.max(1) as f64;
    let on_us = ms(Kind::Present) + ms(Kind::Fence) + ms(Kind::Frame);
    let own = ms(Kind::Lock) + ms(Kind::Wait) + ms(Kind::Sleep);
    let wall = threads as f64 * seconds * 1e3 / frames.max(1) as f64;
    let rest = (wall - work - on_us - own).max(0.0);
    format!(
        "processor {work:.1} (spinning {:.1} of it with {:.0} yields, faults {:.2}, {:.0} a frame) | on us {on_us:.1}: present {:.1}, fences {:.1}, frame clock {:.1} | \
         own {own:.1}: locks {:.1} ({:.0}), waits {:.1} ({:.0}), sleeps {:.1} ({:.1}) | rest {rest:.1}",
        ms(Kind::Spin) + ms(Kind::Yield),
        n(Kind::Yield),
        ms(Kind::Faults),
        n(Kind::Faults),
        ms(Kind::Present),
        ms(Kind::Fence),
        ms(Kind::Frame),
        ms(Kind::Lock),
        n(Kind::Lock),
        ms(Kind::Wait),
        n(Kind::Wait),
        ms(Kind::Sleep),
        n(Kind::Sleep),
    )
}

/// The line "title threads" for `threads` over `seconds` and `frames`.
pub(crate) fn line(threads: &mut [Thread], seconds: f64, frames: u64) -> String {
    threads.sort_by_key(|t| std::cmp::Reverse(t.cpu_us));
    let frame_ms = seconds * 1e3 / frames.max(1) as f64;
    let name = |t: &Thread| match t.role {
        Role::Presents => format!("{} [presents]", t.id),
        Role::FrameWaits => format!("{} [frame waits]", t.id),
        Role::Other => t.id.to_string(),
    };
    let floor = threads.iter().max_by_key(|t| real_us(t.cpu_us, &t.waits)).map_or_else(
        || "no title thread worked".to_string(),
        |t| {
            let work = real_us(t.cpu_us, &t.waits) as f64 / 1e3 / frames.max(1) as f64;
            format!(
                "the title thread that works most, spinning left out ({}), works {work:.1} ms a frame ({:.0} % of it; {:.0} fps if it alone set the pace)",
                name(t),
                work / frame_ms.max(1e-3) * 100.0,
                1e3 / work.max(1e-3)
            )
        },
    );
    let mut groups = Vec::new();
    for (role, label) in [(Role::Presents, "presenting"), (Role::FrameWaits, "frame-wait"), (Role::Other, "other")] {
        let of: Vec<&Thread> = threads.iter().filter(|t| t.role == role).collect();
        if of.is_empty() {
            continue;
        }
        let cpu: u64 = of.iter().map(|t| t.cpu_us).sum();
        let mut w = Totals::default();
        for t in &of {
            for k in 0..KINDS {
                w.ns[k] += t.waits.ns[k];
                w.n[k] += t.waits.n[k];
            }
        }
        groups.push(format!("{label} ({} threads): {}", of.len(), split(cpu, &w, of.len(), seconds, frames)));
    }
    let busiest: Vec<String> =
        threads.iter().take(6).map(|t| format!("{}: {}", name(t), split(t.cpu_us, &t.waits, 1, seconds, frames))).collect();
    format!(
        "title threads (DILIH_TITLE_WAITS, 2: with locks; ms a frame of {frames} frames, {frame_ms:.1} ms each): floor: {floor}; groups: {}; busiest: {}",
        groups.join("; "),
        busiest.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waits(pairs: &[(Kind, u64, u64)]) -> Totals {
        let mut t = Totals::default();
        for &(k, ns, n) in pairs {
            t.ns[k as usize] = ns;
            t.n[k as usize] = n;
        }
        t
    }

    #[test]
    fn totals_since_subtract_and_never_go_below_zero() {
        let before = waits(&[(Kind::Present, 5, 1), (Kind::Lock, 10, 2)]);
        let now = waits(&[(Kind::Present, 12, 3), (Kind::Lock, 4, 1)]);
        let d = now.since(&before);
        assert_eq!(d.ns[Kind::Present as usize], 7);
        assert_eq!(d.n[Kind::Present as usize], 2);
        assert_eq!(d.ns[Kind::Lock as usize], 0);
    }

    #[test]
    fn the_line_splits_work_waits_on_us_and_own_waits() {
        // 100 frames in 5 s: 50 ms a frame.
        let mut threads = vec![
            Thread { id: 7, role: Role::Other, cpu_us: 1_000_000, waits: waits(&[(Kind::Wait, 3_000_000_000, 200)]) },
            Thread {
                id: 5,
                role: Role::Presents,
                cpu_us: 2_500_000,
                waits: waits(&[
                    (Kind::Present, 800_000_000, 100),
                    (Kind::Faults, 30_000_000, 5_000),
                    (Kind::Lock, 50_000_000, 400),
                    (Kind::Yield, 100_000_000, 1_000),
                    (Kind::Spin, 400_000_000, 900),
                ]),
            },
        ];
        let line = line(&mut threads, 5.0, 100);
        assert!(line.contains("100 frames, 50.0 ms each"), "{line}");
        assert!(line.contains("spinning left out (5 [presents]), works 20.0 ms a frame (40 % of it; 50 fps"), "{line}");
        // Present: 8 ms a frame on us; locks 0.5 (4 a frame); rest 50 - 25 - 8 - 0.5.
        assert!(line.contains("presenting (1 threads): processor 25.0 (spinning 5.0 of it with 10 yields, faults 0.30, 50 a frame) | on us 8.0: present 8.0"), "{line}");
        assert!(line.contains("own 0.5: locks 0.5 (4)"), "{line}");
        assert!(line.contains("sleeps 0.0 (0.0) | rest 16.5"), "{line}");
        assert!(line.contains("other (1 threads): processor 10.0"), "{line}");
        assert!(line.contains("waits 30.0 (2)"), "{line}");
        // Busiest first.
        let presents = line.find("busiest: 5 [presents]").expect("busiest first");
        assert!(line[presents..].contains("; 7: processor 10.0"), "{line}");
    }

    #[test]
    fn no_threads_says_so() {
        let line = line(&mut [], 5.0, 0);
        assert!(line.contains("no title thread worked"), "{line}");
    }

    #[test]
    fn a_threads_waits_add_to_its_slot() {
        let _ = ON.set(true);
        let id = std::thread::spawn(|| {
            add(Kind::Sleep, 2_000_000);
            add(Kind::Sleep, 1_000_000);
            this_thread()
        })
        .join()
        .unwrap();
        let t = totals()[&id];
        assert_eq!(t.ns[Kind::Sleep as usize], 3_000_000);
        assert_eq!(t.n[Kind::Sleep as usize], 2);
    }

    #[test]
    fn events_our_fences_set_are_told_apart() {
        let _ = ON.set(true);
        note_ours(0x1234_5000);
        note_ours(0x1234_5000);
        assert!(set_by_us(0x1234_5000));
        assert!(!set_by_us(0x1234_6000));
        assert!(!set_by_us(0));
    }

    #[test]
    fn wrapped_calls_reach_the_real_functions() {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        let _ = ON.set(true);
        // SAFETY: a module every process has; NUL-terminated names.
        let real = |name: &std::ffi::CStr| unsafe {
            GetProcAddress(GetModuleHandleA(c"kernel32.dll".as_ptr().cast()), name.as_ptr().cast()).unwrap() as *const () as usize
        };
        let sleep = import("Sleep", real(c"Sleep"));
        let enter = bind(7, real(c"EnterCriticalSection"));
        assert_ne!(sleep, real(c"Sleep"));
        assert_eq!(import("CreateFileW", 0x1000), 0x1000);
        let id = std::thread::spawn(move || {
            // SAFETY: the wrappers' signatures, as the system's.
            unsafe {
                std::mem::transmute::<usize, unsafe extern "system" fn(u32)>(sleep)(2);
                std::mem::transmute::<usize, unsafe extern "system" fn(u32)>(sleep)(0);
                let mut cs: windows_sys::Win32::System::Threading::CRITICAL_SECTION = std::mem::zeroed();
                windows_sys::Win32::System::Threading::InitializeCriticalSection(&mut cs);
                std::mem::transmute::<usize, unsafe extern "system" fn(H)>(enter)((&raw mut cs).cast());
                windows_sys::Win32::System::Threading::LeaveCriticalSection(&mut cs);
                windows_sys::Win32::System::Threading::DeleteCriticalSection(&mut cs);
            }
            this_thread()
        })
        .join()
        .unwrap();
        let t = totals()[&id];
        assert_eq!(t.n[Kind::Sleep as usize], 1);
        assert!(t.ns[Kind::Sleep as usize] >= 1_000_000, "{t:?}");
        assert_eq!(t.n[Kind::Yield as usize], 1);
        // Taken at once by the try: not timed.
        assert_eq!(t.n[Kind::Lock as usize], 0);
    }
}
