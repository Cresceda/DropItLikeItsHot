//! Retired objects dropped by a thread of ours, a slice at a time
//! (`DILIH_BURY_PACE=<ms>`; on by default since 2026-12-03, 2 ms, tested in the
//! pan bench AO113 and the live A/B AO114; `=0` off: by the thread that finished
//! the submission, all at once, as before).
//!
//! What the title lets go of while a submission may still use it (textures'
//! host copies, copies of title memory, the resources descriptor slots showed,
//! ray-tracing buffers, scratch on its way back to a pool) waits in
//! [`super::RETIRED`] until that submission and [`super::bury_lag`] more have
//! finished; then [`super::bury`] drops it on the thread that saw them finish:
//! the submitting thread, or the one landing flights. In the pan bench that was
//! 7 % of the time lost in frames over 100 ms (five runs), and in run AO107 one
//! frame of 311 ms had 302 ms of it. A drop is not free: a resource's memory goes
//! back to the driver (and under memory pressure, which the pan brings, that may
//! wait on the video memory manager), a copy of title memory gives its pages
//! back to the system page by page, and after a pan thousands come due at once.
//!
//! With the switch, [`bury`] takes out what is due, as before, and hands it to a
//! thread of ours ("dilih-bury"), which drops it in the order it came due, in
//! slices of `<ms>` (each object is dropped whole: one slow drop can pass it),
//! with a pause of a millisecond between slices while more waits, so that a
//! drop that holds a lock of the driver's does not hold it for long. Dropping
//! later than before is always allowed: the card finished with what is handed
//! over (that is what [`super::bury`] waits for), and nothing of ours names it.
//!
//! Also with the switch, the idea of Darner's PR #81 (412a0ec, "release eligible
//! resources from unordered retirement queues"; rewritten): the number an object
//! waits for is read before the queue's lock, so threads can push out of order,
//! and the prefix taken before stopped at the first object still waiting, with
//! due ones behind it. Here every push notes how far below the highest number
//! pushed so far it lies ([`Order`]); a due object can only lie before the first
//! one more than that far past the finished number, so [`select`] looks that far
//! and no further (at most [`REACH_MOST`] submissions).
//!
//! A line every 5 s (`dilih_gpu::host::burypace`), with the switch on or off:
//! objects dropped, their time, the most in one frame; with the switch the time
//! moved off the frame's threads, the longest slice and the longest single drop
//! (by type), how many wait and how long, and the out-of-order pushes.

use super::*;
use std::collections::VecDeque;
use std::sync::Condvar;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// A slice's time with `DILIH_BURY_PACE` unset.
const ON_BY_DEFAULT: Duration = Duration::from_millis(2);

/// A switch of milliseconds, 0.1 to 100: `default` unset (or blank); `None`
/// (off) at `0`, under it or not a number.
pub(super) fn read_ms(value: Option<&str>, default: Option<Duration>) -> Option<Duration> {
    let value = value.map(str::trim).filter(|v| !v.is_empty());
    let Some(value) = value else { return default };
    let ms: f64 = value.parse().ok()?;
    (ms.is_finite() && ms > 0.0).then(|| Duration::from_secs_f64(ms.clamp(0.1, 100.0) / 1e3))
}

/// A slice's time; `None`: off (`DILIH_BURY_PACE=0`). Unset, [`ON_BY_DEFAULT`];
/// in unit tests off, as before (they start no thread of ours unless asked).
fn budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let default = (!cfg!(test)).then_some(ON_BY_DEFAULT);
        read_ms(std::env::var("DILIH_BURY_PACE").ok().as_deref(), default)
    })
}

/// Whether retired objects are dropped by the thread of ours.
pub(super) fn on() -> bool {
    budget().is_some()
}

/// The pause between two slices while more waits.
const PAUSE: Duration = Duration::from_millis(1);

/// The farthest [`select`] looks past the finished number, in submissions.
const REACH_MOST: u64 = 16;

/// How far out of order the retired queue's numbers came.
struct Order {
    /// The highest number pushed.
    high: AtomicU64,
    /// The deepest push below it, this second and the one before.
    reach: [AtomicU64; 2],
    /// When the second began (ms).
    second: AtomicU64,
    /// Since the line: pushes below the highest, the deepest.
    below: AtomicU64,
    deepest: AtomicU64,
}

