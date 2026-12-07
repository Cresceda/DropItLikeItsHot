//! The draw that lays a drawn panel over the back buffer: a triangle over
//! the panel's rectangle (viewport and scissor), whose pixels read the
//! panel's premultiplied RGBA8 straight from its upload buffer (a root
//! view, no descriptor heap) and blend over the frame (one, one minus
//! alpha). The colours are display values; the shader makes them linear
//! for a float back buffer and PQ at paper white for an HDR10 one.
//!
//! Recorded only while a panel shows; nothing of it exists before the first.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = r#"
ByteAddressBuffer panel : register(t0);
cbuffer Place : register(b0) {
    int left;
    int top;
    uint width;
    uint flags;
    float paper_white;
};
float4 corner(uint i : SV_VertexID) : SV_Position {
    float2 uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
float4 texel(float4 at : SV_Position) : SV_Target {
    uint2 p = uint2(int2(at.xy) - int2(left, top));
    uint v = panel.Load((p.y * width + p.x) * 4);
    float4 c = float4(v & 255, (v >> 8) & 255, (v >> 16) & 255, v >> 24) / 255.0;
    if (c.a <= 0.0) {
        discard;
    }
    float3 straight = saturate(c.rgb / c.a);
    if (flags == 1u) {
        // A float back buffer holds linear values.
        float3 lo = straight / 12.92;
        float3 hi = pow((straight + 0.055) / 1.055, 2.4);
        c.rgb = float3(straight.r <= 0.04045 ? lo.r : hi.r, straight.g <= 0.04045 ? lo.g : hi.g, straight.b <= 0.04045 ? lo.b : hi.b) * c.a;
    } else if (flags == 2u) {
        // HDR10: Rec. 2020 PQ, the panel at paper white (as hdr::pq_word).
        float3 l = pow(straight, 2.2);
        float3 w = float3(
            0.6274039 * l.r + 0.3292830 * l.g + 0.0433131 * l.b,
            0.0690973 * l.r + 0.9195404 * l.g + 0.0113623 * l.b,
            0.0163914 * l.r + 0.0880133 * l.g + 0.8955953 * l.b);
        c.rgb = linear_to_pq(w * paper_white) * c.a;
    }
    return c;
}
"#;

/// The root signature and a pipeline for each back buffer format (`None`: the host refused).
struct Pass {
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "overlay: no root signature to draw panels with, none is shown");
            None
        }
    })
    .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 5 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters; the blob's bytes are used before it is dropped.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            Ok(Pass { root: device.CreateRootSignature(0, bytes)?, made: Mutex::default() })
        }
    }

    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pipeline)) = made.iter().find(|m| m.0 == format.0) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, format) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, "overlay: no pipeline to draw panels with, none is shown");
                None
            }
        };
        made.push((format.0, pipeline.clone()));
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
        let ps = crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ZERO,
            DestBlendAlpha: D3D12_BLEND_ONE,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

/// How the shader turns the panel's display values into the back buffer's:
/// 0 as they are (8 and 10 bits, SDR), 1 linear (half floats), 2 PQ (HDR10).
pub(super) fn flags(format: DXGI_FORMAT) -> Option<u32> {
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => 0,
        DXGI_FORMAT_R10G10B10A2_UNORM => u32::from(crate::hdr::hdr_active()) * 2,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 1,
        _ => return None,
    })
}

/// Records into `list` the draw of the panel in `buffer` (`width` x `height`
/// RGBA8 pixels, rows packed) over `back` (a render target of `format`) with
/// its top left corner at (`x`, `y`). Sets the list's root signature,
/// pipeline, target, viewport, scissor and topology and puts none of them
/// back. False if nothing was drawn.
#[allow(clippy::too_many_arguments)]
pub(super) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    buffer: &ID3D12Resource,
    [x, y, width, height]: [u32; 4],
) -> bool {
    let Some(flags) = flags(format) else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    let Some(pipeline) = pass.pipeline(&host.device, format) else { return false };
    let target = host.rtv(0, Some(back), None);
    // SAFETY: an open list; live resources and objects (the pass's own live as long as the process); the
    // caller keeps the buffer until the list has run.
    unsafe {
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootShaderResourceView(0, buffer.GetGPUVirtualAddress());
        let constants = [x, y, width, flags, crate::hdr::paper_white().to_bits()];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: x as f32,
            TopLeftY: y as f32,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[RECT { left: x as i32, top: y as i32, right: (x + width) as i32, bottom: (y + height) as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_blend_shader_compiles_with_fxc() {
        use windows::core::s;
        assert!(crate::host::compile(super::SOURCE, s!("corner"), s!("vs_5_1")).is_ok());
        assert!(crate::host::compile(super::SOURCE, s!("texel"), s!("ps_5_1")).is_ok());
    }
}
