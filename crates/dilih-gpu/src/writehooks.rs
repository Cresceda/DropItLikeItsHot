//! (`DILIH_WRITE_HOOKS=<entry>[:<dst>:<len>],...`, off unless set) Engine functions that write
//! title memory, hooked at their entry (`dilih-hle/src/writehook.rs`), so their writes are known
//! from the call rather than found by a fault or a write-watch ask. `crate::writersample`
//! (`DILIH_WRITER_SAMPLE=1`) names the candidates.
//!
//! An entry is the function's address at the preferred base (`0x14...`) or its offset in the
//! image, then where its destination and length are at the entry: `rcx`, `rdx`, `r8` or `r9`
//! (the first four arguments), the length also a number of bytes. At most 16.
//!
//! - `<entry>` alone LEARNS: nothing is marked or opened; every guard or probe fault on the thread
//!   while the call runs is set against its four argument registers: which of them lies at most
//!   16 MiB below the address written (the destination), with the largest offset seen, and which
//!   pair (destination, length) holds it. Line "write hooks".
//! - `<entry>:<dst>:<len>` MARKS: at the entry the guarded blocks of `[dst, dst + len)` are opened
//!   at once (`watch::open_for_title`: noted written as the first fault would, no fault); with
//!   `DILIH_KNOWN_WRITES` the range is in flight for the ledger until the return, and marked
//!   written then (`knownwrites::hooked`). Faults on the thread during the call are counted
//!   inside and outside the range (outside: the function writes more than the range says).
//!
//! Correctness: opening blocks before the write is safe whatever the hooks cover (a block guarded
//! again before the write faults as before). A page may leave the tracking only through the
//! ledger: with `DILIH_KNOWN_WRITES=verify` the old tracking decides and every write found on a
//! hook-written page without a mark since the take is counted as MISSED (a writer not hooked);
//! that must stay 0 before `DILIH_KNOWN_WRITES=1` may spare such pages (in the graphics heap too,
//! which the ledger never spares otherwise). Pages shown at more than one address stay tracked.
//!
//! Cost: every call goes through a thunk and back through a stub (some tens of ns), plus our
//! work; a function called 100,000 times a frame costs milliseconds. Not measured in a game yet.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const PREFERRED: usize = 0x1_4000_0000;
/// Hooks at most.
pub const MOST: usize = 16;
const REGS: [&str; 4] = ["rcx", "rdx", "r8", "r9"];
/// A range longer than this is not believed (a wrong register).
const LONGEST: u64 = 256 << 20;
/// How far below a written address a learned destination may lie.
const NEAR: u64 = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Len {
    /// The argument register of that number.
    Reg(u8),
    Bytes(u64),
}

/// One entry of `DILIH_WRITE_HOOKS`: the function's offset in the image; the destination's
/// argument register and the length (`None`: learn).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spec {
    pub rva: usize,
    pub mark: Option<(u8, Len)>,
}

fn reg(name: &str) -> Option<u8> {
    REGS.iter().position(|&r| r == name).map(|r| r as u8)
}

fn number(text: &str) -> Option<u64> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

/// Parses `DILIH_WRITE_HOOKS`.
pub fn parse(text: &str) -> Result<Vec<Spec>, String> {
    let mut out = Vec::new();
    for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let parts: Vec<&str> = item.split(':').map(str::trim).collect();
        let at = number(parts[0]).ok_or_else(|| format!("{item}: not an address"))? as usize;
        let rva = if at >= PREFERRED { at - PREFERRED } else { at };
        let mark = match parts[1..] {
            [] => None,
            [dst, len] => {
                let dst = reg(dst).ok_or_else(|| format!("{item}: the destination must be rcx, rdx, r8 or r9"))?;
                let len = match reg(len) {
                    Some(r) if r != dst => Len::Reg(r),
                    Some(_) => return Err(format!("{item}: the length in the destination's register")),
                    None => Len::Bytes(number(len).filter(|&n| n > 0 && n <= LONGEST).ok_or_else(|| format!("{item}: the length must be rcx, rdx, r8, r9 or bytes"))?),
                };
                Some((dst, len))
            }
            _ => return Err(format!("{item}: <entry> or <entry>:<dst>:<len>")),
        };
        out.push(Spec { rva, mark });
    }
    if out.len() > MOST {
        return Err(format!("{} hooks, {MOST} at most", out.len()));
    }
    Ok(out)
}

