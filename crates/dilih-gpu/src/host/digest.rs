//! (`DILIH_STEP_DIGEST=1`; off by default until a run in the game has shown
//! the picture) What a list's refresh steps come to, kept while they are
//! recorded.
//!
//! Why: the lists of a frame hold 30,000 to 50,000 refresh steps
//! ([`Step::Refresh`]; 51,000 at the house with 12,000 draws) of some 4,500
//! host copies, and the thread that prepares submissions, the one a frame
//! waits for, went over every step of every list once for each question it
//! has: which spans to ask the write watch about (`ask_spans`: the frame
//! line's "finding what to ask", 0.6 to 0.8 ms a frame), which of them
//! flights may be writing ([`stale_under_flights`], a part of the 1.5 ms of
//! "putting the title's bytes under flights' writes"), what to refresh in
//! front ([`Batch::refresh_front`]), and then to do them
//! ([`HostList::run_deferred`]), a table asked at every step each time.
//!
//! All four take the steps of one copy together, as the one range from the
//! lowest address a step names to the highest. That range is kept here, per
//! list and copy, in the order the copies first come among the steps, as the
//! steps are recorded (by the threads that translate the lists), and the four
//! read it: a range a copy in place of the list's hundreds of steps.
//!
//! Counted beside them, for the looks that only ask whether a list has such a
//! step at all: the steps that give a copy to shaders
//! ([`declared_writes`] passes the lists without one over), those that write
//! title memory ([`joinable`]) and the copies at their place
//! (`card_steps::cut_for`), each of which went over every step of every list
//! to find none.
//!
//! Nothing else changes: each of them comes to the same ranges, copies and
//! order as from the steps ([`each_refresh`] gives either to the same code).
//! Unset or `0`: from the steps, as before, in one pass over them each as
//! before; `=verify`: from the steps, with what the digest would have said
//! compared at every look (differences are counted and must be none).

use super::*;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

/// A host copy, as the steps hold it.
type CopyRef = Arc<crate::shadow::Shadow>;

/// `DILIH_STEP_DIGEST`: 1 on (unset, or anything else; AO72 compared 67 million looks, 0 differed), 0 off (`0`), 2 verify
/// (`verify`).
fn mode_of(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("0") => 0,
        Some("verify") => 2,
        _ => 1,
    }
}

/// The mode, read once.
pub(super) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("DILIH_STEP_DIGEST").ok().as_deref());
        if mode != 0 {
            tracing::info!(
                "refresh steps are kept per list and copy, and submissions read that in place of every step \
                 (DILIH_STEP_DIGEST={}; =verify: the steps are read as before and what the digest says is compared)",
                if mode == 2 { "verify" } else { "1" }
            );
        }
        mode
    })
}

/// The refresh steps of a list, each copy's taken together: the copy (by
/// `key`, its address), its handle, and the range from the lowest address a
/// step of it names to the highest; in the order the copies first come among
/// the steps. And how many steps give a copy to shaders ([`Step::GpuWrite`]),
/// write title memory ([`Step::Copy`], [`Step::Run`]) and are copies at their
/// place ([`Step::Placed`]).
pub(super) struct Hulls<T> {
    spans: Vec<(usize, T, usize, usize)>,
    at: ByCopy<u32>,
    /// The place of the copy a step named last: most steps follow one of
    /// the same copy.
    last: usize,
    /// The refresh steps taken in.
    steps: u32,
    pub(super) writes: u32,
    pub(super) title_writes: u32,
    pub(super) placed: u32,
}

impl<T> Default for Hulls<T> {
    fn default() -> Self {
        Hulls { spans: Vec::new(), at: ByCopy::default(), last: 0, steps: 0, writes: 0, title_writes: 0, placed: 0 }
    }
}

impl<T: Clone> Hulls<T> {
    /// A refresh step of `[from, to)` of the copy `key`.
    pub(super) fn add(&mut self, key: usize, handle: &T, from: usize, to: usize) {
        let Hulls { spans, at, last, steps, .. } = self;
        let i = match spans.get(*last) {
            Some(span) if span.0 == key => *last,
            _ => *at.entry(key).or_insert_with(|| {
                spans.push((key, handle.clone(), from, to));
                (spans.len() - 1) as u32
            }) as usize,
        };
        let span = &mut spans[i];
        (span.2, span.3) = (span.2.min(from), span.3.max(to));
        *last = i;
        *steps += 1;
    }

