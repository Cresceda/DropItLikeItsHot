//! A lowered mesh program made a compute program (`emit::mesh_fallback`, for cards without
//! mesh shaders): the four operations that hand a mesh program's outputs to the rasteriser
//! become stores into a raw buffer of ours, at places a vertex program of ours reads them
//! back from ([`MeshLayout`]).
//!
//! | mesh operation                                   | becomes                                  |
//! |--------------------------------------------------|------------------------------------------|
//! | `setMeshOutputCounts(vertices, primitives)`      | the group's two counts                   |
//! | `emitIndices(primitive, i0, i1, i2)`             | the primitive's corners, ten bits each   |
//! | `storeVertexOutput(element, 0, column, v, n)`    | vertex `n`'s dword of that column        |
//! | `storePrimitiveOutput(element, 0, column, v, n)` | primitive `n`'s dword of that column     |
//!
//! Everything else of the module stays as lowered: the thread group, its shared memory and
//! barriers, the group id, every read. A lane writes vertex `n` and primitive `n` of its own
//! group alone (and the primitives `n + lanes, ...` it culls on entry), so no two threads
//! store to one place; the counts every lane stores are one value.

use super::super::mesh_fallback::MeshLayout;
use super::{Attr, Bin, Cast, Module, Op, V};

/// Where a module's mesh outputs go.
pub(crate) struct Rewrite<'a> {
    /// The buffer: an annotated handle of a raw unordered view, made in the entry block.
    pub handle: V,
    /// The byte the group's record begins at, made in the entry block.
    pub base: V,
    pub layout: &'a MeshLayout,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Out {
    Counts,
    Indices,
    Vertex,
    Primitive,
}

fn out_of(name: &str) -> Option<Out> {
    let name = name.strip_prefix("dx.op.")?;
    if name == "setMeshOutputCounts" {
        Some(Out::Counts)
    } else if name == "emitIndices" {
        Some(Out::Indices)
    } else if name.starts_with("storeVertexOutput.") {
        Some(Out::Vertex)
    } else if name.starts_with("storePrimitiveOutput.") {
        Some(Out::Primitive)
    } else {
        None
    }
}

/// Stores of one element of one vertex or primitive that follow each other in a block: one
/// store of up to four dwords.
struct Run {
    primitive: bool,
    element: usize,
    index: V,
    values: [Option<V>; 4],
}

impl Module {
    /// The instructions in the body of `block`.
    pub(crate) fn body_len(&self, block: usize) -> usize {
        self.blocks[block].body.len()
    }

    /// The instructions of `block` from the `from`th on come first, in their order (they read
    /// nothing the others make).
    pub(crate) fn bring_forward(&mut self, block: usize, from: usize) {
        self.blocks[block].body.rotate_left(from);
    }