/// The hooks asked for (said once if the switch does not parse: none then).
pub fn specs() -> &'static [Spec] {
    static S: OnceLock<Vec<Spec>> = OnceLock::new();
    S.get_or_init(|| {
        let Ok(text) = std::env::var("DILIH_WRITE_HOOKS") else { return Vec::new() };
        parse(&text).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "DILIH_WRITE_HOOKS not understood: no hooks");
            Vec::new()
        })
    })
}

/// `DILIH_WRITE_HOOKS` names a hook.
pub fn on() -> bool {
    !specs().is_empty()
}

/// Whether any hook was installed (the fault handler looks only then).
static LIVE: AtomicBool = AtomicBool::new(false);

/// Per hook, since the start.
struct Stats {
    installed: AtomicBool,
    calls: AtomicU64,
    bytes: AtomicU64,
    /// Calls whose range had guarded blocks, blocks opened.
    opening: AtomicU64,
    opened: AtomicU64,
    /// Calls whose range was not believed.
    bad: AtomicU64,
    /// Faults on the thread while a call ran: all, inside its range, outside.
    faults: AtomicU64,
    inside: AtomicU64,
    outside: AtomicU64,
    /// (Learn) per register: faults at most [`NEAR`] above it, the largest offset; per pair
    /// (destination, length): faults inside.
    near: [AtomicU64; 4],
    reach: [AtomicU64; 4],
    pair: [[AtomicU64; 4]; 4],
}

impl Stats {
    const fn new() -> Stats {
        Stats {
            installed: AtomicBool::new(false),
            calls: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            opening: AtomicU64::new(0),
            opened: AtomicU64::new(0),
            bad: AtomicU64::new(0),
            faults: AtomicU64::new(0),
            inside: AtomicU64::new(0),
            outside: AtomicU64::new(0),
            near: [const { AtomicU64::new(0) }; 4],
            reach: [const { AtomicU64::new(0) }; 4],
            pair: [const { [const { AtomicU64::new(0) }; 4] }; 4],
        }
    }
}

static STATS: [Stats; MOST] = [const { Stats::new() }; MOST];

/// The hle side: hook `hook` was installed (or not).
pub fn installed(hook: usize, ok: bool) {
    if let Some(s) = STATS.get(hook) {
        s.installed.store(ok, Relaxed);
        if ok {
            LIVE.store(true, Relaxed);
        }
    }
}

struct Call {
    hook: usize,
    args: [u64; 4],
    /// The range marked: start, length (0: none).
    range: (usize, usize),
}

thread_local! {
    static CALLS: RefCell<Vec<Call>> = const { RefCell::new(Vec::new()) };
}

/// The range `spec` names in `args`, if believable.
fn range_of(spec: &Spec, args: &[u64; 4]) -> Option<(usize, usize)> {
    let (dst, len) = spec.mark?;
    let at = args[usize::from(dst)];
    let len = match len {
        Len::Reg(r) => args[usize::from(r)],
        Len::Bytes(n) => n,
    };
    (at >= 0x1_0000 && at >> 47 == 0 && len <= LONGEST && at.checked_add(len).is_some_and(|e| e >> 47 == 0)).then_some((at as usize, len as usize))
}

/// The hle side, at a hooked entry, before the function runs: its first four arguments.
pub fn entered(hook: usize, args: [u64; 4]) {
    let range = specs().get(hook).and_then(|s| s.mark.map(|_| range_of(s, &args)));
    let range = match range {
        Some(Some(r)) => r,
        Some(None) => {
            STATS[hook].bad.fetch_add(1, Relaxed);
            (0, 0)
        }
        None => (0, 0),
    };
    CALLS.with(|c| c.borrow_mut().push(Call { hook, args, range }));
    let s = &STATS[hook];
    s.calls.fetch_add(1, Relaxed);
    let (at, len) = range;
    if len == 0 {
        return;
    }
    s.bytes.fetch_add(len as u64, Relaxed);
    let opened = crate::watch::open_for_title(at, len);
    if opened != 0 {
        s.opening.fetch_add(1, Relaxed);
        s.opened.fetch_add(opened as u64, Relaxed);
    }
    crate::knownwrites::landing(at, len);
}

