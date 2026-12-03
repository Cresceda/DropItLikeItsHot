//! Ray flags a lifted query ([`super`]) takes beyond the ones the title's loop spells out
//! (task #67: the lifted ray passes' cost). Decided once per program, after the plan is
//! complete ([`tune_plan`]), from what the plan knows of each query: what leaves its loop,
//! what its non-opaque callback does, and its constant and dynamic flags.
//!
//! The exact ones (on by default; `=0` turns each off):
//!
//! * `DILIH_HW_RT_OCCLUSION`: a query whose loop gives nothing but "hit or not" (no ray T,
//!   barycentrics, facing or attribute read of its committed hit, no accumulator) and whose
//!   callback (if any) stores nothing takes `RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH`: the
//!   first committed hit answers what the closest would.
//! * `DILIH_HW_RT_TRIVIAL_CALLBACK`: a callback that stores nothing and carries no accumulator
//!   is replaced by the flag that does what it does: one that commits every candidate by
//!   `RAY_FLAG_FORCE_OPAQUE` (the hardware commits each closer triangle itself), one that
//!   commits none by `RAY_FLAG_CULL_NON_OPAQUE`. The candidate round trips go.
//! * `DILIH_HW_RT_SKIP_PROCEDURAL`: `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES` (the host
//!   structures' AABB geometry): the lifted loops never commit a procedural candidate (the
//!   callback runs for triangles only), so the hardware need not stop for one.
//!
//! The picture-changing one (off by default, for A/B):
//!
//! * `DILIH_HW_RT_FORCE_OPAQUE=1`: queries with a callback and no accumulator (alpha tests)
//!   trace with `RAY_FLAG_FORCE_OPAQUE`: alpha-tested geometry is solid to them. `=2`: every
//!   query with a callback, accumulating ones (translucency, water distance) too.
//!
//! Part of the translation: the shader cache keys every `DILIH_*` name in this crate.

use super::{
    AttrSource, CommitDecision, Fields, Inst, LiveOutKind, Plan, callback_sites, ray_flag,
};
use crate::ir::Program;

/// `RAY_FLAG_SKIP_TRIANGLES`.
const SKIP_TRIANGLES: u32 = 0x100;
/// `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES`.
const SKIP_PROCEDURAL: u32 = 0x200;
/// The opacity flags, of which a trace may carry one.
const OPACITY: u32 = ray_flag::FORCE_OPAQUE
    | ray_flag::FORCE_NON_OPAQUE
    | ray_flag::CULL_OPAQUE
    | ray_flag::CULL_NON_OPAQUE;

/// What a callback's commit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Commit {
    Always,
    Never,
    /// On a lane condition (an alpha test).
    Mask,
}

/// What [`tune`] needs to know of a query's callback.
#[derive(Debug, Clone, Copy)]
pub(super) struct Cb {
    pub commit: Commit,
    /// Whether a commit also ends the search.
    pub abort: bool,
    pub accumulators: usize,
    /// Whether it stores, exports or writes LDS ([`side_effect`]).
    pub side_effects: bool,
}

/// What [`tune`] needs to know of a query.
#[derive(Debug, Clone, Copy)]
pub(super) struct Facts {
    /// The constant flags the lifter found.
    pub flags: u32,
    /// Whether flags are also given at run time (`TraceRayInline`'s, OR-ed with these).
    pub dynamic: bool,
    pub callback: Option<Cb>,
    /// Whether only "hit or not" leaves the loop ([`hit_only`]).
    pub hit_only: bool,
}

/// The switches ([`Switches::from_env`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct Switches {
    pub occlusion: bool,
    pub trivial: bool,
    pub procedural: bool,
    /// `DILIH_HW_RT_FORCE_OPAQUE`: 0 off, 1 callbacks without accumulators, 2 every callback.
    pub force_opaque: u8,
}

/// The exact switches on, the picture-changing one off.
#[cfg(test)]
pub(super) const DEFAULTS: Switches = Switches {
    occlusion: true,
    trivial: true,
    procedural: true,
    force_opaque: 0,
};