    pub(super) fn clear(&mut self) {
        self.spans.clear();
        self.at.clear();
        (self.last, self.steps, self.writes) = (0, 0, 0);
        (self.title_writes, self.placed) = (0, 0);
    }

    /// (`DILIH_LIST_SHRINK`) [`Hulls::clear`], letting go of room for more than `most`
    /// copies, as a reused list's other containers are (`crate::listreuse::empty_vec`).
    pub(super) fn empty(&mut self, most: usize) {
        crate::listreuse::empty_vec(&mut self.spans, most);
        crate::listreuse::empty_map(&mut self.at, most);
        self.clear();
    }

    /// Each copy's key, handle and range, in the order the copies first came.
    pub(super) fn iter(&self) -> impl Iterator<Item = (usize, &T, usize, usize)> {
        self.spans.iter().map(|(key, handle, from, to)| (*key, handle, *from, *to))
    }
}

impl Deferred {
    /// A refresh step was put at the end of the steps.
    #[inline]
    pub(super) fn digest_refresh(&mut self, shadow: &CopyRef, address: usize, len: usize) {
        if mode() != 0 {
            self.digest.add(Arc::as_ptr(shadow) as usize, shadow, address, address + len);
        }
    }

    /// Steps were put in or taken out elsewhere than at the end (the heap
    /// pass's refreshes: `HostList::take_coming`, `crate::thinorder`): the
    /// digest is made from the steps again, so that its order is theirs.
    pub(super) fn digest_again(&mut self) {
        if mode() != 0 {
            self.digest_from_steps();
        }
    }

    /// The digest of the steps as they are.
    fn digest_from_steps(&mut self) {
        let Deferred { copies, digest, .. } = self;
        digest.clear();
        for step in copies.iter() {
            match step {
                Step::Refresh(shadow, address, len) => digest.add(Arc::as_ptr(shadow) as usize, shadow, *address, *address + *len),
                Step::GpuWrite(..) => digest.writes += 1,
                Step::Copy(..) | Step::Run(_) => digest.title_writes += 1,
                Step::Placed(_) => digest.placed += 1,
                _ => {}
            }
        }
    }
}

/// Since the last line: lists whose steps were run, those of them [`covered`]
/// when they began, their refresh steps, and those of them passed over.
static RAN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The steps of a list were run ([`HostList::run_deferred`]): whether it was
/// [`covered`], and how many of its refresh steps were passed over.
pub(super) fn ran(deferred: &Deferred, covered: bool, over: u64) {
    if mode() == 0 {
        return;
    }
    for (count, n) in RAN.iter().zip([1, u64::from(covered), u64::from(deferred.digest.steps), over]) {
        count.fetch_add(n, Ordering::Relaxed);
    }
}

/// The five-second line (when on).
pub(super) fn line() {
    if mode() == 0 {
        return;
    }
    let [lists, covered, steps, over] = RAN.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    tracing::info!(
        "refresh steps taken together per list and copy (DILIH_STEP_DIGEST={}), last 5 s: the steps of {lists} lists run, \
         {covered} of them with every refresh inside what was refreshed in front; of their {steps} refresh steps {over} \
         passed over without a look at the table",
        if mode() == 2 { "verify" } else { "1" }
    );
}

/// Since the start, with `=verify`: looks compared, and those that differed.
static VERIFIED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// (`=verify`) A look of `what` came out the `same` from the digest as from the steps, or not.
fn verified(what: &'static str, same: bool) {
    let n = VERIFIED[0].fetch_add(1, Ordering::Relaxed) + 1;
    if !same {
        let differed = VERIFIED[1].fetch_add(1, Ordering::Relaxed) + 1;
        if differed <= 16 || differed.is_power_of_two() {
            tracing::warn!(what, differed, "DILIH_STEP_DIGEST=verify: the digest says another thing than the steps (it must not)");
        }
    }
    if n.is_power_of_two() && n >= 4096 {
        tracing::info!(
            "DILIH_STEP_DIGEST=verify, since the start: {n} looks compared, {} differed (must be 0; a copy whose shader \
             writes landed between the two looks of one compare may count)",
            VERIFIED[1].load(Ordering::Relaxed)
        );
    }
}

