//! (#127 DXR-2, first part) `VICTORY_DXR=1`: the instances of the title's
//! top-level builds, read from the upload memory its CPU wrote them to, as
//! the host's top level would take them, and the bottom levels they name
//! (what a host structure per bottom level would be kept for). Counted and
//! said every ten seconds with the title-memory line; nothing is built yet.
//!
//! (Part 2b) Each bottom level seen the first time is listed as triangles
//! ([`victory_shader::bvh::triangle_list`]) from what the CPU sees of title
//! memory, for the host build. That view is not current for most: the
//! builder's results stay on the card (`memory.rs`), so a static structure
//! is still packed there and a built one is the title's old bytes; those are
//! counted as unreadable.
//!
//! (Part 2c) With each line, those listed since are built on the card
//! ([`crate::dxr_build::Builder`]) and their vertices dropped.
//!
//! (Part 3) In the same list, a top level from the last instances read whose
//! bottom level is built, pointed at the host's bottom levels. Nothing
//! traces it yet.
//!
//! (DXR-3, first part) The builder compiles the shadow ray query kernel
//! ([`crate::dxr_trace::Shadows`]); the line says whether it could.
//!
//! (DXR-3, second part) The title's trace programs (`image_bvh*`), said
//! with their bindings when made (`pipeline.rs`), and their dispatches per
//! frame in a second line: what replacing them with the kernel needs.
//!
//! (DXR-3, self-check) With each top level, up to [`AIMED`] rays from just
//! above a triangle of a bottom level (moved by its instance) straight at it,
//! through the kernel; the next line says how many hit. Every one should:
//! fewer means the mirror (lists, transforms, flags, top level) is wrong.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use victory_shader::bvh::{TriangleList, node_address, triangle_list};

/// Nodes a bottom level's walk reads at most.
const NODES: usize = 1 << 14;

/// Self-check rays per top level at most.
const AIMED: usize = 64;

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn length(a: [f32; 3]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// The list's largest triangle (the self-check aims at it), if any has an area.
fn sample(vertices: &[[[f32; 3]; 3]]) -> Option<[[f32; 3]; 3]> {
    let area = |t: &[[f32; 3]; 3]| length(cross(sub(t[1], t[0]), sub(t[2], t[0])));
    vertices.iter().filter(|t| area(t).is_finite()).max_by(|a, b| area(a).total_cmp(&area(b))).copied().filter(|t| area(t) > 0.0)
}

/// Up to `most` rays (with the bottom level each is for), spread over the
/// instances a ray can see (mask set) whose bottom level has a sample: from
/// just above the middle of the sample, moved by the instance, straight at it.
fn aim(instances: &[Instance], samples: &HashMap<u64, [[f32; 3]; 3]>, most: usize) -> Vec<(u64, crate::dxr_trace::Ray)> {
    let seen: Vec<_> = instances.iter().filter(|i| i.mask != 0).filter_map(|i| Some((i, samples.get(&i.bottom)?))).collect();
    let step = seen.len().div_ceil(most.max(1)).max(1);
    seen.into_iter()
        .step_by(step)
        .filter_map(|(i, t)| {
            let m = &i.transform;
            let at = |v: [f32; 3]| -> [f32; 3] { std::array::from_fn(|r| m[4 * r] * v[0] + m[4 * r + 1] * v[1] + m[4 * r + 2] * v[2] + m[4 * r + 3]) };
            let w = t.map(at);
            let n = cross(sub(w[1], w[0]), sub(w[2], w[0]));
            let (len, edge) = (length(n), length(sub(w[1], w[0])).max(length(sub(w[2], w[0]))));
            if !(len > 0.0 && len.is_finite()) {
                return None;
            }
            let d = (0.1 * edge).max(1e-3);
            let middle: [f32; 3] = std::array::from_fn(|k| (w[0][k] + w[1][k] + w[2][k]) / 3.0);
            let up = n.map(|x| x / len);
            let origin = std::array::from_fn(|k| middle[k] + up[k] * d);
            Some((i.bottom, crate::dxr_trace::Ray { origin, tmin: 0.0, direction: up.map(|x| -x), tmax: 2.0 * d }))
        })
        .take(most)
        .collect()
}

/// One instance description, laid out as a `D3D12_RAYTRACING_INSTANCE_DESC`
/// (64 bytes; the title's have the bottom level's address in the last 8).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Instance {
    pub(crate) transform: [f32; 12],
    /// 24 bits.
    pub(crate) id: u32,
    pub(crate) mask: u8,
    /// 24 bits.
    pub(crate) contribution: u32,
    pub(crate) flags: u8,
    pub(crate) bottom: u64,
}

