//! How much of the title's list recording repeats from frame to frame
//! (`DILIH_LIST_REPEAT_COUNT=1`; live, off unless `1`). A count, nothing
//! else: no call is translated differently.
//!
//! Why: translating a list call costs about 2.9 us of processor time, flat,
//! with no hot spot left to cut (AO187), 58,000-65,000 times a frame. If the
//! title records the same words again every frame, a recording translated
//! once could be used again. This says how much there is to win before any
//! of that is built.
//!
//! What is counted, from the words the title's calls wrote down
//! (`crate::list::thin`), as the translating threads take each piece:
//! - **Recordings** (one title list from its reset to its close), hashed at
//!   three levels with their kind, words and calls:
//!   1. *word for word*: every word (but our own boxes' addresses);
//!   2. *but for places*: as 1 without the words that only say where
//!      something lies and move when the title allocates anew: descriptor
//!      table handles, root view addresses, vertex and index buffer
//!      addresses, offsets into buffers, and the addresses and values of
//!      memory writes and waits ([`Class`]);
//!   3. *by their calls alone*: which calls and how long, any arguments;
//!   4. *but for places, with the same tables*: as 2, and the records of
//!      every descriptor table made anew for its draws (`State::tables`'
//!      fresh tables: their number of entries and the hash of their records
//!      that translation makes anyway, [`input`]) were the same too. Tables
//!      read in place, the memory behind addresses and the host copies are
//!      not in it: the one input beyond the words that costs nothing to see.
//! - **Draw groups**: a draw (or dispatch, or indirect execution) with the
//!   calls since the one before; what is left at a recording's end is a
//!   group too. Levels 1 and 2. A group's translation also depends on what
//!   was set before it, so this is the most a finer reuse could find.
//!
//! Each is looked up among those of the frames before: the same hash in the
//! last 1, 2 and 8 frames (and in its own frame). A recording's frame is the
//! title's present count when it was begun.
//!
//! Cost: one pass over a piece's words before it is translated (two
//! multiplications a word, three more a call), a probe of two words in a
//! table per draw group and level, one lock per piece and per recording.
//! The line says what it cost. Memory, from the first use on: [`SLOTS`]
//! words for the draw groups (8 MiB) and at most [`MOST`] hashes a level for
//! the recordings.
//!
//! Live: read per piece. A recording whose pieces were not all counted (the
//! switch came on in its middle) is left out, and counted as left out.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

static COUNT: crate::live::Switch = crate::live::Switch::new("DILIH_LIST_REPEAT_COUNT", crate::live::one);

/// Whether recordings are counted (read per piece).
#[inline]
pub(crate) fn on() -> bool {
    COUNT.on()
}

/// What of a call's argument words is not part of what it does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Class {
    /// Bit `i`: argument word `i` is a place (see the module's text).
    places: u64,
    /// From word `.0` on, every `.1`th word is a place (`.1` 0: none).
    every: (u8, u8),
    /// The arguments are an address of ours, new every time: in no hash.
    ours: bool,
    /// The call ends a draw group.
    draw: bool,
}

impl Class {
    pub(crate) const PLAIN: Class = Class { places: 0, every: (0, 0), ours: false, draw: false };
    pub(crate) const OURS: Class = Class { ours: true, ..Class::PLAIN };
    pub(crate) const DRAW: Class = Class { draw: true, ..Class::PLAIN };

    /// The argument words of `bits` are places.
    pub(crate) const fn places(bits: u64) -> Class {
        Class { places: bits, ..Class::PLAIN }
    }

    /// From word `from` on every `step`th word is a place.
    pub(crate) const fn every(from: u8, step: u8) -> Class {
        Class { every: (from, step), ..Class::PLAIN }
    }

    /// It also ends a draw group.
    pub(crate) const fn draw(self) -> Class {
        Class { draw: true, ..self }
    }

    #[inline]
    fn place(&self, word: usize) -> bool {
        (word < 64 && self.places >> word & 1 != 0)
            || (self.every.1 != 0 && word >= self.every.0 as usize && (word - self.every.0 as usize).is_multiple_of(self.every.1 as usize))
    }
}

/// Levels of sameness (the module's text), and the frames looked back.
const WORD_FOR_WORD: usize = 0;
const BUT_FOR_PLACES: usize = 1;
const CALLS_ALONE: usize = 2;
const WITH_TABLES: usize = 3;
const LEVELS: usize = 4;
/// Within so many frames back; the first is the recording's own frame.
const BACK: [u64; 4] = [0, 1, 2, 8];

#[inline]
pub(crate) fn mix(h: u64, w: u64) -> u64 {
    let m = u128::from(h ^ w) * 0x9E37_79B9_7F4A_7C15_u128;
    (m as u64) ^ (m >> 64) as u64
}

/// The start of a hash of `kind` at `level` (never the same for two levels,
/// so that a group without places is not its own twin).
#[inline]
fn seed(kind: u32, level: usize) -> u64 {
    mix(0x243F_6A88_85A3_08D3 ^ (level as u64 + 1) << 32, u64::from(kind) + 1)
}

