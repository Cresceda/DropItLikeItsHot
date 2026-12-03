//! Mesh draws on a card without mesh shaders (`DILIH_MESH_FALLBACK=auto|1|0`, `auto` unless
//! given).
//!
//! The title draws most of its world with mesh shaders (by its pipelines' names terrain,
//! props and foliage, skinned models and their shadows: 3,500 mesh draws in a frame of
//! gameplay, of 7,000 to 56,000 thread groups in the runs so far). A card whose D3D12
//! `MeshShaderTier` is not supported (GTX 10 series, GTX 16 series on old drivers, RX 5000,
//! Vega) got no host pipeline for any of them ("the host GPU has no mesh shaders", once) and
//! every such draw was dropped: no world.
//!
//! With the fallback a mesh pipeline is made as two host pipelines
//! (`dilih_shader::emit::mesh_fallback`, `crate::pipeline::host`), and a mesh draw of `x`
//! groups runs as (`crate::draw`):
//!
//! 1. the mesh program's compute form, `Dispatch(x, 1, 1)`, with the mesh stage's bindings
//!    (taken from the title's graphics root arguments): each group writes its vertices and
//!    primitives to its record in a buffer of ours ([`buffer`]);
//! 2. a wait for those stores (a UAV barrier on the buffer);
//! 3. `DrawInstanced(vertices, x, 0, 0)` (three vertices a primitive a group can draw) with a
//!    vertex program of ours that reads the records back and the title's pixel program,
//!    under the title's graphics state.
//!
//! The buffer has two halves and a draw takes the other one than the draw before it in its
//! host list ([`Buffer::half`]): its dispatch then writes where no draw still reads (the draw
//! before the last finished before the last one began, by that one's wait), so one wait a
//! draw is enough. Only a host list's first such draw waits before its dispatch too, for
//! whatever the list before it left reading.
//!
//! An indirect mesh draw (all of the title's: one record a call, no count buffer) takes its
//! group count from the record as clamped in a batch (`crate::indirect::batch`): the batch's
//! pass writes the draw's arguments beside the clamped record
//! (`crate::indirect::batch::MESH_DRAW_AT`), cut to the groups the buffer has room for. An
//! indirect mesh draw of several records or with a count buffer is not drawn (the title has
//! none).
//!
//! - `auto`: only where the card has no mesh shaders (or no shader model 6.6 mesh stage).
//! - `1`: on any card, to try the fallback where mesh shaders work (the pictures must match).
//! - `0`: never; a card without mesh shaders drops its mesh draws as before.
//!
//! The buffer is one for the whole process, [`buffer_bytes`] long (`DILIH_MESH_FALLBACK_MB`,
//! 128 unless given): every draw writes its half from the start, so a half need only hold
//! the largest draw. Reckoned, not measured: the runs so far asked for 2,124 groups at most
//! in one record; by the layout a group's record is 2.5 KiB for a program of 128 lanes that
//! puts out positions alone and 30 KiB for one with 55 more components a vertex, about the
//! most D3D12's own 32 KiB of mesh outputs leave a program of 128 vertices, and of those
//! 64 MB hold 2,180. A record that asks for more groups than a half holds is cut to those,
//! and the rest of its groups is not drawn: a pipeline whose half holds under [`ROOM_SAID`]
//! groups is said when it is made. The same on a 6 GB card (the low-VRAM profile's minimal
//! tier): 64 MB less would be little more room for textures there, and geometry cut from
//! the largest draws shows.
//!
//! What it costs: the card goes from drawing to compute and back for every mesh draw, and
//! waits once. Nothing of this was measured in the game (the development card has mesh
//! shaders); the shader crate's tests compare the fallback's pictures with the mesh
//! pipeline's on the card.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

const MB: u64 = 1 << 20;

/// `DILIH_MESH_FALLBACK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Unset or `auto`: where the card has no mesh shaders.
    Auto,
    /// `1`: on any card.
    On,
    /// `0`: never.
    Off,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::On => "1",
            Mode::Off => "0",
        }
    }
}

/// [`Mode`] of a `DILIH_MESH_FALLBACK` value; anything not understood is `auto`.
pub(crate) fn mode_of(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "yes" | "force") => Mode::On,
        Some("0" | "off" | "no") => Mode::Off,
        _ => Mode::Auto,
    }
}

/// Whether mesh pipelines are made the fallback's way on a card that has mesh shaders or not.
pub(crate) fn applies(mode: Mode, mesh_shaders: bool) -> bool {
    match mode {
        Mode::On => true,
        Mode::Off => false,
        Mode::Auto => !mesh_shaders,
    }
}

/// [`on`], once decided.
static ON: OnceLock<bool> = OnceLock::new();

