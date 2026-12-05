//! How many threads each of our pools gets on this PC (`DILIH_THREADS_AUTO`).
//!
//! Off (the default for now): every pool keeps the size it had, and nothing
//! here changes what runs. `DILIH_THREADS_AUTO=1`: the pools are sized from
//! the PC's cores by [`Budget::of`]. Either way each pool's own switch
//! (`DILIH_THIN_THREADS`, `DILIH_VIEW_THREADS`, ...) wins when it is set.
//!
//! The rule, in cores of the fastest kind (`fast`; all of them unless the
//! processor is hybrid) and slow ones (`slow`, a hybrid's E-cores):
//! - kept aside: one core for the submitting thread, which every frame waits
//!   for, and `clamp(fast / 2, 2, 4)` for the title's busiest threads (the
//!   console gives it seven cores; on an 8-core PC its 51 threads came to
//!   about 3.4 cores of work while panning, AO97);
//! - `spare = max(fast - 1 - title, 1)`;
//! - frame-path pools, which a frame waits for (they run on fast cores):
//!   list translation `clamp(spare + 1, 2, 8)`; the fork-join helpers of
//!   landing, refreshes and views `clamp(spare + 1, 2, 6)`; the copy-heavy
//!   ones (heaps' records, bytes under flights) `clamp(2 * spare, 2, 8)`;
//! - background pools (streaming): storage workers `clamp(fast - 2, 2, 12)`
//!   plus half the slow cores (at most 16); the title's mapping helpers,
//!   which mostly wait in the system, `clamp(logical / 2, 2, 8)`, and
//!   `clamp(logical, 4, 16)` while it streams fast; the prefetch readers
//!   `clamp(fast / 2, 2, 4)`;
//! - one-off work (pipelines, one per logical processor as far as RAM goes)
//!   already scales and is left as it is.
//!
//! On an 8-core, 16-thread PC this gives the sizes tuned on it (lists 4,
//! the launcher's; helpers 4; copies 6), except the storage workers: 6
//! where every logical processor (16) took one.

use std::sync::OnceLock;

/// The processor, as far as thread counts go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Topology {
    /// Cores of the fastest efficiency class (every core unless hybrid).
    pub fast_cores: usize,
    /// Cores of slower classes (a hybrid processor's E-cores).
    pub slow_cores: usize,
    /// Logical processors, all kinds.
    pub logical: usize,
    /// Whether the fast cores run two threads each.
    pub smt: bool,
}

impl Topology {
    /// A processor of `fast` cores (two threads each with `smt`) and `slow`
    /// ones of one thread.
    pub fn of(fast: usize, slow: usize, smt: bool) -> Topology {
        Topology { fast_cores: fast.max(1), slow_cores: slow, logical: fast.max(1) * (1 + usize::from(smt)) + slow, smt }
    }

    /// Physical cores, all kinds.
    pub fn cores(&self) -> usize {
        self.fast_cores + self.slow_cores
    }

    /// From the cores' records (efficiency class, logical processors, SMT),
    /// or `None` without any.
    fn from_cores(cores: &[CoreRecord]) -> Option<Topology> {
        let best = cores.iter().map(|c| c.class).max()?;
        let fast: Vec<_> = cores.iter().filter(|c| c.class == best).collect();
        Some(Topology {
            fast_cores: fast.len(),
            slow_cores: cores.len() - fast.len(),
            logical: cores.iter().map(|c| c.logical as usize).sum::<usize>().max(1),
            smt: fast.iter().any(|c| c.smt),
        })
    }

    /// This PC's, asked of the system; without an answer, from the logical
    /// processors, taken as two to a core.
    pub fn detect() -> Topology {
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        match system_cores().as_deref().and_then(Topology::from_cores) {
            Some(t) => t,
            None => Topology { fast_cores: (logical / 2).max(1), slow_cores: 0, logical, smt: logical > 1 },
        }
    }

    /// "8 cores / 16 threads (all alike, SMT)", "14 cores / 20 threads (6P + 8E)".
    pub fn describe(&self) -> String {
        let kinds = if self.slow_cores > 0 {
            format!("{}P + {}E", self.fast_cores, self.slow_cores)
        } else {
            "all alike".to_owned()
        };
        format!("{} cores / {} threads ({kinds}{})", self.cores(), self.logical, if self.smt { ", SMT" } else { "" })
    }
}

