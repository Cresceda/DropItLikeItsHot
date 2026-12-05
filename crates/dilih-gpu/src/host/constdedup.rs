//! (`DILIH_CONST_DEDUP`, ported from HotScarlett/HotDaduska's
//! `VICTORY_CONST_DEDUP`, Fox draw-cost) Table constant views of the same
//! title range in one list share one scratch fill.
//!
//! Without the switch every table constant view gets scratch of its own and
//! a fill of it at submission. With `DILIH_CONST_DEDUP=1` a view of
//! `(address, bytes)` that an earlier view of the list already showed, with
//! no step between them that writes title memory (`Step::Copy`, `Step::Run`,
//! `Step::Placed`: each calls `Deferred::title_written`, which forgets every
//! share), shows the earlier view's scratch: both fills would read the same
//! bytes at the same point of the submission (the rule `fill_scratch`
//! already follows). The earlier fill then stays on the CPU: with
//! `DILIH_CARD_STEPS` a fill bound to one slot makes that slot show card
//! memory and leaves the scratch unfilled, and two slots read it now.
//! `=verify` (or `2`): every view still gets its own fill (the picture is
//! the switch-off one); where it would have shared, a step at that place of
//! the submission compares the earlier fill with title memory there and
//! counts what differs (must stay 0). Live: a change takes effect at the next
//! view; shares are only made while on, and are forgotten at every title
//! write whatever the switch says.

use super::{AddressHash, HostList, Step, card_steps};
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// `DILIH_CONST_DEDUP`: 0 off (default), 1 on, 2 verify.
pub(crate) fn mode() -> u8 {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_CONST_DEDUP", |v| match v.map(str::trim) {
        Some("1") => 1,
        Some("2" | "verify") => 2,
        _ => 0,
    });
    ON.get() as u8
}

/// Views looked at while on, views shared (verify: would have been), bytes
/// not filled, verify checks run, verify checks that differed.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The once-a-second line (while the switch is on).
pub(crate) fn line(frames: f64) {
    let on = mode();
    if on == 0 {
        return;
    }
    let v: [u64; 5] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let f = frames.max(1.0);
    tracing::info!(
        "shared table constants (DILIH_CONST_DEDUP={}) per frame: {:.0} views, {:.0} shared an earlier fill ({:.1} %), {:.2} MB not filled; \
         verify: {:.0} checks, {} differed in this second (must be 0)",
        if on == 2 { "verify" } else { "1" },
        v[0] as f64 / f,
        v[1] as f64 / f,
        100.0 * v[1] as f64 / v[0].max(1) as f64,
        v[2] as f64 / f / 1e6,
        v[3] as f64 / f,
        v[4],
    );
}

/// Table constant views filled since the list last wrote title memory, by
/// (title address, bytes): the scratch buffer, its card address, its CPU
/// address and the fill's step.
pub(super) struct Shared<B>(std::collections::HashMap<(usize, usize), (B, u64, usize, usize), std::hash::BuildHasherDefault<AddressHash>>);

impl<B> Default for Shared<B> {
    fn default() -> Self {
        Shared(Default::default())
    }
}

impl<B> Shared<B> {
    /// A title write: no fill before it holds what views after it read.
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

impl<B: Clone> Shared<B> {
    /// Before a new view of `len` bytes at `src`: with an earlier fill of
    /// them (switch on), that fill is kept on the CPU and its scratch is
    /// returned (`mode` 1), or a check is pushed at this place (`mode` 2,
    /// `None`: the view is filled as without the switch).
    fn take(&mut self, steps: &mut Vec<Step>, mode: u8, src: usize, len: usize) -> Option<(B, u64)> {
        if mode == 0 {
            return None;
        }
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        let (buffer, gpu, first, step) = self.0.get(&(src, len))?;
        if let Some(Step::Fill(_, _, _, to)) = steps.get_mut(*step) {
            *to = None;
        }
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        if mode == 1 {
            COUNTS[2].fetch_add(len as u64, Ordering::Relaxed);
            return Some((buffer.clone(), *gpu));
        }
        let first = *first;
        steps.push(Step::Host(
            Box::new(move || {
                COUNTS[3].fetch_add(1, Ordering::Relaxed);
                if !same(first, src, len) {
                    COUNTS[4].fetch_add(1, Ordering::Relaxed);
                }
            }),
            (src, src + len),
        ));
        None
    }

