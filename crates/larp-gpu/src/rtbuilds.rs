//! The host's ray-tracing structure builds ([`crate::rt`]) by kind, said as an info line each
//! report (per frame: how many, their triangles or instances, the bytes they write), with the
//! card's time of each kind in `LARP_CARD_TIMES` runs (a zone a kind), and the build levers,
//! each off by default:
//!
//! - `LARP_RT_REFIT=1`: a full build of a bottom level the title asks for at a destination
//!   where a bottom level of the same [`shape`] stands, built with `ALLOW_UPDATE` and the same
//!   flags, is made an update (`PERFORM_UPDATE`) in place: the positions are read again, the
//!   tree is kept. At most [`REFITS_IN_A_ROW`] in a row before a full build again, so a tree
//!   refitted while its triangles move far does not stay loose.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::D3D12_RAYTRACING_GEOMETRY_DESC;

/// A build's kind, as counted and zoned.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Kind {
    /// A bottom level built in full, the title's flags without `ALLOW_UPDATE`.
    Bottom,
    /// A bottom level built in full with `ALLOW_UPDATE` (one the title refits later).
    BottomUpdatable,
    /// A bottom level updated (refitted).
    Update,
    /// A prebuilt structure built from its geometry ([`crate::rt::rehydrated`]).
    Rehydrate,
    Top,
}

impl Kind {
    pub(crate) fn of(top: bool, rehydrate: bool, updating: bool, flags: u32) -> Kind {
        match (top, rehydrate, updating) {
            (true, ..) => Kind::Top,
            (_, true, _) => Kind::Rehydrate,
            (_, _, true) => Kind::Update,
            _ if flags & ALLOW_UPDATE != 0 => Kind::BottomUpdatable,
            _ => Kind::Bottom,
        }
    }

    /// Its card zone's name.
    pub(crate) fn zone(self) -> &'static str {
        match self {
            Kind::Bottom => "layer: ray-tracing structure builds: bottom levels",
            Kind::BottomUpdatable => {
                "layer: ray-tracing structure builds: bottom levels with ALLOW_UPDATE"
            }
            Kind::Update => "layer: ray-tracing structure builds: bottom-level updates",
            Kind::Rehydrate => "layer: ray-tracing structure builds: rehydrates",
            Kind::Top => "layer: ray-tracing structure builds: top levels",
        }
    }
}

const ALLOW_UPDATE: u32 = 0x1;
const PREFER_FAST_TRACE: u32 = 0x4;
const PREFER_FAST_BUILD: u32 = 0x8;
const PERFORM_UPDATE: u32 = 0x20;

/// Full builds of one structure in a row made updates by `LARP_RT_REFIT`, the most.
pub(crate) const REFITS_IN_A_ROW: u32 = 16;

const KINDS: usize = 5;
/// Per kind: builds, triangles (instances for top levels), bytes of the result.
static K: [[AtomicU64; 3]; KINDS] = [const { [const { AtomicU64::new(0) }; 3] }; KINDS];
const X_FAST_TRACE: usize = 0;
const X_FAST_BUILD: usize = 1;
/// Full builds of a bottom level where one of the same shape stands; of them where it was
/// built with `ALLOW_UPDATE` and the same flags; of them made updates by `LARP_RT_REFIT`.
const X_SAME_SHAPE: usize = 2;
const X_REFITTABLE: usize = 3;
const X_REFITTED: usize = 4;
/// Top levels built with no bottom level built, updated, copied or ended since their last build.
const X_QUIET_TOPS: usize = 5;
static X: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Bumped at every change of a bottom level (a build, update, rehydrate, copy or end).
static BOTTOM_WORK: AtomicU64 = AtomicU64::new(0);
/// Per top level (its destination): [`BOTTOM_WORK`] at its last build.
static TOP_SEEN: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

pub(crate) fn bottom_changed() {
    BOTTOM_WORK.fetch_add(1, Ordering::Relaxed);
}

/// A build of `kind` recorded: `prims` triangles or instances, `bytes` of result, the title's
/// `flags`; a top level's destination `dest`.
pub(crate) fn counted(kind: Kind, prims: u64, bytes: u64, flags: u32, dest: u64) {
    let k = &K[kind as usize];
    k[0].fetch_add(1, Ordering::Relaxed);
    k[1].fetch_add(prims, Ordering::Relaxed);
    k[2].fetch_add(bytes, Ordering::Relaxed);
    if flags & PREFER_FAST_TRACE != 0 {
        X[X_FAST_TRACE].fetch_add(1, Ordering::Relaxed);
    }
    if flags & PREFER_FAST_BUILD != 0 {
        X[X_FAST_BUILD].fetch_add(1, Ordering::Relaxed);
    }
    if kind == Kind::Top {
        let now = BOTTOM_WORK.load(Ordering::Relaxed);
        let mut seen = TOP_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.get_or_insert_with(HashMap::new).insert(dest, now) == Some(now) {
            X[X_QUIET_TOPS].fetch_add(1, Ordering::Relaxed);
        }
    } else {
        bottom_changed();
    }
}

/// `LARP_RT_REFIT` (off by default). Said once.
pub(crate) fn refit_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_RT_REFIT").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "host ray tracing: LARP_RT_REFIT (a full bottom-level build of an unchanged shape made an update)");
        on
    })
}

