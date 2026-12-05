//! The title's GPU-driven culling and its level-of-detail inputs, watched
//! (`DILIH_CULL_LINE`, on; `=0` no line), and its programs kept from being
//! dropped while their pipelines are made (`DILIH_CULL_FIRST`, on).
//!
//! The title culls on the card: each frame a depth pyramid is built from the
//! depth pass (`CS_InitDepthPyramid3x3`, `CS_InitDepthPyramidWithCpuOcclusion3x3`,
//! `CS_DepthPyramid2`/`4`, `PS_DownsampleMinDepth`), the culling programs
//! (`CS_BatchCullMeshlets` and its `_Prev` and shadow forms, `CS_Prop_`,
//! `CS_Tree_`, `CS_Grass_`, `CS_Slod_`, `CS_Simple_BatchCull`, `CS_Visibility`,
//! `CS_CullMaskPass`) test instances and meshlets against it (the `_Prev` forms
//! against last frame's), and write the counts the indirect mesh dispatches
//! read; programs that reset those counts run first
//! (`CS_InitBatchCullDispatchArgs`, `CS_BatchCullInitArgs`,
//! `CS_InitTotalCulledMeshlets`, `CS_ClearCulledMeshletOffsets`,
//! `CS_AllocBatchCSCullOutput`). A frame whose culling program is dropped
//! draws with the counts another frame left (objects pop or vanish for a
//! frame); one whose reset is dropped adds to last frame's counts; one whose
//! pyramid is not rebuilt tests against a stale one (objects behind what moved
//! away stay culled, and pop in late).
//!
//! The line, once a second while the title culls: per frame, each role's
//! dispatches and draws, and those dropped (pipeline being made / other
//! reasons); the culling dispatches recorded before the frame's first pyramid
//! build and the pyramid's age at each (frames since a pyramid build was last
//! recorded: as recorded, which many threads do out of submission order); the
//! largest texture a pyramid build wrote and read (size, host format, levels);
//! and the level-of-detail biases of the samplers the title made since the
//! start (sampler objects, and immediate samplers in its shaders).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// What a program does in the culling chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Role {
    /// Not part of it.
    None = 0,
    /// Builds the depth pyramid the culling reads.
    Pyramid = 1,
    /// Culls instances or meshlets, writing what the indirect draws read.
    Cull = 2,
    /// Resets the culling's counters and indirect arguments.
    Reset = 3,
    /// Level-of-detail cross-fades (`CS_LodBlend`).
    Lod = 4,
}

const ROLES: usize = 5;
const NAMES: [&str; ROLES] = ["", "pyramid builds", "culls", "count resets", "lod blends"];

impl Role {
    /// Part of the chain whose dispatches must not be dropped
    /// ([`cull_first`]).
    pub(crate) fn chain(self) -> bool {
        matches!(self, Role::Pyramid | Role::Cull | Role::Reset)
    }
}

/// A program name without its group (`group:`) and its hash suffix (`_445ed429`).
pub(crate) fn bare(name: &str) -> &str {
    let name = name.rsplit(':').next().unwrap_or(name);
    match name.rsplit_once('_') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_hexdigit()) => head,
        _ => name,
    }
}

/// The role of the program named `name` (as its container carries it).
pub(crate) fn role_of(name: &str) -> Role {
    let n = bare(name);
    let has = |s: &str| n.contains(s);
    if has("DepthPyramid") || has("DownsampleMinDepth") || has("HiZ") || has("Hiz") {
        return Role::Pyramid;
    }
    let culling = has("BatchCull") || has("CullMeshlets") || has("CulledMeshlet") || has("BatchCSCull");
    if culling && (n.starts_with("CS_Init") || n.starts_with("CS_Clear") || n.starts_with("CS_Alloc") || has("InitArgs")) {
        return Role::Reset;
    }
    if culling || has("BatchNoCull") || has("CullMaskPass") || n == "CS_Visibility" {
        return Role::Cull;
    }
    if has("LodBlend") {
        return Role::Lod;
    }
    Role::None
}

/// `DILIH_CULL_FIRST` (on; `=0` as before): the culling chain's compute
/// pipelines ([`Role::chain`]) are queued and waited for as passes over the
/// screen are, without `DILIH_COMPUTE_FIRST`: one dropped while its pipeline
/// is made leaves the indirect draws with another frame's counts.
pub(crate) fn cull_first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| first_on(std::env::var("DILIH_CULL_FIRST").ok().as_deref()))
}

