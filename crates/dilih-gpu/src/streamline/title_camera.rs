//! (`DILIH_DLSS_CAMERA=1`, off by default; live) The title's own camera for
//! Streamline's constants, read from the constant buffer it keeps a view's
//! matrices in, in place of the placeholders of [`plan::Camera::constants`]
//! (an identity view, no camera motion).
//!
//! ## The buffer
//!
//! 480 bytes, 30 registers, row vectors throughout (`position * matrix`).
//! Read from `DILIH_RR_CAMERA_LOG`'s lines of one run with turns and a walk;
//! what each register is follows from the values, no shader was looked at:
//!
//! - c0 to c3: world to view, a rotation alone (the world's origin is at
//!   this frame's camera); the view looks down -z (x right, y up).
//! - c4 to c7: view to clip. c4.x and c5.y the scales, c6 the jitter (x, y),
//!   `near / (far - near)` and -1, c7.z `far * near / (far - near)`: inverted
//!   depth.
//! - c13: the camera's position in its 32-unit cell of the world (z up), the
//!   cell in the two halves of w's bits (x low, y high; inferred from other
//!   buffers' world positions).
//! - c14 to c17: last frame's world to view, its origin still at *this*
//!   frame's camera: c17 holds the camera's move. c18 to c21: last frame's
//!   view to clip, with *this* frame's jitter.
//! - c22 to c25: c0..c3 times c4..c7. c26 to c29: c14..c17 times c18..c21.
//!
//! c0, c8 to c12 and c14 were not seen; the two products tie c0 and c14 down.
//!
//! ## Finding it
//!
//! The title writes it to new memory every frame (several times, with the
//! views of shadows, culling and reflections in buffers of the same layout)
//! and makes constant buffer views of it: the addresses of views of that
//! size are kept ([`viewed`], a compare for every other view). At the
//! upscaling, the buffers viewed since the one found last are looked at, in
//! order, for the first whose projection is the one the upscaling names: its
//! jitter, its aspect and inverted depth, and its field of view and near
//! plane. The jitter tells this frame's buffer from the next ones', which the
//! title may have written already. What is found must keep the layout's two
//! products, or it is passed over (memory being written again).

use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::Mutex;
use std::time::Instant;

use super::{abi, plan};

/// The size of the title's view constants, as it makes their views.
const SIZE: u32 = 480;
const REGISTERS: usize = SIZE as usize / 16;
type Register = [f32; 4];
type Matrix = [[f64; 4]; 4];

/// Where the registers are (see the module's notes).
const VIEW: usize = 0;
const PROJECTION: usize = 4;
const POSITION: usize = 13;
const LAST_VIEW: usize = 14;
const LAST_PROJECTION: usize = 18;
const PRODUCT: usize = 22;
const LAST_PRODUCT: usize = 26;

/// The world's cell, in the title's units (metres).
const CELL: f64 = 32.0;

/// More than this in one frame is a cut: the title's right stick at its
/// limit turned 11 degrees a frame at 12 fps.
const CUT_DEGREES: f64 = 60.0;
const CUT_MOVE: f64 = 20.0;
/// The title's last frame and the one we were given last are the same camera
/// up to this (degrees, metres).
const SAME_DEGREES: f64 = 2.0;
const SAME_MOVE: f64 = 0.5;

/// With this many upscalings in a row without it, it is looked for at every
/// [`SELDOM`]th only.
const GIVEN_UP: u64 = 300;
const SELDOM: u64 = 16;

/// Live: turned on mid-run, the buffers are kept from then on and found from the next
/// frame; a change resets the upscaler's history (`super::rr::inputs_changed`).
static ON: crate::live::Switch = crate::live::Switch::new("DILIH_DLSS_CAMERA", crate::live::one);

pub(super) fn on() -> bool {
    ON.on()
}

// The buffers of the size viewed, oldest first and round again; how many
// since the start; and, against the same buffer viewed for every pass, what
// was kept last of some addresses (with the frame, as memory is used again).
const KEPT: u64 = 1024;
static ADDRESSES: [AtomicU64; KEPT as usize] = [const { AtomicU64::new(0) }; KEPT as usize];
static VIEWED: AtomicU64 = AtomicU64::new(0);
static LATELY: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

/// The title made a constant buffer view of `size` bytes at `address`.
#[inline]
pub(crate) fn viewed(address: u64, size: u32) {
    if size == SIZE && on() {
        keep(address, crate::frame::current());
    }
}

fn keep(address: u64, frame: u64) {
    let key = address << 16 | frame & 0xffff;
    if LATELY[(address >> 8) as usize % LATELY.len()].swap(key, Relaxed) == key {
        return;
    }
    // (Two threads at once: the slot of the count taken is written after, so
    // a reader may see the address before in it; it is then found later or
    // passed over.)
    let at = VIEWED.fetch_add(1, AcqRel);
    ADDRESSES[(at % KEPT) as usize].store(address, Release);
}

/// The places to look at of the `end` buffers viewed: those from `from` on,
/// then the ones before it, newest first; none that was written over.
fn places(from: u64, end: u64) -> impl Iterator<Item = u64> {
    let first = end.saturating_sub(KEPT);
    let from = from.clamp(first, end);
    (from..end).chain((first..from).rev())
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

/// The inverse of a rotation and a move after it.
fn rigid_inverse(m: &Matrix) -> Matrix {
    let moved = |c: usize| -(0..3).map(|k| m[3][k] * m[c][k]).sum::<f64>();
    let row = |r: usize| [m[0][r], m[1][r], m[2][r], 0.0];
    [row(0), row(1), row(2), [moved(0), moved(1), moved(2), 1.0]]
}

fn single(m: &Matrix) -> abi::Float4x4 {
    m.map(|row| row.map(|v| v as f32))
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d: [f64; 3] = std::array::from_fn(|i| a[i] - b[i]);
    dot(d, d).sqrt()
}

/// Degrees between two unit directions (exact for small ones too).
fn degrees(a: [f64; 3], b: [f64; 3]) -> f64 {
    2.0 * (distance(a, b) / 2.0).min(1.0).asin().to_degrees()
}

/// A perspective projection of the title's.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lens {
    scale: [f64; 2],
    /// c6's x and y: the jitter.
    shift: [f64; 2],
    /// c6.z and c7.z: the clip depth is `far * near / (far - near) - d *
    /// near / (far - near)` at the distance `d`.
    slope: f64,
    offset: f64,
}

