//! The title's 32-bit graphics heap as private memory the kernel
//! write-watches, mirrored in card memory the CPU maps (`DILIH_HEAP_TWIN`;
//! on by default; `=0` turns it off). `DILIH_CBV_ALIGN` (on by default with
//! it; `=0` turns it off) builds on it.
//!
//! With `DILIH_HEAP_TWIN=0`: nothing here does anything. Every entry point returns
//! at its first test ([`active`] is false, [`wanted`] is `None`), and `xmem`
//! reserves the heap as a placeholder of physical-page views, as before. Those
//! views cannot be write-watched, so the card copies of the heap's buffers are
//! kept current by guarding pages and taking the title's first write to each
//! as a fault: tens of thousands of faults on the title's threads a second.
//!
//! With the switch and the heap's shape known (`dilih-game`, given by
//! [`set_layout`] before the title runs), `xmem` answers the title's one big
//! reservation of the heap with one block of committed private memory below
//! 4 GiB, reserved with `MEM_WRITE_WATCH`. The title's later placeholder
//! splits and physical-page mappings inside it are accepted and do nothing.
//! The part of the heap after the layout's prefix (the transient pool, the
//! per-frame arenas and the constant heaps the card reads) gets a mirror of
//! the same size in a GPU upload heap, at the same offsets ([`heap_private`]).
//!
//! The card only ever sees the mirror: title buffers and windows in that part
//! are buffers placed in the mirror's heap (`crate::port::place_in` hands them
//! here), so their host copies are "in place" and never refreshed one by one.
//! The CPU side stays the title's own memory. Before each host submission the
//! 4 KiB pages the CPU wrote since the last pass are copied into the mirror
//! ([`sync`]); the kernel's write-watch (through `crate::watch`'s journal,
//! which other copies of the same memory share) says which. Nothing is ever
//! read back from the mirror. A thread of ours ([`start_ahead`]) runs the same
//! pass whenever the title submits, so most host submissions find their pass
//! done already ([`covered`]).
//!
//! `DILIH_CBV_ALIGN` (with the twin; on by default, `=0` turns it off): the title's transient-pool constant
//! buffers are moved to 256-byte placement by patching its code (sites in
//! `dilih-game`, applied by the app before the title runs). A constant buffer
//! view at a 256-byte address in the mirror is then bound where the title
//! wrote it ([`constants_at`]), and a descriptor table whose constant buffers
//! all bind so is used from the title's heap instead of being rebuilt with its
//! constants copied to upload memory for every draw.
//!
//! What this relies on (a broken assumption shows as a wrong picture, not a
//! crash):
//! - The title does not rewrite bytes that a list it already submitted still
//!   reads. Our host submissions run behind the title's; a pass made for one
//!   of them copies whatever the title wrote since, which may be newer than
//!   what that list was recorded against.
//! - A 4 KiB page the CPU writes holds no bytes shaders wrote and something
//!   reads later: the CPU's page is copied over the card's.
//! - Nothing on the CPU reads what shaders wrote into the heap: it stays in
//!   the mirror.
//! - The title never relies on two addresses showing the same physical page
//!   inside the heap (its physical pages there are left unused).
//! - The driver offers GPU upload heaps (resizable BAR). Without one the heap
//!   is still private memory, and its copies are made as for any other
//!   write-watched memory (no faults either way).
//! - The mirror (about 174 MB of card memory) is counted with the other
//!   CPU-mapped card buffers on the memory line, not by any budget.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

// (DILIH #36) When a submission's pass can be left out: stamps on every part
// of a cut list, a pass asked for early (`DILIH_TWIN_STAMP_PARTS`, `DILIH_TWIN_EARLY`).
mod cover;
pub(crate) use cover::NO_TICKET;

/// `DILIH_HEAP_TWIN` (on by default; `=0` turns it off), read once: the heap is made once, at
/// the start.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_HEAP_TWIN").ok().is_none_or(|v| v.trim() != "0"))
}

/// `DILIH_CBV_ALIGN` (on by default; `=0` turns it off), read once; off without the twin.
pub(crate) fn cbv_align_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("DILIH_CBV_ALIGN").ok();
        let (wanted, note) = cbv_choice(raw.as_deref(), on());
        if let Some(note) = note {
            tracing::warn!("{note}");
        }
        wanted
    })
}

