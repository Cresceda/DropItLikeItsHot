//! The motion check: one line every 5 s (target `dilih_gpu::motionline`, always), whether what
//! carries motion from one frame to the next reaches ray tracing and DLSS in the frame it is for.
//!
//! Ray tracing (native RT on):
//! - *moving structures*: bottom-level requests for a structure in use, the title's updates
//!   (`PERFORM_UPDATE`: skinned and deforming meshes) and builds of one asked for within the
//!   last two frames; how many were given in their own frame, how many waited for a later one
//!   (past the frame's budget; their instances are masked in every top level meanwhile, so the
//!   character is missing from shadows and reflections, not lagging), how many a newer request
//!   replaced while they waited, and the updates still waiting as a frame began (frames late,
//!   summed). What a build reads is refreshed at the submission of the list that builds it
//!   (`Shadow::refresh` is deferred to it), so there is no "older copy" case: lateness is the
//!   wait above.
//! - *top levels*: builds, and of the instances sampled in title memory (32 a build, the same
//!   places as that top level's last build with as many instances) how many have another
//!   transform. Instances the title's shaders write are read as the CPU sees them.
//!
//! DLSS: the upscalings the title asked for, refused with no motion vectors named, refused for
//! another reason (the title's own ran), recorded and failed.
//! With `DILIH_MOTION_PROBE=1` (off: it adds two barriers and 64 one-texel copies to each
//! upscaling's list) the motion vectors DLSS is given are read back on an 8x8 grid: of the texels,
//! how many move more than 1/20 of a render pixel, in frames where the title's camera moved
//! (`DILIH_DLSS_CAMERA=1`; turned 0.05 degrees or moved 1 cm), stood still, or is not known.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// What is counted ([`add`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum M {
    /// Bottom-level requests for a structure in use (updates, or asked again within 2 frames).
    Moving,
    /// Of them given in their own frame.
    MovingNow,
    /// Of them past the frame's budget: wait, instances masked meanwhile.
    MovingDeferred,
    /// Of them taking the place of an older request still waiting.
    MovingReplaced,
    /// Updates waiting as a frame began (one each frame each waits).
    UpdatesLate,
    /// Top-level builds.
    TlasBuilds,
    /// Instances sampled against the same top level's last build, and of them moved.
    InstancesLooked,
    InstancesMoved,
    /// DLSS: upscalings asked, refused with no motion vectors named, refused otherwise, recorded,
    /// failed.
    UpAsked,
    UpNoMotion,
    UpRefused,
    UpRecorded,
    UpFailed,
    /// Probe texels: camera moving, still, unknown; each with those that move.
    ProbeMoving,
    ProbeMovingNonzero,
    ProbeStill,
    ProbeStillNonzero,
    ProbeUnknown,
    ProbeUnknownNonzero,
    /// Probes left out (a format not read, no free readback, the buffer not made).
    ProbeSkipped,
    /// Sum of the motion of the moving-camera texels, in thousandths of a render pixel.
    ProbeMovingMilliPx,
}

const N: usize = M::ProbeMovingMilliPx as usize + 1;
static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

pub(crate) fn add(m: M, n: u64) {
    COUNTS[m as usize].fetch_add(n, Relaxed);
}

/// The line, if one is due (from the 5 s frame lines; `frames` presents since the last).
pub(crate) fn say(frames: f64) {
    static LAST: OnceLock<Mutex<std::time::Instant>> = OnceLock::new();
    let last = LAST.get_or_init(|| Mutex::new(std::time::Instant::now()));
    let secs = {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        let secs = last.elapsed().as_secs_f64();
        *last = std::time::Instant::now();
        secs
    };
    #[cfg(windows)]
    probe::read_ready();
    let c: [u64; N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if c.iter().all(|&n| n == 0) {
        return;
    }
    tracing::info!(target: "dilih_gpu::motionline", "{}", text(secs, frames, &c, probe_on()));
}

/// Whether the motion vectors are read back (`DILIH_MOTION_PROBE=1`).
pub(crate) fn probe_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_MOTION_PROBE"))
}