/// The hle side, when the hooked function returned.
pub fn returned() {
    let Some(call) = CALLS.with(|c| c.borrow_mut().pop()) else { return };
    let (at, len) = call.range;
    if len != 0 {
        crate::knownwrites::hooked(at, len);
    }
}

/// The fault handler: a write fault at `at` (`probe`: on a page a lock-meter probe armed). Never
/// waits, never allocates.
pub(crate) fn fault(at: usize, probe: bool) {
    if !LIVE.load(Relaxed) || !(probe || crate::watch::guarded_block(at / crate::watch::PAGE)) {
        return;
    }
    let _ = CALLS.try_with(|c| {
        let Ok(c) = c.try_borrow() else { return };
        if let Some(call) = c.last() {
            tally(&STATS[call.hook], call, at as u64);
        }
    });
}

fn tally(s: &Stats, call: &Call, at: u64) {
    s.faults.fetch_add(1, Relaxed);
    let (start, len) = (call.range.0 as u64, call.range.1 as u64);
    if len != 0 {
        let side = if at >= start && at - start < len { &s.inside } else { &s.outside };
        side.fetch_add(1, Relaxed);
        return;
    }
    for (d, &base) in call.args.iter().enumerate() {
        if at < base || at - base >= NEAR {
            continue;
        }
        s.near[d].fetch_add(1, Relaxed);
        s.reach[d].fetch_max(at - base, Relaxed);
        for (l, &n) in call.args.iter().enumerate() {
            if l != d && n <= LONGEST && at - base < n {
                s.pair[d][l].fetch_add(1, Relaxed);
            }
        }
    }
}