fn first_on(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// `DILIH_CULL_LINE` (on; `=0` no line).
fn line_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| first_on(std::env::var("DILIH_CULL_LINE").ok().as_deref()))
}

/// Per role since the last line: draws and dispatches seen, dropped while
/// their pipeline was made, dropped for another reason.
static SEEN: [AtomicU64; ROLES] = [const { AtomicU64::new(0) }; ROLES];
static DROPPED_MAKING: [AtomicU64; ROLES] = [const { AtomicU64::new(0) }; ROLES];
static DROPPED_OTHER: [AtomicU64; ROLES] = [const { AtomicU64::new(0) }; ROLES];
/// One more than the latest frame a pyramid build was recorded in (0: none
/// yet). Threads record out of order: the latest is kept.
static PYRAMID_FRAME: AtomicU64 = AtomicU64::new(0);
/// Culling dispatches by the pyramid's age when they were recorded: this
/// frame, the frame before, older, none yet. All but the first were recorded
/// before their frame's first pyramid build.
static AGES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The widest texture a pyramid build wrote, and read, since the last line
/// ([`pack`]); 0: none seen.
static TARGET: AtomicU64 = AtomicU64::new(0);
static SOURCE: AtomicU64 = AtomicU64::new(0);

/// The pyramid's age bucket for a culling dispatch in `frame`, its last build
/// in frame `built - 1` (`built` 0: none).
fn age_bucket(frame: u64, built: u64) -> usize {
    if built == 0 {
        return 3;
    }
    match frame.saturating_sub(built - 1) {
        0 => 0,
        1 => 1,
        _ => 2,
    }
}

/// A texture's width, height, levels and format in one word, widest first
/// when compared.
fn pack(width: u64, height: u32, levels: u16, format: u32) -> u64 {
    (width.min(0xffff) << 48) | (u64::from(height.min(0xffff)) << 32) | (u64::from(levels.min(0xff)) << 16) | u64::from(format.min(0xffff))
}

fn unpack(v: u64) -> (u64, u64, u64, u64) {
    (v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xff, v & 0xffff)
}

thread_local! {
    /// The role of the dispatch or draw this thread prepares (its tables are
    /// readied in [`crate::draw`] under it).
    static NOW: std::cell::Cell<Role> = const { std::cell::Cell::new(Role::None) };
}

/// While it lives, the thread prepares a draw or dispatch of `role`.
pub(crate) struct Preparing(Role);

impl Drop for Preparing {
    fn drop(&mut self) {
        NOW.set(self.0);
    }
}

/// A draw or dispatch of `role` is being recorded: counted, and the pyramid's
/// age noted at a culling one. The guard keeps the role for the textures its
/// tables name ([`texture_used`]).
pub(crate) fn recorded(role: Role) -> Preparing {
    if role != Role::None && line_on() {
        SEEN[role as usize].fetch_add(1, Relaxed);
        let frame = crate::frame::current();
        match role {
            Role::Pyramid => {
                PYRAMID_FRAME.fetch_max(frame + 1, Relaxed);
            }
            Role::Cull => {
                AGES[age_bucket(frame, PYRAMID_FRAME.load(Relaxed))].fetch_add(1, Relaxed);
            }
            _ => {}
        }
    }
    Preparing(NOW.replace(role))
}

/// A draw or dispatch of `role` was dropped (`making`: its pipeline is being made).
pub(crate) fn dropped(role: Role, making: bool) {
    if role != Role::None {
        let at = if making { &DROPPED_MAKING } else { &DROPPED_OTHER };
        at[role as usize].fetch_add(1, Relaxed);
    }
}

/// A texture a table of the draw or dispatch being prepared names, written
/// (`write`) or read: of a pyramid build, the widest of each is kept.
#[cfg(windows)]
pub(crate) fn texture_used(resource: crate::object::This, write: bool) {
    if NOW.get() != Role::Pyramid || !line_on() {
        return;
    }
    let Some(host) = crate::resource::host_resource(resource) else { return };
    // SAFETY: a live resource.
    let d = unsafe { host.GetDesc() };
    if d.Dimension.0 < 2 {
        return;
    }
    let v = pack(d.Width, d.Height, d.MipLevels, d.Format.0 as u32);
    (if write { &TARGET } else { &SOURCE }).fetch_max(v, Relaxed);
}

