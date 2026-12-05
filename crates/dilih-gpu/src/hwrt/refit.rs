//! (`DILIH_HW_RT_REFIT=1`, off by default) A title BLAS update done as a DXR update in place
//! (source = destination = the structure's own buffer) in place of a whole build.
//!
//! Ported from larp (a VIctory fork), `crates/larp-gpu/src/rt.rs:3071-3074` and `:3212`
//! (an update is in place, `SourceAccelerationStructureData` the structure's own address) and
//! `:3097-3127` (update scratch from the host's prebuild), GPL-3.0-or-later. larp can update
//! every request as asked because the title's structure memory is larp's buffers; ours are
//! copies named by console address, so an update here is given only when it is one DXR allows
//! on the structure we built, else the request is built whole as before ([`check`], counted
//! by [`Why`] in a 5 s line):
//!
//! - the source is our BLAS at the same address (no update from another address), built with
//!   `ALLOW_UPDATE`, with update scratch from our own prebuild of the same inputs, the same
//!   flags (compaction aside) and the same geometry layout ([`super::GeomKey`]: count, kinds,
//!   flags, formats, vertex/index counts, transform present, the title's index buffer);
//! - no structure is shared by two console addresses (a copy): updating one would move both;
//! - the source's last build was recorded in a list already sent ([`Order`]): lists are
//!   recorded on several threads, and an update reads its source, so it may not go to the card
//!   ahead of the build it reads. On our one direct queue a list sent later runs after the
//!   traces of those sent before; in the list, the batch's UAV barrier orders the update
//!   after earlier traces and the wave's after it before later ones and the TLAS builds.
//!
//! What broke refits before (RV1b, LV1, HW8, HW9 picture; AO176 device hung) and what is
//! different here:
//! - DXR forbids an update that makes an active triangle inactive or back. Our position copy
//!   (`copy_vb`) makes a vertex not finite or past 1e5 NaN (inactive), so a skinned mesh with a
//!   vertex unwritten or stray at one frame flipped triangles between build and refit
//!   (undefined: drained sea, blocky glass, dark characters). larp copies no positions and
//!   makes none NaN. Here a structure that may be updated gets the copy with such a vertex put
//!   at the object's origin, never NaN ([`KEEP_ACTIVE`]), at its whole builds and its
//!   updates alike, so which triangles are active cannot change; positions decoded on the CPU
//!   (`sane_position`, NaN) are built whole ([`Why::Staged`]).
//! - A refit keeps the tree of the build it starts from; a first build that read vertices the
//!   skinning had not written yet swelled every later box (RV1b 11.0 fps against 13.9 built
//!   whole). Here the first update of a structure is built whole and at most
//!   [`MOST_IN_A_ROW`] updates follow (`DILIH_HW_RT_REFIT_MAX` when given).
//! - Before, an update whose structure was held twice got a new buffer and an update into it
//!   (a resource made per update); here such a request is built whole in its own buffer as
//!   without refits: no card memory grows with this switch.
//!
//! `=verify` (an update also built whole into a spare and compared) is not given: an update
//! keeps its source's size (`CURRENT_SIZE` / `COMPACTED_SIZE` do not change), and a whole
//! build's sizes follow its own splits, so the compare would neither catch a wrong update
//! (activity flips and swollen boxes keep the sizes) nor pass a right one; a trace compare
//! needs a ray-query pass (DXC, shader model 6.5) and a readback per structure checked, more
//! than the switch saves. The screenshots are the check.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION;

use super::{GeomKey, RefitRule};
use crate::host::HostList;

/// Updates in a row after the first update built whole, unless `DILIH_HW_RT_REFIT_MAX` says.
const MOST_IN_A_ROW: u32 = 16;

/// `copy_vb`'s mode bit: a position not finite or past 1e5 goes to the object's origin in
/// place of NaN.
pub(super) const KEEP_ACTIVE: u32 = 0x10;

/// `DILIH_HW_RT_REFIT=1` as given (the rule reads it; [`on`] is what the builds follow).
pub(super) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HW_RT_REFIT").is_some_and(|v| v == "1"))
}

/// In-place updates on: asked, not `DILIH_HW_RT_SAFE_REFIT` (its own refits), not
/// `DILIH_HW_RT_REFIT_MAX=0`.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked() && !super::keep::safe_refit() && super::blas_refit_enabled();
        if on && super::requested() {
            tracing::info!(
                "hardware RT: title BLAS updates done in place when DXR allows them on our structure, else built \
                 whole (DILIH_HW_RT_REFIT=1); first update whole, then at most {} in a row",
                super::refit_rule().most.unwrap_or(0)
            );
        }
        on
    })
}

/// The rule of [`RefitRule`] with in-place updates: the first update built whole, at most
/// [`MOST_IN_A_ROW`] in a row unless `DILIH_HW_RT_REFIT_MAX` was given.
pub(super) fn rule(given: RefitRule) -> RefitRule {
    RefitRule { most: Some(given.most.unwrap_or(MOST_IN_A_ROW)), first_whole: true }
}

