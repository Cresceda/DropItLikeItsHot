//! The irradiance cache's cell lifecycle and the exposure, watched (`DILIH_ICACHE_TRACE=1`, live;
//! off), and the cache's passes fenced by UAV barriers (`DILIH_ICACHE_BARRIER=1`, live; off).
//!
//! The interior daylight flip (a still room going from flat to sunlit for 0.7-2.6 s, a slow decay,
//! then a hard cut). The title's console code (decompiled 2026-12-05): every pass that activates
//! a cache cell writes 64 into the cell's counter (`CS_LightMixer_ActivateIrradianceCache`,
//! `CS_IrradianceCache_GatherVBuffer*`, every `CS_ScreenProbes_TraceRays_*`,
//! `CS_ScreenProbes_Activate*`, `CS_TraceShadowRays_FullAdaptive`);
//! `CS_IrradianceCache_UpdateActivation` writes last frame's counter (another volume, scrolled)
//! less one; `CS_IrradianceCache_RegisterAllocationRequests` frees a cell whose counter is 0 (its
//! table entry -1: the hard cut). A cell lives 64 frames after its last activation: 2.6 s at
//! 25 fps, the longest lit stretch measured. So the room's cell is not activated every frame
//! here as it is on the console: a pass dropped, run in another order, writing a host copy the
//! next frame does not read, or reading a stale input. The trace says which.
//!
//! With the trace on, one line per frame (target `dilih_gpu::icache`):
//! - per role: dispatches run of those recorded, dropped (pipeline being made, or other), the
//!   groups of the direct ones, the indirect ones;
//! - `missing`: roles that ran the frame before and not in this one;
//! - `order`: the roles as recorded, a letter each ([`LETTERS`]);
//! - read-backs that landed in title memory this frame, and how many frames after their copy was
//!   recorded (the exposure meter's 5x1 and 1x1 targets are the title's only ones);
//! - the counter volume `UpdateActivation` read last (its SRV `t373`, else its first), as title
//!   memory holds it (what came back from the card; with `DILIH_WC_NO_BACK` a volume of 1 MiB or
//!   more never does, then it stays `unchanged`): cells not 0, cells at the largest value (64:
//!   activated in the frame that wrote it), cells changed since the last look.
//!
//! Lines as they happen: a view of the chain at a title range and host copy not seen before
//! (the mapping, once per register and range); `split` where one title range is shown through
//! two host copies in one frame (writes to one are not read in the other until they went through
//! title memory) and `copy made anew` where it moves to another copy in a later frame (what the
//! card held there is lost: counters back to what title memory had).
//!
//! Once a second: per frame, each role's runs; frames in which a role that ran the frame before
//! was missing; drops; the read-backs' delay; splits and copies made anew; and with
//! `DILIH_PSO_PROF=1` (whose stamps it reads) the card's order: frames whose `UpdateActivation`
//! ran after an activating pass of its own frame (that activation is overwritten: lost), and
//! activating runs after their frame's `RegisterAllocationRequests` (a frame late), with one such
//! frame's order as an example.
//!
//! `DILIH_ICACHE_BARRIER=1`: a UAV barrier before and after every dispatch of the cache's passes
//! (not the exposure's), so that the counter writes of one are done before the next reads them
//! within a list (`crate::draw`). A dozen or two barriers a frame.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use crate::live::Switch;
use crate::object::This;

