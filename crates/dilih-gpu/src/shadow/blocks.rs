//! (`DILIH_TAKE_BLOCKS=1`; off by default. `=verify`: as `=1`, and a sample of
//! what it leaves out is looked at on the card) A copy in the card's memory
//! sends up only the 4 KiB blocks whose bytes the title changed.
//!
//! **What it does.** A refresh hands [`super::Shadow::take`] the runs of title
//! memory the write watch found written since the copy last took them (the
//! journal's 64 KiB pages, cut to the 4 KiB parts the kernel named,
//! `DILIH_PAGE_PARTS`), each marked `known` when the copy held it before. Of
//! such a run in a copy with two sides, today every byte is copied into the
//! CPU's side and all of it goes to the card before the next submission (and
//! its pieces are hashed again there). With the switch, the run is read and
//! each 4 KiB block of it compared with the CPU's side: a block that holds the
//! same bytes is left as it is, and nothing of it is sent; one that differs is
//! copied whole and sent, as before. This is what `DILIH_LAND_ECHO` (on) does
//! already for the pages a landing of shader writes was noted in; the switch
//! does it for every page ([`super::Shadow::take_landed`] with `all`).
//!
//! Ported from Darner (PR #340, "Upload only changed 4 KiB blocks on card
//! copies", `DARNER_TAKE_BLOCKS`, GPL-3.0; Darner names ProjectLeonida/mandy
//! as its source), rewritten.
//!
//! **Why no byte the title changed is left out.** The blocks to send are found
//! from what the title wrote: the watch names the pages (unchanged), and a
//! block of them is left out only when title memory holds, byte for byte,
//! what the CPU's side holds. The CPU's side is what the card's side holds,
//! for every range a refresh takes:
//! - every byte that goes into the CPU's side is put in the copy's `dirty`,
//!   which goes to the card before the next submission's lists run;
//! - what shaders were declared to write comes back into title memory and the
//!   CPU's side alike (the landing), so both sides agree there again;
//! - ranges shaders of a submission not yet copied back may be writing
//!   (`pending`) are never taken by a refresh: it asks gap by gap around them,
//!   and what the title wrote there is put in under the writes
//!   (`merge_under_writes`), not here;
//! - pages the copy never took (`known` false) go up whole, as before.
//!
//! So where the title's block equals the CPU's side, it equals the card's,
//! and a whole send would have written the bytes the card has. A title write
//! that comes while the block is read is found by the next asking (the watch
//! was reset when it answered, before the read), as for a whole copy.
//!
//! **Shader writes into the same copy.** Declared and landed: both sides hold
//! them, and a block the title did not change is left (`DILIH_LAND_ECHO`'s
//! case). In flight: not taken (above). Declared but not yet found by a compare
//! (`DILIH_LAZY_COMPARE` leaves cold pieces out for up to a round of its
//! sweep), or not declared at all: the card holds bytes the CPU's side does not;
//! a block the title did not change keeps them, where a whole send put the
//! title's older bytes over them ("lost under the send", `host/partial.rs`). A
//! copy whose shader writes stay on the card by design (`DILIH_WC_NO_BACK`,
//! `DILIH_COHERENT_SET`: the copy's `left`) is never taken in blocks: there a
//! block the title wrote back to what the CPU's side holds would keep the
//! shader's value. Nor is a copy that sends only changed dwords already
//! (`changes_only`, `DILIH_SEND_CHANGED`), nor any while `DILIH_UPCOPY_CHECK=1`.
//!
//! **The one case a whole send is right and this is not**: the title writes,
//! over a shader's write that has not come back yet (lazy compare, or not
//! declared), exactly the bytes the CPU's side holds there. On the console the
//! title's write is the last; here the card keeps the shader's. `=verify` counts
//! the words that case needs (and more): of a sample of the takes, the blocks
//! left out are looked at on the card by the up-copy check's pass, in the list
//! that sends, ahead of the sends (`crate::host::upcheck::note_kept`). A word
//! of the card that is not the CPU side's is one a whole send would have
//! changed and this did not: the line's "differ" must stay 0, or near it.
//!
//! The hashes the compare after a submission rests on stay right: a piece
//! nothing was sent to keeps its hash, and the card's bytes there are the same.
//!
//! A line every 5 s (log target `dilih_gpu::host`): takes, copies, MB compared,
//! sent and left, the time in them on all threads, and with `=verify` the
//! sample.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// 0 off, 1 on, 2 on and verified (`DILIH_TAKE_BLOCKS`; live, `crate::live`).
///
/// Changed while the title runs: each take reads it once ([`on`]) and goes
/// by blocks or whole; either way what goes into the CPU's side is sent, so
/// the CPU's side stays what the card holds, the ground the other way stands
/// on (above): takes of one frame may go either way. `verify` stays as the
/// run started ([`verify`]).
fn mode() -> u8 {
    static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_TAKE_BLOCKS", |v| u64::from(parse(v)));
    static TOLD: OnceLock<()> = OnceLock::new();
    let m = MODE.get() as u8;
    if m != 0 {
        TOLD.get_or_init(|| {
            tracing::info!(
                target: "dilih_gpu::host",
                "copies in the card's memory send up only the 4 KiB blocks the title changed (DILIH_TAKE_BLOCKS={})",
                if m == 2 { "verify" } else { "1" }
            );
        });
    }
    m
}

