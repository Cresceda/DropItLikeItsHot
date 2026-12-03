//! Detiling on the card: the console's tiled texture layout into linear rows
//! by a compute shader, instead of on the CPU (`dilih_formats::texture`'s
//! `Layout::detile`, a scatter of short runs that took 6-10 ms of the
//! helpers' time a frame in the open world, all of it competing with the
//! title's threads for the cores).
//!
//! `Layout::gpu_detile` gives a subresource's addressing as two small
//! tables (the byte offset inside a block of each column and of each row of
//! elements) and a few numbers; one thread here moves one element, a few
//! dwords, from the tiled bytes to its place in the rows. Layouts that are
//! not that shape (linear, render-XOR, thick, elements under 4 bytes) stay
//! on the CPU.
//!
//! Step 2 (`DILIH_GPU_DETILE`, on by default; `=0` turns it off): a texture
//! whose every part has that shape gets a staging buffer that holds its
//! memory as the title laid it out (the refresh is one plain copy), the
//! tables behind it, and a buffer in the card's memory laid out as the host
//! texture's subresources. The first list of a submission that copies from
//! it detiles it there in its prelude ([`record`]); every list copies from
//! the rows as it copied from the staging buffer before. Decided when the
//! staging buffer is made: a texture keeps the way it was made with.

use std::sync::OnceLock;

use dilih_formats::texture::{GpuDetile, Layout};
use windows::Win32::Graphics::Direct3D12::*;

/// `DILIH_GPU_DETILE`: whether staging buffers made from now on are
/// detiled on the card (on by default; `=0` turns it off; with `DILIH_AB` naming it in
/// diagnostics builds, on and off in turn).
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_GPU_DETILE") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_GPU_DETILE"))
}

/// Root: the constants of [`constants`], the tiled bytes (the texture's
/// memory from its start), the tables of [`tables`], the rows written.
pub(crate) const DETILE: &str = r#"
#define RS "RootConstants(num32BitConstants=12, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Detile : register(b0) {
    uint width;        // elements
    uint height;
    uint dwords;       // per element
    uint block_w;      // block size in elements
    uint block_h;
    uint block_log2;   // log2 of a block's bytes
    uint pitch_blocks; // blocks in a row of blocks
    uint base;         // the subresource's first block, bytes into `tiled`
    uint tail_x;       // where a mip in the tail starts in the tail block
    uint tail_y;
    uint row_pitch;    // bytes between rows of `rows`
    uint x_count;      // entries of the column table (block_w)
};
ByteAddressBuffer tiled : register(t0);
// block_w column offsets, then block_h row offsets, in bytes inside a block.
ByteAddressBuffer tables : register(t1);
RWByteAddressBuffer rows : register(u0);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    uint tx = id.x + tail_x;
    uint ty = id.y + tail_y;
    uint at = base
        + (((ty / block_h) * pitch_blocks) << block_log2) + tables.Load(4 * (x_count + ty % block_h))
        + ((tx / block_w) << block_log2) + tables.Load(4 * (tx % block_w));
    uint to = id.y * row_pitch + id.x * dwords * 4;
    for (uint i = 0; i < dwords; i++) {
        rows.Store(to + 4 * i, tiled.Load(at + 4 * i));
    }
}
"#;

/// The shader's constants for `g`, rows `row_pitch` bytes apart. `None` when
/// an offset does not fit the shader's 32 bits.
pub(crate) fn constants(g: &GpuDetile, row_pitch: u32) -> Option<[u32; 12]> {
    Some([
        g.width,
        g.height,
        g.element_bytes / 4,
        g.block_w,
        g.block_h,
        g.block_log2,
        g.pitch_blocks,
        u32::try_from(g.base).ok()?,
        g.tail_x,
        g.tail_y,
        row_pitch,
        g.block_w,
    ])
}

/// The shader's tables for `g`: the column offsets, then the row offsets.
pub(crate) fn tables(g: &GpuDetile) -> Vec<u32> {
    g.x_offsets.iter().chain(&g.y_offsets).copied().collect()
}