impl Order {
    const fn new() -> Order {
        Order {
            high: AtomicU64::new(0),
            reach: [const { AtomicU64::new(0) }; 2],
            second: AtomicU64::new(0),
            below: AtomicU64::new(0),
            deepest: AtomicU64::new(0),
        }
    }

    /// A push of `at` (under the queue's lock).
    fn pushed(&self, at: u64) {
        let high = self.high.fetch_max(at, Relaxed);
        if at < high {
            let depth = high - at;
            self.reach[0].fetch_max(depth, Relaxed);
            self.below.fetch_add(1, Relaxed);
            self.deepest.fetch_max(depth, Relaxed);
        }
    }

    /// How far [`select`] looks at `now` (ms): the deepest push of this second
    /// and the last, at most [`REACH_MOST`].
    fn reach(&self, now: u64) -> u64 {
        let second = self.second.load(Relaxed);
        if now >= second + 1000 && self.second.compare_exchange(second, now, Relaxed, Relaxed).is_ok() {
            self.reach[1].store(self.reach[0].swap(0, Relaxed), Relaxed);
        }
        self.reach[0].load(Relaxed).max(self.reach[1].load(Relaxed)).min(REACH_MOST)
    }
}

static ORDER: Order = Order::new();

/// Pushes `entry` on the retired queue `queue` (under its lock), noting its order.
pub(super) fn push<T>(queue: &mut VecDeque<(u64, T)>, entry: (u64, T)) {
    ORDER.pushed(entry.0);
    queue.push_back(entry);
}

/// Moves what is due at `finished` from `queue` to `done`, in queue order: the
/// prefix, and of the entries up to the first more than `reach` past
/// `finished` those due. How many of those came from behind a later one.
fn select<T>(queue: &mut VecDeque<(u64, T)>, finished: u64, reach: u64, done: &mut Vec<(u64, T)>) -> u64 {
    let n = queue.iter().take_while(|(at, _)| *at <= finished).count();
    done.extend(queue.drain(..n));
    if reach == 0 {
        return 0;
    }
    // A due entry behind one numbered `g` was pushed at most `reach` below
    // `g`: past an entry beyond `finished + reach` there is none.
    let end = finished.saturating_add(reach);
    let window = queue.iter().position(|(at, _)| *at > end).unwrap_or(queue.len());
    if !queue.range(..window).any(|(at, _)| *at <= finished) {
        return 0;
    }
    let mut kept = Vec::with_capacity(window);
    let mut found = 0;
    for entry in queue.drain(..window) {
        if entry.0 <= finished {
            done.push(entry);
            found += 1;
        } else {
            kept.push(entry);
        }
    }
    for entry in kept.into_iter().rev() {
        queue.push_front(entry);
    }
    found
}

/// What the dropping thread does, and how it went.
struct Pacer<T> {
    waiting: Mutex<(VecDeque<(Instant, T)>, bool)>,
    ready: Condvar,
}

/// Counts since the line, of the dropping thread or of the threads that drop
/// as before.
struct Stats {
    /// Objects, of them resources (a slot's), slices (or buries), microseconds.
    objects: AtomicU64,
    resources: AtomicU64,
    slices: AtomicU64,
    us: AtomicU64,
    /// The longest slice (or bury) and its objects.
    longest: AtomicU64,
    longest_objects: AtomicU64,
    /// The longest single drop and what it was.
    single: AtomicU64,
    single_what: Mutex<&'static str>,
    /// The frame the sum is of, the sum, the most in one frame (us).
    frame: AtomicU64,
    frame_us: AtomicU64,
    frame_most: AtomicU64,
    /// Waiting: the most at a hand-over, the longest wait (us); the frame
    /// threads' time handing over (us), due ones found behind a later one.
    most_waiting: AtomicU64,
    longest_wait: AtomicU64,
    handing: AtomicU64,
    behind: AtomicU64,
    /// When the line was last said (ms).
    said: AtomicU64,
}

impl Stats {
    const fn new() -> Stats {
        Stats {
            objects: AtomicU64::new(0),
            resources: AtomicU64::new(0),
            slices: AtomicU64::new(0),
            us: AtomicU64::new(0),
            longest: AtomicU64::new(0),
            longest_objects: AtomicU64::new(0),
            single: AtomicU64::new(0),
            single_what: Mutex::new(""),
            frame: AtomicU64::new(0),
            frame_us: AtomicU64::new(0),
            frame_most: AtomicU64::new(0),
            most_waiting: AtomicU64::new(0),
            longest_wait: AtomicU64::new(0),
            handing: AtomicU64::new(0),
            behind: AtomicU64::new(0),
            said: AtomicU64::new(0),
        }
    }

