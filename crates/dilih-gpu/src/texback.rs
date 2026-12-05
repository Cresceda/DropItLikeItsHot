//! Textures shaders write that the title's own code then reads on the CPU.
//! On the console the CPU and the GPU share memory, so what a compute pass
//! stores into a texture is in title memory for the CPU to read. Here it stays
//! in the texture's host copy. The title's ocean is one: its wave passes write
//! a 256x256 height map (R32_FLOAT) and a displacement map (R32G32_FLOAT), and
//! its CPU code samples both, which is what boats float on; it read memory
//! nothing had written (run rw1, `DILIH_READ_WATCH=1`: about 30 places in
//! the title read those two kinds), and boats sank.
//!
//! For textures of the kinds in `DILIH_TEXTURE_BACK`, a list in which shaders
//! write one copies it into a read-back buffer of ours when it closes, and
//! once the list has run the texels are tiled into the texture's title memory
//! in the console's layout, as the console's GPU would have left them.
//!
//! shortcut: by kind, not by texture: textures of those kinds the title never
//! reads are copied back too (about a megabyte per such list). The copy shows
//! what the list's last write left; a title read in between sees the frame
//! before, as it would before the console's GPU has run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// The kinds copied back: (width, height, format).
fn kinds() -> &'static [(u64, u32, u32)] {
    static KINDS: OnceLock<Vec<(u64, u32, u32)>> = OnceLock::new();
    KINDS.get_or_init(|| {
        const DEFAULT: &str = "256x256f41,256x256f16,64x64f16,128x128f36";
        let list = match std::env::var("DILIH_TEXTURE_BACK").as_deref() {
            Ok("1") | Err(_) => DEFAULT.to_owned(),
            Ok(spec) => spec.to_owned(),
        };
        let kinds: Vec<(u64, u32, u32)> = list
            .split(',')
            .filter_map(|k| {
                let (size, format) = k.trim().split_once('f')?;
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, format.parse().ok()?))
            })
            .collect();
        if !kinds.is_empty() {
            tracing::info!(?kinds, "textures of these kinds that shaders write are copied back into title memory (DILIH_TEXTURE_BACK)");
        }
        kinds
    })
}

/// Whether title texture `resource` is of a kind copied back.
pub(crate) fn wanted(resource: This) -> bool {
    let kinds = kinds();
    !kinds.is_empty()
        && crate::resource::texture_kind(resource).is_some_and(|k| kinds.contains(&k))
}

/// An outstanding write to a specific allocation. Mapping and resource
/// changes invalidate only the writes that could touch the replaced memory.
struct Ticket {
    owner: usize,
    at: usize,
    end: usize,
    valid: AtomicBool,
}

static TICKETS: Mutex<Vec<Weak<Ticket>>> = Mutex::new(Vec::new());
static TRACKING: AtomicBool = AtomicBool::new(false);

fn track(owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    let ticket = Arc::new(Ticket { owner, at, end, valid: AtomicBool::new(true) });
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    tickets.retain(|weak| weak.strong_count() != 0);
    tickets.push(Arc::downgrade(&ticket));
    TRACKING.store(true, Ordering::Relaxed);
    ticket
}

fn invalidate(matches: impl Fn(&Ticket) -> bool) {
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    TICKETS.lock().unwrap_or_else(|e| e.into_inner()).retain(|weak| {
        let Some(ticket) = weak.upgrade() else { return false };
        if matches(&ticket) {
            ticket.valid.store(false, Ordering::Release);
        }
        true
    });
}

pub(crate) fn released(owner: usize) {
    invalidate(|ticket| ticket.owner == owner);
}

pub(crate) fn replaced(at: usize) {
    invalidate(|ticket| ticket.at == at);
}

pub(crate) fn remapped(at: usize, len: usize) {
    let end = at.saturating_add(len);
    invalidate(|ticket| at < ticket.end && ticket.at < end);
}