/// Thread groups for `g` (8x8 elements each).
pub(crate) fn groups(g: &GpuDetile) -> (u32, u32) {
    (g.width.div_ceil(8), g.height.div_ceil(8))
}

/// The shader made on the host's device: root signature and pipeline.
pub(crate) struct Detiler {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 root signatures and pipelines are free-threaded and never
// changed after they are made.
unsafe impl Send for Detiler {}
// SAFETY: as above.
unsafe impl Sync for Detiler {}

/// Compiles [`DETILE`] for `device` (its root signature is in the shader).
fn make(device: &ID3D12Device) -> windows::core::Result<Detiler> {
    let code = crate::host::compile(DETILE, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
    // SAFETY: the compiled bytes outlive both calls; the description borrows
    // the root signature without releasing it.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        })?;
        Ok(Detiler { root, pso })
    }
}

/// The host's detiler, made when first asked for; `None` (said once) when it
/// could not be made: every texture is then detiled on the CPU.
pub(crate) fn detiler() -> Option<&'static Detiler> {
    static MADE: OnceLock<Option<Detiler>> = OnceLock::new();
    MADE.get_or_init(|| {
        let host = crate::host::host()?;
        match make(&host.device) {
            Ok(d) => {
                tracing::info!("textures of a fitting layout are detiled on the card (DILIH_GPU_DETILE)");
                Some(d)
            }
            Err(e) => {
                tracing::warn!(error = %e, "DILIH_GPU_DETILE: the detile shader could not be made; textures stay on the CPU");
                None
            }
        }
    })
    .as_ref()
}

/// One part's dispatch: the shader's constants, its thread groups, and where
/// the part's rows begin in the rows buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Job {
    pub(crate) constants: [u32; 12],
    pub(crate) groups: (u32, u32),
    pub(crate) offset: u64,
}

/// What detiling a whole texture on the card takes: the tables (one set for
/// every part: a layout has one block pattern) and a dispatch per part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) tables: Vec<u32>,
    pub(crate) jobs: Vec<Job>,
}

/// Where the tables lie behind `read` bytes of tiled memory in a staging
/// buffer, and the buffer's bytes.
pub(crate) fn upload_size(read: u64, tables: usize) -> (u64, u64) {
    let at = read.next_multiple_of(16);
    (at, at + 4 * tables as u64)
}

/// The plan for parts `parts` ((mip, slice) each) of `layout`, laid out in a
/// rows buffer of `total` bytes at `places` ((offset, row pitch, rows) each),
/// from the first `read` bytes of the texture's memory. `None` when a part
/// is not of the shader's shape, or anything it would read or write lies
/// outside those bytes (root views have no bounds: an address past the end
/// is a fault on the card, not a zero): the texture is then detiled on the
/// CPU.
pub(crate) fn plan(layout: &Layout, parts: &[(u32, u32)], places: &[(u64, u32, u32)], read: u64, total: u64) -> Option<Plan> {
    if parts.is_empty() || parts.len() != places.len() {
        return None;
    }
    let mut tables_of: Option<Vec<u32>> = None;
    let mut jobs = Vec::with_capacity(parts.len());
    for (&(mip, slice), &(offset, row_pitch, rows)) in parts.iter().zip(places) {
        let g = layout.gpu_detile(mip, slice)?;
        if g.width == 0 || g.height == 0 || g.height > rows || g.block_w == 0 || g.block_h == 0 {
            return None;
        }
        let t = tables(&g);
        if tables_of.is_none() {
            tables_of = Some(t);
        } else if tables_of.as_ref() != Some(&t) {
            return None;
        }
        // What the part writes, from its first row.
        let row_bytes = u64::from(g.width) * u64::from(g.element_bytes);
        let written = u64::from(g.height - 1).checked_mul(u64::from(row_pitch))?.checked_add(row_bytes)?;
        if row_bytes > u64::from(row_pitch) || written > u64::from(u32::MAX) || offset.checked_add(written)? > total {
            return None;
        }
        // The farthest byte it reads: the last block's row and column, the
        // largest offsets inside a block, a whole element.
        let (tx, ty) = (u64::from(g.tail_x + g.width - 1), u64::from(g.tail_y + g.height - 1));
        let (bw, bh) = (u64::from(g.block_w), u64::from(g.block_h));
        let block = 1u64.checked_shl(g.block_log2).filter(|&b| b <= 1 << 20)?;
        let row_part = (ty / bh).checked_mul(u64::from(g.pitch_blocks))?.checked_mul(block)?;
        let col_part = (tx / bw).checked_mul(block)?;
        let inside = u64::from(*g.x_offsets.iter().max()?) + u64::from(*g.y_offsets.iter().max()?);
        let end = g.base.checked_add(row_part)?.checked_add(col_part)?.checked_add(inside)?.checked_add(u64::from(g.element_bytes))?;
        if end > read || end > u64::from(u32::MAX) {
            return None;
        }
        jobs.push(Job { constants: constants(&g, row_pitch)?, groups: groups(&g), offset });
    }
    Some(Plan { tables: tables_of?, jobs })
}

