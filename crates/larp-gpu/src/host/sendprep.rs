//! `LARP_SEND_AS_PREPARED` (off by default): a title submission's lists go
//! to the host queue in groups, each as soon as it is prepared, instead of
//! all of them once the last is prepared.
//!
//! Why the old path waits (read 6 Dec 2026, `Host::submit`): one submission
//! is one flight. Every list's steps run first (refreshes gathered into one
//! batch across all lists, title buffer copies and `Run` steps on the CPU,
//! shader writes declared); then, for the submission as a whole, the batch
//! is flushed, the snapshots of what shaders may write are taken, the card
//! copies' changes, the pieces, textures, small sends, the fed heap's copies
//! and tile mappings go to the queues ahead of every list, the copy queue is
//! waited for, and only then are the lists sent. Each of those is "ahead of
//! everything of this submission", so no list can go before the last list's
//! steps have run. Inside one submission a later list's steps can also
//! change what an earlier list sees: a `Run` step or a title buffer copy
//! writes title memory, and a later refresh puts those bytes into a host
//! copy the earlier list reads (on the card, as one submission, the earlier
//! list then reads them too).
//!
//! What this does: the title's lists of one call (those that run at once,
//! `crate::queue`'s `submit_cut`) are split at title-list boundaries into
//! groups, and each group goes through the whole old path as a submission of
//! its own (`Host::execute_late`), the next group being prepared while the
//! card runs the first. That is what the layer does when the title makes
//! several calls, so the existing rules (flights, landing, waits for the
//! other queue and the copy queue, settles) apply unchanged. A cut is made
//! only where the prefix is closed against what follows it (checked before
//! anything is prepared, with the steps the lists hold):
//! - no later list has a step that may write title memory anywhere (`Run`):
//!   it would settle every flight, the early group included;
//! - no later title buffer copy writes bytes an earlier list reads;
//! - no later list reads on the CPU what an earlier list's shaders (or its
//!   read-backs, or its card copies, estimated) write: its preparation would
//!   wait for the early group to land;
//! - no title list is named twice in the call.
//!
//! Cuts are aimed at a halving scheme by weight (steps and bytes): with
//! three groups the first holds about a quarter, the second a quarter, the
//! last a half, so each group's card time covers the next group's
//! preparation (card time per list about 0.16 ms against about 0.06 ms of
//! preparation, `RESEARCH-CARD-BUDGET-6DEC.md`).
//!
//! - off (unset, `0`): one relaxed read in each hook, nothing else.
//! - `report`: behaviour unchanged. The cuts are planned and, in the one
//!   submission that runs, the time from each planned group's last list
//!   prepared to the send is summed (an upper bound of the gain: the extra
//!   per-submission work of more submissions is not taken off; it is shown
//!   as `outside_steps_ms_per_submission`).
//! - `1`: live. `LARP_SEND_AS_PREPARED_PARTS` sets the most groups (2-8,
//!   default 3). Must be zero: `order_violations` (a group reached the queue
//!   out of order or below an earlier group's fence value),
//!   `fence_before_last_group` (the title signalled the queue while groups
//!   of its call were unsent), `sent_with_unsent_dependency` (at a group's
//!   send, with the steps as they were done: a later list writes title
//!   memory, or writes what the group read, or reads what it writes).
//!
//! A line every 5 s and a summary at exit (`crate::stall::on_exit`).

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::object::This;

const OFF: u8 = 0;
const REPORT: u8 = 1;
const LIVE: u8 = 2;

/// A call below this weight (steps and 64 KiB units of bytes) is not split.
const MIN_WEIGHT: u64 = 256;

/// Boundaries looked at and found not closed, at most, in one call.
const MAX_TRIES: usize = 4;

/// The switch's value, read once.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let v = std::env::var("LARP_SEND_AS_PREPARED").unwrap_or_default();
        let m = match v.trim() {
            "" | "0" => OFF,
            "report" => REPORT,
            "1" => LIVE,
            other => {
                tracing::warn!(value = other, "LARP_SEND_AS_PREPARED: report or 1; anything else is off");
                OFF
            }
        };
        if m != OFF {
            FIRST_FRAME.store(crate::frame::current(), Relaxed);
            crate::stall::on_exit(at_exit);
            tracing::info!(
                mode = name(m),
                parts = parts(),
                min_weight = MIN_WEIGHT,
                "send as prepared: {}",
                if m == REPORT {
                    "groups planned and timed, behaviour unchanged"
                } else {
                    "each group of a submission goes to the queue once prepared"
                }
            );
        }
        m
    })
}

