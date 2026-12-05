//! (`DILIH_SLOT_LET_GO=1`, live; off unless given) A dynamic slot that shows a list's
//! scratch as a constant buffer shows a null one, and lets go of the scratch, when its list
//! gives the slot back, not when another table makes the slot again.
//!
//! Why: `HostHeap::constant_at` keeps the scratch chunk alive for as long as the slot shows
//! it (session n02 lost the device to a page fault in freed chunks a stale slot still
//! showed). The slot is made again only when the search for free slots comes round to it,
//! so a chunk the spare pool drops (past its cap, or every spare chunk while the PC is short
//! of memory) stays in the PC's memory until then: the owners line's "list scratch let go
//! that descriptor slots or retirements still hold". AO232: median 73 MB, p90 307, the most
//! 416, shared with the card and in the private working set.
//!
//! With the switch, before a list's ranges go back (`HostHeap::release`, `release_all`;
//! the list's submission has run), each slot of them that `constant_at` made with a hold
//! gets a null constant buffer view and a null raw twin, and its hold is let go as any slot's
//! is (retired: dropped after the submissions running now and the bury lag). A stale read
//! of the slot then reads zeros, not freed memory. The slots are still the list's while this
//! runs, so no other thread makes them meanwhile.
//!
//! Cost: one descriptor written per such slot (two with a twin), on the thread that gives
//! the slots back (the submitting thread for lists run at once): 173-177 ns a slot (bench,
//! release build). The line every 10 s says how many and the ms a second it took. AO250's
//! `=1` gave the least private memory with it on the submitting thread (11.3 GB against about
//! 12.5 in its second round) but 5 ms more of that thread's work a frame and 190 frames over
//! 50 ms a minute: `=2` hands a list's slots to a thread of ours (`dilih-slot-let-go`), which
//! makes them null and gives them back; the submitting thread only hands the list over.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::D3D12_CONSTANT_BUFFER_VIEW_DESC;

use super::HostHeap;

pub(super) static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_SLOT_LET_GO", crate::live::number);

/// (`DILIH_SLOT_LET_GO=2`) Whether a list's slots go back by the thread of [`hand`].
pub(crate) fn aside() -> bool {
    SWITCH.get() == 2
}

/// Lists' slot ranges (title heap, first, count) waiting for [`worker`].
static WAITING: std::sync::Mutex<Vec<Vec<(usize, u32, u32)>>> = std::sync::Mutex::new(Vec::new());
static WAKE: std::sync::Condvar = std::sync::Condvar::new();

/// (`DILIH_SLOT_LET_GO=2`) A list's slot ranges go back on `dilih-slot-let-go`: its constant
/// slots made null there, then the slots given back. Until then they stay taken (no table
/// takes them meanwhile); the submitting thread only hands the list over. A thread that cannot
/// be started gives them back here.
pub(crate) fn hand(ranges: Vec<(usize, u32, u32)>) {
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let started = *STARTED.get_or_init(|| std::thread::Builder::new().name("dilih-slot-let-go".into()).spawn(worker).is_ok());
    if !started {
        return crate::descriptor::release_dynamic_now(&ranges);
    }
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).push(ranges);
    WAKE.notify_one();
}

fn worker() {
    loop {
        let batch = {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            while waiting.is_empty() {
                waiting = WAKE.wait(waiting).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut *waiting)
        };
        for ranges in batch {
            crate::descriptor::release_dynamic_now(&ranges);
        }
    }
}

/// Since the start: slots made null, the ns it took; when the line was last said (ms).
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// One mark a dynamic slot: 1 while `constant_at` made it with a hold.
pub(super) fn marks(dynamic: u32) -> Box<[AtomicU8]> {
    (0..dynamic).map(|_| AtomicU8::new(0)).collect()
}

/// The marked slots of `ranges` (first, count; slots from `count` on are the dynamic ones,
/// `marks[i]` slot `count + i`), their marks cleared.
fn take_marked(marks: &[AtomicU8], count: u32, ranges: impl IntoIterator<Item = (u32, u32)>) -> Vec<u32> {
    let mut out = Vec::new();
    for (first, n) in ranges {
        let Some(at) = first.checked_sub(count) else { continue };
        let end = (at as usize).saturating_add(n as usize).min(marks.len());
        for (i, mark) in marks.iter().enumerate().take(end).skip(at as usize) {
            if mark.load(Relaxed) != 0 && mark.swap(0, Relaxed) != 0 {
                out.push(count + i as u32);
            }
        }
    }
    out
}

impl HostHeap {
    /// Slot `index` was made: `held` when it is `constant_at`'s with a hold.
    #[inline]
    pub(super) fn mark_held(&self, index: u32, held: bool) {
        if let Some(mark) = index.checked_sub(self.count).and_then(|i| self.held_cbv.get(i as usize)) {
            mark.store(u8::from(held), Relaxed);
        }
    }