/// This PC's [`Topology`], asked once.
pub fn this_pc() -> &'static Topology {
    static PC: OnceLock<Topology> = OnceLock::new();
    PC.get_or_init(Topology::detect)
}

/// Whether a processor of `pc` from `vendor` (CPUID leaf 0's twelve bytes) is
/// an Intel hybrid: fast and slow cores (the efficiency classes of
/// `GetLogicalProcessorInformationEx`) on a `GenuineIntel` part. Others (AMD,
/// one class of core) get `false`: the hybrid switches do nothing there.
pub fn intel_hybrid_of(pc: &Topology, vendor: &[u8; 12]) -> bool {
    pc.slow_cores > 0 && vendor == b"GenuineIntel"
}

/// [`intel_hybrid_of`] for this PC.
pub fn intel_hybrid() -> bool {
    intel_hybrid_of(this_pc(), &vendor())
}

/// CPUID leaf 0's vendor string ("GenuineIntel", "AuthenticAMD").
#[cfg(target_arch = "x86_64")]
fn vendor() -> [u8; 12] {
    // SAFETY: CPUID leaf 0 exists on every x86-64 processor.
    #[allow(unused_unsafe)]
    let r = unsafe { std::arch::x86_64::__cpuid(0) };
    let mut v = [0u8; 12];
    v[..4].copy_from_slice(&r.ebx.to_le_bytes());
    v[4..8].copy_from_slice(&r.edx.to_le_bytes());
    v[8..].copy_from_slice(&r.ecx.to_le_bytes());
    v
}

#[cfg(not(target_arch = "x86_64"))]
fn vendor() -> [u8; 12] {
    [0; 12]
}

/// What kind of work a pool does: it decides the rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A frame waits for it: sized from the cores left beside the title and
    /// the submitting thread.
    Frame,
    /// Streaming and other work ahead of the frame: may use the slow cores.
    Background,
}

/// One of our thread pools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    /// `dilih-list-N`: translate the title's command lists (`DILIH_THIN_THREADS`).
    List,
    /// `dilih-land-N`: landing, the relay's thread counted (`DILIH_LAND_THREADS`).
    Land,
    /// `dilih-wide-N`: a submission's refreshes and steps spread out.
    Wide,
    /// `dilih-views-N`: views picked by index (`DILIH_VIEW_THREADS`).
    Views,
    /// `dilih-records-N`: the heaps' records copied (`DILIH_VIEW_THREADS`).
    Records,
    /// `dilih-under-N`: title bytes under flights' writes (`DILIH_UNDER_THREADS`).
    Under,
    /// `dstorage N`: read, inflate and unpack streamed data (`DILIH_DSTORAGE_WORKERS`).
    Storage,
    /// `mapping N`: the title's page mappings side by side (`DILIH_MAP_THREADS`).
    Mapping,
    /// The same while the title streams fast (`DILIH_MAP_THREADS=auto`).
    MappingWide,
    /// `prefetch N`: files read ahead (`DILIH_PREFETCH_THREADS`).
    Prefetch,
}

impl Pool {
    pub const ALL: [Pool; 10] = [
        Pool::List,
        Pool::Land,
        Pool::Wide,
        Pool::Views,
        Pool::Records,
        Pool::Under,
        Pool::Storage,
        Pool::Mapping,
        Pool::MappingWide,
        Pool::Prefetch,
    ];

    /// Its name on the start line.
    pub fn name(self) -> &'static str {
        match self {
            Pool::List => "list",
            Pool::Land => "land",
            Pool::Wide => "wide",
            Pool::Views => "views",
            Pool::Records => "records",
            Pool::Under => "under",
            Pool::Storage => "storage",
            Pool::Mapping => "mapping",
            Pool::MappingWide => "mapping wide",
            Pool::Prefetch => "prefetch",
        }
    }

    /// The switch that sets its size and wins over the budget (`None`: none).
    pub fn switch(self) -> Option<&'static str> {
        match self {
            Pool::List => Some("DILIH_THIN_THREADS"),
            Pool::Land => Some("DILIH_LAND_THREADS"),
            Pool::Wide => None,
            Pool::Views | Pool::Records => Some("DILIH_VIEW_THREADS"),
            Pool::Under => Some("DILIH_UNDER_THREADS"),
            Pool::Storage => Some("DILIH_DSTORAGE_WORKERS"),
            Pool::Mapping | Pool::MappingWide => Some("DILIH_MAP_THREADS"),
            Pool::Prefetch => Some("DILIH_PREFETCH_THREADS"),
        }
    }

    pub fn kind(self) -> Kind {
        match self {
            Pool::List | Pool::Land | Pool::Wide | Pool::Views | Pool::Records | Pool::Under => Kind::Frame,
            Pool::Storage | Pool::Mapping | Pool::MappingWide | Pool::Prefetch => Kind::Background,
        }
    }
}