fn name(m: u8) -> &'static str {
    match m {
        REPORT => "report",
        LIVE => "1",
        _ => "off",
    }
}

/// `LARP_SEND_AS_PREPARED_PARTS`: the most groups a call is split into.
fn parts() -> usize {
    static PARTS: OnceLock<usize> = OnceLock::new();
    *PARTS.get_or_init(|| {
        std::env::var("LARP_SEND_AS_PREPARED_PARTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(3usize)
            .clamp(2, 8)
    })
}

// The counters, since the start.
const CALLS: usize = 0;
const SMALL: usize = 1;
const SPLIT: usize = 2;
const GROUPS: usize = 3;
const EARLY: usize = 4;
const ADVANCE_US: usize = 5;
const SUBMITS: usize = 6;
const OUTSIDE_US: usize = 7;
const PLAN_US: usize = 8;
// Cut-offs: a boundary where a cut was due and could not be made, by the
// first reason found (in this order).
const CUT_TWICE: usize = 9;
const CUT_RUN: usize = 10;
const CUT_TITLE_WRITE: usize = 11;
const CUT_READ_REFRESH: usize = 12;
const CUT_READ_FILL: usize = 13;
const CUT_READ_HOST: usize = 14;
const CUT_READ_COPY: usize = 15;
const MISSED: usize = 16;
const LATER_BLOCKED: usize = 17;
const UNMATCHED: usize = 18;
const ORDER_BAD: usize = 19;
const SIGNAL_EARLY: usize = 20;
const DEP_UNSENT: usize = 21;
const N: usize = 22;

static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static FIRST_FRAME: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    TOTAL[i].fetch_add(n, Relaxed);
}

/// Says a must-be-zero event, the first few times.
fn said(counter: &str, what: std::fmt::Arguments) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 40 {
        tracing::warn!("send as prepared (LARP_SEND_AS_PREPARED={}): {counter}: {what}", name(mode()));
    }
}

fn reason_name(r: usize) -> &'static str {
    match r {
        CUT_TWICE => "a list named twice",
        CUT_RUN => "a later step may write title memory anywhere",
        CUT_TITLE_WRITE => "a later title buffer copy writes what an earlier list reads",
        CUT_READ_REFRESH => "a later refresh of another copy over what an earlier list's shaders write",
        CUT_READ_FILL => "a later fill reads what an earlier list writes",
        CUT_READ_HOST => "a later read on the CPU of what an earlier list writes",
        CUT_READ_COPY => "a later title buffer copy touches what an earlier list writes",
        _ => "?",
    }
}

// Read kinds of a list's steps.
const K_REFRESH: u8 = 0;
const K_FILL: u8 = 1;
const K_HOST: u8 = 2;
const K_COPY: u8 = 3;

/// What a title list's host lists do at submission, as the checks need it.
#[derive(Default)]
struct Summary {
    weight: u64,
    /// A step that may write title memory anywhere.
    run: bool,
    /// What its steps read: (copy for a refresh, else 0; from; to; kind).
    reads: Vec<(usize, usize, usize, u8)>,
    /// What it writes for later preparation to see: shaders' declared
    /// writes, read-backs, card copies (owner, from, to; owner 0 matches
    /// every copy).
    writes: Vec<(usize, usize, usize)>,
    /// Title memory its buffer copies write (from, to).
    title_writes: Vec<(usize, usize)>,
}

