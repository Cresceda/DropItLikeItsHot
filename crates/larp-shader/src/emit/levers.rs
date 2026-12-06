//! Translation levers from DropItLikeItsHot (GPL-3.0-or-later; CREDITS.md), each off
//! unless its `LARP_*` switch is `1`. Every switch is in [`crate::SWITCHES`], so the
//! shader cache keys on it.
//!
//! - `LARP_MINMAX_NONZERO`: `max`/`min` of floats without the two-zeros test where one
//!   operand is a constant that is no zero. Exact.
//! - `LARP_BFE_NATIVE`: `v_bfe_*`/`s_bfe_*` as DXIL `Ibfe`/`Ubfe`. Exact.
//! - `LARP_COLOUR_GUARD`: a pixel program's float colour export with NaN made 0 and a
//!   magnitude past 64512 (the largest 10-bit float) held to it. Changes the picture
//!   where a program exports a NaN or an overflow.
//! - `LARP_BARRIER_UAV`: a group barrier fences UAVs only where a UAV write reaches it.

use std::collections::HashSet;

use super::{Attr, Bin, Fields, Inst, Lower, Program, V, pred};
use crate::emit::bitcode::Module;

fn switch(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

macro_rules! once {
    ($name:literal) => {{
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| switch($name))
    }};
}

/// Whether the maximum or minimum of `a` and `b` needs no two-zeros test
/// (`LARP_MINMAX_NONZERO=1`): one of them is a constant whose magnitude bits are not
/// all zero (a denormal or NaN counts), so the two are never both zeros.
pub(super) fn minmax_skips(m: &Module, a: V, b: V) -> bool {
    once!("LARP_MINMAX_NONZERO") && never_both_zero(m.float_k(a), m.float_k(b))
}

fn never_both_zero(a: Option<f32>, b: Option<f32>) -> bool {
    let nonzero = |k: Option<f32>| k.is_some_and(|k| k.to_bits() & 0x7FFF_FFFF != 0);
    nonzero(a) || nonzero(b)
}

pub(super) fn bfe_native_on() -> bool {
    once!("LARP_BFE_NATIVE")
}

fn colour_guard_on() -> bool {
    once!("LARP_COLOUR_GUARD")
}

fn barrier_uav_on() -> bool {
    once!("LARP_BARRIER_UAV")
}

/// The largest magnitude a guarded colour export keeps: the largest 10-bit float (the
/// blue of R11G11B10), below the largest 11-bit float (65024) and half (65504), so one
/// bound serves every float target. The console keeps an overflow at the format's
/// largest; the host makes it an infinity, which the title's temporal passes and
/// exposure turn into NaNs that spread.
const HDR_MAX: f32 = 64512.0;

/// What the guard makes of a colour's bits: NaN 0, a magnitude past [`HDR_MAX`] held to it.
fn guarded_bits(bits: u32) -> u32 {
    let abs = bits & 0x7FFF_FFFF;
    if abs > 0x7F80_0000 {
        0
    } else if abs > HDR_MAX.to_bits() {
        bits & 0x8000_0000 | HDR_MAX.to_bits()
    } else {
        bits
    }
}