/// Every 10 s (`crate::writersample::start`): each hook's counts, and the ledger's over the pages
/// hooks wrote.
pub(crate) fn line() {
    if !on() {
        return;
    }
    let pct = |n: u64, of: u64| n as f64 * 100.0 / of.max(1) as f64;
    let hooks: Vec<String> = specs()
        .iter()
        .zip(&STATS)
        .map(|(spec, s)| {
            let name = format!("{:#x}", spec.rva + PREFERRED);
            if !s.installed.load(Relaxed) {
                return format!("{name}: NOT installed");
            }
            let faults = s.faults.load(Relaxed);
            let calls = s.calls.load(Relaxed);
            match spec.mark {
                Some((dst, len)) => format!(
                    "{name} marks [{}, +{}): calls {calls}, MB {:.1}, ranges not believed {}, calls that opened guarded blocks {} ({} blocks), faults during its calls inside the range {} / OUTSIDE {}",
                    REGS[usize::from(dst)],
                    match len {
                        Len::Reg(r) => REGS[usize::from(r)].to_string(),
                        Len::Bytes(n) => n.to_string(),
                    },
                    s.bytes.load(Relaxed) as f64 / 1e6,
                    s.bad.load(Relaxed),
                    s.opening.load(Relaxed),
                    s.opened.load(Relaxed),
                    s.inside.load(Relaxed),
                    s.outside.load(Relaxed),
                ),
                None => {
                    let dsts: Vec<String> = (0..4)
                        .map(|d| format!("{} {:.0}% (reach {:#x})", REGS[d], pct(s.near[d].load(Relaxed), faults), s.reach[d].load(Relaxed)))
                        .collect();
                    let mut pairs: Vec<(u64, usize, usize)> =
                        (0..4).flat_map(|d| (0..4).map(move |l| (d, l))).map(|(d, l)| (s.pair[d][l].load(Relaxed), d, l)).filter(|p| p.0 != 0).collect();
                    pairs.sort_unstable_by_key(|p| std::cmp::Reverse(p.0));
                    let pairs: Vec<String> = pairs.iter().take(3).map(|&(n, d, l)| format!("{}:{} {:.0}%", REGS[d], REGS[l], pct(n, faults))).collect();
                    format!(
                        "{name} LEARNS: calls {calls}, faults during its calls {faults}; destination at most 16 MiB below the write: {}; (destination, length) holding it: {}",
                        dsts.join(", "),
                        if pairs.is_empty() { "none".to_string() } else { pairs.join(", ") }
                    )
                }
            }
        })
        .collect();
    let [looked, written, marked, missed] = crate::knownwrites::hook_counts();
    tracing::info!(
        "write hooks (DILIH_WRITE_HOOKS): {}. Pages hooks wrote, in refreshes since the start (DILIH_KNOWN_WRITES={}): looked at {looked}, found written {written}, of them marked since the take {marked}, MISSED {missed} (writes no hook announced: must stay 0 before these pages may leave the tracking with DILIH_KNOWN_WRITES=1)",
        hooks.join(" | "),
        std::env::var("DILIH_KNOWN_WRITES").unwrap_or_else(|_| "unset: not counted".into())
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_parsed() {
        let s = parse("0x141234560, 0x1000:rcx:r8, 0x142000000:rdx:0x40,").unwrap();
        assert_eq!(
            s,
            [
                Spec { rva: 0x1234560, mark: None },
                Spec { rva: 0x1000, mark: Some((0, Len::Reg(2))) },
                Spec { rva: 0x200_0000, mark: Some((1, Len::Bytes(0x40))) },
            ]
        );
        assert!(parse("0x1000:rax:r8").is_err());
        assert!(parse("0x1000:rcx:rcx").is_err());
        assert!(parse("0x1000:rcx").is_err());
        assert!(parse("0x1000:rcx:0").is_err());
        assert!(parse("nope").is_err());
        assert!(parse(&vec!["0x1000"; MOST + 1].join(",")).is_err());
        assert_eq!(parse("").unwrap(), []);
    }

    #[test]
    fn a_range_is_believed_only_in_reason() {
        let spec = Spec { rva: 0, mark: Some((0, Len::Reg(2))) };
        assert_eq!(range_of(&spec, &[0x2_0000_0000, 0, 0x100, 0]), Some((0x2_0000_0000, 0x100)));
        assert_eq!(range_of(&spec, &[0x10, 0, 0x100, 0]), None, "not an address");
        assert_eq!(range_of(&spec, &[0x2_0000_0000, 0, LONGEST + 1, 0]), None, "too long");
        assert_eq!(range_of(&Spec { rva: 0, mark: None }, &[0x2_0000_0000, 0, 0x100, 0]), None);
    }

    /// Learning: a fault 0x80 above rdx, with r8 = 0x100, counts for rdx and the pair rdx:r8.
    #[test]
    fn faults_teach_the_destination_and_the_length() {
        let s = Stats::new();
        let call = Call { hook: 0, args: [7, 0x2_0000_0000, 0x100, 0x2_0000_0040], range: (0, 0) };
        tally(&s, &call, 0x2_0000_0080);
        assert_eq!(s.faults.load(Relaxed), 1);
        assert_eq!(s.near.each_ref().map(|n| n.load(Relaxed)), [0, 1, 0, 1]);
        assert_eq!(s.reach[1].load(Relaxed), 0x80);
        assert_eq!(s.pair[1][2].load(Relaxed), 1);
        assert_eq!(s.pair[3][2].load(Relaxed), 1, "0x40 above r9, inside r8 bytes too");
        assert_eq!(s.pair[1][0].load(Relaxed), 0, "7 bytes do not reach");
        // Marking: inside and outside its range.
        let call = Call { hook: 0, args: [0; 4], range: (0x3_0000_0000, 0x1000) };
        tally(&s, &call, 0x3_0000_0fff);
        tally(&s, &call, 0x3_0000_1000);
        assert_eq!((s.inside.load(Relaxed), s.outside.load(Relaxed)), (1, 1));
    }
}