/// What a `DILIH_CBV_ALIGN` value means, given whether the twin is on, and
/// anything to say about it.
fn cbv_choice(raw: Option<&str>, twin: bool) -> (bool, Option<&'static str>) {
    match raw.map(str::trim) {
        None | Some("") => (twin, None),
        Some("0") => (false, None),
        Some("1") if twin => (true, None),
        Some("1") => (false, Some("DILIH_CBV_ALIGN=1 needs DILIH_HEAP_TWIN, which is off: left off")),
        // Only the pool's sites are offered: moving the material constant
        // heap to 256-byte units as well made it run out in long play, and
        // the title writes past its end when it does.
        Some(_) if twin => (true, Some("DILIH_CBV_ALIGN takes 1 only (the transient pool's constant buffers): running as 1")),
        Some(_) => (false, Some("DILIH_CBV_ALIGN needs DILIH_HEAP_TWIN, which is off: left off")),
    }
}

/// The shape of the build's graphics heap: the title reserves `total` bytes
/// with allocation type `kind`; the first `prefix` bytes get no mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) total: usize,
    pub(crate) prefix: usize,
    pub(crate) kind: u32,
}

static LAYOUT: OnceLock<Layout> = OnceLock::new();

/// Gives the heap's shape (before the title runs).
pub(crate) fn set_layout(layout: Layout) {
    let _ = LAYOUT.set(layout);
}

/// The reservation `xmem` should make private memory: only with the switch
/// and a known shape.
pub(crate) fn wanted() -> Option<Layout> {
    if on() { LAYOUT.get().copied() } else { None }
}

/// Unit of bookkeeping: 2 MiB of the mirror. Asking the kernel about the
/// whole heap in one call takes about a millisecond; per unit it is cheap and
/// unused units are not asked about at all.
const CHUNK: usize = 2 << 20;
/// Most chunks asked about in one kernel call (32 MiB): shorter calls hold the
/// address space's lock for less time, and pieces can go to several threads.
const PIECE: usize = 16;

struct Mirror {
    /// Title memory `[start, end)` that is mirrored.
    start: usize,
    end: usize,
    /// The mirror as the CPU maps it (written, never read).
    cpu: usize,
    heap: ID3D12Heap,
    /// One buffer over the whole heap, for constant buffer views.
    buffer: ID3D12Resource,
    gpu: u64,
    /// Per chunk: the card reads it (something is placed or bound there).
    /// Only those are kept current; the others' written pages wait in the
    /// kernel until they are.
    read: Vec<AtomicBool>,
    /// Per chunk: the write-watch asking (`crate::watch`) the mirror holds
    /// the CPU's writes up to.
    upto: Mutex<Vec<u64>>,
}

// SAFETY: D3D12 objects are free-threaded; `cpu` is an address.
unsafe impl Send for Mirror {}
// SAFETY: as above.
unsafe impl Sync for Mirror {}

static MIRROR: OnceLock<Mirror> = OnceLock::new();
/// `[start, end)` of the mirrored memory for the quick test on hot paths
/// (end 0: no mirror).
static SPAN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counters since the last frame-rate line ([`log`]).
mod at {
    /// Passes made before a host submission, and their microseconds
    /// (waiting for the lock included).
    pub(super) const PASSES: usize = 0;
    pub(super) const PASS_US: usize = 1;
    /// Passes not needed: one begun after the title's submission was done.
    pub(super) const COVERED: usize = 2;
    /// Of those, found covered only after waiting for the lock.
    pub(super) const COVERED_LATE: usize = 3;
    /// 4 KiB pages copied into the mirror.
    pub(super) const PAGES: usize = 4;
    /// Microseconds asking the write-watch.
    pub(super) const ASK_US: usize = 5;
    /// Askings the kernel refused (that piece stays behind).
    pub(super) const REFUSED: usize = 6;
    /// Passes of the thread ahead, and their microseconds.
    pub(super) const AHEAD: usize = 7;
    pub(super) const AHEAD_US: usize = 8;
    /// Draws' descriptor tables holding a constant buffer: rebuilt with the
    /// constants copied, or used in place (all of them bound in the mirror).
    pub(super) const TABLES_REBUILT: usize = 9;
    pub(super) const TABLES_IN_PLACE: usize = 10;
    pub(super) const N: usize = 11;
}

static COUNT: [AtomicU64; at::N] = [const { AtomicU64::new(0) }; at::N];

fn count(i: usize, n: u64) {
    COUNT[i].fetch_add(n, Relaxed);
}

/// Whether the mirror is made.
#[inline]
pub(crate) fn active() -> bool {
    SPAN[1].load(Relaxed) != 0
}

