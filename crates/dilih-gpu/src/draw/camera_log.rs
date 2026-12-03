//! (`DILIH_RR_CAMERA_LOG=1`, off by default; it changes nothing the card
//! does) Where the title keeps its camera: what its constant buffers hold
//! that looks like a world-to-clip matrix, logged at DLSS Ray
//! Reconstruction's evaluation ([`evaluated`]) a few times a second, with
//! the same from the frame before.
//!
//! One cached translation of the title reads a position's origin from
//! register 13 and a matrix of row vectors from registers 22 to 25 of a
//! constant buffer. The translator declares every constant buffer as 64 KB,
//! so the size says nothing: the buffer is found by what is in it. On two
//! frames in a row of every [`EVERY`], each pipeline's first bind has the
//! constant views of its root arguments and of the first descriptors of its
//! tables read (the title's memory, as it is when the list is translated:
//! constants written later, or by the card, are not seen), and every four
//! registers in a row that [`looks_like_world_to_clip`] are kept, wherever
//! they are; c13 and c22 to c25 are printed of those buffers.
//!
//! What one run with turns of the camera is to show: which register holds
//! this frame's matrix and which the last one's (the value moves from one to
//! the other), and the world's axes (the forward, right and up of a matrix
//! in world coordinates). The pad and the mouse are not known here; the turn
//! printed is the forward direction's, from the frame before.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::{Root, State};
use crate::descriptor::View;
use crate::object::This;

/// Frames between two logged pairs (about three a second at 25 fps).
const EVERY: u64 = 8;
/// Descriptors looked at from a table's first, registers read of a buffer,
/// matrices kept a frame and buffers printed a time.
const DESCRIPTORS: u32 = 64;
const REGISTERS: usize = 80;
const KEPT: usize = 256;
const PRINTED: usize = 8;

type Register = [f32; 4];

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_RR_CAMERA_LOG"))
}

/// Whether frame `frame` is looked at: two in a row of every [`EVERY`].
fn sampled(frame: u64) -> bool {
    frame % EVERY < 2
}

/// A matrix found: where it was bound first, and what was beside it.
#[derive(Clone)]
struct Found {
    pass: std::sync::Arc<str>,
    place: String,
    address: u64,
    size: u32,
    first: usize,
    matrix: [Register; 4],
    c13: Register,
    c22: [Register; 4],
}

/// What a frame's binds held.
#[derive(Default)]
struct Frame {
    number: u64,
    pipelines: HashSet<usize>,
    buffers: HashSet<u64>,
    found: Vec<Found>,
}

/// The frame being looked at, and the one before it.
static FRAMES: Mutex<[Option<Frame>; 2]> = Mutex::new([None, None]);
/// The frame last printed: its later binds are not looked at again.
static SAID: AtomicU64 = AtomicU64::new(u64::MAX);

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The first three rows' column `c`: what a direction is multiplied with.
fn column(m: &[Register; 4], c: usize) -> [f32; 3] {
    [m[0][c], m[1][c], m[2][c]]
}

/// Whether `m` (row vectors: a position times it is clip space) can be a
/// perspective world-to-clip matrix: its w column is a unit direction (the
/// camera's forward), its x and y columns are of some length and square to
/// it and to each other, but for a jitter.
fn looks_like_world_to_clip(m: &[Register; 4]) -> bool {
    if !m.iter().flatten().all(|v| v.is_finite()) {
        return false;
    }
    let (x, y, w) = (column(m, 0), column(m, 1), column(m, 3));
    let (lx, ly) = (dot(x, x).sqrt(), dot(y, y).sqrt());
    (dot(w, w) - 1.0).abs() < 0.01
        && (0.1..100.0).contains(&lx)
        && (0.1..100.0).contains(&ly)
        && dot(x, w).abs() < 0.02 * lx
        && dot(y, w).abs() < 0.02 * ly
        && dot(x, y).abs() < 0.02 * lx * ly
}

/// The four registers from `first` on, whole or (the other way the title may
/// store it) as columns.
fn matrices(registers: &[Register], first: usize) -> Option<[([Register; 4], bool); 2]> {
    let rows: [Register; 4] = registers.get(first..first + 4)?.try_into().ok()?;
    let columns = std::array::from_fn(|r| std::array::from_fn(|c| rows[c][r]));
    Some([(rows, false), (columns, true)])
}