pub(crate) struct Target {
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    layout: dilih_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Target {
    pub(crate) fn new(resource: This) -> Option<Self> {
        // Keep the host copy independently of the title's resource lifetime.
        let copy = crate::resource::host_copy(resource)?;
        let _mapping = crate::watch::title_memory_reading();
        let (layout, at, size) = crate::resource::title_texture(resource)?;
        let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
        let ticket = track(resource as usize, at, end);
        Some(Self { copy, layout, ticket })
    }

    pub(crate) fn owner(&self) -> usize { self.ticket.owner }
}

/// The readback resources and the allocation the pixels belong to.
pub(crate) struct Back {
    buffer: ID3D12Resource,
    /// The buffer's size (its pool's key), and whether [`land`] read it: the list that wrote it
    /// has run, so it can go back to the pool when the list is reset.
    size: u64,
    landed: AtomicBool,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    layout: dilih_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Back {
    pub(crate) fn range(&self) -> (usize, usize) {
        (self.ticket.at, self.ticket.end)
    }
}

/// A landed buffer goes back to a pool when its list is reset, and a later read-back of the same
/// size takes it instead of making one: exact sizes only (footprints and the copy-destination
/// state stay as made), at most [`POOL_BYTES`] idle, counted in 64 KiB units.
///
/// `DILIH_TEXBACK_POOL`, on unless `0` (off until 2026-12-03): without it every read-back made a
/// committed buffer on the recording thread, the kernel's allocation most of it (run AO73: 2.7 ms
/// a frame of the list threads in `Host::read_back_buffer`, 63 % `NtGdiDdDDICreateAllocation`),
/// and released it at the list's reset. What lands is the same either way: the copy writes every
/// row of every footprint before the list's end, and the tiling reads each row's texels only, not
/// the bytes between a row's end and its pitch, the one part a buffer used before holds unlike a
/// new one ([`tests::the_tiling_reads_no_byte_past_a_rows_texels`]).
fn pool_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_TEXBACK_POOL"))
}

const POOL_BYTES: u64 = 16 << 20;

fn charge(size: u64) -> u64 {
    size.div_ceil(64 << 10) * (64 << 10)
}

/// Idle buffers by size, and the bytes they are charged.
static IDLE: Mutex<(Vec<(u64, ID3D12Resource)>, u64)> = Mutex::new((Vec::new(), 0));
/// Since the start: taken from the pool, made new, given back, turned away (the pool full).
static POOL_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn take_idle(size: u64) -> Option<ID3D12Resource> {
    if !pool_on() {
        return None;
    }
    let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
    let at = idle.0.iter().position(|(s, _)| *s == size);
    let found = at.map(|k| idle.0.swap_remove(k).1);
    if found.is_some() {
        idle.1 -= charge(size);
    }
    let k = if found.is_some() { 0 } else { 1 };
    POOL_COUNTS[k].fetch_add(1, Ordering::Relaxed);
    if (POOL_COUNTS[0].load(Ordering::Relaxed) + POOL_COUNTS[1].load(Ordering::Relaxed)).is_multiple_of(4096) {
        let c = POOL_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
        tracing::info!("texture read-back pool since the start: {} taken from it, {} made new, {} given back, {} turned away (full); {} idle, {} KiB (DILIH_TEXBACK_POOL)", c[0], c[1], c[2], c[3], idle.0.len(), idle.1 >> 10);
    }
    found
}

impl Drop for Back {
    fn drop(&mut self) {
        if !pool_on() || !self.landed.load(Ordering::Acquire) {
            return;
        }
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        if idle.1 + charge(self.size) > POOL_BYTES {
            POOL_COUNTS[3].fetch_add(1, Ordering::Relaxed);
            return;
        }
        idle.1 += charge(self.size);
        idle.0.push((self.size, self.buffer.clone()));
        POOL_COUNTS[2].fetch_add(1, Ordering::Relaxed);
    }
}

/// Records a host copy from a texture already in COPY_SOURCE.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, target: Target) -> Option<Back> {
    if !target.ticket.valid.load(Ordering::Acquire) {
        return None;
    }
    let host = crate::host::host()?;
    let texture = &target.copy.texture;
    // SAFETY: a live texture kept through the command list's state tracking.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels.max(1));
    let subresources = mips * u32::from(desc.DepthOrArraySize.max(1));
    let n = subresources as usize;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut total = 0u64;
    // SAFETY: out arrays of `n` entries.
    unsafe {
        host.device.GetCopyableFootprints(
            &desc,
            0,
            subresources,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        )
    };
    // The last footprint's advertised extent can omit row-end padding.
    // The tiler reads a pitched slice, so the mapped buffer must include it.
    for (footprint, &rows) in footprints.iter().zip(&rows) {
        let format = footprint.Footprint;
        let pitched = u64::from(format.RowPitch)
            .checked_mul(u64::from(rows))?
            .checked_mul(u64::from(format.Depth))?;
        total = total.max(footprint.Offset.checked_add(pitched)?);
    }
    let buffer = match take_idle(total) {
        Some(b) => b,
        // (`DILIH_PLACED_BUFFERS`) The copies fill what is read; idle ones are reused anyway.
        None => crate::placed::read_back(host, total)?,
    };
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        // SAFETY: an open list; the texture is in the copy-source state.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    Some(Back { buffer, size: total, landed: AtomicBool::new(false), footprints, rows, mips, layout: target.layout, ticket: target.ticket })
}

