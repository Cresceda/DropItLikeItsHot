//! (`DILIH_SHAPE_MEMO=1`, live: off unless `1`; `verify`) The number of a placed view's shape, from
//! a table of the asking thread's own.
//!
//! The title writes some 2,900 views of placed memory a frame on its own threads
//! (`create_placed_srv`). Each one's shape (116 bytes: both descriptions without the address) was
//! looked up in the shared tree under the table of views' lock: 1.74 ms a frame in the tree's
//! search alone (AO187), and the lock's counter passed between the title's threads and the
//! recording threads, which read the same lock for every slot.
//!
//! A shape's number never changes: shapes are only ever added ([`super::Views::shape`]), none is
//! taken away or moved. So a number the thread read once stands for the run, and the thread's table
//! needs no stamp: a hit compares the whole shape, and anything else asks the shared table as
//! before and is kept.
//!
//! `verify`: every ask goes to the shared table all the same, its answer is used, and kept numbers
//! that differ are counted (must be 0).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::Shape;

const OFF: u64 = 0;
const ON: u64 = 1;
const VERIFY: u64 = 2;

/// Read per placed view written: a number is the same from either way.
static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_SHAPE_MEMO", mode_of);

/// `DILIH_SHAPE_MEMO`'s value: `1` on, `verify`, anything else (and unset) off.
/// On by default since AO215 (2026-12-04): verify 0 differences in 468 lines; busy -1.0 ms. `=0` off.
fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        None | Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

/// Places in a thread's table (direct mapped; 31 KiB a thread that writes placed views).
const SLOTS: usize = 256;

