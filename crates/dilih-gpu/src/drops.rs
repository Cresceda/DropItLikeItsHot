//! Big things nothing names any more are dropped by a thread of ours with
//! `DILIH_DROP_ASIDE=1` (off unless given: by whoever lets them go, as
//! before; it has not run in the title yet).
//!
//! Letting a buffer go is not free: its mapping is taken away, its memory
//! goes back to the system page by page, and the driver is told. Under
//! memory pressure the once-a-second sweep let some fifty scratch chunks go
//! at a time (up to 160) on the submitting thread, between two submissions,
//! and the frames that held the sweep's five-second lines came out 12 to 18
//! ms longer than their neighbours in every run looked at (runs AO15a to
//! AO17, 2026-12-02). How much of that the drops themselves were is not
//! measured: the smoothness line (`crate::smooth`) times the sweep from now
//! on, with and without this switch.
//!
//! What is handed over here was taken out of every pool and count first, by
//! the thread that lets it go, under the locks it holds for that; only the
//! drop itself moves. The thread runs at normal priority: under memory
//! pressure, which is when most is let go, the memory should be back soon.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

/// Whether drops are handed over (`DILIH_DROP_ASIDE=1`; off unless given).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_DROP_ASIDE"))
}

type Load = Box<dyn Send>;

/// The way to the dropping thread, once it runs; `None` if it could not be started.
fn way() -> Option<&'static Mutex<Sender<Load>>> {
    static WAY: OnceLock<Option<Mutex<Sender<Load>>>> = OnceLock::new();
    WAY.get_or_init(|| {
        let (to, from) = channel::<Load>();
        let run = move || {
            for load in from {
                drop(load);
            }
        };
        match std::thread::Builder::new().name("dilih-drops".into()).spawn(run) {
            Ok(_) => Some(Mutex::new(to)),
            Err(e) => {
                tracing::warn!(error = %e, "no thread to drop things aside (DILIH_DROP_ASIDE): they are dropped where they are let go");
                None
            }
        }
    })
    .as_ref()
}

/// Drops `thing` on the dropping thread; here, with the switch off or
/// without that thread.
pub(crate) fn aside<T: Send + 'static>(thing: T) {
    if on() {
        hand_over(way(), Box::new(thing));
    } else {
        drop(thing);
    }
}

/// Sends `load` down `way`; dropped here if there is no way or its far end is gone.
fn hand_over(way: Option<&Mutex<Sender<Load>>>, load: Load) {
    let Some(way) = way else {
        drop(load);
        return;
    };
    // (A send that fails gives the load back: dropped here.)
    if let Err(back) = way.lock().unwrap_or_else(|e| e.into_inner()).send(load) {
        drop(back.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    /// Counts its drop, and says on which thread it was.
    struct Noted(Arc<AtomicU32>, Arc<Mutex<Option<std::thread::ThreadId>>>);

    impl Drop for Noted {
        fn drop(&mut self) {
            *self.1.lock().unwrap() = Some(std::thread::current().id());
            self.0.fetch_add(1, SeqCst);
        }
    }

    #[test]
    fn what_is_handed_over_is_dropped_once_by_the_other_thread() {
        let (drops, by) = (Arc::new(AtomicU32::new(0)), Arc::new(Mutex::new(None)));
        let (to, from) = channel::<Load>();
        let far = std::thread::spawn(move || {
            for load in from {
                drop(load);
            }
        });
        let way = Mutex::new(to);
        hand_over(Some(&way), Box::new(vec![Noted(drops.clone(), by.clone()), Noted(drops.clone(), by.clone())]));
        // The far thread ends when the way to it is gone.
        drop(way);
        far.join().unwrap();
        assert_eq!(drops.load(SeqCst), 2);
        let by = *by.lock().unwrap();
        assert!(by.is_some_and(|thread| thread != std::thread::current().id()), "{by:?}");
    }

    #[test]
    fn without_a_way_or_with_its_far_end_gone_the_drop_is_here() {
        let (drops, by) = (Arc::new(AtomicU32::new(0)), Arc::new(Mutex::new(None)));
        hand_over(None, Box::new(Noted(drops.clone(), by.clone())));
        assert_eq!(drops.load(SeqCst), 1);
        assert_eq!(*by.lock().unwrap(), Some(std::thread::current().id()));
        // The far end is gone: the send gives the load back.
        let (to, from) = channel::<Load>();
        drop(from);
        hand_over(Some(&Mutex::new(to)), Box::new(Noted(drops.clone(), by.clone())));
        assert_eq!(drops.load(SeqCst), 2);
        assert_eq!(*by.lock().unwrap(), Some(std::thread::current().id()));
    }
}
