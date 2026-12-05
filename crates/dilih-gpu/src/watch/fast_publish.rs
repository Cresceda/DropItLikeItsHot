//! What an asking made clean published under the guards' lock shared
//! (`DILIH_FAST_PUBLISH=1`; `2`: and checked after under the lock alone;
//! off by default: under the lock alone, as before).
//!
//! Why: after each asking, the blocks it made clean get their bit in
//! [`PUBLISHED`] ([`super::publish`]) under the guards' lock taken alone,
//! once per asking: thousands of askings a frame on the submitting thread
//! and the translating threads, behind every other taker of that lock, the
//! title's threads in write faults among them (which take it shared with
//! `DILIH_PORT_GUARD`).
//!
//! Why the shared lock is enough: a block's clean and placeholder bits are
//! changed by holders of the lock alone, which the shared lock keeps out,
//! and by faults holding it shared (`DILIH_PORT_GUARD`), which change a block
//! only holding its claim ([`Claims`]): the claims of the blocks published
//! are taken first when those faults can be. Blocks opened without the lock
//! (`DILIH_FAULT_UNLOCKED`) are what [`super::publish`]'s second look is
//! for, and that is kept. So a bit is set only for a block that nobody
//! could make writable meanwhile, as under the lock alone.
//!
//! Why off: the claims cost two atomic changes a block, which for the
//! long ranges some askings make clean may cost more than the wait they
//! save; and the rule above is an argument, not a measurement. `2` checks
//! after each publishing, under the lock alone, that no block published is
//! out of the clean and placeholder sets (what a missed write would need),
//! and counts and says what it finds ([`stale_line`]).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{BESIDE, Claims, Guards, PUBLISHED, guards, guards_shared, loose_unsettled, port_guard};

/// `DILIH_FAST_PUBLISH`: 0 (the default) under the lock alone, 1 shared,
/// 2 shared and checked.
pub(super) fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = std::env::var("DILIH_FAST_PUBLISH").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0u8).min(2);
        if mode != 0 {
            tracing::info!(mode, "blocks an asking made clean are published under the guards' lock shared (DILIH_FAST_PUBLISH)");
        }
        mode
    })
}

/// Published blocks found out of the clean and placeholder sets by the check
/// (mode 2), and the blocks checked, since the start.
static STALE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`super::publish`]'s rule for `page`, with the guards' lock held either way.
fn publish_one(g: &Guards, page: usize) {
    if (g.clean.contains(page) || g.held.contains(page)) && !loose_unsettled(page, page + 1) && !super::guardsfast::any(page, page + 1) {
        PUBLISHED.set(page);
        // (Put there since, or taken loose since: whoever did clears the
        // bit after this is set, or its own bit is found here.)
        if BESIDE.any(page, page + 1) || loose_unsettled(page, page + 1) || super::guardsfast::any(page, page + 1) {
            PUBLISHED.clear(page);
        }
    }
}

/// The blocks to claim of `pages`: in order, each once.
fn claim_order(pages: &[usize]) -> Vec<usize> {
    let mut blocks = pages.to_vec();
    blocks.sort_unstable();
    blocks.dedup();
    blocks
}

/// [`super::publish`] under the guards' lock shared (and the blocks' claims
/// when faults change blocks under it).
pub(super) fn publish_shared(pages: &[usize]) {
    {
        let g = guards_shared();
        let _claims = port_guard().then(|| Claims::wait_for(&claim_order(pages)));
        for &page in pages {
            publish_one(&g, page);
        }
    }
    if mode() == 2 {
        let g = guards();
        let stale = pages.iter().filter(|&&page| PUBLISHED.any(page, page + 1) && !(g.clean.contains(page) || g.held.contains(page))).count();
        drop(g);
        STALE[1].fetch_add(pages.len() as u64, Relaxed);
        if stale != 0 && STALE[0].fetch_add(stale as u64, Relaxed) < 20 {
            tracing::warn!(stale, "blocks published under the shared lock found neither clean nor placeholders (DILIH_FAST_PUBLISH=2)");
        }
    }
}

/// For the faults line (mode 2): published blocks found stale, of those
/// checked, since the start.
pub(crate) fn stale_line() -> Option<String> {
    (mode() == 2).then(|| {
        format!(
            "fast publish check (DILIH_FAST_PUBLISH=2), since the start: {} of {} published blocks found neither clean nor placeholders (must be 0)",
            STALE[0].load(Relaxed),
            STALE[1].load(Relaxed)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::claim_order;

    #[test]
    fn claims_are_taken_in_order_each_once() {
        assert_eq!(claim_order(&[9, 3, 9, 1, 3]), vec![1, 3, 9]);
        assert!(claim_order(&[]).is_empty());
    }
}