/// Whether the fallback was turned on in this process (decided with the first mesh pipeline
/// made; false before): the draw path then counts the mesh draws it does not draw.
pub(crate) fn active() -> bool {
    ON.get().copied().unwrap_or(false)
}

/// Whether mesh pipelines are made the fallback's way on this host, which has mesh shaders or
/// not (`Host::mesh_shaders`); decided and said once.
pub(crate) fn on(mesh_shaders: bool) -> bool {
    *ON.get_or_init(|| {
        let mode = mode_of(std::env::var("DILIH_MESH_FALLBACK").ok().as_deref());
        let on = applies(mode, mesh_shaders);
        match (on, mesh_shaders) {
            (true, false) => tracing::warn!(
                "this card has no mesh shaders: the title's mesh draws run through the mesh fallback (DILIH_MESH_FALLBACK={}): each mesh program as a compute program that writes its vertices and primitives to a buffer, then a draw of that buffer; slower than a card with mesh shaders, the picture should be the same (DILIH_MESH_FALLBACK=0 drops the mesh draws as before: no world)",
                mode.name()
            ),
            (true, true) => tracing::warn!(
                "DILIH_MESH_FALLBACK=1: mesh draws run through the mesh fallback though this card has mesh shaders (a test of the path cards without them take; slower)"
            ),
            (false, false) => tracing::warn!(
                "this card has no mesh shaders and DILIH_MESH_FALLBACK=0: every mesh draw is dropped (most of the world); unset the switch for the fallback"
            ),
            (false, true) => {}
        }
        on
    })
}

/// The buffer's bytes for a `DILIH_MESH_FALLBACK_MB` value (16 to 1024 MB; not a number: not
/// given): 128 MB unless given.
pub(crate) fn buffer_bytes_of(given: Option<&str>) -> u64 {
    match given.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(mb) => mb.clamp(16, 1024) * MB,
        None => 128 * MB,
    }
}

/// The groups under which a pipeline's room in half the buffer is said when it is made
/// ([`note_room`]): the most one record asked for in the runs so far was 2,124.
pub(crate) const ROOM_SAID: u32 = 2_200;

/// A pipeline was made whose groups take `group_bytes` each, so that half the buffer holds
/// `groups` of them: said (the first few) when that is under [`ROOM_SAID`].
pub(crate) fn note_room(name: &str, group_bytes: u32, groups: u32) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if groups < ROOM_SAID && SAID.fetch_add(1, Relaxed) < 8 {
        tracing::warn!(
            "mesh fallback: a group of {name} takes {group_bytes} bytes, so half the buffer ({} MB) holds {groups} groups: a mesh draw of more is cut to those and the rest of it not drawn (DILIH_MESH_FALLBACK_MB sets a bigger buffer)",
            half_bytes() / MB
        );
    }
}

/// The bytes of each of the buffer's two halves: what one draw's groups have room in.
pub(crate) fn half_bytes() -> u64 {
    buffer_bytes() / 2
}

/// The buffer's bytes on this host.
pub(crate) fn buffer_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| buffer_bytes_of(std::env::var("DILIH_MESH_FALLBACK_MB").ok().as_deref()))
}

/// The buffer the mesh programs' compute forms write and the fallback's vertex programs read
/// (`dilih_shader::emit::SLOT_MESH_OUT`): device-local, used through unordered access by both
/// (no state to move between a dispatch and its draw).
pub(crate) struct Buffer {
    resource: ID3D12Resource,
    /// Its address.
    gpu: u64,
}

// SAFETY: a free-threaded D3D12 object.
unsafe impl Send for Buffer {}
// SAFETY: as above.
unsafe impl Sync for Buffer {}

impl Buffer {
    /// The address of one of the buffer's halves ([`half_bytes`] each), for the root views of
    /// a draw's dispatch and of the draw.
    pub(crate) fn half(&self, second: bool) -> u64 {
        self.gpu + if second { half_bytes() } else { 0 }
    }

    /// A wait for every unordered access of the buffer recorded so far: before a draw reads
    /// what its dispatch wrote (and before a host list's first dispatch writes).
    pub(crate) fn wait(&self) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    // SAFETY: a borrowed pointer the barrier never releases; the buffer lives
                    // as long as the process.
                    pResource: unsafe { std::mem::transmute_copy(&self.resource) },
                }),
            },
        }
    }
}