impl Lens {
    /// The projection in `rows`, if they are one with inverted depth.
    fn of(rows: &[Register]) -> Option<Lens> {
        let &[[sx, a, b, c], [d, sy, e, f], [jx, jy, slope, w], [g, h, offset, i]] = rows else { return None };
        let zeros = [a, b, c, d, e, f, g, h, i].iter().all(|v| *v == 0.0);
        let sane = zeros
            && w == -1.0
            && (0.05..100.0).contains(&sx)
            && (0.05..100.0).contains(&sy)
            && jx.abs() < 0.1
            && jy.abs() < 0.1
            && (0.0..0.5).contains(&slope)
            && (1e-4..100.0).contains(&offset);
        sane.then(|| Lens {
            scale: [sx.into(), sy.into()],
            shift: [jx.into(), jy.into()],
            slope: slope.into(),
            offset: offset.into(),
        })
    }

    fn near(&self) -> f64 {
        self.offset / (1.0 + self.slope)
    }

    fn far(&self) -> f64 {
        if self.slope > 0.0 { self.offset / self.slope } else { f64::INFINITY }
    }

    fn fov_y(&self) -> f64 {
        2.0 * (1.0 / self.scale[1]).atan()
    }

    /// The jitter in render pixels, as FidelityFX counts it (the picture is
    /// moved by it, y down).
    fn jitter(&self, render: [u32; 2]) -> [f64; 2] {
        [-self.shift[0] * f64::from(render[0]) / 2.0, self.shift[1] * f64::from(render[1]) / 2.0]
    }

    /// Whether it is the projection `camera` names.
    fn fits(&self, camera: &plan::Camera) -> Fit {
        let aspect = f64::from(camera.render[0]) / f64::from(camera.render[1].max(1));
        let jitter = self.jitter(camera.render);
        let close = |a: f64, b: f64, part: f64| (a - b).abs() <= part * b.abs();
        if !camera.depth_inverted()
            || (0..2).any(|i| (jitter[i] - f64::from(camera.jitter[i])).abs() > 0.01)
            || !close(self.scale[1] / self.scale[0], aspect, 0.01)
        {
            return Fit::No;
        }
        let near = f64::from(camera.near.min(camera.far));
        if close(self.fov_y(), camera.fov_y.into(), 0.01) && close(self.near(), near, 0.02) {
            Fit::Whole
        } else if camera.jitter != [0.0, 0.0] {
            Fit::Jitter
        } else {
            Fit::No
        }
    }

    /// Without the jitter, for a view that looks down +z.
    fn matrix(&self) -> Matrix {
        let [sx, sy] = self.scale;
        [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, -self.slope, 1.0], [0.0, 0.0, self.offset, 0.0]]
    }

    fn inverse(&self) -> Matrix {
        let [sx, sy] = self.scale;
        let o = self.offset;
        [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / o], [0.0, 0.0, 1.0, self.slope / o]]
    }
}

/// How a projection fits an upscaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    No,
    /// In jitter, aspect and depth, not in field of view or near plane.
    Jitter,
    Whole,
}

/// World to view, looking down +z (x right, y up), from the title's, which
/// looks down -z; `None` if it is no rotation (and move).
fn view_of(rows: &[Register]) -> Option<Matrix> {
    let m: Matrix = std::array::from_fn(|r| {
        let [x, y, z, w] = rows[r].map(f64::from);
        [x, y, -z, w]
    });
    let axes: [[f64; 3]; 3] = std::array::from_fn(|r| [m[r][0], m[r][1], m[r][2]]);
    let square = (0..3).all(|r| (0..3).all(|c| (dot(axes[r], axes[c]) - f64::from(u8::from(r == c))).abs() < 1e-3));
    // (The title's is right-handed; turned to look down +z it is not.)
    let [a, b, c] = axes;
    let volume = dot(a, [b[1] * c[2] - b[2] * c[1], b[2] * c[0] - b[0] * c[2], b[0] * c[1] - b[1] * c[0]]);
    let last = [m[0][3], m[1][3], m[2][3], m[3][3]] == [0.0, 0.0, 0.0, 1.0];
    (square && volume < 0.0 && last && m[3].iter().all(|v| v.is_finite())).then_some(m)
}

/// Whether `rows` is the product of the title's matrices in `view` and
/// `projection`.
fn product_holds(view: &[Register], projection: &[Register], rows: &[Register]) -> bool {
    (0..4).all(|r| {
        let largest = view[r].iter().fold(1.0f32, |m, v| m.max(v.abs()));
        (0..4).all(|c| {
            let sum: f32 = (0..4).map(|k| view[r][k] * projection[k][c]).sum();
            (sum - rows[r][c]).abs() <= 1e-4 * largest
        })
    })
}

/// One frame's camera.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Eye {
    /// World to view, the world's origin at `position` (looking down +z).
    view: Matrix,
    lens: Lens,
    /// The cell, and the place in it.
    cell: [i16; 2],
    local: [f64; 3],
}

impl Eye {
    fn axis(&self, c: usize) -> [f64; 3] {
        [self.view[0][c], self.view[1][c], self.view[2][c]]
    }