impl Lower<'_> {
    /// [`Lower::bfe`] with DXIL's bit field extract: `[iu]bfe` takes width and offset
    /// mod 32, gives 0 for width 0 and `src >> offset` (arithmetic for `Ibfe`) where the
    /// field runs to or past bit 31, which is the hardware's rule. Only widths from 32 on
    /// differ (here every bit from the offset): the select takes the shift there.
    pub(super) fn bfe_native(&mut self, a: V, off: V, width: V, signed: bool) -> V {
        let c = self.cur;
        let (k31, k32) = (self.s.m.i32(31), self.s.m.i32(32));
        let off = self.s.m.bin(c, Bin::And, off, k31);
        let i32t = self.s.t.i32;
        let op = if signed { 51 } else { 52 };
        let field = self.s.op(c, "tertiary.i32", Attr::ReadNone, i32t, op, &[width, off, a]);
        let shifted = self.s.m.bin(c, if signed { Bin::AShr } else { Bin::LShr }, a, off);
        let full = self.s.m.cmp(c, pred::IUGE, width, k32);
        self.s.m.select(c, full, shifted, field)
    }

    /// `LARP_COLOUR_GUARD=1`: a float colour export as [`guarded_bits`] makes it; done on
    /// the bits, so a host compiler that takes floats as never NaN cannot fold it away.
    pub(super) fn colour_guard(&mut self, f: V) -> V {
        if !colour_guard_on() {
            return f;
        }
        if let Some(k) = self.s.m.float_k(f) {
            return self.s.m.f32(guarded_bits(k.to_bits()));
        }
        let c = self.cur;
        let bits = self.as_int(f);
        let mag = self.s.m.i32(0x7FFF_FFFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mag);
        let inf = self.s.m.i32(0x7F80_0000);
        let nan = self.s.m.cmp(c, pred::IUGT, abs, inf);
        // (Unsigned on the magnitude's bits: the order of non-negative floats; a NaN is
        // past it too, which the select after this one takes.)
        let bound = self.s.m.i32(HDR_MAX.to_bits());
        let over = self.s.m.cmp(c, pred::IUGT, abs, bound);
        let sign_bit = self.s.m.i32(0x8000_0000);
        let sign = self.s.m.bin(c, Bin::And, bits, sign_bit);
        let big = self.s.m.bin(c, Bin::Or, sign, bound);
        let zero = self.s.m.i32(0);
        let r = self.s.m.select(c, over, big, bits);
        let r = self.s.m.select(c, nan, zero, r);
        self.as_float(r)
    }
}

/// `LARP_BARRIER_UAV=1`: the `s_barrier`s of a program that writes UAVs (`writes`) that
/// keep the UAV fence, as `(block, instruction)`; `None`: every one (the switch off, or no
/// UAV writes: the old rule decides). On the console `s_barrier` follows the waits that
/// make earlier memory writes visible, so every barrier of a writing program got the fence
/// (a stall on device memory). One that no UAV write reaches without a fenced barrier
/// between (a groupshared reduction ahead of the one output store) orders nothing in
/// device memory. Barriers of `no_barrier` blocks are not emitted and clear nothing.
pub(super) fn uav_fences(p: &Program, writes: bool, no_barrier: &HashSet<usize>) -> Option<HashSet<(usize, usize)>> {
    (barrier_uav_on() && writes).then(|| needed(p, |b, _| !no_barrier.contains(&b)))
}

/// Whether `inst` can write or atomically change device memory.
fn is_uav_write(inst: &Inst) -> bool {
    let n = inst.name();
    match inst.fields {
        Fields::Image { .. } | Fields::Buffer { .. } | Fields::Smem { .. } => n.contains("store") || n.contains("atomic"),
        Fields::Flat { .. } => {
            (n.starts_with("global_") && !n.starts_with("global_load_"))
                || (n.starts_with("flat_") && (n.contains("store") || n.contains("atomic")))
        }
        _ => false,
    }
}

