//! (`DILIH_GUARDS_FAST=1|verify`, live; off unless set) [`super::guard`] notes under the guards'
//! lock what it makes read-only, as before, and changes the protections after letting the lock go.
//! Ported from HotScarlett's `VICTORY_GUARDS_FAST` arming half (`arm`, `arm_deferred`,
//! `claim_arming`; HotScarlett/HotDaduska).
//!
//! **Why.** Each change of protection is some 28 us (every processor is told to forget the
//! pages), and the asking made them holding the guards' lock, which the title's write faults and
//! every other asking wait for (AO207: `guard` on the submitting thread, and the lock's waits).
//!
//! **What changes.** A run of written blocks the asking makes read-only again is claimed in
//! [`ARMING`], noted protected and clean (and in [`super::PROTECTED`]) under the lock, and made
//! read-only after the lock is let go, before `guard` returns ([`Arming`]). A run whose blocks
//! show a page that is shown elsewhere too, or that lies in the runtime's books alone, goes as
//! before ([`super::protect`]), as does everything with the load-read meter on.
//!
//! **Why no write is missed, and nothing is left read-only unknown.**
//! - A write before the protection lands lands before the caller's copy (the blocks are told as
//!   written by this asking, and noted in the journal after it returns); one after faults.
//! - Until the protection has landed a claimed block is taken for written by everyone else: the
//!   guard's first look, its written blocks, and every publishing look at [`ARMING`] (and at
//!   [`FIXING`]), so no other asking calls it clean meanwhile.
//! - Whoever would make such a block writable or forget it under the lock (`unguard`, a change of
//!   mapping, a kernel read) takes it out of the protected set first, and that waits while its
//!   [`ARMING`] bit is set (the asking needs no lock for that: no deadlock; and the asking lets
//!   every claim go before it takes the lock again). So no read-only protection lands after the
//!   block was opened.
//! - A fault opening a block without the lock ([`super::LOOSE`]) may come at any time (one held up
//!   in the handler since an earlier guard of the block): the asking sets [`ARMING`], then leaves
//!   out the blocks with `LOOSE`; the fault sets `LOOSE`, then waits while `ARMING` is set. Of the
//!   two, one sees the other (`SeqCst`), so no read-only protection lands after the fault's
//!   opening (HotScarlett's `claim_arming`: their stress test crashed 2 of 5 runs without it).
//! - A run that cannot be made read-only is tried block by block; a block that still fails is
//!   [`FIXING`] (taken for written) until the asking has the lock again and takes it out of the
//!   protected and clean sets: told as written at every asking, and guarded again by a later one.
//!
//! **`=verify`.** As `1`, and after each asking's protections landed, under the lock: every block
//! it armed that the books still call protected and clean (and no fault is opening) must be
//! read-only, and every one the books opened since must not be left read-only by us. Counted
//! (**must be 0**), said at most 16 times.
//!
//! Live: read once per asking ([`super::guard`]); an asking begun under one value ends under it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use super::{BLOCK, Bits, Guards, LOOSE, PROTECTED, guards};

pub(super) const OFF: u64 = 0;
pub(super) const ON: u64 = 1;
pub(super) const VERIFY: u64 = 2;

