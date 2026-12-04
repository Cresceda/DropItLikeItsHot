//! The menu's, the overlay's and the panel's pictures blended over the swap chain's
//! buffer: each picture lies in a buffer in upload memory, which a pixel
//! shader reads a dot at a time, a dot being a whole number of screen pixels
//! each way; the scissor keeps the draw to the picture's rectangle. No
//! descriptor heap (the buffer is a root view), no texture, no copy.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{PCSTR, s};

use super::font::{Picture, scale_for};
use crate::host::{Host, transition};

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=6, b0, visibility=SHADER_VISIBILITY_PIXEL), SRV(t0, visibility=SHADER_VISIBILITY_PIXEL)"
cbuffer Place : register(b0) { uint left; uint top; uint scale; uint width; uint height; uint linear_out; };
ByteAddressBuffer picture : register(t0);
[RootSignature(RS)]
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}
[RootSignature(RS)]
float4 ps(float4 at : SV_Position) : SV_Target {
    // (held inside the picture: the helper lanes of a 2x2 block on the rectangle's edge lie outside
    // the scissor, and a root view has no end: a read past it is a page fault and the device is lost)
    uint2 dot_ = min(uint2(max(int2(at.xy) - int2(left, top), 0)) / max(scale, 1u), uint2(width, height) - 1);
    uint c = picture.Load((dot_.y * width + dot_.x) * 4);
    float4 v = float4(c & 0xff, (c >> 8) & 0xff, (c >> 16) & 0xff, c >> 24) / 255.0;
    if (linear_out != 0) v.rgb = pow(v.rgb, 2.2);
    return v;
}
"#;

/// Upload buffers a picture is written into in turn: one written while the
/// card may still read the ones before (a picture changes at most once a
/// frame, and the card is a few frames behind at most).
const RING: usize = 8;

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out pointer is ours.
    unsafe {
        D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), s!("menu"), None, None, entry, target, 0, 0, &mut code, None)?;
    }
    code.ok_or_else(windows::core::Error::empty)
}

/// The shaders, their root signature and a pipeline per swap chain format.
struct Gpu {
    vs: ID3DBlob,
    ps: ID3DBlob,
    root: ID3D12RootSignature,
    pipelines: Vec<(DXGI_FORMAT, ID3D12PipelineState)>,
}

impl Gpu {
    fn new(host: &Host) -> windows::core::Result<Gpu> {
        let (vs, ps) = (compile(s!("vs"), s!("vs_5_1"))?, compile(s!("ps"), s!("ps_5_1"))?);
        // SAFETY: the blob's own bytes, alive through the call.
        let root = unsafe {
            let bytes = std::slice::from_raw_parts(vs.GetBufferPointer().cast::<u8>(), vs.GetBufferSize());
            host.device.CreateRootSignature(0, bytes)?
        };
        Ok(Gpu { vs, ps, root, pipelines: Vec::new() })
    }

    fn pipeline(&mut self, host: &Host, format: DXGI_FORMAT) -> windows::core::Result<ID3D12PipelineState> {
        if let Some((_, p)) = self.pipelines.iter().find(|(f, _)| *f == format) {
            return Ok(p.clone());
        }
        let code = |b: &ID3DBlob| D3D12_SHADER_BYTECODE {
            // SAFETY: plain queries of a live blob.
            pShaderBytecode: unsafe { b.GetBufferPointer() },
            BytecodeLength: unsafe { b.GetBufferSize() },
        };
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed copy of the root signature, alive through the call.
            pRootSignature: unsafe { std::mem::transmute_copy(&self.root) },
            VS: code(&self.vs),
            PS: code(&self.ps),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        desc.RTVFormats[0] = format;
        desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D12_BLEND_SRC_ALPHA,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ZERO,
            DestBlendAlpha: D3D12_BLEND_ONE,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        // SAFETY: a complete description whose pointers live through the call.
        let pso: ID3D12PipelineState = unsafe { host.device.CreateGraphicsPipelineState(&desc)? };
        self.pipelines.push((format, pso.clone()));
        Ok(pso)
    }
}

/// A picture's upload buffers.
struct Sprite {
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    bytes: usize,
    width: u32,
    height: u32,
    turn: usize,
    /// A picture was written.
    filled: bool,
}