/// The summary of `hosts` (one title list's host lists). With `line` (the
/// flights' writes in the air, joined, and by copy), what planning may take
/// to the card is counted among the writes: copies that meet the flights'
/// writes, and the bytes other copies' flights write under a refresh (a
/// refresh followed by card copies closes them as that copy's writes).
fn summary(hosts: &[&super::HostList], line: Option<(&[(usize, usize)], &[(usize, usize, usize)])>) -> Summary {
    use super::Step;
    let mut s = Summary::default();
    for h in hosts {
        let d = h.deferred();
        s.weight += 1;
        for step in &d.copies {
            s.weight += 1;
            match step {
                &Step::Copy(dst, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    s.reads.push((0, src, src + len, K_COPY));
                    s.reads.push((0, dst, dst + len, K_COPY));
                    s.title_writes.push((dst, dst + len));
                    if let Some((w, _)) = line
                        && (super::touches(w, src, src + len) || super::touches(w, dst, dst + len))
                    {
                        s.writes.push((0, dst, dst + len));
                    }
                }
                &Step::Fill(_, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    s.reads.push((0, src, src + len, K_FILL));
                }
                &Step::HostRead(src, len, _) => s.reads.push((0, src, src + len, K_HOST)),
                Step::Refresh(copy, address, len, _) | Step::Exact(copy, address, len, _) => {
                    let (from, to) = (*address, *address + *len);
                    let mine = std::sync::Arc::as_ptr(copy) as usize;
                    s.reads.push((mine, from, to, K_REFRESH));
                    if matches!(step, Step::Refresh(..))
                        && let Some((w, by)) = line
                        && super::touches_other(w, by, mine, from, to)
                    {
                        for &(o, a, b) in by.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                            s.writes.push((o, a.max(from), b.min(to)));
                        }
                    }
                }
                Step::GpuWrite(copy, address, len) => {
                    s.writes.push((std::sync::Arc::as_ptr(copy) as usize, *address, *address + *len));
                }
                Step::Run(_) => s.run = true,
                Step::Host(_) => {}
            }
        }
        for &(_, at, [row, rows, pitch]) in d.backs.iter() {
            if row > 0 && rows > 0 {
                let span = rows.saturating_sub(1).saturating_mul(pitch).saturating_add(row);
                s.writes.push((0, at, at.saturating_add(span)));
            }
        }
    }
    s
}

/// The prefix's writes and reads, joined, for the checks of what follows.
#[derive(Default)]
struct Prefix {
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
    read: Vec<(usize, usize)>,
}

impl Prefix {
    fn take(&mut self, s: &Summary) {
        super::join_ranges(&mut self.written, s.writes.iter().map(|&(_, a, b)| (a, b)));
        super::join_copy_ranges(&mut self.by_copy, s.writes.iter().copied());
        super::join_ranges(&mut self.read, s.reads.iter().map(|&(_, a, b, _)| (a, b)));
    }
}

/// Whether `copy`'s refresh of `[from, to)` meets a write of another copy
/// (owner 0, a read-back or a card copy of unknown copy, is another to every
/// copy: a copy is never at address 0).
fn meets_other(p: &Prefix, copy: usize, from: usize, to: usize) -> bool {
    super::touches_other(&p.written, &p.by_copy, copy, from, to)
}

/// Why `rest` is not closed against the prefix `p`, if it is not.
fn rest_reason(p: &Prefix, rest: &[Summary]) -> Option<usize> {
    if rest.iter().any(|s| s.run) {
        return Some(CUT_RUN);
    }
    if rest.iter().flat_map(|s| s.title_writes.iter()).any(|&(a, b)| super::touches(&p.read, a, b)) {
        return Some(CUT_TITLE_WRITE);
    }
    if p.written.is_empty() {
        return None;
    }
    for s in rest {
        for &(copy, a, b, kind) in &s.reads {
            let hit = match kind {
                K_REFRESH => meets_other(p, copy, a, b),
                _ => super::touches(&p.written, a, b),
            };
            if hit {
                return Some(match kind {
                    K_REFRESH => CUT_READ_REFRESH,
                    K_FILL => CUT_READ_FILL,
                    K_HOST => CUT_READ_HOST,
                    _ => CUT_READ_COPY,
                });
            }
        }
    }
    None
}

/// The groups of a call: title-list boundaries `[0, .., n]`, and per title
/// list its host lists' count.
struct Plan {
    bounds: Vec<usize>,
    hosts: Vec<usize>,
}

