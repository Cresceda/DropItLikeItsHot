//! The draw that lays a drawn panel over the back buffer: a triangle over
//! the panel's rectangle (viewport and scissor), whose pixels read the
//! panel's premultiplied RGBA8 straight from its upload buffer (a root
//! view, no descriptor heap) and blend over the frame (one, one minus
//! alpha). The colours are display values; the shader makes them linear
//! for a float back buffer and PQ at paper white for an HDR10 one.
//!
//! A root view has no bounds: the pixel shader clamps its index into the
//! panel. The 2 x 2 quads along the rectangle's edges run lanes outside it
//! (helper lanes, whose loads are made), and with an edge at an odd pixel
//! (a centred panel) their unclamped index read far outside the buffer: a
//! page fault that removed the device at the first present (DEVICE_HUNG,
//! 1.2.4's first runs).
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
    uint height;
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
    // Clamped into the panel whatever the lane: a root view is not bounds-checked (see the module's notes).
    int2 q = int2(at.xy) - int2(left, top);
    bool outside = q.x < 0 || q.y < 0 || q.x >= int(width) || q.y >= int(height);
    uint2 p = uint2(clamp(q, int2(0, 0), int2(width, height) - 1));
    uint v = panel.Load((p.y * width + p.x) * 4);
    float4 c = float4(v & 255, (v >> 8) & 255, (v >> 16) & 255, v >> 24) / 255.0;
    if (outside || c.a <= 0.0) {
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
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 6 },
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
pub(super) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    buffer: &ID3D12Resource,
    rect: [u32; 4],
) -> bool {
    let Some(flags) = flags(format) else { return false };
    let target = host.rtv(0, Some(back), None);
    draw(&host.device, list, target, format, flags, crate::hdr::paper_white(), buffer, rect)
}

/// [`record`] into the view `target` of a render target of `format`, the
/// colours turned as `flags` says ([`flags`]).
#[allow(clippy::too_many_arguments)]
fn draw(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    target: D3D12_CPU_DESCRIPTOR_HANDLE,
    format: DXGI_FORMAT,
    flags: u32,
    paper_white: f32,
    buffer: &ID3D12Resource,
    [x, y, width, height]: [u32; 4],
) -> bool {
    let Some(pass) = pass(device) else { return false };
    let Some(pipeline) = pass.pipeline(device, format) else { return false };
    // SAFETY: an open list; live resources and objects (the pass's own live as long as the process); the
    // caller keeps the buffer, `width` x `height` x 4 bytes, until the list has run.
    unsafe {
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootShaderResourceView(0, buffer.GetGPUVirtualAddress());
        let constants = [x, y, width, height, flags, paper_white.to_bits()];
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
    use super::*;

    #[test]
    fn the_blend_shader_compiles_with_fxc() {
        use windows::core::s;
        assert!(crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).is_ok());
        assert!(crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1")).is_ok());
    }

    /// Panels at odd edges, against the target's edges and the size of the whole target, drawn on a real
    /// device: the list must finish (the unclamped shader removed the device here) and each panel land on
    /// its own pixels, blended over what was there.
    #[test]
    #[ignore = "needs a D3D12 hardware device: cargo test -p larp-gpu --lib -- --ignored blend --test-threads=1"]
    fn panels_at_odd_edges_draw_and_the_list_finishes_on_a_real_device() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;
        const W: u32 = 37;
        const H: u32 = 29;
        const PITCH: u32 = 256;
        // A panel: its rectangle and its one colour (premultiplied: half see-through ember, and opaque bone).
        let panels: [([u32; 4], [u8; 4]); 4] = [
            ([3, 5, 7, 3], [128, 46, 16, 128]),
            ([0, 0, 1, 1], [244, 239, 234, 255]),
            ([W - 5, H - 3, 5, 3], [244, 239, 234, 255]),
            ([11, 9, 13, 11], [244, 239, 234, 255]),
        ];
        // SAFETY: plain object creation and recording on a device of this test; every resource lives past
        // the wait for the list.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
            let device = device.unwrap();
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let committed = |heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES| {
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)
                    .unwrap();
                made.unwrap()
            };
            let buffer_desc = |bytes: u64| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let format = DXGI_FORMAT_R8G8B8A8_UNORM;
            let target = committed(
                D3D12_HEAP_TYPE_DEFAULT,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(W),
                    Height: H,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
                .unwrap();
            let rtv = views.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&target, None, rtv);
            list.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0], None);
            // Each panel in an upload buffer of exactly its size, as the overlay makes them.
            let mut uploads = Vec::new();
            for (rect, colour) in panels {
                let bytes = u64::from(rect[2] * rect[3] * 4);
                let upload = committed(D3D12_HEAP_TYPE_UPLOAD, &buffer_desc(bytes), D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut data = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut data)).unwrap();
                std::slice::from_raw_parts_mut(data.cast::<[u8; 4]>(), (rect[2] * rect[3]) as usize).fill(colour);
                upload.Unmap(0, None);
                assert!(draw(&device, &list, rtv, format, 0, 150.0, &upload, rect), "drawn");
                uploads.push(upload);
            }
            let readback = committed(D3D12_HEAP_TYPE_READBACK, &buffer_desc(u64::from(PITCH * H)), D3D12_RESOURCE_STATE_COPY_DEST);
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&target),
                        Subresource: 0,
                        StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            }]);
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: W, Height: H, Depth: 1, RowPitch: PITCH },
            };
            list.CopyTextureRegion(
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                },
                0,
                0,
                0,
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&target),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
                None,
            );
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            let waited = WaitForSingleObject(event, 10_000);
            let _ = CloseHandle(event);
            assert_eq!(waited, WAIT_OBJECT_0, "the list did not finish in 10 s");
            assert!(device.GetDeviceRemovedReason().is_ok(), "device removed: {:?}", device.GetDeviceRemovedReason());
            assert_eq!(fence.GetCompletedValue(), 1, "the list did not finish (device removed?)");
            let mut data = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut data)).unwrap();
            let rows = std::slice::from_raw_parts(data.cast::<u8>(), (PITCH * H) as usize);
            let at = |x: u32, y: u32| {
                let i = (y * PITCH + x * 4) as usize;
                [rows[i], rows[i + 1], rows[i + 2], rows[i + 3]]
            };
            // Half ember over black: 128 + 0 x (1 - 0.5).
            assert_eq!(at(3, 5), [128, 46, 16, 255]);
            assert_eq!(at(9, 7), [128, 46, 16, 255]);
            assert_eq!(at(2, 5), [0, 0, 0, 255], "left of the first panel");
            assert_eq!(at(10, 7), [0, 0, 0, 255], "right of the first panel");
            assert_eq!(at(3, 8), [0, 0, 0, 255], "under the first panel");
            assert_eq!(at(0, 0), [244, 239, 234, 255]);
            assert_eq!(at(1, 0), [0, 0, 0, 255]);
            assert_eq!(at(W - 1, H - 1), [244, 239, 234, 255]);
            assert_eq!(at(W - 6, H - 1), [0, 0, 0, 255]);
            assert_eq!(at(11, 9), [244, 239, 234, 255]);
            assert_eq!(at(23, 19), [244, 239, 234, 255]);
            assert_eq!(at(24, 19), [0, 0, 0, 255]);
            readback.Unmap(0, None);
        }
    }
}
