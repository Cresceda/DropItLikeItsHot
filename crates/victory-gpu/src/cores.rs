//! Which processors our own threads run on, where a processor has two kinds
//! of cores. `cpu_sets` and `keep_on_fast_cores` are fxceless/victory-fork's
//! (`framelog.rs`, commit 0b0074e0, GPL-3.0-or-later, as this).

/// The system's processor sets of group 0: each one's id and its efficiency
/// class (higher is faster).
fn cpu_sets() -> Vec<(u32, u8)> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) };
    let mut sets = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        if info.Size == 0 {
            break;
        }
        // SAFETY: the record's type is CpuSet (the only one there is).
        let set = unsafe { &info.Anonymous.CpuSet };
        if set.Group == 0 {
            sets.push((set.Id, set.EfficiencyClass));
        }
        at += info.Size as usize;
    }
    sets
}

/// The sets of the fastest class, if there are slower ones too.
fn fast_of(sets: &[(u32, u8)]) -> Vec<u32> {
    let best = sets.iter().map(|c| c.1).max().unwrap_or(0);
    let fast: Vec<u32> = sets.iter().filter(|c| c.1 == best).map(|c| c.0).collect();
    if fast.len() == sets.len() { Vec::new() } else { fast }
}

/// `VICTORY_FAST_CORES`: 0: no thread asks; 1: the threads a frame waits for
/// one by one; 2 (the default): the threads they share their work with too;
/// 3: those that work beside the rest as well (lists translated, descriptors
/// made): more threads by then than the fast cores run at a time, while the
/// slow ones stood idle.
fn stage() -> u32 {
    static STAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *STAGE.get_or_init(|| std::env::var("VICTORY_FAST_CORES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2))
}

/// Asks the system to run the calling thread, which a frame waits for, on
/// the fast cores only, where the processor has two kinds. That fork's submit
/// thread was found on a slow one in 1,529 looks of 24,021. (A selection of
/// processors is a preference the scheduler keeps unless nothing of it is
/// free.) The title's threads are not asked for.
pub(crate) fn keep_on_fast_cores(what: &str) {
    ask(what, 1);
}

/// [`keep_on_fast_cores`] for one of the threads a submission's preparing or
/// a landing shares its work with.
pub(crate) fn keep_helper_on_fast_cores(what: &str) {
    ask(what, 2);
}

/// [`keep_on_fast_cores`] for one of many threads whose work is ahead of what
/// a frame waits for.
pub(crate) fn keep_many_on_fast_cores(what: &str) {
    ask(what, 3);
}

fn ask(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    // (`VICTORY_AFFINITY=spread`) The submitting thread gets the core kept for it.
    if what == "victory-submit"
        && let Some(map) = spread_map()
    {
        // SAFETY: our own thread and a list of the system's own set ids.
        let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), map.reserved_sets.as_ptr(), map.reserved_sets.len() as u32) };
        tracing::info!(what, ok = ok != 0, mask = format_args!("{:#x}", map.reserved), "the submitting thread is kept on its own core (VICTORY_AFFINITY=spread)");
        return;
    }
    if stage() < from {
        return;
    }
    static FAST: std::sync::OnceLock<(Vec<u32>, usize)> = std::sync::OnceLock::new();
    let (fast, of) = FAST.get_or_init(|| {
        let sets = cpu_sets();
        (fast_of(&sets), sets.len())
    });
    // All alike (or nothing known): nothing to ask for.
    if fast.is_empty() {
        return;
    }
    // SAFETY: our own thread and a list of the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), fast.as_ptr(), fast.len() as u32) };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), "the thread could not be kept on the fast cores");
    } else {
        tracing::info!(what, fast = fast.len(), of, "the thread is kept on the fast cores (VICTORY_FAST_CORES=0: not)");
    }
}