/// Plans the cuts of `lists` (the call's lists that run at once).
fn plan(lists: &[This]) -> Plan {
    let n = lists.len();
    let hosts: Vec<Vec<&super::HostList>> = lists.iter().map(|&l| crate::list::host_lists_of(l)).collect();
    let counts: Vec<usize> = hosts.iter().map(Vec::len).collect();
    let whole = Plan { bounds: vec![0, n], hosts: counts.clone() };
    if n < 2 {
        add(SMALL, 1);
        return whole;
    }
    for i in 1..n {
        if !lists[i].is_null() && lists[..i].contains(&lists[i]) {
            add(CUT_TWICE, 1);
            return whole;
        }
    }
    let (written, by_copy) = {
        let line = super::line();
        (line.written.clone(), line.by_copy.clone())
    };
    let sums: Vec<Summary> = hosts.iter().map(|h| summary(h, Some((&written, &by_copy)))).collect();
    let total: u64 = sums.iter().map(|s| s.weight).sum();
    if total < MIN_WEIGHT {
        add(SMALL, 1);
        return whole;
    }
    let p = parts();
    let targets: Vec<u64> = (1..p).map(|k| total >> (p - k)).collect();
    let mut bounds = vec![0];
    let mut t = 0;
    let mut weight = 0u64;
    let mut prefix = Prefix::default();
    let mut tries = 0;
    for j in 1..n {
        weight += sums[j - 1].weight;
        prefix.take(&sums[j - 1]);
        if t >= targets.len() || weight < targets[t] {
            continue;
        }
        match rest_reason(&prefix, &sums[j..]) {
            None => {
                bounds.push(j);
                while t < targets.len() && weight >= targets[t] {
                    t += 1;
                }
            }
            Some(why) => {
                add(why, 1);
                // Each look scans what follows: a few, then the rest goes
                // as one group.
                tries += 1;
                if tries >= MAX_TRIES {
                    break;
                }
            }
        }
    }
    add(MISSED, (targets.len() - t) as u64);
    bounds.push(n);
    Plan { bounds, hosts: counts }
}

/// The call this thread is sending, for the hooks in `Host::submit`.
struct Call {
    mode: u8,
    /// The call's title lists (live: the later groups' are still on them).
    lists: *const This,
    n: usize,
    bounds: Vec<usize>,
    /// Report: where each group's runs end in the one submission.
    run_ends: Vec<usize>,
    /// Live: the group being submitted.
    group: usize,
    /// The last group sent, and the fence value behind it.
    last_sent: Option<(usize, u64)>,
    /// Live: when each group was sent.
    sends: Vec<Instant>,
    /// The submission under way: its start, and each run's preparation's end.
    begun: Option<Instant>,
    prepared: Vec<Instant>,
}

thread_local! {
    static CALL: RefCell<Option<Call>> = const { RefCell::new(None) };
}

/// Live: the title queue of the call being split (0: none) and its groups
/// not yet sent, for [`title_signal`].
static CALL_QUEUE: AtomicUsize = AtomicUsize::new(0);
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Clears this thread's call when the send is over, however it ends.
struct Clear;
impl Drop for Clear {
    fn drop(&mut self) {
        CALL.with(|c| *c.borrow_mut() = None);
    }
}