/// What a program does in the cache's lifecycle or the exposure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Role {
    None = 0,
    /// `CS_IrradianceCache_ClearActivation`: every counter 0, every cell freed.
    Clear = 1,
    /// `CS_IrradianceCache_UpdateActivation`: last frame's counter less one.
    Update = 2,
    /// `CS_IrradianceCache_RegisterAllocationRequests`: frees cells at 0.
    Register = 3,
    /// `CS_IrradianceCache_Schedule`.
    Schedule = 4,
    /// `CS_IrradianceCache_UpdateVirtualTable`.
    Table = 5,
    /// `CS_IrradianceCache_GatherVBuffer*` (activates).
    Gather = 6,
    /// `CS_ScreenProbes_TraceRays_*` (activates).
    ProbeTrace = 7,
    /// `CS_ScreenProbes_ActivateRays`, `_ActivateProbes*` (activate).
    ProbeActivate = 8,
    /// `CS_LightMixer_ActivateIrradianceCache` (activates).
    MixerActivate = 9,
    /// `CS_TraceShadowRays_FullAdaptive*` (activates).
    ShadowRays = 10,
    /// `CS_IrradianceCache_RegisterShadowTraceRequests` (untraced cells read sunlit).
    ShadowRequests = 11,
    /// `CS_IrradianceCache_ShadowTrace*`.
    ShadowTrace = 12,
    /// `CS_IrradianceCache_Shade`, `_ShadeSecondary`.
    Shade = 13,
    /// `PS_ResetExposure`: the exposure set at once.
    ResetExposure = 14,
    /// `PS_CalculateExposure`.
    Exposure = 15,
}

const ROLES: usize = 16;
const NAMES: [&str; ROLES] = [
    "",
    "clear",
    "update",
    "register",
    "schedule",
    "vtable",
    "gather",
    "probe-trace",
    "probe-activate",
    "mixer-activate",
    "shadow-rays",
    "shadow-requests",
    "shadow-trace",
    "shade",
    "reset-exposure",
    "exposure",
];
/// A letter each, for the order: Clear Update Register Schedule Vtable Gather Trace(probe)
/// Probe-activate Mixer shadow-raYs shadow-reQuests shadoW-trace sHade Reset-exposure(E)
/// exposure(e).
const LETTERS: &[u8; ROLES] = b"-CURSVGTPMYQWHEe";

impl Role {
    /// Writes 64 into cells' counters.
    pub(crate) fn activates(self) -> bool {
        matches!(self, Role::Gather | Role::ProbeTrace | Role::ProbeActivate | Role::MixerActivate | Role::ShadowRays)
    }

    /// One of the cache's passes (not the exposure's).
    fn cache(self) -> bool {
        !matches!(self, Role::None | Role::ResetExposure | Role::Exposure)
    }
}

/// The role of the program named `name` (as its container carries it).
pub(crate) fn role_of(name: &str) -> Role {
    let n = crate::cullwatch::bare(name);
    if let Some(r) = n.strip_prefix("CS_IrradianceCache_") {
        return match r {
            "ClearActivation" => Role::Clear,
            "UpdateActivation" => Role::Update,
            "RegisterAllocationRequests" => Role::Register,
            "Schedule" => Role::Schedule,
            "UpdateVirtualTable" => Role::Table,
            "RegisterShadowTraceRequests" => Role::ShadowRequests,
            "Shade" | "ShadeSecondary" => Role::Shade,
            _ if r.starts_with("GatherVBuffer") => Role::Gather,
            _ if r.starts_with("ShadowTrace") => Role::ShadowTrace,
            _ => Role::None,
        };
    }
    if n.starts_with("CS_ScreenProbes_TraceRays") {
        Role::ProbeTrace
    } else if n == "CS_ScreenProbes_ActivateRays" || n.starts_with("CS_ScreenProbes_ActivateProbes") {
        Role::ProbeActivate
    } else if n == "CS_LightMixer_ActivateIrradianceCache" {
        Role::MixerActivate
    } else if n.starts_with("CS_TraceShadowRays_FullAdaptive") {
        Role::ShadowRays
    } else if n == "PS_ResetExposure" {
        Role::ResetExposure
    } else if n == "PS_CalculateExposure" {
        Role::Exposure
    } else {
        Role::None
    }
}

static TRACE: Switch = Switch::new("DILIH_ICACHE_TRACE", crate::live::one);
static BARRIER: Switch = Switch::new("DILIH_ICACHE_BARRIER", crate::live::one);

/// `DILIH_ICACHE_TRACE=1`.
pub(crate) fn on() -> bool {
    TRACE.on()
}