/// Degrees between two unit directions.
fn degrees(a: [f32; 3], b: [f32; 3]) -> f32 {
    dot(a, b).clamp(-1.0, 1.0).acos().to_degrees()
}

/// `len` registers of title memory at `address`, as far as `size` goes.
fn read(address: u64, size: u32) -> Option<Vec<Register>> {
    let count = (size as usize / 16).min(REGISTERS);
    let mut bytes = vec![0u8; count * 16];
    (count >= 4 && address != 0 && crate::host::read_into(address as *const u8, &mut bytes)).then(|| {
        bytes
            .chunks_exact(16)
            .map(|r| std::array::from_fn(|i| f32::from_le_bytes([r[4 * i], r[4 * i + 1], r[4 * i + 2], r[4 * i + 3]])))
            .collect()
    })
}

/// A pipeline of the title was bound with the arguments of `state`.
pub(super) fn bound(state: &State, compute: bool) {
    if !on() {
        return;
    }
    let number = crate::frame::current();
    if !sampled(number) || SAID.load(Relaxed) == number {
        return;
    }
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    if frames[0].as_ref().is_none_or(|f| f.number != number) {
        let last = frames[0].replace(Frame { number, ..Frame::default() });
        frames[1] = last;
    }
    let Some(frame) = frames[0].as_mut() else { return };
    if frame.found.len() >= KEPT || !frame.pipelines.insert(state.pipeline) {
        return;
    }
    let mut look = |address: u64, size: u32, place: &dyn Fn() -> String| {
        if !frame.buffers.insert(address) {
            return;
        }
        let Some(registers) = read(address, size) else { return };
        let at = |i: usize| registers.get(i).copied().unwrap_or([f32::NAN; 4]);
        for first in 0..registers.len() {
            let Some(forms) = matrices(&registers, first) else { break };
            for (matrix, turned) in forms {
                if frame.found.len() < KEPT && looks_like_world_to_clip(&matrix) {
                    frame.found.push(Found {
                        pass: crate::pipeline::prof_label(state.pipeline as This),
                        place: format!("{}{}", place(), if turned { " (as columns)" } else { "" }),
                        address,
                        size,
                        first,
                        matrix,
                        c13: at(13),
                        c22: [at(22), at(23), at(24), at(25)],
                    });
                }
            }
        }
    };
    let stage = if compute { "compute" } else { "graphics" };
    for (slot, root) in state.roots_ref(compute).iter().enumerate() {
        match root {
            // (A root view has no size: what the look reads, if it is there.)
            Root::View(address) => look(*address, (REGISTERS * 16) as u32, &|| format!("{stage} root view {slot}")),
            Root::Table(handle) => {
                let Some(heap) = state.heap_of(*handle).filter(|h| !h.samplers()) else { continue };
                let Some(start) = heap.index(*handle) else { continue };
                for i in 0..DESCRIPTORS {
                    let Some(handle) = heap.handle(start + i) else { break };
                    if let Some(View::Constant(address, size)) = crate::descriptor::view(handle) {
                        look(address, size, &|| format!("{stage} table {slot} descriptor {i}"));
                    }
                }
            }
            Root::None | Root::Constants(_) => {}
        }
    }
}