fn parse(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some(v) if v.eq_ignore_ascii_case("verify") => 2,
        _ => 0,
    }
}

/// Whether takes of copies in the card's memory go by 4 KiB blocks.
pub(super) fn on() -> bool {
    mode() != 0
}

/// Whether a sample of the blocks left out is looked at on the card
/// (`DILIH_TAKE_BLOCKS=verify`): the up-copy check's looks are recorded.
/// As the run started: a look is recorded for every note made (a live change
/// to `verify` counts as `1`, one away from it leaves the looks on, with
/// nothing left out to note while off).
pub(crate) fn verify() -> bool {
    static START: OnceLock<bool> = OnceLock::new();
    *START.get_or_init(|| parse(std::env::var("DILIH_TAKE_BLOCKS").ok().as_deref()) == 2)
}

/// Since the last line: takes, bytes compared, bytes sent, nanoseconds; with
/// `=verify`: bytes of left blocks noted for a look, bytes looked at, words
/// that differ, looks.
static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const TAKES: usize = 0;
const COMPARED: usize = 1;
const SENT: usize = 2;
const NANOS: usize = 3;
const NOTED: usize = 4;
const LOOKED: usize = 5;
const DIFFER: usize = 6;
const LOOKS: usize = 7;

/// The copies taken since the last line (by number).
static COPIES: Mutex<Option<HashSet<u64>>> = Mutex::new(None);

/// The first words found to differ since the last line.
static SOME: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Every this many takes, one is sampled for a look (`=verify`).
const SAMPLE_EVERY: u64 = 16;
/// At most this much of one take is noted for a look.
const SAMPLE_MOST: usize = 1 << 20;
/// At most this much is noted for looks between two lines.
const SAMPLE_BUDGET: u64 = 32 << 20;

/// What a take of `copy` did: `compared` bytes, `sent` of them, in `nanos`.
pub(super) fn taken(copy: u64, compared: usize, sent: usize, nanos: u64) {
    STATS[TAKES].fetch_add(1, Relaxed);
    STATS[COMPARED].fetch_add(compared as u64, Relaxed);
    STATS[SENT].fetch_add(sent as u64, Relaxed);
    STATS[NANOS].fetch_add(nanos, Relaxed);
    COPIES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(copy);
    line();
}

/// (`=verify`) What the look at left blocks found: `bytes` looked at, `words`
/// of the card that are not the CPU side's, and of the first, where.
pub(crate) fn looked(span: (u64, u64), bytes: usize, words: u32, at: u32, card: u32, cpu: u32) {
    STATS[LOOKED].fetch_add(bytes as u64, Relaxed);
    STATS[LOOKS].fetch_add(1, Relaxed);
    if words == 0 {
        return;
    }
    STATS[DIFFER].fetch_add(u64::from(words), Relaxed);
    let mut some = SOME.lock().unwrap_or_else(|e| e.into_inner());
    if some.len() < 4 {
        some.push(format!(
            "{words} words of {:#x}+{:#x} from +{at:#x} (card {card:#x}, CPU's side {cpu:#x})",
            span.0, span.1
        ));
    }
}

