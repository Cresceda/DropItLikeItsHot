use super::super::{wide, wide_each, Job};
use super::{caller_stay, take, text, us_of, CALLS, ALONE, NO_HELPER, TEST};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The switches for one test, put back after it (also when it fails).
struct Set;
impl Set {
    fn new(spin: u64, inline: u64) -> Set {
        TEST[0].store(spin, Ordering::Relaxed);
        TEST[1].store(inline, Ordering::Relaxed);
        TEST[2].store(u64::MAX, Ordering::Relaxed);
        Set
    }
}
impl Drop for Set {
    fn drop(&mut self) {
        TEST[0].store(u64::MAX, Ordering::Relaxed);
        TEST[1].store(u64::MAX, Ordering::Relaxed);
        TEST[2].store(u64::MAX, Ordering::Relaxed);
    }
}

#[test]
fn microseconds_of_the_switches() {
    assert_eq!(us_of(None), 0);
    assert_eq!(us_of(Some(" 300 ")), 300);
    assert_eq!(us_of(Some("5000")), 2_000);
    assert_eq!(us_of(Some("x")), 0);
    assert_eq!(us_of(Some("0")), 0);
}

/// Every number done exactly once, all of them before the call returns, with either switch,
/// for calls short and long (some numbers slow, so the time alone runs out inside the call).
#[test]
fn every_number_once_with_every_setting() {
    for (spin, inline, helpers) in [(0, 0, 1), (200, 0, 1), (200, 0, 16), (0, 30, 1), (200, 30, 2), (2_000, 2_000, 1), (50, 1, 16)] {
        let _set = Set::new(spin, inline);
        TEST[2].store(helpers, Ordering::Relaxed);
        for n in [0usize, 1, 2, 3, 5, 64, 300, 5_000] {
            let done: Arc<Vec<AtomicUsize>> = Arc::new((0..n).map(|_| AtomicUsize::new(0)).collect());
            let d = done.clone();
            wide_each(n, move |i| {
                if i % 97 == 3 {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                d[i].fetch_add(1, Ordering::Relaxed);
            });
            assert!(
                done.iter().all(|c| c.load(Ordering::Relaxed) == 1),
                "spin {spin} inline {inline} n {n}: not every number once"
            );
        }
    }
}

/// [`wide`]'s jobs: each run once, all before it returns, with either switch.
#[test]
fn every_job_once_with_every_setting() {
    for (spin, inline) in [(0, 0), (300, 0), (0, 20), (300, 20), (0, 2_000)] {
        let _set = Set::new(spin, inline);
        for n in [2usize, 3, 9, 40] {
            let done = Arc::new(AtomicUsize::new(0));
            let jobs: Vec<Job> = (0..n)
                .map(|i| {
                    let done = done.clone();
                    Box::new(move || {
                        if i % 4 == 1 {
                            std::thread::sleep(std::time::Duration::from_micros(150));
                        }
                        done.fetch_add(1, Ordering::Relaxed);
                    }) as Job
                })
                .collect();
            wide(jobs);
            assert_eq!(done.load(Ordering::Relaxed), n, "spin {spin} inline {inline} n {n}");
        }
    }
}

/// A short call with time enough alone hands nothing out; one longer than the time hands the
/// rest out, and still does every number once.
#[test]
fn short_calls_alone_long_ones_handed_out() {
    let _set = Set::new(0, 1_000);
    take();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    wide_each(8, move |_| {
        h.fetch_add(1, Ordering::Relaxed);
    });
    let c = take();
    assert_eq!(hits.load(Ordering::Relaxed), 8);
    assert_eq!((c[CALLS], c[ALONE]), (1, 1), "a short call: alone");

    // 40 numbers of 100 us: 4 ms of work, the time alone (1 ms) runs out.
    let done: Arc<Vec<AtomicUsize>> = Arc::new((0..40).map(|_| AtomicUsize::new(0)).collect());
    let d = done.clone();
    wide_each(40, move |i| {
        std::thread::sleep(std::time::Duration::from_micros(100));
        d[i].fetch_add(1, Ordering::Relaxed);
    });
    let c = take();
    assert!(done.iter().all(|c| c.load(Ordering::Relaxed) == 1));
    assert_eq!((c[CALLS], c[ALONE]), (1, 0), "a long call: handed out");
}

/// The caller's wait awake: done at once is done; with the switch off it does not wait; with it
/// on it waits up to the time and says whether the work was done.
#[test]
fn the_callers_wait_awake() {
    let _set = Set::new(0, 0);
    assert_eq!(caller_stay(|| true), (true, 0));
    assert_eq!(caller_stay(|| false), (false, 0));
    let _set = Set::new(100, 0);
    let (done, ns) = caller_stay(|| false);
    assert!(!done && ns >= 100_000, "{ns}");
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f = flag.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_micros(20));
        f.store(true, Ordering::Release);
    });
    let _set = Set::new(2_000, 0);
    let (done, _) = caller_stay(|| flag.load(Ordering::Acquire));
    t.join().unwrap();
    // (A slow PC may take longer than 2 ms to start the thread: then not done, never wrong.)
    assert!(!done || flag.load(Ordering::Acquire));
}

/// The line: nothing without calls; with them, its parts.
#[test]
fn the_line() {
    let _set = Set::new(0, 0);
    take();
    assert_eq!(text(&take(), 10.0), "");
    for _ in 0..4 {
        wide_each(64, |_| {
            std::hint::black_box(0);
        });
    }
    let c = take();
    assert_eq!(c[CALLS], 4);
    assert!(c[NO_HELPER] <= 4);
    let t = text(&c, 2.0);
    assert!(t.contains("refresh helpers' hand-off (DILIH_WIDE_SPIN=0 with 1 helpers, DILIH_WIDE_INLINE_US=0) per frame: 2.0 calls"), "{t}");
    assert!(t.contains("(128 numbers)"), "{t}");
    assert!(t.contains("ms saved"), "{t}");
}