/// The buffer, made on the first mesh pipeline that needs it; `None` without a host or
/// without the memory.
pub(crate) fn buffer() -> Option<&'static Buffer> {
    static MADE: OnceLock<Option<Buffer>> = OnceLock::new();
    MADE.get_or_init(|| {
        let host = crate::host::host()?;
        let bytes = buffer_bytes();
        let Some(resource) = host.uav_buffer_now(bytes) else {
            tracing::warn!(mb = bytes / MB, "no buffer for the mesh fallback: mesh draws are dropped (DILIH_MESH_FALLBACK_MB sets a smaller one)");
            return None;
        };
        crate::host::name(&resource, || "the mesh fallback's vertices and primitives".into());
        // SAFETY: a live buffer.
        let gpu = unsafe { resource.GetGPUVirtualAddress() };
        tracing::info!(
            "mesh fallback: a buffer of {} MB on the card for the mesh programs' vertices and primitives, a half of it a draw (DILIH_MESH_FALLBACK_MB)",
            bytes / MB
        );
        Some(Buffer { resource, gpu })
    })
    .as_ref()
}

/// Since the start: mesh draws run through the fallback, direct and indirect; those not run
/// for their shape (several records, a count buffer) and for want of a batch or the buffer;
/// direct ones cut to the groups the buffer holds; and every mesh draw not drawn, whatever
/// the reason (those two, and a pipeline not made yet or refused: `crate::draw`).
pub(crate) static DRAWS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
pub(crate) const DIRECT: usize = 0;
pub(crate) const INDIRECT: usize = 1;
pub(crate) const SHAPE: usize = 2;
pub(crate) const UNPLACED: usize = 3;
pub(crate) const CUT: usize = 4;
pub(crate) const DROPPED: usize = 5;

/// Since the start: mesh pipelines made the fallback's way, and those that could not be
/// (their draws are dropped: `crate::pipeline::host`).
pub(crate) static PIPELINES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts a mesh draw the fallback took (`what`: [`DIRECT`] ...), and every 600 frames says
/// what it has done since the last time.
pub(crate) fn note(what: usize) {
    DRAWS[what].fetch_add(1, Relaxed);
    static NEXT: AtomicU64 = AtomicU64::new(600);
    static SAID: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    let frame = crate::frame::current();
    let next = NEXT.load(Relaxed);
    if frame < next || NEXT.compare_exchange(next, frame + 600, Relaxed, Relaxed).is_err() {
        return;
    }
    let since: [u64; 6] = std::array::from_fn(|i| {
        let now = DRAWS[i].load(Relaxed);
        now - SAID[i].swap(now, Relaxed)
    });
    // (the frames since the line before this one: 600, or more after a stretch without mesh draws)
    let frames = (frame + 600 - next) as f64;
    tracing::info!(
        "mesh fallback (DILIH_MESH_FALLBACK), per frame: {:.0} mesh draws run as a dispatch and a draw ({:.0} direct, {:.0} indirect); {:.1} mesh draws not drawn in all (no host pipeline yet or refused, or the fallback could not run them); of those: {:.2} of several records or with a count buffer, {:.2} for want of a batch or the buffer; {:.2} direct ones cut to the groups half the buffer holds ({} MB, DILIH_MESH_FALLBACK_MB); mesh pipelines since the start: {} made, {} not (their draws are dropped)",
        (since[DIRECT] + since[INDIRECT]) as f64 / frames,
        since[DIRECT] as f64 / frames,
        since[INDIRECT] as f64 / frames,
        since[DROPPED] as f64 / frames,
        since[SHAPE] as f64 / frames,
        since[UNPLACED] as f64 / frames,
        since[CUT] as f64 / frames,
        buffer_bytes() / MB,
        PIPELINES[0].load(Relaxed),
        PIPELINES[1].load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_auto_unless_it_says_on_or_off() {
        assert_eq!(mode_of(None), Mode::Auto);
        assert_eq!(mode_of(Some("auto")), Mode::Auto);
        assert_eq!(mode_of(Some("")), Mode::Auto);
        assert_eq!(mode_of(Some("what")), Mode::Auto);
        assert_eq!(mode_of(Some(" 1 ")), Mode::On);
        assert_eq!(mode_of(Some("ON")), Mode::On);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("off")), Mode::Off);
    }

    /// `auto` only where the card lacks mesh shaders; `1` forces it on a card that has them
    /// (the test of the path); `0` leaves a card without them as before.
    #[test]
    fn the_fallback_applies_where_the_card_lacks_mesh_shaders() {
        assert!(applies(Mode::Auto, false));
        assert!(!applies(Mode::Auto, true));
        assert!(applies(Mode::On, true));
        assert!(applies(Mode::On, false));
        assert!(!applies(Mode::Off, false));
        assert!(!applies(Mode::Off, true));
    }

    #[test]
    fn the_buffer_is_128_mb_unless_given() {
        assert_eq!(buffer_bytes_of(None), 128 * MB);
        assert_eq!(buffer_bytes_of(Some(" 256 ")), 256 * MB);
        assert_eq!(buffer_bytes_of(Some("1")), 16 * MB, "at least 16");
        assert_eq!(buffer_bytes_of(Some("99999")), 1024 * MB, "at most 1024");
        assert_eq!(buffer_bytes_of(Some("many")), 128 * MB);
    }
}