impl Switches {
    pub(super) fn from_env() -> Self {
        static S: std::sync::OnceLock<Switches> = std::sync::OnceLock::new();
        *S.get_or_init(|| {
            // On unless `=0`.
            let on = |name: &str| std::env::var_os(name).is_none_or(|v| v != "0");
            Switches {
                occlusion: on("DILIH_HW_RT_OCCLUSION"),
                trivial: on("DILIH_HW_RT_TRIVIAL_CALLBACK"),
                procedural: on("DILIH_HW_RT_SKIP_PROCEDURAL"),
                force_opaque: match std::env::var("DILIH_HW_RT_FORCE_OPAQUE").as_deref() {
                    Ok("1") => 1,
                    Ok("2") => 2,
                    _ => 0,
                },
            }
        })
    }
}

/// A change of the run-time flags: where they share no bit with `unless`, `clear` taken out
/// and `set` put in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::emit::lower) struct DynRule {
    pub unless: u32,
    pub clear: u32,
    pub set: u32,
}

impl DynRule {
    /// The rule on `flags` (what the emitted code computes).
    #[cfg(test)]
    pub(super) fn apply(self, flags: u32) -> u32 {
        if flags & self.unless != 0 {
            flags
        } else {
            (flags & !self.clear) | self.set
        }
    }
}

/// What [`tune`] gives a query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Tuned {
    pub flags: u32,
    pub dyn_rules: Vec<DynRule>,
    pub why: Vec<&'static str>,
}

/// The flags of a query with `f`, under `s`.
pub(super) fn tune(f: &Facts, s: &Switches) -> Tuned {
    let mut t = Tuned {
        flags: f.flags,
        ..Tuned::default()
    };
    // A callback is dead where every candidate is forced opaque, or non-opaque ones culled.
    let mut cb = f
        .callback
        .filter(|_| f.flags & (ray_flag::FORCE_OPAQUE | ray_flag::CULL_NON_OPAQUE) == 0);

    // A callback that does what one flag does (exact).
    if s.trivial
        && !f.dynamic
        && let Some(c) = cb
        && c.accumulators == 0
        && !c.side_effects
    {
        let opacity = t.flags & OPACITY;
        match c.commit {
            // (a commit that ends the search while opaque hits do not: the first non-opaque
            // hit, not the closest; left as it is)
            Commit::Always
                if (opacity == 0 || opacity == ray_flag::FORCE_NON_OPAQUE)
                    && (!c.abort || t.flags & ray_flag::ACCEPT_FIRST_HIT_AND_END_SEARCH != 0) =>
            {
                t.flags = (t.flags & !OPACITY) | ray_flag::FORCE_OPAQUE;
                cb = None;
                t.why.push("callback commits every candidate: FORCE_OPAQUE");
            }
            Commit::Never if opacity == 0 => {
                t.flags |= ray_flag::CULL_NON_OPAQUE;
                cb = None;
                t.why.push("callback commits none: CULL_NON_OPAQUE");
            }
            _ => {}
        }
    }

    // `DILIH_HW_RT_FORCE_OPAQUE` (changes the picture).
    if s.force_opaque > 0
        && let Some(c) = cb
        && (c.accumulators == 0 || s.force_opaque >= 2)
        && t.flags & ray_flag::CULL_OPAQUE == 0
    {
        if f.dynamic {
            // (a run-time CULL_OPAQUE keeps its query as it was)
            t.flags &= !ray_flag::FORCE_NON_OPAQUE;
            t.dyn_rules.push(DynRule {
                unless: ray_flag::CULL_OPAQUE,
                clear: OPACITY,
                set: ray_flag::FORCE_OPAQUE,
            });
        } else {
            t.flags = (t.flags & !OPACITY) | ray_flag::FORCE_OPAQUE;
            cb = None;
        }
        t.why.push("DILIH_HW_RT_FORCE_OPAQUE");
    }

    // Occlusion: the first hit for "hit or not" (exact).
    if s.occlusion
        && f.hit_only
        && t.flags & ray_flag::ACCEPT_FIRST_HIT_AND_END_SEARCH == 0
        && cb.is_none_or(|c| c.accumulators == 0 && !c.side_effects)
    {
        t.flags |= ray_flag::ACCEPT_FIRST_HIT_AND_END_SEARCH;
        t.why
            .push("hit or not only: ACCEPT_FIRST_HIT_AND_END_SEARCH");
    }

    // No procedural candidates (exact: none is ever committed).
    if s.procedural && t.flags & (SKIP_TRIANGLES | SKIP_PROCEDURAL) == 0 {
        if f.dynamic {
            t.dyn_rules.push(DynRule {
                unless: SKIP_TRIANGLES,
                clear: 0,
                set: SKIP_PROCEDURAL,
            });
        } else {
            t.flags |= SKIP_PROCEDURAL;
        }
        t.why.push("SKIP_PROCEDURAL_PRIMITIVES");
    }
    t
}