/// (`DILIH_ICACHE_BARRIER=1`) Whether a dispatch of `role` is fenced by UAV barriers.
pub(crate) fn barrier(role: Role) -> bool {
    role.cache() && BARRIER.on()
}

/// A buffer view a dispatch of the chain reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ViewNote {
    pub write: bool,
    /// Its shader register (`t`/`u` number, as the decompiled listings name them).
    pub register: u32,
    /// The title memory it shows (a root view: its address, 0 bytes).
    pub address: u64,
    pub len: u64,
    /// The host copy's number (`crate::shadow::Shadow::id`).
    pub copy: Option<u64>,
    /// Bytes an element (0: unknown).
    pub element: u64,
}

#[derive(Default)]
struct Frame {
    seen: [u32; ROLES],
    ran: [u32; ROLES],
    making: [u32; ROLES],
    other: [u32; ROLES],
    indirect: [u32; ROLES],
    groups: [u64; ROLES],
    order: Vec<u8>,
    backs: Vec<u64>,
}

#[derive(Default)]
struct Second {
    frames: u64,
    ran: [u64; ROLES],
    missing: [u64; ROLES],
    dropped: [u64; ROLES],
    /// Read-backs landed 0, 1, 2, 3 or more frames after recorded.
    latency: [u64; 4],
    splits: u64,
    remade: u64,
}

#[derive(Default)]
struct Trace {
    frame: u64,
    now: Frame,
    /// Runs per role in the frame before.
    before: [u32; ROLES],
    /// The counter volume `UpdateActivation` read last: address, bytes, bytes an element.
    counters: Option<(u64, u64, u64)>,
    /// What it held at the last look.
    last_counters: Vec<u8>,
    /// Title range (address, bytes) -> (copy, frame, role, write, register) of the last view of it.
    homes: HashMap<(u64, u64), (u64, u64, Role, bool, u32)>,
    /// (role, write, register, address, copy) told already.
    told: HashSet<(Role, bool, u32, u64, Option<u64>)>,
    /// Read-backs recorded: title destination -> frame.
    backs: HashMap<usize, u64>,
    /// (`DILIH_PSO_PROF`) The card's stamps of the chain's runs: role, frame recorded, ticks.
    stamps: Vec<(Role, u64, u64)>,
    second: Second,
}

static STATE: Mutex<Option<Trace>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Trace) -> R) -> R {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let t = state.get_or_insert_with(Trace::default);
    let frame = crate::frame::current();
    if t.frame != frame {
        t.roll(frame);
    }
    f(t)
}

/// Of a counter volume's bytes, `element` bytes a cell (the first 8 read): cells not 0, cells at
/// the largest value, the largest value.
fn census(bytes: &[u8], element: usize) -> (u64, u64, u64) {
    let element = if element == 0 { 4 } else { element };
    let value = |c: &[u8]| c.iter().take(8).rev().fold(0u64, |v, &b| (v << 8) | u64::from(b));
    let max = bytes.chunks_exact(element).map(value).max().unwrap_or(0);
    let (mut alive, mut at_max) = (0, 0);
    for c in bytes.chunks_exact(element) {
        let v = value(c);
        alive += u64::from(v != 0);
        at_max += u64::from(v == max && max != 0);
    }
    (alive, at_max, max)
}

/// Cells (of `element` bytes) that differ between two looks of the same length.
fn changed_cells(a: &[u8], b: &[u8], element: usize) -> u64 {
    let element = element.max(1);
    a.chunks(element).zip(b.chunks(element)).filter(|(x, y)| x != y).count() as u64
}