/// Whether `[at, at + len)` lies within `[start, end)` (`end` 0: nothing does).
#[inline]
fn within(start: u64, end: u64, at: u64, len: u64) -> bool {
    end != 0 && at >= start && at.checked_add(len).is_some_and(|e| e <= end)
}

/// The mirror, if it holds `[at, at + len)`.
#[inline]
fn holding(at: u64, len: u64) -> Option<&'static Mirror> {
    if within(SPAN[0].load(Relaxed), SPAN[1].load(Relaxed), at, len) { MIRROR.get() } else { None }
}

/// Whether `[at, at + len)` lies in mirrored memory.
#[inline]
pub(crate) fn contains(at: u64, len: u64) -> bool {
    within(SPAN[0].load(Relaxed), SPAN[1].load(Relaxed), at, len)
}

/// `xmem` made the title's graphics heap private memory at `[at, at + len)`:
/// the part after the prefix gets its mirror.
pub(crate) fn heap_private(at: usize, len: usize) {
    let Some(layout) = wanted() else { return };
    if len <= layout.prefix {
        return;
    }
    if let Err(why) = make(at + layout.prefix, at + len) {
        tracing::warn!(why, "graphics heap: no mirror in card memory; it is private write-watched memory, copied as any other (DILIH_HEAP_TWIN)");
    }
}

fn make(start: usize, end: usize) -> Result<(), String> {
    let host = crate::host::host().ok_or("no host device")?;
    if !host.mapped_card_memory() {
        return Err("the driver offers no GPU upload heap (resizable BAR)".into());
    }
    // (`DILIH_TWIN_MIRROR`) Off with the low-VRAM profile's tight tier: its
    // card memory goes to textures.
    if !crate::lowvram::caps().twin_mirror {
        return Err("the low-VRAM profile keeps its card memory for textures (DILIH_TWIN_MIRROR=1 makes it)".into());
    }
    if crate::watch::writes(start, end, false).is_none() {
        return Err("the kernel does not watch its writes".into());
    }
    let len = end - start;
    // A new heap's memory is zeroed, as the title's fresh memory is.
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: len as u64,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    unsafe { host.device.CreateHeap(&desc, &mut heap) }.map_err(|e| format!("no GPU upload heap of {} MB: {e}", len >> 20))?;
    let heap = heap.ok_or("no heap")?;
    // Written by the CPU before every submission: never the memory the driver moves out first.
    crate::lowvram::raise(&host.device, &heap);
    // (#175) Counted as the heap's mirror, and held in the card's memory first (`DILIH_HOT_RESIDENCY`).
    crate::host::vidbook::made_as(&host.device, &heap, crate::host::vidbook::Pool::HeapMirror);
    let buffer = buffer_in(&host.device, &heap, 0, len as u64).map_err(|e| format!("no buffer over the heap: {e}"))?;
    let mut cpu: *mut std::ffi::c_void = std::ptr::null_mut();
    let nothing_read = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: a live buffer in a CPU-visible heap.
    unsafe { buffer.Map(0, Some(&nothing_read), Some(&mut cpu)) }.map_err(|e| format!("not mapped: {e}"))?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    crate::host::name(&buffer, || format!("graphics heap mirror {start:#x}+{len:#x}"));
    // Counted with the card memory the CPU maps, for the memory line.
    crate::host::MADE[4].fetch_add(1, Relaxed);
    crate::host::MADE[5].fetch_add(len as u64, Relaxed);
    let chunks = len.div_ceil(CHUNK);
    let mirror = Mirror {
        start,
        end,
        cpu: cpu as usize,
        heap,
        buffer,
        gpu,
        read: (0..chunks).map(|_| AtomicBool::new(false)).collect(),
        upto: Mutex::new(vec![0; chunks]),
    };
    if MIRROR.set(mirror).is_err() {
        return Err("a mirror exists already".into());
    }
    SPAN[0].store(start as u64, SeqCst);
    SPAN[1].store(end as u64, SeqCst);
    start_ahead();
    tracing::info!(
        start = format_args!("{start:#x}"),
        mb = len >> 20,
        gpu = format_args!("{gpu:#x}"),
        "graphics heap: private write-watched memory, mirrored in card memory the CPU maps; written pages go up before each submission (DILIH_HEAP_TWIN)"
    );
    Ok(())
}