    /// The view's own fill of scratch `dst` (card address `gpu` in
    /// `buffer`), shown by `slot` only; noted for later views while on.
    fn fill(&mut self, steps: &mut Vec<Step>, mode: u8, (dst, src, len): (usize, usize, usize), slot: (usize, u32), buffer: &B, gpu: u64) {
        let step = steps.len();
        steps.push(Step::Fill(dst, src, len, Some(card_steps::FillTo::Slot(slot.0, slot.1))));
        if mode != 0 {
            self.0.entry((src, len)).or_insert_with(|| (buffer.clone(), gpu, dst, step));
        }
    }
}

/// (Verify) Whether the scratch at `first` holds what title memory at `src`
/// holds now (`len` bytes).
fn same(first: usize, src: usize, len: usize) -> bool {
    let mut now = vec![0u8; len];
    super::copy_mapped(now.as_mut_ptr(), src as *const u8, len, false);
    // SAFETY: the list's scratch, alive until the list is reset, filled by an
    // earlier step of this submission.
    now == unsafe { std::slice::from_raw_parts(first as *const u8, len) }
}

impl HostList {
    /// A table constant view's bytes, `len` bytes of title memory at `src`
    /// that dynamic slot `slot` (title heap, slot) shows: scratch filled
    /// from them at submission (the buffer, its card address); an earlier
    /// view's under `DILIH_CONST_DEDUP=1` (module doc).
    pub(crate) fn table_constants(&self, src: *const u8, len: usize, slot: (usize, u32)) -> Option<(ID3D12Resource, u64)> {
        let mode = mode();
        if mode != 0 {
            let deferred = &mut *self.deferred();
            if let Some(shared) = deferred.constants.take(&mut deferred.copies, mode, src as usize, len) {
                return Some(shared);
            }
        }
        // (The scratch is taken without the steps' lock: it may hold an upload there.)
        let (buffer, gpu, to) = self.scratch_held(len as u64)?;
        let deferred = &mut *self.deferred();
        deferred.constants.fill(&mut deferred.copies, mode, (to as usize, src as usize, len), slot, &buffer, gpu);
        Some((buffer, gpu))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot_of(steps: &[Step], i: usize) -> Option<(usize, u32)> {
        match &steps[i] {
            Step::Fill(_, _, _, Some(card_steps::FillTo::Slot(h, s))) => Some((*h, *s)),
            Step::Fill(_, _, _, _) => None,
            _ => panic!("not a fill"),
        }
    }

    /// Off: every view its own fill, nothing noted.
    #[test]
    fn off_fills_every_view() {
        let (mut shared, mut steps) = (Shared::<u32>::default(), Vec::new());
        for i in 0..3 {
            assert!(shared.take(&mut steps, 0, 0x1000, 256).is_none());
            shared.fill(&mut steps, 0, (0x9000 + i * 256, 0x1000, 256), (7, i as u32), &1, 0x100);
        }
        assert_eq!(steps.len(), 3);
        assert!(shared.0.is_empty());
        assert!((0..3).all(|i| slot_of(&steps, i) == Some((7, i as u32))));
    }

    /// On: the second view of a range takes the first's scratch, which is
    /// filled on the CPU; another length or a title write between: no share.
    #[test]
    fn on_shares_the_same_range_until_a_title_write() {
        let (mut shared, mut steps) = (Shared::<u32>::default(), Vec::new());
        assert!(shared.take(&mut steps, 1, 0x1000, 256).is_none());
        shared.fill(&mut steps, 1, (0x9000, 0x1000, 256), (7, 0), &5, 0x100);
        assert_eq!(slot_of(&steps, 0), Some((7, 0)));
        assert_eq!(shared.take(&mut steps, 1, 0x1000, 256), Some((5, 0x100)));
        assert_eq!(steps.len(), 1, "no second fill");
        assert_eq!(slot_of(&steps, 0), None, "the shared fill stays on the CPU");
        // Same address, other length: its own.
        assert!(shared.take(&mut steps, 1, 0x1000, 128).is_none());
        shared.fill(&mut steps, 1, (0x9100, 0x1000, 128), (7, 1), &6, 0x200);
        assert_eq!(steps.len(), 2);
        // A title write forgets both.
        shared.clear();
        assert!(shared.take(&mut steps, 1, 0x1000, 256).is_none());
        assert!(shared.take(&mut steps, 1, 0x1000, 128).is_none());
    }

    /// Verify: the view gets its own fill and a check at its place, which
    /// counts a difference only when title memory changed after the fill.
    #[test]
    fn verify_fills_and_checks() {
        let title = vec![3u8; 256];
        let mut scratch = vec![0u8; 256];
        let src = title.as_ptr() as usize;
        let (mut shared, mut steps) = (Shared::<u32>::default(), Vec::new());
        shared.fill(&mut steps, 2, (scratch.as_mut_ptr() as usize, src, 256), (7, 0), &5, 0x100);
        assert!(shared.take(&mut steps, 2, src, 256).is_none(), "verify shares nothing");
        assert_eq!(slot_of(&steps, 0), None, "the checked fill is the CPU's");
        let Step::Host(check, read) = &steps[1] else { panic!("no check") };
        assert_eq!(*read, (src, src + 256));
        let before = (COUNTS[3].load(Ordering::Relaxed), COUNTS[4].load(Ordering::Relaxed));
        scratch.copy_from_slice(&title);
        check();
        scratch[17] ^= 1;
        check();
        assert_eq!(COUNTS[3].load(Ordering::Relaxed) - before.0, 2);
        assert_eq!(COUNTS[4].load(Ordering::Relaxed) - before.1, 1);
    }
}