fn read(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

static S: crate::live::Switch = crate::live::Switch::new("DILIH_GUARDS_FAST", read);

/// The mode now (off with the load-read meter, which counts on nothing of the protections it
/// looked at under the lock changing after).
pub(super) fn mode() -> u64 {
    static METER: OnceLock<bool> = OnceLock::new();
    if *METER.get_or_init(|| cfg!(feature = "diagnostics") && std::env::var("DILIH_LOAD_READ_METER").is_ok_and(|v| v.trim() == "1")) {
        return OFF;
    }
    S.get()
}

/// Blocks an asking noted read-only and clean whose protection it is changing without the lock.
pub(super) static ARMING: Bits = Bits::new();
/// Blocks an asking could not make read-only without the lock, until it has the lock again.
pub(super) static FIXING: Bits = Bits::new();

/// Of a word of blocks: those taken for written whatever the books say.
pub(super) fn unsure(word: usize) -> u64 {
    ARMING.word(word) | FIXING.word(word)
}

/// Whether a block of `[first, last)` is being armed or fixed.
pub(super) fn any(first: usize, last: usize) -> bool {
    ARMING.any(first, last) || FIXING.any(first, last)
}

/// Waits until no asking is changing `block`'s protection without the lock (the caller may
/// hold the guards' lock: the asking does not need it meanwhile).
pub(super) fn wait_armed(block: usize) {
    if !ARMING.any(block, block + 1) {
        return;
    }
    count(C_WAITS, 1);
    let mut spins = 0u32;
    while ARMING.any(block, block + 1) {
        spins += 1;
        if spins < 256 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
}

/// An asking's runs noted read-only whose protection is still to change: changed by
/// [`Arming::flush`], at the latest when dropped. Never held while the guards' lock is waited
/// for (whoever holds it may be waiting for these).
pub(super) struct Arming {
    runs: Vec<(usize, usize)>,
    on: bool,
    verify: bool,
}

impl Arming {
    pub(super) fn new(mode: u64) -> Arming {
        Arming { runs: Vec::new(), on: mode != OFF, verify: mode == VERIFY }
    }

    /// Whether this asking arms after the lock.
    pub(super) fn on(&self) -> bool {
        self.on
    }

    /// The protections noted so far, changed (call with the guards' lock let go).
    pub(super) fn flush(&mut self) {
        if self.runs.is_empty() {
            return;
        }
        let runs = std::mem::take(&mut self.runs);
        arm_deferred(&runs);
        if self.verify {
            verify(&runs);
        }
    }
}

impl Drop for Arming {
    fn drop(&mut self) {
        self.flush();
    }
}

/// (Under the lock) Makes `[from, to)` read-only: noted now and changed when `arming` is flushed,
/// or as before ([`super::protect`]) where that cannot be.
pub(super) fn arm(g: &mut Guards, from: usize, to: usize, arming: &mut Arming) {
    if crate::inplace::shown_twice(from, to) || super::ALIAS_SEEN.any(from, to) || super::soft_any(from * BLOCK, (to - from) * BLOCK) {
        count(C_LOCKED, 1);
        super::protect(g, from, to);
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    for (a, b) in claim(from, to) {
        (a..b).for_each(|block| PROTECTED.set(block));
        g.protected.insert_all(a..b);
        g.clean.insert_all(a..b);
        if super::view_known() {
            (a..b).for_each(|block| super::VIEWED.set(block));
        }
        arming.runs.push((a, b));
    }
}

/// Of `[from, to)`, the runs this asking may make read-only, their [`ARMING`] bits set: blocks a
/// fault is opening without the lock are let go again and left as they are (told as written by
/// this asking already).
fn claim(from: usize, to: usize) -> Vec<(usize, usize)> {
    (from..to).for_each(|block| ARMING.set(block));
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for block in from..to {
        if LOOSE.any(block, block + 1) {
            ARMING.clear(block);
            count(C_LEFT_LOOSE, 1);
            continue;
        }
        match runs.last_mut() {
            Some((_, end)) if *end == block => *end = block + 1,
            _ => runs.push((block, block + 1)),
        }
    }
    runs
}

/// Read-only `[from, to)`; whether it is (a protection not ours put back as it was).
fn set_read_only(from: usize, to: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READONLY, &mut old) } != 0;
    if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        // SAFETY: as above, as it was.
        unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
        return false;
    }
    done
}

/// The protections [`arm`] noted; what cannot be made read-only is taken out of the books under
/// the lock.
fn arm_deferred(runs: &[(usize, usize)]) {
    let at = Instant::now();
    let mut failed: Vec<usize> = Vec::new();
    for &(from, to) in runs {
        count(C_RUNS, 1);
        count(C_BLOCKS, (to - from) as u64);
        if !set_read_only(from, to) {
            for block in from..to {
                if to - from == 1 || !set_read_only(block, block + 1) {
                    FIXING.set(block);
                    failed.push(block);
                }
            }
        }
        for block in from..to {
            ARMING.clear(block);
        }
    }
    count(C_NS, at.elapsed().as_nanos() as u64);
    if !failed.is_empty() {
        count(C_FAILED, failed.len() as u64);
        let g = guards();
        for &block in &failed {
            // (Opened or forgotten meanwhile: left as that left it.)
            if g.protected.remove(block) {
                g.clean.remove(block);
                PROTECTED.clear(block);
            }
            FIXING.clear(block);
        }
    }
    line_if_due();
}