/// The blocks a take leaves out, kept for a look when the take is sampled
/// (`=verify`).
pub(super) struct Kept {
    sampled: bool,
    blocks: Vec<(usize, Vec<u8>)>,
    bytes: usize,
}

impl Kept {
    /// For a take, in blocks if `all`; sampled with `=verify`, every
    /// [`SAMPLE_EVERY`]th one in blocks while the budget lasts.
    pub(super) fn new(all: bool) -> Kept {
        static N: AtomicU64 = AtomicU64::new(0);
        let sampled = all
            && verify()
            && N.fetch_add(1, Relaxed).is_multiple_of(SAMPLE_EVERY)
            && STATS[NOTED].load(Relaxed) < SAMPLE_BUDGET;
        Kept { sampled, blocks: Vec::new(), bytes: 0 }
    }

    /// The block at offset `at` of the copy was left out: the CPU's side (and
    /// title memory) hold `held` there.
    pub(super) fn keep(&mut self, at: usize, held: &[u8]) {
        if !self.sampled || self.bytes + held.len() > SAMPLE_MOST {
            return;
        }
        self.bytes += held.len();
        match self.blocks.last_mut() {
            Some((a, b)) if *a + b.len() == at => b.extend_from_slice(held),
            _ => self.blocks.push((at, held.to_vec())),
        }
    }

    /// The take is done; `sent`: it put something in the copy's `dirty`, so the
    /// copy is among those the next send list takes, and the look is made
    /// there, ahead of the sends.
    pub(super) fn note(self, copy: u64, sent: bool) {
        if !sent || self.blocks.is_empty() {
            return;
        }
        STATS[NOTED].fetch_add(self.bytes as u64, Relaxed);
        for (at, held) in self.blocks {
            crate::host::upcheck::note_kept(copy, at, &held);
        }
    }
}