/// A bottom level's shape: what an update must keep (D3D12: the same geometry count, types,
/// flags, formats, vertex and index counts, index buffers, transform or none). The vertex
/// buffers' addresses are left out (an update reads positions anew from wherever they are),
/// so are the transforms' (put in upload memory at each call). `decoded` are the packed index
/// buffers' sources (by geometry), whose decoded buffer is made at each call.
pub(crate) fn shape(
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    decoded: &[(usize, u64)],
) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    geometries.len().hash(&mut h);
    for (g, d) in geometries.iter().enumerate() {
        // SAFETY: the layer makes only triangle descriptions.
        let t = unsafe { d.Anonymous.Triangles };
        (
            d.Type.0,
            d.Flags.0,
            t.IndexFormat.0,
            t.VertexFormat.0,
            t.IndexCount,
            t.VertexCount,
        )
            .hash(&mut h);
        (
            t.IndexBuffer,
            t.Transform3x4 != 0,
            t.VertexBuffer.StrideInBytes,
        )
            .hash(&mut h);
        decoded
            .iter()
            .filter(|x| x.0 == g)
            .for_each(|x| x.1.hash(&mut h));
    }
    h.finish() | 1
}

/// A full bottom-level build at a destination where `standing` (its shape, flags without
/// `PERFORM_UPDATE`, full builds made updates in a row) stands: whether to make it an update,
/// under `refit` (`LARP_RT_REFIT`). Counts the candidates.
pub(crate) fn refit(
    refit: bool,
    shape: u64,
    flags: u32,
    standing: Option<(u64, u32, u32)>,
) -> bool {
    let Some((_, had_flags, in_a_row)) = standing.filter(|s| s.0 == shape && shape != 0) else {
        return false;
    };
    X[X_SAME_SHAPE].fetch_add(1, Ordering::Relaxed);
    if had_flags & ALLOW_UPDATE == 0 || had_flags & !PERFORM_UPDATE != flags & !PERFORM_UPDATE {
        return false;
    }
    X[X_REFITTABLE].fetch_add(1, Ordering::Relaxed);
    if !refit || in_a_row >= REFITS_IN_A_ROW {
        return false;
    }
    X[X_REFITTED].fetch_add(1, Ordering::Relaxed);
    true
}

/// The info line, per frame over `frames`.
pub(crate) fn report(frames: f64) {
    let k: Vec<[u64; 3]> = K
        .iter()
        .map(|k| [0, 1, 2].map(|i| k[i].swap(0, Ordering::Relaxed)))
        .collect();
    let x: Vec<u64> = X.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    if k.iter().all(|k| k[0] == 0) {
        return;
    }
    let per = |n: u64| n as f64 / frames.max(1.0);
    let kind = |i: Kind| {
        let k = k[i as usize];
        format!(
            "{:.2} ({:.0} prims, {:.2} MB)",
            per(k[0]),
            per(k[1]),
            per(k[2]) / (1 << 20) as f64
        )
    };
    tracing::info!(
        "host ray-tracing builds per frame: top levels {} (prims: instances), bottom levels in full {}, with ALLOW_UPDATE {}, \
         updates {}, rehydrates {}; the title's flags PREFER_FAST_TRACE {:.2}, PREFER_FAST_BUILD {:.2}; full bottom builds of \
         an unchanged shape {:.2}, of them refittable {:.2}, made updates (LARP_RT_REFIT) {:.2}; top levels with no bottom \
         level changed since their last build {:.2}",
        kind(Kind::Top),
        kind(Kind::Bottom),
        kind(Kind::BottomUpdatable),
        kind(Kind::Update),
        kind(Kind::Rehydrate),
        per(x[X_FAST_TRACE]),
        per(x[X_FAST_BUILD]),
        per(x[X_SAME_SHAPE]),
        per(x[X_REFITTABLE]),
        per(x[X_REFITTED]),
        per(x[X_QUIET_TOPS]),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;

    fn tri(indices: u32, ib: u64, vb: u64) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        let mut d = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            ..Default::default()
        };
        // SAFETY: the union's triangle member, plain data.
        unsafe {
            let t = &mut d.Anonymous.Triangles;
            t.IndexCount = indices;
            t.VertexCount = 100;
            t.IndexBuffer = ib;
            t.VertexBuffer.StartAddress = vb;
            t.VertexBuffer.StrideInBytes = 12;
        }
        d
    }

    #[test]
    fn shape_ignores_vertex_address_only() {
        let a = shape(&[tri(30, 0x1000, 0x2000)], &[]);
        assert_eq!(a, shape(&[tri(30, 0x1000, 0x9000)], &[]));
        assert_ne!(a, shape(&[tri(33, 0x1000, 0x2000)], &[]));
        assert_ne!(a, shape(&[tri(30, 0x1100, 0x2000)], &[]));
        assert_ne!(
            a,
            shape(&[tri(30, 0x1000, 0x2000), tri(30, 0x1000, 0x2000)], &[])
        );
        assert_ne!(
            shape(&[tri(30, 0, 0)], &[(0, 0x10)]),
            shape(&[tri(30, 0, 0)], &[(0, 0x20)])
        );
    }

    #[test]
    fn refit_needs_same_shape_flags_and_allow_update() {
        let s = 0x51;
        assert!(refit(true, s, 0x1, Some((s, 0x1, 0))));
        assert!(refit(true, s, 0x1, Some((s, 0x21, 3))));
        assert!(!refit(false, s, 0x1, Some((s, 0x1, 0))));
        assert!(!refit(true, s, 0x1, None));
        assert!(!refit(true, s, 0x1, Some((0x53, 0x1, 0))));
        assert!(!refit(true, s, 0x0, Some((s, 0x0, 0))));
        assert!(!refit(true, s, 0x5, Some((s, 0x1, 0))));
        assert!(!refit(true, s, 0x1, Some((s, 0x1, REFITS_IN_A_ROW))));
    }
}