/// Whether `inst`, in a callback, does more than compute: a store, an atomic, an export, a
/// message, or an LDS access beyond a read. Such a callback runs as often as the title's
/// walk would have it, so its query keeps its candidates.
pub(super) fn side_effect(inst: &Inst) -> bool {
    let name = inst.name();
    matches!(inst.fields, Fields::Exp { .. })
        || name.contains("store")
        || name.contains("atomic")
        || name.contains("sendmsg")
        || matches!(inst.fields, Fields::Flat { .. })
            && !(name.starts_with("global_load") || name.starts_with("flat_load"))
        || matches!(inst.fields, Fields::Ds { .. })
            && !(name.starts_with("ds_read")
                || name.starts_with("ds_swizzle")
                || name.contains("permute")
                || name == "ds_nop")
}

/// Whether only "hit or not" of query `qidx` leaves its loop: its live-outs are the hit
/// sentinel, the iteration counter's overflow and dead values, it has no accumulator, and no
/// read of its committed hit's attributes (alone or merged with other queries') remains.
pub(super) fn hit_only(plan: &Plan, qidx: usize) -> bool {
    let q = &plan.query_list[qidx];
    let committed_reads = plan.attr_loads.values().any(|al| {
        !al.candidate
            && match al.source {
                AttrSource::Single(i) => i == qidx,
                AttrSource::Merged(m) => plan
                    .merged_queries
                    .get(m)
                    .is_none_or(|mq| mq.queries.contains(&qidx)),
            }
    });
    !committed_reads
        && q.accumulators.is_empty()
        && q.live_outs.iter().all(|&(_, kind, _)| {
            matches!(
                kind,
                LiveOutKind::CommittedHitSentinel
                    | LiveOutKind::IterOverflowZero
                    | LiveOutKind::DeadZero
            )
        })
}

/// Tunes every query of `plan` ([`tune`]): their constant flags, and the run-time rules
/// ([`Plan::dyn_rules`]). `paired`: the program is lowered in the paired form (logged only).
pub(super) fn tune_plan(p: &Program, plan: &mut Plan, paired: bool, why: bool) {
    let s = Switches::from_env();
    for qidx in 0..plan.query_list.len() {
        let hit_only = hit_only(plan, qidx);
        let q = &plan.query_list[qidx];
        let callback = q.callback.as_ref().map(|cb| Cb {
            commit: match cb.commit_decision {
                CommitDecision::Always => Commit::Always,
                CommitDecision::Never => Commit::Never,
                CommitDecision::Mask { .. } => Commit::Mask,
            },
            abort: cb.abort_on_commit,
            accumulators: q.accumulators.len(),
            side_effects: callback_sites(p, cb)
                .into_iter()
                .any(|(b, i)| side_effect(&p.blocks[b].insts[i])),
        });
        let facts = Facts {
            flags: q.const_ray_flags,
            dynamic: q.dyn_ray_flags.is_some(),
            callback,
            hit_only,
        };
        let t = tune(&facts, &s);
        if why {
            let live: Vec<String> = q
                .live_outs
                .iter()
                .map(|&(_, kind, _)| format!("{kind:?}"))
                .collect();
            eprintln!(
                "HWRT-FLAGS Q{qidx}: {:#x} -> {:#x}{} cb={:?} live=[{}] paired={paired}: {}",
                facts.flags,
                t.flags,
                if facts.dynamic {
                    " (+ run-time flags)"
                } else {
                    ""
                },
                facts.callback,
                live.join(","),
                if t.why.is_empty() {
                    "as the title's".to_owned()
                } else {
                    t.why.join("; ")
                },
            );
        }
        plan.query_list[qidx].const_ray_flags = t.flags;
        if !t.dyn_rules.is_empty() {
            plan.dyn_rules.insert(qidx, t.dyn_rules);
        }
    }
}