/// From `crate::queue`'s `submit_cut`, for the lists of a call that run at
/// once, sent ahead ([`super::late`]): `false` with the switch off (the
/// caller sends them as before), else they are sent here.
pub(crate) fn execute(host: &super::Host, lists: &[This], queue: usize, title_queue: usize) -> bool {
    let m = mode();
    if m == OFF {
        return false;
    }
    line_due();
    add(CALLS, 1);
    let planning = Instant::now();
    let plan = plan(lists);
    add(PLAN_US, planning.elapsed().as_micros() as u64);
    let groups = plan.bounds.len() - 1;
    let _clear = Clear;
    if m == REPORT {
        let (taken, order) = crate::list::detach(lists);
        let mut run_ends = Vec::with_capacity(groups);
        let mut at = 0;
        for g in 0..groups {
            at += plan.hosts[plan.bounds[g]..plan.bounds[g + 1]].iter().sum::<usize>();
            run_ends.push(at);
        }
        if at == order.len() && order.iter().enumerate().all(|(i, &o)| i == o) {
            CALL.with(|c| {
                *c.borrow_mut() = Some(Call {
                    mode: m,
                    lists: lists.as_ptr(),
                    n: lists.len(),
                    bounds: plan.bounds,
                    run_ends,
                    group: 0,
                    last_sent: None,
                    sends: Vec::new(),
                    begun: None,
                    prepared: Vec::new(),
                })
            });
        } else {
            add(UNMATCHED, 1);
        }
        host.execute_late(taken, order, queue, [0; 2]);
        return true;
    }
    // Live.
    let tracked = groups > 1 && CALL_QUEUE.compare_exchange(0, title_queue, Relaxed, Relaxed).is_ok();
    if tracked {
        PENDING.store(groups, Relaxed);
    }
    CALL.with(|c| {
        *c.borrow_mut() = Some(Call {
            mode: m,
            lists: lists.as_ptr(),
            n: lists.len(),
            bounds: plan.bounds.clone(),
            run_ends: Vec::new(),
            group: 0,
            last_sent: None,
            sends: Vec::new(),
            begun: None,
            prepared: Vec::new(),
        })
    });
    for g in 0..groups {
        CALL.with(|c| {
            if let Some(call) = c.borrow_mut().as_mut() {
                call.group = g;
            }
        });
        let (taken, order) = crate::list::detach(&lists[plan.bounds[g]..plan.bounds[g + 1]]);
        host.execute_late(taken, order, queue, [0; 2]);
        if tracked {
            PENDING.fetch_sub(1, Relaxed);
        }
    }
    if tracked {
        CALL_QUEUE.store(0, Relaxed);
    }
    let sends = CALL.with(|c| c.borrow_mut().as_mut().map(|call| std::mem::take(&mut call.sends))).unwrap_or_default();
    add(GROUPS, sends.len() as u64);
    if sends.len() > 1 {
        add(SPLIT, 1);
        add(EARLY, (sends.len() - 1) as u64);
        let last = sends[sends.len() - 1];
        let advance: u64 = sends[..sends.len() - 1].iter().map(|&t| last.duration_since(t).as_micros() as u64).sum();
        add(ADVANCE_US, advance);
    }
    true
}

/// `Host::submit`, on entry.
pub(super) fn begin() {
    if mode() == OFF {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow_mut().as_mut() {
            call.begun = Some(Instant::now());
            call.prepared.clear();
        }
    });
}

/// `Host::submit`: a run's steps have run.
pub(super) fn prepared() {
    if mode() == OFF {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow_mut().as_mut() {
            call.prepared.push(Instant::now());
        }
    });
}

/// `Host::submit`: the submission's preparing waits for flights or settles
/// them (a read of what they write, a step that may write title memory, a
/// stale refresh under their writes, a fill's wait, the card's compare
/// results low). Counted for the later groups of a split call: the cost the
/// checks did not foresee.
pub(super) fn blocked() {
    if mode() != LIVE {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow().as_ref()
            && call.group > 0
        {
            add(LATER_BLOCKED, 1);
        }
    });
}

