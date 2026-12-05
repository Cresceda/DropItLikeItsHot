//! (`DILIH_GPU_RO_CHECK=1`) The card compare's changed pieces that lie in
//! title memory with a read-only GPU protection are warned of
//! ([`crate::gpu_ro`]): shaders should not have written them, so
//! `DILIH_GPU_RO_SKIP` leaving such memory out loses nothing. After
//! readmet3xt-lab/foxhound a22f620 (GPL-3.0-or-later).

use super::{CardPlan, torn};

impl CardPlan {
    pub(super) fn gpu_readonly_found(&self, differs: &[u32]) {
        if !crate::gpu_ro::check() {
            return;
        }
        for r in self.ranges.iter().filter(|r| !r.picked && r.compared) {
            let base = r.shadow.span().0;
            for p in 0..r.span.pieces {
                if differs.get((r.at + p) as usize).is_some_and(|&d| torn::flagged(d)) {
                    let (from, to) = r.shadow.card_piece(&r.span, p);
                    crate::gpu_ro::changed_piece(base + from as u64, (to - from) as u64, r.declared);
                }
            }
        }
    }
}