/// What the rule gives a PC (see the file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub pc: Topology,
    /// Fast cores kept for the submitting thread.
    pub submit_cores: usize,
    /// Fast cores kept for the title's busiest threads.
    pub title_cores: usize,
    /// Fast cores left for the frame-path pools.
    pub spare: usize,
}

impl Budget {
    pub fn of(pc: &Topology) -> Budget {
        let fast = pc.fast_cores.max(1);
        let submit_cores = 1;
        let title_cores = (fast / 2).clamp(2, 4);
        let spare = fast.saturating_sub(submit_cores + title_cores).max(1);
        Budget { pc: *pc, submit_cores, title_cores, spare }
    }

    /// The pool's threads by the rule.
    pub fn threads(&self, pool: Pool) -> usize {
        let (fast, slow, logical, spare) = (self.pc.fast_cores.max(1), self.pc.slow_cores, self.pc.logical.max(1), self.spare);
        match pool {
            Pool::List => (spare + 1).clamp(2, 8),
            Pool::Land | Pool::Wide | Pool::Views => (spare + 1).clamp(2, 6),
            Pool::Records | Pool::Under => (2 * spare).clamp(2, 8),
            Pool::Storage => (fast.saturating_sub(2).clamp(2, 12) + slow / 2).min(16),
            Pool::Mapping => (logical / 2).clamp(2, 8),
            Pool::MappingWide => logical.clamp(4, 16),
            Pool::Prefetch => (fast / 2).clamp(2, 4),
        }
    }

    /// "list 4, land 4, ...".
    pub fn pools(&self) -> String {
        Pool::ALL.iter().map(|&p| format!("{} {}", p.name(), self.threads(p))).collect::<Vec<_>>().join(", ")
    }
}

/// Whether the pools are sized by the budget (`DILIH_THREADS_AUTO=1`).
pub fn auto() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_THREADS_AUTO").is_ok_and(|v| v.trim() == "1"))
}

/// The pool's size when its own switch does not say: the budget's with
/// [`auto`], else `today` (its size before the budget). A pool calls it in
/// place of its default, after reading its switch.
pub fn pick(pool: Pool, today: usize) -> usize {
    if auto() { Budget::of(this_pc()).threads(pool) } else { today }
}

/// The start line: the PC, what is kept, and each pool's size by the rule
/// (a pool whose switch is set says so: the switch wins).
pub fn line() -> String {
    let budget = Budget::of(this_pc());
    let pools = Pool::ALL
        .iter()
        .map(|&p| {
            let set = p.switch().and_then(|s| std::env::var(s).ok().map(|v| (s, v))).filter(|(_, v)| !v.trim().is_empty());
            match set {
                Some((s, v)) => format!("{} {} ({s}={} wins)", p.name(), budget.threads(p), v.trim()),
                None => format!("{} {}", p.name(), budget.threads(p)),
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "this PC: {}; kept {} core for the submitting thread, {} for the title; pools {}: {pools}",
        budget.pc.describe(),
        budget.submit_cores,
        budget.title_cores,
        if auto() { "(DILIH_THREADS_AUTO=1)" } else { "as before; DILIH_THREADS_AUTO=1 would give" },
    )
}

/// [`line`], also written to the log.
pub fn log_line() -> String {
    let line = line();
    tracing::info!("threads: {line}");
    line
}

/// One core's record: its efficiency class, logical processors, SMT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CoreRecord {
    class: u8,
    logical: u32,
    smt: bool,
}

/// `RelationProcessorCore` records of `GetLogicalProcessorInformationEx`:
/// `{ Relationship: u32, Size: u32, Flags: u8, EfficiencyClass: u8,
/// Reserved: [u8; 20], GroupCount: u16, GroupMask: [GROUP_AFFINITY] }`,
/// a `GROUP_AFFINITY` being 16 bytes from offset 32 with the mask first.
fn parse_cores(buf: &[u8]) -> Vec<CoreRecord> {
    const LTP_PC_SMT: u8 = 1;
    let mut cores = Vec::new();
    let mut at = 0usize;
    while at + 32 <= buf.len() {
        let word = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        let (relation, size) = (word(at), word(at + 4) as usize);
        if size < 32 || at + size > buf.len() {
            break;
        }
        if relation == 0 {
            let groups = u16::from_le_bytes([buf[at + 30], buf[at + 31]]) as usize;
            let logical = (0..groups)
                .map(|g| at + 32 + g * 16)
                .filter(|&o| o + 8 <= at + size)
                .map(|o| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap_or([0; 8])).count_ones())
                .sum::<u32>();
            cores.push(CoreRecord { class: buf[at + 9], logical: logical.max(1), smt: buf[at + 8] & LTP_PC_SMT != 0 });
        }
        at += size;
    }
    cores
}

