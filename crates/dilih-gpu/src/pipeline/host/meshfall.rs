//! A title mesh pipeline as host pipelines for a card without mesh shaders
//! (`crate::meshfall`): the mesh program's compute form as a compute pipeline, and a
//! graphics pipeline of the vertex program that reads what it wrote and the title's pixel
//! program, under the title's graphics state (`dilih_shader::emit::mesh_fallback`).

use std::sync::Arc;

use dilih_shader::emit::{ROOT_CBV_SPACE, SLOT_MESH_OUT};
use windows::Win32::Graphics::Direct3D12::*;

use super::super::{Shader, library, samplers};
use super::{GraphicsState, HostPipeline, graphics_depth_bounds_pipeline, host_blend, link_stages_on, root_signature, stage_bindings};
use crate::host::host;

/// What a mesh pipeline drawn without mesh shaders has beside its draw pipeline (the
/// [`HostPipeline`] that holds this: the vertex program of ours and the title's pixel
/// program, whose stage is its only one).
pub(crate) struct Fallback {
    /// The mesh program's compute form as a compute pipeline. Its one stage is the mesh
    /// shader's: the mesh stage's bindings, on a compute root signature (the draw path gives
    /// it the title's graphics root arguments).
    pub(crate) expand: HostPipeline,
    /// The root parameter of the buffer (`crate::meshfall::buffer`) in `expand`'s root
    /// signature, and in the draw pipeline's.
    pub(crate) expand_out: u32,
    pub(crate) draw_out: u32,
    /// The vertices of an instance of the draw: three a primitive a group can draw
    /// (`dilih_shader::emit::MeshLayout::vertices_per_group`).
    pub(crate) vertices: u32,
    /// The groups a draw may run: what half the buffer has room for (65,535 at most).
    pub(crate) groups: u32,
}

/// The root parameter of the buffer: a root descriptor (ours: its address never changes and
/// the programs stay inside the groups the draw path lets run).
fn out_param(visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: u32::from(SLOT_MESH_OUT),
                RegisterSpace: ROOT_CBV_SPACE,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: visibility,
    }
}

fn code(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() }
}

/// One stage's root signature with the buffer's parameter after the stage's own: the
/// signature, its bytes, the stage's bindings (none without a stage), the buffer's
/// parameter, and whether its static samplers keep its pipelines out of the library
/// (`library::with_static_samplers`).
fn signature(
    stage: Option<(&Arc<Shader>, D3D12_SHADER_VISIBILITY)>,
    out: D3D12_SHADER_VISIBILITY,
    aniso: bool,
    compute: bool,
) -> Option<(ID3D12RootSignature, Vec<u8>, Option<super::Stage>, u32, bool)> {
    let host = host()?;
    let mut params = Vec::new();
    let mut ranges = Vec::new();
    let mut static_samplers = Vec::new();
    let bound = match stage {
        Some((shader, visibility)) => Some(stage_bindings(shader, visibility, aniso, &mut params, &mut ranges, &mut static_samplers)?),
        None => None,
    };
    let out_at = params.len() as u32;
    params.push(out_param(out));
    if !static_samplers.is_empty() {
        samplers::register(&host.device);
        samplers::note(&static_samplers);
    }
    let unplaced = !static_samplers.is_empty() && !samplers::all_placed(&static_samplers);
    match root_signature(&host.device, &params, &static_samplers, compute) {
        Ok((root, blob)) => Some((root, blob, bound, out_at, unplaced)),
        Err(e) => {
            tracing::warn!(target: "dilih_gpu::meshfall", error = %e, compute, "mesh fallback: host root signature refused");
            None
        }
    }
}

/// The host pipeline of the title's mesh pipeline `shaders` (its mesh shader `ms`, its
/// pixel shader `ps` if it has one, its graphics state `g`) for a card without mesh shaders:
/// the draw pipeline, with the mesh program's compute pipeline in its
/// [`HostPipeline::fallback`]. `None` (its draws are dropped, said) if the mesh program has
/// no compute form, a group's record does not fit the buffer, or the host refuses a
/// pipeline.
pub(super) fn make(
    shaders: &[Arc<Shader>],
    ms: &Arc<Shader>,
    ps: Option<&Arc<Shader>>,
    g: &GraphicsState,
    aniso: bool,
) -> Option<HostPipeline> {
    use std::sync::atomic::Ordering::Relaxed;
    let made = make_both(shaders, ms, ps, g, aniso);
    crate::meshfall::PIPELINES[usize::from(made.is_none())].fetch_add(1, Relaxed);
    made
}