/// Records in `list` (a prelude: nothing of the title's is bound in it) the
/// detiling of `raw` (a staging buffer in upload memory: the tiled bytes from
/// `raw_at`, the tables at `tables_at`) into `rows` (in the card's memory, in
/// the common state, which it is left in: the copies into the texture take it
/// from there to the copy source state themselves).
///
/// # Safety
/// `list` is open; the buffers live until it has run; `jobs` were planned
/// for them ([`plan`]).
pub(crate) unsafe fn record(
    list: &ID3D12GraphicsCommandList,
    d: &Detiler,
    (raw, raw_at, tables_at): (&ID3D12Resource, u64, u64),
    rows: &ID3D12Resource,
    jobs: &[Job],
) {
    use crate::host::transition;
    // SAFETY: the caller's.
    unsafe {
        let source = raw.GetGPUVirtualAddress() + raw_at;
        let target = rows.GetGPUVirtualAddress();
        list.ResourceBarrier(&[transition(rows, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.SetComputeRootSignature(&d.root);
        list.SetPipelineState(&d.pso);
        list.SetComputeRootShaderResourceView(1, source);
        list.SetComputeRootShaderResourceView(2, source + tables_at);
        for job in jobs {
            list.SetComputeRoot32BitConstants(0, 12, job.constants.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(3, target + job.offset);
            list.Dispatch(job.groups.0, job.groups.1, 1);
        }
        list.ResourceBarrier(&[transition(rows, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
    }
}

/// Since the start: staging buffers made for the card, turned down (a part
/// not of the shape, or no rows buffer), detilings recorded, their
/// dispatches, and the bytes the CPU copied whole for them.
pub(crate) static STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Notes `what` (a place of [`STATS`]) and, now and then, says them all.
pub(crate) fn count(what: usize, n: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let before = STATS[what].fetch_add(n, Relaxed);
    // A line at the first made and every 4,096th after.
    if what == 0 && before.is_multiple_of(4096) {
        tracing::info!(
            "DILIH_GPU_DETILE, since the start: {} textures detiled on the card, {} left to the CPU; {} detilings recorded ({} dispatches), {} MB copied as they lie",
            before + 1,
            STATS[1].load(Relaxed),
            STATS[2].load(Relaxed),
            STATS[3].load(Relaxed),
            STATS[4].load(Relaxed) >> 20
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indirect::tests::{WarpHarness, compile_cs};
    use dilih_formats::texture::{Desc, Dimension, Layout, Swizzle};

    /// The shader's arithmetic, on the CPU, word for word as `DETILE` does it.
    fn run_job(job: &Job, tables: &[u32], tiled: &[u8], rows: &mut [u8]) {
        let c = job.constants;
        let [width, height, dwords, block_w, block_h, block_log2, pitch_blocks, base, tail_x, tail_y, row_pitch, x_count] = c;
        let table = |i: u32| tables[i as usize];
        for y in 0..height {
            for x in 0..width {
                let (tx, ty) = (x + tail_x, y + tail_y);
                let at = base
                    + (((ty / block_h) * pitch_blocks) << block_log2)
                    + table(x_count + ty % block_h)
                    + ((tx / block_w) << block_log2)
                    + table(tx % block_w);
                let to = job.offset as usize + (y * row_pitch + x * dwords * 4) as usize;
                let n = (dwords * 4) as usize;
                rows[to..to + n].copy_from_slice(&tiled[at as usize..at as usize + n]);
            }
        }
    }

    /// Rows laid out as the host's copies want them: pitches of 256 bytes,
    /// parts at multiples of 512.
    fn places(layout: &Layout, parts: &[(u32, u32)]) -> (Vec<(u64, u32, u32)>, u64) {
        let mut at = 0u64;
        let mut out = Vec::new();
        for &(mip, _) in parts {
            let m = &layout.mips[mip as usize];
            let pitch = (m.width * layout.desc.element_bytes).next_multiple_of(256);
            out.push((at, pitch, m.height));
            at = (at + u64::from(pitch) * u64::from(m.height)).next_multiple_of(512);
        }
        (out, at)
    }

    /// Every part of a whole texture (mips and array slices, tails among
    /// them) the plan's dispatches move as the CPU detile does, byte for
    /// byte; and what the plan refuses it refuses for a reason.
    #[test]
    fn a_plan_detiles_every_part_as_the_cpu_does() {
        let mut planned = 0;
        for (w, h, slices, mips, bpe, swizzle) in [
            (256, 256, 1, 9, 4, Swizzle::SW_64KB_S),
            (300, 200, 1, 9, 8, Swizzle::SW_64KB_S),
            (128, 96, 3, 8, 16, Swizzle::SW_4KB_S),
            (37, 91, 1, 7, 4, Swizzle::SW_4KB_D),
            (512, 128, 2, 10, 8, Swizzle::SW_64KB_D),
            (64, 64, 1, 7, 16, Swizzle::SW_256B_S),
        ] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex2d,
                width: w,
                height: h,
                depth: slices,
                mips,
                element_bytes: bpe,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            let parts: Vec<(u32, u32)> = (0..slices).flat_map(|s| (0..mips).map(move |m| (m, s))).collect();
            let (places, total) = places(&layout, &parts);
            let read = layout.size;
            let plan = plan(&layout, &parts, &places, read, total).unwrap_or_else(|| panic!("{swizzle:?} {w}x{h}x{bpe}: not planned"));
            assert_eq!(plan.jobs.len(), parts.len());
            let tiled: Vec<u8> = (0..read as usize).map(|i| (i * 131 + i / 977) as u8).collect();
            let mut card = vec![0u8; total as usize];
            for job in &plan.jobs {
                run_job(job, &plan.tables, &tiled, &mut card);
            }
            for (&(mip, slice), &(offset, pitch, rows)) in parts.iter().zip(&places) {
                let m = &layout.mips[mip as usize];
                let len = pitch as usize * rows as usize;
                let mut cpu = vec![0u8; len];
                layout.detile(&tiled, mip, slice, &mut cpu, pitch as usize, len).unwrap();
                let own = (m.width * bpe) as usize;
                for y in 0..m.height as usize {
                    let a = &card[offset as usize + y * pitch as usize..][..own];
                    let b = &cpu[y * pitch as usize..][..own];
                    assert!(a == b, "{swizzle:?} {w}x{h}x{bpe} mip {mip} slice {slice} row {y}");
                }
            }
            // Short of the tiled bytes, or of the rows, it is the CPU's.
            // (Level 0, the largest, lies last.)
            assert!(super::plan(&layout, &parts, &places, read / 2, total).is_none());
            let (last, &(offset, pitch, _)) = (parts.last().unwrap(), places.last().unwrap());
            let m = &layout.mips[last.0 as usize];
            let exact = offset + u64::from(pitch) * u64::from(m.height - 1) + u64::from(m.width * bpe);
            assert!(super::plan(&layout, &parts, &places, read, exact).is_some());
            assert!(super::plan(&layout, &parts, &places, read, exact - 1).is_none());
            planned += 1;
        }
        assert_eq!(planned, 6);
        // Layouts it does not take.
        let other = |bpe, swizzle| {
            Layout::new(&Desc { dimension: Dimension::Tex2d, width: 64, height: 64, depth: 1, mips: 1, element_bytes: bpe, block: 1, samples: 1, swizzle }).unwrap()
        };
        for layout in [other(4, Swizzle::LINEAR), other(2, Swizzle::SW_64KB_S)] {
            let (places, total) = places(&layout, &[(0, 0)]);
            assert!(super::plan(&layout, &[(0, 0)], &places, layout.size, total).is_none());
        }
        assert_eq!(upload_size(1000, 3), (1008, 1020));
    }

    #[test]
    fn warp_detile_matches_the_cpu_byte_for_byte() {
        let Some(mut warp) = WarpHarness::new() else {
            return;
        };
        let shader = compile_cs(&warp.device, DETILE).expect("the detile must compile on WARP");
        for (w, h, bpe, swizzle) in [(300, 200, 8, Swizzle::SW_64KB_S), (256, 256, 4, Swizzle::SW_64KB_D), (128, 96, 16, Swizzle::SW_4KB_S)] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex2d,
                width: w,
                height: h,
                depth: 1,
                mips: 4,
                element_bytes: bpe,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            let size = layout.size as usize;
            let content: Vec<u8> = (0..size).map(|i| (i * 131 + i / 977) as u8).collect();
            let (_tiled, tiled_ptr, tiled_gpu) = warp.shared_buffer(size as u64);
            // SAFETY: the mapping holds `size` bytes.
            unsafe { std::ptr::copy_nonoverlapping(content.as_ptr(), tiled_ptr, size) };
            for mip in [0, 3] {
                let Some(g) = layout.gpu_detile(mip, 0) else {
                    assert_ne!(mip, 0, "{swizzle:?} {w}x{h}x{bpe}: mip 0 of a 2D tiled layout");
                    continue;
                };
                let row_pitch = g.width * bpe;
                let bytes = (row_pitch * g.height) as usize;
                let mut cpu = vec![0u8; bytes];
                layout.detile(&content, mip, 0, &mut cpu, row_pitch as usize, bytes).unwrap();
                let t = tables(&g);
                let (_tables, tables_ptr, tables_gpu) = warp.shared_buffer((t.len() * 4) as u64);
                let (_rows, rows_ptr, rows_gpu) = warp.shared_buffer(bytes as u64);
                let c = constants(&g, row_pitch).unwrap();
                let (x, y) = groups(&g);
                // SAFETY: our open list, live buffers, the shader's own root
                // signature; the mappings hold what is read and written.
                unsafe {
                    std::ptr::copy_nonoverlapping(t.as_ptr().cast::<u8>(), tables_ptr, t.len() * 4);
                    warp.list.SetComputeRootSignature(&shader.root);
                    warp.list.SetPipelineState(&shader.pso);
                    warp.list.SetComputeRoot32BitConstants(0, 12, c.as_ptr().cast(), 0);
                    warp.list.SetComputeRootShaderResourceView(1, tiled_gpu);
                    warp.list.SetComputeRootShaderResourceView(2, tables_gpu);
                    warp.list.SetComputeRootUnorderedAccessView(3, rows_gpu);
                    warp.list.Dispatch(x, y, 1);
                }
                warp.submit_and_wait();
                // SAFETY: the card has written the mapping.
                let gpu = unsafe { std::slice::from_raw_parts(rows_ptr.cast_const(), bytes) };
                assert!(gpu == cpu.as_slice(), "{swizzle:?} {w}x{h}x{bpe} mip {mip}");
            }
        }
    }
}