    /// The mesh output operation instruction `i` is, with its arguments (the opcode first).
    fn mesh_out(&self, i: u32) -> Option<(Out, &[V])> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        Some((out_of(&self.funcs[*f as usize].name)?, args))
    }

    /// Whether every mesh output operation of the module is one [`Module::mesh_to_buffer`]
    /// takes: constant elements and columns the layout has, row 0.
    pub(crate) fn mesh_outputs_fit(&self, layout: &MeshLayout) -> bool {
        let k = |v: V| self.int_value(v);
        self.blocks.iter().flat_map(|b| &b.body).all(|&i| match self.mesh_out(i) {
            None => true,
            Some((Out::Counts, args)) => args.len() == 3,
            Some((Out::Indices, args)) => args.len() == 5,
            Some((kind, args)) => {
                let elements = if kind == Out::Primitive { &layout.primitive } else { &layout.vertex };
                args.len() == 6
                    && k(args[2]) == Some(0)
                    && matches!(
                        (k(args[1]), k(args[3])),
                        (Some(e), Some(c)) if elements.get(e as usize).is_some_and(|el| (0..i64::from(el.0.cols)).contains(&c))
                    )
            }
        })
    }

    /// Every mesh output operation of the module as stores into the buffer of `r` (see the
    /// module notes); the operations' declarations leave the module. For a module
    /// [`Module::mesh_outputs_fit`] took.
    pub(crate) fn mesh_to_buffer(&mut self, r: &Rewrite) {
        let l = r.layout;
        for b in 0..self.blocks.len() {
            let old = std::mem::take(&mut self.blocks[b].body);
            let mut run: Option<Run> = None;
            for i in old {
                let Some((kind, args)) = self.mesh_out(i) else {
                    self.blocks[b].body.push(i);
                    continue;
                };
                let args = args.to_vec();
                // (It leaves its block: as a call of `main`, function 0, whatever becomes of
                // the declarations' numbers, since the clean-up looks at every instruction.)
                self.insts[i as usize].op = Op::Call(0, Vec::new());
                match kind {
                    Out::Counts => {
                        self.flush(b, r, run.take());
                        // (the primitives first: what the vertex program asks)
                        self.store_words(b, r.handle, r.base, &[args[2], args[1]]);
                    }
                    Out::Indices => {
                        self.flush(b, r, run.take());
                        let corners = self.corners(b, [args[2], args[3], args[4]]);
                        let at = self.record_byte(b, r.base, args[1], l.primitive_dwords * 4, l.primitives_at() * 4);
                        self.store_words(b, r.handle, at, &[corners]);
                    }
                    Out::Vertex | Out::Primitive => {
                        let primitive = kind == Out::Primitive;
                        let element = self.int_value(args[1]).unwrap_or(0) as usize;
                        let column = self.int_value(args[3]).unwrap_or(0) as usize;
                        let joins = run.as_ref().is_some_and(|run| {
                            run.primitive == primitive && run.element == element && run.index == args[5] && run.values[column].is_none()
                        });
                        if !joins {
                            self.flush(b, r, run.take());
                            run = Some(Run { primitive, element, index: args[5], values: [None; 4] });
                        }
                        if let Some(run) = &mut run {
                            run.values[column] = Some(args[4]);
                        }
                    }
                }
            }
            self.flush(b, r, run.take());
        }
        self.drop_mesh_outputs();
    }

    /// The stores of `run`: each stretch of columns that follow each other as one store.
    fn flush(&mut self, block: usize, r: &Rewrite, run: Option<Run>) {
        let Some(run) = run else { return };
        let l = r.layout;
        let (stride, first) = if run.primitive {
            (l.primitive_dwords, l.primitives_at() + l.primitive[run.element].1)
        } else {
            (l.vertex_dwords, l.vertices_at() + l.vertex[run.element].1)
        };
        let mut column = 0;
        while column < 4 {
            let n = run.values[column..].iter().take_while(|v| v.is_some()).count();
            if n == 0 {
                column += 1;
                continue;
            }
            let values: Vec<V> = run.values[column..column + n].iter().flatten().copied().collect();
            let at = self.record_byte(block, r.base, run.index, stride * 4, (first + column as u32) * 4);
            self.store_words(block, r.handle, at, &values);
            column += n;
        }
    }

    /// `base + index * stride + plus`, in bytes.
    fn record_byte(&mut self, block: usize, base: V, index: V, stride: u32, plus: u32) -> V {
        let (stride, plus) = (self.i32(stride), self.i32(plus));
        let within = self.bin(block, Bin::Mul, index, stride);
        let record = self.bin(block, Bin::Add, base, within);
        self.bin(block, Bin::Add, record, plus)
    }

    /// A primitive's three corners in one dword, ten bits each (the indices are nine bits at
    /// most); a culled primitive's (all corners 0) is 0.
    fn corners(&mut self, block: usize, [a, b, c]: [V; 3]) -> V {
        if [a, b, c].iter().all(|&v| self.int_value(v) == Some(0)) {
            return self.i32(0);
        }
        let (ten, twenty) = (self.i32(10), self.i32(20));
        let b = self.bin(block, Bin::Shl, b, ten);
        let c = self.bin(block, Bin::Shl, c, twenty);
        let low = self.bin(block, Bin::Or, a, b);
        self.bin(block, Bin::Or, low, c)
    }

    /// Stores `values` (one to four dwords, floats by their bits) at byte `at` of the raw
    /// buffer `handle`.
    fn store_words(&mut self, block: usize, handle: V, at: V, values: &[V]) {
        let (i32t, f32t, void) = (self.int(32), self.float(), self.void());
        let undef = self.undef(i32t);
        let mut words = [undef; 4];
        for (word, &v) in words.iter_mut().zip(values) {
            *word = if self.type_of(v) == f32t { self.cast(block, Cast::Bitcast, v, i32t) } else { v };
        }
        let mask = self.i8((1u8 << values.len().min(4)) - 1);
        let align = self.i32(4);
        let [x, y, z, w] = words;
        self.dx(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[handle, at, undef, x, y, z, w, mask, align]);
    }

    /// Calls `dx.op.<name>` with `opcode` and `args` (as `Shader::op` does).
    fn dx(&mut self, block: usize, name: &str, attr: Attr, ret: super::Ty, opcode: u32, args: &[V]) -> V {
        let mut params = vec![self.int(32)];
        params.extend(args.iter().map(|&a| self.type_of(a)));
        let fty = self.func_ty(ret, params);
        self.ptr(fty);
        let f = self.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![self.i32(opcode)];
        all.extend(args);
        self.call(block, f, all)
    }

    /// The declarations of the mesh output operations leave the module, which calls none of
    /// them any more (the validator refuses an external function nothing uses, and these in a
    /// compute program); the others keep their order, so `main` stays function 0.
    fn drop_mesh_outputs(&mut self) {
        let gone: Vec<bool> = self.funcs.iter().map(|f| out_of(&f.name).is_some()).collect();
        if !gone.iter().any(|&g| g) {
            return;
        }
        let mut new = vec![u32::MAX; gone.len()];
        for (next, (old, _)) in gone.iter().enumerate().filter(|g| !*g.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            !gone[old - 1]
        });
        self.func_ids = self.funcs.iter().enumerate().map(|(i, f)| (f.name.clone(), i as u32)).collect();
        // (An instruction that left its block keeps a stale number: nothing reads it again.)
        for inst in &mut self.insts {
            if let Op::Call(f, _) = &mut inst.op
                && !gone[*f as usize]
            {
                *f = new[*f as usize];
            }
        }
        for md in &mut self.mds {
            if let super::MdDef::Value(_, V::Func(f)) = md
                && !gone[*f as usize]
            {
                *f = new[*f as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Term;
    use super::*;
    use crate::emit::container::SigElement;

    fn element(cols: u8) -> SigElement {
        SigElement {
            name: "TEXCOORD".into(),
            index: 0,
            kind: 0,
            comp: 9,
            interp: 2,
            row: Some(0),
            col: 0,
            cols,
            usage: 0,
            half: false,
        }
    }

    /// A module of one block that calls each mesh output operation: counts, a primitive's
    /// corners, three columns of a vertex element (two that follow each other, then one after
    /// a gap), and a primitive element's column.
    fn module() -> (Module, usize, V, V) {
        let mut m = Module::default();
        let (void, i32t, f32t) = (m.void(), m.int(32), m.float());
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let handle = m.dx(b, "handle", Attr::ReadNone, i32t, 1, &[]);
        let base = m.dx(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[]);
        let lane = m.dx(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let (three, one) = (m.i32(3), m.i32(1));
        m.dx(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[three, one]);
        let (zero, two) = (m.i32(0), m.i32(2));
        m.dx(b, "emitIndices", Attr::NoUnwind, void, 169, &[lane, zero, one, two]);
        let x = m.f32(1.5f32.to_bits());
        let _ = f32t;
        for column in [0u8, 1, 3] {
            let c = m.i8(column);
            m.dx(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[one, zero, c, x, lane]);
        }
        let c0 = m.i8(0);
        m.dx(b, "storePrimitiveOutput.i32", Attr::NoUnwind, void, 172, &[zero, zero, c0, three, lane]);
        m.terminate(b, Term::Ret);
        (m, b, handle, base)
    }

    fn layout() -> MeshLayout {
        MeshLayout::of(32, 32, 32, &[element(4), element(4)], &[element(1)])
    }

    /// The names of the functions the body of `b` calls, in order.
    fn calls(m: &Module, b: usize) -> Vec<&str> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(f, _) => Some(m.funcs[*f as usize].name.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The (byte offset added last, mask) of each store of the body of `b`.
    fn stores(m: &Module, b: usize) -> Vec<(Option<i64>, i64)> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.rawBufferStore.i32" => {
                    let plus = match args[2] {
                        V::Inst(at) => match m.insts[at as usize].op {
                            Op::Bin(Bin::Add, _, k) => m.int_value(k),
                            _ => None,
                        },
                        _ => None,
                    };
                    Some((plus, m.int_value(args[8]).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn mesh_outputs_become_stores_at_their_places() {
        let (mut m, b, handle, base) = module();
        let l = layout();
        assert!(m.mesh_outputs_fit(&l));
        m.mesh_to_buffer(&Rewrite { handle, base, layout: &l });
        let names = calls(&m, b);
        assert!(names.iter().all(|n| out_of(n).is_none()), "{names:?}");
        assert!(m.funcs.iter().all(|f| out_of(&f.name).is_none()), "a declaration nothing calls");
        assert_eq!(m.funcs[0].name, "main");
        // The counts at the record's start (no offset added), the corners at the primitive
        // records, the vertex element's columns 0-1 as one store and column 3 as another
        // (the second element: after the first's four dwords), the primitive's column after
        // its corners.
        let (prims, verts) = (i64::from(l.primitives_at()) * 4, i64::from(l.vertices_at()) * 4);
        assert_eq!(
            stores(&m, b),
            [(None, 3), (Some(prims), 1), (Some(verts + 16), 3), (Some(verts + 16 + 12), 1), (Some(prims + 4), 1)]
        );
        // What is left still writes: the module's bitcode is whole.
        assert!(!m.write().is_empty());
    }

    #[test]
    fn an_element_the_layout_lacks_is_refused() {
        let (m, ..) = module();
        let short = MeshLayout::of(32, 32, 32, &[element(4)], &[element(1)]);
        assert!(!m.mesh_outputs_fit(&short), "vertex element 1 of a layout with one");
        let narrow = MeshLayout::of(32, 32, 32, &[element(4), element(2)], &[element(1)]);
        assert!(!m.mesh_outputs_fit(&narrow), "column 3 of an element of two");
    }

    #[test]
    fn the_front_of_a_block() {
        let (mut m, b, ..) = module();
        let before = m.blocks[b].body.clone();
        let from = m.body_len(b) - 2;
        m.bring_forward(b, from);
        let after = &m.blocks[b].body;
        assert_eq!(after[..2], before[from..]);
        assert_eq!(after[2..], before[..from]);
    }
}