/// [`make`], uncounted.
fn make_both(
    shaders: &[Arc<Shader>],
    ms: &Arc<Shader>,
    ps: Option<&Arc<Shader>>,
    g: &GraphicsState,
    aniso: bool,
) -> Option<HostPipeline> {
    let host = host()?;
    let ms_t = ms.translated()?;
    let ps_t = match ps {
        Some(ps) => Some(ps.translated()?),
        None => None,
    };
    let pixel = ps.zip(ps_t).map(|(ps, t)| (&ps.container[..], &t.host));
    let f = match dilih_shader::emit::mesh_fallback(&ms.container, &ms_t.host, pixel, link_stages_on()) {
        Ok(f) => f,
        Err(e) => {
            // (a mesh program is many pipelines': the first of them are said)
            static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 64 {
                tracing::warn!(target: "dilih_gpu::meshfall", error = %e, ?shaders, "mesh fallback: this mesh program has no compute form; its pipelines' draws are dropped (the first 64 such pipelines are said)");
            }
            return None;
        }
    };
    crate::meshfall::buffer()?;
    let groups = f.layout.groups_in(crate::meshfall::half_bytes());
    if groups == 0 {
        tracing::warn!(
            target: "dilih_gpu::meshfall",
            ?shaders,
            group_bytes = f.layout.group_bytes(),
            "mesh fallback: one group of this mesh program does not fit half the buffer (DILIH_MESH_FALLBACK_MB); its draws are dropped"
        );
        return None;
    }
    let name = format!("{shaders:?}");
    crate::meshfall::note_room(&name, f.layout.group_bytes(), groups);

    // The mesh program's compute form, with the mesh stage's bindings.
    let (root, blob, stage, expand_out, unplaced) =
        signature(Some((ms, D3D12_SHADER_VISIBILITY_ALL)), D3D12_SHADER_VISIBILITY_ALL, aniso, true)?;
    let expand = {
        let _samplers = library::with_static_samplers(unplaced);
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: code(&f.expand.dxil),
            ..Default::default()
        };
        let stored = library::name("mesh fallback compute", &blob, &[&f.expand.dxil[..]], "");
        let made = library::pipeline(
            &stored,
            // SAFETY: the description points at live data.
            |library, name| unsafe { library.LoadComputePipeline(name, &desc) },
            // SAFETY: as above.
            || unsafe { host.device.CreateComputePipelineState(&desc) },
        );
        match made {
            Ok(pso) => pso,
            Err(e) => {
                tracing::warn!(target: "dilih_gpu::meshfall", error = %e, ?shaders, "mesh fallback: host compute pipeline refused");
                host.log_messages();
                return None;
            }
        }
    };
    crate::host::name(&expand, || format!("{name} (the mesh program's compute form)"));
    let expand = HostPipeline {
        compute: true,
        mesh: false,
        pso: expand,
        root,
        stages: stage.into_iter().collect(),
        slots: 0,
        inputs: Vec::new(),
        rects: false,
        name: format!("{name} (the mesh program's compute form)"),
        state: String::new(),
        fallback: None,
    };

    // The draw: our vertex program (the buffer alone) and the title's pixel program.
    let (root, blob, stage, draw_out, unplaced) =
        signature(ps.map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL)), D3D12_SHADER_VISIBILITY_VERTEX, aniso, false)?;
    let pixel_code: Option<&[u8]> = f.pixel.as_ref().map(|p| &p.dxil[..]).or(ps_t.map(|t| &t.host.dxil[..]));
    let depth_bounds = super::depth_bounds_of(g, host);
    let draw = {
        let _samplers = library::with_static_samplers(unplaced);
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(&f.vertex.dxil),
            PS: pixel_code.map_or(D3D12_SHADER_BYTECODE::default(), code),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: g.sample_mask,
            RasterizerState: g.rasterizer,
            DepthStencilState: g.depth,
            // (no vertex input: the vertex and instance numbers alone)
            InputLayout: D3D12_INPUT_LAYOUT_DESC::default(),
            IBStripCutValue: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };
        let stored = library::name(
            "mesh fallback draw",
            &blob,
            &[&f.vertex.dxil[..], pixel_code.unwrap_or_default()],
            &g.describe(),
        );
        let made = if depth_bounds {
            graphics_depth_bounds_pipeline(&host.device, &root, &desc, g.depth1(), &stored)
        } else {
            library::pipeline(
                &stored,
                // SAFETY: the description points at live data.
                |library, name| unsafe { library.LoadGraphicsPipeline(name, &desc) },
                // SAFETY: as above.
                || unsafe { host.device.CreateGraphicsPipelineState(&desc) },
            )
        };
        match made {
            Ok(pso) => pso,
            Err(e) => {
                tracing::warn!(target: "dilih_gpu::meshfall", error = %e, ?shaders, "mesh fallback: host draw pipeline refused");
                host.log_messages();
                return None;
            }
        }
    };
    crate::host::name(&draw, || name.clone());
    // (under this module's own target, as "host mesh pipeline" is: one line a pipeline)
    tracing::info!(
        ?shaders,
        cut = f.cut,
        group_bytes = f.layout.group_bytes(),
        groups,
        "host mesh pipeline by the mesh fallback (a compute pipeline and a draw pipeline)"
    );
    Some(HostPipeline {
        compute: false,
        // (a mesh pipeline to the draw path: mesh dispatches are its draws)
        mesh: true,
        pso: draw,
        root,
        stages: stage.into_iter().collect(),
        slots: 0,
        inputs: Vec::new(),
        rects: false,
        name,
        state: String::new(),
        fallback: Some(Box::new(Fallback {
            expand,
            expand_out,
            draw_out,
            vertices: f.layout.vertices_per_group(),
            groups,
        })),
    })
}