/// `Host::submit`: `runs` went to host queue `queue` with `fence` signalled
/// behind them.
pub(super) fn sent(queue: usize, fence: u64, runs: &[&super::HostList]) {
    if mode() == OFF {
        return;
    }
    let now = Instant::now();
    let checking = Instant::now();
    CALL.with(|c| {
        let mut c = c.borrow_mut();
        let Some(call) = c.as_mut() else { return };
        if let Some(begun) = call.begun.take() {
            let outside = match (call.prepared.first(), call.prepared.last()) {
                (Some(&first), Some(&last)) => first.duration_since(begun) + now.duration_since(last),
                _ => now.duration_since(begun),
            };
            add(SUBMITS, 1);
            add(OUTSIDE_US, outside.as_micros() as u64);
        }
        if call.mode == REPORT {
            let groups = call.run_ends.len();
            add(GROUPS, groups as u64);
            if groups > 1 {
                add(SPLIT, 1);
                add(EARLY, (groups - 1) as u64);
            }
            if call.prepared.len() != runs.len() || call.run_ends.last() != Some(&runs.len()) {
                add(UNMATCHED, 1);
                return;
            }
            let advance: u64 = call.run_ends[..groups - 1]
                .iter()
                .filter(|&&end| end > 0)
                .map(|&end| now.duration_since(call.prepared[end - 1]).as_micros() as u64)
                .sum();
            add(ADVANCE_US, advance);
            return;
        }
        // Live: in order, above the group before.
        let g = call.group;
        if let Some((before, value)) = call.last_sent
            && (g <= before || fence <= value)
        {
            add(ORDER_BAD, 1);
            said(
                "order_violations",
                format_args!("group {g} sent after group {before} (fence {fence} after {value}) on host queue {queue}"),
            );
        }
        call.last_sent = Some((g, fence));
        call.sends.push(now);
        // What follows, with this group's steps as they were done.
        let end = call.bounds.get(g + 1).copied().unwrap_or(call.n);
        if end >= call.n {
            return;
        }
        // SAFETY: the call's title lists, alive for the call
        // ([`execute`] holds them); the later groups' are not detached yet.
        let rest_lists = unsafe { std::slice::from_raw_parts(call.lists.add(end), call.n - end) };
        let mut p = Prefix::default();
        p.take(&summary(runs, None));
        // The writes as declared at preparing: shaders', card copies',
        // closed ranges (as the other copy's), read-backs.
        let declared = super::declared_writes(runs);
        let closed = super::closed_ranges(runs);
        let more: Vec<(usize, usize, usize)> = declared
            .iter()
            .flat_map(|(s, r)| {
                let o = std::sync::Arc::as_ptr(s) as usize;
                r.iter().map(move |&(a, b)| (o, a, b))
            })
            .chain(super::closed_in_line(&closed))
            .collect();
        super::join_ranges(&mut p.written, more.iter().map(|&(_, a, b)| (a, b)));
        super::join_copy_ranges(&mut p.by_copy, more);
        let rest: Vec<Summary> = rest_lists.iter().map(|&l| summary(&crate::list::host_lists_of(l), None)).collect();
        if let Some(why) = rest_reason(&p, &rest) {
            add(DEP_UNSENT, 1);
            said("sent_with_unsent_dependency", format_args!("group {g} of {}: {}", call.bounds.len() - 1, reason_name(why)));
        }
    });
    if mode() == LIVE {
        add(PLAN_US, checking.elapsed().as_micros() as u64);
    }
}

/// `crate::queue`'s signal: the title signals queue `title_queue`.
pub(crate) fn title_signal(title_queue: usize) {
    if mode() != LIVE {
        return;
    }
    if title_queue != 0 && CALL_QUEUE.load(Relaxed) == title_queue && PENDING.load(Relaxed) > 0 {
        add(SIGNAL_EARLY, 1);
        said("fence_before_last_group", format_args!("{} groups of the call unsent", PENDING.load(Relaxed)));
    }
}

/// The interval's line every 5 s; called at each call with the switch on.
fn line_due() {
    static LINE_MS: AtomicU64 = AtomicU64::new(0);
    static SHOWN: Mutex<([u64; N], u64, u64)> = Mutex::new(([0; N], 0, 0));
    let now = super::now_ms();
    let last = LINE_MS.load(Relaxed);
    if now < last + 5_000 || LINE_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let total: [u64; N] = std::array::from_fn(|i| TOTAL[i].load(Relaxed));
    let frame = crate::frame::current();
    let (d, frames, secs) = {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let d: [u64; N] = std::array::from_fn(|i| total[i].saturating_sub(shown.0[i]));
        let since = if shown.2 == 0 { FIRST_FRAME.load(Relaxed) } else { shown.1 };
        let secs = (if shown.2 == 0 { 0 } else { now.saturating_sub(shown.2) }) as f64 / 1e3;
        *shown = (total, frame, now.max(1));
        (d, frame.saturating_sub(since).max(1) as f64, secs)
    };
    say(&d, frames, &format!("last {secs:.0} s"));
}