/// Whether texture read-backs are written into title memory by a thread of
/// their own (`DILIH_TEXBACK_ASYNC`; on unless `0`).
///
/// Writing one takes the lock against mapping changes
/// ([`crate::watch::title_memory_reading`]), and while the title streams the
/// world it changes mappings all the time: on the thread that lands
/// submissions the wait for that lock stood 100-400 ms in some frames
/// (run 5 of the 16 GB machine, RTX 3060: "textures shaders wrote" in the
/// read-backs line, two to ten 350 KB water maps a frame), and with it the
/// landing of everything else. Here the landing thread only copies the
/// texels out of the read-back buffer; the waiting, tiling and writing go to
/// [`writer`]. Of several copies of one texture waiting there only the newest
/// is written: the title reads the frame before at most, which it may on the
/// console too.
fn asynchronous() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_TEXBACK_ASYNC").is_none_or(|v| v != "0"))
}

/// A read-back's texels taken out of its buffer, to be tiled into title memory.
struct Landing {
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    layout: dilih_formats::texture::Layout,
    ticket: Arc<Ticket>,
    /// The read-back buffer's bytes, from 0 to the end of its last subresource.
    data: Vec<u8>,
}

/// Once the list has run, tile its texels back into the same title allocation
/// (on [`writer`]'s thread when [`asynchronous`]).
pub(crate) fn land(back: &Back) {
    if !back.ticket.valid.load(Ordering::Acquire) {
        stale();
        return;
    }
    let len = back
        .footprints
        .iter()
        .zip(&back.rows)
        .map(|(f, &rows)| f.Offset as usize + f.Footprint.RowPitch as usize * rows as usize * f.Footprint.Depth as usize)
        .max()
        .unwrap_or(0);
    let mut mapped = std::ptr::null_mut();
    // SAFETY: our read-back buffer, written by the list that has run; `len`
    // ends with its last subresource, which it holds.
    let data = unsafe {
        if back.buffer.Map(0, None, Some(&mut mapped)).is_err() || mapped.is_null() {
            return;
        }
        let data = std::slice::from_raw_parts(mapped.cast::<u8>().cast_const(), len).to_vec();
        back.buffer.Unmap(0, None);
        data
    };
    // (The list that wrote it has run and its texels are out: the buffer may be used again.)
    back.landed.store(true, Ordering::Release);
    let landing = Landing {
        footprints: back.footprints.clone(),
        rows: back.rows.clone(),
        mips: back.mips,
        layout: back.layout.clone(),
        ticket: back.ticket.clone(),
        data,
    };
    match asynchronous().then(writer).flatten() {
        Some(writer) => writer.send(landing),
        None => write(&landing),
    }
}

fn stale() {
    static STALE: AtomicU64 = AtomicU64::new(0);
    let skipped = STALE.fetch_add(1, Ordering::Relaxed) + 1;
    if skipped.is_power_of_two() {
        tracing::info!(skipped, "skipping texture readbacks whose title allocation changed");
    }
}

/// Tiles a read-back's texels into its title allocation.
fn write(landing: &Landing) {
    use crate::land::{count, spent, stat};
    static COPIED: AtomicU64 = AtomicU64::new(0);
    let asked = std::time::Instant::now();
    let _mapping = crate::watch::title_memory_reading();
    let _ticket_guard = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    let working = spent(stat::TB_WAIT, asked);
    if !landing.ticket.valid.load(Ordering::Acquire) {
        stale();
        return;
    }
    let (at, end) = (landing.ticket.at, landing.ticket.end);
    let size = end - at;
    let mut tiled = vec![0u8; size];
    // Keep title bytes the subresources do not cover.
    if !crate::host::read_into(at as *const u8, &mut tiled) {
        return;
    }
    for (i, (footprint, &rows)) in landing.footprints.iter().zip(&landing.rows).enumerate() {
        let (mip, slice) = (i as u32 % landing.mips, i as u32 / landing.mips);
        let f = footprint.Footprint;
        let pitch = f.RowPitch as usize;
        let from = footprint.Offset as usize;
        let linear = &landing.data[from..from + pitch * rows as usize * f.Depth as usize];
        if let Err(e) = landing.layout.tile(&mut tiled, mip, slice, linear, pitch, pitch * rows as usize) {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(?e, mip, slice, "a texture copied back could not be tiled"));
            return;
        }
    }
    crate::host::copy_mapped(at as *mut u8, tiled.as_ptr(), size, true);
    spent(stat::TB_WORK, working);
    count(stat::TB_WRITTEN, 1);
    let copied = COPIED.fetch_add(1, Ordering::Relaxed) + 1;
    if copied == 1 || copied.is_multiple_of(128) {
        tracing::info!(copied, bytes = size, "texture readback landed");
    }
}

