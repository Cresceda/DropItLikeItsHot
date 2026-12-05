//! `DILIH_TEX_PASS_PREFETCH` (`1`, `verify`; off by default; live, read once per pass). Ported
//! from OP-lite's `VICTORY_TEX_PASS_PREFETCH` (Fox tex-uploads; GPL-3.0).
//!
//! The texture pass (`State::heap_textures`) asks, slot after slot inside its loop, three
//! things that read title memory: the fingerprint of a slot looked at again
//! (`texture::fingerprint`), how much of a placed texture's memory is mapped
//! (`texture::mapped_bytes`) and whether a texture's host copy still holds what its memory holds
//! (`texture::unchanged`, a read and digest of the texture, ~20 us a slot). On fast camera turns
//! OP-lite measured the pass's texture part at 33 ms a frame (5 ms standing). With the switch the
//! pass first asks those for the slots it is about to look at on the view threads at once
//! (`crate::land::each_view`), and the loop takes the answers. They are of the same pass, a
//! moment earlier: nothing ties title memory to the loop's moments (it took them up to tens of
//! milliseconds apart before). An answer is taken only for the memory, texture and level the
//! loop finds itself; otherwise the loop asks as before.
//!
//! `verify`: the loop asks again, compares, and counts the answers that differed (memory that
//! changed in between; few).
//!
//! Line every 5 s once on (`the texture pass's askings ahead`): slots asked about, answers taken,
//! checked and differing (verify).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::descriptor::View;
use crate::object::This;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_TEX_PASS_PREFETCH", |v| match v.map(str::trim) {
    Some("1") => 1,
    Some("2" | "verify") => 2,
    _ => 0,
});

/// 0 off, 1 on, 2 verify.
pub(super) fn mode() -> u64 {
    SWITCH.get()
}

/// Slots asked about, answers taken, verify checks, differences; slots the last pass looked at.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// What was asked ahead for a slot: the fingerprint of a slot looked at again (address, bytes,
/// print); the bytes mapped of a placed texture (address, bytes, mapped); whether its texture is
/// unchanged (title texture, first level, answer).
pub(super) type Answer = (Option<(u64, u64, u64)>, Option<(u64, u64, u64)>, Option<(usize, u32, bool)>);

/// The answers for `due`'s first slots (about as many as the last pass looked at, and some).
pub(super) fn answers(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    due: &[(u32, u64)],
) -> Vec<Answer> {
    let n = how_many(due.len(), COUNTS[4].load(Relaxed) as usize);
    struct Shared<'a>(&'a crate::descriptor::Heap, &'a crate::descriptor::host::HostHeap);
    // SAFETY: both are free-threaded (any thread of the title's calls them).
    unsafe impl Sync for Shared<'_> {}
    let shared = Shared(heap, host);
    let answers: Vec<OnceLock<Answer>> = (0..n).map(|_| OnceLock::new()).collect();
    const AT_A_TIME: usize = 32;
    crate::land::each_view(false, n.div_ceil(AT_A_TIME), &|p| {
        let Shared(heap, host) = &shared;
        for i in p * AT_A_TIME..((p + 1) * AT_A_TIME).min(n) {
            let index = due[i].0;
            let print = host.texture_slot_checked(index).map(|(at, len, ..)| (at, len, crate::texture::fingerprint(at, len)));
            let view = heap.handle(index).and_then(crate::descriptor::view);
            let mapped = match &view {
                Some(View::Placed(false, resource, desc)) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let len = crate::resource::placed_bytes_from(resource, crate::resource::first_mip(desc)).unwrap_or(1);
                    Some((address, len, crate::texture::mapped_bytes(address as *const u8, len as usize)))
                }
                _ => None,
            };
            // The unchanged check, for the texture and level the loop will find, where something
            // is mapped to look at.
            let same = if mapped.is_none_or(|m| m.2 > 0) {
                let (resource, first) = match &view {
                    Some(v @ View::Placed(false, _, desc)) => match crate::descriptor::host::placed_texture(v) {
                        Some(View::Shader(r, _)) => (Some(r), crate::resource::first_mip(desc)),
                        _ => (None, 0),
                    },
                    Some(View::Shader(r, _)) => (Some(*r), 0),
                    _ => (None, 0),
                };
                resource
                    .filter(|&r| crate::resource::host_resource(r as This).is_some_and(crate::texture::title_written))
                    .filter(|&r| !crate::texture::is_staged(r as This))
                    .map(|r| (r, first, crate::texture::unchanged(r as This, first)))
            } else {
                None
            };
            let _ = answers[i].set((print, mapped, same));
        }
    });
    COUNTS[0].fetch_add(n as u64, Relaxed);
    answers.into_iter().map(|a| a.into_inner().unwrap_or((None, None, None))).collect()
}

/// How many of `due` slots to ask about, after a pass that looked at `last`.
fn how_many(due: usize, last: usize) -> usize {
    due.min(last + last / 2 + 64)
}

/// The answer asked ahead if it is about `key`, else `ask()` now; with verify both, counted.
pub(super) fn take<K: PartialEq, T: PartialEq>(ahead: Option<(K, T)>, key: K, ask: impl FnOnce() -> T) -> T {
    match ahead {
        Some((k, answer)) if k == key => {
            COUNTS[1].fetch_add(1, Relaxed);
            if mode() == 2 {
                COUNTS[2].fetch_add(1, Relaxed);
                if ask() != answer {
                    COUNTS[3].fetch_add(1, Relaxed);
                }
            }
            answer
        }
        _ => ask(),
    }
}

/// At a pass's end: the slots it looked at; and the line every 5 s.
pub(super) fn looked(slots: usize) {
    COUNTS[4].store(slots as u64, Relaxed);
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if now.saturating_sub(last) < 5000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let c: [u64; 4] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if c[0] == 0 {
        return;
    }
    tracing::info!(
        "the texture pass's askings ahead (DILIH_TEX_PASS_PREFETCH={}), last 5 s: {} slots asked about, {} answers taken, \
         {} checked again, {} differed (verify)",
        mode(),
        c[0],
        c[1],
        c[2],
        c[3]
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_about_the_last_passes_share_and_some() {
        assert_eq!(how_many(10, 0), 10);
        assert_eq!(how_many(10_000, 0), 64);
        assert_eq!(how_many(10_000, 1000), 1564);
    }

    #[test]
    fn an_answer_is_taken_only_for_its_own_key() {
        let mut asked = 0;
        assert_eq!(take(Some(((1u64, 2u64), 7u64)), (1, 2), || unreachable!()), 7);
        assert_eq!(
            take(Some(((1u64, 2u64), 7u64)), (1, 3), || {
                asked += 1;
                9
            }),
            9
        );
        assert_eq!(
            take(None::<((u64, u64), u64)>, (1, 2), || {
                asked += 1;
                5
            }),
            5
        );
        assert_eq!(asked, 2);
    }
}
