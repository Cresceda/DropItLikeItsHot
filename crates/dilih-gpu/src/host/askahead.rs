//! (`DILIH_ASK_AHEAD=1`, live; off unless set) The next submission's write-watch asking, made on
//! a thread of its own while this one's lists' steps run, and taken up by that submission when
//! it begins.
//!
//! **Why** (AO114, `DILIH_PREP_SPLIT`, pan, baseline): the submitting thread's asking was 7.3-7.5
//! ms of a usual frame (on the processor 4.1) and 11.4-15.9 ms of a long one (5.9-6.6): 330-420
//! kernel askings a frame whose time per call doubled in the long frames, while the lists' steps
//! stayed work. `DILIH_ASK_FIRST` moved the asking to another thread but waited for it at once
//! (preparing -6.8 ms, the wait +7 to +11 ms under "the heaps' records and the sweep"): nothing
//! ran beside it. Here it runs beside the submission before, whose steps take 20-40 ms.
//!
//! **How.** After a submission's own asking ([`launch`], on the line's thread): the host lists of
//! the next submissions in the line that are free to go now (`crate::queue::free_lists`: up to
//! the first unmet wait, untranslated lists or list that waits for a value) give the ranges their
//! steps refresh (as the submission's own asking would: `digest::spans`), worked out here, and a
//! thread of its own asks the kernel about them (`crate::watch::askahead::ask`), which leaves the
//! standing asking of the submission being prepared alone. The next submission ([`ask`]) waits
//! for that asking if it is not done, and takes it up only if all its title lists were among
//! those it was made for and no flights were waited for or settled since its own start (as
//! `DILIH_ASK_FIRST` asks again whole then); else it is let go and the submission asks as before.
//!
//! **Why it is right:** see `crate::watch::askahead` (the journal's side): what it found is in the
//! journal before anything answers from it; the lists were in the line before it began, so what
//! they read the title wrote before; our writes meanwhile are noted at the taking up, or (place
//! unknown) let it go; the ranges it does not hold are asked as before. A submission joined with
//! entries put in the line after the asking began has lists it was not made for: not taken up.
//! The lists are compared by their D3D12 command lists: those of entries still in the line are
//! alive, so no other list has their address until they have run.
//!
//! A line every 5 s (`asking ahead (DILIH_ASK_AHEAD=..)`).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use super::HostList;
use crate::watch::askahead::Early;

static S: crate::live::Switch = crate::live::Switch::new("DILIH_ASK_AHEAD", crate::live::one);

/// Whether askings are made ahead (live: read at each submission's asking).
pub(crate) fn on() -> bool {
    S.on()
}

/// Submissions of the line looked at ahead, at most: a joined submission takes several.
const MOST: usize = 4;