impl Sprite {
    fn new(host: &Host, width: u32, height: u32) -> Option<Sprite> {
        let bytes = (width * height * 4) as usize;
        let uploads = (0..RING)
            .map(|_| host.upload_buffer(bytes as u64).inspect(|(b, _)| crate::host::vidbook::kind(b, crate::host::vidbook::Kind::Menu)))
            .collect::<Option<Vec<_>>>()?;
        Some(Sprite { uploads, bytes, width, height, turn: 0, filled: false })
    }

    fn write(&mut self, picture: &Picture) {
        self.turn = (self.turn + 1) % RING;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read RING pictures ago.
        unsafe { std::ptr::copy_nonoverlapping(picture.pixels.as_ptr(), self.uploads[self.turn].1, self.bytes) };
        self.filled = true;
    }
}

/// Which pictures a present shows.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Layers {
    pub(super) menu: bool,
    pub(super) overlay: bool,
    pub(super) panel: bool,
}

/// Where the menu, the overlay and the panel are drawn from.
#[derive(Default)]
pub(super) struct Painter {
    gpu: Option<Gpu>,
    menu: Option<Sprite>,
    overlay: Option<Sprite>,
    panel: Option<Sprite>,
    /// Something could not be made: nothing is drawn for the rest of the run.
    failed: bool,
}

// SAFETY: free-threaded D3D12 objects; the mapped memory is written only under the menu's lock.
unsafe impl Send for Painter {}

fn take(slot: &mut Option<Sprite>, host: &Host, picture: &Picture) -> bool {
    if slot.as_ref().is_none_or(|s| (s.width, s.height) != (picture.width, picture.height)) {
        // (what the card may still read is kept: the size is fixed, this happens once)
        std::mem::forget(slot.take());
        *slot = Sprite::new(host, picture.width, picture.height);
    }
    match slot {
        Some(s) => {
            s.write(picture);
            true
        }
        None => false,
    }
}

impl Painter {
    /// The menu's picture from now on.
    pub(super) fn menu(&mut self, host: &Host, picture: &Picture) {
        if !self.failed && !take(&mut self.menu, host, picture) {
            self.fail("no upload memory for the menu's picture");
        }
    }

    /// The overlay's picture from now on.
    pub(super) fn overlay(&mut self, host: &Host, picture: &Picture) {
        if !self.failed && !take(&mut self.overlay, host, picture) {
            self.fail("no upload memory for the overlay's picture");
        }
    }

    /// The stats panel's picture from now on.
    pub(super) fn panel(&mut self, host: &Host, picture: &Picture) {
        if !self.failed && !take(&mut self.panel, host, picture) {
            self.fail("no upload memory for the stats panel's picture");
        }
    }

    fn fail(&mut self, why: &str) {
        tracing::warn!("settings menu: {why}; the menu, the overlay and the stats panel are not drawn in this run");
        self.failed = true;
    }