impl Trace {
    /// The frame `self.frame` is over: its line, and `frame` begins.
    fn roll(&mut self, frame: u64) {
        let now = std::mem::take(&mut self.now);
        let busy = now.seen.iter().any(|&n| n > 0) || !now.backs.is_empty();
        if busy {
            self.second.frames += 1;
            let mut parts = Vec::new();
            for i in 1..ROLES {
                self.second.ran[i] += u64::from(now.ran[i]);
                self.second.dropped[i] += u64::from(now.making[i] + now.other[i]);
                if now.seen[i] == 0 {
                    continue;
                }
                let mut p = format!("{} {}/{}", NAMES[i], now.ran[i], now.seen[i]);
                if now.making[i] + now.other[i] > 0 {
                    p += &format!(" (dropped {} being made, {} other)", now.making[i], now.other[i]);
                }
                if now.groups[i] > 0 {
                    p += &format!(" {} groups", now.groups[i]);
                }
                if now.indirect[i] > 0 {
                    p += &format!(" {} indirect", now.indirect[i]);
                }
                parts.push(p);
            }
            let missing: Vec<usize> = (1..ROLES).filter(|&i| self.before[i] > 0 && now.ran[i] == 0).collect();
            for &i in &missing {
                self.second.missing[i] += 1;
            }
            let missing: Vec<&str> = missing.into_iter().map(|i| NAMES[i]).collect();
            let counters = self.look_at_counters();
            tracing::info!(
                target: "dilih_gpu::icache",
                "icache trace frame {}: {}; missing: {}; order: {}; read-backs landed after {:?} frames; {}",
                self.frame,
                parts.join(", "),
                if missing.is_empty() { "none".to_owned() } else { missing.join(" ") },
                String::from_utf8_lossy(&now.order),
                now.backs,
                counters,
            );
            self.before = now.ran;
        }
        self.frame = frame;
    }

    /// The counter volume as title memory holds it, in words.
    fn look_at_counters(&mut self) -> String {
        /// The most read a look.
        const MOST: u64 = 8 << 20;
        let Some((address, len, element)) = self.counters else {
            return "counters: no update seen yet".to_owned();
        };
        if len == 0 || len > MOST || !crate::safecopy::on() {
            return format!("counters at {address:#x}+{len:#x}: not read");
        }
        let mut now = vec![0u8; len as usize];
        // SAFETY: our buffer of `len` bytes; the source is title memory (a fault fails the copy).
        if !unsafe { crate::safecopy::copy(now.as_mut_ptr(), address as *const u8, now.len()) } {
            return format!("counters at {address:#x}+{len:#x}: not readable");
        }
        let (alive, at_max, max) = census(&now, element as usize);
        let changed = if self.last_counters.len() == now.len() {
            format!("{} cells changed", changed_cells(&self.last_counters, &now, element as usize))
        } else {
            "first look".to_owned()
        };
        self.last_counters = now;
        format!("counters at {address:#x}+{len:#x} (title memory, {element} B a cell): {alive} not 0, {at_max} at the largest value {max}, {changed}")
    }

    fn views(&mut self, role: Role, notes: &[ViewNote]) {
        const TOLD_MOST: usize = 512;
        for n in notes {
            if self.told.len() < TOLD_MOST && self.told.insert((role, n.write, n.register, n.address, n.copy)) {
                tracing::info!(
                    target: "dilih_gpu::icache",
                    "icache trace: {} {}{} shows title {:#x}+{:#x} ({} B a cell) in host copy {}",
                    NAMES[role as usize],
                    if n.write { 'u' } else { 't' },
                    n.register,
                    n.address,
                    n.len,
                    n.element,
                    n.copy.map_or("none".to_owned(), |c| format!("#{c}")),
                );
            }
            let Some(copy) = n.copy else { continue };
            if let Some(&(was, frame, r, w, reg)) = self.homes.get(&(n.address, n.len))
                && was != copy
            {
                /// Lines a second, of either kind (all are counted).
                const TOLD_A_SECOND: u64 = 8;
                let split = frame == self.frame;
                let told = self.second.splits + self.second.remade;
                if split {
                    self.second.splits += 1;
                } else {
                    self.second.remade += 1;
                }
                if told < TOLD_A_SECOND {
                    tracing::warn!(
                        target: "dilih_gpu::icache",
                        "icache trace: title {:#x}+{:#x} {} host copy #{was} ({} {}{}, frame {frame}) {} #{copy} ({} {}{}, frame {})",
                        n.address,
                        n.len,
                        if split { "split between" } else { "moved from" },
                        NAMES[r as usize],
                        if w { 'u' } else { 't' },
                        reg,
                        if split { "and" } else { "to a copy made anew," },
                        NAMES[role as usize],
                        if n.write { 'u' } else { 't' },
                        n.register,
                        self.frame,
                    );
                }
            }
            if self.homes.len() > 4096 {
                self.homes.clear();
            }
            self.homes.insert((n.address, n.len), (copy, self.frame, role, n.write, n.register));
        }
        if role == Role::Update {
            let srv = |n: &&ViewNote| !n.write && n.len > 0;
            if let Some(n) = notes.iter().filter(srv).find(|n| n.register == 373).or_else(|| notes.iter().find(srv)) {
                self.counters = Some((n.address, n.len, n.element));
            }
        }
    }
}