/// The title's submissions, counted ([`title_submits`]).
static SEQ: AtomicU64 = AtomicU64::new(0);
/// The count when the last complete pass began: what the title wrote before
/// submissions up to it is in the mirror.
static DONE_UPTO: AtomicU64 = AtomicU64::new(0);
/// A step of ours wrote title memory since the last pass, perhaps mirrored
/// memory: the next pass is made even if it looks covered.
static OURS: AtomicBool = AtomicBool::new(false);
/// One pass at a time.
static PASS: Mutex<()> = Mutex::new(());
/// Wakes the thread ahead when the title submits.
static WAKE: Condvar = Condvar::new();
static WAKE_LOCK: Mutex<()> = Mutex::new(());

/// The title submits `lists` (its `ExecuteCommandLists`): counted, and each
/// list's host side stamped with the count, so that the host submission that
/// runs it later can tell whether a pass since covered the title's writes.
/// Lists with no host side yet keep their stamp 0 (always a pass).
pub(crate) fn title_submits(lists: &[crate::object::This]) {
    if !active() {
        return;
    }
    let seq = SEQ.fetch_add(1, SeqCst) + 1;
    for &l in lists {
        if cover::stamp_parts() {
            // (`DILIH_TWIN_STAMP_PARTS`) The parts it was cut into at its waits too: they may
            // be sent alone.
            crate::list::each_host_list(l, |host| host.twin_seq.store(seq, SeqCst));
        } else if let Some(host) = crate::list::host_list(l) {
            host.twin_seq.store(seq, SeqCst);
        }
    }
    WAKE.notify_one();
}

/// A host list is reset (`DILIH_TWIN_STAMP_PARTS`): its stamp goes with what
/// it held, so that, taken from the pool as a part of another list, it
/// carries no stamp of its last use.
pub(crate) fn list_reset(stamp: &AtomicU64) {
    if cover::stamp_parts() {
        stamp.store(0, SeqCst);
    }
}

/// (`DILIH_TWIN_EARLY`) A submission of `runs` needing `needed` ([`needed`])
/// begins its preparing: unless a pass is known to cover it, the thread ahead
/// is asked for one now, beside the preparing. The ticket goes to
/// [`sync_from`]: a whole pass begun after it covers the submission.
pub(crate) fn early_pass(needed: u64) -> u64 {
    if !active() || !cover::early() {
        return NO_TICKET;
    }
    let ticket = cover::BEGUN.load(SeqCst);
    if !covered(OURS.load(SeqCst), needed, DONE_UPTO.load(SeqCst)) {
        let _g = WAKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cover::ASKED.store(true, SeqCst);
        WAKE.notify_one();
        cover::asked();
    }
    ticket
}

/// A step of ours wrote `len` bytes of title memory at `at` (`usize::MAX`:
/// where is not known).
pub(crate) fn ours(at: usize, len: usize) {
    if active() && (len == usize::MAX || contains(at as u64, len as u64)) {
        OURS.store(true, SeqCst);
    }
}

/// What a host submission of `runs` needs covered: the newest of their
/// stamps (0: not known, a pass is made).
pub(crate) fn needed(runs: &[&crate::host::HostList]) -> u64 {
    if !active() {
        return 0;
    }
    runs.iter().map(|r| r.twin_seq.load(SeqCst)).max().unwrap_or(0)
}

/// Whether a pass can be left out: no step of ours wrote since, the stamp is
/// known, and a complete pass began after the title submitted it.
fn covered(ours: bool, needed: u64, done_upto: u64) -> bool {
    !ours && needed != 0 && done_upto >= needed
}

/// Before a host submission that needs `needed` ([`needed`]): the pages the
/// CPU wrote in mirrored memory since the last pass go into the mirror,
/// unless a pass begun after the title's submission covered them.
pub(crate) fn sync(needed: u64) {
    sync_from(needed, NO_TICKET);
}

/// [`sync`] for a submission that asked for a pass early ([`early_pass`]):
/// a whole pass begun after `ticket` covers it too.
pub(crate) fn sync_from(needed: u64, ticket: u64) {
    if !active() {
        return;
    }
    let ours = OURS.swap(false, SeqCst);
    let is_covered = || {
        let by_stamp = covered(ours, needed, DONE_UPTO.load(SeqCst));
        let by_ticket = !by_stamp && cover::covered_by(ours, needed, 0, ticket, cover::WHOLE.load(SeqCst));
        if by_ticket {
            cover::by_ticket();
        }
        by_stamp || by_ticket
    };
    if is_covered() {
        count(at::COVERED, 1);
        return;
    }
    let began = Instant::now();
    let _one = PASS.lock().unwrap_or_else(|e| e.into_inner());
    if is_covered() {
        count(at::COVERED, 1);
        count(at::COVERED_LATE, 1);
    } else {
        cover::made(cover::why_not(ours, needed));
        pass(true);
        count(at::PASSES, 1);
    }
    count(at::PASS_US, began.elapsed().as_micros() as u64);
}