    /// Records the blend of the pictures `shown` asks for over `back`, in
    /// the state to be copied into before and after: the overlay in the top
    /// left corner, the panel under it, the menu in the middle over both.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
        shown: Layers,
    ) {
        if self.failed {
            return;
        }
        if self.gpu.is_none() {
            match Gpu::new(host) {
                Ok(g) => self.gpu = Some(g),
                Err(e) => return self.fail(&format!("its shaders were not made ({e})")),
            }
        }
        let pso = match self.gpu.as_mut().map(|g| g.pipeline(host, format)) {
            Some(Ok(p)) => p,
            Some(Err(e)) => return self.fail(&format!("no pipeline for the swap chain's format {} ({e})", format.0)),
            None => return,
        };
        let Some(gpu) = self.gpu.as_ref() else { return };
        let scale = scale_for(height);
        let mut draws = Vec::with_capacity(3);
        let mut top = 4 * scale;
        if let Some(s) = self.overlay.as_ref().filter(|s| shown.overlay && s.filled) {
            draws.push((s, 4 * scale, top));
            top += (s.height + 4) * scale;
        }
        if let Some(s) = self.panel.as_ref().filter(|s| shown.panel && s.filled) {
            draws.push((s, 4 * scale, top));
        }
        if let Some(s) = self.menu.as_ref().filter(|s| shown.menu && s.filled) {
            let left = width.saturating_sub(s.width * scale) / 2;
            let top = height.saturating_sub(s.height * scale) / 2;
            draws.push((s, left, top));
        }
        if draws.is_empty() {
            return;
        }
        // (the swap chain's float format holds linear light; the pictures' colours are display ones)
        let linear = u32::from(format == DXGI_FORMAT_R16G16B16A16_FLOAT);
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        // SAFETY: an open list, our live root signature, pipeline and upload buffers, and the live back buffer.
        unsafe {
            list.ResourceBarrier(&[transition(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            let rtv = host.rtv(Some(back), None);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.SetGraphicsRootSignature(&gpu.root);
            list.SetPipelineState(&pso);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.RSSetViewports(&[D3D12_VIEWPORT { Width: width as f32, Height: height as f32, MaxDepth: 1.0, ..Default::default() }]);
            for (sprite, left, top) in draws {
                // (a window too small for it: nothing, not a scissor rectangle turned inside out)
                if left >= width || top >= height {
                    continue;
                }
                let right = (left + sprite.width * scale).min(width);
                let bottom = (top + sprite.height * scale).min(height);
                list.RSSetScissorRects(&[RECT { left: left as i32, top: top as i32, right: right as i32, bottom: bottom as i32 }]);
                let place = [left, top, scale, sprite.width, sprite.height, linear];
                list.SetGraphicsRoot32BitConstants(0, place.len() as u32, place.as_ptr().cast(), 0);
                list.SetGraphicsRootShaderResourceView(1, sprite.uploads[sprite.turn].0.GetGPUVirtualAddress());
                list.DrawInstanced(3, 1, 0, 0);
            }
            list.ResourceBarrier(&[transition(back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST)]);
        }
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::super::font::{self, Line, WHITE};
    use super::*;

    /// The menu's picture is blended over the middle of the buffer, and the
    /// rest of it stays as it was. Only when asked for (`--ignored`): it draws on the card, and
    /// before the shader's read was held inside the picture it hung the card.
    #[test]
    #[ignore = "draws on the card; run by name with --ignored"]
    fn the_menu_is_blended_on_gpu() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping the menu's readback: no D3D12 device");
            return;
        };
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let (width, height) = (64u32, 48u32);
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut back: Option<ID3D12Resource> = None;
        let (target, dest) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST);
        let picture = font::paint(&[Line::text("I", WHITE)], 1, None);
        let mut painter = Painter::default();
        painter.menu(host, &picture);
        let list = host.new_list().unwrap();
        // SAFETY: plain creation, an open list and live resources.
        unsafe {
            host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, target, None, &mut back).unwrap();
            let back = back.unwrap();
            list.list.ClearRenderTargetView(host.rtv(Some(&back), None), &[1.0, 0.0, 0.0, 1.0], None);
            list.list.ResourceBarrier(&[transition(&back, target, dest)]);
            painter.draw(host, &list.list, &back, (width, height), format, Layers { menu: true, ..Layers::default() });
            assert!(!painter.failed);
            list.list.ResourceBarrier(&[transition(&back, dest, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let (buffer, footprint) = crate::capture::read_back(&host.device, &list.list, &back).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let at = |x: u32, y: u32| -> [u8; 4] {
                let offset = footprint.Offset as usize + (y * footprint.Footprint.RowPitch + x * 4) as usize;
                std::slice::from_raw_parts(mapped.cast::<u8>().add(offset), 4).try_into().unwrap()
            };
            let (left, top) = ((width - picture.width) / 2, (height - picture.height) / 2);
            assert_eq!(at(0, 0), [255, 0, 0, 255]);
            assert_eq!(at(left - 1, top), [255, 0, 0, 255]);
            for (x, y) in [(0, 0), (font::RIM + 2, font::RIM + 2), (picture.width - 1, picture.height - 1)] {
                let over = picture.at(x, y).0;
                let alpha = f32::from(over[3]) / 255.0;
                let got = at(left + x, top + y);
                for c in 0..3 {
                    let under = if c == 0 { 255.0 } else { 0.0 };
                    let want = f32::from(over[c]) * alpha + under * (1.0 - alpha);
                    assert!((f32::from(got[c]) - want).abs() <= 1.5, "{x},{y}: {got:?}, wanted {want} in {c}");
                }
            }
            buffer.Unmap(0, None);
        }
    }
}