/// What is known of a recording while its pieces come.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Running {
    /// A piece of it went by with the switch off: it is left out.
    off: bool,
    begun: bool,
    hash: [u64; 3],
    /// The records of the fresh tables made for it so far ([`input`]), and
    /// how many.
    inputs: u64,
    tables: u64,
    words: u64,
    calls: u64,
    /// The draw group under way: its two hashes, words and calls.
    group: [u64; 2],
    group_words: u64,
    group_calls: u64,
}

/// Recordings or groups, with their words and calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sum {
    n: u64,
    words: u64,
    calls: u64,
}

impl Sum {
    fn add(&mut self, words: u64, calls: u64) {
        self.n += 1;
        self.words += words;
        self.calls += calls;
    }

    fn merge(&mut self, other: &Sum) {
        self.n += other.n;
        self.words += other.words;
        self.calls += other.calls;
    }
}

/// All of one sort (recordings, groups), and those with the same hash within
/// each of [`BACK`], per level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tally {
    all: Sum,
    back: [[Sum; BACK.len()]; LEVELS],
}

impl Tally {
    /// One of `words` and `calls`, last seen `ages[level]` frames before
    /// (`None`: not in the table).
    fn note(&mut self, words: u64, calls: u64, ages: &[Option<u64>]) {
        self.all.add(words, calls);
        for (level, age) in ages.iter().enumerate() {
            let Some(age) = *age else { continue };
            for (i, &most) in BACK.iter().enumerate() {
                if age <= most {
                    self.back[level][i].add(words, calls);
                }
            }
        }
    }

    fn merge(&mut self, other: &Tally) {
        self.all.merge(&other.all);
        for (mine, theirs) in self.back.iter_mut().flatten().zip(other.back.iter().flatten()) {
            mine.merge(theirs);
        }
    }
}

/// Slots of the draw groups' table (two a bucket).
pub(crate) const SLOTS: usize = 1 << 20;

/// The draw groups seen lately: a table of fixed size that the translating
/// threads share without a lock. A slot holds 48 bits of a hash and 16 of
/// the frame it was last seen in; a full bucket gives up the older of its
/// two. So a group may be forgotten early (counted as new: the shares are a
/// little low, never high, but for one hash in 2^48 taken for another).
pub(crate) struct Seen(Box<[AtomicU64]>);

impl Seen {
    pub(crate) fn new(slots: usize) -> Seen {
        Seen((0..slots.next_power_of_two().max(2)).map(|_| AtomicU64::new(0)).collect())
    }

    /// Notes `hash` as seen in `frame`: how many frames before it was last
    /// seen (`None`: not in the table).
    #[inline]
    pub(crate) fn seen(&self, hash: u64, frame: u64) -> Option<u64> {
        let at = hash as usize & (self.0.len() - 1) & !1;
        let tag = hash >> 16 | 1;
        let now = frame & 0xffff;
        let fresh = tag << 16 | now;
        // (Frames come a little out of order from several threads: one from
        // "after" this one counts as this one, and stays.)
        let age = |slot: u64| now.wrapping_sub(slot) & 0xffff;
        let slots = [self.0[at].load(Relaxed), self.0[at + 1].load(Relaxed)];
        for (i, slot) in slots.into_iter().enumerate() {
            if slot >> 16 == tag {
                let age = age(slot);
                if age >= 0x8000 {
                    return Some(0);
                }
                self.0[at + i].store(fresh, Relaxed);
                return Some(age);
            }
        }
        // The older of the two goes (an empty one first; of two as old, either).
        let rank = |slot: u64| match age(slot) {
            _ if slot == 0 => u64::MAX,
            age if age >= 0x8000 => 0,
            age => age + 1,
        };
        let (first, second) = (rank(slots[0]), rank(slots[1]));
        let i = if first == second { (hash >> 15 & 1) as usize } else { usize::from(second > first) };
        self.0[at + i].store(fresh, Relaxed);
        None
    }
}

impl Running {
    /// Takes a piece of the recording's words (whole calls, in order):
    /// hashes them and looks up the draw groups that end in it.
    fn take(&mut self, kind: u32, frame: u64, stream: &[u64], class: impl Fn(u64) -> Class, seen: &Seen, groups: &mut Tally) {
        if !self.begun {
            self.begun = true;
            self.hash = [0, 1, 2].map(|level| seed(kind, level));
            self.group = [0, 1].map(|level| seed(kind, level));
        }
        let mut i = 0;
        while i < stream.len() {
            let head = stream[i];
            let (op, len) = (head & 0xffff, (head >> 16) as usize);
            let end = (i + 1).saturating_add(len).min(stream.len());
            let w = &stream[i + 1..end];
            i = end;
            let class = class(op);
            self.hash[CALLS_ALONE] = mix(self.hash[CALLS_ALONE], head);
            let [mut exact, mut blind] = [mix(self.group[0], head), mix(self.group[1], head)];
            if !class.ours {
                if class.places == 0 && class.every.1 == 0 {
                    for &word in w {
                        exact = mix(exact, word);
                        blind = mix(blind, word);
                    }
                } else {
                    for (at, &word) in w.iter().enumerate() {
                        exact = mix(exact, word);
                        if !class.place(at) {
                            blind = mix(blind, word);
                        }
                    }
                }
            }
            self.group = [exact, blind];
            self.group_words += 1 + w.len() as u64;
            self.group_calls += 1;
            if class.draw {
                self.end_group(kind, frame, seen, groups);
            }
        }
    }