/// Ray reconstruction evaluated with `jitter`: on the second frame of a
/// pair, what both frames' binds held.
pub(crate) fn evaluated(jitter: [f32; 2]) {
    if !on() {
        return;
    }
    let now = crate::frame::current();
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    if frames[0].as_ref().is_none_or(|f| f.number % EVERY != 1) {
        return;
    }
    let [Some(this), before] = std::mem::take(&mut *frames) else { return };
    SAID.store(this.number, Relaxed);
    drop(frames);
    let before = before.filter(|b| b.number + 1 == this.number);
    tracing::info!(
        evaluated_in = now,
        frame = this.number,
        frame_before = ?before.as_ref().map(|b| b.number),
        ?jitter,
        pipelines = this.pipelines.len(),
        buffers = this.buffers.len(),
        matrices = this.found.len(),
        "RR camera log: constant buffers looked at, and four registers in a row that can be a world-to-clip matrix"
    );
    let older = before.as_ref().map_or(&[][..], |b| &b.found[..]);
    let mut said: Vec<(usize, [Register; 4])> = Vec::new();
    for f in &this.found {
        // (The same values are bound in many places: the first.)
        if said.len() >= PRINTED || said.contains(&(f.first, f.matrix)) {
            continue;
        }
        said.push((f.first, f.matrix));
        let last = older.iter().find(|o| o.first == f.first && o.pass == f.pass && o.place == f.place);
        // Registers that held this very matrix the frame before: this one is
        // then the last frame's.
        let was_at: Vec<usize> = older.iter().filter(|o| o.matrix == f.matrix).map(|o| o.first).collect();
        let forward = column(&f.matrix, 3);
        tracing::info!(
            pass = %f.pass,
            place = %f.place,
            address = format_args!("{:#x}", f.address),
            size = f.size,
            registers = format_args!("c{}..c{}", f.first, f.first + 3),
            matrix = ?f.matrix,
            right_times_scale = ?column(&f.matrix, 0),
            up_times_scale = ?column(&f.matrix, 1),
            ?forward,
            turned_degrees = ?last.map(|o| degrees(column(&o.matrix, 3), forward)),
            matrix_before = ?last.map(|o| o.matrix),
            same_values_before_at = ?was_at.iter().take(4).collect::<Vec<_>>(),
            c13 = ?f.c13,
            c13_before = ?last.map(|o| o.c13),
            c22_to_25 = ?f.c22,
            c22_to_25_before = ?last.map(|o| o.c22),
            "RR camera log: a candidate"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Row vectors: the camera at `eye`, turned by `yaw` about y, depth
    /// inverted and endless.
    fn world_to_clip(yaw: f32, eye: [f32; 3], jitter: f32) -> [Register; 4] {
        let (s, c) = yaw.sin_cos();
        let (right, up, forward) = ([c, 0.0, -s], [0.0, 1.0, 0.0], [s, 0.0, c]);
        let (sx, sy) = (2.3, 4.1);
        let row = |r: usize| [right[r] * sx + forward[r] * jitter, up[r] * sy, 0.0, forward[r]];
        let t = [-dot(right, eye) * sx, -dot(up, eye) * sy, 0.15, -dot(forward, eye)];
        [row(0), row(1), row(2), t]
    }

    #[test]
    fn a_world_to_clip_matrix_is_told() {
        for yaw in [0.0, 0.7, 3.0] {
            let m = world_to_clip(yaw, [100.0, -20.0, 3.0], 0.0005);
            assert!(looks_like_world_to_clip(&m));
        }
        let identity = std::array::from_fn(|r| std::array::from_fn(|c| f32::from(u8::from(r == c))));
        assert!(!looks_like_world_to_clip(&identity));
        assert!(!looks_like_world_to_clip(&[[0.0; 4]; 4]));
        assert!(!looks_like_world_to_clip(&[[f32::NAN; 4]; 4]));
    }

    #[test]
    fn it_is_found_at_its_register_either_way() {
        let m = world_to_clip(0.4, [5.0, 6.0, 7.0], 0.0);
        let mut registers = vec![[0.0; 4]; 30];
        registers[22..26].copy_from_slice(&m);
        let hits = |r: &[Register]| -> Vec<(usize, bool)> {
            (0..r.len())
                .filter_map(|i| Some((i, matrices(r, i)?)))
                .flat_map(|(i, forms)| forms.into_iter().filter(|(m, _)| looks_like_world_to_clip(m)).map(move |(_, t)| (i, t)))
                .collect()
        };
        assert_eq!(hits(&registers), vec![(22, false)]);
        let turned: [Register; 4] = std::array::from_fn(|r| std::array::from_fn(|c| m[c][r]));
        registers[22..26].copy_from_slice(&turned);
        assert!(hits(&registers).contains(&(22, true)));
        assert!(matrices(&registers, 27).is_none());
    }

    #[test]
    fn turns_are_in_degrees_and_two_frames_in_eight_are_looked_at() {
        let forward = |yaw| column(&world_to_clip(yaw, [0.0; 3], 0.0), 3);
        assert!((degrees(forward(0.0), forward(0.1)) - 5.7296).abs() < 0.01);
        assert_eq!((0..16).filter(|&f| sampled(f)).collect::<Vec<_>>(), vec![0, 1, 8, 9]);
    }
}