    /// A slice (or a bury) of `objects` (`resources` of them) that took `us` in frame `frame`.
    fn slice(&self, objects: u64, resources: u64, us: u64, frame: u64) {
        self.objects.fetch_add(objects, Relaxed);
        self.resources.fetch_add(resources, Relaxed);
        self.slices.fetch_add(1, Relaxed);
        self.us.fetch_add(us, Relaxed);
        if us > self.longest.fetch_max(us, Relaxed) {
            self.longest_objects.store(objects, Relaxed);
        }
        // (Threads that drop as before can race here: the sum is near enough.)
        if self.frame.swap(frame, Relaxed) != frame {
            self.frame_us.store(0, Relaxed);
        }
        let sum = self.frame_us.fetch_add(us, Relaxed) + us;
        self.frame_most.fetch_max(sum, Relaxed);
    }

    /// One drop of `what` took `us`, after waiting `waited` us.
    fn single(&self, what: &'static str, us: u64, waited: u64) {
        if us > self.single.fetch_max(us, Relaxed) {
            *self.single_what.lock().unwrap_or_else(|e| e.into_inner()) = what;
        }
        self.longest_wait.fetch_max(waited, Relaxed);
    }

    /// The counts since the last line, taken.
    fn take(&self) -> Taken {
        Taken {
            objects: self.objects.swap(0, Relaxed),
            resources: self.resources.swap(0, Relaxed),
            slices: self.slices.swap(0, Relaxed),
            us: self.us.swap(0, Relaxed),
            longest: self.longest.swap(0, Relaxed),
            longest_objects: self.longest_objects.swap(0, Relaxed),
            single: self.single.swap(0, Relaxed),
            single_what: std::mem::take(&mut *self.single_what.lock().unwrap_or_else(|e| e.into_inner())),
            frame_most: self.frame_most.swap(0, Relaxed),
            most_waiting: self.most_waiting.swap(0, Relaxed),
            longest_wait: self.longest_wait.swap(0, Relaxed),
            handing: self.handing.swap(0, Relaxed),
            behind: self.behind.swap(0, Relaxed),
        }
    }
}

/// [`Stats`] taken for a line.
#[derive(Debug, Default)]
struct Taken {
    objects: u64,
    resources: u64,
    slices: u64,
    us: u64,
    longest: u64,
    longest_objects: u64,
    single: u64,
    single_what: &'static str,
    frame_most: u64,
    most_waiting: u64,
    longest_wait: u64,
    handing: u64,
    behind: u64,
}

/// The most taken from the waiting line at one lock.
const TAKE: usize = 64;