/// An asking ahead begun: the submission whose steps it ran beside (only the one after it may take
/// it up), the command lists it was made for (sorted), and where its result comes.
struct Pending {
    after: u64,
    lists: Vec<usize>,
    done: Arc<(Mutex<Option<Early>>, Condvar)>,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// Counts since the last line: askings begun, taken up, let go (lists not the same, flights since,
/// a write of unknown place, none to look at), waits for one not done (and their microseconds),
/// microseconds on the asking thread, kernel askings (runs) and pages found, 64 KiB pages held when
/// taken up, the microseconds working out the ranges on the submitting thread.
static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
const BEGUN: usize = 0;
const TAKEN: usize = 1;
const NOT_SAME: usize = 2;
const FLIGHTS: usize = 3;
const FORGOT: usize = 4;
const WAITS: usize = 5;
const WAIT_US: usize = 6;
const THREAD_US: usize = 7;
const CALLS: usize = 8;
const FOUND: usize = 9;
const HELD_PAGES: usize = 10;
const SPANS_US: usize = 11;

fn id(list: &HostList) -> usize {
    use windows::core::Interface;
    list.list.as_raw() as usize
}

/// After submission `this`'s own asking, on the line's thread: begins the asking for the
/// submissions next in the line, if the switch is on and none is pending.
pub(super) fn launch(this: u64) {
    // One left from before this submission (taken by none: its asking went another way) is let go.
    let stale = {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if pending.as_ref().is_some_and(|p| p.after < this) { pending.take() } else { None }
    };
    if let Some(stale) = stale {
        drop(result(&stale));
    }
    if !on() || !crate::watch::askahead::usable() {
        return;
    }
    if PENDING.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return;
    }
    let began = Instant::now();
    let lists = crate::queue::free_lists(MOST);
    if lists.is_empty() {
        return;
    }
    // SAFETY: entries in the line, which only this thread (the line's) takes out; title threads
    // only add to its end (`crate::queue::free_lists`). Read here, before this thread goes on.
    let runs: Vec<&HostList> = lists.iter().map(|&l| unsafe { &*l }).collect();
    let spans = super::digest::spans(&runs, crate::shadow::Shadow::asked_ahead);
    let mut ids: Vec<usize> = runs.iter().map(|l| id(l)).collect();
    ids.sort_unstable();
    COUNTS[SPANS_US].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    if spans.is_empty() {
        return;
    }
    let done = Arc::new((Mutex::new(None), Condvar::new()));
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { after: this, lists: ids, done: done.clone() });
    COUNTS[BEGUN].fetch_add(1, Relaxed);
    run(Box::new(move || {
        let began = Instant::now();
        let early = crate::watch::askahead::ask(&spans);
        COUNTS[THREAD_US].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        COUNTS[CALLS].fetch_add(early.calls, Relaxed);
        COUNTS[FOUND].fetch_add(early.found, Relaxed);
        *done.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(early);
        done.1.notify_all();
    }));
}

type Job = Box<dyn FnOnce() + Send>;

/// On the asking thread (made once; here and now if it cannot be).
fn run(job: Job) {
    static THREAD: std::sync::OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = std::sync::OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("dilih-ask-ahead".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("dilih-ask-ahead");
                // (The next submission may wait for it: above normal, as the submitting thread is.)
                use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
                // SAFETY: this thread's own priority.
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
                jobs.into_iter().for_each(|job| job())
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
}

/// The pending asking, waited for, if it was made for submission `this` of `runs` (begun beside the
/// one before it, every title list of them among its lists; `own`, the list of steps done on the
/// card, is ours); let go otherwise.
fn take(this: u64, runs: &[&HostList], own: Option<&HostList>) -> Option<Early> {
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    let early = result(&pending)?;
    let own = own.map(id);
    let title: Vec<usize> = runs.iter().map(|l| id(l)).filter(|&l| Some(l) != own).collect();
    (pending.after + 1 == this && made_for(&pending.lists, &title)).then_some(early).or_else(|| {
        COUNTS[NOT_SAME].fetch_add(1, Relaxed);
        None
    })
}

/// Its asking, once made (waited for).
fn result(pending: &Pending) -> Option<Early> {
    let mut slot = pending.done.0.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        let began = Instant::now();
        while slot.is_none() {
            slot = pending.done.1.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
        COUNTS[WAITS].fetch_add(1, Relaxed);
        COUNTS[WAIT_US].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }
    slot.take()
}

/// Whether an asking made for `lists` (sorted) serves a submission of `title` lists.
fn made_for(lists: &[usize], title: &[usize]) -> bool {
    !title.is_empty() && title.iter().all(|l| lists.binary_search(l).is_ok())
}

/// Submission `this`'s one asking (`ranges`): the one made ahead for it taken up if there is one
/// and nothing let it go (`settled`: flights were waited for or settled since the submission
/// began); else asked now, as before (`crate::watch::ask_once`). `ahead`: whether one may be
/// taken up here (a submission sent ahead, no up-copy check).
pub(super) fn ask(this: u64, ahead: bool, runs: &[&HostList], own: Option<&HostList>, settled: bool, ranges: &[(usize, usize)]) {
    // (Taken out whatever comes: one pending never outlives the next submission's asking.)
    let early = take(this, runs, own).filter(|_| ahead);
    if let Some(early) = early {
        if settled {
            COUNTS[FLIGHTS].fetch_add(1, Relaxed);
            drop(early);
        } else {
            let pages = early.pages();
            if crate::watch::askahead::adopt(early, ranges) {
                COUNTS[TAKEN].fetch_add(1, Relaxed);
                COUNTS[HELD_PAGES].fetch_add(pages, Relaxed);
                return;
            }
            COUNTS[FORGOT].fetch_add(1, Relaxed);
        }
    }
    crate::watch::ask_once(ranges);
}

/// The line, every 5 s while anything was counted.
pub(super) fn line() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let since = *last.get_or_insert_with(Instant::now);
    if since.elapsed().as_secs_f64() < 5.0 {
        return;
    }
    *last = Some(Instant::now());
    drop(last);
    let c: [u64; 12] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if c.iter().all(|&n| n == 0) {
        return;
    }
    tracing::info!("{}", text(&c, if on() { "1" } else { "0" }));
}