/// Calls `f` with the refreshes of a list in the order the copies first come:
/// (copy, its key, from, to) of every step, or, from the `digest`, of every
/// copy once with the range that holds all its steps.
fn each_refresh(deferred: &Deferred, digest: bool, mut f: impl FnMut(&CopyRef, usize, usize, usize)) {
    if digest {
        for (key, shadow, from, to) in deferred.digest.iter() {
            f(shadow, key, from, to);
        }
        return;
    }
    for step in &deferred.copies {
        if let Step::Refresh(shadow, address, len) = step {
            f(shadow, Arc::as_ptr(shadow) as usize, *address, *address + *len);
        }
    }
}

/// Per copy `wanted` says yes to, the span of what the lists of `runs`
/// refresh of it (one list's lock at a time: a submission may name a list
/// twice).
pub(super) fn spans(runs: &[&HostList], wanted: impl Fn(&crate::shadow::Shadow) -> bool) -> Vec<(usize, usize)> {
    let of = |digest: bool| {
        let mut spans: ByCopy<(usize, usize)> = ByCopy::default();
        for list in runs {
            each_refresh(&list.deferred(), digest, |shadow, key, from, to| {
                if wanted(shadow) {
                    let span = spans.entry(key).or_insert((from, to));
                    *span = (span.0.min(from), span.1.max(to));
                }
            });
        }
        spans.into_values().collect::<Vec<_>>()
    };
    match mode() {
        0 => of(false),
        1 => of(true),
        _ => {
            let (steps, mut digest) = (of(false), of(true));
            let mut sorted = steps.clone();
            sorted.sort_unstable();
            digest.sort_unstable();
            verified("the spans to ask about", sorted == digest);
            steps
        }
    }
}

/// Per copy shaders may be writing (asked when its first refresh comes; none
/// begins to while this runs), the span of what the lists of `runs` refresh
/// of it, in the order the copies come: a flush brings that much up to date
/// at most ([`stale_under_flights`]).
pub(super) fn pending_spans(runs: &[&HostList]) -> Vec<(CopyRef, usize, usize)> {
    // `pending`: whether shaders may be writing the copy, asked once per copy.
    // Where each copy is in it: a frame has 20,000 refreshes of some 4,500 copies. The map is the
    // thread's, emptied, with its room kept: made anew each preparing it rehashed as it grew.
    thread_local! {
        static PLACES: std::cell::RefCell<ByCopy<Option<usize>>> = std::cell::RefCell::default();
    }
    let of = |digest: bool, pending: &mut dyn FnMut(usize, &CopyRef) -> bool| {
        let mut places = PLACES.take();
        places.clear();
        let mut spans: Vec<(CopyRef, usize, usize)> = Vec::new();
        for list in runs {
            each_refresh(&list.deferred(), digest, |shadow, key, from, to| {
                let place = places.entry(key).or_insert_with(|| {
                    pending(key, shadow).then(|| {
                        spans.push((shadow.clone(), from, to));
                        spans.len() - 1
                    })
                });
                if let Some(i) = *place {
                    let s = &mut spans[i];
                    (s.1, s.2) = (s.1.min(from), s.2.max(to));
                }
            });
        }
        PLACES.set(places);
        spans
    };
    let mut live = |_: usize, shadow: &CopyRef| shadow.writes_pending();
    match mode() {
        0 => of(false, &mut live),
        1 => of(true, &mut live),
        _ => {
            // Both looks get the one answer per copy that the steps' look got. Asked twice, a
            // flight landing between the two looks (the relay lands beside this thread) gave
            // them different answers for a copy, which was counted as the digest differing
            // (run AO53: 495 of 67 million compares, every one of them here and nowhere else).
            // With one answer the two differ only if the digest holds other copies, another
            // order or other ranges than the steps: what the compare is for. (A copy only the
            // digest names is asked for it, and then differs by being there.)
            let mut answers: ByCopy<bool> = ByCopy::default();
            let steps = of(false, &mut |key, shadow| *answers.entry(key).or_insert_with(|| shadow.writes_pending()));
            let digest = of(true, &mut |key, shadow| *answers.entry(key).or_insert_with(|| shadow.writes_pending()));
            let plain = |spans: &[(CopyRef, usize, usize)]| spans.iter().map(|s| (Arc::as_ptr(&s.0) as usize, s.1, s.2)).collect::<Vec<_>>();
            verified("the spans flights may be writing", plain(&steps) == plain(&digest));
            steps
        }
    }
}