// (Port of trustno1-coder/VIctory-NVIDIA 80c70b7, GPL-3.0.)
/// Whether the threads the submitting thread waits for run at its priority
/// (`VICTORY_HELPER_PRIORITY`, on unless `0`; `VICTORY_AB` can flip it while
/// the title runs): above normal, ahead of the title's threads and of the
/// threads that translate lists. They are the threads that spread its work
/// (`shadow::wide`, the pools of `land`), the one that makes the heaps'
/// records and the one that passes over the heap's views beside the lists.
///
/// On a processor with six cores (i5-12400F, 12 threads) the title's threads
/// and eight translating lists kept every core busy, and the submitting
/// thread (above normal since `queue::behind`) stood waiting for helpers at
/// normal priority that were not running. Measured with `VICTORY_AB` in one
/// run (run10, Series S at 540p, medians of 5-second windows in the world,
/// off / on): 8.6 / 9.6 fps, refreshes 23.1 / 17.6 ms a frame, waiting for
/// the heaps' records 6.2 / 2.5 ms, the card idle behind the submitting
/// thread 24.7 / 13.2 ms. Lowering the translating threads below normal as
/// well made each list call about 5 % slower, with no clear gain of its own.
fn helpers_raised() -> bool {
    crate::toggled!("VICTORY_HELPER_PRIORITY")
}

/// A helper's priority ([`helpers_raised`]). [`Self::keep`] is called before
/// each piece of work; it asks the system only when the switch has changed.
pub(crate) struct Priority {
    applied: Option<bool>,
}

impl Priority {
    pub(crate) fn new() -> Self {
        let mut priority = Self { applied: None };
        priority.keep();
        priority
    }

    pub(crate) fn keep(&mut self) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
        };
        let on = helpers_raised();
        if self.applied == Some(on) {
            return;
        }
        let priority = if on { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL };
        // SAFETY: our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
        self.applied = Some(on);
    }
}

/// One processor set: id, efficiency class, logical processor, core (group 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Set {
    id: u32,
    class: u8,
    processor: u8,
    core: u8,
}

fn sets_of_group0() -> Vec<Set> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) };
    let mut sets = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        if info.Size == 0 {
            break;
        }
        // SAFETY: the record's type is CpuSet.
        let set = unsafe { &info.Anonymous.CpuSet };
        if set.Group == 0 && set.LogicalProcessorIndex < 64 {
            sets.push(Set { id: set.Id, class: set.EfficiencyClass, processor: set.LogicalProcessorIndex, core: set.CoreIndex });
        }
        at += info.Size as usize;
    }
    sets
}

/// `VICTORY_AFFINITY=spread`: where the title's threads and ours go.
///
/// The title pins its threads to the console's cores (16 logical processors,
/// two to a core): its five command-list recorders to 0x1f00, logical
/// processors 8-12. Passed on as they are, on an 8-core processor with two
/// threads to a core those are the hyperthreads of 2.5 cores, while our
/// submitting thread runs wherever there is room. With the masks lifted
/// (`free`) the write faults cost half (18 -> 11 ms a frame) but the frame
/// rate fell 2 fps (RTX 5080, 9800X3D, Series X native 1440p: 33.5-34.7
/// against 35-37 fps): the submitting thread then shared its core.
///
/// Here each console core the title names gets a host core of its own (both
/// of its logical processors), over the fast cores but the last; that last
/// one is kept for the submitting thread; a mask of most of the console's
/// cores (a pool) gets every core but the kept one, the slow cores of a
/// hybrid processor too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpreadMap {
    /// Per host core the title's cores go to: its logical processors' mask.
    title: Vec<usize>,
    /// The slow cores' logical processors (a hybrid processor's).
    slow: usize,
    /// The core kept for the submitting thread.
    reserved: usize,
    reserved_sets: Vec<u32>,
}

impl SpreadMap {
    fn of(sets: &[Set]) -> Option<SpreadMap> {
        let best = sets.iter().map(|s| s.class).max()?;
        let mut cores: std::collections::BTreeMap<u8, (u8, usize, Vec<u32>)> = std::collections::BTreeMap::new();
        for s in sets {
            let c = cores.entry(s.core).or_insert((s.class, 0, Vec::new()));
            c.1 |= 1usize << s.processor;
            c.2.push(s.id);
        }
        let fast: Vec<_> = cores.values().filter(|c| c.0 == best).collect();
        // Too few to keep one aside.
        if fast.len() < 4 {
            return None;
        }
        let (reserved, reserved_sets) = fast.last().map(|c| (c.1, c.2.clone()))?;
        let title = fast[..fast.len() - 1].iter().map(|c| c.1).collect();
        let slow = cores.values().filter(|c| c.0 != best).fold(0, |m, c| m | c.1);
        Some(SpreadMap { title, slow, reserved, reserved_sets })
    }