impl super::Lower<'_> {
    /// The run-time flags of query `qidx` (`flags`, in block `c`) with its rules
    /// ([`Plan::dyn_rules`]) applied.
    pub(super) fn tuned_dyn_flags(
        &mut self,
        qidx: usize,
        c: usize,
        mut flags: super::V,
    ) -> super::V {
        let Some(rules) = self.rq.dyn_rules.get(&qidx).cloned() else {
            return flags;
        };
        for r in rules {
            let (unless, zero) = (self.s.m.i32(r.unless), self.s.m.i32(0));
            let shared = self.s.m.bin(c, super::Bin::And, flags, unless);
            let keep = self.s.m.cmp(c, super::pred::NE, shared, zero);
            let (kept, set) = (self.s.m.i32(!r.clear), self.s.m.i32(r.set));
            let cleared = self.s.m.bin(c, super::Bin::And, flags, kept);
            let changed = self.s.m.bin(c, super::Bin::Or, cleared, set);
            flags = self.s.m.select(c, keep, flags, changed);
        }
        flags
    }
}

#[cfg(test)]
mod tests {
    use super::super::ray_flag::{
        ACCEPT_FIRST_HIT_AND_END_SEARCH as FIRST, CULL_BACK_FACING_TRIANGLES as CULL_BACK,
        CULL_NON_OPAQUE, CULL_OPAQUE, FORCE_NON_OPAQUE, FORCE_OPAQUE,
    };
    use super::{
        Cb, Commit, DEFAULTS, DynRule, Facts, OPACITY, SKIP_PROCEDURAL, SKIP_TRIANGLES, Switches,
        tune,
    };

    const OFF: Switches = Switches {
        occlusion: false,
        trivial: false,
        procedural: false,
        force_opaque: 0,
    };

    fn facts(flags: u32, callback: Option<Cb>, hit_only: bool) -> Facts {
        Facts {
            flags,
            dynamic: false,
            callback,
            hit_only,
        }
    }

    fn cb(commit: Commit, accumulators: usize, side_effects: bool) -> Option<Cb> {
        Some(Cb {
            commit,
            abort: false,
            accumulators,
            side_effects,
        })
    }

    /// A trace carries at most one opacity flag, and not both skips (D3D12's rules).
    fn valid(flags: u32) -> bool {
        (flags & OPACITY).count_ones() <= 1
            && flags & (SKIP_TRIANGLES | SKIP_PROCEDURAL) != (SKIP_TRIANGLES | SKIP_PROCEDURAL)
    }

    #[test]
    fn switches_off_keep_the_title_s_flags() {
        for f in [
            facts(CULL_BACK | FORCE_OPAQUE, None, true),
            facts(0, cb(Commit::Always, 0, false), true),
            facts(FORCE_NON_OPAQUE, cb(Commit::Mask, 1, false), false),
        ] {
            let t = tune(&f, &OFF);
            assert_eq!(t.flags, f.flags);
            assert!(t.dyn_rules.is_empty() && t.why.is_empty());
        }
    }