fn text(c: &[u64; 12], switch: &str) -> String {
    format!(
        "asking ahead (DILIH_ASK_AHEAD={switch}), last 5 s: {} begun, {} taken up ({:.0} MB held), let go: {} lists not the \
         ones it was made for, {} flights waited for, {} a write of ours of unknown place; {} waits for one not done ({:.1} \
         ms); on its thread {:.1} ms, {} runs asked, {} pages found written; {:.1} ms working out the ranges on the \
         submitting thread",
        c[BEGUN],
        c[TAKEN],
        c[HELD_PAGES] as f64 / 16.0,
        c[NOT_SAME],
        c[FLIGHTS],
        c[FORGOT],
        c[WAITS],
        c[WAIT_US] as f64 / 1e3,
        c[THREAD_US] as f64 / 1e3,
        c[CALLS],
        c[FOUND],
        c[SPANS_US] as f64 / 1e3,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_asking_serves_only_submissions_of_its_lists() {
        let lists = [3, 7, 9];
        assert!(made_for(&lists, &[7]));
        assert!(made_for(&lists, &[3, 9, 7]));
        assert!(!made_for(&lists, &[3, 8]), "a list put in the line after it began");
        assert!(!made_for(&lists, &[]), "no title list");
        assert!(!made_for(&[], &[1]));
    }

    #[test]
    fn the_line_names_every_count() {
        let mut c = [0u64; 12];
        c[BEGUN] = 90;
        c[TAKEN] = 80;
        c[HELD_PAGES] = 1600;
        c[NOT_SAME] = 6;
        c[FLIGHTS] = 3;
        c[FORGOT] = 1;
        c[WAITS] = 4;
        c[WAIT_US] = 2500;
        c[THREAD_US] = 600_000;
        c[CALLS] = 9000;
        c[FOUND] = 12000;
        c[SPANS_US] = 50_000;
        let s = text(&c, "1");
        assert!(s.starts_with("asking ahead (DILIH_ASK_AHEAD=1), last 5 s: 90 begun, 80 taken up (100 MB held)"), "{s}");
        assert!(s.contains("6 lists not the ones it was made for, 3 flights waited for, 1 a write of ours"), "{s}");
        assert!(s.contains("4 waits for one not done (2.5 ms); on its thread 600.0 ms, 9000 runs asked, 12000 pages"), "{s}");
        assert!(s.contains("50.0 ms working out the ranges"), "{s}");
    }

    #[test]
    fn nothing_pending_takes_nothing() {
        // (No line in a test: nothing is begun.)
        assert!(crate::queue::free_lists(MOST).is_empty());
        if PENDING.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            assert!(take(1, &[], None).is_none());
        }
    }
}