/// The system's cores, or `None` if it does not say.
#[cfg(windows)]
fn system_cores() -> Option<Vec<CoreRecord>> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalProcessorInformationEx(relationship: i32, buffer: *mut u8, length: *mut u32) -> i32;
    }
    const RELATION_PROCESSOR_CORE: i32 = 0;
    let mut len = 0u32;
    // SAFETY: a null buffer asks for the size (the call fails and fills `len`).
    unsafe { GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, std::ptr::null_mut(), &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: the buffer is `len` bytes; the call writes at most that.
    if unsafe { GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, buf.as_mut_ptr(), &mut len) } == 0 {
        return None;
    }
    buf.truncate(len as usize);
    let cores = parse_cores(&buf);
    (!cores.is_empty()).then_some(cores)
}

#[cfg(not(windows))]
fn system_cores() -> Option<Vec<CoreRecord>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(pc: Topology) -> Vec<usize> {
        let b = Budget::of(&pc);
        Pool::ALL.iter().map(|&p| b.threads(p)).collect()
    }

    /// What the rule picks on the PCs testers have; `cargo test -p dilih-core
    /// cpu_budget -- --nocapture` prints it.
    #[test]
    fn the_rule_on_testers_pcs() {
        //                              list land wide views records under storage mapping wide prefetch
        let cases = [
            (Topology::of(4, 0, true), [2, 2, 2, 2, 2, 2, 2, 4, 8, 2]),
            (Topology::of(6, 0, true), [3, 3, 3, 3, 4, 4, 4, 6, 12, 3]),
            (Topology::of(8, 0, true), [4, 4, 4, 4, 6, 6, 6, 8, 16, 4]),
            (Topology::of(16, 0, true), [8, 6, 6, 6, 8, 8, 12, 8, 16, 4]),
            (Topology::of(6, 8, true), [3, 3, 3, 3, 4, 4, 8, 8, 16, 3]),
            (Topology::of(8, 0, false), [4, 4, 4, 4, 6, 6, 6, 4, 8, 4]),
        ];
        for (pc, want) in cases {
            let b = Budget::of(&pc);
            println!("{}: kept {} + {}; {}", pc.describe(), b.submit_cores, b.title_cores, b.pools());
            assert_eq!(sizes(pc), want, "{}", pc.describe());
        }
    }

    /// On the PC the sizes were tuned on (8 cores, 16 threads) the frame-path
    /// pools keep them: lists 4 (the launcher's), landing and refreshes 4
    /// (a quarter of the threads), views 4, records and bytes under 6.
    #[test]
    fn the_tuned_pc_keeps_its_frame_path_sizes() {
        let b = Budget::of(&Topology::of(8, 0, true));
        let today = [(Pool::List, 4), (Pool::Land, 4), (Pool::Wide, 4), (Pool::Views, 4), (Pool::Records, 6), (Pool::Under, 6)];
        for (pool, n) in today {
            assert_eq!(b.threads(pool), n, "{pool:?}");
        }
    }

    #[test]
    fn more_cores_never_give_fewer_threads() {
        for fast in 1..40 {
            for pool in Pool::ALL {
                let (a, b) = (Budget::of(&Topology::of(fast, 0, true)), Budget::of(&Topology::of(fast + 1, 0, true)));
                assert!(a.threads(pool) <= b.threads(pool), "{pool:?} at {fast}");
                assert!(a.threads(pool) >= 1);
            }
        }
    }

    #[test]
    fn frame_pools_fit_beside_what_is_kept() {
        // From 6 cores up, list translation and one helper pool fit in what the
        // title and the submitting thread leave, counting SMT twins.
        for fast in 6..=16 {
            let pc = Topology::of(fast, 0, true);
            let b = Budget::of(&pc);
            assert!(b.threads(Pool::List) <= 2 * b.spare, "{fast}");
            assert!(b.submit_cores + b.title_cores + b.spare <= fast);
        }
    }

    #[test]
    fn hybrid_frame_pools_count_only_the_fast_cores() {
        let hybrid = Budget::of(&Topology::of(6, 8, true));
        let plain = Budget::of(&Topology::of(6, 0, true));
        for pool in Pool::ALL.into_iter().filter(|p| p.kind() == Kind::Frame) {
            assert_eq!(hybrid.threads(pool), plain.threads(pool), "{pool:?}");
        }
        assert!(hybrid.threads(Pool::Storage) > plain.threads(Pool::Storage));
    }

    /// A buffer as the system writes it: one record per core.
    fn record(class: u8, smt: bool, mask: u64) -> Vec<u8> {
        let mut r = vec![0u8; 48];
        r[4..8].copy_from_slice(&48u32.to_le_bytes());
        r[8] = u8::from(smt);
        r[9] = class;
        r[30..32].copy_from_slice(&1u16.to_le_bytes());
        r[32..40].copy_from_slice(&mask.to_le_bytes());
        r
    }

    #[test]
    fn records_are_read_into_a_topology() {
        // 2 P-cores with two threads, 3 E-cores with one.
        let mut buf = Vec::new();
        buf.extend(record(1, true, 0b11));
        buf.extend(record(1, true, 0b1100));
        for i in 0..3 {
            buf.extend(record(0, false, 1 << (4 + i)));
        }
        let t = Topology::from_cores(&parse_cores(&buf)).unwrap();
        assert_eq!(t, Topology { fast_cores: 2, slow_cores: 3, logical: 7, smt: true });
        assert_eq!(t.describe(), "5 cores / 7 threads (2P + 3E, SMT)");
        // All of one class: no slow cores.
        let alike: Vec<u8> = (0..4).flat_map(|i| record(0, true, 0b11 << (2 * i))).collect();
        assert_eq!(Topology::from_cores(&parse_cores(&alike)), Some(Topology::of(4, 0, true)));
        // A cut record ends the walk.
        assert!(parse_cores(&buf[..40]).is_empty());
        assert_eq!(Topology::from_cores(&[]), None);
    }

    #[test]
    fn only_intel_hybrids_count_as_hybrid() {
        let (intel, amd) = (b"GenuineIntel", b"AuthenticAMD");
        assert!(intel_hybrid_of(&Topology::of(6, 8, true), intel));
        assert!(intel_hybrid_of(&Topology::of(8, 16, false), intel));
        // One class of core: not hybrid, whoever made it.
        assert!(!intel_hybrid_of(&Topology::of(8, 0, true), intel));
        assert!(!intel_hybrid_of(&Topology::of(8, 0, true), amd));
        // Two classes, but not Intel (Zen 5 + Zen 5c): left alone.
        assert!(!intel_hybrid_of(&Topology::of(4, 8, true), amd));
        println!("vendor {}, intel hybrid: {}", String::from_utf8_lossy(&vendor()), intel_hybrid());
        assert_ne!(vendor(), [0; 12]);
    }

    #[test]
    fn this_pc_is_read() {
        let pc = Topology::detect();
        assert!(pc.fast_cores >= 1 && pc.logical >= pc.cores());
        println!("{}", pc.describe());
        println!("{}", line());
    }

    #[test]
    fn off_keeps_todays_size() {
        // (The switch is not set in tests.)
        if !auto() {
            assert_eq!(pick(Pool::List, 8), 8);
            assert_eq!(pick(Pool::Storage, 16), 16);
        }
    }
}