    /// The group under way is over: looked up, and part of the recording.
    fn end_group(&mut self, kind: u32, frame: u64, seen: &Seen, groups: &mut Tally) {
        if self.group_calls == 0 {
            return;
        }
        let ages = [0, 1].map(|level| seen.seen(mix(self.group[level], self.group_words), frame));
        groups.note(self.group_words, self.group_calls, &ages);
        for level in [WORD_FOR_WORD, BUT_FOR_PLACES] {
            self.hash[level] = mix(self.hash[level], self.group[level]);
            self.group[level] = seed(kind, level);
        }
        self.words += self.group_words;
        self.calls += self.group_calls;
        (self.group_words, self.group_calls) = (0, 0);
    }

    /// The recording is closed: its hashes, with its length in them.
    fn finish(&mut self, kind: u32, frame: u64, seen: &Seen, groups: &mut Tally) -> [u64; LEVELS] {
        self.end_group(kind, frame, seen, groups);
        let [exact, blind, calls] = self.hash.map(|h| mix(mix(h, self.words), self.calls));
        [exact, blind, calls, mix(mix(blind ^ 0x1357_9BDF_0246_8ACE, self.inputs), self.tables)]
    }
}

/// Hashes of recordings kept per level, at most.
const MOST: usize = 8192;
/// Recordings kept for the line of the largest, at most.
const MOST_LARGEST: usize = 2048;
/// The largest named in the line.
const NAMED: usize = 5;

/// One recording's hash but for places, since the last line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Often {
    kind: u32,
    words: u64,
    calls: u64,
    /// Recordings with it.
    seen: u64,
    /// Those with one like them in the 8 frames before: but for places,
    /// and word for word.
    again: u64,
    exact: u64,
    /// Those of `again` whose fresh tables' records were the same too.
    tables: u64,
}

/// The recordings of the last frames, and the counts since the last line.
#[derive(Default)]
struct Book {
    /// Per level: a hash, and the last frame a recording with it was begun in.
    last: [HashMap<u64, u64>; LEVELS],
    /// The newest frame old hashes were thrown out at.
    swept: u64,
    often: HashMap<u64, Often>,
    recordings: Tally,
    groups: Tally,
    /// Nanoseconds the counting took, recordings left out, and hashes not
    /// kept for want of room.
    ns: u64,
    left: u64,
    full: u64,
}

impl Book {
    /// A recording of `frame` with `hashes`: counted, and remembered.
    fn note(&mut self, kind: u32, frame: u64, hashes: [u64; LEVELS], words: u64, calls: u64) {
        if frame > self.swept {
            self.swept = frame;
            let oldest = frame.saturating_sub(BACK[BACK.len() - 1]);
            for last in &mut self.last {
                last.retain(|_, seen| *seen >= oldest);
            }
        }
        let mut ages = [None; LEVELS];
        for (level, &hash) in hashes.iter().enumerate() {
            let last = &mut self.last[level];
            if let Some(seen) = last.get_mut(&hash) {
                // (One from a frame "after" this one counts as of this one.)
                ages[level] = Some(frame.saturating_sub(*seen));
                *seen = frame.max(*seen);
            } else if last.len() < MOST {
                last.insert(hash, frame);
            } else {
                self.full += 1;
            }
        }
        self.recordings.note(words, calls, &ages);
        let room = self.often.len() < MOST_LARGEST;
        let within = |age: Option<u64>| u64::from(age.is_some_and(|age| age <= BACK[BACK.len() - 1]));
        if let Some(often) = if room { Some(self.often.entry(hashes[BUT_FOR_PLACES]).or_default()) } else { self.often.get_mut(&hashes[BUT_FOR_PLACES]) } {
            *often = Often {
                kind,
                words,
                calls,
                seen: often.seen + 1,
                again: often.again + within(ages[BUT_FOR_PLACES]),
                exact: often.exact + within(ages[WORD_FOR_WORD]),
                tables: often.tables + within(ages[WITH_TABLES]),
            };
        }
    }

