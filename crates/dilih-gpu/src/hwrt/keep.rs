//! (`DILIH_HW_RT_SAFE_REFIT=1`, off by default) BLAS refits kept within
//! DXR's rules for an update, and the knobs and counters of the BLAS builds'
//! cost.
//!
//! A `PERFORM_UPDATE` refit must be given the topology its source was built
//! with ([`super::GeomKey`] holds it) and the same active triangles: DXR
//! takes a triangle with a NaN vertex for an inactive one, and an update may
//! not make an active triangle inactive nor an inactive one active (what a
//! card does then is undefined). The sanitising copy (`copy_vb`) makes every
//! position not finite or past 1e5 NaN, so a skinned mesh whose vertices were
//! not all written yet at one build (or held a stray value at one frame)
//! changed its inactive triangles between a source and its refit: refits were
//! taken off by default (2026-12-02) after the picture went wrong with them
//! (drained-looking sea, blocky glass, dark characters).
//!
//! Here the sanitised positions an update request's build reads are kept on
//! the card, one buffer per geometry, with the structure built from them.
//! A refit of that structure is given them again through `keep_vb`: a vertex
//! NaN in them stays NaN, a vertex the title now gives not finite or past
//! 1e5 keeps its last sane place, every other one takes the title's new
//! position. Which triangles are active cannot change, whatever the title
//! writes. A refit is given only when every geometry of the build went
//! through that copy (a structure with vertices decoded on the CPU, packed
//! formats or boxes is built whole), from the structure its kept copies were
//! made for, and nothing was built at the source's address since they were
//! taken. With it, the first update of a structure is built whole and at most
//! [`SAFE_REFIT_MAX`] refits follow in a row (`DILIH_HW_RT_REFIT_MAX` and
//! `DILIH_HW_RT_REFIT_FIRST` as before when set): the whole builds take the
//! title's positions with the plain copy again, so triangles the title hides
//! or shows come right within that many frames and the boxes a refit swells
//! are made tight again.
//!
//! `DILIH_HW_RT_DYNAMIC_FAST_BUILD=1` (off by default, live): BLAS updates built
//! whole ask `PREFER_FAST_BUILD`, as the title asked them, in place of
//! [`super::fast_trace`]'s `PREFER_FAST_TRACE` (some 170-360 a frame, AO259;
//! AO177: ~0.5 ms, maybe blocky reflections); `=2` asks neither (the driver's
//! balance between them).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{
    AsKind, HwRtManager, OwnedBuild, OwnedGeometry, RefitRule, Work, placed_default_buffer, refit_allowed, refit_rule,
};
use crate::host::HostList;

/// Refits in a row with [`safe_refit`] when `DILIH_HW_RT_REFIT_MAX` is unset.
pub(super) const SAFE_REFIT_MAX: u32 = 8;

/// The most bytes of kept positions; past it an update request is built whole
/// from the plain copy, as without [`safe_refit`].
const KEPT_MOST: u64 = 192 << 20;

/// `DILIH_HW_RT_SAFE_REFIT=1`: refits on, kept within DXR's rules (above).
pub(super) fn safe_refit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_HW_RT_SAFE_REFIT").is_some_and(|v| v == "1");
        if on && super::requested() {
            tracing::info!(
                "hardware RT: BLAS updates refitted from kept positions, their inactive triangles unchanged; first \
                 update built whole, then at most {SAFE_REFIT_MAX} refits in a row unless DILIH_HW_RT_REFIT_MAX says \
                 otherwise (DILIH_HW_RT_SAFE_REFIT)"
            );
        }
        on
    })
}

/// `DILIH_HW_RT_DYNAMIC_FAST_BUILD` (live): BLAS updates built whole for a fast build
/// (`1`) or with no preference (`2`, the driver's own balance); `0` off ([`dynamic_build_flags`]).
/// Live: read at each build; a structure built either way is a valid one.
pub(super) fn dynamic_fast_build() -> u64 {
    static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_HW_RT_DYNAMIC_FAST_BUILD", crate::live::number);
    MODE.get().min(2)
}