impl Instance {
    /// The description as `instances` reads it, naming `bottom` instead.
    pub(crate) fn desc(&self, bottom: u64) -> [u64; 8] {
        let mut w = [0u64; 8];
        for (i, t) in self.transform.iter().enumerate() {
            w[i / 2] |= u64::from(t.to_bits()) << (32 * (i % 2));
        }
        let a = self.id & 0xFF_FFFF | u32::from(self.mask) << 24;
        let b = self.contribution & 0xFF_FFFF | u32::from(self.flags) << 24;
        w[6] = u64::from(a) | u64::from(b) << 32;
        w[7] = bottom;
        w
    }
}

/// Whether GFX10 `code` tests rays against tree nodes (`image_bvh*`).
pub(crate) fn traces(code: &[u8]) -> bool {
    victory_shader::gfx10::decode(code)
        .is_ok_and(|insts| insts.iter().any(|i| i.name().is_some_and(|n| n.starts_with("image_bvh"))))
}

/// Dispatches of trace programs since the last line, by program.
static DISPATCHES: Mutex<Option<HashMap<Arc<str>, u64>>> = Mutex::new(None);

/// A dispatch of the trace program `name` (direct or indirect).
pub(crate) fn dispatched(name: &Arc<str>) {
    let mut d = DISPATCHES.lock().unwrap_or_else(|e| e.into_inner());
    *d.get_or_insert_with(HashMap::new).entry(name.clone()).or_default() += 1;
}

/// The trace dispatches since the last call, per frame, most first.
fn dispatches(frames: f64) -> String {
    said(DISPATCHES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default(), frames)
}

fn said(d: HashMap<Arc<str>, u64>, frames: f64) -> String {
    let mut d: Vec<_> = d.into_iter().collect();
    d.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if d.is_empty() {
        return "none".into();
    }
    d.iter().map(|(n, c)| format!("{n} {:.1}", *c as f64 / frames)).collect::<Vec<_>>().join(", ")
}

/// What `memory.rs` takes for a structure's address: 256-byte aligned, in
/// title memory.
fn is_structure(address: u64) -> bool {
    address & 0xFF == 0 && (1 << 32..1 << 37).contains(&address)
}

/// The instances in `words`, 8 to a description; those that name no
/// structure are passed over.
// shortcut: the title does not say how many it wrote, so this reads to the
// block's end (upload memory comes zeroed); count from the build's inputs
// when DXR-2 builds the top level.
pub(crate) fn instances(words: &[u64]) -> Vec<Instance> {
    words
        .chunks_exact(8)
        .filter(|w| is_structure(w[7]))
        .map(|w| {
            let mut transform = [0.0; 12];
            for (i, t) in transform.iter_mut().enumerate() {
                *t = f32::from_bits((w[i / 2] >> (32 * (i % 2))) as u32);
            }
            let (a, b) = (w[6] as u32, (w[6] >> 32) as u32);
            Instance {
                transform,
                id: a & 0xFF_FFFF,
                mask: (a >> 24) as u8,
                contribution: b & 0xFF_FFFF,
                flags: (b >> 24) as u8,
                bottom: w[7],
            }
        })
        .collect()
}

/// The bottom levels seen (address -> frame last named), and what came since
/// the last line.
#[derive(Default)]
pub(crate) struct Mirror {
    bottoms: HashMap<u64, u64>,
    tops: u64,
    instances: u64,
    named: u64,
    new: u64,
    /// The bottom levels that could be listed; the vertices go once built.
    pub(crate) lists: HashMap<u64, TriangleList>,
    /// Each listed one's [`sample`], kept after its vertices go.
    samples: HashMap<u64, [[f32; 3]; 3]>,
    listed: u64,
    triangles: u64,
    skipped: u64,
    truncated: u64,
    unreadable: u64,
    micros: u64,
    /// Made with the first line; `Some(None)`: the device cannot.
    builder: Option<Option<crate::dxr_build::Builder>>,
    built: u64,
    failed: u64,
    /// The instances of the last read, for the next top level; gone once built.
    // shortcut: one read's instances (a title may write several top levels a
    // frame); keep them by top level when tracing needs the right one.
    last: Vec<Instance>,
}