    /// The host mask for a console mask the title asked for.
    pub fn map(&self, console: usize) -> usize {
        // Console core k is logical processors 2k and 2k+1.
        let cores: std::collections::BTreeSet<usize> = (0..usize::BITS as usize).filter(|b| console >> b & 1 != 0).map(|b| b / 2).collect();
        if cores.len() >= 6 {
            return self.title.iter().fold(self.slow, |m, c| m | c);
        }
        let mask = cores.iter().fold(0, |m, k| m | self.title[k % self.title.len()]);
        if mask == 0 { console } else { mask }
    }
}

/// [`SpreadMap`], when `VICTORY_AFFINITY=spread` and the processor has enough cores.
pub fn spread_map() -> Option<&'static SpreadMap> {
    static MAP: std::sync::OnceLock<Option<SpreadMap>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        if std::env::var("VICTORY_AFFINITY").ok().as_deref().map(str::trim) != Some("spread") {
            return None;
        }
        let map = SpreadMap::of(&sets_of_group0());
        match &map {
            Some(m) => tracing::info!(
                title = ?m.title.iter().map(|c| format!("{c:#x}")).collect::<Vec<_>>(),
                slow = format_args!("{:#x}", m.slow),
                reserved = format_args!("{:#x}", m.reserved),
                "thread affinity: the title's cores one to a host core, the last fast core kept for the submitting thread (VICTORY_AFFINITY=spread)"
            ),
            None => tracing::warn!("VICTORY_AFFINITY=spread: fewer than 4 fast cores, the title's masks are passed on as they are"),
        }
        map
    })
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` cores of `class`, two logical processors each, from core `first`.
    fn cores(first: u8, n: u8, class: u8, smt: bool) -> Vec<Set> {
        let per = if smt { 2 } else { 1 };
        (first..first + n)
            .flat_map(|core| {
                (0..per).map(move |t| {
                    let processor = if smt { core * 2 + t } else { core + 8 };
                    Set { id: 256 + u32::from(processor), class, processor, core }
                })
            })
            .collect()
    }

    #[test]
    fn spread_gives_each_console_core_a_host_core_and_keeps_the_last_for_us() {
        // 8 cores, 16 threads, all alike (a 9800X3D).
        let map = SpreadMap::of(&cores(0, 8, 0, true)).unwrap();
        assert_eq!(map.reserved, 0xC000);
        assert_eq!(map.reserved_sets, [270, 271]);
        // One console logical processor: its host core, both threads.
        assert_eq!(map.map(1 << 0), 0x3);
        assert_eq!(map.map(1 << 13), 0x3000);
        // The recorders' 0x1f00 (console cores 4, 5, 6): three host cores, not 2.5.
        assert_eq!(map.map(0x1f00), 0x3F00);
        // A pool: every core but the kept one.
        assert_eq!(map.map(0x3fff), 0x3FFF);
        // Console core 7 wraps onto core 0 rather than the kept one.
        assert_eq!(map.map(1 << 14), 0x3);
        // Never the kept core.
        for console in [1usize, 0x1f00, 0x3fff, 0xffff, 0xc000] {
            assert_eq!(map.map(console) & map.reserved, 0, "{console:#x}");
        }
    }

    #[test]
    fn spread_puts_pools_on_the_slow_cores_of_a_hybrid_processor_too() {
        // 8 fast cores with two threads, 8 slow ones (an i9-12900K).
        let mut sets = cores(0, 8, 1, true);
        sets.extend(cores(8, 8, 0, false));
        let map = SpreadMap::of(&sets).unwrap();
        assert_eq!(map.reserved, 0xC000);
        assert_eq!(map.slow, 0xFF_0000);
        assert_eq!(map.map(0x3fff), 0xFF_3FFF);
        assert_eq!(map.map(1 << 2), 0xC);
    }

    #[test]
    fn spread_needs_four_fast_cores() {
        assert!(SpreadMap::of(&cores(0, 3, 0, true)).is_none());
        assert!(SpreadMap::of(&[]).is_none());
        assert!(!sets_of_group0().is_empty());
    }

    #[test]
    fn the_fast_cores_are_those_of_the_best_class_if_there_is_a_worse_one() {
        assert_eq!(fast_of(&[(256, 1), (257, 1), (258, 0)]), [256, 257]);
        assert!(fast_of(&[(256, 0), (257, 0)]).is_empty());
        assert!(fast_of(&[]).is_empty());
        assert!(!cpu_sets().is_empty());
        std::thread::spawn(|| keep_on_fast_cores("test")).join().unwrap();
    }
}