    /// The lines for `frames` frames; the counts begin anew (what was seen
    /// in the last frames stays).
    fn lines(&mut self, frames: f64, on: bool) -> Vec<String> {
        let frames = frames.max(1.0);
        let (recordings, groups) = (std::mem::take(&mut self.recordings), std::mem::take(&mut self.groups));
        let (ns, left, full) = (std::mem::take(&mut self.ns), std::mem::take(&mut self.left), std::mem::take(&mut self.full));
        let mut often: Vec<(u64, Often)> = self.often.drain().filter(|(_, o)| o.again > 0).collect();
        if recordings.all.n == 0 && groups.all.n == 0 {
            return Vec::new();
        }
        let per = |n: u64| n as f64 / frames;
        let mut lines = vec![format!(
            "list recordings repeated, per frame (DILIH_LIST_REPEAT_COUNT={}: live): {:.1} recordings of {:.0} words and {:.0} calls, in {:.0} draw groups; \
             counting cost {:.2} ms a frame on the translating threads; {:.2} recordings left out (the switch came in their middle), {:.2} hashes not kept (table full)",
            u8::from(on),
            per(recordings.all.n),
            per(recordings.all.words),
            per(recordings.all.calls),
            per(groups.all.n),
            ns as f64 / 1e6 / frames,
            per(left),
            per(full),
        )];
        let names = [
            "word for word",
            "but for places (table handles, view and buffer addresses, offsets, memory values)",
            "by their calls alone (any arguments)",
            "but for places, with the same records in the tables made for them",
        ];
        for (level, name) in names.iter().enumerate() {
            lines.push(format!("list recordings repeated, {name}: {}", within(&recordings, level, frames, "recordings")));
        }
        for (level, name) in names.iter().enumerate().take(2) {
            lines.push(format!("list draw groups repeated, {name}: {}", within(&groups, level, frames, "groups")));
        }
        often.sort_by_key(|&(hash, o)| (std::cmp::Reverse(o.words * o.again), hash));
        if !often.is_empty() {
            let named: Vec<String> = often
                .iter()
                .take(NAMED)
                .map(|(hash, o)| {
                    format!(
                        "{hash:016x} (kind {}, {} words, {} calls): {} recordings, {} like one of the 8 frames before, {} of them word for word, {} with the same tables",
                        o.kind, o.words, o.calls, o.seen, o.again, o.exact, o.tables
                    )
                })
                .collect();
            let words: u64 = often.iter().map(|(_, o)| o.words * o.again).sum();
            lines.push(format!(
                "list recordings repeated, the largest of {} hashes that came again (but for places; they hold {:.0} words a frame) in {frames:.0} frames: {}",
                often.len(),
                words as f64 / frames,
                named.join("; ")
            ));
        }
        lines
    }
}

/// `part` of `whole`, in percent.
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { part as f64 * 100.0 / whole as f64 }
}

/// A level's text: those like one of the last 1, 2 and 8 frames.
fn within(tally: &Tally, level: usize, frames: f64, what: &str) -> String {
    let back = &tally.back[level];
    let three = |f: &dyn Fn(&Sum) -> f64, digits: usize| {
        back[1..].iter().map(|sum| format!("{:.digits$}", f(sum))).collect::<Vec<_>>().join(" / ")
    };
    format!(
        "like one of the last 1 / 2 / 8 frames {} {what} a frame, {} % of {what}, {} % of words, {} % of calls; {:.1} a frame had one like them earlier in their own frame",
        three(&|sum| sum.n as f64 / frames, 1),
        three(&|sum| share(sum.n, tally.all.n), 1),
        three(&|sum| share(sum.words, tally.all.words), 1),
        three(&|sum| share(sum.calls, tally.all.calls), 1),
        back[0].n as f64 / frames,
    )
}

fn book() -> MutexGuard<'static, Book> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    BOOK.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

fn seen() -> &'static Seen {
    static SEEN: OnceLock<Seen> = OnceLock::new();
    SEEN.get_or_init(|| Seen::new(SLOTS))
}

thread_local! {
    /// While this thread translates a piece of a counted recording: the
    /// records of its fresh tables so far and their number ([`input`]).
    static INPUTS: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
}

/// A descriptor table of `entries` entries was made anew for a draw of the
/// recording this thread translates, `records` the hash of its records: part
/// of what the recording was translated from, beside its words. (Off, or
/// outside a counted recording: a read of a thread's own flag.)
#[inline]
pub(crate) fn input(entries: u32, records: u64) {
    if let Some((inputs, tables)) = INPUTS.get() {
        INPUTS.set(Some((mix(mix(inputs, u64::from(entries)), records), tables + 1)));
    }
}

/// The piece `run` was given last ([`piece`]) is being translated by this
/// thread: [`input`] counts for it until [`translated`].
#[inline]
pub(crate) fn translating(run: &Running) {
    if run.begun && !run.off {
        INPUTS.set(Some((run.inputs, run.tables)));
    }
}

/// The piece is translated.
#[inline]
pub(crate) fn translated(run: &mut Running) {
    if let Some((inputs, tables)) = INPUTS.take() {
        (run.inputs, run.tables) = (inputs, tables);
    }
}

/// A piece of a recording of `kind`, begun in `frame`, before it is
/// translated. `class` says what each call's words are. With the switch off
/// nothing is done but to remember that a piece went by uncounted.
pub(crate) fn piece(run: &mut Running, kind: u32, frame: u64, stream: &[u64], class: impl Fn(u64) -> Class) {
    if !on() {
        run.off = true;
        return;
    }
    if run.off {
        return;
    }
    let began = std::time::Instant::now();
    let mut groups = Tally::default();
    run.take(kind, frame, stream, class, seen(), &mut groups);
    let mut book = book();
    book.groups.merge(&groups);
    book.ns += began.elapsed().as_nanos() as u64;
}

