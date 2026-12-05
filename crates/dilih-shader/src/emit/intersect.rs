//! The console's ray-tracing node test, `image_bvh_intersect_ray` and
//! `image_bvh64_intersect_ray`, as inline DXIL: the host has no instruction
//! that tests one ray against one node of the title's own structures.
//!
//! [`crate::bvh`] says what the instruction computes and is the reference:
//! the code made here does the same float operations in the same order
//! (DXIL float operations carry no fast-math flags, so the host may not
//! reorder or fuse them), and the tests in `intersect_tests.rs` run it on
//! the card against the reference.
//!
//! The title's nodes are in title memory, named by address: they are read
//! through the host's copies of title memory ([`Lower::memory`]), one look
//! in its directory per node (two for a 128-byte box node).
//!
//! Shape of the code, under the instruction's lane guard:
//!
//! ```text
//! kind = pointer & 7
//! box (4, 5):  4 child pointers; 24 box floats (kind 5) or 24 halves widened (kind 4);
//!              four slab tests; the sorting network
//! triangle (0-3): the id dword, three vertices at the bytes it names; the watertight test
//! other (6, 7): a triangle miss
//! ```
//!
//! Each lane reads only the dwords its node's kind needs: 28 for a 32-bit
//! box node, 16 for a 16-bit one, 10 for a triangle.

use super::{Attr, Bin, Cast, Fields, Inst, Lower, Operand, Reg, RootType, Term, V, Why, flags, pred};
use crate::bvh;
use crate::resource::BvhNodes;

/// Ray-tracing node tests translated with the second half of a 128-byte box node
/// read through the first half's directory entry (`DILIH_BVH_PAGE_REUSE=1`).
pub static PAGES_REUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// The tests' stand-in for title memory ([`Lower::bvh_memory`]): a
    /// heap slot holding a raw buffer, and the title address of its first
    /// byte. (The card tests have no host to keep copies of title memory
    /// and their directory.)
    pub(in crate::emit) static TEST_MEMORY: std::cell::Cell<Option<(u32, u64)>> =
        const { std::cell::Cell::new(None) };
}

/// Where the instruction's node is.
#[derive(Clone, Copy)]
enum NodeAt {
    /// At this byte of a raw buffer of the host.
    Buffer { handle: V, byte: V },
    /// In title memory: the raw view of the host copy holding the node's first
    /// 64 bytes and the node's byte in it ([`Lower::bvh_memory`]), the node's
    /// address, for the second half of a 128-byte node, and whether there is a
    /// copy. `slot`: the heap slot of the view, for [`super::bvh_page_reuse`].
    Memory { handle: V, byte: V, low: V, high: V, mapped: V, slot: V },
}

/// The ray operands, as floats.
struct Ray {
    extent: V,
    origin: [V; 3],
    direction: [V; 3],
    inverse: [V; 3],
}