/// One pass over the mirror (the caller holds [`PASS`]); `spread`: its pieces
/// on several threads. False if the kernel refused some of it.
fn pass(spread: bool) -> bool {
    // Read before the kernel is asked: what the title wrote before these
    // submissions is in its answers.
    let seq = SEQ.load(SeqCst);
    let Some(m) = MIRROR.get() else { return true };
    // (`DILIH_TWIN_EARLY`) Numbered; a write of ours noted before it began is
    // in what it asks the kernel about.
    let number = cover::BEGUN.fetch_add(1, SeqCst) + 1;
    let ours = cover::early() && OURS.swap(false, SeqCst);
    let whole = pass_mirror(m, spread);
    if whole {
        DONE_UPTO.fetch_max(seq, SeqCst);
        cover::WHOLE.fetch_max(number, SeqCst);
    } else if ours {
        OURS.store(true, SeqCst);
    }
    whole
}

/// Our thread that makes a pass each time the title submits, ahead of the
/// host submissions (which run behind the title's): those then find theirs
/// covered ([`sync`]).
fn start_ahead() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("dilih-heap-mirror".into()).spawn(|| {
            loop {
                {
                    let mut g = WAKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    // (`DILIH_TWIN_ASKED_ONLY`) With the switch, only a submission's ask wakes it.
                    while cover::ahead_rests(cover::asked_only(), SEQ.load(SeqCst), DONE_UPTO.load(SeqCst), cover::ASKED.load(SeqCst)) {
                        g = WAKE.wait_timeout(g, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                    // (`DILIH_TWIN_EARLY`) The pass below begins after any ask made so far.
                    cover::ASKED.store(false, SeqCst);
                }
                let began = Instant::now();
                let whole = {
                    let _one = PASS.lock().unwrap_or_else(|e| e.into_inner());
                    let _zone = crate::timeline::span("heap mirror: a pass ahead");
                    pass(false)
                };
                count(at::AHEAD, 1);
                count(at::AHEAD_US, began.elapsed().as_micros() as u64);
                // Refused: not again at once (the submissions' own passes ask
                // meanwhile).
                if !whole {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "graphics heap mirror: no thread ahead; each submission makes its own pass (DILIH_HEAP_TWIN)");
        }
    });
}

/// The chunks, of `chunks` from `start`, that hold `[at, at + len)` (a `len`
/// of 0 counts as 1), as `first..=last`.
fn chunks_of(start: usize, chunks: usize, at: usize, len: usize) -> (usize, usize) {
    let first = (at - start) / CHUNK;
    let last = ((at + len.max(1) - 1 - start) / CHUNK).min(chunks - 1);
    (first.min(chunks - 1), last)
}

/// The card reads `[at, at + len)` from now on: its chunks are kept current.
pub(crate) fn note_read(at: u64, len: u64) {
    let Some(m) = holding(at, len.max(1)) else { return };
    let (first, last) = chunks_of(m.start, m.read.len(), at as usize, len as usize);
    for flag in &m.read[first..=last] {
        if !flag.load(Relaxed) {
            flag.store(true, SeqCst);
        }
    }
}

/// Runs of consecutive chunks among `n` for which `read(c)` holds, each at
/// most `most` long, as `(first, end)`.
fn runs_of(n: usize, read: impl Fn(usize) -> bool, most: usize) -> Vec<(usize, usize)> {
    let most = most.max(1);
    let mut out = Vec::new();
    let mut c = 0;
    while c < n {
        if !read(c) {
            c += 1;
            continue;
        }
        let first = c;
        while c < n && c - first < most && read(c) {
            c += 1;
        }
        out.push((first, c));
    }
    out
}

/// Notes in `upto` the asking each piece is now current to (0: refused, left
/// as it was); whether every piece was answered.
fn note_done(upto: &mut [u64], pieces: &[(usize, usize)], done: &[u64]) -> bool {
    let mut whole = true;
    for (&(first, end), &now) in pieces.iter().zip(done) {
        if now == 0 {
            whole = false;
        } else {
            upto[first..end].fill(now);
        }
    }
    whole
}

/// A pass over the mirror's read chunks, piece by piece; false if the kernel
/// refused a piece.
fn pass_mirror(m: &Mirror, spread: bool) -> bool {
    let mut upto = m.upto.lock().unwrap_or_else(|e| e.into_inner());
    let pieces = runs_of(m.read.len(), |c| m.read[c].load(Relaxed), PIECE);
    let since: Vec<u64> = pieces.iter().map(|&(a, b)| upto[a..b].iter().copied().min().unwrap_or(0)).collect();
    let done: Vec<AtomicU64> = pieces.iter().map(|_| AtomicU64::new(0)).collect();
    let one = |k: usize| {
        let (first, end) = pieces[k];
        let from = m.start + first * CHUNK;
        let to = (m.start + end * CHUNK).min(m.end);
        if let Some(now) = bring_up(m, from, to, since[k]) {
            done[k].store(now, SeqCst);
        }
    };
    if spread && pieces.len() > 1 {
        crate::land::each_view(false, pieces.len(), &one);
    } else {
        (0..pieces.len()).for_each(one);
    }
    let done: Vec<u64> = done.iter().map(|d| d.load(SeqCst)).collect();
    note_done(&mut upto, &pieces, &done)
}

/// Byte ranges to copy for written `pages` (64 KiB page numbers, each with a
/// bit per written 4 KiB part in `parts`), adjacent ones joined, cut to
/// `[from, to)`.
fn ranges_to_copy(pages: &[usize], parts: &[u16], from: usize, to: usize) -> Vec<(usize, usize)> {
    let page = crate::watch::PAGE;
    let part = page / 16;
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (&p, &bits) in pages.iter().zip(parts) {
        let mut bits = bits;
        while bits != 0 {
            let k = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let a = (p * page + k * part).max(from);
            let b = (p * page + (k + 1) * part).min(to);
            if a >= b {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.1 == a => last.1 = b,
                _ => out.push((a, b)),
            }
        }
    }
    out
}

/// The pages of `[from, to)` found written after asking `since`, with the
/// asking that answers now (`None`: the kernel refused).
fn written_since(from: usize, to: usize, since: u64) -> Option<(u64, Vec<usize>)> {
    let (now, pages) = crate::watch::writes(from, to, false)?;
    Some((now, pages.into_iter().filter(|&(_, w)| w > since).map(|(p, _)| p).collect()))
}

/// Copies what the CPU wrote in `[from, to)` since asking `since` into the
/// mirror; the asking it is current to now (`None`: refused).
fn bring_up(m: &Mirror, from: usize, to: usize, since: u64) -> Option<u64> {
    let asking = Instant::now();
    let Some((now, pages)) = written_since(from, to, since) else {
        count(at::REFUSED, 1);
        return None;
    };
    // Per page, its 4 KiB parts written since (the kernel's unit).
    let parts = crate::watch::parts_written(&pages.iter().map(|&p| (p, since)).collect::<Vec<_>>());
    count(at::ASK_US, asking.elapsed().as_micros() as u64);
    let mut copied = 0u64;
    for (a, b) in ranges_to_copy(&pages, &parts, from, to) {
        // SAFETY: committed private title memory and the mapped mirror at the
        // same offset; `[a, b)` lies in `[m.start, m.end)`.
        unsafe { std::ptr::copy_nonoverlapping(a as *const u8, (m.cpu + (a - m.start)) as *mut u8, b - a) };
        copied += (b - a).div_ceil(4096) as u64;
    }
    count(at::PAGES, copied);
    Some(now)
}

/// A step of ours just copied `len` bytes into title memory at `at`: the
/// mirror takes the same bytes now, if it holds them.
pub(crate) fn wrote_through(at: usize, len: usize) {
    let Some(m) = holding(at as u64, len as u64) else { return };
    // SAFETY: title memory just written and the mirror at the same offset.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, (m.cpu + (at - m.start)) as *mut u8, len) };
}

/// Whether constant buffer views in the mirror bind where the title wrote
/// them (`DILIH_CBV_ALIGN=1` with the mirror made).
#[inline]
pub(crate) fn cbv_direct() -> bool {
    active() && cbv_align_on()
}

/// The host GPU address of `bytes` of constants at title `address`, if they
/// can bind in the mirror as they are: 256-byte placed, inside it.
pub(crate) fn constants_gpu(address: u64, bytes: u64) -> Option<u64> {
    if !address.is_multiple_of(256) {
        return None;
    }
    let m = holding(address, bytes)?;
    let gpu = m.gpu + (address - m.start as u64);
    if !gpu.is_multiple_of(256) {
        return None;
    }
    note_read(address, bytes);
    Some(gpu)
}

/// Why [`constants_gpu`] would answer as it does, without its note of a read
/// (`crate::tablerepeat`, a count): 0 they bind in the mirror, 1 the address
/// is not 256-byte placed, 2 not inside the mirror, 3 the mirror's own
/// address is not 256-byte placed there.
pub(crate) fn constants_why(address: u64, bytes: u64) -> u8 {
    if !address.is_multiple_of(256) {
        return 1;
    }
    match holding(address, bytes) {
        None => 2,
        Some(m) if !(m.gpu + (address - m.start as u64)).is_multiple_of(256) => 3,
        Some(_) => 0,
    }
}

/// [`constants_gpu`] with the buffer, for a constant buffer view.
pub(crate) fn constants_at(address: u64, bytes: u64) -> Option<(ID3D12Resource, u64)> {
    let gpu = constants_gpu(address, bytes)?;
    Some((MIRROR.get()?.buffer.clone(), gpu))
}

/// A draw's descriptor table holding a constant buffer was rebuilt
/// (`rebuilt`) or used in place.
pub(crate) fn table_counted(rebuilt: bool) {
    count(if rebuilt { at::TABLES_REBUILT } else { at::TABLES_IN_PLACE }, 1);
}

/// For the frame-rate line (nothing without the switch).
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let f = frames.max(1.0);
    let c: [f64; at::N] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed) as f64 / f);
    let tables = c[at::TABLES_REBUILT] + c[at::TABLES_IN_PLACE];
    tracing::info!(
        "graphics heap mirror (DILIH_HEAP_TWIN{}), per frame: {:.0} dirty 4 KiB pages streamed ({:.2} MB); {:.1} passes before submissions \
         ({:.2} ms), {:.1} covered ({:.1} after waiting); write-watch asks {:.2} ms, {:.1} refused; ahead: {:.1} passes, {:.2} ms; \
         tables with constants: {:.0} rebuilt, {:.0} in place ({:.0} % rebuilt){}",
        if cbv_direct() { ", DILIH_CBV_ALIGN" } else { "" },
        c[at::PAGES],
        c[at::PAGES] * 4096.0 / f64::from(1 << 20),
        c[at::PASSES],
        c[at::PASS_US] / 1000.0,
        c[at::COVERED],
        c[at::COVERED_LATE],
        c[at::ASK_US] / 1000.0,
        c[at::REFUSED],
        c[at::AHEAD],
        c[at::AHEAD_US] / 1000.0,
        c[at::TABLES_REBUILT],
        c[at::TABLES_IN_PLACE],
        if tables > 0.0 { 100.0 * c[at::TABLES_REBUILT] / tables } else { 0.0 },
        cover::line(f),
    );
}