fn per(n: u64, frames: f64) -> f64 {
    n as f64 / frames.max(1.0)
}

fn pct(part: u64, of: u64) -> String {
    if of == 0 {
        "-".into()
    } else {
        format!("{:.0} %", 100.0 * part as f64 / of as f64)
    }
}

/// The line's words: `c` as [`COUNTS`].
fn text(secs: f64, frames: f64, c: &[u64; N], probing: bool) -> String {
    let g = |m: M| c[m as usize];
    let mut t = format!(
        "motion check, {secs:.1} s, {frames:.0} frames: RT moving structures {:.1} a frame ({} given in their frame, \
         {} waited a frame or more with their instances masked, {} replaced while waiting), updates late {} \
         frame-updates; top levels {:.1} a frame, instances moved {} of {} sampled; DLSS upscalings {:.1} a frame \
         ({} recorded, {} refused with no motion vectors, {} refused otherwise, {} failed)",
        per(g(M::Moving), frames),
        pct(g(M::MovingNow), g(M::Moving)),
        g(M::MovingDeferred),
        g(M::MovingReplaced),
        g(M::UpdatesLate),
        per(g(M::TlasBuilds), frames),
        pct(g(M::InstancesMoved), g(M::InstancesLooked)),
        g(M::InstancesLooked),
        per(g(M::UpAsked), frames),
        g(M::UpRecorded),
        g(M::UpNoMotion),
        g(M::UpRefused),
        g(M::UpFailed),
    );
    if probing {
        let moving = g(M::ProbeMoving);
        t.push_str(&format!(
            "; motion vectors moving at {} of {} texels with the camera moving (mean {:.2} px), {} of {} with it \
             still, {} of {} camera unknown; {} probes left out",
            pct(g(M::ProbeMovingNonzero), moving),
            moving,
            g(M::ProbeMovingMilliPx) as f64 / 1e3 / moving.max(1) as f64,
            pct(g(M::ProbeStillNonzero), g(M::ProbeStill)),
            g(M::ProbeStill),
            pct(g(M::ProbeUnknownNonzero), g(M::ProbeUnknown)),
            g(M::ProbeUnknown),
            g(M::ProbeSkipped),
        ));
    }
    t
}

/// Instances a top level's build samples.
const SAMPLED: u32 = 32;
/// Bytes of an instance and of its transform (3x4 floats) at its start.
const INSTANCE: u64 = 64;
const TRANSFORM: usize = 48;

/// The places of `n` instances sampled: `SAMPLED` spread over them.
fn sample_places(n: u32) -> impl Iterator<Item = u64> {
    let k = n.min(SAMPLED);
    (0..k).map(move |i| u64::from(i) * u64::from(n) / u64::from(k))
}

/// Per top level (its console address): its instance count and the transforms sampled last.
type Samples = std::collections::HashMap<u64, (u32, Vec<[u8; TRANSFORM]>)>;

/// A top level at `dest` is built from `n` instances at `descs` in title memory: counted, and
/// its sampled transforms compared with its last build's.
pub(crate) fn top_level(dest: u64, descs: u64, n: u32) {
    add(M::TlasBuilds, 1);
    if descs == 0 || n == 0 {
        return;
    }
    let now: Vec<[u8; TRANSFORM]> = sample_places(n)
        .map(|i| {
            let mut t = [0u8; TRANSFORM];
            #[cfg(windows)]
            if !crate::host::read_into((descs + i * INSTANCE) as *const u8, &mut t) {
                t = [0; TRANSFORM];
            }
            t
        })
        .collect();
    static LAST: Mutex<Option<Samples>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let last = last.get_or_insert_with(Default::default);
    if last.len() > 64 && !last.contains_key(&dest) {
        last.clear();
    }
    let (looked, moved) = compare(last.get(&dest), n, &now);
    add(M::InstancesLooked, looked);
    add(M::InstancesMoved, moved);
    last.insert(dest, (n, now));
}