    fn position(&self) -> [f64; 3] {
        let [x, y, z] = self.local;
        [f64::from(self.cell[0]) * CELL + x, f64::from(self.cell[1]) * CELL + y, z]
    }
}

/// The main view of a frame, as the title's constants hold it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    eye: Eye,
    /// Last frame's, as the title has it: its world to view with the world's
    /// origin at this frame's camera, and its projection.
    last_view: Matrix,
    last_lens: Lens,
}

impl View {
    /// The view in a buffer's registers, if they keep the layout.
    fn of(r: &[Register; REGISTERS]) -> Option<View> {
        let part = |at: usize| &r[at..at + 4];
        let lens = Lens::of(part(PROJECTION))?;
        let last_lens = Lens::of(part(LAST_PROJECTION))?;
        let view = view_of(part(VIEW))?;
        let last_view = view_of(part(LAST_VIEW))?;
        if view[3] != [0.0, 0.0, 0.0, 1.0]
            || !product_holds(part(VIEW), part(PROJECTION), part(PRODUCT))
            || !product_holds(part(LAST_VIEW), part(LAST_PROJECTION), part(LAST_PRODUCT))
        {
            return None;
        }
        let [x, y, z, w] = r[POSITION];
        if ![x, y, z].iter().all(|v| v.is_finite()) {
            return None;
        }
        let cell = [w.to_bits() as u16 as i16, (w.to_bits() >> 16) as u16 as i16];
        Some(View { eye: Eye { view, lens, cell, local: [x, y, z].map(f64::from) }, last_view, last_lens })
    }

    /// How far the camera turned (degrees) and moved since the frame before,
    /// as the title has it.
    fn motion(&self) -> (f64, f64) {
        let forward = [self.last_view[0][2], self.last_view[1][2], self.last_view[2][2]];
        let [x, y, z, _] = self.last_view[3];
        (degrees(self.eye.axis(2), forward), dot([x, y, z], [x, y, z]).sqrt())
    }

    /// This frame's clip space to the last one's, without jitter.
    fn clip_to_last(&self) -> Matrix {
        let to_world = multiply(&self.eye.lens.inverse(), &rigid_inverse(&self.eye.view));
        multiply(&to_world, &multiply(&self.last_view, &self.last_lens.matrix()))
    }

    fn last_to_clip(&self) -> Matrix {
        let to_world = multiply(&self.last_lens.inverse(), &rigid_inverse(&self.last_view));
        multiply(&to_world, &multiply(&self.eye.view, &self.eye.lens.matrix()))
    }

    /// World to view with the world's own origin, for ray reconstruction's
    /// guides in world space.
    pub(super) fn world_to_view(&self) -> (abi::Float4x4, abi::Float4x4) {
        let position = self.eye.position();
        let mut to_world = rigid_inverse(&self.eye.view);
        to_world[3] = [position[0], position[1], position[2], 1.0];
        (single(&rigid_inverse(&to_world)), single(&to_world))
    }

    /// Puts the camera into `constants`, whose other fields stay.
    fn fill(&self, constants: &mut abi::Constants) {
        let lens = &self.eye.lens;
        let axis = |c: usize| self.eye.axis(c).map(|v| v as f32);
        constants.camera_view_to_clip = single(&lens.matrix());
        constants.clip_to_camera_view = single(&lens.inverse());
        constants.clip_to_prev_clip = single(&self.clip_to_last());
        constants.prev_clip_to_clip = single(&self.last_to_clip());
        constants.camera_pos = self.eye.position().map(|v| v as f32);
        constants.camera_right = axis(0);
        constants.camera_up = axis(1);
        constants.camera_fwd = axis(2);
        constants.camera_near = lens.near() as f32;
        constants.camera_far = if lens.far() < 1e30 { lens.far() as f32 } else { f32::MAX };
        constants.camera_fov = lens.fov_y() as f32;
        constants.camera_aspect_ratio = (lens.scale[1] / lens.scale[0]) as f32;
    }

    /// Whether the last frame's camera in here is `last`: how many degrees
    /// and metres they are apart (no distance across cells, whose places in
    /// the world are inferred).
    fn apart(&self, last: &Eye) -> (f64, f64) {
        let forward = [self.last_view[0][2], self.last_view[1][2], self.last_view[2][2]];
        let turned = degrees(forward, last.axis(2));
        if self.eye.cell != last.cell {
            return (turned, 0.0);
        }
        // Where the title has the last frame's camera, from this one's.
        let from = rigid_inverse(&self.last_view)[3];
        let there: [f64; 3] = std::array::from_fn(|i| self.eye.local[i] + from[i]);
        (turned, distance(there, last.local))
    }

    /// The check of [`View::clip_to_last`]: the most, in render pixels, that
    /// points 10 m away (the middle of the picture and near its corners) are
    /// put elsewhere by it than by `last`, the camera we were given for the
    /// frame before.
    fn error(&self, last: &Eye, render: [u32; 2]) -> f64 {
        const AWAY: f64 = 10.0;
        let lens = &self.eye.lens;
        let by_title = self.clip_to_last();
        let to_world = multiply(&lens.inverse(), &rigid_inverse(&self.eye.view));
        let (here, there) = (self.eye.position(), last.position());
        let mut moved = plan::IDENTITY.map(|row| row.map(f64::from));
        moved[3] = std::array::from_fn(|i| if i < 3 { here[i] - there[i] } else { 1.0 });
        let by_us = multiply(&multiply(&to_world, &moved), &multiply(&last.view, &last.lens.matrix()));
        [[0.0, 0.0], [0.8, 0.8], [-0.8, 0.8], [0.8, -0.8], [-0.8, -0.8]]
            .iter()
            .map(|[x, y]| {
                let clip = [x * AWAY, y * AWAY, lens.offset - lens.slope * AWAY, AWAY];
                let at = |m: &Matrix| {
                    let p: [f64; 4] = std::array::from_fn(|c| (0..4).map(|k| clip[k] * m[k][c]).sum());
                    [p[0] / p[3], p[1] / p[3]]
                };
                let (a, b) = (at(&by_title), at(&by_us));
                let pixels = |i: usize| (a[i] - b[i]) * f64::from(render[i]) / 2.0;
                pixels(0).hypot(pixels(1))
            })
            .fold(0.0, f64::max)
    }
}