impl<T> Pacer<T> {
    const fn new() -> Pacer<T> {
        Pacer { waiting: Mutex::new((VecDeque::new(), false)), ready: Condvar::new() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (VecDeque<(Instant, T)>, bool)> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands `objects` over; how many wait now.
    fn hand(&self, objects: impl IntoIterator<Item = T>) -> usize {
        let now = Instant::now();
        let mut waiting = self.lock();
        waiting.0.extend(objects.into_iter().map(|object| (now, object)));
        let n = waiting.0.len();
        drop(waiting);
        self.ready.notify_one();
        n
    }

    /// No more comes: the thread ends once all is dropped (tests).
    #[cfg(test)]
    fn close(&self) {
        self.lock().1 = true;
        self.ready.notify_one();
    }

    /// The dropping thread: in order, slices of `budget` with `pause` between
    /// them while more waits. `what` names an object (and says whether it is a
    /// resource), `frame` is the frame now.
    fn run(&self, budget: Duration, pause: Duration, what: fn(&T) -> (&'static str, bool), frame: fn() -> u64, stats: &Stats) {
        loop {
            {
                let mut waiting = self.lock();
                while waiting.0.is_empty() {
                    if waiting.1 {
                        return;
                    }
                    waiting = self.ready.wait(waiting).unwrap_or_else(|e| e.into_inner());
                }
            }
            let began = Instant::now();
            let (mut objects, mut resources) = (0, 0);
            let mut at = began;
            'slice: loop {
                let mut taken: VecDeque<(Instant, T)> = {
                    let mut waiting = self.lock();
                    let n = waiting.0.len().min(TAKE);
                    waiting.0.drain(..n).collect()
                };
                if taken.is_empty() {
                    break;
                }
                while let Some((since, object)) = taken.pop_front() {
                    if objects > 0 && at.duration_since(began) >= budget {
                        // The rest goes back, in front, in its order.
                        taken.push_front((since, object));
                        let mut waiting = self.lock();
                        for entry in taken.into_iter().rev() {
                            waiting.0.push_front(entry);
                        }
                        break 'slice;
                    }
                    let (name, resource) = what(&object);
                    drop(object);
                    let now = Instant::now();
                    stats.single(name, now.duration_since(at).as_micros() as u64, at.duration_since(since).as_micros() as u64);
                    at = now;
                    objects += 1;
                    resources += u64::from(resource);
                }
            }
            stats.slice(objects, resources, at.duration_since(began).as_micros() as u64, frame());
            if !self.lock().0.is_empty() {
                std::thread::sleep(pause);
            }
        }
    }
}

/// What a retired object is called in the line; whether it is a slot's resource.
fn what(object: &Retired) -> (&'static str, bool) {
    match object {
        Retired::Any(_, name) => (*name, false),
        Retired::Resource(_) => ("ID3D12Resource", true),
    }
}

static STATS: Stats = Stats::new();

/// The dropping thread's way in, once it runs; `None` if it could not start.
fn pacer() -> Option<&'static Pacer<Retired>> {
    static PACER: OnceLock<Option<&'static Pacer<Retired>>> = OnceLock::new();
    *PACER.get_or_init(|| {
        let budget = budget()?;
        let pacer: &'static Pacer<Retired> = Box::leak(Box::new(Pacer::new()));
        let run = move || pacer.run(budget, PAUSE, what, crate::queue::presents_so_far, &STATS);
        match std::thread::Builder::new().name("dilih-bury".into()).spawn(run) {
            Ok(_) => Some(pacer),
            Err(e) => {
                tracing::warn!(error = %e, "no thread to drop retired objects (DILIH_BURY_PACE): dropped where they come due");
                None
            }
        }
    })
}

/// [`super::bury`] with the switch: what is due at `finished` (the lag taken
/// off) to the dropping thread. False if that thread does not run: the
/// caller drops as before.
pub(super) fn bury(retired: &Mutex<VecDeque<(u64, Retired)>>, finished: u64, due: &mut Vec<(u64, Retired)>) -> bool {
    let Some(pacer) = pacer() else { return false };
    // (`DILIH_RETIRE_SHARDS`) What the queues per group of threads had due goes first.
    let mut done = std::mem::take(due);
    let _held = crate::smooth::Held::new(crate::smooth::Stall::Drops);
    let began = Instant::now();
    let behind = {
        let mut queue = retired.lock().unwrap_or_else(|e| e.into_inner());
        select(&mut queue, finished, ORDER.reach(now_ms()), &mut done)
    };
    if !done.is_empty() {
        let waiting = pacer.hand(done.into_iter().map(|(_, object)| object)) as u64;
        STATS.most_waiting.fetch_max(waiting, Relaxed);
    }
    STATS.behind.fetch_add(behind, Relaxed);
    STATS.handing.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    say();
    true
}

/// [`super::bury`] without the switch dropped `count` objects in `took`.
pub(super) fn dropped_here(count: usize, took: Duration) {
    STATS.slice(count as u64, 0, took.as_micros() as u64, crate::queue::presents_so_far());
    say();
}

/// The line, every 5 s.
fn say() {
    let now = now_ms();
    let said = STATS.said.load(Relaxed);
    if now < said + 5000 || STATS.said.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let taken = STATS.take();
    super::retireshards::line();
    let order = [ORDER.below.swap(0, Relaxed), ORDER.deepest.swap(0, Relaxed)];
    let waiting = pacer_waiting();
    tracing::info!("{}", line(budget(), &taken, order, waiting));
}

/// How many wait for the dropping thread now (0 without it).
fn pacer_waiting() -> u64 {
    if !on() {
        return 0;
    }
    pacer().map_or(0, |pacer| pacer.lock().0.len() as u64)
}

/// A type's name without its paths (`alloc::sync::Arc<dilih_gpu::shadow::Shadow>`: `Arc<Shadow>`).
fn short(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut word = String::new();
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else if c == ':' && chars.peek() == Some(&':') {
            chars.next();
            word.clear();
        } else {
            out.push_str(&word);
            word.clear();
            out.push(c);
        }
    }
    out.push_str(&word);
    out
}