    #[test]
    fn occlusion_rays_end_at_the_first_hit() {
        // opaque-only shadow ray: hit or not leaves the loop
        let t = tune(&facts(CULL_BACK | FORCE_OPAQUE, None, true), &DEFAULTS);
        assert_eq!(t.flags, CULL_BACK | FORCE_OPAQUE | FIRST | SKIP_PROCEDURAL);
        // alpha-tested shadow ray (a callback that only decides the commit)
        let t = tune(&facts(0, cb(Commit::Mask, 0, false), true), &DEFAULTS);
        assert_eq!(t.flags, FIRST | SKIP_PROCEDURAL);
        // the title's own any-hit flag: unchanged but for the skip
        let t = tune(&facts(FORCE_OPAQUE | FIRST, None, true), &DEFAULTS);
        assert_eq!(t.flags, FORCE_OPAQUE | FIRST | SKIP_PROCEDURAL);
    }

    #[test]
    fn closest_hit_rays_keep_their_search() {
        // the ray T (or an attribute) leaves the loop
        let t = tune(&facts(FORCE_OPAQUE, None, false), &DEFAULTS);
        assert_eq!(t.flags & FIRST, 0);
        // an accumulating callback (closest translucent distance)
        let t = tune(&facts(0, cb(Commit::Mask, 1, false), true), &DEFAULTS);
        assert_eq!(t.flags & FIRST, 0);
        // a callback that stores runs as often as the title's walk has it
        let t = tune(&facts(0, cb(Commit::Mask, 0, true), true), &DEFAULTS);
        assert_eq!(t.flags & FIRST, 0);
    }

    #[test]
    fn trivial_callbacks_become_flags() {
        let t = tune(
            &facts(CULL_BACK, cb(Commit::Always, 0, false), false),
            &DEFAULTS,
        );
        assert_eq!(t.flags, CULL_BACK | FORCE_OPAQUE | SKIP_PROCEDURAL);
        let t = tune(
            &facts(FORCE_NON_OPAQUE, cb(Commit::Always, 0, false), false),
            &DEFAULTS,
        );
        assert_eq!(t.flags, FORCE_OPAQUE | SKIP_PROCEDURAL);
        let t = tune(&facts(0, cb(Commit::Never, 0, false), false), &DEFAULTS);
        assert_eq!(t.flags, CULL_NON_OPAQUE | SKIP_PROCEDURAL);
        // every triangle non-opaque and none committed: left as it is
        let t = tune(
            &facts(FORCE_NON_OPAQUE, cb(Commit::Never, 0, false), false),
            &DEFAULTS,
        );
        assert_eq!(t.flags, FORCE_NON_OPAQUE | SKIP_PROCEDURAL);
        // accumulators, stores, an alpha test: the callback stays
        for c in [
            cb(Commit::Always, 1, false),
            cb(Commit::Always, 0, true),
            cb(Commit::Mask, 0, false),
        ] {
            assert_eq!(tune(&facts(0, c, false), &DEFAULTS).flags, SKIP_PROCEDURAL);
        }
        // a commit that ends the search (first non-opaque hit, closest opaque): stays
        let abort = Some(Cb {
            commit: Commit::Always,
            abort: true,
            accumulators: 0,
            side_effects: false,
        });
        assert_eq!(
            tune(&facts(0, abort, false), &DEFAULTS).flags,
            SKIP_PROCEDURAL
        );
        assert_eq!(
            tune(&facts(FIRST, abort, false), &DEFAULTS).flags,
            FIRST | FORCE_OPAQUE | SKIP_PROCEDURAL
        );
        // run-time flags may carry an opacity flag of their own: stays
        let f = Facts {
            flags: 0,
            dynamic: true,
            callback: cb(Commit::Always, 0, false),
            hit_only: false,
        };
        assert_eq!(tune(&f, &DEFAULTS).flags, 0);
    }