/// The rule of [`RefitRule`] with [`safe_refit`] `safe`: the first update of
/// a structure built whole, and at most [`SAFE_REFIT_MAX`] refits in a row
/// unless `DILIH_HW_RT_REFIT_MAX` was given.
pub(super) fn safe_rule(rule: RefitRule, safe: bool) -> RefitRule {
    if !safe {
        return rule;
    }
    RefitRule { most: Some(rule.most.unwrap_or(SAFE_REFIT_MAX)), first_whole: true }
}

/// The flags of an update request built whole with [`dynamic_fast_build`] `mode`
/// (`flags` without `PERFORM_UPDATE`): `PREFER_FAST_BUILD` (`1`) or neither preference (`2`)
/// in place of `PREFER_FAST_TRACE`; `ALLOW_UPDATE` only when it may be refitted later
/// (`updates`).
pub(super) fn dynamic_build_flags(flags: i32, updates: bool, mode: u64) -> i32 {
    let fast_build = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0;
    let mut f = flags & !D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 & !fast_build;
    if mode == 1 {
        f |= fast_build;
    }
    let allow_update = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0;
    if updates {
        f |= allow_update;
    } else {
        f &= !allow_update;
    }
    f
}

/// Counters: 0 kept copies made (buffers), 1 refits' copies (`keep_vb`),
/// 2 whole builds' copies into kept buffers, 3 update requests built whole
/// for want of a kept copy, 4 kept buffers refused past [`KEPT_MOST`],
/// 5 bytes kept now.
static KEEP: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Triangle geometries asked by kind (0 builds, 1 updates) and opacity (0 not
/// opaque, 1 `OPAQUE`): those not opaque make inline traces return to the
/// shader at every candidate hit.
static OPAQUE: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

/// Counts a BLAS request's triangle geometries by opacity ([`OPAQUE`]).
pub(super) fn count_geometries(b: &OwnedBuild, update: bool) {
    let row = &OPAQUE[usize::from(update)];
    for g in &b.geometries {
        if let OwnedGeometry::Triangles { flags, .. } = *g {
            row[usize::from(flags & 1 != 0)].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A kept copy of one geometry's sanitised positions (12 bytes a vertex),
/// in unordered access between builds.
struct KeptVb {
    buffer: ID3D12Resource,
    va: u64,
    vertices: u32,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for KeptVb {}

impl KeptVb {
    fn bytes(vertices: u32) -> u64 {
        (u64::from(vertices) * 12).max(256).next_multiple_of(256)
    }

    fn new(device: &ID3D12Device, vertices: u32) -> Option<Self> {
        let bytes = Self::bytes(vertices);
        if KEEP[5].load(Ordering::Relaxed) + bytes > KEPT_MOST {
            KEEP[4].fetch_add(1, Ordering::Relaxed);
            return None;
        }
        // (`DILIH_PLACED_BUFFERS`) A new copy is filled whole by the plain sanitising copy
        // (`copy_vb_pso`, all `vertices`) before a build reads it.
        let buffer = placed_default_buffer(
            device,
            bytes,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )
        .ok()?;
        KEEP[0].fetch_add(1, Ordering::Relaxed);
        KEEP[5].fetch_add(bytes, Ordering::Relaxed);
        // SAFETY: a live resource.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        Some(KeptVb { buffer, va, vertices })
    }
}

impl Drop for KeptVb {
    fn drop(&mut self) {
        KEEP[5].fetch_sub(Self::bytes(self.vertices), Ordering::Relaxed);
        // Lists in flight that read it hold it ([`HostList::keep`]).
        crate::host::retire_resource(self.buffer.clone());
    }
}

/// The kept copies of the structure at a console address: the host structure
/// they were made for (its card address) and one per geometry.
struct Kept {
    owner: u64,
    vbs: Vec<Option<KeptVb>>,
}

/// By console address. An entry with no copies marks a build there that kept
/// none ([`forget`]), so a refit whose copies were taken before it is refused.
fn book() -> &'static Mutex<HashMap<u64, Kept>> {
    static BOOK: OnceLock<Mutex<HashMap<u64, Kept>>> = OnceLock::new();
    BOOK.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `keep_vb` of `SANITIZE_HLSL`, with its root signature; `None` if it could
/// not be made (no refit is then given).
fn keep_pso(mgr: &HwRtManager) -> Option<&'static ID3D12PipelineState> {
    struct Pso(ID3D12PipelineState);
    // SAFETY: pipeline states are free-threaded.
    unsafe impl Send for Pso {}
    // SAFETY: as above.
    unsafe impl Sync for Pso {}
    static PSO: OnceLock<Option<Pso>> = OnceLock::new();
    PSO.get_or_init(|| {
        let code = crate::host::compile(super::SANITIZE_HLSL, windows::core::s!("keep_vb"), windows::core::s!("cs_5_1"))
            .ok()?;
        // SAFETY: compiled shader carrying the root signature of `sanitize_root`.
        let pso = unsafe {
            mgr.device.CreateComputePipelineState::<ID3D12PipelineState>(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&mgr.sanitize_root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        };
        match pso {
            Ok(p) => Some(Pso(p)),
            Err(e) => {
                tracing::warn!(error = %e, "hardware RT: keep_vb pipeline not made; BLAS updates built whole");
                None
            }
        }
    })
    .as_ref()
    .map(|p| &p.0)
}

/// What one update request's build keeps ([`safe_refit`]).
pub(super) struct Keeping {
    source_va: u64,
    /// The host structure the copies taken were made for (0: none taken).
    owner: u64,
    /// The source may be refitted by the rule: the copies taken are given
    /// through `keep_vb`.
    refit: bool,
    /// The source's copies, by geometry, until used.
    from: Vec<Option<KeptVb>>,
    /// The copies this build reads, by geometry.
    vbs: Vec<Option<KeptVb>>,
    /// Every active geometry went through `keep_vb` from the source's copies.
    kept_all: bool,
}

impl Keeping {
    /// For `b`, an update request ([`safe_refit`] on); takes the copies kept
    /// for its source.
    pub(super) fn begin(mgr: &HwRtManager, b: &OwnedBuild) -> Keeping {
        let source = (b.source_va != 0)
            .then(|| {
                let map = mgr.as_map.read().unwrap_or_else(|e| e.into_inner());
                map.get(&b.source_va).filter(|e| e.kind == AsKind::Blas).map(|e| {
                    let refit = e.allow_update
                        && e.update_scratch > 0
                        && refit_allowed(refit_rule(), e.refit_state.load(Ordering::Relaxed), b.source_va).is_ok();
                    (e.gpu_va, refit)
                })
            })
            .flatten();
        let mut taken = None;
        if let Some((gpu_va, _)) = source {
            let mut book = book().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(k) = book.remove(&b.source_va)
                && k.owner == gpu_va
                && !k.vbs.is_empty()
            {
                taken = Some(k);
            }
        }
        let refit = taken.is_some() && source.is_some_and(|(_, r)| r) && keep_pso(mgr).is_some();
        let (owner, from) = taken.map_or((0, Vec::new()), |k| (k.owner, k.vbs));
        Keeping { source_va: b.source_va, owner, refit, from, vbs: Vec::new(), kept_all: true }
    }

    /// Geometry `gi`'s positions (`vertices` from `src`, `stride` bytes
    /// apart, `components` 2 or 3), sanitised into a kept copy: through
    /// `keep_vb` when the source may be refitted and kept one as large, the
    /// plain copy otherwise. Its card address; `None` (and nothing recorded)
    /// when no copy could be kept: the caller copies into its work memory.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vb(
        &mut self,
        mgr: &HwRtManager,
        list: &HostList,
        list4: &ID3D12GraphicsCommandList4,
        work: &mut Work,
        gi: usize,
        src: u64,
        vertices: u32,
        stride: u32,
        components: u32,
    ) -> Option<u64> {
        let slot = self.from.get_mut(gi).and_then(Option::take);
        let (kept, keep) = match slot {
            Some(k) if k.vertices == vertices => {
                let keep = self.refit;
                (k, keep)
            }
            _ => (KeptVb::new(&mgr.device, vertices)?, false),
        };
        let pso = if keep { keep_pso(mgr)? } else { &mgr.copy_vb_pso };
        mgr.sanitize(list4, pso, src, kept.va, vertices, stride, components);
        KEEP[if keep { 1 } else { 2 }].fetch_add(1, Ordering::Relaxed);
        if !keep {
            self.kept_all = false;
        }
        list.keep(&kept.buffer);
        if !work.touched.iter().any(|b| b.as_raw() == kept.buffer.as_raw()) {
            work.touched.push(kept.buffer.clone());
        }
        let va = kept.va;
        if self.vbs.len() <= gi {
            self.vbs.resize_with(gi + 1, || None);
        }
        self.vbs[gi] = Some(kept);
        Some(va)
    }

    /// Geometry `gi` was given without a kept copy (decoded on the CPU, a
    /// packed format, boxes): the structure is built whole.
    pub(super) fn not_kept(&mut self, gi: usize) {
        if self.vbs.get(gi).is_none_or(Option::is_none) {
            self.kept_all = false;
        }
    }

    /// Whether the build may be a refit of the structure at `src_gpu_va` (the
    /// source as the refit would read it).
    pub(super) fn refittable(&self, src_gpu_va: u64) -> bool {
        let unchanged = || !book().lock().unwrap_or_else(|e| e.into_inner()).contains_key(&self.source_va);
        let ok = self.refit && self.kept_all && self.owner == src_gpu_va && unchanged();
        if !ok {
            KEEP[3].fetch_add(1, Ordering::Relaxed);
        }
        ok
    }

    /// The structure at `dest_va` (host address `owner`) was built from these
    /// copies: kept for its next update.
    pub(super) fn store(self, dest_va: u64, owner: u64) {
        let vbs = self.vbs;
        let old = book().lock().unwrap_or_else(|e| e.into_inner()).insert(dest_va, Kept { owner, vbs });
        // (Its buffers, and those of the source left unused, retire out of the lock.)
        drop(old);
    }
}

/// A structure was built or copied at `dest_va` without kept copies ([`safe_refit`] on).
pub(super) fn forget(dest_va: u64) {
    if !safe_refit() {
        return;
    }
    let old =
        book().lock().unwrap_or_else(|e| e.into_inner()).insert(dest_va, Kept { owner: 0, vbs: Vec::new() });
    drop(old);
}

/// Lets go the copies (and marks) of structures no longer at their console
/// address (`owner_of`: the host address of the BLAS there now; called with
/// the book unlocked, as a refit's check locks the book inside the map's lock).
pub(super) fn prune(owner_of: impl Fn(u64) -> Option<u64>) {
    if !safe_refit() {
        return;
    }
    let held: Vec<(u64, u64, bool)> = {
        let book = book().lock().unwrap_or_else(|e| e.into_inner());
        book.iter().map(|(&va, k)| (va, k.owner, k.vbs.is_empty())).collect()
    };
    let stale: Vec<(u64, u64)> = held
        .into_iter()
        .filter(|&(va, owner, marker)| marker || owner_of(va) != Some(owner))
        .map(|(va, owner, _)| (va, owner))
        .collect();
    if stale.is_empty() {
        return;
    }
    let gone: Vec<Kept> = {
        let mut book = book().lock().unwrap_or_else(|e| e.into_inner());
        let mut gone = Vec::new();
        for (va, owner) in stale {
            if book.get(&va).is_some_and(|k| k.owner == owner)
                && let Some(k) = book.remove(&va)
            {
                gone.push(k);
            }
        }
        gone
    };
    drop(gone);
}

/// The 5 s line's words on the builds' cost knobs.
pub(super) fn report() -> String {
    let k = |i: usize| KEEP[i].load(Ordering::Relaxed);
    let o = |kind: usize, opaque: usize| OPAQUE[kind][opaque].load(Ordering::Relaxed);
    format!(
        "triangle geometries asked (opaque / not): builds {} / {}, updates {} / {}; DILIH_HW_RT_SAFE_REFIT {}: kept \
         copies made {} ({} MB now), refits' copies {}, whole builds' copies {}, updates built whole for want of \
         kept copies {}, refused past {} MB {}; DILIH_HW_RT_DYNAMIC_FAST_BUILD {}",
        o(0, 1),
        o(0, 0),
        o(1, 1),
        o(1, 0),
        if safe_refit() { "on" } else { "off" },
        k(0),
        k(5) >> 20,
        k(1),
        k(2),
        k(3),
        KEPT_MOST >> 20,
        k(4),
        dynamic_fast_build(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{FAR_BITS, NAN_BITS, RefitRule, SANITIZE_HLSL, sane_position};
    use super::{SAFE_REFIT_MAX, dynamic_build_flags, safe_rule};

    const NAN: [u32; 3] = [NAN_BITS; 3];

    /// One position's bits as `keep_vb` gives it: `old` the kept position (a
    /// sanitised one: sane, or exactly NaN), `new` the title's.
    fn keep_position(old: [u32; 3], new: [u32; 3]) -> [u32; 3] {
        if old[0] == NAN_BITS {
            return old;
        }
        if new.iter().any(|&c| c & 0x7FFF_FFFF > FAR_BITS) {
            return old;
        }
        new
    }

    fn bits(p: [f32; 3]) -> [u32; 3] {
        p.map(f32::to_bits)
    }

    /// A vertex inactive in the kept copy stays inactive, one active stays
    /// active whatever the title writes, and a sane one moves.
    #[test]
    fn kept_positions_never_change_which_triangles_are_active() {
        let a = bits([1.0, 2.0, 3.0]);
        let b = bits([-4.0, 5.5, 6.0]);
        assert_eq!(keep_position(a, b), b, "a sane position moves");
        assert_eq!(keep_position(NAN, b), NAN, "an inactive vertex stays inactive");
        for bad in [[f32::NAN, 0.0, 0.0], [0.0, f32::INFINITY, 0.0], [0.0, 0.0, -2.0e5], [f32::NEG_INFINITY; 3]] {
            assert_eq!(keep_position(a, bits(bad)), a, "{bad:?}: an active vertex keeps its last sane place");
            assert_eq!(keep_position(NAN, bits(bad)), NAN);
        }
        // What the kept copy can hold: `copy_vb`'s output (sane or exactly NaN).
        for p in [[1.0, 2.0, 3.0], [f32::NAN, 1.0, 1.0], [1.0e6, 0.0, 0.0]] {
            let first = bits(sane_position(p));
            assert!(first == NAN || first.iter().all(|&c| c & 0x7FFF_FFFF <= FAR_BITS));
            let next = keep_position(first, bits([7.0, 8.0, 9.0]));
            assert_eq!(next[0] == NAN_BITS, first[0] == NAN_BITS, "{p:?}: active as at the whole build");
        }
    }

    #[test]
    fn keep_vb_follows_the_cpu_rule_and_compiles() {
        assert!(SANITIZE_HLSL.contains("void keep_vb("));
        assert!(SANITIZE_HLSL.contains("if (old == 0x7FC00000u)"), "keep_vb keeps an inactive vertex");
        let code = crate::host::compile(SANITIZE_HLSL, windows::core::s!("keep_vb"), windows::core::s!("cs_5_1"));
        assert!(code.is_ok_and(|c| !c.is_empty()), "keep_vb compiles");
    }

    /// With safe refits, the first update is built whole and the refits in a
    /// row are bounded; `DILIH_HW_RT_REFIT_MAX` still says how many.
    #[test]
    fn safe_refits_build_the_first_update_whole_and_bound_the_refits() {
        let unset = RefitRule::default();
        assert_eq!(safe_rule(unset, false), unset);
        assert_eq!(safe_rule(unset, true), RefitRule { most: Some(SAFE_REFIT_MAX), first_whole: true });
        let given = RefitRule { most: Some(3), first_whole: false };
        assert_eq!(safe_rule(given, true), RefitRule { most: Some(3), first_whole: true });
        assert_eq!(safe_rule(given, false), given);
    }

    #[test]
    fn dynamic_builds_prefer_a_fast_build_and_keep_updates_only_when_refitted() {
        // ALLOW_UPDATE 1, ALLOW_COMPACTION 2, PREFER_FAST_TRACE 4, PREFER_FAST_BUILD 8.
        assert_eq!(dynamic_build_flags(0x1 | 0x2 | 0x4, false, 1), 0x2 | 0x8);
        assert_eq!(dynamic_build_flags(0x2 | 0x8, true, 1), 0x1 | 0x2 | 0x8);
        assert_eq!(dynamic_build_flags(0x1 | 0x8, false, 1), 0x8);
        assert_eq!(dynamic_build_flags(0x1 | 0x2 | 0x4, false, 2), 0x2);
        assert_eq!(dynamic_build_flags(0x2 | 0x8, true, 2), 0x1 | 0x2);
    }
}