/// Whether the list has no step that gives a copy to shaders, by the digest
/// (false without it: not known).
pub(super) fn no_writes(deferred: &Deferred) -> bool {
    match mode() {
        0 => false,
        1 => deferred.digest.writes == 0,
        _ => {
            if deferred.digest.writes == 0 {
                verified("a list without shader writes", !deferred.copies.iter().any(|s| matches!(s, Step::GpuWrite(..))));
            }
            false
        }
    }
}

/// A count of the digest for a look that asks whether the list has a step of
/// a kind at all, which `scan` finds from the steps.
fn any_by(what: &'static str, counted: u32, scan: impl Fn() -> bool) -> bool {
    any_in(mode(), what, counted, scan)
}

/// [`any_by`] in `mode`.
fn any_in(mode: u8, what: &'static str, counted: u32, scan: impl Fn() -> bool) -> bool {
    match mode {
        0 => scan(),
        1 => counted != 0,
        _ => {
            let there = scan();
            verified(what, there == (counted != 0));
            there
        }
    }
}

/// Whether a step of the list writes title memory ([`Step::Copy`], [`Step::Run`]).
pub(super) fn any_title_write(deferred: &Deferred) -> bool {
    any_by("a list with a step that writes title memory", deferred.digest.title_writes, || {
        deferred.copies.iter().any(|s| matches!(s, Step::Copy(..) | Step::Run(_)))
    })
}

/// Whether a step of the list is a copy at its place ([`Step::Placed`]).
pub(super) fn any_placed(deferred: &Deferred) -> bool {
    any_by("a list with a copy at its place", deferred.digest.placed, || deferred.copies.iter().any(|s| matches!(s, Step::Placed(_))))
}

/// What a list's steps are to the copies' refreshes ([`front_spans`]), put
/// behind `touches`, with the copies they name in `copies`; `texture` is
/// called with each texture step's staging buffer, in the steps' order. From
/// the `digest`, for a list none of whose steps gives a copy to shaders: each
/// copy once, with the range that holds all its steps. Such a list changes
/// nothing about which copies were given, so for [`front_spans`] every step
/// of a copy counts or none does, and all of them come to that range.
fn touches_of(
    deferred: &Deferred,
    digest: bool,
    touches: &mut Vec<Touch>,
    copies: &mut ByCopy<CopyRef>,
    mut texture: impl FnMut(&Arc<crate::texture::Staging>),
) {
    if digest && deferred.digest.writes == 0 {
        for (key, shadow, from, to) in deferred.digest.iter() {
            copies.entry(key).or_insert_with(|| shadow.clone());
            touches.push(Touch::Refresh(key, from, to));
        }
        // (The textures are among the steps only.)
        for step in &deferred.copies {
            if let Step::Texture(staging) = step {
                texture(staging);
            }
        }
        return;
    }
    // (One pass over the steps, as before.)
    let mut last = 0;
    for step in &deferred.copies {
        match step {
            Step::Refresh(shadow, at, len) => {
                let key = Arc::as_ptr(shadow) as usize;
                if key != last {
                    copies.entry(key).or_insert_with(|| shadow.clone());
                    last = key;
                }
                touches.push(Touch::Refresh(key, *at, *at + *len));
            }
            Step::GpuWrite(shadow, ..) => touches.push(Touch::Write(Arc::as_ptr(shadow) as usize)),
            Step::Texture(staging) => texture(staging),
            _ => {}
        }
    }
}

