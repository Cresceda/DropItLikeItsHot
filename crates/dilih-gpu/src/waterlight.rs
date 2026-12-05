//! The light in the water's volume, left out (`DILIH_WATER_LIGHT_OFF=1`; live, off unless set).
//!
//! `water_shading:CS_TransmissionVolumetrics_Tiled` (`5dc3b25986622949`) and `_Tiled_LocalLights`
//! (`6f225b641c5b0708`): one 64-lane wave a group, light per depth slab of each 8x8 tile. DILIH
//! runs them fixed for 32-lane hosts (`dilih-shader` `lds_seed`, `water_light_writers`,
//! `water_tile_append`). Darner leaves them out on 32-lane cards (`pipeline/make.rs`
//! `WATER_LIGHT`, #739; credit Darner): about 15 ms of the card a frame on an RTX 5070 at the
//! coast in its translation (25 fps with them, 30 without). This switch is the same cut here,
//! for measuring with `DILIH_PSO_PROF` at the coast: a dispatch of either program is not
//! recorded, so what they would write keeps its last contents (the water has no light of its own
//! depth: darker, bluer). Read at each dispatch, so a frame half with and half without is the
//! worst a change does.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::live::{Switch, one};
use crate::pipeline::host::HostPipeline;

/// The two programs' hashes as the log names them.
const PROGRAMS: [&str; 2] = ["5dc3b25986622949", "6f225b641c5b0708"];

static OFF: Switch = Switch::new("DILIH_WATER_LIGHT_OFF", one);

/// Dispatches left out since the last frame line.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Whether a shader of this hash is one of the water's light programs.
fn is_water_light(hash: &str) -> bool {
    PROGRAMS.iter().any(|h| hash.eq_ignore_ascii_case(h))
}

/// Whether this dispatch of `p` is left out; counted.
pub(crate) fn left_out(p: &HostPipeline) -> bool {
    if !OFF.on() || !p.stages.iter().any(|s| is_water_light(&s.shader.hash)) {
        return false;
    }
    LEFT_OUT.fetch_add(1, Relaxed);
    true
}

/// For the frame lines.
pub(crate) fn line(frames: f64) {
    let n = LEFT_OUT.swap(0, Relaxed);
    if n > 0 {
        tracing::info!(
            "water light off (DILIH_WATER_LIGHT_OFF): the water's tiled light dispatches left out per frame: {:.2}",
            n as f64 / frames.max(1.0)
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_two_programs() {
        assert!(super::is_water_light("5dc3b25986622949"));
        assert!(super::is_water_light("6F225B641C5B0708"));
        assert!(!super::is_water_light("5dc3b25986622948"));
        assert!(!super::is_water_light(""));
    }
}