/// Every 5 s: what the takes did.
fn line() {
    static SAID: AtomicU64 = AtomicU64::new(0);
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let said = SAID.load(Relaxed);
    if said == 0 {
        // (The first take starts the window.)
        let _ = SAID.compare_exchange(0, now.max(1), Relaxed, Relaxed);
        FRAME.store(crate::frame::current(), Relaxed);
        return;
    }
    if now < said + 5000 || SAID.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed)).max(1) as f64;
    let take = |i: usize| STATS[i].swap(0, Relaxed);
    let (takes, compared, sent, nanos) = (take(TAKES), take(COMPARED), take(SENT), take(NANOS));
    let copies = COPIES.lock().unwrap_or_else(|e| e.into_inner()).take().map_or(0, |c| c.len());
    let mb = |b: u64| b as f64 / f64::from(1 << 20);
    let secs = (now - said) as f64 / 1000.0;
    tracing::info!(
        target: "dilih_gpu::host",
        "4 KiB blocks of copies in the card's memory in {secs:.1} s (DILIH_TAKE_BLOCKS): {takes} takes of {copies} copies, \
         {:.1} MB compared, {:.1} MB sent up, {:.1} MB left as the card has it; {:.1} ms in them on all threads; per frame \
         {:.2} MB sent, {:.2} MB left, {:.2} ms",
        mb(compared),
        mb(sent),
        mb(compared - sent),
        nanos as f64 / 1e6,
        mb(sent) / frames,
        mb(compared - sent) / frames,
        nanos as f64 / 1e6 / frames,
    );
    if verify() {
        let (noted, looked, differ, looks) = (take(NOTED), take(LOOKED), take(DIFFER), take(LOOKS));
        let some = std::mem::take(&mut *SOME.lock().unwrap_or_else(|e| e.into_inner()));
        let say = format!(
            "4 KiB blocks, verify (DILIH_TAKE_BLOCKS=verify): {:.1} MB of blocks left out noted for a look, {:.1} MB looked at \
             on the card in {looks} looks; {differ} words there are not the CPU side's (a whole send would have put other \
             bytes there; must be 0 or near it){}{}",
            mb(noted),
            mb(looked),
            if some.is_empty() { "" } else { ": " },
            some.join(", ")
        );
        if differ == 0 {
            tracing::info!(target: "dilih_gpu::host", "{say}");
        } else {
            tracing::warn!(target: "dilih_gpu::host", "{say}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{KERNEL_PAGE, Shadow, joined};

    /// Title memory of `pages` kernel pages on a page line, all `fill`, and a
    /// copy with two sides of it whose CPU side holds the same.
    struct Room {
        room: Vec<u8>,
        title: usize,
        side: Vec<u8>,
        copy: std::sync::Arc<Shadow>,
    }

    fn room(pages: usize, fill: u8) -> Room {
        let room = vec![fill; (pages + 1) * KERNEL_PAGE];
        let title = (room.as_ptr() as usize).next_multiple_of(KERNEL_PAGE);
        let mut side = vec![fill; pages * KERNEL_PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        Room { room, title, side, copy }
    }

    impl Room {
        fn write(&self, offset: usize, value: u8) {
            assert!(offset < self.room.len() - (self.title - self.room.as_ptr() as usize));
            // SAFETY: inside `room` (asserted).
            unsafe { ((self.title + offset) as *mut u8).write_volatile(value) }
        }

        /// Takes title offsets `[a, b)` in blocks; what goes up, joined.
        fn take(&self, a: usize, b: usize) -> Vec<(usize, usize)> {
            self.copy.take_landed(self.title + a, self.title + b, true);
            let mut dirty = self.copy.take_dirty();
            dirty.sort_unstable();
            joined(dirty)
        }
    }

    fn part(a: usize, b: usize) -> (usize, usize) {
        (a * KERNEL_PAGE, b * KERNEL_PAGE)
    }

    #[test]
    fn the_switch_reads_one_verify_or_nothing() {
        assert_eq!(super::parse(None), 0);
        assert_eq!(super::parse(Some("0")), 0);
        assert_eq!(super::parse(Some("1")), 1);
        assert_eq!(super::parse(Some(" verify")), 2);
        assert_eq!(super::parse(Some("VERIFY")), 2);
        assert_eq!(super::parse(Some("yes")), 0);
    }

    /// Only the blocks whose bytes the title changed go up; the CPU's side
    /// takes them; a second take of the same finds nothing.
    #[test]
    fn only_the_blocks_the_title_changed_go_up() {
        let r = room(6, 7);
        r.write(KERNEL_PAGE + 100, 9);
        r.write(4 * KERNEL_PAGE + 4095, 9);
        assert_eq!(r.take(0, 6 * KERNEL_PAGE), [part(1, 2), part(4, 5)]);
        assert_eq!(r.side[KERNEL_PAGE + 100], 9);
        assert_eq!(r.side[4 * KERNEL_PAGE + 4095], 9);
        assert_eq!(r.take(0, 6 * KERNEL_PAGE), []);
        drop(r.room);
    }

    /// A write of the value already held sends nothing; changed blocks that
    /// follow each other go up as one range.
    #[test]
    fn the_same_value_sends_nothing_and_neighbours_join() {
        let r = room(5, 3);
        r.write(10, 3);
        r.write(2 * KERNEL_PAGE, 4);
        r.write(3 * KERNEL_PAGE + 7, 4);
        assert_eq!(r.take(0, 5 * KERNEL_PAGE), [part(2, 4)]);
        drop(r.room);
    }

    /// A take of a range that begins and ends inside blocks compares and
    /// sends only what lies in the range: no byte of it that changed is left,
    /// and none outside it is taken.
    #[test]
    fn a_range_inside_blocks_is_taken_to_its_ends() {
        let r = room(3, 0);
        // Outside the range (before and after), and inside it at both ends.
        r.write(99, 1);
        r.write(100, 2);
        r.write(2 * KERNEL_PAGE + 49, 3);
        r.write(2 * KERNEL_PAGE + 50, 4);
        let sent = r.take(100, 2 * KERNEL_PAGE + 50);
        assert_eq!(sent, [(100, KERNEL_PAGE), (2 * KERNEL_PAGE, 2 * KERNEL_PAGE + 50)]);
        assert_eq!((r.side[99], r.side[100]), (0, 2));
        assert_eq!((r.side[2 * KERNEL_PAGE + 49], r.side[2 * KERNEL_PAGE + 50]), (3, 0));
        drop(r.room);
    }

    /// Against the whole copy (what the switch off does): after any mix of
    /// writes, the CPU's side ends as title memory either way, and every byte
    /// where the two sides differed before the take lies in a range sent up.
    #[test]
    fn no_changed_byte_is_left_out() {
        const PAGES: usize = 40;
        let r = room(PAGES, 0);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..8 {
            let before = r.side.clone();
            for _ in 0..(round * 7 + 3) {
                let at = next() as usize % (PAGES * KERNEL_PAGE);
                // Values 0..4: often the value held already.
                r.write(at, (next() % 4) as u8);
            }
            let (a, b) = (next() as usize % 1000, PAGES * KERNEL_PAGE - next() as usize % 1000);
            // SAFETY: inside `room`.
            let title = unsafe { std::slice::from_raw_parts(r.title as *const u8, PAGES * KERNEL_PAGE) }.to_vec();
            let sent = r.take(a, b);
            assert_eq!(r.side[a..b], title[a..b], "round {round}: the CPU's side is title memory");
            for at in a..b {
                if before[at] != title[at] {
                    assert!(sent.iter().any(|&(x, y)| x <= at && at < y), "round {round}: byte {at:#x} changed and was left");
                }
            }
            // Nothing sent outside the range, and only whole blocks or the
            // range's ends.
            for &(x, y) in &sent {
                assert!(a <= x && y <= b);
                assert!(x == a || x.is_multiple_of(KERNEL_PAGE));
                assert!(y == b || y.is_multiple_of(KERNEL_PAGE));
            }
        }
        drop(r.room);
    }

    /// Pages a landing was noted in are looked at as before (their bits go),
    /// and with blocks every other page too.
    #[test]
    fn landings_are_looked_at_as_before() {
        let r = room(4, 5);
        r.copy.note_landing(0, 4 * KERNEL_PAGE);
        r.write(3 * KERNEL_PAGE + 1, 6);
        assert_eq!(r.take(0, 4 * KERNEL_PAGE), [part(3, 4)]);
        // The bits went: without blocks, the pages go up whole now.
        r.copy.take_landed(r.title, r.title + 4 * KERNEL_PAGE, false);
        assert_eq!(joined(r.copy.take_dirty()), [part(0, 4)]);
        drop(r.room);
    }

    /// The sample keeps blocks that follow each other as one, and up to its
    /// most.
    #[test]
    fn the_sample_joins_and_stops_at_its_most() {
        let mut kept = super::Kept { sampled: true, blocks: Vec::new(), bytes: 0 };
        let block = vec![1u8; KERNEL_PAGE];
        kept.keep(0, &block);
        kept.keep(KERNEL_PAGE, &block);
        kept.keep(3 * KERNEL_PAGE, &block);
        assert_eq!(kept.blocks.iter().map(|(a, b)| (*a, b.len())).collect::<Vec<_>>(), [(0, 2 * KERNEL_PAGE), (3 * KERNEL_PAGE, KERNEL_PAGE)]);
        for k in 4..300 {
            kept.keep(k * KERNEL_PAGE, &block);
        }
        assert_eq!(kept.bytes, super::SAMPLE_MOST);
        let mut off = super::Kept { sampled: false, blocks: Vec::new(), bytes: 0 };
        off.keep(0, &block);
        assert!(off.blocks.is_empty());
    }
}