/// Why the history is of another picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    /// By the title's own two cameras: too far apart for one frame.
    Jump,
    /// The title's last camera is not the one of the frame before.
    Elsewhere,
}

/// The camera of an upscaling, and whether the history before it goes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Seen {
    pub(super) view: View,
    cut: bool,
}

impl Seen {
    /// The title's own camera's turn (degrees) and move (metres) in this frame.
    pub(super) fn motion(&self) -> (f64, f64) {
        self.view.motion()
    }

    pub(super) fn fill(&self, constants: &mut abi::Constants) {
        self.view.fill(constants);
        if self.cut {
            constants.reset = abi::TRUE;
        }
    }
}

/// What the five-second line says.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Counts {
    upscalings: u64,
    found: u64,
    /// Of them with another field of view or near plane than the upscaling's.
    by_jitter: u64,
    by_title: u64,
    jumps: u64,
    elsewhere: u64,
    /// Frames the check was made on, its sum and most (pixels).
    checked: u64,
    error: f64,
    error_most: f64,
    turned_most: f64,
    moved_most: f64,
    looked_at: u64,
    micros: f64,
    viewed_before: u64,
}

/// What is known from one upscaling to the next.
struct Watch {
    /// After the buffer found last, and the jitter it was found by.
    from: u64,
    jitter: [f32; 2],
    /// The upscaling it was found for, and its camera.
    last: Option<(u64, Eye)>,
    /// Upscalings without it, and with the title's last camera elsewhere, in
    /// a row.
    missed: u64,
    elsewhere: u64,
    counts: Counts,
    since: Option<Instant>,
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());

/// The buffer at an address, from its byte `skip` on.
type Read<'a> = &'a dyn Fn(u64, usize, &mut [u8]) -> bool;

fn registers<const N: usize>(read: Read, address: u64, first: usize) -> Option<[Register; N]> {
    let mut bytes = [[0u8; 16]; N];
    read(address, first * 16, bytes.as_flattened_mut()).then(|| {
        bytes.map(|r| std::array::from_fn(|i| f32::from_le_bytes([r[4 * i], r[4 * i + 1], r[4 * i + 2], r[4 * i + 3]])))
    })
}

impl Watch {
    const fn new() -> Self {
        Watch {
            from: 0,
            jitter: [0.0; 2],
            last: None,
            missed: 0,
            elsewhere: 0,
            counts: Counts {
                upscalings: 0,
                found: 0,
                by_jitter: 0,
                by_title: 0,
                jumps: 0,
                elsewhere: 0,
                checked: 0,
                error: 0.0,
                error_most: 0.0,
                turned_most: 0.0,
                moved_most: 0.0,
                looked_at: 0,
                micros: 0.0,
                viewed_before: 0,
            },
            since: None,
        }
    }

    /// The view of `camera`'s frame among the `end` buffers viewed.
    fn find(&mut self, camera: &plan::Camera, end: u64, address: &dyn Fn(u64) -> u64, read: Read) -> Option<View> {
        // (Without jitter two frames' buffers are told by nothing: the newest.)
        if camera.jitter == [0.0; 2] && self.jitter == camera.jitter {
            self.from = end;
        }
        self.jitter = camera.jitter;
        let mut by_jitter = None;
        for place in places(self.from, end) {
            let at = address(place);
            if at == 0 {
                continue;
            }
            self.counts.looked_at += 1;
            let Some(rows) = registers::<4>(read, at, PROJECTION) else { continue };
            let fit = Lens::of(&rows).map_or(Fit::No, |lens| lens.fits(camera));
            if fit == Fit::No || fit == Fit::Jitter && by_jitter.is_some() {
                continue;
            }
            let Some(view) = registers(read, at, 0).and_then(|r| View::of(&r)) else { continue };
            // (Read again: the memory may have been written meanwhile.)
            if view.eye.lens.fits(camera) != fit {
                continue;
            }
            if fit == Fit::Whole {
                self.from = place + 1;
                return Some(view);
            }
            by_jitter = Some((place, view));
        }
        let (place, view) = by_jitter?;
        self.counts.by_jitter += 1;
        self.from = place + 1;
        Some(view)
    }

    /// Whether `view`, of upscaling `id`, follows a cut.
    fn cut(&mut self, view: &View, id: u64, render: [u32; 2]) -> Option<Cut> {
        let before = self.last.filter(|(before, _)| before + 1 == id).map(|(_, eye)| eye);
        let (turned, moved) = view.motion();
        let elsewhere = before.is_some_and(|last| {
            let (degrees, metres) = view.apart(&last);
            degrees > SAME_DEGREES || metres > SAME_MOVE
        });
        // (Once a cut: if the two never agree, it is no cut.)
        self.elsewhere = if elsewhere { self.elsewhere + 1 } else { 0 };
        let c = &mut self.counts;
        if turned > CUT_DEGREES || moved > CUT_MOVE {
            c.jumps += 1;
            return Some(Cut::Jump);
        }
        (c.turned_most, c.moved_most) = (c.turned_most.max(turned), c.moved_most.max(moved));
        if self.elsewhere == 1 {
            c.elsewhere += 1;
            return Some(Cut::Elsewhere);
        }
        if let Some(last) = before {
            let error = view.error(&last, render);
            c.checked += 1;
            c.error += error;
            c.error_most = c.error_most.max(error);
        }
        None
    }