thread_local! {
    /// Empty until the thread's first ask with the switch on.
    static TABLE: std::cell::RefCell<Vec<Option<(Shape, u32)>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Since the start: 0 asks the thread's table did not answer (on or verify), 1 (verify) kept
/// numbers compared, 2 of them that differ. (Hits are not counted: one more shared counter on every
/// view written is what this is here to take away.)
static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn place(shape: &Shape) -> usize {
    let mut h = u64::from(shape.0);
    for &word in shape.1.iter().chain(&shape.2) {
        h = (h.rotate_left(5) ^ u64::from(word)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    (h >> 56) as usize % SLOTS
}

/// The number of `shape`: what `shared` (the shared table's lookup, which adds a new shape) says.
pub(super) fn number(shape: &Shape, shared: impl FnOnce() -> Option<u32>) -> Option<u32> {
    number_in(MODE.get(), shape, shared)
}

fn number_in(mode: u64, shape: &Shape, shared: impl FnOnce() -> Option<u32>) -> Option<u32> {
    if mode == OFF {
        return shared();
    }
    let at = place(shape);
    // (No table: the thread is ending.)
    let kept = TABLE
        .try_with(|t| t.borrow().get(at).copied().flatten().filter(|(s, _)| s == shape).map(|(_, n)| n))
        .ok()
        .flatten();
    if let Some(kept) = kept {
        if mode != VERIFY {
            return Some(kept);
        }
        N[1].fetch_add(1, Relaxed);
        let real = shared();
        if real != Some(kept) {
            N[2].fetch_add(1, Relaxed);
            tracing::error!(kept, ?real, "DILIH_SHAPE_MEMO=verify: the kept number of a shape is not the table's");
        }
        return real;
    }
    N[0].fetch_add(1, Relaxed);
    let real = shared();
    if let Some(n) = real {
        let _ = TABLE.try_with(|t| {
            let mut t = t.borrow_mut();
            if t.is_empty() {
                t.resize(SLOTS, None);
            }
            t[at] = Some((*shape, n));
        });
    }
    real
}

/// For the frame lines (totals since the start); `whole`: placed views named whole in their records.
pub(crate) fn line() {
    let n: [u64; 3] = std::array::from_fn(|i| N[i].load(Relaxed));
    if let Some(text) = line_text(MODE.get(), n, super::NAMED_WHOLE[1].load(Relaxed)) {
        tracing::info!(target: "dilih_gpu::host", "{text}");
    }
}

fn line_text(mode: u64, n: [u64; 3], whole: u64) -> Option<String> {
    if mode == OFF && n.iter().all(|&v| v == 0) {
        return None;
    }
    Some(format!(
        "placed view shapes (DILIH_SHAPE_MEMO={}: live), since the start: {whole} placed views written, {} of them asked the \
         shared table for their shape's number (the rest: the writing thread's own table, while on); verify: {} kept numbers \
         compared, {} differences (must be 0)",
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        n[0],
        n[1],
        n[2],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(k: u32) -> Shape {
        let mut resource = [0u32; 14];
        let mut rest = [7u32; 14];
        resource[k as usize % 14] = k;
        rest[13] = k.wrapping_mul(0x9E37_79B9);
        (k.is_multiple_of(3), resource, rest)
    }

    #[test]
    fn the_switch_reads_off_on_and_verify() {
        assert_eq!(mode_of(None), ON);
        assert_eq!(mode_of(Some("0")), OFF);
        assert_eq!(mode_of(Some("1 ")), ON);
        assert_eq!(mode_of(Some("verify")), VERIFY);
    }

    #[test]
    fn the_number_is_the_shared_tables_and_a_kept_shape_does_not_ask() {
        // The shared table: each shape's number is its place in `all` (far more shapes than places,
        // so shapes push each other out).
        let all: Vec<Shape> = (0..2000).map(shape).collect();
        let find = |s: &Shape| all.iter().position(|a| a == s).map(|i| i as u32);
        let asked = std::cell::Cell::new(0u32);
        let differences = N[2].load(Relaxed);
        let mut state = 1u32;
        for round in 0..20_000 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            // Mostly a few hot shapes, as the title's.
            let k = if round % 4 == 0 { (state >> 8) % 2000 } else { (state >> 8) % 24 };
            let s = shape(k);
            for mode in [ON, OFF, VERIFY] {
                let got = number_in(mode, &s, || {
                    asked.set(asked.get() + 1);
                    find(&s)
                });
                assert_eq!(got, Some(k), "{round} {mode}");
            }
        }
        // Off and verify always ask; on asked for far fewer than its 20,000.
        assert!(asked.get() > 40_000 && asked.get() < 50_000, "{}", asked.get());
        assert_eq!(N[2].load(Relaxed), differences);
        // A shape the shared table has no number for (it is full) is not kept, and is asked again.
        let none = shape(5000);
        let asks = std::cell::Cell::new(0);
        for _ in 0..2 {
            let got = number_in(ON, &none, || {
                asks.set(asks.get() + 1);
                None
            });
            assert_eq!(got, None);
        }
        assert_eq!(asks.get(), 2);
    }

    #[test]
    fn verify_uses_the_tables_answer_and_counts_a_wrong_kept_number() {
        // On a thread of its own: the table is the thread's.
        std::thread::spawn(|| {
            let s = shape(77);
            assert_eq!(number_in(ON, &s, || Some(3)), Some(3));
            let before = N[2].load(Relaxed);
            assert_eq!(number_in(VERIFY, &s, || Some(3)), Some(3));
            assert_eq!(N[2].load(Relaxed), before);
            assert_eq!(number_in(VERIFY, &s, || Some(4)), Some(4));
            assert_eq!(N[2].load(Relaxed), before + 1);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_line_names_the_mode_and_is_left_out_when_off_and_unused() {
        assert_eq!(line_text(OFF, [0; 3], 10), None);
        let text = line_text(VERIFY, [40, 960, 0], 1000).unwrap();
        assert!(text.contains("(DILIH_SHAPE_MEMO=verify: live), since the start: 1000 placed views written, 40 of them asked"), "{text}");
        assert!(text.ends_with("verify: 960 kept numbers compared, 0 differences (must be 0)"), "{text}");
    }
}