/// The recording's last piece was taken ([`piece`]): it is counted, if all
/// its pieces were.
pub(crate) fn closed(run: &mut Running, kind: u32, frame: u64) {
    if run.off {
        // (Under the switch for a part: left out and counted so. Never under it: nothing.)
        if run.begun || on() {
            book().left += 1;
        }
        return;
    }
    if !run.begun {
        return;
    }
    let began = std::time::Instant::now();
    let mut groups = Tally::default();
    let hashes = run.finish(kind, frame, seen(), &mut groups);
    let mut book = book();
    book.groups.merge(&groups);
    book.note(kind, frame, hashes, run.words, run.calls);
    book.ns += began.elapsed().as_nanos() as u64;
}

/// For the frame lines (beside `list::thin`'s).
pub(crate) fn line(frames: f64) {
    static EVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let on = on();
    if !on && !EVER.load(Relaxed) {
        return;
    }
    EVER.store(on, Relaxed);
    let lines = book().lines(frames, on);
    for line in lines {
        tracing::info!(target: "dilih_gpu::list::thin", "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAW: u64 = 1;
    const TABLE: u64 = 2;
    const UPLOAD: u64 = 3;
    const BUFFERS: u64 = 4;
    const STATE: u64 = 5;

    fn class(op: u64) -> Class {
        match op {
            DRAW => Class::DRAW,
            TABLE => Class::places(0b10),
            UPLOAD => Class::OURS,
            BUFFERS => Class::every(1, 2),
            _ => Class::PLAIN,
        }
    }

    fn call(stream: &mut Vec<u64>, op: u64, args: &[u64]) {
        stream.push(op | (args.len() as u64) << 16);
        stream.extend_from_slice(args);
    }

    /// `draws` draws, each with a state call, a table at `handle` and
    /// buffers at `address`; `value` is the state's.
    fn recording(draws: u64, handle: u64, address: u64, value: u64) -> Vec<u64> {
        let mut stream = Vec::new();
        for i in 0..draws {
            call(&mut stream, STATE, &[value + i]);
            call(&mut stream, TABLE, &[3, handle + 64 * i]);
            call(&mut stream, BUFFERS, &[2, address + i, 16, address + 4096 + i, 32]);
            call(&mut stream, UPLOAD, &[0x7000_0000 + handle + i]);
            call(&mut stream, DRAW, &[36, 1, i]);
        }
        call(&mut stream, STATE, &[0]);
        stream
    }

    /// The three hashes of `stream`, taken in pieces of `piece` words'
    /// calls, with the groups' counts.
    fn hashes(stream: &[u64], kind: u32, piece: usize, seen: &Seen, frame: u64) -> ([u64; 3], Tally, Running) {
        let (mut run, mut groups) = (Running::default(), Tally::default());
        let (mut from, mut i) = (0, 0);
        while i < stream.len() {
            i += 1 + (stream[i] >> 16) as usize;
            if i - from >= piece || i == stream.len() {
                run.take(kind, frame, &stream[from..i], class, seen, &mut groups);
                from = i;
            }
        }
        let [exact, blind, calls, tables] = run.finish(kind, frame, seen, &mut groups);
        assert!(tables != blind);
        ([exact, blind, calls], groups, run)
    }

    #[test]
    fn a_calls_places_are_the_words_named() {
        let table = Class::places(0b10);
        assert!(!table.place(0) && table.place(1) && !table.place(2) && !table.place(64) && !table.place(65));
        let buffers = Class::every(1, 2);
        assert_eq!((0..8).map(|i| buffers.place(i)).collect::<Vec<_>>(), [false, true, false, true, false, true, false, true]);
        assert!(buffers.place(129) && !buffers.place(130));
        assert!(Class::DRAW.draw && !Class::PLAIN.draw && Class::places(4).draw().draw && Class::places(4).draw().place(2));
        assert!(Class::OURS.ours && !Class::PLAIN.place(0));
    }

    /// The same words give the same hashes however they are cut in pieces;
    /// each level is blind to what it leaves out and to nothing else.
    #[test]
    fn levels_see_what_they_should() {
        let seen = Seen::new(1 << 12);
        let base = recording(40, 0x1000, 0x8_0000, 7);
        let (whole, groups, run) = hashes(&base, 0, usize::MAX, &seen, 1);
        // 40 draws and what is left at the end.
        assert_eq!((groups.all.n, groups.all.words, groups.all.calls), (41, base.len() as u64, 201));
        assert_eq!((run.words, run.calls), (base.len() as u64, 201));
        for piece in [1, 7, 64, 1024] {
            assert_eq!(hashes(&base, 0, piece, &Seen::new(16), 1).0, whole, "pieces of {piece}");
        }
        // The three levels are never the same number.
        assert!(whole[0] != whole[1] && whole[1] != whole[2] && whole[0] != whole[2]);
        // Other places: only word for word differs. (Our own boxes' addresses moved too.)
        let moved = hashes(&recording(40, 0x9000, 0x30_0000, 7), 0, 64, &Seen::new(16), 1).0;
        assert!(moved[0] != whole[0] && moved[1] == whole[1] && moved[2] == whole[2]);
        // Another value: the calls alone are the same.
        let valued = hashes(&recording(40, 0x1000, 0x8_0000, 8), 0, 64, &Seen::new(16), 1).0;
        assert!(valued[0] != whole[0] && valued[1] != whole[1] && valued[2] == whole[2]);
        // A draw less, or another kind of list: nothing is the same.
        let shorter = hashes(&recording(39, 0x1000, 0x8_0000, 7), 0, 64, &Seen::new(16), 1).0;
        let compute = hashes(&base, 2, 64, &Seen::new(16), 1).0;
        for other in [shorter, compute] {
            assert!((0..3).all(|level| other[level] != whole[level]));
        }
        // Only our boxes moved: the same word for word.
        let mut boxes = base.clone();
        let mut i = 0;
        while i < boxes.len() {
            if boxes[i] & 0xffff == UPLOAD {
                boxes[i + 1] ^= 0xffff_0000;
            }
            i += 1 + (boxes[i] >> 16) as usize;
        }
        assert_eq!(hashes(&boxes, 0, 64, &Seen::new(16), 1).0, whole);
    }

    /// A draw group is found again in the frames after, at its level.
    #[test]
    fn draw_groups_are_found_in_the_frames_before() {
        let seen = Seen::new(1 << 12);
        let first = hashes(&recording(10, 0x1000, 0x8_0000, 7), 0, 64, &seen, 100).1;
        assert_eq!(first.all.n, 11);
        assert_eq!(first.back, [[Sum::default(); 4]; LEVELS], "nothing was seen before");
        // The next frame, other places: all found but for places, none word for word
        // but the group at the end (it names no place).
        let next = hashes(&recording(10, 0x5000, 0x9_0000, 7), 0, 64, &seen, 101).1;
        assert_eq!(next.back[BUT_FOR_PLACES].map(|s| s.n), [0, 11, 11, 11]);
        assert_eq!(next.back[WORD_FOR_WORD].map(|s| s.n), [0, 1, 1, 1]);
        assert_eq!(next.back[BUT_FOR_PLACES][1].calls, 51);
        // Two frames on, the first frame's places again: word for word from two frames back
        // (the end group and the groups but for places were seen one frame back).
        let third = hashes(&recording(10, 0x1000, 0x8_0000, 7), 0, 64, &seen, 102).1;
        assert_eq!(third.back[WORD_FOR_WORD].map(|s| s.n), [0, 1, 11, 11]);
        assert_eq!(third.back[BUT_FOR_PLACES].map(|s| s.n), [0, 11, 11, 11]);
        // The same again in that frame: twins in their own frame, and within every span.
        let twin = hashes(&recording(10, 0x1000, 0x8_0000, 7), 0, 64, &seen, 102).1;
        assert_eq!(twin.back[WORD_FOR_WORD].map(|s| s.n), [11, 11, 11, 11]);
        // Eight frames on: within 8 only. Nine: not at all... but still in the table, so
        // older than every span.
        let eighth = hashes(&recording(10, 0x1000, 0x8_0000, 7), 0, 64, &seen, 110).1;
        assert_eq!(eighth.back[WORD_FOR_WORD].map(|s| s.n), [0, 0, 0, 11]);
        let late = hashes(&recording(10, 0x1000, 0x8_0000, 7), 0, 64, &seen, 119).1;
        assert_eq!(late.back[WORD_FOR_WORD].map(|s| s.n), [0, 0, 0, 0]);
        // A recording of an earlier frame that comes late counts as of this frame.
        let early = hashes(&recording(10, 0x1000, 0x8_0000, 7), 0, 64, &seen, 118).1;
        assert_eq!(early.back[WORD_FOR_WORD].map(|s| s.n), [11, 11, 11, 11]);
    }

    /// The table keeps the newer of what falls into one bucket, and wraps
    /// with the frame's 16 bits.
    #[test]
    fn the_table_gives_up_its_oldest() {
        let seen = Seen::new(2);
        let hash = |n: u64| n << 16;
        // (Odd numbers: a slot's lowest bit of the hash is always set.)
        assert_eq!(seen.seen(hash(1), 5), None);
        assert_eq!(seen.seen(hash(3), 6), None);
        assert_eq!(seen.seen(hash(1), 7), Some(2));
        // A third takes the place of the older one (3, of frame 6).
        assert_eq!(seen.seen(hash(5), 8), None);
        assert_eq!(seen.seen(hash(1), 8), Some(1));
        assert_eq!(seen.seen(hash(3), 8), None);
        // Over the wrap of the frame's bits.
        let seen = Seen::new(2);
        assert_eq!(seen.seen(hash(9), 0xffff), None);
        assert_eq!(seen.seen(hash(9), 0x1_0001), Some(2));
        // Many hashes in a small table: no hit that was not put.
        let seen = Seen::new(1 << 10);
        let found = (0..10_000u64).filter(|&n| seen.seen(mix(n, 77), 3).is_some()).count();
        assert_eq!(found, 0);
        let found = (0..256u64).filter(|&n| seen.seen(mix(n + 9_744, 77), 4) == Some(1)).count();
        assert!(found > 128, "{found} of the last 256 still there");
    }

    /// Recordings are counted by the frames since one like them, with their
    /// words and calls; old ones are forgotten and the table is bounded.
    #[test]
    fn recordings_are_counted_by_their_age() {
        let mut book = Book::default();
        // (`b`'s tables hold other records than `a`'s.)
        let (a, b) = ([1, 2, 3, 5], [4, 2, 3, 6]);
        book.note(0, 10, a, 1000, 100);
        book.note(0, 10, [7, 8, 9, 10], 50, 5);
        // The next frame: `b` is `a` at other places.
        book.note(0, 11, b, 1000, 100);
        // Two frames after the first: `a` again (word for word 2 back, but for places 1 back).
        book.note(0, 12, a, 1000, 100);
        let t = book.recordings;
        assert_eq!(t.all, Sum { n: 4, words: 3050, calls: 305 });
        assert_eq!(t.back[WORD_FOR_WORD].map(|s| s.n), [0, 0, 1, 1]);
        assert_eq!(t.back[BUT_FOR_PLACES].map(|s| s.n), [0, 2, 2, 2]);
        assert_eq!(t.back[CALLS_ALONE].map(|s| s.words), [0, 2000, 2000, 2000]);
        assert_eq!(t.back[WITH_TABLES].map(|s| s.n), [0, 0, 1, 1]);
        let often = book.often[&2];
        assert_eq!(often, Often { kind: 0, words: 1000, calls: 100, seen: 3, again: 2, exact: 1, tables: 1 });
        // Twice in one frame.
        book.note(0, 12, a, 1000, 100);
        assert_eq!(book.recordings.back[WORD_FOR_WORD].map(|s| s.n), [1, 1, 2, 2]);
        // Nine frames on it is forgotten; eight frames on it would not be.
        book.note(0, 20, a, 1000, 100);
        assert_eq!(book.recordings.back[WORD_FOR_WORD][3].n, 3);
        book.note(0, 29, a, 1000, 100);
        assert_eq!(book.recordings.back[WORD_FOR_WORD][3].n, 3);
        assert_eq!(book.last[0].len(), 1, "the hashes of frame 10 are gone");
        // No more than `MOST` hashes a level.
        for n in 0..MOST as u64 + 10 {
            book.note(0, 30, [100 + n, 2, 3, 5], 1, 1);
        }
        assert_eq!(book.last[0].len(), MOST);
        assert_eq!(book.full, 11);
        assert!(book.often.len() <= MOST_LARGEST);
    }

    #[test]
    fn the_lines_say_shares_per_frame() {
        let mut book = Book::default();
        assert!(book.lines(10.0, true).is_empty(), "nothing counted, nothing said");
        for frame in 1..=10 {
            // One recording the same every frame, one new every frame.
            // (Its tables' records are the same every second frame.)
            book.note(1, frame, [1, 2, 3, 4 + frame % 2], 3000, 300);
            book.note(0, frame, [100 + frame, 200 + frame, 300 + frame, 400 + frame], 1000, 100);
            book.groups.note(10, 2, &[None, Some(1)]);
        }
        book.ns = 5_000_000;
        let lines = book.lines(10.0, true);
        assert_eq!(lines.len(), 8, "{lines:#?}");
        assert!(lines[0].starts_with("list recordings repeated, per frame (DILIH_LIST_REPEAT_COUNT=1: live): 2.0 recordings of 4000 words and 400 calls, in 1 draw groups; counting cost 0.50 ms a frame"), "{}", lines[0]);
        // 9 of 20 recordings, 27,000 of 40,000 words.
        assert!(
            lines[1].starts_with(
                "list recordings repeated, word for word: like one of the last 1 / 2 / 8 frames 0.9 / 0.9 / 0.9 recordings a frame, 45.0 / 45.0 / 45.0 % of recordings, 67.5 / 67.5 / 67.5 % of words, 67.5 / 67.5 / 67.5 % of calls; 0.0 a frame"
            ),
            "{}",
            lines[1]
        );
        assert!(lines[2].starts_with("list recordings repeated, but for places ("), "{}", lines[2]);
        assert!(lines[3].starts_with("list recordings repeated, by their calls alone"), "{}", lines[3]);
        // The same tables only two frames back: 8 of 20 recordings.
        assert!(
            lines[4].starts_with(
                "list recordings repeated, but for places, with the same records in the tables made for them: like one of the last 1 / 2 / 8 frames 0.0 / 0.8 / 0.8 recordings a frame, 0.0 / 40.0 / 40.0 % of recordings"
            ),
            "{}",
            lines[4]
        );
        assert!(lines[5].starts_with("list draw groups repeated, word for word: like one of the last 1 / 2 / 8 frames 0.0 / 0.0 / 0.0 groups"), "{}", lines[5]);
        assert!(lines[6].contains("1.0 / 1.0 / 1.0 groups a frame, 100.0 / 100.0 / 100.0 % of groups"), "{}", lines[6]);
        assert!(
            lines[7].starts_with("list recordings repeated, the largest of 1 hashes that came again (but for places; they hold 2700 words a frame) in 10 frames: 0000000000000002 (kind 1, 3000 words, 300 calls): 10 recordings, 9 like one of the 8 frames before, 9 of them word for word, 8 with the same tables"),
            "{}",
            lines[7]
        );
        // The counts began anew; what was seen stays.
        assert_eq!(book.recordings, Tally::default());
        book.note(1, 11, [1, 2, 3, 5], 3000, 300);
        assert_eq!(book.recordings.back[WORD_FOR_WORD][1].n, 1);
        assert_eq!(share(1, 0), 0.0);
    }

    /// The records of the tables made while a piece is translated go into
    /// the recording's fourth hash, in their order; outside of that nothing
    /// is taken.
    #[test]
    fn fresh_tables_records_are_part_of_the_fourth_hash() {
        let seen = Seen::new(16);
        let stream = recording(3, 0x1000, 0x8_0000, 7);
        let with = |tables: &[(u32, u64)]| {
            let (mut run, mut groups) = (Running::default(), Tally::default());
            run.take(0, 1, &stream, class, &seen, &mut groups);
            input(9, 9);
            translating(&run);
            for &(entries, records) in tables {
                input(entries, records);
            }
            translated(&mut run);
            input(9, 9);
            assert_eq!(run.tables, tables.len() as u64);
            run.finish(0, 1, &seen, &mut groups)
        };
        let base = with(&[(4, 11), (2, 22)]);
        assert_eq!(with(&[(4, 11), (2, 22)]), base);
        for other in [with(&[(4, 11), (2, 23)]), with(&[(5, 11), (2, 22)]), with(&[(2, 22), (4, 11)]), with(&[(4, 11)]), with(&[])] {
            assert_eq!(other[..3], base[..3]);
            assert!(other[WITH_TABLES] != base[WITH_TABLES]);
        }
        // A recording left out takes nothing.
        let mut off = Running { off: true, begun: true, ..Running::default() };
        translating(&off);
        input(1, 1);
        translated(&mut off);
        assert_eq!((off.inputs, off.tables), (0, 0));
    }

    /// What the count costs: `cargo test --release -p dilih-gpu --lib repeat_count_cost -- --ignored
    /// --nocapture --test-threads=1`. A frame of 230 recordings, 60,000 calls and 450,000 words.
    #[test]
    #[ignore = "a timing, for the note"]
    fn repeat_count_cost() {
        let seen = Seen::new(SLOTS);
        // 52 draws of 5 calls and 38 words each, about 1,980 words a recording.
        let frame_of = |frame: u64| -> Vec<Vec<u64>> {
            (0..230u64)
                .map(|r| {
                    let mut stream = Vec::new();
                    for i in 0..52u64 {
                        call(&mut stream, STATE, &[r, i, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18]);
                        call(&mut stream, TABLE, &[3, 0x1000 * frame + 64 * i]);
                        call(&mut stream, BUFFERS, &[2, frame + i, 16, frame + 4096 + i, 32, 1, 2, 3, 4]);
                        call(&mut stream, UPLOAD, &[0x7000_0000 + frame + i]);
                        call(&mut stream, DRAW, &[36, 1, i]);
                    }
                    stream
                })
                .collect()
        };
        let frames: Vec<Vec<Vec<u64>>> = (1..=20).map(frame_of).collect();
        let (words, calls): (usize, usize) = (frames[0].iter().map(Vec::len).sum(), 230 * 52 * 5);
        let mut book = Book::default();
        let began = std::time::Instant::now();
        for (frame, recordings) in frames.iter().enumerate() {
            for stream in recordings {
                let (mut run, mut groups) = (Running::default(), Tally::default());
                run.take(0, frame as u64, stream, class, &seen, &mut groups);
                let hashes = run.finish(0, frame as u64, &seen, &mut groups);
                book.groups.merge(&groups);
                book.note(0, frame as u64, hashes, run.words, run.calls);
            }
        }
        let ms = began.elapsed().as_secs_f64() * 1000.0 / frames.len() as f64;
        println!("{words} words and {calls} calls a frame: {ms:.3} ms a frame, {:.2} ns a word, {:.1} ns a call", ms * 1e6 / words as f64, ms * 1e6 / calls as f64);
        println!("{}", book.lines(frames.len() as f64, true).join("
"));
    }

    /// With the switch off a recording is left out, also when the switch
    /// comes on in its middle.
    #[test]
    fn a_recording_not_counted_whole_is_left_out() {
        // (The switch is off in tests unless the variable is set.)
        if on() {
            return;
        }
        let mut run = Running::default();
        piece(&mut run, 0, 1, &recording(2, 0, 0, 0), class);
        assert!(run.off && !run.begun && run.words == 0);
        // (Never under the switch: not even counted as left out.)
        closed(&mut run, 0, 1);
        assert!(!run.begun);
    }
}