/// The emitted barriers that a UAV write reaches along some path without an emitted
/// barrier between.
fn needed(p: &Program, emitted: impl Fn(usize, usize) -> bool) -> HashSet<(usize, usize)> {
    let barrier = |b: usize, i: usize, inst: &Inst| {
        matches!(inst.fields, Fields::Sopp { .. }) && inst.name() == "s_barrier" && emitted(b, i)
    };
    // Whether a block ends with a write not fenced since.
    let walk = |b: usize, mut dirty: bool, mut at: Option<&mut HashSet<(usize, usize)>>| {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if is_uav_write(inst) {
                dirty = true;
            } else if barrier(b, i, inst) {
                if dirty && let Some(set) = at.as_deref_mut() {
                    set.insert((b, i));
                }
                dirty = false;
            }
        }
        dirty
    };
    let n = p.blocks.len();
    let mut dirty_in = vec![false; n];
    let mut changed = true;
    while changed {
        changed = false;
        for b in 0..n {
            if walk(b, dirty_in[b], None) {
                for s in p.blocks[b].exit.successors() {
                    if s < n && !dirty_in[s] {
                        dirty_in[s] = true;
                        changed = true;
                    }
                }
            }
        }
    }
    let mut out = HashSet::new();
    for b in 0..n {
        walk(b, dirty_in[b], Some(&mut out));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir;

    #[test]
    fn only_a_constant_off_zero_spares_the_minmax_test() {
        assert!(never_both_zero(Some(1.0), None));
        assert!(never_both_zero(None, Some(-0.5)));
        assert!(never_both_zero(Some(f32::from_bits(1)), None), "a denormal is no zero");
        assert!(never_both_zero(Some(f32::NAN), None));
        assert!(!never_both_zero(Some(0.0), None));
        assert!(!never_both_zero(Some(-0.0), Some(0.0)));
        assert!(!never_both_zero(None, None));
    }

    /// The hardware's bit field extract, as [`Lower::bfe`] writes it.
    fn hardware(a: u32, off: u32, width: u32, signed: bool) -> u32 {
        let off = off & 31;
        let shifted = if signed { ((a as i32) >> off) as u32 } else { a >> off };
        if width >= 32 {
            return shifted;
        }
        let r = shifted & ((1u32 << width) - 1);
        if !signed || width == 0 {
            return r;
        }
        (((r << (32 - width)) as i32) >> (32 - width)) as u32
    }

    /// DXIL `[iu]bfe` (the D3D11 rule) with [`Lower::bfe_native`]'s select for widths
    /// from 32 on.
    fn native(a: u32, off: u32, width: u32, signed: bool) -> u32 {
        let off = off & 31;
        let shifted = if signed { ((a as i32) >> off) as u32 } else { a >> off };
        if width >= 32 {
            return shifted;
        }
        let w = width & 31;
        if w == 0 {
            0
        } else if w + off < 32 {
            let left = 32 - w - off;
            if signed {
                (((a << left) as i32) >> (32 - w)) as u32
            } else {
                (a << left) >> (32 - w)
            }
        } else {
            shifted
        }
    }

    #[test]
    fn native_bit_fields_match_the_hardware() {
        for a in [0u32, 1, 0x8000_0000, 0xFFFF_FFFF, 0x1234_5678, 0xDEAD_BEEF, 0x7FFF_FFFF] {
            for off in [0u32, 1, 7, 15, 16, 31, 32, 33, 63] {
                for width in [0u32, 1, 5, 16, 17, 31, 32, 33, 64, 127] {
                    for signed in [false, true] {
                        assert_eq!(
                            native(a, off, width, signed),
                            hardware(a, off, width, signed),
                            "{a:#x} off {off} width {width} signed {signed}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_colour_export_is_held_to_what_every_float_target_keeps() {
        let colour = |x: f32| f32::from_bits(guarded_bits(x.to_bits()));
        assert_eq!(colour(1.5), 1.5);
        assert_eq!(colour(-2.0), -2.0);
        assert_eq!(colour(HDR_MAX), HDR_MAX);
        assert_eq!(colour(65500.0), HDR_MAX);
        assert_eq!(colour(f32::INFINITY), HDR_MAX);
        assert_eq!(colour(f32::NEG_INFINITY), -HDR_MAX);
        assert_eq!(colour(-1e30), -HDR_MAX);
        assert_eq!(guarded_bits(f32::NAN.to_bits()), 0);
        assert_eq!(guarded_bits(0xFFC0_0001), 0);
        assert_eq!(guarded_bits(0x8000_0000), 0x8000_0000, "-0 stays");
        assert_eq!(guarded_bits(1), 1, "denormals stay");
        // The largest 10-bit float, under the largest 11-bit float and half.
        assert_eq!(2f32.powi(15) * (1.0 + 31.0 / 32.0), HDR_MAX);
        assert!(HDR_MAX < 2f32.powi(15) * (1.0 + 63.0 / 64.0));
    }

    const S_BARRIER: u32 = 0xBF8A_0000;
    const S_ENDPGM: u32 = 0xBF81_0000;
    // `buffer_store_dword v0, off, s[0:3], 0`
    const STORE: [u32; 2] = [0xE070_0000, 0x8000_0000];

    fn build(words: &[u32]) -> Program {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        ir::build(&bytes, false, 4).expect("ir::build")
    }

    fn barriers(p: &Program) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                if inst.name() == "s_barrier" {
                    out.push((b, i));
                }
            }
        }
        out
    }

    #[test]
    fn uav_fence_only_after_a_write() {
        let mut w = vec![S_BARRIER];
        w.extend(STORE);
        w.extend([S_BARRIER, S_BARRIER, S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        let set = needed(&p, |_, _| true);
        assert_eq!(at.len(), 3);
        assert!(!set.contains(&at[0]));
        assert!(set.contains(&at[1]));
        assert!(!set.contains(&at[2]));
    }

    #[test]
    fn a_loop_carries_the_write_back_to_its_barrier() {
        // `s_mov_b32 s0, 0`, then a loop: barrier, store, branch back.
        let mut w = vec![0xBE80_0380, S_BARRIER];
        w.extend(STORE);
        w.extend([0xBF85_0000 | (-4i16 as u16 as u32), S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        assert!(needed(&p, |_, _| true).contains(&at[0]), "the back edge must fence");
    }

    #[test]
    fn a_barrier_left_out_clears_nothing() {
        let mut w = STORE.to_vec();
        w.extend([S_BARRIER, S_BARRIER, S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        let first = at[0];
        let set = needed(&p, |b, i| (b, i) != first);
        assert!(set.contains(&at[1]));
        assert!(!set.contains(&first));
    }

    /// Every DXBC container in the file `LARP_BOOK` names (a local shader book; nothing of
    /// it is kept) translated as on a 32-lane host and checked by `dxil.dll`: counts per
    /// outcome. Run once with the `LARP_*` switches unset and once with them `1`; the
    /// validated counts must match.
    #[test]
    #[ignore = "needs LARP_BOOK and dxil.dll"]
    fn the_book_validates_with_the_levers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let path = std::env::var_os("LARP_BOOK").expect("LARP_BOOK");
        let data = std::fs::read(path).expect("the book");
        let mut seen = HashSet::new();
        let containers: Vec<&[u8]> = (0..data.len().saturating_sub(4))
            .filter(|&at| &data[at..at + 4] == b"DXBC")
            .filter_map(|at| {
                let size = crate::Container::parse(&data[at..]).ok()?.size;
                Some(&data[at..at + size])
            })
            .filter(|c| seen.insert(*c))
            .collect();
        crate::emit::set_host_max_wave(32);
        let dll = crate::emit::validator::Validator::default_path();
        let [next, translated, valid, invalid] = std::array::from_fn::<_, 4, _>(|_| AtomicUsize::new(0));
        // (offset in the book, digest of the translation), for `LARP_BOOK_DIGESTS`
        let digests = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let mut v = crate::emit::validator::Validator::load(dll.as_deref()).expect("dxil.dll");
                    while let Some(c) = containers.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let Ok(mut shader) = crate::emit::translate(c) else { continue };
                        translated.fetch_add(1, Ordering::Relaxed);
                        let mut h = std::hash::DefaultHasher::new();
                        std::hash::Hash::hash(&shader.dxil, &mut h);
                        digests.lock().unwrap().push((c.as_ptr() as usize - data.as_ptr() as usize, std::hash::Hasher::finish(&h)));
                        match v.validate(&mut shader.dxil) {
                            Ok(()) => valid.fetch_add(1, Ordering::Relaxed),
                            Err(_) => invalid.fetch_add(1, Ordering::Relaxed),
                        };
                    }
                });
            }
        });
        // Digests to compare two runs by: the programs a switch changes.
        if let Some(out) = std::env::var_os("LARP_BOOK_DIGESTS") {
            let mut d = digests.into_inner().unwrap();
            d.sort_unstable();
            let text: String = d.iter().map(|(at, h)| format!("{at} {h:016x}\n")).collect();
            std::fs::write(out, text).expect("digests");
        }
        let switches: Vec<String> = crate::SWITCHES
            .iter()
            .filter_map(|n| std::env::var(n).ok().map(|v| format!("{n}={v}")))
            .collect();
        println!(
            "book: {} containers, {} translated, {} validated, {} invalid; switches {switches:?}",
            containers.len(),
            translated.into_inner(),
            valid.into_inner(),
            invalid.into_inner()
        );
    }

    #[test]
    fn off_or_no_writes_leaves_it_to_the_old_rule() {
        let p = build(&[S_BARRIER, S_ENDPGM]);
        assert!(uav_fences(&p, false, &HashSet::new()).is_none());
    }
}