/// The thread that writes read-backs into title memory, and what waits for it.
struct Writer {
    /// By title address: the newest landing for that allocation.
    waiting: Mutex<std::collections::HashMap<usize, Landing>>,
    more: std::sync::Condvar,
}

impl Writer {
    fn send(&self, landing: Landing) {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if waiting.insert(landing.ticket.at, landing).is_some() {
            crate::land::count(crate::land::stat::TB_REPLACED, 1);
        }
        drop(waiting);
        self.more.notify_one();
    }
}

/// The writer, if its thread could be started (if not, landings are written
/// where they are made, as before).
fn writer() -> Option<&'static Writer> {
    static WRITER: OnceLock<Option<&'static Writer>> = OnceLock::new();
    *WRITER.get_or_init(|| {
        let writer: &'static Writer =
            Box::leak(Box::new(Writer { waiting: Mutex::new(std::collections::HashMap::new()), more: std::sync::Condvar::new() }));
        let started = std::thread::Builder::new().name("texture read-backs".into()).spawn(move || loop {
            let batch: Vec<Landing> = {
                let mut waiting = writer.waiting.lock().unwrap_or_else(|e| e.into_inner());
                while waiting.is_empty() {
                    waiting = writer.more.wait(waiting).unwrap_or_else(|e| e.into_inner());
                }
                waiting.drain().map(|(_, landing)| landing).collect()
            };
            for landing in &batch {
                write(landing);
            }
        });
        match started {
            Ok(_) => Some(writer),
            Err(e) => {
                tracing::warn!(error = %e, "no thread for texture read-backs: they are written where they land");
                None
            }
        }
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_readbacks_for_changed_allocations_are_invalidated() {
        let first = track(91, 0x1000, 0x2000);
        let next = track(92, 0x2000, 0x3000);
        let far = track(93, 0x4000, 0x5000);

        remapped(0x0f00, 0x200);
        assert!(!first.valid.load(Ordering::Acquire));
        assert!(next.valid.load(Ordering::Acquire));
        replaced(0x2000);
        assert!(!next.valid.load(Ordering::Acquire));
        assert!(far.valid.load(Ordering::Acquire));

        released(93);
        assert!(!far.valid.load(Ordering::Acquire));
        assert!(track(94, 0x2000, 0x3000).valid.load(Ordering::Acquire));
    }

    /// A read-back buffer taken from the pool holds what its last copy left
    /// between a row's texels and its pitch, where a new one holds zeros: the
    /// tiling into title memory reads none of those bytes. The kinds copied
    /// back by default (and smaller ones, mips of them), as the card's
    /// footprints lay them out (rows 256 bytes apart at least), in the
    /// swizzles textures come in.
    #[test]
    fn the_tiling_reads_no_byte_past_a_rows_texels() {
        use dilih_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let mut checked = 0;
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S, Swizzle::SW_64KB_S, Swizzle::SW_64KB_D, Swizzle::SW_64KB_R_X] {
            for (w, h, bpe, mips) in [(256, 256, 4, 9), (256, 256, 8, 9), (64, 64, 8, 7), (128, 128, 4, 8), (37, 19, 4, 1)] {
                let desc = Desc { dimension: Dimension::Tex2d, width: w, height: h, depth: 1, mips, element_bytes: bpe, block: 1, samples: 1, swizzle };
                let Ok(layout) = Layout::new(&desc) else { continue };
                for mip in 0..mips {
                    let (mw, mh) = ((w >> mip).max(1) as usize, (h >> mip).max(1) as usize);
                    let bytes = mw * bpe as usize;
                    let pitch = bytes.next_multiple_of(256);
                    let rows = |pad: u8| -> Vec<u8> {
                        let mut linear = vec![pad; pitch * mh];
                        for y in 0..mh {
                            for (x, b) in linear[y * pitch..y * pitch + bytes].iter_mut().enumerate() {
                                *b = (x * 7 + y * 13 + mip as usize) as u8;
                            }
                        }
                        linear
                    };
                    let tiled = |linear: &[u8]| -> Option<Vec<u8>> {
                        let mut tiled = vec![0x5a; layout.size as usize];
                        layout.tile(&mut tiled, mip, 0, linear, pitch, pitch * mh).ok()?;
                        Some(tiled)
                    };
                    let (new, used) = (tiled(&rows(0)), tiled(&rows(0xa7)));
                    assert_eq!(new, used, "{swizzle:?} {w}x{h}x{bpe} mip {mip}");
                    checked += usize::from(new.is_some());
                }
            }
        }
        assert!(checked > 40, "{checked}");
    }
}