/// The triangles of the bottom level at `address`, if `read` (the first 28
/// dwords at a byte address) gives its header, unpacked, and its root node.
/// Header: dword 0 version 6 with marks (0x8000 bottom level, 0x100 still
/// packed), dword 12 the root's node pointer, counted from the header.
fn list(address: u64, read: &mut impl FnMut(u64) -> Option<[u32; 28]>) -> Option<TriangleList> {
    let header = read(address)?;
    if header[0] & 0xFFFF != 6 || (header[0] >> 16) & 0x8100 != 0x8000 {
        return None;
    }
    let root = header[12];
    // A node of zeros is memory nothing wrote (or the card wrote, unseen here).
    read(address.wrapping_add(node_address(0, 0, root.into()))).filter(|w| w.iter().any(|&x| x != 0))?;
    Some(triangle_list(address, root, NODES, read))
}

impl Mirror {
    /// The instances in upload memory a dispatch named, in `frame`.
    /// `read`: the first 28 dwords at a byte address of title memory, `None`
    /// where it is not mapped.
    pub(crate) fn note(&mut self, words: &[u64], frame: u64, mut read: impl FnMut(u64) -> Option<[u32; 28]>) {
        let found = instances(words);
        self.tops += 1;
        self.last.clone_from(&found);
        self.instances += found.len() as u64;
        let mut named = std::collections::HashSet::new();
        for i in &found {
            if named.insert(i.bottom) && self.bottoms.insert(i.bottom, frame).is_none() {
                self.new += 1;
                // shortcut: listed on the submitting thread, once per address
                // and at most NODES nodes; move to a worker if the line's
                // milliseconds say so.
                let started = std::time::Instant::now();
                match list(i.bottom, &mut read) {
                    Some(l) => {
                        self.listed += 1;
                        self.triangles += l.vertices.len() as u64;
                        self.skipped += u64::from(l.skipped > 0);
                        self.truncated += u64::from(l.truncated);
                        if let Some(t) = sample(&l.vertices) {
                            self.samples.insert(i.bottom, t);
                        }
                        self.lists.insert(i.bottom, l);
                    }
                    None => self.unreadable += 1,
                }
                self.micros += started.elapsed().as_micros() as u64;
            }
        }
        self.named += named.len() as u64;
    }

    /// The line, with what came since the last one over `frames` frames.
    pub(crate) fn report(&mut self, frames: f64, frame: u64) {
        self.build();
        let recent = self.bottoms.values().filter(|&&f| frame.wrapping_sub(f) < 600).count();
        tracing::info!(
            "dxr: per frame {:.1} reads of instance memory (once per list and page), {:.0} instances, {:.0} bottom levels named; {} bottom levels new since the last line, {} in all, {} named in the last 600 frames; of the new, {} listed with {} triangles ({} with pointers skipped, {} cut at {} nodes) and {} unreadable from the CPU's view, in {:.1} ms; on the card {} built ({} failed) since, {} in all, {} KiB ({} compacted, {} KiB saved); top level {}; ray query {} (VICTORY_DXR=1)",
            self.tops as f64 / frames,
            self.instances as f64 / frames,
            self.named as f64 / frames,
            self.new,
            self.bottoms.len(),
            recent,
            self.listed,
            self.triangles,
            self.skipped,
            self.truncated,
            NODES,
            self.unreadable,
            self.micros as f64 / 1000.0,
            self.built,
            self.failed,
            self.builder.iter().flatten().map(|b| b.built.len()).sum::<usize>(),
            self.builder.iter().flatten().map(|b| b.bytes()).sum::<u64>() >> 10,
            self.builder.iter().flatten().map(|b| b.compacted.0).sum::<u64>(),
            self.builder.iter().flatten().map(|b| b.compacted.1).sum::<u64>() >> 10,
            match self.builder.iter().flatten().find_map(|b| b.top.as_ref()) {
                Some(t) => format!("{} instances, {} KiB", t.instances, t.bytes >> 10),
                None => "none".into(),
            },
            match self.builder.iter_mut().flatten().next().map(|b| (&b.query, b.checked.take())) {
                Some((Ok(_), Some((hit, of)))) => format!("ready, self-check {hit} of {of} rays at listed triangles hit"),
                Some((Ok(_), None)) => "ready, no self-check since".into(),
                Some((Err(e), _)) => format!("none ({e})"),
                None => "none (no host builds)".into(),
            }
        );
        tracing::info!("dxr: trace dispatches per frame: {} (VICTORY_DXR=1)", dispatches(frames));
        (self.tops, self.instances, self.named, self.new) = (0, 0, 0, 0);
        (self.listed, self.triangles, self.skipped, self.truncated, self.unreadable, self.micros) = (0, 0, 0, 0, 0, 0);
        (self.built, self.failed) = (0, 0);
    }