    /// Before `ranges` go back: their slots `constant_at` made with a hold show null views
    /// and let go of it (with the switch on).
    pub(super) fn let_go_constants(&self, ranges: impl IntoIterator<Item = (u32, u32)>) {
        if self.sampler || !SWITCH.on() {
            return;
        }
        let began = std::time::Instant::now();
        let slots = take_marked(&self.held_cbv, self.count, ranges);
        if slots.is_empty() {
            return;
        }
        let Some(host) = crate::host::host() else { return };
        let null = D3D12_CONSTANT_BUFFER_VIEW_DESC::default();
        for &index in &slots {
            // SAFETY: a slot of our heap, still the list's; a null view needs no resource.
            unsafe { host.device.CreateConstantBufferView(Some(&null), self.cpu(index)) };
            self.clear_twin(index);
            self.write_stride(index, 0);
            self.keep(index, None);
        }
        COUNTS[0].fetch_add(slots.len() as u64, Relaxed);
        COUNTS[1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        let (now, said) = (crate::host::coarse_ms(), COUNTS[2].load(Relaxed));
        if said == 0 {
            COUNTS[2].store(now, Relaxed);
        } else if now >= said + 10_000 && COUNTS[2].compare_exchange(said, now, Relaxed, Relaxed).is_ok() {
            tracing::info!("{}", line(COUNTS[0].swap(0, Relaxed), COUNTS[1].swap(0, Relaxed), now - said));
        }
    }
}

/// The line every 10 s.
fn line(slots: u64, ns: u64, ms: u64) -> String {
    let secs = (ms.max(1) as f64) / 1000.0;
    format!(
        "slots let go of list scratch when given back (DILIH_SLOT_LET_GO={}): {:.0} constant slots a second made null, \
         {:.2} ms a second on the threads giving slots back (=2: on dilih-slot-let-go) (the scratch they held: the owners line's \
         \"list scratch let go that descriptor slots or retirements still hold\")",
        SWITCH.get(),
        slots as f64 / secs,
        ns as f64 / 1e6 / secs,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_slots_of_the_ranges_are_taken_once() {
        let marks = marks(16);
        for i in [0, 3, 4, 9, 15] {
            marks[i].store(1, Relaxed);
        }
        // A range that begins in the title slots (below 100) is not a dynamic one: left out, as
        // `release` leaves it; a range past the end cut.
        assert_eq!(take_marked(&marks, 100, [(98, 4), (103, 2), (109, 100)]), vec![103, 104, 109, 115]);
        assert_eq!(take_marked(&marks, 100, [(100, 16)]), vec![100]);
        assert!(take_marked(&marks, 100, [(100, 16)]).is_empty(), "taken once");
        assert!(take_marked(&marks, 100, [(200, 4), (50, 10)]).is_empty());
    }

    /// On the card: with the switch a constant slot given back holds nothing; without, it
    /// holds its buffer until made again, as before. A slot made since as another view is
    /// not made null.
    #[test]
    fn a_constant_slot_given_back_lets_go_with_the_switch_only() {
        let Some(host) = crate::host::host() else { return };
        let Some(heap) = HostHeap::new(false, 4) else { return };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let first = heap.dynamic(3).unwrap();
        crate::live::set_for_test("DILIH_SLOT_LET_GO", None);
        heap.constant_at(first, &buffer, gpu, 256);
        heap.release(first, 3);
        assert!(heap.kept_in(first).is_some(), "off: held as before");
        crate::live::set_for_test("DILIH_SLOT_LET_GO", Some("1"));
        let first = heap.dynamic(3).unwrap();
        heap.constant_at(first, &buffer, gpu, 256);
        heap.constant_at(first + 1, &buffer, gpu + 256, 256);
        heap.raw_at(first + 1, &buffer, 0, 1024);
        heap.release(first, 3);
        assert!(heap.kept_in(first).is_none(), "on: let go when given back");
        assert!(heap.kept_in(first + 1).is_some(), "made a raw view since: left as it is");
        crate::live::set_for_test("DILIH_SLOT_LET_GO", None);
        // SAFETY: a plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    /// What it costs a slot, on the card: 4,096 constant slots made and given back, off and on.
    /// `cargo test --release -p dilih-gpu --lib slot_let_go -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "a bench, by hand"]
    fn bench_slots_given_back() {
        let Some(host) = crate::host::host() else { return };
        let Some(heap) = HostHeap::new(false, 4) else { return };
        let (buffer, _) = host.shared_buffer(1 << 20).unwrap();
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        const N: u32 = 4096;
        for (arm, on) in [("off", None), ("on", Some("1")), ("off", None), ("on", Some("1"))] {
            crate::live::set_for_test("DILIH_SLOT_LET_GO", on);
            let mut ns = Vec::new();
            for _ in 0..20 {
                let first = heap.dynamic(N).unwrap();
                for i in 0..N {
                    heap.constant_at(first + i, &buffer, gpu + u64::from(i % 4096) * 256, 256);
                }
                let began = std::time::Instant::now();
                heap.release_all([(first, N)]);
                ns.push(began.elapsed().as_nanos() as f64 / f64::from(N));
            }
            ns.sort_by(f64::total_cmp);
            println!("SLOT LET GO {arm}: giving back a constant slot {:.0} ns (median of 20 rounds of {N})", ns[10]);
        }
        crate::live::set_for_test("DILIH_SLOT_LET_GO", None);
    }

    #[test]
    fn the_line_says_a_second() {
        let l = line(50_000, 20_000_000, 10_000);
        assert!(l.contains("5000 constant slots a second made null, 2.00 ms a second"), "{l}");
    }
}
