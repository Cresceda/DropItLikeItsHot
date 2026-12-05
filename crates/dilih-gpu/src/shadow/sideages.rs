//! (`DILIH_CPU_SIDE_AGES=1`, live; off unless given) How long ago the CPU sides of copies with
//! two sides last changed: what a CPU side kept only while it changes (memory plan lead 3)
//! would be worth, measured before it is built.
//!
//! A copy in the card's memory (`Card`) keeps a CPU side as large as the copy: title memory
//! is compared with it and what changed goes up from it. AO232: 1,068 MB of them in memory
//! shared with the card (and in the private working set), each byte on the card too. A copy
//! whose bytes no longer change needs its CPU side only to tell that they did not; a hash per
//! piece would do for that. Every change of a CPU side (`Shadow::card_changed_runs`: the
//! title's bytes taken, what shaders wrote merged back, a range sent again) notes the time.
//! With the switch the owners' thread says every 30 s, by age of the last change: the copies
//! and their CPU sides' MB, shared with the card and in plain memory (`DILIH_CPU_SIDE_PLAIN`).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_CPU_SIDE_AGES", crate::live::one);

/// When the line was last said (ms).
static SAID: AtomicU64 = AtomicU64::new(0);

/// The ages the line counts by: changed in the last 30 s, 30 s to 2 min ago, longer ago,
/// never since the copy was made.
const AGES: [&str; 4] = ["changed in the last 30 s", "30 s to 2 min ago", "over 2 min ago", "never since made"];

/// Which of [`AGES`] a CPU side last changed at `changed` (ms; 0 never) is at `now`.
fn age(changed: u64, now: u64) -> usize {
    match now.saturating_sub(changed) {
        _ if changed == 0 => 3,
        d if d < 30_000 => 0,
        d if d < 120_000 => 1,
        _ => 2,
    }
}

/// Every 30 s with the switch on (from the owners' thread, `crate::lowvram::owners`).
pub(crate) fn tick() {
    let now = crate::host::coarse_ms().max(1);
    let said = SAID.load(Relaxed);
    if !SWITCH.on() || now < said + 30_000 || SAID.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
        return;
    }
    // Taken out under the lock, looked at after it (a copy dropped here takes locks of its own).
    let weak: Vec<std::sync::Weak<super::Shadow>> =
        super::CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|c| c.2.clone()).collect();
    // Per age: copies, shared bytes, plain bytes, bytes of copies shaders never wrote.
    let mut by = [[0u64; 4]; 4];
    let mut seen = std::collections::HashSet::new();
    for shadow in weak.iter().filter_map(std::sync::Weak::upgrade) {
        let Some(card) = &shadow.card else { continue };
        if !seen.insert(std::sync::Arc::as_ptr(&shadow) as usize) {
            continue;
        }
        let a = &mut by[age(card.changed.load(Relaxed), now)];
        a[0] += 1;
        a[if card.staging.resource().is_some() { 1 } else { 2 }] += card.size;
        if !shadow.written() {
            a[3] += card.size;
        }
    }
    tracing::info!("{}", line(&by));
}

/// The line.
fn line(by: &[[u64; 4]; 4]) -> String {
    let parts: Vec<String> = AGES
        .iter()
        .zip(by)
        .map(|(what, [n, shared, plain, unwritten])| {
            format!("{what} {n} copies, {} MB shared and {} MB plain ({} MB never written by shaders)", shared >> 20, plain >> 20, unwritten >> 20)
        })
        .collect();
    format!(
        "CPU sides of copies with two sides by their last change (DILIH_CPU_SIDE_AGES=1): {} (lead 3: the sides unchanged for \
         minutes, never written by shaders, are what a CPU side kept only while it changes would let go first: a copy shaders          write needs its side to tell their bytes from the title's)",
        parts.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_and_the_line() {
        assert_eq!([age(0, 500_000), age(490_000, 500_000), age(400_000, 500_000), age(1, 500_000)], [3, 0, 1, 2]);
        let l = line(&[[2, 3 << 20, 0, 0], [0; 4], [5, 700 << 20, 1 << 20, 600 << 20], [1, 0, 64 << 20, 64 << 20]]);
        assert!(l.contains("changed in the last 30 s 2 copies, 3 MB shared and 0 MB plain (0 MB never written by shaders); 30 s to 2 min ago 0 copies"), "{l}");
        assert!(l.contains("over 2 min ago 5 copies, 700 MB shared and 1 MB plain (600 MB never written by shaders); never since made 1 copies"), "{l}");
    }
}