fn say(d: &[u64; N], frames: f64, when: &str) {
    let per = |n: u64| n as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let outside = if d[SUBMITS] == 0 { 0.0 } else { d[OUTSIDE_US] as f64 / 1e3 / d[SUBMITS] as f64 };
    tracing::info!(
        "send as prepared (LARP_SEND_AS_PREPARED={}) {when}: frames={frames:.0} calls={} split_calls={} small_calls={} \
         groups_per_frame={:.2} sent_early_per_frame={:.2} ms_gained_per_frame={:.2} ({}) \
         outside_steps_ms_per_submission={outside:.3} submissions={} plan_check_ms_per_frame={:.3} \
         later_groups_waited_for_flights={} unmatched={}; cut-offs: named_twice={} run={} title_write={} read_refresh={} \
         read_fill={} read_host={} read_copy={} targets_missed={}; must be zero: order_violations={} \
         fence_before_last_group={} sent_with_unsent_dependency={}",
        name(mode()),
        d[CALLS],
        d[SPLIT],
        d[SMALL],
        per(d[GROUPS]),
        per(d[EARLY]),
        ms(d[ADVANCE_US]),
        if mode() == REPORT {
            "upper bound: planned groups' last list prepared to the send"
        } else {
            "early groups on the queue ahead of their call's last"
        },
        d[SUBMITS],
        ms(d[PLAN_US]),
        d[LATER_BLOCKED],
        d[UNMATCHED],
        d[CUT_TWICE],
        d[CUT_RUN],
        d[CUT_TITLE_WRITE],
        d[CUT_READ_REFRESH],
        d[CUT_READ_FILL],
        d[CUT_READ_HOST],
        d[CUT_READ_COPY],
        d[MISSED],
        d[ORDER_BAD],
        d[SIGNAL_EARLY],
        d[DEP_UNSENT],
    );
}

/// The summary since the start, at exit.
fn at_exit() {
    let total: [u64; N] = std::array::from_fn(|i| TOTAL[i].load(Relaxed));
    let frames = crate::frame::current().saturating_sub(FIRST_FRAME.load(Relaxed)).max(1) as f64;
    say(&total, frames, "summary since start (at exit)");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefix(writes: &[(usize, usize, usize)], reads: &[(usize, usize)]) -> Prefix {
        let mut p = Prefix::default();
        let s = Summary {
            writes: writes.to_vec(),
            reads: reads.iter().map(|&(a, b)| (0, a, b, K_HOST)).collect(),
            ..Summary::default()
        };
        p.take(&s);
        p
    }

    #[test]
    fn a_later_run_step_is_never_cut_after() {
        let p = prefix(&[], &[]);
        let rest = [Summary { run: true, ..Summary::default() }];
        assert_eq!(rest_reason(&p, &rest), Some(CUT_RUN));
    }

    #[test]
    fn a_later_title_write_over_an_earlier_read_is_not_closed() {
        let p = prefix(&[], &[(0x1000, 0x2000)]);
        let hit = [Summary { title_writes: vec![(0x1800, 0x1900)], ..Summary::default() }];
        let clear = [Summary { title_writes: vec![(0x2000, 0x3000)], ..Summary::default() }];
        assert_eq!(rest_reason(&p, &hit), Some(CUT_TITLE_WRITE));
        assert_eq!(rest_reason(&p, &clear), None);
    }

    #[test]
    fn later_reads_of_earlier_writes_are_not_closed_by_kind() {
        let p = prefix(&[(7, 0x1000, 0x2000)], &[]);
        let read = |kind| [Summary { reads: vec![(0, 0x1100, 0x1200, kind)], ..Summary::default() }];
        assert_eq!(rest_reason(&p, &read(K_HOST)), Some(CUT_READ_HOST));
        assert_eq!(rest_reason(&p, &read(K_FILL)), Some(CUT_READ_FILL));
        assert_eq!(rest_reason(&p, &read(K_COPY)), Some(CUT_READ_COPY));
        // A refresh of the same copy that wrote the bytes is closed; another copy's is not.
        let refresh = |copy| [Summary { reads: vec![(copy, 0x1100, 0x1200, K_REFRESH)], ..Summary::default() }];
        assert_eq!(rest_reason(&p, &refresh(7)), None);
        assert_eq!(rest_reason(&p, &refresh(8)), Some(CUT_READ_REFRESH));
        // Bytes past the writes.
        let after = [Summary { reads: vec![(0, 0x2000, 0x2100, K_HOST)], ..Summary::default() }];
        assert_eq!(rest_reason(&p, &after), None);
    }
}
