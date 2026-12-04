//! Two presented planes as one image: the console's display puts the second
//! (the interface) over the first (the scene), each scaled to the screen.
//! The title presents so on Series S.

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{PCSTR, s};

use crate::host::Host;

const SOURCE: &str = r#"
#define RS "DescriptorTable(SRV(t0, numDescriptors=2), visibility=SHADER_VISIBILITY_PIXEL), RootConstants(num32BitConstants=2, b0, visibility=SHADER_VISIBILITY_PIXEL), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
Texture2D<float4> scene : register(t0);
Texture2D<float4> over : register(t1);
SamplerState smooth_ : register(s0);
cbuffer CasParams : register(b0) { float cas_sharpness; uint nan_clean; };
struct V { float4 at : SV_Position; float2 uv : TEXCOORD0; };
[RootSignature(RS)]
V vs(uint id : SV_VertexID) {
    V v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.at = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}
// (DILIH_COMPOSE_NAN=1, after jaxe) A clamp to [0,1] that a NaN or an infinity cannot blow up:
// saturate() makes a NaN 0 (black specks, a black sun where the upscaler or frame generation hands
// one over); here a NaN or +infinity is 1, -infinity 0. The test is on the bits, which the
// compiler cannot fold away as it may x != x or isnan(). Off: saturate, as before.
float clean1(float x) {
    return (nan_clean != 0 && (asuint(x) & 0x7FFFFFFFu) > 0x7F800000u) ? 1.0 : saturate(x);
}
float3 clean(float3 x) {
    return float3(clean1(x.r), clean1(x.g), clean1(x.b));
}
[RootSignature(RS)]
float4 ps(V v) : SV_Target {
    float4 s = scene.SampleLevel(smooth_, v.uv, 0);
    if (cas_sharpness > 0.001) {
        uint sw, sh;
        scene.GetDimensions(sw, sh);
        float2 inv = 1.0 / float2(max(sw, 1u), max(sh, 1u));
        float3 e = s.rgb;
        float3 b = scene.SampleLevel(smooth_, v.uv + float2(0.0, -inv.y), 0).rgb;
        float3 d = scene.SampleLevel(smooth_, v.uv + float2(-inv.x, 0.0), 0).rgb;
        float3 f = scene.SampleLevel(smooth_, v.uv + float2(inv.x, 0.0), 0).rgb;
        float3 h = scene.SampleLevel(smooth_, v.uv + float2(0.0, inv.y), 0).rgb;
        float3 mn = min(min(min(d, e), min(f, b)), h);
        float3 mx = max(max(max(d, e), max(f, b)), h);
        float3 amp = sqrt(saturate(min(mn, 1.0 - mx) / max(mx, 1e-5)));
        float peak = -1.0 / lerp(8.0, 5.0, saturate(cas_sharpness));
        float3 w = amp * peak;
        s.rgb = clean((e + (b + d + f + h) * w) / (1.0 + 4.0 * w));
    }
    float4 o = over.SampleLevel(smooth_, v.uv, 0);
    return float4(clean(o.rgb + s.rgb * (1 - clean1(o.a))), 1);
}
"#;

/// The strength of AMD FidelityFX Contrast Adaptive Sharpening on the game plane before the
/// interface goes over it: `DILIH_SHARPEN=cas[:<0..1>]`, or `DILIH_CAS=<0..1>` with
/// `DILIH_SHARPEN` unset (0, off, by default; [`crate::nis::choice`]).
fn cas_strength() -> f32 {
    match crate::nis::choice() {
        crate::nis::Sharpen::Cas(v) => v,
        _ => 0.0,
    }
}

/// (After jaxe, eikkapine/jaxe, GPL-3.0; rewritten here) `DILIH_COMPOSE_NAN=1`: the compose's
/// clamps keep a NaN from coming out black (`clean1` in [`SOURCE`]); off by default. Live: a root
/// constant of the pass, set at every compose, so the next frame shows the change.
fn nan_clean() -> bool {
    static ON: crate::live::Switch =
        crate::live::Switch::new("DILIH_COMPOSE_NAN", crate::live::unless_zero);
    ON.on()
}

/// Composes since the last line: 0 with the NaN-safe clamp, 1 without.
static COMPOSED: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The 5 s line, when frames were composed of two planes since the last one.
pub(crate) fn line() {
    use std::sync::atomic::Ordering::Relaxed;
    let [clean, plain] = COMPOSED.each_ref().map(|c| c.swap(0, Relaxed));
    if clean + plain > 0 {
        tracing::info!(
            "two-plane composes: {} with the NaN-safe clamp, {plain} with saturate (DILIH_COMPOSE_NAN {})",
            clean,
            if nan_clean() { "on" } else { "off" }
        );
    }
}