/// A dispatch of the chain being recorded ([`watch`]); dropped unless [`Watched::ran`].
pub(crate) struct Watched {
    role: Role,
    pipeline: usize,
    done: bool,
}

/// A dispatch of the title's pipeline `pipeline` is being recorded (`indirect`: by
/// `ExecuteIndirect`): watched if it is of the chain and the trace is on.
pub(crate) fn watch(pipeline: usize, indirect: bool) -> Option<Watched> {
    let role = crate::pipeline::icache_role(pipeline as This);
    if role == Role::None || !on() {
        return None;
    }
    with(|t| {
        let i = role as usize;
        t.now.seen[i] += 1;
        t.now.indirect[i] += u32::from(indirect);
        if t.now.order.len() < 96 && t.now.order.last() != Some(&LETTERS[i]) {
            t.now.order.push(LETTERS[i]);
        }
    });
    Some(Watched { role, pipeline, done: false })
}

impl Watched {
    /// It was recorded: `groups` of a direct one, and the views it was bound with.
    pub(crate) fn ran(mut self, groups: Option<[u32; 3]>, views: &[ViewNote]) {
        self.done = true;
        let role = self.role;
        with(|t| {
            t.now.ran[role as usize] += 1;
            t.now.groups[role as usize] += groups.map_or(0, |[x, y, z]| u64::from(x) * u64::from(y) * u64::from(z));
            t.views(role, views);
        });
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let making = crate::pipeline::being_made(self.pipeline as This);
        let i = self.role as usize;
        with(|t| {
            if making {
                t.now.making[i] += 1;
            } else {
                t.now.other[i] += 1;
            }
        });
    }
}

/// A draw of the title's pipeline `pipeline` is being recorded: counted if it is the exposure's.
pub(crate) fn drawn(pipeline: usize) {
    if !on() {
        return;
    }
    let role = crate::pipeline::icache_role(pipeline as This);
    if matches!(role, Role::ResetExposure | Role::Exposure) {
        let i = role as usize;
        with(|t| {
            t.now.seen[i] += 1;
            t.now.ran[i] += 1;
            if t.now.order.len() < 96 && t.now.order.last() != Some(&LETTERS[i]) {
                t.now.order.push(LETTERS[i]);
            }
        });
    }
}

/// A read-back into title memory at `at` was recorded.
pub(crate) fn back_recorded(at: usize) {
    if on() {
        with(|t| {
            if t.backs.len() > 4096 {
                t.backs.clear();
            }
            let frame = t.frame;
            t.backs.insert(at, frame);
        });
    }
}

/// The read-back into `at` landed in title memory.
pub(crate) fn back_landed(at: usize) {
    if on() {
        with(|t| {
            if let Some(f) = t.backs.remove(&at) {
                let late = t.frame.saturating_sub(f);
                t.now.backs.push(late);
                t.second.latency[late.min(3) as usize] += 1;
            }
        });
    }
}