/// The line of `taken`, with `order` (pushes below the highest, the deepest)
/// and `waiting` objects waiting now; `budget` the switch's.
fn line(budget: Option<Duration>, taken: &Taken, [below, deepest]: [u64; 2], waiting: u64) -> String {
    let ms = |us: u64| us as f64 / 1e3;
    let Some(budget) = budget else {
        return format!(
            "retired objects (DILIH_BURY_PACE off: dropped by the thread that finished the submission): {} dropped in {} buries \
             since the last line, {:.1} ms; the longest bury {:.1} ms ({} objects), the most in one frame {:.1} ms; pushed out of \
             order {below} (the deepest {deepest} submissions)",
            taken.objects,
            taken.slices,
            ms(taken.us),
            ms(taken.longest),
            taken.longest_objects,
            ms(taken.frame_most),
        );
    };
    format!(
        "retired objects (DILIH_BURY_PACE={} ms: dropped by a thread of ours): {} dropped since the last line ({} slots' \
         resources), {:.1} ms moved off the frame's threads, the most in one frame {:.1} ms; {} slices, the longest {:.1} ms \
         ({} objects); the longest single drop {:.1} ms ({}); waiting now {waiting}, the most {}, the longest wait {:.1} ms; \
         handing over {:.1} ms; pushed out of order {below} (the deepest {deepest} submissions), due ones found behind a later \
         one {}",
        budget.as_secs_f64() * 1e3,
        taken.objects,
        taken.resources,
        ms(taken.us),
        ms(taken.frame_most),
        taken.slices,
        ms(taken.longest),
        taken.longest_objects,
        ms(taken.single),
        if taken.single_what.is_empty() { "none".to_string() } else { short(taken.single_what) },
        taken.most_waiting,
        ms(taken.longest_wait),
        ms(taken.handing),
        taken.behind,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    /// Unset (or blank), 2 ms; `0` turns it off; a value is read in milliseconds.
    #[test]
    fn the_pace_is_on_unless_turned_off() {
        let read = |value| read_ms(value, Some(ON_BY_DEFAULT));
        assert_eq!(read(None), Some(Duration::from_millis(2)));
        assert_eq!(read(Some(" ")), Some(Duration::from_millis(2)));
        assert_eq!(read(Some("0")), None);
        assert_eq!(read(Some(" 0 ")), None);
        assert_eq!(read(Some("-1")), None);
        assert_eq!(read(Some("x")), None);
        assert_eq!(read(Some("NaN")), None);
        assert_eq!(read(Some("2")), Some(Duration::from_millis(2)));
        assert_eq!(read(Some(" 0.5 ")), Some(Duration::from_micros(500)));
        assert_eq!(read(Some("0.01")), Some(Duration::from_micros(100)));
        assert_eq!(read(Some("1000")), Some(Duration::from_millis(100)));
        assert_eq!(read_ms(None, None), None, "unit tests: off unless given, as before");
    }

    fn numbers<T>(entries: &[(u64, T)]) -> Vec<u64> {
        entries.iter().map(|(at, _)| *at).collect()
    }

    #[test]
    fn an_ordered_queue_gives_its_prefix() {
        let mut queue: VecDeque<(u64, char)> = [(100, 'a'), (110, 'b'), (110, 'c'), (120, 'd')].into();
        let mut done = Vec::new();
        assert_eq!(select(&mut queue, 99, 4, &mut done), 0);
        assert!(done.is_empty());
        assert_eq!(select(&mut queue, 110, 4, &mut done), 0);
        assert_eq!(done, [(100, 'a'), (110, 'b'), (110, 'c')]);
        assert_eq!(numbers(&queue.iter().copied().collect::<Vec<_>>()), [120]);
    }

    #[test]
    fn due_ones_behind_a_later_one_are_found_within_reach() {
        let mut queue: VecDeque<(u64, char)> = [(102, 'a'), (100, 'b'), (101, 'c'), (103, 'd'), (101, 'e')].into();
        let mut done = Vec::new();
        // As before (no reach): the head waits, and all behind it.
        assert_eq!(select(&mut queue, 101, 0, &mut done), 0);
        assert!(done.is_empty());
        assert_eq!(select(&mut queue, 101, 2, &mut done), 3);
        assert_eq!(done, [(100, 'b'), (101, 'c'), (101, 'e')]);
        assert_eq!(queue.iter().copied().collect::<Vec<_>>(), [(102, 'a'), (103, 'd')]);
    }

    #[test]
    fn nothing_past_the_reach_is_looked_at() {
        // 100 lies behind 200: a push 100 below. With a reach of 5 the look
        // stops at 200 and 100 waits for the prefix, as before.
        let mut queue: VecDeque<(u64, u32)> = [(103, 0), (200, 1), (100, 2)].into();
        let mut done = Vec::new();
        assert_eq!(select(&mut queue, 101, 5, &mut done), 0);
        assert!(done.is_empty());
        assert_eq!(select(&mut queue, 103, 5, &mut done), 0);
        assert_eq!(numbers(&done), [103]);
        assert_eq!(select(&mut queue, 200, 5, &mut done), 0);
        assert_eq!(numbers(&done), [103, 200, 100]);
    }

    /// Every sequence of six pushes of numbers 0 to 3, the reach the deepest
    /// push below the highest ([`Order`]): each select gives exactly what is
    /// due, in queue order, and keeps the rest in order.
    #[test]
    fn with_the_reach_of_the_pushes_every_due_one_is_found() {
        for code in 0..4u32.pow(6) {
            let order = Order::new();
            let mut queue = VecDeque::new();
            let mut expected = Vec::new();
            for i in 0..6 {
                let at = u64::from((code >> (2 * i)) & 3);
                order.pushed(at);
                queue.push_back((at, i));
                expected.push((at, i));
            }
            let reach = order.reach[0].load(Relaxed);
            for finished in 0..4 {
                let (due, wait): (Vec<_>, Vec<_>) = expected.into_iter().partition(|(at, _)| *at <= finished);
                let mut done = Vec::new();
                select(&mut queue, finished, reach, &mut done);
                assert_eq!(done, due, "code {code} finished {finished}");
                assert!(queue.iter().eq(wait.iter()), "code {code} finished {finished}");
                expected = wait;
            }
        }
    }

    #[test]
    fn the_order_notes_pushes_below_the_highest() {
        let order = Order::new();
        for at in [5, 7, 6, 7, 3, 9] {
            order.pushed(at);
        }
        assert_eq!(order.below.load(Relaxed), 2);
        assert_eq!(order.deepest.load(Relaxed), 4);
        assert_eq!(order.reach(0), 4);
        // A second later the deepest of the last second still counts; two seconds later not.
        assert_eq!(order.reach(1000), 4);
        order.pushed(8);
        assert_eq!(order.reach(1000), 4);
        assert_eq!(order.reach(2000), 1);
        assert_eq!(order.reach(3000), 0);
        order.pushed(100);
        order.pushed(0);
        assert_eq!(order.reach(3000), REACH_MOST, "at most REACH_MOST");
    }

    /// Notes its drop: in which order, on which thread, and takes `ms` doing it.
    struct Noted {
        n: u32,
        ms: u64,
        log: Arc<Mutex<Vec<(u32, std::thread::ThreadId)>>>,
    }

    impl Drop for Noted {
        fn drop(&mut self) {
            if self.ms > 0 {
                std::thread::sleep(Duration::from_millis(self.ms));
            }
            self.log.lock().unwrap().push((self.n, std::thread::current().id()));
        }
    }

    fn noted(_: &Noted) -> (&'static str, bool) {
        ("Noted", false)
    }

    static FRAME: AtomicU32 = AtomicU32::new(0);

    fn frame() -> u64 {
        u64::from(FRAME.load(Relaxed))
    }

    #[test]
    fn what_is_handed_over_is_dropped_once_in_order_by_the_other_thread() {
        let pacer: Arc<Pacer<Noted>> = Arc::new(Pacer::new());
        let stats: Arc<Stats> = Arc::new(Stats::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let thread = {
            let (pacer, stats) = (pacer.clone(), stats.clone());
            std::thread::spawn(move || pacer.run(Duration::from_millis(1), Duration::from_micros(200), noted, frame, &stats))
        };
        for batch in 0..10 {
            pacer.hand((0..300).map(|i| Noted { n: batch * 300 + i, ms: 0, log: log.clone() }));
        }
        pacer.close();
        thread.join().unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 3000);
        assert!(log.iter().enumerate().all(|(i, (n, _))| *n == i as u32), "in the order handed over");
        assert!(log.iter().all(|(_, by)| *by != std::thread::current().id()));
        let taken = stats.take();
        assert_eq!(taken.objects, 3000);
        assert_eq!(taken.single_what, "Noted");
        assert!(taken.slices >= 1);
    }

    #[test]
    fn a_slice_keeps_to_its_budget_but_drops_one_at_least() {
        let pacer: Arc<Pacer<Noted>> = Arc::new(Pacer::new());
        let stats: Arc<Stats> = Arc::new(Stats::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        // 2 ms drops in slices of 3 ms: two a slice (the second passes the
        // budget, the third waits), and each one alone in slices of 1 ms.
        pacer.hand((0..12).map(|n| Noted { n, ms: 2, log: log.clone() }));
        pacer.close();
        pacer.run(Duration::from_millis(3), Duration::from_micros(100), noted, frame, &stats);
        let taken = stats.take();
        assert_eq!(taken.objects, 12);
        assert!(taken.slices >= 4, "{taken:?}");
        assert!(taken.longest_objects <= 3, "{taken:?}");
        assert!(taken.single >= 2000, "{taken:?}");
        assert_eq!(log.lock().unwrap().iter().map(|(n, _)| *n).collect::<Vec<_>>(), (0..12).collect::<Vec<_>>());
        pacer.hand((12..15).map(|n| Noted { n, ms: 2, log: log.clone() }));
        pacer.run(Duration::from_micros(100), Duration::from_micros(100), noted, frame, &stats);
        let taken = stats.take();
        assert_eq!((taken.objects, taken.slices, taken.longest_objects), (3, 3, 1));
    }

    #[test]
    fn the_most_in_a_frame_sums_the_frames_slices() {
        let stats = Stats::new();
        stats.slice(10, 0, 1_000, 1);
        stats.slice(10, 0, 2_000, 1);
        stats.slice(10, 4, 500, 2);
        let taken = stats.take();
        assert_eq!((taken.objects, taken.resources, taken.slices, taken.us), (30, 4, 3, 3_500));
        assert_eq!((taken.frame_most, taken.longest, taken.longest_objects), (3_000, 2_000, 10));
        assert_eq!(stats.take().objects, 0, "taken");
    }

    #[test]
    fn names_lose_their_paths() {
        assert_eq!(short("alloc::sync::Arc<dilih_gpu::shadow::Shadow>"), "Arc<Shadow>");
        assert_eq!(
            short("(windows::Win32::Graphics::Direct3D12::ID3D12Resource, dilih_gpu::hwrt::BlasMemory)"),
            "(ID3D12Resource, BlasMemory)"
        );
        assert_eq!(short("u32"), "u32");
    }

    #[test]
    fn the_lines_say_where_drops_went() {
        let taken = Taken {
            objects: 51_234,
            resources: 50_000,
            slices: 812,
            us: 120_400,
            longest: 30_900,
            longest_objects: 1,
            single: 30_200,
            single_what: "alloc::sync::Arc<dilih_gpu::shadow::Shadow>",
            frame_most: 35_100,
            most_waiting: 5_120,
            longest_wait: 41_000,
            handing: 2_300,
            behind: 12,
        };
        assert_eq!(
            line(Some(Duration::from_millis(2)), &taken, [40, 2], 0),
            "retired objects (DILIH_BURY_PACE=2 ms: dropped by a thread of ours): 51234 dropped since the last line (50000 slots' \
             resources), 120.4 ms moved off the frame's threads, the most in one frame 35.1 ms; 812 slices, the longest 30.9 ms (1 \
             objects); the longest single drop 30.2 ms (Arc<Shadow>); waiting now 0, the most 5120, the longest wait 41.0 ms; \
             handing over 2.3 ms; pushed out of order 40 (the deepest 2 submissions), due ones found behind a later one 12"
        );
        assert_eq!(
            line(None, &taken, [40, 2], 0),
            "retired objects (DILIH_BURY_PACE off: dropped by the thread that finished the submission): 51234 dropped in 812 buries \
             since the last line, 120.4 ms; the longest bury 30.9 ms (1 objects), the most in one frame 35.1 ms; pushed out of order \
             40 (the deepest 2 submissions)"
        );
        assert!(line(Some(Duration::from_millis(2)), &Taken::default(), [0, 0], 0).contains("the longest single drop 0.0 ms (none)"));
    }
}