    /// The camera of upscaling `id`, named by `camera`.
    fn look(&mut self, camera: &plan::Camera, id: u64, end: u64, address: &dyn Fn(u64) -> u64, read: Read) -> Option<Seen> {
        self.counts.upscalings += 1;
        self.counts.by_title += u64::from(camera.reset);
        let seldom = self.missed >= GIVEN_UP && !self.missed.is_multiple_of(SELDOM);
        let view = if seldom { None } else { self.find(camera, end, address, read) };
        let Some(view) = view else {
            self.missed += 1;
            return None;
        };
        self.missed = 0;
        self.counts.found += 1;
        let cut = self.cut(&view, id, camera.render);
        if let Some(why) = cut {
            let (turned, moved) = view.motion();
            tracing::info!(id, ?why, turned, moved, title_reset = camera.reset, "DLSS camera: a cut, the history is reset");
        }
        self.last = Some((id, view.eye));
        Some(Seen { view, cut: cut.is_some() })
    }
}

/// The five-second line of `c` over `seconds`, `viewed` buffers viewed in them.
fn line(c: &Counts, seconds: f64, viewed: u64) -> String {
    let upscalings = c.upscalings.max(1) as f64;
    format!(
        "DLSS camera: the title's own found at {:.1} % of {} upscalings in {:.1} s ({} without it got the placeholders, {} found by jitter \
         alone); resets: {} by the title, {} by a jump, {} with its last camera elsewhere; clipToPrevClip against the camera of the frame \
         before: {:.3} px on average, {:.3} most, {} frames; most in a frame: turned {:.2} degrees, moved {:.2} m; {:.1} buffers viewed and \
         {:.1} looked at an upscaling, {:.1} us",
        100.0 * c.found as f64 / upscalings,
        c.upscalings,
        seconds,
        c.upscalings - c.found,
        c.by_jitter,
        c.by_title,
        c.jumps,
        c.elsewhere,
        c.error / c.checked.max(1) as f64,
        c.error_most,
        c.checked,
        c.turned_most,
        c.moved_most,
        viewed as f64 / upscalings,
        c.looked_at as f64 / upscalings,
        c.micros / upscalings,
    )
}