impl<'a> Lower<'a> {
    /// `image_bvh_intersect_ray` and `image_bvh64_intersect_ray`.
    pub(super) fn bvh(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Image {
            data,
            addr,
            rsrc,
            dmask,
            a16,
            d16,
            tfe,
            lwe,
            unorm,
            dim,
            cache,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        if *a16 || *d16 || *tfe || *lwe || *dmask != 0xf {
            return Err("a ray-tracing node test with 16-bit operands or a partial result");
        }
        let wide = inst.name() == "image_bvh64_intersect_ray";
        // Operand VGPRs in order: the node pointer (two dwords in the
        // 64-bit form), the ray's extent, origin, direction and inverse
        // direction.
        let mut regs = Vec::new();
        for a in addr {
            if let Operand::Vector { reg, dwords } = *a {
                regs.extend((0..dwords).map(|k| reg + k));
            }
        }
        if regs.len() != if wide { 12 } else { 11 } {
            return Err("a ray-tracing node test's operands");
        }
        let Operand::Vector { reg: dst, .. } = *data else {
            return Err("a ray-tracing node test's result");
        };
        // (#127, `DILIH_DXR_SPLICE`) A whole traversal spliced in (`unorm` clear, which the
        // console's node test never has): one hardware ray query, below.
        if !*unorm {
            let guard = self.guard(b, i)?;
            // The title top level the walk was over: its descriptor's base words 0 and 1 as data
            // in the last two operands (where the inverse direction goes; a descriptor's words
            // are not read as data from its SGPRs: the translation refuses that).
            let n = regs.len();
            let mut base = [None, None];
            for (k, w) in base.iter_mut().enumerate() {
                let v = inst.read(Reg::V(regs[n - 2 + k])).ok_or("an unread operand")?;
                *w = Some(self.i32_of(v)?);
            }
            let (Some(base_lo), Some(base_hi)) = (base[0], base[1]) else { unreachable!() };
            self.spliced_base = Some((base_lo, base_hi));
            let mut f = Vec::with_capacity(10);
            // After the node pointer (two dwords in the 64-bit form).
            for &r in &regs[1 + usize::from(wide)..] {
                let v = inst.read(Reg::V(r)).ok_or("an unread operand")?;
                let v = self.i32_of(v)?;
                f.push(self.as_float(v));
            }
            if *dim >= 3 {
                let mut ptr = Vec::with_capacity(2);
                for &r in &regs[..2] {
                    let v = inst.read(Reg::V(r)).ok_or("an unread operand")?;
                    ptr.push(self.i32_of(v)?);
                }
                return self.bvh_spliced_material(inst, dst, &f, (ptr[0], ptr[1]), guard, *dim, cache.glc);
            }
            if *dim == 0 && cache.glc {
                return self.bvh_spliced_backface(inst, dst, &f, guard);
            }
            if *dim == 1 && cache.glc {
                // Its first operand: the walk's ray mask (instances whose mask byte shares no bit
                // with it are skipped, as the title's walk skips them).
                let mask = inst.read(Reg::V(regs[0])).ok_or("an unread operand")?;
                let mask = self.i32_of(mask)?;
                return self.bvh_spliced_begin(inst, dst, &f, guard, mask);
            }
            if *dim == 2 && cache.glc {
                return self.bvh_spliced_next(inst, dst, guard);
            }
            // (#127, laser) Mode 0 with slc: the nearest hit, not the first found.
            let nearest = *dim == 0 && cache.slc;
            return self.bvh_spliced_trace(inst, dst, &f, guard, *dim, nearest);
        }
        let site = (b, i);
        let nodes = self
            .x
            .res
            .bvh
            .iter()
            .find(|n| n.0 == site)
            .map(|n| n.1)
            .ok_or("an untracked ray-tracing structure")?;
        let (sort, barycentrics) = match nodes {
            BvhNodes::Resource => (true, true),
            BvhNodes::Memory { word1, word3 } => (
                word1 & bvh::BOX_SORT != 0,
                word3 & bvh::RETURN_BARYCENTRICS != 0,
            ),
        };
        if !barycentrics {
            // Mode 0 returns a triangle id and a hit status in the last two
            // dwords; no program of the title asks for it.
            return Err("a ray-tracing structure that returns triangle ids");
        }
        let guard = self.guard(b, i)?;
        // An empty structure (the host says so): no node is read, and the answer is that of
        // an empty one (below). With the HLE builder the title's structures are never
        // written: a walk left unlifted always takes the empty answer.
        let empty = if crate::emit::hw_rt() {
            Some(self.s.m.bool(true))
        } else {
            crate::emit::probe_rays().then(|| {
                let flag = self.host_word(RootType::Other(crate::emit::USER_BVH_EMPTY), 0, 0);
                let zero = self.s.m.i32(0);
                self.s.m.cmp(self.cur, pred::NE, flag, zero)
            })
        };
        let whole_guard = guard;
        // (`DILIH_RT_INJECT`) A walk the host's ray query drives ([`super::rayquery`]): the lanes
        // in its `EMULATE` mode test the node; the others take the query's answer or a miss, below.
        let hw = if wide { self.hwrt_test_state(b, i) } else { self.hwrt_wave_test_state(b, i) };
        let guard = match hw {
            Some((mode, _, _)) => {
                let c = self.cur;
                let emulate = self.s.m.i32(super::rayquery::EMULATE);
                let emulate = self.s.m.cmp(c, pred::EQ, mode, emulate);
                Some(match guard {
                    Some(g) => self.s.m.bin(c, Bin::And, g, emulate),
                    None => emulate,
                })
            }
            None => guard,
        };
        let guard = match (empty, guard) {
            (Some(e), g) => {
                let t = self.s.m.bool(true);
                let not_empty = self.s.m.bin(self.cur, Bin::Xor, e, t);
                Some(match g {
                    Some(g) => self.s.m.bin(self.cur, Bin::And, g, not_empty),
                    None => not_empty,
                })
            }
            (None, g) => g,
        };
        let mut x = Vec::with_capacity(regs.len());
        for &r in &regs {
            let v = inst.read(Reg::V(r)).ok_or("an unread operand")?;
            x.push(self.i32_of(v)?);
        }
        let pointer = x[0];
        let pointer_high = wide.then(|| x[1]);
        let f: Vec<V> = x[1 + usize::from(wide)..]
            .iter()
            .map(|&v| self.as_float(v))
            .collect();
        let ray = Ray {
            extent: f[0],
            origin: [f[1], f[2], f[3]],
            direction: [f[4], f[5], f[6]],
            inverse: [f[7], f[8], f[9]],
        };
        let c = self.cur;
        let at = match nodes {
            BvhNodes::Resource => {
                let src = self
                    .descriptors
                    .get(&(site, false))
                    .copied()
                    .ok_or("an untracked ray-tracing structure")?;
                self.placed_scope += 1;
                let handle = self.handle(site, src, false, (11, 0));
                self.placed_scope -= 1;
                let handle = handle?;
                // (pointer >> 3) << 6 from the buffer's start.
                let (kind_bits, k3) = (self.s.m.i32(!7), self.s.m.i32(3));
                let byte = self.s.m.bin(c, Bin::And, pointer, kind_bits);
                let byte = self.s.m.bin(c, Bin::Shl, byte, k3);
                // (`DILIH_PLACED_OFFSET`) A table's view: the node at the host's offset; one
                // that begins outside the title's view reads past every view (zeros).
                let byte = match self.placed(handle) {
                    Some(p) => self.placed_store_at(p, byte),
                    None => byte,
                };
                NodeAt::Buffer { handle, byte }
            }
            BvhNodes::Memory { .. } => {
                let Operand::Scalar { code, .. } = *rsrc else {
                    return Err("a ray-tracing structure descriptor not in SGPRs");
                };
                let mut words = [pointer; 2];
                for (k, w) in words.iter_mut().enumerate() {
                    let v = inst
                        .read(Reg::S(code + k as u8))
                        .ok_or("an unread operand")?;
                    *w = self.i32_of(v)?;
                }
                let (low, high) = self.bvh_address(words[0], words[1], pointer, pointer_high);
                // One look for the node's copy, before the branches: a
                // node is 64 bytes on 64, so its first half lies in one
                // 64 KiB page whatever its kind.
                let (handle, byte, mapped, slot) = self.bvh_memory(low, high, guard);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                    slot,
                }
            }
        };
        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(guard);
        let head = self.cur;
        let (k4, k6, k7) = (self.s.m.i32(4), self.s.m.i32(6), self.s.m.i32(7));
        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_triangle = self.s.m.cmp(head, pred::IULT, kind, k4);
        if crate::emit::bvh_walk() && self.s.threads.is_some() {
            self.bvh_walk_count(is_box, is_triangle);
        }
        let (box_block, leaf_block) = (self.s.m.new_block(), self.s.m.new_block());
        let (triangle_block, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s
            .m
            .terminate(head, Term::CondBr(is_box, box_block, leaf_block));
        self.s
            .m
            .terminate(leaf_block, Term::CondBr(is_triangle, triangle_block, join));
        self.cur = box_block;
        let boxes = self.bvh_boxes(at, kind, &ray, sort);
        let box_end = self.cur;
        self.s.m.terminate(box_end, Term::Br(join));
        self.cur = triangle_block;
        let triangle = self.bvh_triangle(at, kind, &ray);
        let triangle_end = self.cur;
        self.s.m.terminate(triangle_end, Term::Br(join));
        self.cur = join;
        // Kinds 6 and 7 (an instance, a procedural primitive): not known
        // what the console returns; the title's programs do not read it.
        let other = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let i32t = self.s.t.i32;
        let mut results = Vec::with_capacity(4);
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(
                phi,
                vec![
                    (boxes[k], box_end),
                    (triangle[k], triangle_end),
                    (other[k], leaf_block),
                ],
            );
            results.push((phi, zero));
        }
        let mut results = self.end_guarded(gate, &results);
        if let Some(e) = empty {
            // A box node of an empty structure has no children; anything else
            // is missed.
            let c = self.cur;
            let (k7, k6, k4) = (self.s.m.i32(7), self.s.m.i32(6), self.s.m.i32(4));
            let kind = self.s.m.bin(c, Bin::And, pointer, k7);
            let pair = self.s.m.bin(c, Bin::And, kind, k6);
            let is_box = self.s.m.cmp(c, pred::EQ, pair, k4);
            // (`DILIH_SHADOW_RAYS_BLOCKED`) A shadow program's rays: blocked, as built structures
            // would have them in the shade (`shadow_rays`): a box enters one child, a triangle is
            // hit just short of the ray's end, the other kinds are missed.
            let blocked = crate::emit::shadow_rays::here().then(|| {
                let is_triangle = self.s.m.cmp(c, pred::IULT, kind, k4);
                let at = self.s.m.f32(crate::emit::shadow_rays::OCCLUDER_AT.to_bits());
                let t = self.s.m.bin(c, Bin::Mul, ray.extent, at);
                let far = self.s.m.f32(1e38f32.to_bits());
                let near = self.s.m.cmp(c, pred::OLT, t, far);
                let t = self.s.m.select(c, near, t, far);
                let t = self.as_int(t);
                let [u, v, w] = [1.0f32, 0.25, 0.25].map(|f| self.s.m.i32(f.to_bits()));
                (is_triangle, self.s.m.i32(crate::emit::shadow_rays::OCCLUDER), [t, u, v, w])
            });
            for (k, r) in results.iter_mut().enumerate() {
                let none = self.s.m.i32(bvh::NONE);
                let miss = self.s.m.i32(bvh::MISS[k].to_bits());
                let answer = match blocked {
                    Some((is_triangle, child, hit)) => {
                        let leaf = self.s.m.select(c, is_triangle, hit[k], miss);
                        let first = if k == 0 { child } else { none };
                        self.s.m.select(c, is_box, first, leaf)
                    }
                    None => self.s.m.select(c, is_box, none, miss),
                };
                *r = self.s.m.select(c, e, answer, *r);
            }
        }
        if let Some((mode, step, query)) = hw {
            // `HW`: the candidate's answer; `MISS`: a box with no child, anything else the
            // triangle miss, so the title's walk ends by itself.
            let answer = self.hwrt_answer(mode, step, query, (b, i));
            let c = self.cur;
            let (k4, k6) = (self.s.m.i32(4), self.s.m.i32(6));
            let pair = self.s.m.bin(c, Bin::And, pointer, k6);
            let is_box = self.s.m.cmp(c, pred::EQ, pair, k4);
            let (hw_mode, miss_mode) = (self.s.m.i32(super::rayquery::HW), self.s.m.i32(super::rayquery::MISS));
            let is_hw = self.s.m.cmp(c, pred::EQ, mode, hw_mode);
            let is_miss = self.s.m.cmp(c, pred::EQ, mode, miss_mode);
            let none = self.s.m.i32(bvh::NONE);
            for (k, miss) in bvh::MISS.into_iter().enumerate() {
                let miss = self.s.m.i32(miss.to_bits());
                let miss = self.s.m.select(c, is_box, none, miss);
                let r = self.s.m.select(c, is_miss, miss, results[k]);
                results[k] = self.s.m.select(c, is_hw, answer[k], r);
            }
        }
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, whole_guard);
        }
        Ok(())
    }

    /// This thread's node test counted in its dword of the [`crate::emit::SLOT_WALK`] buffer: 1
    /// for a box node, 0x10000 for a triangle. (#127, `DILIH_DXR_SPLICE`) A traversal spliced
    /// into a title's program ([`crate::native::dxr_splice`]): its node test, marked by `unorm`
    /// clear, stands for the whole walk. `f`: the operands after the node pointer, as floats:
    /// the ray's extent (its largest distance), origin, direction, then its smallest distance
    /// (where the inverse direction's first dword was). One ray query against the host's top
    /// level (root SRV [`SLOT_DXR_TLAS`](crate::emit::SLOT_DXR_TLAS)) that takes the first
    /// triangle hit (a shadow's question). The instruction's `dim` (which the node test does not
    /// read) says what the four result dwords are:
    /// - 0: a hit (1, else 0), its distance (the extent for none), 0, 0;
    /// - 1: a hit, its distance, the hit object's index as the title's programs make it (the
    ///   instance's contribution, low 24 bits, plus its triangle's node dword at byte 48 shifted
    ///   down 8, from [`SLOT_DXR_TRIS`](crate::emit::SLOT_DXR_TRIS)), the instance's index;
    /// - 2: the triangle's primitive index, its barycentrics, a hit.
    ///
    /// Modes 1 and 2 need the host's top level of the same frame (instance ids naming each
    /// bottom level's triangles there); every value but the hit is 0 for none.
    ///
    /// `nearest` (mode 0 with `slc`, the laser lights' walk): the nearest hit and its distance
    /// rather than the first found (where a beam stops, not whether anything is in its way).
    fn bvh_spliced_trace(&mut self, inst: &Inst, dst: u8, f: &[V], guard: Option<V>, mode: u8, nearest: bool) -> Result<(), Why> {
        if mode > 2 {
            return Err("a spliced trace of an unknown mode");
        }
        // (A mode 3 before it left what it had for markers 4 and 5 only.)
        self.spliced_more = None;
        let &[extent, ox, oy, oz, dx, dy, dz, tmin, ..] = f else {
            return Err("a spliced trace's operands");
        };
        let zero = self.s.m.i32(0);
        // (Before the guarded part: the value lanes outside it keep.)
        let extent_bits = self.as_int(extent);
        let guard = self.spliced_ready(guard);
        let gate = self.begin_guarded(guard);
        let (i32t, i1t, void) = (self.s.t.i32, self.s.t.i1, self.s.t.void);
        let c = self.cur;
        // RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES (the
        // nearest: the latter alone, every candidate committed and the nearest kept).
        let flags = self.s.m.i32(if nearest { 0x200 } else { 0x204 });
        let query = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let (none, mask) = (self.s.m.i32(0), self.s.m.i32(0xFF));
        let ray = [none, mask, ox, oy, oz, tmin, dx, dy, dz, extent];
        let head = self.spliced_start(query, ray);
        // A non-opaque instance's triangles come as candidates: they block too.
        let (body, done) = (self.s.m.new_block(), self.s.m.new_block());
        let more = self.s.op(head, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[query]);
        self.s.m.terminate(head, Term::CondBr(more, body, done));
        self.s.op(body, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[query]);
        self.s.m.terminate(body, Term::Br(head));
        self.cur = done;
        let status = self.s.op(done, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[query]);
        let one = self.s.m.i32(1);
        let hit = self.s.m.cmp(done, pred::EQ, status, one);
        let answer = self.s.m.select(done, hit, one, zero);
        // RayQuery_CommittedRayT: the hit's distance, in the ray's (unnormalised) direction's units.
        let f32t = self.s.t.f32;
        let t = self.s.op(done, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[query]);
        let t = self.s.m.select(done, hit, t, extent);
        let t = self.as_int(t);
        let inside: [V; 4] = match mode {
            0 => [answer, t, zero, zero],
            _ => {
                // The hit's instance and triangle (meaningless for none: 0 then).
                let scalar = |l: &mut Self, op: u32| l.s.op(done, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, op, &[query]);
                let index = scalar(self, 207);
                let first = scalar(self, 208);
                let prim = scalar(self, 210);
                let contribution = scalar(self, 215);
                let low24 = self.s.m.i32(0xFF_FFFF);
                let first = self.s.m.bin(done, Bin::And, first, low24);
                let at = self.s.m.bin(done, Bin::Add, first, prim);
                let at = self.tris_index(done, at, Some(hit));
                let k3 = self.s.m.i32(3);
                let byte = self.s.m.bin(done, Bin::Shl, at, k3);
                let tris = self.s.root_srv_handle(crate::emit::SLOT_DXR_TRIS);
                let res = self.s.t.res_ret;
                let (iu, both, align) = (self.s.m.undef(i32t), self.s.m.i8(3), self.s.m.i32(4));
                let pair = self.s.op(done, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[tris, byte, iu, both, align]);
                let (object, title_prim) = (self.s.m.extract(done, pair, 0), self.s.m.extract(done, pair, 1));
                let (object, title_prim) = (self.as_int(object), self.as_int(title_prim));
                let pick = |l: &mut Self, v: V| l.s.m.select(done, hit, v, zero);
                if mode == 1 {
                    let k8 = self.s.m.i32(8);
                    let object = self.s.m.bin(done, Bin::LShr, object, k8);
                    let contribution = self.s.m.bin(done, Bin::And, contribution, low24);
                    let object_index = self.s.m.bin(done, Bin::Add, contribution, object);
                    [answer, t, pick(self, object_index), pick(self, index)]
                } else {
                    let bary = |l: &mut Self, c: u8| {
                        let c = l.s.m.i8(c);
                        let b = l.s.op(done, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 194, &[query, c]);
                        l.as_int(b)
                    };
                    let (u, v) = (bary(self, 0), bary(self, 1));
                    [pick(self, title_prim), pick(self, u), pick(self, v), answer]
                }
            }
        };
        let outside = match mode {
            0 | 1 => [zero, extent_bits, zero, zero],
            _ => [zero, zero, zero, zero],
        };
        let pairs: Vec<(V, V)> = inside.into_iter().zip(outside).collect();
        let results = self.end_guarded(gate, &pairs);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// (#127, `DILIH_DXR_SPLICE`) A spliced closest-hit walk with the title's material rules
    /// (its node test's pointer operands are the title's material table's buffer descriptor
    /// words 0 and 1: base, and high base bits with the stride above them), then the markers
    /// after it give what it left. Every triangle is a candidate: its node's +48 word (the
    /// triangle buffer) with bit 0 is opaque and committed; else its object (instance
    /// contribution + word >> 8) is looked up in the table, and the walk's rules decide:
    /// - mode 3 (the screen probes' first walk): flags 0x1800 ignored; a class of 0x3C000 keeps
    ///   its distance if nearest (transparent); bit 9 keeps its distance and material
    ///   (word & 0x3FF) if nearest; the rest commit;
    /// - mode 6 (their near walk): 0x1000 keeps the nearest distance; 0x800 its distance and
    ///   material + 1 if nearest; a 0x3C000 class sets the identity's bit 31 if 0x20000, and if
    ///   nearest keeps its distance and, without 0x20000, its identity (object index, 0x4000,
    ///   primitive index << 15); bit 9 as in mode 3; the rest commit;
    /// - mode 7 (their far walk): 0x1000 and 0x800 as in mode 6; a 0x3C000 class keeps the
    ///   nearest distance; bit 9 neither commits nor is kept; the rest commit.
    ///
    /// The walk gives hit, distance (the extent for none), object index, instance index. Mode 4
    /// after it: primitive index, barycentrics, hit kind (0xFE front, 0xFF back); with `glc`:
    /// nearest 0x1000 distance, nearest 0x800 distance, its material + 1, the transparent
    /// identity. Mode 5: nearest bit-9 distance, its material (31 for none), nearest transparent
    /// distance, the hit triangle's node word at byte 48 shifted down 8. A distance kept is the
    /// extent for none after mode 3, 10000 after modes 6 and 7; the others 0.
    // shortcut: the instance's opacity override bits (the title's walk reads them beside the
    // triangle's bit 0) are not known to the host's top level: the triangle's bit decides.
    #[allow(clippy::too_many_arguments)]
    fn bvh_spliced_material(&mut self, inst: &Inst, dst: u8, f: &[V], table: (V, V), guard: Option<V>, mode: u8, glc: bool) -> Result<(), Why> {
        if mode == 4 || mode == 5 {
            let Some(more) = self.spliced_more else {
                return Err("a spliced trace's mode 4 or 5 without a walk before it");
            };
            let at = match (mode, glc) {
                (4, false) => 0,
                (5, _) => 4,
                _ => 8,
            };
            for k in 0..4 {
                self.write(inst, Reg::V(dst + k as u8), more[at + k], guard);
            }
            return Ok(());
        }
        let &[extent, ox, oy, oz, dx, dy, dz, tmin, ..] = f else {
            return Err("a spliced trace's operands");
        };
        let (i32t, i1t, f32t, void) = (self.s.t.i32, self.s.t.i1, self.s.t.f32, self.s.t.void);
        let zero = self.s.m.i32(0);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let extent_bits = self.as_int(extent);
        let (none_material, none_kind) = (k(self, 31), k(self, 0));
        // A kept distance with none: the extent in the first walk, 10000 in the near and far ones
        // (what the title starts them at: the far walk's are kept with the near one's after it).
        let none_far = if mode == 3 { extent } else { self.s.m.f32(0x461C_4000) };
        let none_far_bits = self.as_int(none_far);
        let guard = self.spliced_ready(guard);
        let gate = self.begin_guarded(guard);
        let tris = self.s.root_srv_handle(crate::emit::SLOT_DXR_TRIS);
        let c = self.cur;
        // The table's base and stride from its descriptor's first two words.
        let (k16, kffff, k3fff) = (k(self, 16), k(self, 0xFFFF), k(self, 0x3FFF));
        let base_hi = self.s.m.bin(c, Bin::And, table.1, kffff);
        let stride = self.s.m.bin(c, Bin::LShr, table.1, k16);
        let stride = self.s.m.bin(c, Bin::And, stride, k3fff);
        // RAY_FLAG_FORCE_NON_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES: every triangle a candidate.
        let flags = k(self, 0x202);
        let query = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let mask = k(self, 0xFF);
        let head = self.spliced_start(query, [zero, mask, ox, oy, oz, tmin, dx, dy, dz, extent]);
        let c = self.spliced_from.take().unwrap_or(c);
        let (body, done) = (self.s.m.new_block(), self.s.m.new_block());
        // Carried round the loop: nearest bit-9 distance and its material, nearest transparent
        // distance, nearest 0x1000 distance, nearest 0x800 distance and its material + 1, the
        // transparent identity.
        let near = self.s.m.phi(head, f32t);
        let material = self.s.m.phi(head, i32t);
        let clear = self.s.m.phi(head, f32t);
        let k1000 = self.s.m.phi(head, f32t);
        let k800 = self.s.m.phi(head, f32t);
        let k800_mat = self.s.m.phi(head, i32t);
        let packed = self.s.m.phi(head, i32t);
        let more = self.s.op(head, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[query]);
        self.s.m.terminate(head, Term::CondBr(more, body, done));
        self.cur = body;
        let scalar = |l: &mut Self, b: usize, op: u32| l.s.op(b, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, op, &[query]);
        let t = self.s.op(body, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[query]);
        let first = scalar(self, body, 202);
        let prim = scalar(self, body, 204);
        let contribution = scalar(self, body, 214);
        let low24 = k(self, 0xFF_FFFF);
        let first = self.s.m.bin(body, Bin::And, first, low24);
        let at = self.s.m.bin(body, Bin::Add, first, prim);
        let at = self.tris_index(body, at, None);
        let k3 = k(self, 3);
        let byte = self.s.m.bin(body, Bin::Shl, at, k3);
        let res = self.s.t.res_ret;
        let (iu, one_word, both, align) = (self.s.m.undef(i32t), self.s.m.i8(1), self.s.m.i8(3), k(self, 4));
        let pair = self.s.op(body, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[tris, byte, iu, both, align]);
        let (word, cand_prim) = (self.s.m.extract(body, pair, 0), self.s.m.extract(body, pair, 1));
        let (word, cand_prim) = (self.as_int(word), self.as_int(cand_prim));
        let k8 = k(self, 8);
        let object = self.s.m.bin(body, Bin::LShr, word, k8);
        let contribution = self.s.m.bin(body, Bin::And, contribution, low24);
        let object = self.s.m.bin(body, Bin::Add, contribution, object);
        // The table's entry: base + object * stride, through title memory.
        let offset = self.s.m.bin(body, Bin::Mul, object, stride);
        let (lo, hi) = (table.0, base_hi);
        let sum = self.s.m.bin(body, Bin::Add, lo, offset);
        let wrapped = self.s.m.cmp(body, pred::IULT, sum, lo);
        let carry = self.s.m.cast(body, Cast::ZExt, wrapped, i32t);
        let hi = self.s.m.bin(body, Bin::Add, hi, carry);
        let (view, at) = self.memory(sum, hi, None, false);
        let read = self.cur;
        let entry = self.s.op(read, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[view, at, iu, one_word, align]);
        let entry = self.s.m.extract(read, entry, 0);
        let entry = self.as_int(entry);
        let test = |l: &mut Self, v: V, bits: u32| {
            let b = l.s.m.i32(bits);
            let x = l.s.m.bin(read, Bin::And, v, b);
            l.s.m.cmp(read, pred::NE, x, zero)
        };
        let t_ = self.s.m.bool(true);
        let f_ = self.s.m.bool(false);
        let not = |l: &mut Self, v: V| l.s.m.bin(read, Bin::Xor, v, t_);
        let and = |l: &mut Self, a: V, b: V| l.s.m.bin(read, Bin::And, a, b);
        let or = |l: &mut Self, a: V, b: V| l.s.m.bin(read, Bin::Or, a, b);
        let opaque = test(self, word, 1);
        let shaded = not(self, opaque);
        let classed = test(self, entry, 0x3C000);
        let bit9 = test(self, entry, 0x200);
        let (has_1000, has_800) = (test(self, entry, 0x1000), test(self, entry, 0x800));
        // Each class of a candidate that is not opaque, by the walk's rules.
        let (is_1000, is_800, rest) = if mode == 3 {
            let either = or(self, has_1000, has_800);
            let kept = not(self, either);
            (f_, f_, and(self, shaded, kept))
        } else {
            let is_1000 = and(self, shaded, has_1000);
            let no_1000 = not(self, has_1000);
            let after = and(self, shaded, no_1000);
            let is_800 = and(self, after, has_800);
            let no_800 = not(self, has_800);
            (is_1000, is_800, and(self, after, no_800))
        };
        let is_clear = and(self, rest, classed);
        let unclassed = not(self, classed);
        let plain = and(self, rest, unclassed);
        let is_bit9 = and(self, plain, bit9);
        let no_bit9 = not(self, bit9);
        let solid = and(self, plain, no_bit9);
        let commit = or(self, opaque, solid);
        let k3ff = k(self, 0x3FF);
        let mat = self.s.m.bin(read, Bin::And, word, k3ff);
        // Nearest transparent distance.
        let nearer_clear = self.s.m.cmp(read, pred::OLT, t, clear);
        let take_clear = and(self, is_clear, nearer_clear);
        let clear2 = self.s.m.select(read, take_clear, t, clear);
        // Nearest bit-9 distance and material (not in the far walk).
        let nearer = self.s.m.cmp(read, pred::OLT, t, near);
        let take_near = and(self, is_bit9, nearer);
        let take_near = if mode == 7 { f_ } else { take_near };
        let near2 = self.s.m.select(read, take_near, t, near);
        let material2 = self.s.m.select(read, take_near, mat, material);
        // Nearest 0x1000 distance; nearest 0x800 distance and material + 1.
        let nearer_1000 = self.s.m.cmp(read, pred::OLT, t, k1000);
        let take_1000 = and(self, is_1000, nearer_1000);
        let k1000_2 = self.s.m.select(read, take_1000, t, k1000);
        let nearer_800 = self.s.m.cmp(read, pred::OLT, t, k800);
        let take_800 = and(self, is_800, nearer_800);
        let k800_2 = self.s.m.select(read, take_800, t, k800);
        let one = k(self, 1);
        let mat1 = self.s.m.bin(read, Bin::Add, mat, one);
        let k800_mat2 = self.s.m.select(read, take_800, mat1, k800_mat);
        // The transparent identity (near walk only): bit 31 of any 0x20000 class, and the nearest
        // one's without 0x20000.
        let packed2 = if mode == 6 {
            let k20000 = k(self, 0x20000);
            let flag = self.s.m.bin(read, Bin::And, entry, k20000);
            let k14 = k(self, 14);
            let sticky = self.s.m.bin(read, Bin::Shl, flag, k14);
            let sticky = self.s.m.bin(read, Bin::Or, packed, sticky);
            let sticky = self.s.m.select(read, is_clear, sticky, packed);
            let plain_clear = self.s.m.cmp(read, pred::EQ, flag, zero);
            let renamed = and(self, take_clear, plain_clear);
            let (k31, k15, kprim, k4000) = (k(self, 0x8000_0000), k(self, 15), k(self, 0x7FFF_8000), k(self, 0x4000));
            let top = self.s.m.bin(read, Bin::And, sticky, k31);
            let p = self.s.m.bin(read, Bin::Shl, cand_prim, k15);
            let p = self.s.m.bin(read, Bin::And, p, kprim);
            let id = self.s.m.bin(read, Bin::Or, top, object);
            let id = self.s.m.bin(read, Bin::Or, id, p);
            let id = self.s.m.bin(read, Bin::Or, id, k4000);
            self.s.m.select(read, renamed, id, sticky)
        } else {
            packed
        };
        let (committing, latch) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(read, Term::CondBr(commit, committing, latch));
        self.s.op(committing, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[query]);
        self.s.m.terminate(committing, Term::Br(latch));
        self.s.m.terminate(latch, Term::Br(head));
        self.s.m.set_phi(near, vec![(none_far, c), (near2, latch)]);
        self.s.m.set_phi(material, vec![(none_material, c), (material2, latch)]);
        self.s.m.set_phi(clear, vec![(none_far, c), (clear2, latch)]);
        self.s.m.set_phi(k1000, vec![(none_far, c), (k1000_2, latch)]);
        self.s.m.set_phi(k800, vec![(none_far, c), (k800_2, latch)]);
        self.s.m.set_phi(k800_mat, vec![(zero, c), (k800_mat2, latch)]);
        self.s.m.set_phi(packed, vec![(zero, c), (packed2, latch)]);
        self.cur = done;
        // The committed hit.
        let status = scalar(self, done, 184);
        let hit = self.s.m.cmp(done, pred::EQ, status, one);
        let answer = self.s.m.select(done, hit, one, zero);
        let t = self.s.op(done, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[query]);
        let t = self.s.m.select(done, hit, t, extent);
        let t = self.as_int(t);
        let index = scalar(self, done, 207);
        let first = scalar(self, done, 208);
        let prim = scalar(self, done, 210);
        let contribution = scalar(self, done, 215);
        let first = self.s.m.bin(done, Bin::And, first, low24);
        let at = self.s.m.bin(done, Bin::Add, first, prim);
        let at = self.tris_index(done, at, Some(hit));
        let byte = self.s.m.bin(done, Bin::Shl, at, k3);
        let pair = self.s.op(done, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[tris, byte, iu, both, align]);
        let (word, title_prim) = (self.s.m.extract(done, pair, 0), self.s.m.extract(done, pair, 1));
        let (word, title_prim) = (self.as_int(word), self.as_int(title_prim));
        let object_part = self.s.m.bin(done, Bin::LShr, word, k8);
        let contribution = self.s.m.bin(done, Bin::And, contribution, low24);
        let object = self.s.m.bin(done, Bin::Add, contribution, object_part);
        let bary = |l: &mut Self, comp: u8| {
            let comp = l.s.m.i8(comp);
            let b = l.s.op(done, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 194, &[query, comp]);
            l.as_int(b)
        };
        let (u, v) = (bary(self, 0), bary(self, 1));
        let front = self.s.op(done, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, 192, &[query]);
        let (kfe, kff) = (k(self, 0xFE), k(self, 0xFF));
        let kind = self.s.m.select(done, front, kfe, kff);
        let pick = |l: &mut Self, v: V| l.s.m.select(done, hit, v, zero);
        let near = self.as_int(near);
        let clear = self.as_int(clear);
        let k1000 = self.as_int(k1000);
        let k800 = self.as_int(k800);
        let inside = [
            answer,
            t,
            pick(self, object),
            pick(self, index),
            pick(self, title_prim),
            pick(self, u),
            pick(self, v),
            pick(self, kind),
            near,
            material,
            clear,
            pick(self, object_part),
            k1000,
            k800,
            k800_mat,
            packed,
        ];
        let outside = [
            zero,
            extent_bits,
            zero,
            zero,
            zero,
            zero,
            zero,
            none_kind,
            none_far_bits,
            none_material,
            none_far_bits,
            zero,
            none_far_bits,
            none_far_bits,
            zero,
            zero,
        ];
        let pairs: Vec<(V, V)> = inside.into_iter().zip(outside).collect();
        let results = self.end_guarded(gate, &pairs);
        for (k, &r) in results[..4].iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        self.spliced_more = Some(std::array::from_fn(|k| results[4 + k]));
        Ok(())
    }

    /// (#127, `DILIH_DXR_SPLICE`) Mode 0 with glc: the screen probes' inside-geometry walk
    /// (their fourth): every triangle a candidate, whatever its instance; a back face commits,
    /// a front face keeps the nearest front-face distance. Gives hit, distance (the extent for
    /// none), the nearest front-face distance (the extent for none), 0.
    // shortcut: the title also commits a triangle of an instance whose flags say so whatever
    // its facing (bits the host's top level does not keep): the facing decides here.
    fn bvh_spliced_backface(&mut self, inst: &Inst, dst: u8, f: &[V], guard: Option<V>) -> Result<(), Why> {
        self.spliced_more = None;
        let &[extent, ox, oy, oz, dx, dy, dz, tmin, ..] = f else {
            return Err("a spliced trace's operands");
        };
        let (i32t, i1t, f32t, void) = (self.s.t.i32, self.s.t.i1, self.s.t.f32, self.s.t.void);
        let zero = self.s.m.i32(0);
        let extent_bits = self.as_int(extent);
        let guard = self.spliced_ready(guard);
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        // RAY_FLAG_FORCE_NON_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES: every triangle a candidate.
        let flags = self.s.m.i32(0x202);
        let query = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let mask = self.s.m.i32(0xFF);
        let head = self.spliced_start(query, [zero, mask, ox, oy, oz, tmin, dx, dy, dz, extent]);
        let c = self.spliced_from.take().unwrap_or(c);
        let (body, done) = (self.s.m.new_block(), self.s.m.new_block());
        let front_t = self.s.m.phi(head, f32t);
        let more = self.s.op(head, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[query]);
        self.s.m.terminate(head, Term::CondBr(more, body, done));
        let t = self.s.op(body, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[query]);
        let front = self.s.op(body, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, 191, &[query]);
        let nearer = self.s.m.cmp(body, pred::OLT, t, front_t);
        let take = self.s.m.bin(body, Bin::And, front, nearer);
        let front_t2 = self.s.m.select(body, take, t, front_t);
        let (committing, latch) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(body, Term::CondBr(front, latch, committing));
        self.s.op(committing, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[query]);
        self.s.m.terminate(committing, Term::Br(latch));
        self.s.m.terminate(latch, Term::Br(head));
        self.s.m.set_phi(front_t, vec![(extent, c), (front_t2, latch)]);
        self.cur = done;
        let status = self.s.op(done, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[query]);
        let one = self.s.m.i32(1);
        let hit = self.s.m.cmp(done, pred::EQ, status, one);
        let answer = self.s.m.select(done, hit, one, zero);
        let t = self.s.op(done, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[query]);
        let t = self.s.m.select(done, hit, t, extent);
        let t = self.as_int(t);
        let front_t = self.as_int(front_t);
        let pairs = [(answer, zero), (t, extent_bits), (front_t, extent_bits), (zero, zero)];
        let results = self.end_guarded(gate, &pairs);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// (#127, `DILIH_DXR_SPLICE`) Mode 1 with glc: a candidate stream begins (its first operand the
    /// walk's ray mask, low byte: run D60 showed reflections over instances the title's walk skips,
    /// the water itself, dark where the sky was). Its ray query
    /// (made before the lanes' guard, so the loop after it sees it) traces every triangle as a
    /// candidate and commits none: the title's own code after each next marker keeps its own
    /// nearest hit, as its walk did. Gives 0.
    fn bvh_spliced_begin(&mut self, inst: &Inst, dst: u8, f: &[V], guard: Option<V>, ray_mask: V) -> Result<(), Why> {
        self.spliced_more = None;
        let &[extent, ox, oy, oz, dx, dy, dz, tmin, ..] = f else {
            return Err("a spliced trace's operands");
        };
        let i32t = self.s.t.i32;
        let zero = self.s.m.i32(0);
        let c = self.cur;
        // RAY_FLAG_FORCE_NON_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES.
        let flags = self.s.m.i32(0x202);
        let query = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        self.spliced_query = Some(query);
        // (Before the guard, as the query: the loop's next markers pick the map by it.)
        let base = self.spliced_base.unwrap_or((zero, zero));
        self.spliced_second = Some(self.spliced_is_second(base));
        let guard = self.spliced_ready(guard);
        let gate = self.begin_guarded(guard);
        let kff = self.s.m.i32(0xFF);
        let mask = self.s.m.bin(self.cur, Bin::And, ray_mask, kff);
        self.spliced_start(query, [zero, mask, ox, oy, oz, tmin, dx, dy, dz, extent]);
        self.spliced_from = None;
        let results = self.end_guarded(gate, &[(zero, zero)]);
        self.write(inst, Reg::V(dst), results[0], guard);
        Ok(())
    }

    /// (#127, `DILIH_DXR_SPLICE`) Mode 2 with glc: a candidate stream's next candidate (the
    /// stream begun by a mode 1 with glc before it): whether there is one, its distance, its
    /// instance's node in the title's top level ([`SLOT_DXR_MAP`](crate::emit::SLOT_DXR_MAP) or
    /// its B by the top level traced), its triangle's title node pointer
    /// ([`SLOT_DXR_NODES`](crate::emit::SLOT_DXR_NODES)); a mode 4 after it gives its
    /// barycentrics, its kind (0xFE front, 0xFF back) and its instance index (the title's: the
    /// host's top level keeps its order). 0 for none.
    fn bvh_spliced_next(&mut self, inst: &Inst, dst: u8, guard: Option<V>) -> Result<(), Why> {
        let Some(query) = self.spliced_query else {
            return Err("a candidate stream's next marker without its begin");
        };
        let (i32t, i1t, f32t) = (self.s.t.i32, self.s.t.i1, self.s.t.f32);
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        let guard = self.spliced_ready(guard);
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        let more = self.s.op(c, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[query]);
        let answer = self.s.m.select(c, more, one, zero);
        let t = self.s.op(c, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[query]);
        let t = self.as_int(t);
        let scalar = |l: &mut Self, op: u32| l.s.op(c, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, op, &[query]);
        let index = scalar(self, 201);
        let first = scalar(self, 202);
        let prim = scalar(self, 204);
        // The instance's leaf node, from the map of the top level traced (both read: a handle is
        // not picked by a select), its index kept inside the map.
        let res = self.s.t.res_ret;
        let (iu, one_word, align) = (self.s.m.undef(i32t), self.s.m.i8(1), self.s.m.i32(4));
        let last = self.s.m.i32(crate::emit::DXR_MAP_INSTANCES - 1);
        let k = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
        let k2 = self.s.m.i32(2);
        let byte = self.s.m.bin(c, Bin::Shl, k, k2);
        let mut nodes = Vec::with_capacity(2);
        for slot in [crate::emit::SLOT_DXR_MAP, crate::emit::SLOT_DXR_MAP_B] {
            let map = self.s.root_srv_handle(slot);
            let w = self.s.op(c, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[map, byte, iu, one_word, align]);
            let w = self.s.m.extract(c, w, 0);
            nodes.push(self.as_int(w));
        }
        let second = self.spliced_second.unwrap_or_else(|| self.s.m.bool(false));
        let instance_node = self.s.m.select(c, second, nodes[1], nodes[0]);
        // The triangle's title node pointer, at its place in the triangle buffer.
        let low24 = self.s.m.i32(0xFF_FFFF);
        let first = self.s.m.bin(c, Bin::And, first, low24);
        let at = self.s.m.bin(c, Bin::Add, first, prim);
        let at = self.tris_index(c, at, Some(more));
        let byte = self.s.m.bin(c, Bin::Shl, at, k2);
        let table = self.s.root_srv_handle(crate::emit::SLOT_DXR_NODES);
        let w = self.s.op(c, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[table, byte, iu, one_word, align]);
        let w = self.s.m.extract(c, w, 0);
        let triangle_node = self.as_int(w);
        let bary = |l: &mut Self, comp: u8| {
            let comp = l.s.m.i8(comp);
            let b = l.s.op(c, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 193, &[query, comp]);
            l.as_int(b)
        };
        let (u, v) = (bary(self, 0), bary(self, 1));
        let front = self.s.op(c, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, 191, &[query]);
        let (kfe, kff) = (self.s.m.i32(0xFE), self.s.m.i32(0xFF));
        let kind = self.s.m.select(c, front, kfe, kff);
        let pick = |l: &mut Self, v: V| l.s.m.select(c, more, v, zero);
        let inside = [answer, t, instance_node, triangle_node, u, v, kind, index];
        let pairs: Vec<(V, V)> = inside.into_iter().map(|v| (pick(self, v), zero)).collect();
        // (`DILIH_DXR_STREAM_COMMIT=1`) An opaque candidate (its triangle word's bit 0, which
        // the title's walks always take) is committed once read, so that the query offers only
        // nearer ones after it, as the title's walk skips what lies past its nearest hit; else
        // every triangle along the whole ray comes back to the title's code.
        if stream_commit() {
            let tris = self.s.root_srv_handle(crate::emit::SLOT_DXR_TRIS);
            let k3 = self.s.m.i32(3);
            let tri_byte = self.s.m.bin(c, Bin::Shl, at, k3);
            let w = self.s.op(c, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[tris, tri_byte, iu, one_word, align]);
            let w = self.s.m.extract(c, w, 0);
            let word = self.as_int(w);
            let opaque = self.s.m.bin(c, Bin::And, word, one);
            let opaque = self.s.m.cmp(c, pred::NE, opaque, zero);
            let commit = self.s.m.bin(c, Bin::And, opaque, more);
            let (committing, after) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(c, Term::CondBr(commit, committing, after));
            let void = self.s.t.void;
            self.s.op(committing, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[query]);
            self.s.m.terminate(committing, Term::Br(after));
            self.cur = after;
        }
        let results = self.end_guarded(gate, &pairs);
        for (k, &r) in results[..4].iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        let mut more_page = [zero; 12];
        more_page[..4].copy_from_slice(&results[4..8]);
        self.spliced_more = Some(more_page);
        Ok(())
    }

    /// (#127) Whether the title top level at `base` (its descriptor's words 0 and 1) is the frame's
    /// second big one the host has its own of ([`USER_DXR_BASES`](crate::emit::USER_DXR_BASES)).
    fn spliced_is_second(&mut self, base: (V, V)) -> V {
        use crate::emit::USER_DXR_BASES;
        let c = self.cur;
        let b_lo = self.host_word(RootType::Other(USER_DXR_BASES), 0, 2);
        let b_hi = self.host_word(RootType::Other(USER_DXR_BASES), 0, 3);
        let kff = self.s.m.i32(0xFF);
        let base_hi = self.s.m.bin(c, Bin::And, base.1, kff);
        let low_bits = self.s.m.i32(!0xFF);
        let base_lo = self.s.m.bin(c, Bin::And, base.0, low_bits);
        let same_lo = self.s.m.cmp(c, pred::EQ, base_lo, b_lo);
        let same_hi = self.s.m.cmp(c, pred::EQ, base_hi, b_hi);
        let z = self.s.m.i32(0);
        let nonzero = self.s.m.cmp(c, pred::NE, b_lo, z);
        let second = self.s.m.bin(c, Bin::And, same_lo, same_hi);
        self.s.m.bin(c, Bin::And, second, nonzero)
    }

    /// (#127) Starts a spliced trace's ray query (`ray`: flags, mask, origin, smallest distance,
    /// direction, extent) against the host's top level of the title one the walk was over
    /// (`spliced_base`, its descriptor's base): the second ([`SLOT_DXR_TLAS_B`]) where that base
    /// is the frame's second big one's ([`USER_DXR_BASES`]), else the first. Two traces in two
    /// branches (a handle is not picked by a select); the block both go on to, where the loop's
    /// head is to be (the block they leave from is kept in `spliced_from`, for the head's phis).
    fn spliced_start(&mut self, query: V, ray: [V; 10]) -> usize {
        use crate::emit::{SLOT_DXR_TLAS, SLOT_DXR_TLAS_B, SLOT_DXR_TLAS_C, USER_DXR_BASES};
        let void = self.s.t.void;
        let a = self.s.root_srv_handle(SLOT_DXR_TLAS);
        let b = self.s.root_srv_handle(SLOT_DXR_TLAS_B);
        let third = self.s.root_srv_handle(SLOT_DXR_TLAS_C);
        let c = self.cur;
        let (base_lo, base_hi) = self.spliced_base.take().unwrap_or((self.s.m.i32(0), self.s.m.i32(0)));
        let b_lo = self.host_word(RootType::Other(USER_DXR_BASES), 0, 2);
        let b_hi = self.host_word(RootType::Other(USER_DXR_BASES), 0, 3);
        // The title's descriptor: base bits 32-39 in word 1's low byte (the rest stride and flags).
        let kff = self.s.m.i32(0xFF);
        let base_hi = self.s.m.bin(c, Bin::And, base_hi, kff);
        let low_bits = self.s.m.i32(!0xFF);
        let base_lo = self.s.m.bin(c, Bin::And, base_lo, low_bits);
        let same_lo = self.s.m.cmp(c, pred::EQ, base_lo, b_lo);
        let same_hi = self.s.m.cmp(c, pred::EQ, base_hi, b_hi);
        let z = self.s.m.i32(0);
        let nonzero = self.s.m.cmp(c, pred::NE, b_lo, z);
        let second = self.s.m.bin(c, Bin::And, same_lo, same_hi);
        let second = self.s.m.bin(c, Bin::And, second, nonzero);
        // The third (the near field): its address in dwords 5 and 6.
        let c_lo = self.host_word(RootType::Other(USER_DXR_BASES), 0, 5);
        let c_hi = self.host_word(RootType::Other(USER_DXR_BASES), 0, 6);
        let third_lo = self.s.m.cmp(c, pred::EQ, base_lo, c_lo);
        let third_hi = self.s.m.cmp(c, pred::EQ, base_hi, c_hi);
        let third_set = self.s.m.cmp(c, pred::NE, c_lo, z);
        let is_third = self.s.m.bin(c, Bin::And, third_lo, third_hi);
        let is_third = self.s.m.bin(c, Bin::And, is_third, third_set);
        let (on_a, on_b, on_c, not_b, head) =
            (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(second, on_b, not_b));
        self.s.m.terminate(not_b, Term::CondBr(is_third, on_c, on_a));
        for (block, handle) in [(on_a, a), (on_b, b), (on_c, third)] {
            let mut args = vec![query, handle];
            args.extend(ray);
            self.s.op(block, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
            self.s.m.terminate(block, Term::Br(head));
        }
        // The loop's head comes after both: one block between, the head's predecessor for its phis.
        let entry = self.s.m.new_block();
        self.s.m.terminate(head, Term::Br(entry));
        self.spliced_from = Some(head);
        self.cur = entry;
        entry
    }

    /// (#127) `guard` and whether the host has a top level bound for spliced traces
    /// ([`USER_DXR_BASES`](crate::emit::USER_DXR_BASES) dword 4): without one no lane traces
    /// (a ray query over a root view at address 0 removed the device: runs D32, D33) and every
    /// lane takes what a miss gives.
    fn spliced_ready(&mut self, guard: Option<V>) -> Option<V> {
        let ready = self.host_word(RootType::Other(crate::emit::USER_DXR_BASES), 0, 4);
        let zero = self.s.m.i32(0);
        let c = self.cur;
        let ready = self.s.m.cmp(c, pred::NE, ready, zero);
        Some(match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, ready),
            None => ready,
        })
    }

    /// (#127) A triangle's place in [`SLOT_DXR_TRIS`](crate::emit::SLOT_DXR_TRIS), made safe to
    /// read through a root view (which bounds nothing): at most the buffer's last (the host
    /// makes it [`DXR_TRIS`](crate::emit::DXR_TRIS) long; an instance of the builder's own top level, whose id is the
    /// title's, names anything), and 0 where `hit` is false (before the host has bottom levels
    /// it binds a buffer of a few, and no ray hits).
    pub(super) fn tris_index(&mut self, block: usize, at: V, hit: Option<V>) -> V {
        let (i32t, last) = (self.s.t.i32, self.s.m.i32(crate::emit::DXR_TRIS - 1));
        let at = self.s.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[at, last]);
        match hit {
            Some(hit) => {
                let zero = self.s.m.i32(0);
                self.s.m.select(block, hit, at, zero)
            }
            None => at,
        }
    }

    fn bvh_walk_count(&mut self, is_box: V, is_triangle: V) {
        let c = self.cur;
        let (entry, i32t) = (self.s.entry, self.s.t.i32);
        let (k0, k1) = (self.s.m.i32(0), self.s.m.i32(1));
        let x = self.s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
        let y = self.s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[k1]);
        let (k12, k2) = (self.s.m.i32(12), self.s.m.i32(2));
        let mask = self.s.m.i32(crate::emit::WALK_SLOTS - 1);
        let row = self.s.m.bin(c, Bin::Shl, y, k12);
        let at = self.s.m.bin(c, Bin::Add, x, row);
        let at = self.s.m.bin(c, Bin::And, at, mask);
        let byte = self.s.m.bin(c, Bin::Shl, at, k2);
        let (one, high) = (self.s.m.i32(1), self.s.m.i32(0x10000));
        let leaf = self.s.m.select(c, is_triangle, high, k0);
        let add = self.s.m.select(c, is_box, one, leaf);
        let h = self.s.root_uav_handle(crate::emit::SLOT_WALK);
        let iu = self.s.m.undef(i32t);
        self.s.op(c, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, k0, byte, iu, iu, add]);
    }

    /// Title memory at `low`/`high` for a node's bytes: the raw view of the
    /// host copy holding the address and the byte in that view
    /// ([`Lower::memory`]: a page the host has no copy of reads zeros and
    /// is left for the host to fetch, for lanes that run).
    fn bvh_memory(&mut self, low: V, high: V, guard: Option<V>) -> (V, V, V, V) {
        #[cfg(test)]
        if let Some((slot, base)) = TEST_MEMORY.get() {
            // The buffer at heap slot `slot` holds the bytes from title
            // address `base` on; any other address reads past its end,
            // which is zeros.
            let c = self.cur;
            let slot = self.s.m.i32(slot);
            let handle = self.s.heap_handle(c, slot, false, false, (11, 0));
            let (base_low, base_high) =
                (self.s.m.i32(base as u32), self.s.m.i32((base >> 32) as u32));
            let at = self.s.m.bin(c, Bin::Sub, low, base_low);
            let in_low = self.s.m.cmp(c, pred::IUGE, low, base_low);
            let in_high = self.s.m.cmp(c, pred::EQ, high, base_high);
            let inside = self.s.m.bin(c, Bin::And, in_low, in_high);
            let outside = self.s.m.i32(0xffff_ff00);
            let at = self.s.m.select(c, inside, at, outside);
            return (handle, at, inside, slot);
        }
        let (handle, slot, byte) = self.memory_parts(low, high, guard, false, true);
        let mapped = self.page_there.expect("memory says");
        (handle.expect("asked for"), byte, mapped, slot)
    }

    /// [`Lower::bvh_memory`] without the view, for lanes that all run: the
    /// (unused) view, the slot, the byte and whether the page is there.
    fn bvh_memory_slot(&mut self, low: V, high: V) -> (Option<V>, V, V, V) {
        #[cfg(test)]
        if TEST_MEMORY.get().is_some() {
            let (handle, byte, mapped, slot) = self.bvh_memory(low, high, None);
            return (Some(handle), slot, byte, mapped);
        }
        let (_, slot, byte) = self.memory_parts(low, high, None, false, false);
        let mapped = self.page_there.expect("memory says");
        (None, slot, byte, mapped)
    }

    /// The view of title memory at heap slot `slot`, as [`Lower::bvh_memory`] makes
    /// it.
    fn bvh_view(&mut self, slot: V) -> V {
        #[cfg(test)]
        if TEST_MEMORY.get().is_some() {
            let c = self.cur;
            return self.s.heap_handle(c, slot, false, false, (11, 0));
        }
        self.memory_handle(slot)
    }

    /// The second 64 bytes of a 128-byte node: in a page, and in a copy, of
    /// their own maybe. Goes on in another block.
    fn bvh_second_half(&mut self, at: NodeAt) -> NodeAt {
        match at {
            NodeAt::Buffer { handle, byte } => {
                let size = self.s.m.i32(64);
                let byte = self.s.m.bin(self.cur, Bin::Add, byte, size);
                NodeAt::Buffer { handle, byte }
            }
            NodeAt::Memory { low, high, .. } if !crate::emit::bvh_page_reuse() => {
                let (low, high) = self.address_plus(low, high, 64);
                // Every lane in this block runs the instruction.
                let (handle, byte, mapped, slot) = self.bvh_memory(low, high, None);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                    slot,
                }
            }
            NodeAt::Memory { byte: first, low: first_low, high: first_high, mapped: first_mapped, slot: first_slot, .. } => {
                // The second half in the first one's page: its directory entry is
                // the first half's; only a node that crosses into the next page
                // looks that page up.
                let c = self.cur;
                let (k64k, last) = (self.s.m.i32(0xFFFF), self.s.m.i32(0xFFFF - 64));
                let within = self.s.m.bin(c, Bin::And, first_low, k64k);
                let crosses = self.s.m.cmp(c, pred::IUGT, within, last);
                let (low, high) = self.address_plus(first_low, first_high, 64);
                let k64 = self.s.m.i32(64);
                let same_byte = self.s.m.bin(c, Bin::Add, first, k64);
                let gate = self.begin_guarded(Some(crosses));
                let (_, slot, byte, mapped) = self.bvh_memory_slot(low, high);
                let joined = self.end_guarded(gate, &[(slot, first_slot), (byte, same_byte), (mapped, first_mapped)]);
                let (slot, byte, mapped) = (joined[0], joined[1], joined[2]);
                let handle = self.bvh_view(slot);
                PAGES_REUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                    slot,
                }
            }
        }
    }

    /// `count` dwords of 64 bytes of a node from their byte `base` + `offset`
    /// (`base` computed, `offset` fixed), read four at a time.
    fn bvh_node_words(&mut self, at: NodeAt, base: Option<V>, offset: u32, count: u32) -> Vec<V> {
        let (undef, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let (handle, start_byte) = match at {
            NodeAt::Buffer { handle, byte } | NodeAt::Memory { handle, byte, .. } => (handle, byte),
        };
        let mut out = Vec::with_capacity(count as usize);
        for start in (0..count).step_by(4) {
            let n = (count - start).min(4);
            let node_byte = offset + 4 * start;
            let mut byte = start_byte;
            let c = self.cur;
            if let Some(b) = base {
                byte = self.s.m.bin(c, Bin::Add, byte, b);
            }
            let k = self.s.m.i32(node_byte);
            let byte = self.s.m.bin(c, Bin::Add, byte, k);
            let mask = self.s.m.i8((1u8 << n) - 1);
            let r = self.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[handle, byte, undef, mask, align],
            );
            for k in 0..n {
                let f = self.s.m.extract(c, r, k);
                out.push(self.as_int(f));
            }
        }
        out
    }

    /// The node's title address, [`bvh::node_address`]: the descriptor's
    /// base (dword 0 and the low byte of dword 1, in 256-byte units) plus
    /// `(pointer >> 3) << 6`.
    fn bvh_address(&mut self, word0: V, word1: V, pointer: V, pointer_high: Option<V>) -> (V, V) {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let (zero, byte) = (self.s.m.i32(0), self.s.m.i32(0xff));
        let base_high = self.s.m.bin(c, Bin::And, word1, byte);
        let base = self.join64(word0, base_high);
        let k8 = self.s.m.int_const(i64t, 8);
        let base = self.s.m.bin(c, Bin::Shl, base, k8);
        let p = self.join64(pointer, pointer_high.unwrap_or(zero));
        let (k3, k6) = (self.s.m.int_const(i64t, 3), self.s.m.int_const(i64t, 6));
        let p = self.s.m.bin(c, Bin::LShr, p, k3);
        let p = self.s.m.bin(c, Bin::Shl, p, k6);
        let a = self.s.m.bin(c, Bin::Add, base, p);
        self.s.flags |= flags::INT64;
        self.split64(a)
    }

    /// The box test ([`bvh::boxes`]): four result dwords. Starts in the
    /// current block and leaves `self.cur` at the block it ends in.
    fn bvh_boxes(&mut self, at: NodeAt, kind: V, ray: &Ray, sort: bool) -> [V; 4] {
        let head = self.cur;
        let children = self.bvh_node_words(at, None, 0, 4);
        let k5 = self.s.m.i32(5);
        let wide = self.s.m.cmp(head, pred::EQ, kind, k5);
        let (wide_block, half_block) = (self.s.m.new_block(), self.s.m.new_block());
        let join = self.s.m.new_block();
        self.s
            .m
            .terminate(head, Term::CondBr(wide, wide_block, half_block));
        // 32-bit floats: 24 dwords from byte 16.
        self.cur = wide_block;
        let k16 = self.s.m.i32(16);
        let mut words = self.bvh_node_words(at, None, 16, 12);
        let second = self.bvh_second_half(at);
        words.extend(self.bvh_node_words(second, None, 0, 12));
        let floats: Vec<V> = words.iter().map(|&w| self.as_float(w)).collect();
        // (The look for the second half goes on in another block.)
        let wide_block = self.cur;
        self.s.m.terminate(wide_block, Term::Br(join));
        // 16-bit floats: 24 halves in 12 dwords from byte 16, the low half
        // of a dword first.
        self.cur = half_block;
        let words = self.bvh_node_words(at, None, 16, 12);
        let f32t = self.s.t.f32;
        let mut halves = Vec::with_capacity(24);
        for n in 0..24 {
            let mut h = words[n / 2];
            if n % 2 == 1 {
                h = self.s.m.bin(half_block, Bin::LShr, h, k16);
            }
            // The conversion reads the low 16 bits.
            halves.push(self.s.op(
                half_block,
                "legacyF16ToF32",
                Attr::ReadNone,
                f32t,
                131,
                &[h],
            ));
        }
        self.s.m.terminate(half_block, Term::Br(join));
        self.cur = join;
        // A page that is not there reads zeros, which are a child and a box:
        // no child of it is hit. (The last two boxes of a 128-byte node are in
        // its second half.)
        let there = match (at, second) {
            (NodeAt::Memory { mapped: first, .. }, NodeAt::Memory { mapped: last, .. }) => {
                let i1t = self.s.m.type_of(first);
                let mapped = self.s.m.phi(join, i1t);
                self.s
                    .m
                    .set_phi(mapped, vec![(last, wide_block), (first, half_block)]);
                let both = self.s.m.bin(join, Bin::And, first, mapped);
                Some([first, first, both, both])
            }
            _ => None,
        };
        let mut coords = Vec::with_capacity(24);
        for n in 0..24 {
            let phi = self.s.m.phi(join, f32t);
            self.s
                .m
                .set_phi(phi, vec![(floats[n], wide_block), (halves[n], half_block)]);
            coords.push(phi);
        }
        // The inverse direction held finite ([`bvh::boxes`]).
        let (most, least) = (
            self.s.m.f32(f32::MAX.to_bits()),
            self.s.m.f32((-f32::MAX).to_bits()),
        );
        let inverse = ray.inverse.map(|x| {
            let x = self.binary(35, x, least);
            self.binary(36, x, most)
        });
        let c = join;
        let (none, infinity, fzero) = (
            self.s.m.i32(bvh::NONE),
            self.s.m.f32(f32::INFINITY.to_bits()),
            self.s.m.f32(0),
        );
        let mut ids = [none; 4];
        let mut distances = [infinity; 4];
        for n in 0..4 {
            let bx = &coords[6 * n..6 * n + 6];
            let (mut near, mut far) = ([fzero; 3], [fzero; 3]);
            for a in 0..3 {
                let low = self.s.m.bin(c, Bin::Sub, bx[a], ray.origin[a]);
                let low = self.s.m.bin(c, Bin::Mul, low, inverse[a]);
                let high = self.s.m.bin(c, Bin::Sub, bx[3 + a], ray.origin[a]);
                let high = self.s.m.bin(c, Bin::Mul, high, inverse[a]);
                near[a] = self.binary(36, low, high);
                far[a] = self.binary(35, low, high);
            }
            let enter = self.binary(35, near[0], near[1]);
            let enter = self.binary(35, enter, near[2]);
            let leave = self.binary(36, far[0], far[1]);
            let leave = self.binary(36, leave, far[2]);
            let from = self.binary(35, enter, fzero);
            // Ordered compares: a NaN anywhere is a miss.
            let through = self.s.m.cmp(c, pred::OGE, leave, from);
            let before = self.s.m.cmp(c, pred::OLT, enter, ray.extent);
            let off = self.is_nan_f32(bx[0]);
            let on = self.s.m.bool(true);
            let on = self.s.m.bin(c, Bin::Xor, off, on);
            let hit = self.s.m.bin(c, Bin::And, through, before);
            let hit = self.s.m.bin(c, Bin::And, hit, on);
            let child = self.s.m.cmp(c, pred::NE, children[n], none);
            let hit = self.s.m.bin(c, Bin::And, hit, child);
            let hit = match there {
                Some(there) => self.s.m.bin(c, Bin::And, hit, there[n]),
                None => hit,
            };
            ids[n] = self.s.m.select(c, hit, children[n], none);
            distances[n] = self.s.m.select(c, hit, enter, infinity);
        }
        if sort {
            for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
                let swap = self.s.m.cmp(c, pred::OLT, distances[b], distances[a]);
                let (da, db) = (distances[a], distances[b]);
                distances[a] = self.s.m.select(c, swap, db, da);
                distances[b] = self.s.m.select(c, swap, da, db);
                let (ia, ib) = (ids[a], ids[b]);
                ids[a] = self.s.m.select(c, swap, ib, ia);
                ids[b] = self.s.m.select(c, swap, ia, ib);
            }
        }
        ids
    }

    /// The triangle test ([`bvh::triangle`] of [`bvh::triangle_vertices`]):
    /// four result dwords, made in the current block.
    fn bvh_triangle(&mut self, at: NodeAt, kind: V, ray: &Ray) -> [V; 4] {
        let c = self.cur;
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        // The triangle's byte of the dword at byte 60: which of its
        // vertices barycentric I and J weigh.
        let id = self.bvh_node_words(at, None, 60, 1)[0];
        let (k2, k3, k12, k15) = (k(self, 2), k(self, 3), k(self, 12), k(self, 15));
        let shift = self.s.m.bin(c, Bin::Shl, kind, k3);
        let id = self.s.m.bin(c, Bin::LShr, id, shift);
        let i = self.s.m.bin(c, Bin::And, id, k3);
        let j = self.s.m.bin(c, Bin::LShr, id, k2);
        let j = self.s.m.bin(c, Bin::And, j, k3);
        let first = self.s.m.bin(c, Bin::Sub, k3, i);
        let first = self.s.m.bin(c, Bin::Sub, first, j);
        let first = self.s.m.bin(c, Bin::And, first, k3);
        // The node's vertices the triangle is made of, four bits each.
        let (k0, k1) = (k(self, 0), k(self, 1));
        let maps: [V; 4] = std::array::from_fn(|n| k(self, bvh::vertex_map(n as u32)));
        let (is0, is1, is2) = (
            self.s.m.cmp(c, pred::EQ, kind, k0),
            self.s.m.cmp(c, pred::EQ, kind, k1),
            self.s.m.cmp(c, pred::EQ, kind, k2),
        );
        let map = self.s.m.select(c, is2, maps[2], maps[3]);
        let map = self.s.m.select(c, is1, maps[1], map);
        let map = self.s.m.select(c, is0, maps[0], map);
        let mut p = Vec::with_capacity(3);
        for n in [first, i, j] {
            let nibble = self.s.m.bin(c, Bin::Shl, n, k2);
            let vertex = self.s.m.bin(c, Bin::LShr, map, nibble);
            let vertex = self.s.m.bin(c, Bin::And, vertex, k15);
            let byte = self.s.m.bin(c, Bin::Mul, vertex, k12);
            let words = self.bvh_node_words(at, Some(byte), 0, 3);
            // Relative to the ray's origin.
            let r: Vec<V> = (0..3)
                .map(|a| {
                    let f = self.as_float(words[a]);
                    self.s.m.bin(c, Bin::Sub, f, ray.origin[a])
                })
                .collect();
            p.push([r[0], r[1], r[2]]);
        }
        // The ray's largest axis z, and x and y after it in an order that
        // keeps the winding.
        let fzero = self.s.m.f32(0);
        let size = ray.direction.map(|d| self.unary(6, d));
        let xy = self.s.m.cmp(c, pred::OGE, size[0], size[1]);
        let xz = self.s.m.cmp(c, pred::OGE, size[0], size[2]);
        let yz = self.s.m.cmp(c, pred::OGE, size[1], size[2]);
        let z0 = self.s.m.bin(c, Bin::And, xy, xz);
        let on = self.s.m.bool(true);
        let not_xy = self.s.m.bin(c, Bin::Xor, xy, on);
        let z1 = self.s.m.bin(c, Bin::And, not_xy, yz);
        // Component (kz + n) % 3 of `q`.
        let pick = |l: &mut Self, q: [V; 3], n: usize| {
            let rest = l.s.m.select(c, z1, q[(1 + n) % 3], q[(2 + n) % 3]);
            l.s.m.select(c, z0, q[n % 3], rest)
        };
        let dz = pick(self, ray.direction, 0);
        let backwards = self.s.m.cmp(c, pred::OLT, dz, fzero);
        // (x, y, z) of `q`: the two after the largest axis, swapped for a
        // ray that runs backwards along it.
        let axes = |l: &mut Self, q: [V; 3]| {
            let (x, y) = (pick(l, q, 1), pick(l, q, 2));
            [
                l.s.m.select(c, backwards, y, x),
                l.s.m.select(c, backwards, x, y),
                pick(l, q, 0),
            ]
        };
        let d = axes(self, ray.direction);
        let sz = pick(self, ray.inverse, 0);
        let sx = self.s.m.bin(c, Bin::Mul, d[0], sz);
        let sy = self.s.m.bin(c, Bin::Mul, d[1], sz);
        let mut sheared = Vec::with_capacity(3);
        for r in p {
            let r = axes(self, r);
            let x = self.s.m.bin(c, Bin::Mul, sx, r[2]);
            let x = self.s.m.bin(c, Bin::Sub, r[0], x);
            let y = self.s.m.bin(c, Bin::Mul, sy, r[2]);
            let y = self.s.m.bin(c, Bin::Sub, r[1], y);
            let z = self.s.m.bin(c, Bin::Mul, sz, r[2]);
            sheared.push((x, y, z));
        }
        let [(ax, ay, az), (bx, by, bz), (cx, cy, cz)] = sheared[..] else {
            unreachable!()
        };
        // p * q - r * s.
        let cross = |l: &mut Self, p: V, q: V, r: V, s: V| {
            let a = l.s.m.bin(c, Bin::Mul, p, q);
            let b = l.s.m.bin(c, Bin::Mul, r, s);
            l.s.m.bin(c, Bin::Sub, a, b)
        };
        let u = cross(self, cx, by, cy, bx);
        let v = cross(self, ax, cy, ay, cx);
        let w = cross(self, bx, ay, by, ax);
        let any = |l: &mut Self, p: u8| {
            let a = l.s.m.cmp(c, p, u, fzero);
            let b = l.s.m.cmp(c, p, v, fzero);
            let d = l.s.m.cmp(c, p, w, fzero);
            let a = l.s.m.bin(c, Bin::Or, a, b);
            l.s.m.bin(c, Bin::Or, a, d)
        };
        let behind = any(self, pred::OLT);
        let before = any(self, pred::OGT);
        let outside = self.s.m.bin(c, Bin::And, behind, before);
        let inside = self.s.m.bin(c, Bin::Xor, outside, on);
        let det = self.s.m.bin(c, Bin::Add, v, w);
        let det = self.s.m.bin(c, Bin::Add, u, det);
        let t = self.s.m.bin(c, Bin::Mul, u, az);
        let t2 = self.s.m.bin(c, Bin::Mul, v, bz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        let t2 = self.s.m.bin(c, Bin::Mul, w, cz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        // The distance is not negative: the numerator has the
        // denominator's sign (or is 0). Ordered compares: a denominator
        // of 0 or a NaN is a miss.
        let front = self.s.m.cmp(c, pred::OGT, det, fzero);
        let front_ahead = self.s.m.cmp(c, pred::OGE, t, fzero);
        let front = self.s.m.bin(c, Bin::And, front, front_ahead);
        let back = self.s.m.cmp(c, pred::OLT, det, fzero);
        let back_ahead = self.s.m.cmp(c, pred::OLE, t, fzero);
        let back = self.s.m.bin(c, Bin::And, back, back_ahead);
        let ahead = self.s.m.bin(c, Bin::Or, front, back);
        let hit = self.s.m.bin(c, Bin::And, inside, ahead);
        let miss = bvh::MISS.map(|f| self.s.m.f32(f.to_bits()));
        let out = [t, det, v, w];
        std::array::from_fn(|n| {
            let f = self.s.m.select(c, hit, out[n], miss[n]);
            self.as_int(f)
        })
    }
}

/// (#127) Whether a candidate stream commits its opaque candidates (`DILIH_DXR_STREAM_COMMIT=1`;
/// off unless set): see [`Lower::bvh_spliced_next`].
fn stream_commit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_DXR_STREAM_COMMIT").is_ok_and(|v| v == "1"))
}