/// Sampled transforms `now` of `n` instances against the last build's: looked at, moved (none
/// looked at when the count changed: the places are other instances).
fn compare(
    before: Option<&(u32, Vec<[u8; TRANSFORM]>)>,
    n: u32,
    now: &[[u8; TRANSFORM]],
) -> (u64, u64) {
    match before {
        Some((m, then)) if *m == n && then.len() == now.len() => (
            now.len() as u64,
            now.iter().zip(then).filter(|(a, b)| a != b).count() as u64,
        ),
        _ => (0, 0),
    }
}

/// Whether a title camera turned `degrees` and moved `metres` in a frame counts as moving.
pub(crate) fn camera_moving(degrees: f64, metres: f64) -> bool {
    degrees > 0.05 || metres > 0.01
}

/// One motion vector `mv` (as stored) in render pixels: Streamline's `mvec_scale` brings it to
/// the picture's -1..1 range, `render` to pixels.
fn pixels(mv: [f32; 2], scale: [f32; 2], render: [u32; 2]) -> f64 {
    let x = f64::from(mv[0]) * f64::from(scale[0]) * f64::from(render[0]);
    let y = f64::from(mv[1]) * f64::from(scale[1]) * f64::from(render[1]);
    x.hypot(y)
}

/// More than this many render pixels: the texel moves.
const MOVES: f64 = 0.05;

/// A read-back grid's texels tallied by `moving` (the camera: moving, still, not known).
fn tally(texels: &[[f32; 2]], scale: [f32; 2], render: [u32; 2], moving: Option<bool>) {
    let (all, nonzero) = match moving {
        Some(true) => (M::ProbeMoving, M::ProbeMovingNonzero),
        Some(false) => (M::ProbeStill, M::ProbeStillNonzero),
        None => (M::ProbeUnknown, M::ProbeUnknownNonzero),
    };
    let mut milli = 0u64;
    let mut moved = 0u64;
    for &mv in texels {
        let px = pixels(mv, scale, render);
        if !px.is_finite() {
            continue;
        }
        add(all, 1);
        if px > MOVES {
            moved += 1;
        }
        milli += (px.min(1e4) * 1e3) as u64;
    }
    add(nonzero, moved);
    if moving == Some(true) {
        add(M::ProbeMovingMilliPx, milli);
    }
}