/// For [`Batch::refresh_front`]: what the steps of `runs` are to the copies'
/// refreshes, a new part beginning at each of `parts`; the copies they name;
/// and the textures due (noted in `batch` as refreshed), in the steps' order.
/// `ranges`: each step's own range is wanted (`DILIH_REFRESH_PAGES`), so the
/// digest stands aside.
pub(super) fn front_touches(batch: &mut Batch, runs: &[&HostList], parts: &[usize], ranges: bool) -> (Vec<Touch>, ByCopy<CopyRef>, Vec<Arc<crate::texture::Staging>>) {
    let digest = mode() == 1 && !ranges;
    let wide = wide_textures();
    let mut copies: ByCopy<CopyRef> = ByCopy::default();
    let (mut touches, mut due) = (Vec::new(), Vec::new());
    // (`=verify`) The same from the digest, for the compare.
    let mut other = (mode() == 2 && !ranges).then(|| (Vec::new(), ByCopy::default()));
    for (n, list) in runs.iter().enumerate() {
        if parts.contains(&n) {
            touches.push(Touch::Part);
            if let Some((touches, _)) = &mut other {
                touches.push(Touch::Part);
            }
        }
        let deferred = list.deferred();
        touches_of(&deferred, digest, &mut touches, &mut copies, |staging| {
            if wide && batch.texture_due(staging, staging.memory()) {
                due.push(staging.clone());
            }
        });
        if let Some((touches, copies)) = &mut other {
            touches_of(&deferred, true, touches, copies, |_| {});
        }
    }
    if let Some((digest, _)) = other {
        verified("what is refreshed in front", front_spans(touches.iter().copied()) == front_spans(digest.into_iter()));
    }
    (touches, copies, due)
}

/// Whether [`HostList::run_deferred`] may pass over the refresh steps of this
/// list until one of its steps writes title memory: everything the
/// submission refreshes was brought up to date in front of its steps
/// ([`Batch::refresh_front`]) and each copy's range of this list lies in what
/// was. Then [`Batch::add`] returns at its first look for every one of those
/// steps, each of which lies in its copy's range. (`=verify`: said here, and
/// each step looked at by [`passed`].)
pub(super) fn covered(batch: &Batch, deferred: &Deferred) -> bool {
    mode() != 0
        && batch.front
        && deferred.digest.iter().all(|(key, _, from, to)| batch.ahead.get(&key).is_some_and(|&(a, b)| a <= from && to <= b))
}