/// A buffer over `size` bytes of `heap` from `offset`, which shaders may read
/// and write.
fn buffer_in(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation in a live heap.
    unsafe { device.CreatePlacedResource(heap, offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

/// A buffer in the mirror over title memory `[at, end)` (64 KiB aligned), for
/// the title memory from `start` (`crate::port::place_in`): the card reads
/// and writes the mirror there.
pub(crate) fn place(device: &ID3D12Device, at: u64, end: u64, start: u64) -> windows::core::Result<crate::inplace::Placed> {
    let m = holding(at, end - at).ok_or_else(windows::core::Error::empty)?;
    note_read(at, end - at);
    let buffer = buffer_in(device, &m.heap, at - m.start as u64, end - at)?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(crate::inplace::Placed { buffer, heap: m.heap.clone(), gpu, bias: start - at })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_without_a_mirror() {
        // No test makes the mirror: every hot path's test says so.
        assert!(!active());
        assert!(!contains(0x3500_0000, 0x100));
        assert!(holding(0x3500_0000, 0x100).is_none());
        assert_eq!(needed(&[]), 0);
        assert!(!cbv_direct());
        assert_eq!(constants_gpu(0x3500_0000, 256), None);
        // Harmless when off.
        wrote_through(0x3500_0000, 0);
        ours(0, usize::MAX);
        note_read(0x3500_0000, 256);
        assert_eq!(early_pass(7), NO_TICKET);
        sync_from(7, 3);
        let stamp = AtomicU64::new(9);
        list_reset(&stamp);
        assert_eq!(stamp.load(SeqCst), u64::from(!cover::stamp_parts()) * 9);
    }

    #[test]
    fn spans() {
        assert!(within(0x1000, 0x3000, 0x1000, 0x2000));
        assert!(within(0x1000, 0x3000, 0x2fff, 1));
        assert!(!within(0x1000, 0x3000, 0x2fff, 2));
        assert!(!within(0x1000, 0x3000, 0xfff, 1));
        assert!(!within(0, 0, 0, 0), "end 0: no mirror");
        assert!(!within(0x1000, u64::MAX, u64::MAX - 1, 4), "no wrap past the top");
    }

    #[test]
    fn chunks_of_a_span() {
        let s = 0x3500_0000;
        assert_eq!(chunks_of(s, 8, s, 0), (0, 0));
        assert_eq!(chunks_of(s, 8, s, CHUNK), (0, 0));
        assert_eq!(chunks_of(s, 8, s, CHUNK + 1), (0, 1));
        assert_eq!(chunks_of(s, 8, s + CHUNK - 1, 2), (0, 1));
        // A mirror whose end is not a whole chunk: cut to its last.
        assert_eq!(chunks_of(s, 2, s + CHUNK, 4 * CHUNK), (1, 1));
    }

    #[test]
    fn runs_of_read_chunks() {
        let read = [false, true, true, true, false, true, false, false, true, true];
        let r = |c: usize| read[c];
        assert_eq!(runs_of(read.len(), r, usize::MAX), vec![(1, 4), (5, 6), (8, 10)]);
        assert_eq!(runs_of(read.len(), r, 2), vec![(1, 3), (3, 4), (5, 6), (8, 10)]);
        assert!(runs_of(4, |_| false, 16).is_empty());
        assert_eq!(runs_of(3, |_| true, 1), vec![(0, 1), (1, 2), (2, 3)]);
        assert_eq!(runs_of(3, |_| true, 0), vec![(0, 1), (1, 2), (2, 3)], "0 counts as 1");
    }

    #[test]
    fn refused_pieces_stay_behind() {
        let mut upto = vec![3; 6];
        assert!(!note_done(&mut upto, &[(0, 2), (3, 5)], &[9, 0]));
        assert_eq!(upto, vec![9, 9, 3, 3, 3, 3]);
        assert!(note_done(&mut upto, &[(2, 6)], &[11]));
        assert_eq!(upto, vec![9, 9, 11, 11, 11, 11]);
    }

    #[test]
    fn written_parts_become_joined_ranges() {
        let page = crate::watch::PAGE;
        let part = page / 16;
        // Page 2: parts 0, 1 and 15; page 3: part 0 (adjacent to page 2's last).
        let r = ranges_to_copy(&[2, 3], &[0b1000_0000_0000_0011, 1], 0, usize::MAX);
        assert_eq!(r, vec![(2 * page, 2 * page + 2 * part), (2 * page + 15 * part, 3 * page + part)]);
        // Cut to the span asked about; an empty cut is left out.
        let r = ranges_to_copy(&[2], &[u16::MAX], 2 * page + part / 2, 2 * page + part);
        assert_eq!(r, vec![(2 * page + part / 2, 2 * page + part)]);
        assert!(ranges_to_copy(&[2], &[1], 3 * page, 4 * page).is_empty());
        assert!(ranges_to_copy(&[2], &[0], 0, usize::MAX).is_empty());
        // A whole page is one range.
        assert_eq!(ranges_to_copy(&[5], &[u16::MAX], 0, usize::MAX), vec![(5 * page, 6 * page)]);
    }

    #[test]
    fn a_pass_is_left_out_only_when_covered() {
        assert!(covered(false, 5, 5));
        assert!(covered(false, 5, 7));
        assert!(!covered(false, 5, 4));
        assert!(!covered(true, 5, 9), "a step of ours wrote");
        assert!(!covered(false, 0, 9), "stamp not known");
    }

    #[test]
    fn cbv_switch_values() {
        assert_eq!(cbv_choice(None, true), (true, None), "on by default with the twin");
        assert_eq!(cbv_choice(None, false), (false, None), "quietly off without the twin");
        assert_eq!(cbv_choice(Some("0"), true), (false, None));
        assert_eq!(cbv_choice(Some(" 1 "), true), (true, None));
        assert!(!cbv_choice(Some("1"), false).0, "needs the twin");
        assert!(cbv_choice(Some("1"), false).1.is_some());
        let (on, note) = cbv_choice(Some("2"), true);
        assert!(on && note.is_some(), "other levels run as 1, said once");
        assert!(!cbv_choice(Some("2"), false).0);
    }
}
