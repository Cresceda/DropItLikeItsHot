//! Detiling on the card: the console's tiled texture layout into linear rows
//! by a compute shader, instead of on the CPU (`victory_formats::texture`'s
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
//! This module is the shader and its inputs; the texture refresh path uses
//! it behind `VICTORY_GPU_DETILE` (step 2).

// (Step 2 wires this into the texture refresh; until then only the tests use it.)
#![cfg_attr(not(test), allow(dead_code))]

use victory_formats::texture::GpuDetile;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indirect::tests::{WarpHarness, compile_cs};
    use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};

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