    /// Builds the lists that still have vertices and a top level of the last
    /// instances, unless the last run is on the card.
    fn build(&mut self) {
        if self.last.is_empty() && self.lists.values().all(|l| l.vertices.is_empty()) {
            return;
        }
        let builder = self.builder.get_or_insert_with(|| crate::host::host().and_then(|h| crate::dxr_build::Builder::new(&h.device)));
        let Some(builder) = builder.as_mut() else { return };
        let ready = self.lists.iter().filter(|(_, l)| !l.vertices.is_empty()).map(|(&a, l)| (a, &l.vertices[..]));
        let rays = aim(&self.last, &self.samples, AIMED);
        if let Some((built, failed)) = builder.build(ready, &self.last, &rays) {
            self.last.clear();
            self.built += built;
            self.failed += failed;
            // Failed ones are not tried again; their count says so.
            self.lists.values_mut().for_each(|l| l.vertices = Vec::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn programs_that_test_nodes_trace() {
        let end = 0xBF81_0000; // s_endpgm
        // image_bvh_intersect_ray v[13:16], [v1, v3 .. v12], s[12:15]
        let bvh = [0xF198_9F07, 0x0003_0D01, 0x0605_0403, 0x0A09_0807, 0x0000_0C0B];
        let mut words = bvh.to_vec();
        words.push(end);
        assert!(traces(&code(&words)));
        assert!(!traces(&code(&[0xBE94_037E, end]))); // s_mov_b32 s20, exec_lo
    }

    #[test]
    fn trace_dispatches_are_said_per_frame_most_first() {
        let d = HashMap::from([(Arc::from("shadow:CS_Trace_1 aa"), 1), (Arc::from("probe:CS_Trace_2 bb"), 3)]);
        assert_eq!(said(d, 2.0), "probe:CS_Trace_2 bb 1.5, shadow:CS_Trace_1 aa 0.5");
        assert_eq!(said(HashMap::new(), 2.0), "none");
    }

    fn record(id: u32, mask: u8, flags: u8, bottom: u64) -> [u64; 8] {
        let one = 1f32.to_bits() as u64;
        let two = 2f32.to_bits() as u64;
        // Rows of a 3x4: identity with a translation of 2 in x.
        [one, two << 32, one << 32, 0, 0, one, u64::from(id | u32::from(mask) << 24) | u64::from(7 | u32::from(flags) << 24) << 32, bottom]
    }

    #[test]
    fn self_check_rays_come_down_onto_each_sample_where_its_instance_put_it() {
        let words: Vec<u64> = [record(0, 1, 0, 0x1_0000_0000), record(1, 0, 0, 0x1_0000_0000), record(2, 1, 0, 0x1_0000_0200), record(3, 1, 0, 0x1_0000_0000)].concat();
        let found = instances(&words);
        let small = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let big = [[0.0, 0.0, 0.0], [3.0, 0.0, 0.0], [0.0, 3.0, 0.0]];
        assert_eq!(sample(&[small, [[0.0; 3]; 3], big]), Some(big));
        assert_eq!(sample(&[[[1.0; 3]; 3]]), None, "no area");
        let samples = HashMap::from([(0x1_0000_0000, small)]);
        // Mask 0 and no sample (0x1_0000_0200) are passed over: two instances left.
        let rays = aim(&found, &samples, 64);
        assert_eq!(rays.len(), 2);
        let (bottom, r) = rays[0];
        assert_eq!(bottom, 0x1_0000_0000);
        // Moved 2 in x; 0.1 of the longest edge above the middle, facing down, reaching twice that.
        let d = 0.1f32;
        for (got, want) in r.origin.iter().zip([2.0 + 1.0 / 3.0, 1.0 / 3.0, d]) {
            assert!((got - want).abs() < 1e-6, "{:?}", r.origin);
        }
        assert_eq!((r.direction, r.tmin), ([0.0, 0.0, -1.0], 0.0));
        assert!((r.tmax - 2.0 * d).abs() < 1e-6);
        assert_eq!(aim(&found, &samples, 1).len(), 1, "at most `most`");
        assert!(aim(&found, &HashMap::new(), 64).is_empty());
    }

    #[test]
    fn instances_are_read_as_d3d12_descriptions() {
        let mut words = record(0x12_3456, 0xAB, 4, 0x1_2345_6700).to_vec();
        words.extend([0; 8]);
        words.extend(record(1, 1, 0, 0x2_0000_0000));
        let found = instances(&words);
        assert_eq!(found.len(), 2);
        let i = found[0];
        assert_eq!(i.transform, [1.0, 0.0, 0.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert_eq!((i.id, i.mask, i.contribution, i.flags, i.bottom), (0x12_3456, 0xAB, 7, 4, 0x1_2345_6700));
        assert_eq!(found[1].bottom, 0x2_0000_0000);
    }

    #[test]
    fn a_description_reads_back_as_written() {
        let words = record(0x12_3456, 0xAB, 4, 0x1_2345_6700);
        let i = instances(&words)[0];
        assert_eq!(i.desc(i.bottom), words);
        assert_eq!(i.desc(0xDEAD_0000)[..7], words[..7]);
        assert_eq!(i.desc(0xDEAD_0000)[7], 0xDEAD_0000);
    }

    #[test]
    fn records_naming_no_structure_are_passed_over() {
        let mut words = record(1, 1, 0, 0x1_0000_0010).to_vec(); // not 256-byte aligned
        words.extend(record(1, 1, 0, 1 << 40)); // past title memory
        words.extend(record(1, 1, 0, 0x1_0000_0000));
        words.extend([5; 3]); // a part record at the end
        assert_eq!(instances(&words).len(), 1);
    }

    #[test]
    fn bottom_levels_are_counted_once_each() {
        let mut m = Mirror::default();
        let mut words = record(0, 1, 0, 0x1_0000_0000).to_vec();
        words.extend(record(1, 1, 0, 0x1_0000_0000));
        words.extend(record(2, 1, 0, 0x1_0000_0100));
        m.note(&words, 10, |_| None);
        m.note(&words[..8], 11, |_| None);
        assert_eq!((m.tops, m.instances, m.named, m.new, m.bottoms.len()), (2, 4, 3, 2, 2));
        m.report(2.0, 11);
        assert_eq!((m.tops, m.new, m.bottoms.len()), (0, 0, 2));
    }

    /// A bottom level at 0x1_0000_0000: header, a 32-bit box node at byte
    /// 128 with one triangle node at byte 256 under it; `packed`: the header
    /// still has the mark.
    fn tree(address: u64, packed: bool) -> Option<[u32; 28]> {
        let mut w = [0u32; 28];
        match address.checked_sub(0x1_0000_0000)? {
            0 => {
                w[0] = 6 | (0x8000 | if packed { 0x100 } else { 0 }) << 16;
                w[12] = 128 >> 3 | 5;
            }
            128 => {
                w[..4].copy_from_slice(&[256 >> 3, u32::MAX, u32::MAX, u32::MAX]);
                w[4..10].copy_from_slice(&[-1f32, -1.0, -1.0, 1.0, 1.0, 1.0].map(f32::to_bits));
            }
            256 => {
                w[3] = 1f32.to_bits();
                w[7] = 1f32.to_bits();
                w[15] = 3;
            }
            _ => return None,
        }
        Some(w)
    }

    #[test]
    fn a_new_bottom_level_is_listed_once_and_one_not_readable_is_counted() {
        let mut m = Mirror::default();
        let mut words = record(0, 1, 0, 0x1_0000_0000).to_vec();
        words.extend(record(1, 1, 0, 0x1_0000_0100)); // nothing written there
        let mut reads = 0;
        m.note(&words, 1, |a| {
            reads += 1;
            tree(a, false)
        });
        let first = reads;
        m.note(&words, 2, |a| {
            reads += 1;
            tree(a, false)
        });
        assert_eq!(reads, first, "listed once");
        assert_eq!((m.listed, m.triangles, m.skipped, m.truncated, m.unreadable), (1, 1, 0, 0, 1));
        assert_eq!(m.lists[&0x1_0000_0000].ids, vec![(256 >> 3, 3)]);
        let mut packed = Mirror::default();
        packed.note(&words[..8], 1, |a| tree(a, true));
        assert_eq!((packed.listed, packed.unreadable), (0, 1));
        // With a card that builds: built once, its vertices gone, not built again.
        m.build();
        if m.builder.as_ref().is_some_and(Option::is_some) && m.failed == 0 {
            assert_eq!(m.built, 1);
            assert!(m.lists[&0x1_0000_0000].vertices.is_empty());
            // The top level names the one built of the two instances.
            assert_eq!(m.builder.as_ref().unwrap().as_ref().unwrap().top.as_ref().map(|t| t.instances), Some(1));
            assert!(m.last.is_empty());
            m.build();
            assert_eq!(m.built, 1);
        }
    }
}