/// Why an update request was built whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    /// No BLAS of ours at its address.
    NoSource,
    /// Its source is at another address (only updates in place are given).
    OtherAddress,
    /// The source was built without `ALLOW_UPDATE` or update scratch.
    NotUpdatable,
    /// Other build flags than the source's (compaction aside).
    Flags,
    /// Another geometry layout than the source's.
    Layout,
    /// Positions decoded on the CPU (made NaN there when not sane).
    Staged,
    /// The structure is held under two addresses (a copy).
    Shared,
    /// The source's last build is in a list not sent yet.
    Unsent,
    /// The first update of a structure, or its updates in a row used up ([`rule`]).
    Rule,
}

const WHYS: usize = 9;

/// What [`check`] knows of the source.
pub(super) struct Source<'a> {
    pub(super) blas: bool,
    pub(super) allow_update: bool,
    pub(super) update_scratch: u64,
    pub(super) base_flags: i32,
    pub(super) geom_keys: &'a [GeomKey],
    pub(super) shared: bool,
    pub(super) sent: bool,
}

/// What [`check`] knows of the request.
pub(super) struct Ask<'a> {
    pub(super) in_place: bool,
    pub(super) base_flags: i32,
    pub(super) geom_keys: &'a [GeomKey],
    pub(super) staged: bool,
}

/// Whether the request may be an update in place of `src`; `rule` (asked last) whether
/// [`RefitRule`] lets it.
pub(super) fn check(src: Option<&Source<'_>>, ask: &Ask<'_>, rule: impl FnOnce() -> bool) -> Result<(), Why> {
    let compact = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0;
    let src = src.filter(|s| s.blas).ok_or(Why::NoSource)?;
    let checks = [
        (ask.in_place, Why::OtherAddress),
        (src.allow_update && src.update_scratch > 0, Why::NotUpdatable),
        (ask.base_flags & !compact == src.base_flags & !compact, Why::Flags),
        (ask.geom_keys == src.geom_keys, Why::Layout),
        (!ask.staged, Why::Staged),
        (!src.shared, Why::Shared),
        (src.sent, Why::Unsent),
    ];
    if let Some(&(_, why)) = checks.iter().find(|(ok, _)| !ok) {
        return Err(why);
    }
    if rule() { Ok(()) } else { Err(Why::Rule) }
}

/// 0 updates done in place, then 1.. built whole by [`Why`]; taken by [`line`].
static COUNTS: [AtomicU64; WHYS + 1] = [const { AtomicU64::new(0) }; WHYS + 1];

pub(super) fn count(result: Result<(), Why>) {
    let i = match result {
        Ok(()) => 0,
        Err(why) => why as usize + 1,
    };
    COUNTS[i].fetch_add(1, Ordering::Relaxed);
}

/// When a structure's last build or update was recorded, and the newest of its lists sent.
pub(super) struct Order {
    recorded: AtomicU64,
    sent: AtomicU64,
}

impl Order {
    /// A structure not built yet: not sent.
    pub(super) fn new() -> Arc<Order> {
        Arc::new(Order { recorded: AtomicU64::new(1), sent: AtomicU64::new(0) })
    }

    /// Its last build or update is in a list already sent.
    pub(super) fn sent(&self) -> bool {
        self.sent.load(Ordering::Acquire) >= self.recorded.load(Ordering::Acquire)
    }

    /// A build or update of it recorded on `list`: sent when `list` is.
    pub(super) fn recorded(self: &Arc<Self>, list: &HostList) {
        static NEXT: AtomicU64 = AtomicU64::new(2);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        self.recorded.fetch_max(token, Ordering::Release);
        let order = self.clone();
        // (Run at every submission of the list: a second one changes nothing.)
        list.at_submit(move || {
            order.sent.fetch_max(token, Ordering::Release);
        });
    }
}

/// The 5 s line: updates in place, requests built whole by why, and `builds` whole builds
/// of the title's since the start (not updates).
pub(super) fn line(builds: u64) {
    if !on() {
        return;
    }
    static LAST_BUILDS: AtomicU64 = AtomicU64::new(0);
    let c: [u64; WHYS + 1] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let whole = builds.saturating_sub(LAST_BUILDS.swap(builds, Ordering::Relaxed));
    tracing::info!(
        "native RT in-place updates (DILIH_HW_RT_REFIT=1), last 5 s: {} updated in place, {} built whole \
         instead (first or in a row {}, no source {}, from another address {}, not updatable {}, flags {}, layout \
         {}, CPU-decoded positions {}, shared {}, source not sent yet {}); title builds (not updates) {whole}",
        c[0],
        c[1..].iter().sum::<u64>(),
        c[Why::Rule as usize + 1],
        c[Why::NoSource as usize + 1],
        c[Why::OtherAddress as usize + 1],
        c[Why::NotUpdatable as usize + 1],
        c[Why::Flags as usize + 1],
        c[Why::Layout as usize + 1],
        c[Why::Staged as usize + 1],
        c[Why::Shared as usize + 1],
        c[Why::Unsent as usize + 1],
    );
}