/// What the samplers the title made ask of the level of detail, since the
/// start: how many, how many with a bias, least and greatest bias.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Biases {
    made: u64,
    biased: u64,
    least: f32,
    most: f32,
}

impl Biases {
    const NONE: Biases = Biases { made: 0, biased: 0, least: 0.0, most: 0.0 };

    fn with(self, bias: f32) -> Biases {
        let bias = if bias.is_finite() { bias } else { 0.0 };
        let first = self.biased == 0;
        let biased = bias != 0.0;
        Biases {
            made: self.made + 1,
            biased: self.biased + u64::from(biased),
            least: if !biased { self.least } else if first { bias } else { self.least.min(bias) },
            most: if !biased { self.most } else if first { bias } else { self.most.max(bias) },
        }
    }

    fn text(&self) -> String {
        if self.biased == 0 {
            format!("{} made, none biased", self.made)
        } else {
            format!("{} made, {} biased, {:+.2} to {:+.2}", self.made, self.biased, self.least, self.most)
        }
    }
}

/// Sampler objects (`CreateSamplerX`), and the immediate samplers of the
/// pipelines made.
static BIASES: Mutex<[Biases; 2]> = Mutex::new([Biases::NONE; 2]);

/// A sampler object the title made, of `bias` (before the host's clamp).
pub(crate) fn sampler_made(bias: f32) {
    let mut b = BIASES.lock().unwrap_or_else(|e| e.into_inner());
    b[0] = b[0].with(bias);
}

/// An immediate sampler of a pipeline made, of `bias`.
pub(crate) fn immediate_sampler(bias: f32) {
    let mut b = BIASES.lock().unwrap_or_else(|e| e.into_inner());
    b[1] = b[1].with(bias);
}

fn texture_text(v: u64) -> String {
    if v == 0 {
        return "none seen".to_owned();
    }
    let (w, h, levels, format) = unpack(v);
    format!("{w}x{h} format {format}, {levels} levels")
}