/// (Verify) Under the lock: what `runs` armed is read-only where the books call it clean, and not
/// read-only where they opened it since.
fn verify(runs: &[(usize, usize)]) {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, PAGE_READONLY, VirtualQuery};
    let g = guards();
    let mut bad = 0u64;
    for &(from, to) in runs {
        for block in from..to {
            // SAFETY: plain data filled in by the query.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a valid out pointer of the right size.
            if unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) } == 0 {
                continue;
            }
            let read_only = info.Protect == PAGE_READONLY;
            let clean = g.protected.contains(block) && g.clean.contains(block) && !super::loose_unsettled(block, block + 1);
            let open = !g.protected.contains(block) && !PROTECTED.any(block, block + 1) && !super::loose_unsettled(block, block + 1);
            if (clean && !read_only) || (open && read_only) {
                bad += 1;
            }
        }
    }
    drop(g);
    count(C_CHECKED, runs.len() as u64);
    count(C_BAD, bad);
    if bad > 0 && BAD_EVER.fetch_add(bad, Relaxed) < 16 {
        tracing::warn!(bad, "DILIH_GUARDS_FAST=verify: armed blocks whose protection does not match the books (MUST NOT HAPPEN)");
    }
}

/// Runs armed after the lock, their blocks, ns changing them, blocks failed (fixed under the
/// lock), runs that went the locked way, blocks left to a loose fault, openers that waited for
/// an arming; verify: runs checked, blocks whose protection did not match the books.
const C_RUNS: usize = 0;
const C_BLOCKS: usize = 1;
const C_NS: usize = 2;
const C_FAILED: usize = 3;
const C_LOCKED: usize = 4;
const C_LEFT_LOOSE: usize = 5;
const C_WAITS: usize = 6;
const C_CHECKED: usize = 7;
const C_BAD: usize = 8;
const COUNTS_N: usize = 9;
static COUNTS: [AtomicU64; COUNTS_N] = [const { AtomicU64::new(0) }; COUNTS_N];
static BAD_EVER: AtomicU64 = AtomicU64::new(0);

fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

/// The line, when 5 s have gone by since the last.
fn line_if_due() {
    static DUE: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<Instant> = OnceLock::new();
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let due = DUE.load(Relaxed);
    if ms < due || DUE.compare_exchange(due, ms + 5000, Relaxed, Relaxed).is_err() {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed));
    let c: [u64; COUNTS_N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if due == 0 || frames == 0 {
        return;
    }
    let n = |v: u64| v as f64 / frames as f64;
    tracing::info!(
        "guards armed after the lock (DILIH_GUARDS_FAST={}), per frame over 5 s: {:.1} runs, {:.1} blocks, {:.2} ms changing them; \
         {:.1} blocks failed and fixed under the lock; {:.1} runs the locked way (shown elsewhere / soft); {:.1} blocks left to a loose \
         fault; {:.1} openers waited for an arming; verify: {:.1} runs checked, {:.1} blocks not as the books say ({} since the start; MUST BE 0)",
        if S.get() == VERIFY { "verify" } else { "1" },
        n(c[C_RUNS]),
        n(c[C_BLOCKS]),
        c[C_NS] as f64 / 1e6 / frames as f64,
        n(c[C_FAILED]),
        n(c[C_LOCKED]),
        n(c[C_LEFT_LOOSE]),
        n(c[C_WAITS]),
        n(c[C_CHECKED]),
        n(c[C_BAD]),
        BAD_EVER.load(Relaxed),
    );
}

/// Blocks whose protection did not match the books, since the start (for tests).
#[cfg(test)]
pub(super) fn bad_ever() -> u64 {
    BAD_EVER.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_as_modes() {
        assert_eq!(read(None), OFF);
        assert_eq!(read(Some("1")), ON);
        assert_eq!(read(Some("verify")), VERIFY);
    }

    /// Blocks far from any memory a test maps.
    const AT: usize = (1 << 46) / BLOCK + 40 * 64;

    #[test]
    fn a_claim_leaves_out_what_a_loose_fault_holds() {
        LOOSE.set(AT + 2);
        let runs = claim(AT, AT + 5);
        assert_eq!(runs, [(AT, AT + 2), (AT + 3, AT + 5)]);
        assert!(ARMING.any(AT, AT + 2) && !ARMING.any(AT + 2, AT + 3) && ARMING.any(AT + 3, AT + 5));
        (AT..AT + 5).for_each(|b| ARMING.clear(b));
        LOOSE.clear(AT + 2);
        assert!(!any(AT, AT + 5));
    }

    #[test]
    fn an_opener_waits_for_the_arming() {
        use std::sync::atomic::AtomicBool;
        let b = AT + 9;
        ARMING.set(b);
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                wait_armed(b);
                done.store(true, Relaxed);
            });
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!done.load(Relaxed), "went on with the arming under way");
            ARMING.clear(b);
        });
        assert!(done.load(Relaxed));
    }
}