#[cfg(test)]
mod tests {
    use super::super::{GeomKey, RefitRule, SANITIZE_HLSL};
    use super::{Ask, MOST_IN_A_ROW, Order, Source, Why, check, rule};

    fn tri(vertex_count: u32) -> GeomKey {
        GeomKey::Triangles {
            flags: 1,
            has_transform: false,
            index_format: 42,
            vertex_format: 6,
            index_count: 300,
            vertex_count,
            index_buffer: 0x1000,
        }
    }

    const UPDATE: i32 = 0x1 | 0x4;

    fn source(keys: &[GeomKey]) -> Source<'_> {
        Source {
            blas: true,
            allow_update: true,
            update_scratch: 4096,
            base_flags: UPDATE | 0x2,
            geom_keys: keys,
            shared: false,
            sent: true,
        }
    }

    fn ask(keys: &[GeomKey]) -> Ask<'_> {
        Ask { in_place: true, base_flags: UPDATE, geom_keys: keys, staged: false }
    }

    #[test]
    fn an_update_in_place_of_the_same_layout_is_given() {
        let keys = [tri(100), tri(50)];
        assert_eq!(check(Some(&source(&keys)), &ask(&keys), || true), Ok(()), "compaction aside, same flags");
    }

    #[test]
    fn every_reason_falls_back_to_a_whole_build() {
        let keys = [tri(100)];
        let other = [tri(101)];
        let two = [tri(100), tri(100)];
        let s = || source(&keys);
        let a = || ask(&keys);
        let cases: [(Option<Source<'_>>, Ask<'_>, bool, Why); 12] = [
            (None, a(), true, Why::NoSource),
            (Some(Source { blas: false, ..s() }), a(), true, Why::NoSource),
            (Some(s()), Ask { in_place: false, ..a() }, true, Why::OtherAddress),
            (Some(Source { allow_update: false, ..s() }), a(), true, Why::NotUpdatable),
            (Some(Source { update_scratch: 0, ..s() }), a(), true, Why::NotUpdatable),
            (Some(s()), Ask { base_flags: UPDATE | 0x10, ..a() }, true, Why::Flags),
            (Some(s()), Ask { geom_keys: &other, ..a() }, true, Why::Layout),
            (Some(s()), Ask { geom_keys: &two, ..a() }, true, Why::Layout),
            (Some(s()), Ask { staged: true, ..a() }, true, Why::Staged),
            (Some(Source { shared: true, ..s() }), a(), true, Why::Shared),
            (Some(Source { sent: false, ..s() }), a(), true, Why::Unsent),
            (Some(s()), a(), false, Why::Rule),
        ];
        for (i, (src, ask, allowed, why)) in cases.into_iter().enumerate() {
            assert_eq!(check(src.as_ref(), &ask, || allowed), Err(why), "case {i}");
        }
    }

    #[test]
    fn the_rule_is_asked_only_when_everything_else_allows_the_update() {
        let keys = [tri(100)];
        let asked = std::cell::Cell::new(false);
        let s = Source { shared: true, ..source(&keys) };
        assert_eq!(
            check(Some(&s), &ask(&keys), || {
                asked.set(true);
                true
            }),
            Err(Why::Shared)
        );
        assert!(!asked.get(), "a refused request uses up nothing of the rule's count");
    }

    #[test]
    fn the_first_update_is_whole_and_the_updates_in_a_row_are_bounded() {
        assert_eq!(rule(RefitRule::default()), RefitRule { most: Some(MOST_IN_A_ROW), first_whole: true });
        assert_eq!(rule(RefitRule { most: Some(4), first_whole: false }), RefitRule { most: Some(4), first_whole: true });
    }

    #[test]
    fn a_structure_is_sent_only_once_its_last_build_is() {
        let o = Order::new();
        assert!(!o.sent(), "not built yet");
        o.recorded.store(5, std::sync::atomic::Ordering::Relaxed);
        o.sent.fetch_max(4, std::sync::atomic::Ordering::Relaxed);
        assert!(!o.sent(), "an older list sent");
        o.sent.fetch_max(5, std::sync::atomic::Ordering::Relaxed);
        assert!(o.sent());
        o.sent.fetch_max(5, std::sync::atomic::Ordering::Relaxed);
        assert!(o.sent(), "sent again (a list run twice)");
    }

    #[test]
    fn copy_vb_keeps_a_bad_vertex_active_when_asked_and_compiles() {
        assert!(SANITIZE_HLSL.contains("(mode & 16u) != 0 ? uint3(0u, 0u, 0u)"));
        assert_eq!(super::KEEP_ACTIVE, 16);
        let code = crate::host::compile(SANITIZE_HLSL, windows::core::s!("copy_vb"), windows::core::s!("cs_5_1"));
        assert!(code.is_ok_and(|c| !c.is_empty()), "copy_vb compiles");
    }
}