/// Of a refresh step of a list that is [`covered`]: whether it is passed
/// over. (`=verify`: never; whether [`Batch::add`] will return at its first
/// look is compared.)
#[inline]
pub(super) fn passed(batch: &Batch, shadow: &CopyRef, address: usize, len: usize) -> bool {
    if mode() == 1 {
        return true;
    }
    let ahead = batch.ahead.get(&(Arc::as_ptr(shadow) as usize));
    verified("a refresh step passed over", ahead.is_some_and(|&(a, b)| a <= address && address + len <= b));
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emptied_hulls_keep_room_up_to_the_most_only() {
        let mut h: Hulls<usize> = Hulls::default();
        for k in 0..100 {
            h.add(k, &k, 0, 8);
        }
        h.empty(4096);
        assert_eq!(h.iter().count(), 0);
        assert!(h.spans.capacity() >= 100 && h.at.capacity() >= 100, "kept under the most");
        for k in 0..100 {
            h.add(k, &k, 0, 8);
        }
        h.empty(64);
        assert_eq!((h.spans.capacity(), h.at.capacity(), h.steps), (0, 0, 0), "let go past it");
    }

    /// A small generator (the tests' lists are the same every run).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, below: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % below
        }
    }

    /// Steps of a list as the tests have them: a refresh (copy, from, to) or a
    /// step that gives the copy to shaders.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum S {
        Refresh(usize, usize, usize),
        Write(usize),
    }

    fn list(rng: &mut Rng, steps: usize, copies: usize, writes: bool) -> Vec<S> {
        (0..steps)
            .map(|_| {
                let copy = 1 + rng.next(copies);
                if writes && rng.next(9) == 0 {
                    return S::Write(copy);
                }
                // (Runs of the same copy, as draws make them; empty ranges among them.)
                let from = 0x1000 * rng.next(64);
                S::Refresh(copy, from, from + 0x100 * rng.next(40))
            })
            .collect()
    }

    fn digest_of(steps: &[S]) -> Hulls<usize> {
        let mut hulls = Hulls::default();
        for step in steps {
            match *step {
                S::Refresh(copy, from, to) => hulls.add(copy, &copy, from, to),
                S::Write(_) => hulls.writes += 1,
            }
        }
        hulls
    }

    /// Each copy's range is the lowest address of its steps to the highest,
    /// and the copies stand in the order they first came.
    #[test]
    fn a_digest_holds_each_copys_steps_as_one_range_in_first_order() {
        let mut rng = Rng(7);
        for round in 0..200 {
            let steps = list(&mut rng, 1 + round * 3, 1 + round % 17, round % 2 == 0);
            let mut expected: Vec<(usize, usize, usize)> = Vec::new();
            for step in &steps {
                if let S::Refresh(copy, from, to) = *step {
                    match expected.iter_mut().find(|e| e.0 == copy) {
                        Some(e) => (e.1, e.2) = (e.1.min(from), e.2.max(to)),
                        None => expected.push((copy, from, to)),
                    }
                }
            }
            let hulls = digest_of(&steps);
            let got: Vec<(usize, usize, usize)> = hulls.iter().map(|(key, handle, from, to)| {
                assert_eq!(key, *handle);
                (key, from, to)
            }).collect();
            assert_eq!(got, expected, "round {round}");
            assert_eq!(hulls.writes as usize, steps.iter().filter(|s| matches!(s, S::Write(_))).count());
        }
        let mut hulls = digest_of(&[S::Refresh(1, 5, 9), S::Write(1)]);
        hulls.clear();
        assert_eq!((hulls.iter().count(), hulls.writes), (0, 0));
        // (After a clear the place of the last copy is not taken for another's.)
        hulls.add(2, &2, 1, 2);
        hulls.add(3, &3, 7, 8);
        assert_eq!(hulls.iter().map(|h| (h.0, h.2, h.3)).collect::<Vec<_>>(), [(2, 1, 2), (3, 7, 8)]);
    }

    /// What `spans` and `pending_spans` do with the refreshes of several
    /// lists comes to the same from the steps and from the digests: the same
    /// copies, in the same order, with the same ranges.
    #[test]
    fn spans_over_lists_are_the_same_from_steps_and_from_digests() {
        let mut rng = Rng(11);
        for round in 0..100 {
            let lists: Vec<Vec<S>> = (0..1 + round % 7)
                .map(|_| {
                    let (steps, copies) = (5 + rng.next(300), 1 + rng.next(30));
                    list(&mut rng, steps, copies, true)
                })
                .collect();
            // (As `pending_spans`: a copy is taken or left at its first refresh, here by its number.)
            let join = |refreshes: &mut dyn Iterator<Item = (usize, usize, usize)>| {
                let mut spans: Vec<(usize, usize, usize)> = Vec::new();
                let mut places: ByCopy<Option<usize>> = ByCopy::default();
                for (copy, from, to) in refreshes {
                    let place = places.entry(copy).or_insert_with(|| {
                        (copy % 3 != 0).then(|| {
                            spans.push((copy, from, to));
                            spans.len() - 1
                        })
                    });
                    if let Some(i) = *place {
                        let s = &mut spans[i];
                        (s.1, s.2) = (s.1.min(from), s.2.max(to));
                    }
                }
                spans
            };
            let from_steps = join(&mut lists.iter().flatten().filter_map(|s| match *s {
                S::Refresh(copy, from, to) => Some((copy, from, to)),
                S::Write(_) => None,
            }));
            let digests: Vec<Hulls<usize>> = lists.iter().map(|l| digest_of(l)).collect();
            let from_digests = join(&mut digests.iter().flat_map(|d| d.iter().map(|(key, _, from, to)| (key, from, to))));
            assert_eq!(from_steps, from_digests, "round {round}");
        }
    }

    /// Lists without a step that gives a copy to shaders, taken from their
    /// digests, among lists taken step by step: what is refreshed in front
    /// ([`front_spans`]) is the same, whatever the other lists and the parts.
    #[test]
    fn what_is_refreshed_in_front_is_the_same_with_digests_of_lists_without_writes() {
        let mut rng = Rng(23);
        for round in 0..300 {
            let lists: Vec<Vec<S>> = (0..1 + round % 9)
                .map(|_| {
                    let (steps, copies, writes) = (rng.next(120), 1 + rng.next(12), rng.next(3) == 0);
                    list(&mut rng, steps, copies, writes)
                })
                .collect();
            let parts: Vec<usize> = (1..lists.len()).filter(|_| rng.next(3) == 0).collect();
            let touches = |digests: bool| {
                let mut touches = Vec::new();
                for (n, steps) in lists.iter().enumerate() {
                    if parts.contains(&n) {
                        touches.push(Touch::Part);
                    }
                    let hulls = digest_of(steps);
                    if digests && hulls.writes == 0 {
                        touches.extend(hulls.iter().map(|(key, _, from, to)| Touch::Refresh(key, from, to)));
                        continue;
                    }
                    touches.extend(steps.iter().map(|s| match *s {
                        S::Refresh(copy, from, to) => Touch::Refresh(copy, from, to),
                        S::Write(copy) => Touch::Write(copy),
                    }));
                }
                touches
            };
            assert_eq!(front_spans(touches(false).into_iter()), front_spans(touches(true).into_iter()), "round {round}");
        }
    }

    /// Whether a list has a step that writes title memory, or a copy at its
    /// place, is the same by the counts as from the steps, also after steps
    /// were put in and taken out elsewhere than at the end.
    #[test]
    fn a_list_with_a_title_write_is_known_by_its_count() {
        let scan = |d: &Deferred| d.copies.iter().any(|s| matches!(s, Step::Copy(..) | Step::Run(_)));
        // Off, on and verify say the same of the list.
        let same = |d: &Deferred, there: bool| {
            assert_eq!(scan(d), there);
            for mode in 0..=2 {
                assert_eq!(any_in(mode, "a test", d.digest.title_writes, || scan(d)), there, "mode {mode}");
            }
        };
        let mut deferred = Deferred::default();
        deferred.copies.push(Step::Host(Box::new(|| {}), (0, 0)));
        deferred.copies.push(Step::Fill(1, 2, 3, None));
        deferred.digest_from_steps();
        same(&deferred, false);
        deferred.copies.insert(0, Step::Copy(0x1000, 0x2000, 16));
        deferred.digest_from_steps();
        same(&deferred, true);
        assert_eq!((deferred.digest.title_writes, deferred.digest.placed, deferred.digest.writes), (1, 0, 0));
        deferred.copies.remove(0);
        deferred.copies.push(Step::Run(Box::new(|| {})));
        deferred.copies.push(Step::Copy(1, 2, 3));
        deferred.digest_from_steps();
        same(&deferred, true);
        assert_eq!(deferred.digest.title_writes, 2);
        deferred.copies.truncate(2);
        deferred.digest_from_steps();
        same(&deferred, false);
        assert_eq!((deferred.digest.title_writes, deferred.digest.placed, deferred.digest.writes), (0, 0, 0));
    }

    /// The switch: on unless turned off (`0`); verify when asked for.
    #[test]
    fn the_digest_is_on_unless_turned_off() {
        assert_eq!([Some("0"), Some(" 0 ")].map(mode_of), [0; 2]);
        assert_eq!([None, Some(""), Some("1"), Some("on"), Some("2")].map(mode_of), [1; 5]);
        assert_eq!([Some("verify"), Some("verify\n")].map(mode_of), [2, 2]);
    }

    /// A list whose every copy's range lies in what was refreshed in front
    /// has no step outside it; one with a range that does not has such a step.
    #[test]
    fn a_list_is_covered_when_every_one_of_its_steps_is() {
        let mut rng = Rng(31);
        let (mut covered, mut not) = (0, 0);
        for round in 0..400 {
            let (count, copies) = (1 + rng.next(60), 1 + rng.next(6));
            let steps = list(&mut rng, count, copies, false);
            let mut ahead: ByCopy<(usize, usize)> = ByCopy::default();
            for copy in 1..=6 {
                if rng.next(8) != 0 {
                    ahead.insert(copy, (0x1000 * rng.next(3), 0x1000 * (40 + rng.next(60))));
                }
            }
            let inside = |copy: usize, from: usize, to: usize| ahead.get(&copy).is_some_and(|&(a, b)| a <= from && to <= b);
            let by_steps = steps.iter().all(|s| match *s {
                S::Refresh(copy, from, to) => inside(copy, from, to),
                S::Write(_) => true,
            });
            let by_digest = digest_of(&steps).iter().all(|(key, _, from, to)| inside(key, from, to));
            assert_eq!(by_steps, by_digest, "round {round}");
            if by_digest { covered += 1 } else { not += 1 }
        }
        // (Both cases came up.)
        assert!(covered > 20 && not > 20, "{covered} covered, {not} not");
    }
}