    #[test]
    fn forced_opaque_is_opt_in_and_scoped() {
        let s1 = Switches {
            force_opaque: 1,
            ..DEFAULTS
        };
        let s2 = Switches {
            force_opaque: 2,
            ..DEFAULTS
        };
        let alpha = facts(
            FORCE_NON_OPAQUE | CULL_BACK,
            cb(Commit::Mask, 0, false),
            false,
        );
        assert_eq!(tune(&alpha, &DEFAULTS).flags & FORCE_OPAQUE, 0);
        assert_eq!(
            tune(&alpha, &s1).flags,
            FORCE_OPAQUE | CULL_BACK | SKIP_PROCEDURAL
        );
        let water = facts(0, cb(Commit::Mask, 1, false), false);
        assert_eq!(tune(&water, &s1).flags & FORCE_OPAQUE, 0);
        assert_eq!(tune(&water, &s2).flags & FORCE_OPAQUE, FORCE_OPAQUE);
        // a query of non-opaque geometry only is left alone
        let only = facts(CULL_OPAQUE, cb(Commit::Mask, 0, false), false);
        assert_eq!(tune(&only, &s2).flags, CULL_OPAQUE | SKIP_PROCEDURAL);
        // forced opaque, then hit or not: the first hit too (the callback is gone)
        let shadow = facts(0, cb(Commit::Mask, 0, true), true);
        assert_eq!(
            tune(&shadow, &s1).flags,
            FORCE_OPAQUE | FIRST | SKIP_PROCEDURAL
        );
    }

    #[test]
    fn run_time_flags_get_rules() {
        let s1 = Switches {
            force_opaque: 1,
            ..DEFAULTS
        };
        let f = Facts {
            flags: CULL_BACK,
            dynamic: true,
            callback: cb(Commit::Mask, 0, false),
            hit_only: false,
        };
        let t = tune(&f, &s1);
        assert_eq!(t.flags, CULL_BACK);
        assert_eq!(t.dyn_rules.len(), 2);
        let run = |flags: u32| t.dyn_rules.iter().fold(flags, |acc, r| r.apply(acc));
        assert_eq!(run(0), FORCE_OPAQUE | SKIP_PROCEDURAL);
        assert_eq!(
            run(FORCE_NON_OPAQUE | FIRST),
            FORCE_OPAQUE | FIRST | SKIP_PROCEDURAL
        );
        // the title's run-time CULL_OPAQUE: kept, not forced
        assert_eq!(run(CULL_OPAQUE), CULL_OPAQUE | SKIP_PROCEDURAL);
        // a run-time SKIP_TRIANGLES: no SKIP_PROCEDURAL beside it
        let r = DynRule {
            unless: SKIP_TRIANGLES,
            clear: 0,
            set: SKIP_PROCEDURAL,
        };
        assert_eq!(r.apply(SKIP_TRIANGLES), SKIP_TRIANGLES);
    }

    #[test]
    fn every_outcome_is_a_valid_trace() {
        let commits = [Commit::Always, Commit::Never, Commit::Mask];
        let opacities = [
            0,
            FORCE_OPAQUE,
            FORCE_NON_OPAQUE,
            CULL_OPAQUE,
            CULL_NON_OPAQUE,
        ];
        for force_opaque in 0..=2 {
            let s = Switches {
                force_opaque,
                ..DEFAULTS
            };
            for &op in &opacities {
                for extra in [0, FIRST, CULL_BACK] {
                    for c in commits
                        .iter()
                        .map(|&k| cb(k, 0, false))
                        .chain([None, cb(Commit::Mask, 2, true)])
                    {
                        for hit_only in [false, true] {
                            for dynamic in [false, true] {
                                let f = Facts {
                                    flags: op | extra,
                                    dynamic,
                                    callback: c,
                                    hit_only,
                                };
                                let t = tune(&f, &s);
                                assert!(valid(t.flags), "{f:?} -> {:#x}", t.flags);
                                // (no run-time flags but 0 where the query has none)
                                let runs: &[u32] = if dynamic {
                                    &[0, FORCE_NON_OPAQUE, CULL_OPAQUE, FIRST]
                                } else {
                                    &[0]
                                };
                                for &run in runs {
                                    let flags = t.dyn_rules.iter().fold(run, |acc, r| r.apply(acc));
                                    // (OR-ed with the constant ones, as the hardware takes them)
                                    if valid(op | run) {
                                        assert!(
                                            valid(t.flags | flags),
                                            "{f:?} run {run:#x} -> {:#x}",
                                            t.flags | flags
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
