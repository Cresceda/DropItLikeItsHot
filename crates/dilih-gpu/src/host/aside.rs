//! Work for a list that a thread of ours does while the title records on:
//! the pass over the heap's buffer views (`crate::draw`), which took 12 to 17
//! ms of one recording thread at the frame's first list that needs it, with
//! the submission of that list, and of those behind it, waiting.
//! `DILIH_HEAP_PASS_ASIDE=0`: done where it is needed, as before.
//!
//! What it finds are refreshes of host copies, which are steps of the list
//! for its submission, and what it makes are descriptors, which the card
//! reads when the list runs: both are there when the list is closed
//! (`HostList::close` waits, or `Host::submit` with
//! `DILIH_COMING_AT_SUBMIT=1`), and the refreshes stand at the place in the
//! list's steps where the pass was begun.

use super::*;

/// A host copy, and the title memory of it (from, to).
pub(crate) type Refresh = (std::sync::Arc<crate::shadow::Shadow>, u64, u64);

/// What is being found, until it is.
pub(crate) struct Coming(Mutex<Option<Vec<Refresh>>>, std::sync::Condvar);

/// Since the last frame line: microseconds lists waited at their close (or submission).
pub(crate) static WAITED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Coming {
    /// What was found.
    pub(crate) fn wait(&self) -> Vec<Refresh> {
        let began = std::time::Instant::now();
        let _waiting = crate::timeline::span("a list waits for the heap's views");
        let mut found = self.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(found) = found.take() {
                WAITED.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                return found;
            }
            found = self.1.wait(found).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn found(&self, what: Vec<Refresh>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(what);
        self.1.notify_all();
    }
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HEAP_PASS_ASIDE").is_none_or(|v| v != "0"))
}

type Job = Box<dyn FnOnce() + Send>;

/// `work` begins on the thread for it, one after another; here and now if
/// there is no such thread.
pub(crate) fn begin(work: impl FnOnce() -> Vec<Refresh> + Send + 'static) -> std::sync::Arc<Coming> {
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = OnceLock::new();
    let coming = std::sync::Arc::new(Coming(Mutex::new(None), std::sync::Condvar::new()));
    let told = coming.clone();
    let job: Job = Box::new(move || {
        // (However it ends, the list that waits goes on.)
        let _aside = crate::timeline::span("beside: the heap's views");
        let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_default();
        told.found(found);
    });
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("dilih-aside".into())
            .spawn(move || {
                crate::cores::keep_on_fast_cores("dilih-aside");
                // (The submitting thread waits for its pass at the lists' close.)
                let mut priority = crate::cores::Priority::new();
                jobs.into_iter().for_each(|job| {
                    priority.keep();
                    job()
                })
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
    coming
}

/// `DILIH_HEAP_TEXTURES_ASIDE=1` (off; live): the texture side of the heap
/// pass (`crate::draw`, `State::heap_textures`) on a thread of its own,
/// "dilih-textures", in effect with `DILIH_UPLOAD_AHEAD=1` and
/// `DILIH_SHOW_AFTER=1` (`crate::draw::texaside::textures_aside`). After foxhound
/// bcd8272 and 250e1b7 (rewritten).
///
/// The pass made host textures and their staging and recorded their uploads
/// into the list of the recording thread that first bound the heap in a
/// frame: 12 to 14 ms of a 41 to 43 ms frame on a street drive (foxhound's),
/// with that list and every list behind it waiting. Here that thread only
/// asks for the pass and goes on. First uploads go to the copy queue of the
/// uploads ahead, whose slots show them once the copy has run; what needs a
/// list is handed back ([`Handed`]) and recorded by the next lists, a few
/// milliseconds at a time. Read once per heap pass; a pass under way when it
/// turns off finishes its piece (the queue's write numbers keep two passes
/// from serving one slot twice).
pub(crate) fn textures_switch() -> bool {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_HEAP_TEXTURES_ASIDE", crate::live::one);
    ON.on()
}

/// A slot the texture pass beside the lists left to them: the queue's write
/// it was handed as, whether its host copy held its bytes already (only its
/// showing needs a list), whether a look found it changed (looked at again
/// next frame), and the frame it was handed back in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HandedSlot {
    pub(crate) write: u64,
    pub(crate) same: bool,
    pub(crate) soon: bool,
    pub(crate) frame: u64,
}

/// Slots handed back to the lists, in the order handed, each once (a view
/// heap's, `HostHeap::handed`), and those a list has taken and serves now.
/// The pass beside the lists leaves a slot alone while it is here as the
/// same write.
#[derive(Default)]
pub(crate) struct Handed {
    order: std::collections::VecDeque<u32>,
    slots: std::collections::HashMap<u32, HandedSlot>,
    serving: std::collections::HashMap<u32, u64>,
}

impl Handed {
    /// Slot `index` waits for a list (handed again: in its first place).
    pub(crate) fn hand(&mut self, index: u32, slot: HandedSlot) {
        if self.slots.insert(index, slot).is_none() {
            self.order.push_back(index);
        }
    }

    /// Whether slot `index` waits for a list, or is served by one, as `write`.
    pub(crate) fn holds(&self, index: u32, write: u64) -> bool {
        self.slots.get(&index).is_some_and(|s| s.write == write) || self.serving.get(&index) == Some(&write)
    }

    /// Up to `n` of them, the first handed first, for a list to serve.
    pub(crate) fn take(&mut self, n: usize) -> Vec<(u32, HandedSlot)> {
        let mut out = Vec::new();
        while out.len() < n
            && let Some(index) = self.order.pop_front()
        {
            if let Some(slot) = self.slots.remove(&index) {
                self.serving.insert(index, slot.write);
                out.push((index, slot));
            }
        }
        out
    }

    /// Those of [`Handed::take`] a list served, or found served.
    pub(crate) fn release(&mut self, slots: &[(u32, HandedSlot)]) {
        for &(index, slot) in slots {
            if self.serving.get(&index) == Some(&slot.write) {
                self.serving.remove(&index);
            }
        }
    }

    /// Those of [`Handed::take`] a list did not get to: first again, in
    /// their order (one handed anew meanwhile keeps its newer write).
    pub(crate) fn put_back(&mut self, slots: &[(u32, HandedSlot)]) {
        self.release(slots);
        for &(index, slot) in slots.iter().rev() {
            if let std::collections::hash_map::Entry::Vacant(e) = self.slots.entry(index) {
                e.insert(slot);
                self.order.push_front(index);
            }
        }
    }

    /// Slots waiting for a list.
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }
}

/// Heaps (their address) a texture pass was asked for and not begun yet.
static TEXTURE_JOBS: (Mutex<Vec<usize>>, std::sync::Condvar) = (Mutex::new(Vec::new()), std::sync::Condvar::new());

/// Held by the thread for each piece of its pass, and by a list that runs the
/// pass itself (a decoration bake's, which samples its textures at once).
pub(crate) static TEXTURE_PASS: Mutex<()> = Mutex::new(());

/// Lists waiting for [`TEXTURE_PASS`]: the thread ends its piece and lets them
/// have it first.
pub(crate) static TEXTURE_PASS_WANTED: AtomicU32 = AtomicU32::new(0);

/// Asks the thread for a texture pass over the heap at `heap` (once, however
/// often asked before it begins). False: there is no such thread; the caller
/// runs the pass itself.
pub(crate) fn texture_pass(heap: usize) -> bool {
    static THREAD: OnceLock<bool> = OnceLock::new();
    let there = *THREAD.get_or_init(|| {
        std::thread::Builder::new()
            .name("dilih-textures".into())
            .spawn(|| {
                crate::cores::keep_on_fast_cores("dilih-textures");
                loop {
                    let heap = {
                        let mut jobs = TEXTURE_JOBS.0.lock().unwrap_or_else(|e| e.into_inner());
                        while jobs.is_empty() {
                            jobs = TEXTURE_JOBS.1.wait(jobs).unwrap_or_else(|e| e.into_inner());
                        }
                        jobs.remove(0)
                    };
                    let _aside = crate::timeline::span("beside: the heap's textures");
                    // (A panic ends this pass, not the thread.)
                    let _ = std::panic::catch_unwind(|| crate::draw::texaside::aside_texture_pass(heap));
                }
            })
            .is_ok()
    });
    if there {
        let mut jobs = TEXTURE_JOBS.0.lock().unwrap_or_else(|e| e.into_inner());
        if !jobs.contains(&heap) {
            jobs.push(heap);
        }
        TEXTURE_JOBS.1.notify_one();
    }
    there
}

/// A list that runs the texture pass itself: the thread has ended its piece,
/// and begins no other until this is dropped.
pub(crate) fn texture_pass_here() -> std::sync::MutexGuard<'static, ()> {
    TEXTURE_PASS_WANTED.fetch_add(1, Ordering::SeqCst);
    let held = TEXTURE_PASS.lock().unwrap_or_else(|e| e.into_inner());
    TEXTURE_PASS_WANTED.fetch_sub(1, Ordering::SeqCst);
    held
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(write: u64) -> HandedSlot {
        HandedSlot { write, same: false, soon: false, frame: 1 }
    }

    /// Handed back in order and once; handed again keeps its place with the
    /// newer write; what a list did not get to comes first again.
    #[test]
    fn slots_handed_back_come_in_order_once_and_put_back_first() {
        let mut handed = Handed::default();
        handed.hand(9, slot(1));
        handed.hand(4, slot(2));
        handed.hand(9, slot(3));
        assert_eq!(handed.len(), 2);
        assert!(handed.holds(9, 3) && !handed.holds(9, 1) && !handed.holds(7, 1));
        let taken = handed.take(1);
        assert_eq!(taken, vec![(9, slot(3))]);
        handed.hand(6, slot(4));
        handed.put_back(&taken);
        let all = handed.take(10);
        assert_eq!(all.iter().map(|s| s.0).collect::<Vec<_>>(), vec![9, 4, 6]);
        assert_eq!(handed.len(), 0);
        assert!(handed.take(1).is_empty());
    }

    /// A slot a list serves is still not the pass's until released; one
    /// handed anew while it was served is not lost when the old is put back.
    #[test]
    fn a_slot_served_by_a_list_stays_held_until_released() {
        let mut handed = Handed::default();
        handed.hand(5, slot(1));
        let taken = handed.take(4);
        assert!(handed.holds(5, 1) && handed.len() == 0);
        handed.hand(5, slot(2));
        handed.put_back(&taken);
        assert!(handed.holds(5, 2) && !handed.holds(5, 1));
        assert_eq!(handed.take(4), vec![(5, slot(2))]);
        handed.release(&[(5, slot(2))]);
        assert!(!handed.holds(5, 2) && handed.len() == 0);
    }

    #[test]
    fn what_is_found_is_waited_for_and_a_panic_lets_the_list_go_on() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let coming = begin(move || {
            let _ = wait.recv();
            Vec::new()
        });
        assert!(coming.0.lock().unwrap().is_none());
        go.send(()).unwrap();
        assert!(coming.wait().is_empty());
        assert!(begin(|| panic!("a panic of the work")).wait().is_empty());
        assert!(begin(Vec::new).wait().is_empty());
    }
}