pub(crate) struct Composer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// Per presenter slot: the compose's two views (0, 1), then the NIS pass's input and
    /// output (2, 3).
    views: Vec<ID3D12DescriptorHeap>,
    step: u32,
    /// (`DILIH_SHARPEN=nis`) Per presenter slot: the sharpened scene and its size.
    sharp: Vec<Option<(ID3D12Resource, u32, u32)>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Composer {}
// SAFETY: as above.
unsafe impl Sync for Composer {}

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out pointer is
    // ours.
    unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("compose"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            None,
        )?;
    }
    code.ok_or_else(windows::core::Error::empty)
}

impl Composer {
    pub(crate) fn new(host: &Host, format: DXGI_FORMAT) -> windows::core::Result<Self> {
        let (vs, ps) = (
            compile(s!("vs"), s!("vs_5_1"))?,
            compile(s!("ps"), s!("ps_5_1"))?,
        );
        // SAFETY: the blobs' own bytes, alive through the calls.
        unsafe {
            let bytes = |b: &ID3DBlob| {
                std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
            };
            let device = &host.device;
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes(&vs))?;
            let code = |b: &ID3DBlob| D3D12_SHADER_BYTECODE {
                pShaderBytecode: b.GetBufferPointer(),
                BytecodeLength: b.GetBufferSize(),
            };
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs),
                PS: code(&ps),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            desc.RTVFormats[0] = format;
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask =
                D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let pso = device.CreateGraphicsPipelineState(&desc)?;
            Ok(Composer {
                root,
                pso,
                views: Vec::new(),
                step: device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                sharp: Vec::new(),
            })
        }
    }

    /// Each presenter command-list slot owns its own pair of SRVs. The swap
    /// chain may have several outstanding presents; the slot is selected by
    /// the completion fence, and its descriptors are only overwritten on reuse.
    pub(crate) fn record(
        &mut self,
        host: &Host,
        slot: usize,
        list: &ID3D12GraphicsCommandList,
        planes: [(&ID3D12Resource, DXGI_FORMAT); 2],
        back: &ID3D12Resource,
        (width, height): (u32, u32),
    ) -> windows::core::Result<()> {
        while self.views.len() <= slot {
            let heap = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 4,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })?
            };
            self.views.push(heap);
        }
        let views = &self.views[slot];
        // SAFETY: an open list; the views are made in slots no frame in flight
        // reads; live textures.
        unsafe {
            let (cpu, gpu) = (
                views.GetCPUDescriptorHandleForHeapStart(),
                views.GetGPUDescriptorHandleForHeapStart(),
            );
            for (i, plane) in planes.iter().enumerate() {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + (i * self.step as usize),
                };
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: plane.1,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                host.device
                    .CreateShaderResourceView(Some(plane.0), Some(&desc), at);
            }
            // (`DILIH_SHARPEN=nis`) The scene sharpened into a texture of ours, which the
            // compose reads in its place; none until the pass is compiled.
            let sharp = match crate::nis::choice() {
                crate::nis::Sharpen::Nis(strength) => {
                    let scene = planes[0];
                    let d = scene.0.GetDesc();
                    let (w, h) = (d.Width as u32, d.Height);
                    let hdr = crate::nis::is_float(scene.1);
                    match (crate::nis::pass(hdr), crate::nis::constants(strength, w, h, hdr)) {
                        (Some(pass), Some(words)) => {
                            while self.sharp.len() <= slot {
                                self.sharp.push(None);
                            }
                            let fits = matches!(&self.sharp[slot], Some((_, tw, th)) if (*tw, *th) == (w, h));
                            if !fits {
                                self.sharp[slot] = match crate::nis::target(&host.device, w, h) {
                                    Ok(t) => Some((t, w, h)),
                                    Err(e) => {
                                        tracing::warn!(error = %e, w, h, "DILIH_SHARPEN=nis: no texture for the sharpened scene");
                                        None
                                    }
                                };
                            }
                            self.sharp[slot].as_ref().map(|(t, _, _)| (pass, words, t.clone(), w, h))
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            let rgba16f = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            };
            let slot_at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: cpu.ptr + i * self.step as usize,
            };
            if let Some((pass, words, texture, w, h)) = &sharp {
                let scene = planes[0];
                // the compose's first view is the sharpened scene; the pass reads the scene
                // (view 2) and writes ours (view 3)
                host.device
                    .CreateShaderResourceView(Some(texture), Some(&rgba16f), slot_at(0));
                let scene_view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: scene.1,
                    ..rgba16f
                };
                host.device
                    .CreateShaderResourceView(Some(scene.0), Some(&scene_view), slot_at(2));
                let output = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV {
                            MipSlice: 0,
                            PlaneSlice: 0,
                        },
                    },
                };
                host.device.CreateUnorderedAccessView(
                    Some(texture),
                    None::<&ID3D12Resource>,
                    Some(&output),
                    slot_at(3),
                );
                // a compute shader reads the scene too while it is in the pixel shaders' state
                let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                let both = D3D12_RESOURCE_STATES(read.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0);
                list.ResourceBarrier(&[crate::host::transition(scene.0, read, both)]);
                list.SetDescriptorHeaps(&[Some(views.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRoot32BitConstants(0, crate::nis::WORDS as u32, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(
                    1,
                    D3D12_GPU_DESCRIPTOR_HANDLE {
                        ptr: gpu.ptr + 2 * u64::from(self.step),
                    },
                );
                list.Dispatch(w.div_ceil(crate::nis::BLOCK), h.div_ceil(crate::nis::BLOCK), 1);
                list.ResourceBarrier(&[
                    crate::host::transition(scene.0, both, read),
                    crate::host::transition(texture, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, read),
                ]);
            }
            let rtv = host.rtv(Some(back), None);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.SetDescriptorHeaps(&[Some(views.clone())]);
            list.SetGraphicsRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetGraphicsRootDescriptorTable(0, gpu);
            list.SetGraphicsRoot32BitConstant(1, cas_strength().to_bits(), 0);
            let clean = nan_clean();
            list.SetGraphicsRoot32BitConstant(1, u32::from(clean), 1);
            COMPOSED[usize::from(!clean)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            }]);
            list.DrawInstanced(3, 1, 0, 0);
            if let Some((_, _, texture, _, _)) = &sharp {
                // (back to the state the next pass writes it in)
                list.ResourceBarrier(&[crate::host::transition(
                    texture,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
        }
        Ok(())
    }
}

/// Select a legal float-sampled view of a display plane, preserving a typed
/// resource's format. Typeless resources use the corresponding display type.
pub(crate) fn view(d: &D3D12_RESOURCE_DESC) -> Option<DXGI_FORMAT> {
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return None;
    }
    match d.Format.0 {
        9 => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        23 => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        27 => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        90 => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        10 | 11 | 13 | 24 | 26 | 28 | 29 | 31 | 67 | 87 | 91 => Some(d.Format),
        _ => None,
    }
}

/// No card needed: the compiler alone.
#[cfg(test)]
mod source_tests {
    use super::*;

    /// The pass compiles with the NaN-safe clamp in it, and its root signature holds the two
    /// constants `record` sets (the sharpness and the clamp's switch).
    #[test]
    fn the_compose_compiles_with_the_nan_safe_clamp() {
        compile(s!("vs"), s!("vs_5_1")).expect("the vertex program compiles");
        compile(s!("ps"), s!("ps_5_1")).expect("the pixel program compiles");
        assert!(SOURCE.contains("num32BitConstants=2, b0"));
        assert!(SOURCE.contains("uint nan_clean;"));
        assert!(SOURCE.contains("clean(o.rgb + s.rgb * (1 - clean1(o.a)))"));
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::*;

    #[test]
    fn composes_scaled_premultiplied_plane_on_gpu() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping display-plane readback: no D3D12 device");
            return;
        };
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut compositor = Composer::new(host, format).unwrap();
        let list = host.new_list().unwrap();
        let texture = |width: u64| -> ID3D12Resource {
            let mut resource = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut resource,
                    )
                    .unwrap()
            };
            resource.unwrap()
        };
        // A half-red base at one resolution. The overlay at output resolution
        // contains transparent, half-opaque green and fully opaque blue pixels.
        let base = texture(1);
        let overlay = texture(3);
        let output = texture(3);
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let cmds = &list.list;
        unsafe {
            cmds.ClearRenderTargetView(host.rtv(Some(&base), None), &[0.5, 0.0, 0.0, 1.0], None);
            let overlay_rtv = host.rtv(Some(&overlay), None);
            let colors = [
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.5, 0.0, 0.5],
                [0.0, 0.0, 1.0, 1.0],
            ];
            for (i, color) in colors.iter().enumerate() {
                let rect = windows::Win32::Foundation::RECT {
                    left: i as i32,
                    right: i as i32 + 1,
                    top: 0,
                    bottom: 1,
                };
                cmds.ClearRenderTargetView(overlay_rtv, color, Some(&[rect]));
            }
            cmds.ResourceBarrier(&[
                crate::host::transition(&base, target, read),
                crate::host::transition(&overlay, target, read),
            ]);
            compositor
                .record(
                    host,
                    0,
                    cmds,
                    [(&base, format), (&overlay, format)],
                    &output,
                    (3, 1),
                )
                .unwrap();
            cmds.ResourceBarrier(&[crate::host::transition(
                &output,
                target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, footprint) =
                crate::capture::read_back(&host.device, cmds, &output).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let pixels: [u8; 12] = std::slice::from_raw_parts(start, 12).try_into().unwrap();
            buffer.Unmap(0, None);
            for (actual, expected) in pixels
                .iter()
                .zip([128, 0, 0, 255, 64, 128, 0, 255, 0, 0, 255, 255])
            {
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "unexpected composite {pixels:?}"
                );
            }
            eprintln!("D3D12 display-plane readback RGBA: {pixels:?}");
        }
    }
}