/// (`DILIH_PSO_PROF`) The card's start stamps of runs of the chain: role, frame recorded, ticks.
pub(crate) fn stamps(runs: impl Iterator<Item = (Role, u64, u64)>) {
    const MOST: usize = 50_000;
    with(|t| {
        t.stamps.extend(runs.filter(|r| r.2 != 0));
        if t.stamps.len() > MOST {
            t.stamps.drain(..MOST / 2);
        }
    });
}

/// The card's order of frames' runs: frames with an update, those with an activating run before
/// it, such runs, activating runs after their frame's register, and one frame's order (letters)
/// with an early activation.
#[derive(Debug, Default, PartialEq)]
struct Order {
    frames: u64,
    early_frames: u64,
    early: u64,
    late: u64,
    example: Option<(u64, String)>,
}

fn order(stamps: &[(Role, u64, u64)]) -> Order {
    let mut by_frame: BTreeMap<u64, Vec<(u64, Role)>> = BTreeMap::new();
    for &(role, frame, ticks) in stamps {
        by_frame.entry(frame).or_default().push((ticks, role));
    }
    let mut o = Order::default();
    for (frame, mut runs) in by_frame {
        runs.sort_unstable_by_key(|r| r.0);
        let first = |role: Role| runs.iter().find(|r| r.1 == role).map(|r| r.0);
        let Some(update) = first(Role::Update) else { continue };
        o.frames += 1;
        let early = runs.iter().filter(|r| r.1.activates() && r.0 < update).count() as u64;
        if let Some(register) = first(Role::Register) {
            o.late += runs.iter().filter(|r| r.1.activates() && r.0 > register).count() as u64;
        }
        if early > 0 {
            o.early_frames += 1;
            o.early += early;
            if o.example.is_none() {
                let letters: Vec<u8> = runs.iter().map(|r| LETTERS[r.1 as usize]).collect();
                o.example = Some((frame, String::from_utf8_lossy(&letters).into_owned()));
            }
        }
    }
    o
}