/// The line, once a second (`frames` since the last), while the title culls.
pub(crate) fn line(frames: f64) {
    if !line_on() {
        return;
    }
    let take = |a: &[AtomicU64; ROLES]| -> [u64; ROLES] { std::array::from_fn(|i| a[i].swap(0, Relaxed)) };
    let (seen, making, other) = (take(&SEEN), take(&DROPPED_MAKING), take(&DROPPED_OTHER));
    let ages: [u64; 4] = std::array::from_fn(|i| AGES[i].swap(0, Relaxed));
    let (target, source) = (TARGET.swap(0, Relaxed), SOURCE.swap(0, Relaxed));
    if seen.iter().sum::<u64>() == 0 {
        return;
    }
    let per = |n: u64| n as f64 / frames.max(1.0);
    let roles: Vec<String> = (1..ROLES)
        .map(|i| format!("{} {:.1} (dropped {:.2} being made, {:.2} other)", NAMES[i], per(seen[i]), per(making[i]), per(other[i])))
        .collect();
    let ratio = {
        let (sw, tw) = (unpack(source).0, unpack(target).0);
        if sw > 0 && tw > 0 { format!("{:.2}", sw as f64 / tw as f64) } else { "-".to_owned() }
    };
    let biases = *BIASES.lock().unwrap_or_else(|e| e.into_inner());
    tracing::info!(
        "culling and level-of-detail inputs per frame (DILIH_CULL_LINE; DILIH_CULL_FIRST={}): {}; the pyramid's age at each cull (as recorded; all but the first recorded before their frame's first pyramid build): this frame {:.1}, last frame {:.1}, older {:.2}, none yet {:.2}; widest pyramid target {}, widest texture it read {} (read/target width {ratio}); level-of-detail bias of the title's samplers, since the start: objects {}, immediate {}",
        u8::from(cull_first()),
        roles.join(", "),
        per(ages[0]),
        per(ages[1]),
        per(ages[2]),
        per(ages[3]),
        texture_text(target),
        texture_text(source),
        biases[0].text(),
        biases[1].text(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_titles_culling_programs_have_their_roles() {
        for name in [
            "CS_InitDepthPyramid3x3_e4231698",
            "CS_InitDepthPyramidWithCpuOcclusion3x3_e4231698",
            "CS_DepthPyramid4_e4231698",
            "CS_DepthPyramid2_e4231698",
            "PS_DownsampleMinDepth_cc340c69",
        ] {
            assert_eq!(role_of(name), Role::Pyramid, "{name}");
        }
        for name in [
            "CS_BatchCullMeshlets_445ed429",
            "CS_BatchCullMeshlets_Prev_445ed429",
            "CS_BatchCullMeshlets_ParaboloidShadows_445ed429",
            "CS_BatchCullPreSkinnedMeshlets_Prev_b589f3cd",
            "CS_BatchCullBatchCSMeshlets_6ab091a7",
            "CS_Prop_BatchCull_c47eb2b0",
            "CS_Tree_BatchCull_ImposterOnly_c47eb2b0",
            "CS_Grass_BatchCull_c47eb2b0",
            "CS_Slod_BatchCull_c47eb2b0",
            "CS_Simple_BatchCull_c47eb2b0",
            "CS_Prop_BatchNoCull_c47eb2b0",
            "CS_Visibility_7226f52c",
            "CS_CullMaskPass_6f35e8e0",
            "group:CS_Tree_BatchCull",
        ] {
            assert_eq!(role_of(name), Role::Cull, "{name}");
        }
        for name in [
            "CS_InitBatchCullDispatchArgs_7ccc4283",
            "CS_BatchCullInitArgs_1a720ef8",
            "CS_InitTotalCulledMeshlets_dbe1315a",
            "CS_ClearCulledMeshletOffsets_b3c432b1",
            "CS_AllocBatchCSCullOutput_00e1d595",
        ] {
            assert_eq!(role_of(name), Role::Reset, "{name}");
        }
        assert_eq!(role_of("CS_LodBlend_de9d2ad2"), Role::Lod);
        // Other programs with culling in their names are not the geometry's.
        for name in [
            "CS_RayBudgeting_Cull_RayBinning_7e56ad0f",
            "CS_HorizonVehicleLightCulling_5f6d6b75",
            "CS_DistanceWindowEmissivesCulling_8ff56a6e",
            "CS_CullWaterPatchesUsingCalmingInfo_225903e1",
            "CS_VisibilityBuffer_12345678",
            "CS_SetDirectionalVisibleBuffer_be8d4ef4",
            "CS_Disocclusion_6789256b",
            "PS_LinearDepth_da28e022",
            "",
        ] {
            assert_eq!(role_of(name), Role::None, "{name}");
        }
    }

    #[test]
    fn the_chain_is_pyramid_culls_and_resets() {
        assert!(Role::Cull.chain() && Role::Pyramid.chain() && Role::Reset.chain());
        assert!(!Role::Lod.chain() && !Role::None.chain());
    }

    #[test]
    fn the_switches_are_on_unless_0() {
        assert!(first_on(None));
        assert!(first_on(Some("1")));
        assert!(first_on(Some("")));
        assert!(!first_on(Some(" 0 ")));
    }

    #[test]
    fn the_pyramids_age_is_counted_in_frames() {
        // (`built` is one more than the frame of the build.)
        assert_eq!(age_bucket(10, 11), 0);
        assert_eq!(age_bucket(10, 10), 1);
        assert_eq!(age_bucket(10, 4), 2);
        assert_eq!(age_bucket(10, 0), 3);
        assert_eq!(age_bucket(0, 1), 0);
        // A build recorded by another thread in a later frame counts as this frame's.
        assert_eq!(age_bucket(10, 12), 0);
    }

    #[test]
    fn textures_compare_widest_first_and_unpack() {
        let depth = pack(2560, 1440, 1, 41);
        let pyramid = pack(1280, 720, 11, 41);
        assert!(depth > pyramid);
        assert_eq!(unpack(pyramid), (1280, 720, 11, 41));
        assert_eq!(texture_text(0), "none seen");
        assert_eq!(texture_text(depth), "2560x1440 format 41, 1 levels");
    }

    #[test]
    fn sampler_biases_keep_count_and_range() {
        let b = Biases::NONE.with(0.0).with(-0.5).with(f32::NAN).with(1.25).with(-1.0);
        assert_eq!(b, Biases { made: 5, biased: 3, least: -1.0, most: 1.25 });
        assert_eq!(b.text(), "5 made, 3 biased, -1.00 to +1.25");
        assert_eq!(Biases::NONE.with(0.0).text(), "1 made, none biased");
    }
}