/// The title's camera for upscaling `id`, which names `camera`; `None` with
/// the switch off, or if it is not found (the placeholders are given then).
pub(super) fn look(camera: &plan::Camera, id: u64) -> Option<Seen> {
    if !on() {
        return None;
    }
    let began = Instant::now();
    let mut watch = super::lock(&WATCH);
    let since = *watch.since.get_or_insert(began);
    let end = VIEWED.load(Acquire);
    let address = |place: u64| ADDRESSES[(place % KEPT) as usize].load(Acquire);
    let read = |at: u64, skip: usize, to: &mut [u8]| crate::host::read_into((at as usize + skip) as *const u8, to);
    let seen = watch.look(camera, id, end, &address, &read);
    if let Some(seen) = &seen {
        once!(
            info,
            forward = ?seen.view.eye.axis(2),
            up = ?seen.view.eye.axis(1),
            position = ?seen.view.eye.position(),
            near = seen.view.eye.lens.near(),
            far = seen.view.eye.lens.far(),
            fov = seen.view.eye.lens.fov_y(),
            upscaling_near = camera.near.min(camera.far),
            upscaling_fov = camera.fov_y,
            jitter = ?camera.jitter,
            "DLSS camera: the title's view constants found (first time)"
        );
    } else {
        once!(
            warn,
            viewed = end,
            jitter = ?camera.jitter,
            near = camera.near,
            far = camera.far,
            fov = camera.fov_y,
            "DLSS camera: the title's view constants not found at an upscaling; the placeholders are given (first time; counted in the line every 5 s)"
        );
    }
    watch.counts.micros += began.elapsed().as_secs_f64() * 1e6;
    let seconds = began.duration_since(since);
    if seconds >= super::fg_status::PERIOD {
        let counts = std::mem::replace(&mut watch.counts, Counts { viewed_before: end, ..Counts::default() });
        watch.since = Some(began);
        drop(watch);
        tracing::info!("{}", line(&counts, seconds.as_secs_f64(), end - counts.viewed_before));
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the title's cell word was all through the run.
    const CELL_WORD: f32 = f32::from_bits(0xff54_ffb7);

    fn cross(a: Register, b: Register) -> Register {
        [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0], 0.0]
    }

    /// The title's buffer of the values logged: c1, c2, the projection (c4 to
    /// c7, the same in c18 to c21), c13, c22 to c25 and c26 to c29. c0 is
    /// the one that is square to c1 and c2; c14 to c17, not all logged
    /// either, are c26 to c29 without the projection.
    fn buffer(c1: Register, c2: Register, lens: [Register; 4], at: [f32; 3], now: [Register; 4], last: [Register; 4]) -> [Register; REGISTERS] {
        let mut r = [[7.0; 4]; REGISTERS];
        r[..4].copy_from_slice(&[cross(c1, c2), c1, c2, [0.0, 0.0, 0.0, 1.0]]);
        r[4..8].copy_from_slice(&lens);
        r[13] = [at[0], at[1], at[2], CELL_WORD];
        for k in 0..4 {
            let [x, y, _, w] = last[k];
            let z = -w;
            let (sx, sy, p) = (lens[0][0], lens[1][1], lens[2]);
            r[14 + k] = [(x - z * p[0]) / sx, (y - z * p[1]) / sy, z, f32::from(u8::from(k == 3))];
        }
        r[18..22].copy_from_slice(&lens);
        r[22..26].copy_from_slice(&now);
        r[26..30].copy_from_slice(&last);
        r
    }

    /// AO60's frame 6409 (13:05:57.35 UTC), the right stick held left.
    fn turning_left() -> [Register; REGISTERS] {
        buffer(
            [0.76874727, -0.015064498, 0.63937515, 0.0],
            [-3.9491823e-9, 0.99972254, 0.023554748, 0.0],
            [
                [1.911918, 0.0, 0.0, 0.0],
                [0.0, 3.3989654, 0.0, 0.0],
                [-0.00024161948, -0.00026783845, 5.000025e-6, -1.0],
                [0.0, 0.0, 0.05000025, 0.0],
            ],
            [-13.554795, -16.078875, 7.414782],
            [
                [-1.2229578, -0.061753128, 3.842689e-6, -0.76853395],
                [1.4696273, -0.051374957, 3.1968916e-6, -0.63937515],
                [-5.6988365e-6, 3.398016, 1.1777433e-7, -0.023554748],
                [0.0, 0.0, 0.05000025, 0.0],
            ],
            [
                [-1.002881, -0.06839662, 4.2560946e-6, -0.85121465],
                [1.6277777, -0.04212754, 2.6214573e-6, -0.52428883],
                [-5.6927206e-6, 3.398016, 1.1777425e-7, -0.023554733],
                [0.97199786, -0.0028728778, 0.05000043, -0.035753787],
            ],
        )
    }

    /// The upscaling of that frame: its jitter from the log; the field of
    /// view and near plane are the buffer's (the log names the upscaling's at
    /// its first only, where they were the buffer's too).
    fn upscaling() -> plan::Camera {
        plan::Camera {
            jitter: [0.20610142, -0.12856245],
            motion_scale: [1.0, 1.0],
            render: [1706, 960],
            output: [2560, 1440],
            near: 10_000.0,
            far: 0.05,
            fov_y: 0.572_267_7,
            reset: false,
            flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED,
        }
    }

    fn at(p: [f64; 4], m: &Matrix) -> [f64; 4] {
        std::array::from_fn(|c| (0..4).map(|k| p[k] * m[k][c]).sum())
    }

    fn double(m: &[Register]) -> Matrix {
        std::array::from_fn(|r| m[r].map(f64::from))
    }

    fn near_to(a: [f64; 3], b: [f64; 3], most: f64) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < most)
    }

    #[test]
    fn the_logged_buffer_is_a_view_and_fits_its_upscaling() {
        let r = turning_left();
        let view = View::of(&r).unwrap();
        assert_eq!(view.eye.lens.fits(&upscaling()), Fit::Whole);
        // The next frames' jitter, another shape, depth the other way: not it.
        assert_eq!(view.eye.lens.fits(&plan::Camera { jitter: [0.45122337, 0.3015976], ..upscaling() }), Fit::No);
        assert_eq!(view.eye.lens.fits(&plan::Camera { render: [960, 960], ..upscaling() }), Fit::No);
        assert_eq!(view.eye.lens.fits(&plan::Camera { flags: 0, ..upscaling() }), Fit::No);
        assert_eq!(view.eye.lens.fits(&plan::Camera { fov_y: 0.9, ..upscaling() }), Fit::Jitter);
        assert!((view.eye.lens.near() - 0.05).abs() < 1e-6 && (view.eye.lens.far() - 10_000.0).abs() < 1.0);
        // The camera's axes: forward as logged, up up (z), right level.
        assert!(near_to(view.eye.axis(2), [-0.76853395, -0.63937515, -0.023554748], 1e-6));
        assert!(view.eye.axis(1)[2] > 0.999 && view.eye.axis(0)[2].abs() < 1e-6);
        assert!(near_to(view.eye.position(), [-2349.554795, -5520.078875, 7.414782], 1e-3));
        // 8.13 degrees to the left in the frame, 0.51 m round the player.
        let (turned, moved) = view.motion();
        assert!((turned - 8.13).abs() < 0.02 && (moved - 0.5096).abs() < 0.001, "{turned} {moved}");
        let last = [view.last_view[0][2], view.last_view[1][2]];
        let forward = view.eye.axis(2);
        assert!(last[0] * forward[1] - last[1] * forward[0] > 0.1, "to the left");
    }

    /// Memory being written again, another kind of buffer, a depth that is
    /// not inverted (the title writes such a view of the camera too).
    #[test]
    fn what_does_not_keep_the_layout_is_no_view() {
        for (register, column) in [(0, 0), (2, 1), (3, 0), (6, 3), (7, 2), (15, 1), (17, 0), (20, 2), (24, 1), (28, 3)] {
            let mut r = turning_left();
            r[register][column] += 0.01;
            assert_eq!(View::of(&r), None, "c{register}");
        }
        let mut r = turning_left();
        r[..16].fill([0.0; 4]);
        assert_eq!(View::of(&r), None);
        assert_eq!(View::of(&[[f32::NAN; 4]; REGISTERS]), None);
        let mut r = turning_left();
        (r[6][2], r[7][2]) = (-1.000005, -0.05);
        assert_eq!(View::of(&r), None);
    }

    /// Points in front of the camera: from this frame's clip space to the
    /// last one's and back, where the title's own products put them.
    #[test]
    fn the_constants_put_points_where_the_title_does() {
        let r = turning_left();
        let view = View::of(&r).unwrap();
        let mut constants = upscaling().constants([1.0, 1.0], [1.0, 1.0]);
        Seen { view, cut: false }.fill(&mut constants);
        assert_eq!((constants.reset, constants.depth_inverted), (abi::FALSE, abi::TRUE));
        assert!((constants.camera_near - 0.05).abs() < 1e-6 && (constants.camera_fov - 0.5722677).abs() < 1e-4);
        let (now, last) = (double(&r[22..26]), double(&r[26..30]));
        // The title's products without their jitter (x -= jitter * w).
        let unjittered = |p: [f64; 4], rows: &Register| {
            [p[0] + f64::from(rows[0]) * p[3], p[1] + f64::from(rows[1]) * p[3], p[2], p[3]]
        };
        let axes = [view.eye.axis(0), view.eye.axis(1), view.eye.axis(2)];
        let (to_last, to_now) = (double(&constants.clip_to_prev_clip), double(&constants.prev_clip_to_clip));
        let to_view = double(&constants.clip_to_camera_view);
        for [x, y, d] in [[0.0, 0.0, 1.0], [2.0, -1.0, 10.0], [-20.0, 5.0, 60.0], [100.0, 80.0, 900.0]] {
            let place: [f64; 4] = std::array::from_fn(|i| if i < 3 { x * axes[0][i] + y * axes[1][i] + d * axes[2][i] } else { 1.0 });
            let clip = unjittered(at(place, &now), &r[6]);
            let before = unjittered(at(place, &last), &r[20]);
            let same = |a: [f64; 4], b: [f64; 4]| (0..3).all(|i| (a[i] / a[3] - b[i] / b[3]).abs() < 2e-5);
            assert!(same(at(clip, &to_last), before), "{d}: {:?} {before:?}", at(clip, &to_last));
            assert!(same(at(before, &to_now), clip), "{d}");
            let seen = at(clip, &to_view);
            assert!(near_to([seen[0] / seen[3], seen[1] / seen[3], seen[2] / seen[3]], [x, y, d], 2e-3 * d), "{d}: {seen:?}");
            // World space to the view's and on: the same clip space.
            let (world_to_view, view_to_world) = view.world_to_view();
            let p = view.eye.position();
            let world = [place[0] + p[0], place[1] + p[1], place[2] + p[2], 1.0];
            let in_view = at(world, &double(&world_to_view));
            assert!(near_to([in_view[0], in_view[1], in_view[2]], [x, y, d], 2e-3 + 1e-6 * d), "{in_view:?}");
            let back = at(in_view, &double(&view_to_world));
            assert!(near_to([back[0], back[1], back[2]], [world[0], world[1], world[2]], 2e-3));
        }
        // What the placeholders give instead.
        assert_eq!(upscaling().constants([1.0, 1.0], [1.0, 1.0]).clip_to_prev_clip, plan::IDENTITY);
    }

    /// AO60's frame 6585 (13:06:09.67 UTC), the right stick held up: the log
    /// has this frame's products and the frame before's own ones, from its
    /// own buffer with its own jitter. The title's depth is not inverted in
    /// those two, so their z columns are made inverted here (w less z); x, y
    /// and w are as logged.
    fn looking_up() -> (View, Eye) {
        let lens = |p: [f32; 2]| {
            [[1.911918, 0.0, 0.0, 0.0], [0.0, 3.3989654, 0.0, 0.0], [p[0], p[1], 5.000025e-6, -1.0], [0.0, 0.0, 0.05000025, 0.0]]
        };
        let inverted = |rows: [[f32; 3]; 4], z: [f32; 4]| -> [Register; 4] {
            std::array::from_fn(|r| [rows[r][0], rows[r][1], z[r], rows[r][2]])
        };
        let depth = |w: [f32; 3]| [w[0] * -5.000025e-6, w[1] * -5.000025e-6, w[2] * -5.000025e-6];
        let (w, b) = ([-0.9665468, -0.011997756, 0.2562096], [-0.9746392, -0.012098199, 0.22345504]);
        let (wz, bz) = (depth(w), depth(b));
        let now = inverted(
            [[-0.0242642, 0.86993676, w[0]], [1.9117641, 0.010798328, w[1]], [0.00014150346, 3.2857356, w[2]], [0.0; 3]],
            [wz[0], wz[1], wz[2], 0.05000025],
        );
        let last = inverted(
            [
                [-0.024268655, 0.7586066, b[0]],
                [1.9117641, 0.009416396, b[1]],
                [0.00012341909, 3.3132148, b[2]],
                [5.3941703e-6, -0.40708703, 0.010674097],
            ],
            [bz[0], bz[1], bz[2], 0.05000025 - 5.000025e-6 * 0.010674097],
        );
        let (c1, c2) = ([0.003180027, 0.011997756], [0.9666212, -0.2562096]);
        let r = buffer(
            [0.999923, c1[0], c1[1], 0.0],
            [5.8774738e-8, c2[0], c2[1], 0.0],
            lens([-0.0005518571, -0.0008730034]),
            [-13.238513, -18.43063, 6.4287963],
            now,
            last,
        );
        let view = View::of(&r).unwrap();
        // The frame before: its view from its own product and jitter.
        let own = [
            [-0.023988578, 0.75976366, b[0]],
            [1.9117676, 0.009430759, b[1]],
            [5.92059e-5, 3.3129497, b[2]],
        ];
        // Its jitter, which its x and y columns hold along its forward.
        let shift: [f32; 2] = std::array::from_fn(|k| -(0..3).map(|i| own[i][k] * own[i][2]).sum::<f32>());
        let rows: [Register; 4] = std::array::from_fn(|i| {
            let Some(&[x, y, w]) = own.get(i) else { return [0.0, 0.0, 0.0, 1.0] };
            [(x + w * shift[0]) / 1.911918, (y + w * shift[1]) / 3.3989654, -w, 0.0]
        });
        let before = Eye {
            view: view_of(&rows).unwrap(),
            lens: Lens::of(&lens(shift)).unwrap(),
            cell: view.eye.cell,
            local: [-13.201348, -18.430168, 6.5431533].map(f64::from),
        };
        (view, before)
    }

    /// The title's last camera is the one of the frame before, and
    /// clipToPrevClip puts points where that frame's own matrix does.
    #[test]
    fn the_last_camera_is_the_frame_before() {
        let (view, before) = looking_up();
        let (turned, moved) = view.motion();
        assert!((turned - 1.93).abs() < 0.01 && (moved - 0.1202).abs() < 0.001, "{turned} {moved}");
        let (degrees, metres) = view.apart(&before);
        assert!(degrees < 0.01 && metres < 1e-4, "{degrees} {metres}");
        let error = view.error(&before, [1706, 960]);
        assert!(error < 0.01, "{error} px");
        // Against a camera that stood still (the placeholders' view): what the
        // logged products give for the same points, worked out apart from
        // this code.
        let still = view.error(&view.eye, [1706, 960]);
        assert!((still - 39.05).abs() < 0.01, "{still} px");
    }

    #[test]
    fn cuts_reset_once_and_turns_do_not() {
        let (view, before) = looking_up();
        let render = [1706, 960];
        let mut watch = Watch::new();
        assert_eq!(watch.cut(&view, 10, render), None);
        assert_eq!(watch.counts.checked, 0);
        watch.last = Some((10, before));
        assert_eq!(watch.cut(&view, 11, render), None);
        assert_eq!(watch.counts.checked, 1);
        // The frame before was of another camera: a cut, but not every frame.
        let mut other = before;
        other.local[0] += 3.0;
        watch.last = Some((11, other));
        assert_eq!(watch.cut(&view, 12, render), Some(Cut::Elsewhere));
        watch.last = Some((12, other));
        assert_eq!(watch.cut(&view, 13, render), None);
        // Not the upscaling right before: nothing is known.
        watch.last = Some((12, other));
        assert_eq!(watch.cut(&view, 20, render), None);
        // The title's own last camera is far away.
        let mut far = view;
        far.last_view[3][0] += 30.0;
        assert_eq!(watch.cut(&far, 21, render), Some(Cut::Jump));
        assert_eq!((watch.counts.jumps, watch.counts.elsewhere), (1, 1));
        let mut constants = upscaling().constants([1.0, 1.0], [1.0, 1.0]);
        Seen { view, cut: true }.fill(&mut constants);
        assert_eq!(constants.reset, abi::TRUE);
    }

    /// The buffers viewed: the frame's own is found past the older ones, the
    /// next frame's and ones that are no view, and the search goes on after it.
    #[test]
    fn the_frames_buffer_is_found_by_its_jitter() {
        let mut next = turning_left();
        for at in [6, 20] {
            (next[at][0], next[at][1]) = (-0.0005, 0.0006);
        }
        for (view, lens, product) in [(0, 4, 22), (14, 18, 26)] {
            for r in 0..4 {
                next[product + r] = std::array::from_fn(|c| (0..4).map(|k| next[view + r][k] * next[lens + k][c]).sum());
            }
        }
        let mut torn = turning_left();
        torn[0] = [0.0; 4];
        let memory = [[[0.0; 4]; REGISTERS], torn, turning_left(), turning_left(), next];
        let read = |at: u64, skip: usize, to: &mut [u8]| {
            let Some(buffer) = memory.get(at as usize - 1) else { return false };
            let bytes: Vec<u8> = buffer.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
            to.copy_from_slice(&bytes[skip..skip + to.len()]);
            true
        };
        let address = |place: u64| place + 1;
        let mut watch = Watch::new();
        let camera = upscaling();
        let seen = watch.look(&camera, 1, 5, &address, &read).unwrap();
        assert!(!seen.cut);
        assert_eq!((watch.from, watch.counts.looked_at, watch.counts.found), (3, 3, 1));
        // The next frame's: the second copy passed over.
        let jitter = [0.0005 * 853.0, 0.0006 * 480.0];
        assert!(watch.look(&plan::Camera { jitter, ..camera }, 2, 5, &address, &read).is_some());
        assert_eq!((watch.from, watch.counts.looked_at), (5, 5));
        // None: every one looked at, and after many misses seldom.
        let camera = plan::Camera { jitter: [0.3, 0.3], ..camera };
        assert!(watch.look(&camera, 3, 6, &address, &read).is_none());
        assert_eq!(watch.counts.looked_at, 11);
        watch.missed = GIVEN_UP;
        let looked = watch.counts.looked_at;
        for id in 0..SELDOM * 2 {
            assert!(watch.look(&camera, 4 + id, 6, &address, &read).is_none());
        }
        let times = (0..SELDOM * 2).filter(|i| (GIVEN_UP + i).is_multiple_of(SELDOM)).count() as u64;
        assert_eq!(watch.counts.looked_at - looked, 6 * times);
        let line = line(&watch.counts, 5.0, 6);
        assert!(line.contains("at 5.7 % of 35 upscalings") && line.contains("33 without it"), "{line}");
    }

    #[test]
    fn places_go_on_from_the_last_and_then_back() {
        assert_eq!(places(2, 5).collect::<Vec<_>>(), [2, 3, 4, 1, 0]);
        assert_eq!(places(9, 5).collect::<Vec<_>>(), [4, 3, 2, 1, 0]);
        let all: Vec<u64> = places(0, KEPT + 10).collect();
        assert_eq!((all.len() as u64, all[0], *all.last().unwrap()), (KEPT, 10, KEPT + 9));
    }

    /// One buffer viewed for pass after pass is kept once a frame.
    #[test]
    fn a_buffer_is_kept_once_a_frame() {
        let before = VIEWED.load(Acquire);
        let address = 0x7_1234_5600;
        for frame in [5, 5, 5, 6] {
            keep(address, frame);
        }
        assert_eq!(VIEWED.load(Acquire) - before, 2);
        assert_eq!(ADDRESSES[(before % KEPT) as usize].load(Acquire), address);
    }
}
