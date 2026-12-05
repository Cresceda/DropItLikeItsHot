//! A triangle BLAS build's transform, kept as the title left it when it asked
//! for the build (`DILIH_HW_RT_DEFERRED_TRANSFORM`, on; `=0` as before).
//!
//! The per-frame BLAS budget (`hwrt::Backlog`) can hold a build for a later
//! frame, and an evicted structure is built again later from its request. A
//! build given then used to read the 12 transform floats from the title's
//! memory at that time; by then the title may have used that memory for
//! something else, and the geometry came out moved by garbage (values of
//! 1e18 and more: triangles kilometres wide that cast shadows and showed in
//! reflections where nothing is, changing from frame to frame). A build given
//! in the frame of its request still reads the title's memory then, as the
//! console would.

/// The transform's words and the frame the title asked for the build in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecordedTx {
    pub words: [u32; 12],
    pub frame: u64,
}

/// Whether deferred builds take the transform recorded with their request.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_HW_RT_DEFERRED_TRANSFORM").is_none_or(|v| v != "0");
        if !on {
            tracing::info!(
                "hardware RT: DILIH_HW_RT_DEFERRED_TRANSFORM=0, deferred BLAS builds read the transform from the \
                 title's memory at build time"
            );
        }
        on
    })
}

/// The transform a build given in frame `now` takes from its request, if it
/// is to: one recorded, in an earlier frame, with the switch on. `None`:
/// the title's memory now, as before.
pub(crate) fn for_build(recorded: Option<RecordedTx>, now: u64, switch_on: bool) -> Option<[u32; 12]> {
    let r = recorded?;
    (switch_on && r.frame != now).then_some(r.words)
}

/// Builds given the recorded transform; of those, the title's memory then
/// held something else; of those, something that cannot place geometry.
static GIVEN: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Counts a build given the recorded `words`, comparing them with what the
/// title's memory at `addr` holds now.
pub(crate) fn count_given(words: &[u32; 12], addr: u64) {
    use std::sync::atomic::Ordering;
    GIVEN[0].fetch_add(1, Ordering::Relaxed);
    // (`DILIH_HW_RT_SOFT_READS`) Read as the GPU side reads it, else checked and read as before.
    let Some(now) = crate::hwrt::softread::transform_or(addr, || {
        // SAFETY: `title_readable_pub(addr, 48)` verified.
        (addr != 0 && crate::hwrt::title_readable_pub(addr, 48)).then(|| unsafe { (addr as *const [u32; 12]).read_unaligned() })
    }) else {
        return;
    };
    if now != *words {
        GIVEN[1].fetch_add(1, Ordering::Relaxed);
        if !sane(&now) {
            GIVEN[2].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One line for the native RT summary.
pub(crate) fn log_counts() {
    use std::sync::atomic::Ordering;
    let n = |i: usize| GIVEN[i].load(Ordering::Relaxed);
    tracing::info!(
        "native RT deferred builds given the transform recorded with their request: {}; the title's memory held \
         another then {}, one that cannot place geometry {} (DILIH_HW_RT_DEFERRED_TRANSFORM {})",
        n(0),
        n(1),
        n(2),
        if on() { "on" } else { "off" },
    );
}

/// Whether `words` (12 floats, row-major 3x4) can place geometry: all
/// finite and none past `1e7`. Counted, not refused: a transform the title
/// left that way is its own.
pub(crate) fn sane(words: &[u32; 12]) -> bool {
    words.iter().all(|&w| {
        let f = f32::from_bits(w);
        f.is_finite() && f.abs() <= 1.0e7
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> [u32; 12] {
        let mut w = [0f32.to_bits(); 12];
        for i in 0..3 {
            w[i * 4 + i] = 1f32.to_bits();
        }
        w
    }

    #[test]
    fn same_frame_reads_title_memory() {
        let r = RecordedTx { words: identity(), frame: 7 };
        assert_eq!(for_build(Some(r), 7, true), None);
    }

    #[test]
    fn later_frame_takes_recorded_words() {
        let r = RecordedTx { words: identity(), frame: 7 };
        assert_eq!(for_build(Some(r), 9, true), Some(identity()));
    }

    #[test]
    fn switch_off_reads_title_memory() {
        let r = RecordedTx { words: identity(), frame: 7 };
        assert_eq!(for_build(Some(r), 9, false), None);
    }

    #[test]
    fn nothing_recorded_reads_title_memory() {
        assert_eq!(for_build(None, 9, true), None);
    }

    #[test]
    fn garbage_transform_is_not_sane() {
        assert!(sane(&identity()));
        let mut w = identity();
        w[3] = 2.0e18f32.to_bits();
        assert!(!sane(&w));
        w[3] = f32::NAN.to_bits();
        assert!(!sane(&w));
    }
}