/// The line, once a second (`frames` since the last), while the trace is on.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    with(|t| {
        let s = std::mem::take(&mut t.second);
        // Stamps of frames every list of which has surely been read (their lists reset).
        let settled = t.frame.saturating_sub(3);
        let (old, young): (Vec<_>, Vec<_>) = std::mem::take(&mut t.stamps).into_iter().partition(|s| s.1 < settled);
        t.stamps = young;
        let o = order(&old);
        let per = |n: u64| n as f64 / s.frames.max(1) as f64;
        let roles: Vec<String> = (1..ROLES)
            .filter(|&i| s.ran[i] + s.missing[i] + s.dropped[i] > 0)
            .map(|i| format!("{} {:.2} (missing in {} frames, dropped {})", NAMES[i], per(s.ran[i]), s.missing[i], s.dropped[i]))
            .collect();
        tracing::info!(
            target: "dilih_gpu::icache",
            "icache trace, {} frames traced of {frames:.0} (DILIH_ICACHE_TRACE=1; DILIH_ICACHE_BARRIER={}): runs per frame: {}; read-backs landed 0/1/2/3+ frames late: {:?}; \
             host copies split {} times, made anew {}; the card's order (DILIH_PSO_PROF=1 stamps): {} frames with an update, {} of them with {} activating runs before it (lost), \
             {} activating runs after their frame's register; example {:?}",
            s.frames,
            u8::from(BARRIER.on()),
            roles.join(", "),
            s.latency,
            s.splits,
            s.remade,
            o.frames,
            o.early_frames,
            o.early,
            o.late,
            o.example,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lifecycle_programs_have_their_roles() {
        let cases = [
            ("CS_IrradianceCache_ClearActivation_dd339b6d", Role::Clear),
            ("CS_IrradianceCache_UpdateActivation_75e10e5a", Role::Update),
            ("CS_IrradianceCache_RegisterAllocationRequests_9e4846f6", Role::Register),
            ("CS_IrradianceCache_Schedule_ad0ae265", Role::Schedule),
            ("CS_IrradianceCache_UpdateVirtualTable_f1ac830c", Role::Table),
            ("CS_IrradianceCache_GatherVBuffer_WithFar_cc76bb5a", Role::Gather),
            ("CS_IrradianceCache_GatherVBuffer_cc76bb5a", Role::Gather),
            ("CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar_43a82a92", Role::ProbeTrace),
            ("CS_ScreenProbes_TraceRays_Fallback_edd71083", Role::ProbeTrace),
            ("CS_ScreenProbes_ActivateRays_d60186e6", Role::ProbeActivate),
            ("CS_ScreenProbes_ActivateProbesTarget_534f271f", Role::ProbeActivate),
            ("CS_LightMixer_ActivateIrradianceCache_cf48a295", Role::MixerActivate),
            ("CS_TraceShadowRays_FullAdaptive_ae7b9cf0", Role::ShadowRays),
            ("CS_IrradianceCache_RegisterShadowTraceRequests_5788724f", Role::ShadowRequests),
            ("CS_IrradianceCache_ShadowTrace_WithFar_ad5ad774", Role::ShadowTrace),
            ("CS_IrradianceCache_Shade_823aad37", Role::Shade),
            ("CS_IrradianceCache_ShadeSecondary_185f8341", Role::Shade),
            ("PS_ResetExposure_396dfccc", Role::ResetExposure),
            ("group:PS_CalculateExposure", Role::Exposure),
        ];
        for (name, role) in cases {
            assert_eq!(role_of(name), role, "{name}");
        }
        for name in [
            "CS_IrradianceCache_ShadeCopy_2762fde6",
            "CS_IrradianceCache_GenerateSchedulerDispatchArgs_24da07aa",
            "CS_ScreenProbes_TemporalResolve_ReflectiveCaustics_a911b49c",
            "CS_LightMixer_SampleIrradianceCache_72e643bc",
            "CS_TraceShadowRays_Fullres_f554d195",
            "",
        ] {
            assert_eq!(role_of(name), Role::None, "{name}");
        }
        assert!(Role::ProbeTrace.activates() && Role::Gather.activates() && !Role::Update.activates());
        assert!(Role::Update.cache() && !Role::ResetExposure.cache() && !Role::None.cache());
    }

    #[test]
    fn the_census_counts_cells_alive_and_fresh() {
        // Bytes a cell: 64 twice (fresh), 3, 0.
        assert_eq!(census(&[64, 3, 0, 64], 1), (3, 2, 64));
        // Four bytes a cell (the counter as a replicated R8G8B8A8, or a 32-bit one).
        let cells = [64u32, 0, 63, 64].map(u32::to_le_bytes).concat();
        assert_eq!(census(&cells, 4), (3, 2, 64));
        assert_eq!(census(&[0, 0, 0, 0], 4), (0, 0, 0));
        assert_eq!(changed_cells(&[1, 2, 3, 4], &[1, 2, 9, 4], 2), 1);
    }

    #[test]
    fn the_cards_order_finds_activations_before_their_update() {
        use Role::{Gather, MixerActivate, ProbeTrace, Register, Update};
        let stamps = [
            // Frame 10: update, activations, register: as on the console.
            (Update, 10, 100),
            (ProbeTrace, 10, 110),
            (Gather, 10, 120),
            (Register, 10, 130),
            // Frame 11: a probe trace before the update (lost), a mixer activation after the register.
            (ProbeTrace, 11, 200),
            (Update, 11, 210),
            (Register, 11, 220),
            (MixerActivate, 11, 230),
            // Frame 12: no update stamped: not counted.
            (ProbeTrace, 12, 300),
            // A missing stamp is filtered before (`stamps`); here 0 ticks sorts first.
        ];
        let o = order(&stamps);
        assert_eq!(o.frames, 2);
        assert_eq!(o.early_frames, 1);
        assert_eq!(o.early, 1);
        assert_eq!(o.late, 1);
        assert_eq!(o.example, Some((11, "TURM".to_owned())));
    }
}