/// A half float's value.
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((bits >> 10) & 0x1f);
    let frac = f32::from(bits & 0x3ff);
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 => {
            if frac == 0.0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

/// A texel's two channels from `bytes` in DXGI format `format` (34 R16G16_FLOAT, 16 R32G32_FLOAT).
fn texel(format: i32, bytes: &[u8]) -> Option<[f32; 2]> {
    match format {
        34 if bytes.len() >= 4 => Some([
            half(u16::from_le_bytes([bytes[0], bytes[1]])),
            half(u16::from_le_bytes([bytes[2], bytes[3]])),
        ]),
        16 if bytes.len() >= 8 => Some([
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        ]),
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) use probe::probe;

/// (`DILIH_MOTION_PROBE=1`) The motion vectors DLSS reads, an 8x8 grid read back.
#[cfg(windows)]
mod probe {
    use super::{M, add, tally, texel};
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Release};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    /// Texels per side, bytes between them in the readback buffer, readbacks kept.
    const GRID: u32 = 8;
    const SLOT: u64 = 512;
    const RING: usize = 4;
    /// A readback not submitted yet, and one free.
    const UNSENT: u64 = 0;
    const FREE: u64 = u64::MAX;

    struct Slot {
        buffer: ID3D12Resource,
        /// The submission after which its copies have run ([`UNSENT`], [`FREE`]).
        at: Arc<AtomicU64>,
        format: i32,
        scale: [f32; 2],
        render: [u32; 2],
        moving: Option<bool>,
    }

    // SAFETY: D3D12 resources are free-threaded.
    unsafe impl Send for Slot {}

    static RINGS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());

    /// Tallies the readbacks whose copies have run, and frees them.
    pub(super) fn read_ready() {
        let finished = crate::host::submissions().1;
        let mut ring = RINGS.lock().unwrap_or_else(|e| e.into_inner());
        for slot in ring.iter_mut() {
            let at = slot.at.load(Acquire);
            if at == FREE || at == UNSENT || at > finished {
                continue;
            }
            let mut data = std::ptr::null_mut();
            // SAFETY: a readback buffer whose copies finished; read within its size.
            unsafe {
                if slot.buffer.Map(0, None, Some(&mut data)).is_ok() {
                    let bytes = std::slice::from_raw_parts(
                        data.cast::<u8>(),
                        (SLOT * u64::from(GRID * GRID)) as usize,
                    );
                    let texels: Vec<[f32; 2]> = bytes
                        .chunks(SLOT as usize)
                        .filter_map(|t| texel(slot.format, t))
                        .collect();
                    tally(&texels, slot.scale, slot.render, slot.moving);
                    slot.buffer.Unmap(0, None);
                }
            }
            slot.at.store(FREE, Release);
        }
    }

    fn readback(device: &ID3D12Device) -> Option<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: SLOT * u64::from(GRID * GRID),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut buffer,
                )
                .ok()?;
        }
        buffer
    }

    /// After DLSS recorded into `host`: the motion vectors `texture` (in `state`, as DLSS was
    /// given them and left them) copied on an 8x8 grid into a readback, read once the
    /// submission has run ([`read_ready`]). `scale` and `render` bring them to render pixels;
    /// `moving`: the title's camera, if known.
    pub(crate) fn probe(
        host: &crate::host::HostList,
        texture: &ID3D12Resource,
        state: u32,
        scale: [f32; 2],
        render: [u32; 2],
        moving: Option<bool>,
    ) {
        if !super::probe_on() {
            return;
        }
        read_ready();
        // SAFETY: a live texture.
        let d = unsafe { texture.GetDesc() };
        let format = d.Format.0;
        let (Some(_), Some(h)) = (texel(format, &[0; 8]), crate::host::host()) else {
            add(M::ProbeSkipped, 1);
            return;
        };
        let mut ring = RINGS.lock().unwrap_or_else(|e| e.into_inner());
        let slot = match ring.iter().position(|s| s.at.load(Acquire) == FREE) {
            Some(i) => i,
            None if ring.len() < RING => {
                let Some(buffer) = readback(&h.device) else {
                    add(M::ProbeSkipped, 1);
                    return;
                };
                ring.push(Slot {
                    buffer,
                    at: Arc::new(AtomicU64::new(FREE)),
                    format,
                    scale,
                    render,
                    moving,
                });
                ring.len() - 1
            }
            None => {
                add(M::ProbeSkipped, 1);
                return;
            }
        };
        let s = &mut ring[slot];
        (s.format, s.scale, s.render, s.moving) = (format, scale, render, moving);
        s.at.store(UNSENT, Release);
        let before = D3D12_RESOURCE_STATES(state as i32);
        let copying = before.0 & D3D12_RESOURCE_STATE_COPY_SOURCE.0 == 0;
        // SAFETY: an open list; live resources; the texture is in `state` here and left so.
        unsafe {
            if copying {
                host.list.ResourceBarrier(&[crate::host::transition(
                    texture,
                    before,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            for i in 0..GRID * GRID {
                let (x, y) = (
                    ((2 * (i % GRID) + 1) as u64 * d.Width / u64::from(2 * GRID)) as u32,
                    (2 * (i / GRID) + 1) * d.Height / (2 * GRID),
                );
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&s.buffer),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: SLOT * u64::from(i),
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: d.Format,
                                Width: 1,
                                Height: 1,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let pixel = D3D12_BOX {
                    left: x,
                    top: y,
                    front: 0,
                    right: x + 1,
                    bottom: y + 1,
                    back: 1,
                };
                host.list
                    .CopyTextureRegion(&to, 0, 0, 0, &from, Some(&pixel));
            }
            if copying {
                host.list.ResourceBarrier(&[crate::host::transition(
                    texture,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    before,
                )]);
            }
        }
        host.keep(&s.buffer);
        let at = s.at.clone();
        // (One submission past the newest begun when this list goes: its copies have run then.)
        host.at_submit(move || at.store(crate::host::submissions().0 + 1, Release));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_read_as_values() {
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(half(0xc000), -2.0);
        assert_eq!(half(0x0000), 0.0);
        assert!((half(0x2e66) - 0.1).abs() < 1e-3);
        assert!(half(0x7e00).is_nan());
        assert_eq!(texel(34, &[0x00, 0x3c, 0x00, 0xc0]), Some([1.0, -2.0]));
        assert_eq!(texel(16, &[0, 0, 0x80, 0x3f, 0, 0, 0, 0]), Some([1.0, 0.0]));
        assert_eq!(texel(28, &[0; 8]), None);
    }

    /// Pixels: a vector of one render pixel in pixel units (scale 1/width) is one pixel; in
    /// the picture's -1..1 units (scale 1) a 1/width vector too.
    #[test]
    fn vectors_in_render_pixels() {
        let render = [1706, 960];
        assert!((pixels([1.0, 0.0], [1.0 / 1706.0, 1.0 / 960.0], render) - 1.0).abs() < 1e-6);
        assert!((pixels([0.0, 1.0 / 960.0], [1.0, 1.0], render) - 1.0).abs() < 1e-6);
        assert!(pixels([0.01, 0.0], [1.0 / 1706.0, 1.0], render) < MOVES);
    }

    /// The same places of a top level's instances compared; another count compares nothing.
    #[test]
    fn instances_compared_at_the_same_places() {
        let a = [[1u8; TRANSFORM], [2u8; TRANSFORM]];
        let mut b = a;
        b[1][0] = 9;
        assert_eq!(compare(Some(&(100, a.to_vec())), 100, &b), (2, 1));
        assert_eq!(compare(Some(&(101, a.to_vec())), 100, &b), (0, 0));
        assert_eq!(compare(None, 100, &b), (0, 0));
        assert_eq!(sample_places(4).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        let many: Vec<u64> = sample_places(1000).collect();
        assert_eq!((many.len(), many[0], many[31]), (32, 0, 968));
    }

    #[test]
    fn the_line_says_what_moved() {
        let mut c = [0u64; N];
        let mut set = |m: M, n: u64| c[m as usize] = n;
        set(M::Moving, 600);
        set(M::MovingNow, 594);
        set(M::MovingDeferred, 6);
        set(M::MovingReplaced, 2);
        set(M::UpdatesLate, 9);
        set(M::TlasBuilds, 300);
        set(M::InstancesLooked, 3200);
        set(M::InstancesMoved, 800);
        set(M::UpAsked, 150);
        set(M::UpRecorded, 148);
        set(M::UpNoMotion, 1);
        set(M::UpRefused, 1);
        set(M::ProbeMoving, 640);
        set(M::ProbeMovingNonzero, 600);
        set(M::ProbeMovingMilliPx, 1_280_000);
        set(M::ProbeStill, 64);
        let t = text(5.0, 150.0, &c, true);
        assert_eq!(
            t,
            "motion check, 5.0 s, 150 frames: RT moving structures 4.0 a frame (99 % given in their frame, 6 waited a \
             frame or more with their instances masked, 2 replaced while waiting), updates late 9 frame-updates; top \
             levels 2.0 a frame, instances moved 25 % of 3200 sampled; DLSS upscalings 1.0 a frame (148 recorded, 1 \
             refused with no motion vectors, 1 refused otherwise, 0 failed); motion vectors moving at 94 % of 640 \
             texels with the camera moving (mean 2.00 px), 0 % of 64 with it still, - of 0 camera unknown; 0 probes \
             left out"
        );
        assert!(!text(5.0, 150.0, &c, false).contains("texels"));
    }

    #[test]
    fn a_camera_moves_past_a_twentieth_of_a_degree_or_a_centimetre() {
        assert!(camera_moving(0.1, 0.0) && camera_moving(0.0, 0.02));
        assert!(!camera_moving(0.0, 0.0) && !camera_moving(0.01, 0.001));
    }
}
