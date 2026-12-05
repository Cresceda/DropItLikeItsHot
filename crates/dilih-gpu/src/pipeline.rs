//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// The reflections' miss program (`crate::ambient::is_miss`).
    #[cfg(windows)]
    pub(crate) sky_miss: bool,
    /// The sort of the fog and cloud ray tiles (`crate::raytiles`).
    #[cfg(windows)]
    pub(crate) ray_tile_sort: bool,
    /// Its group of ray-traced effects (`crate::rtmiss`, by its program's name; 0: none).
    #[cfg(windows)]
    pub(crate) rt_group: u8,
    /// Which of the title's denoiser passes it is (`crate::rrdenoise::pass_of`; 0: none).
    #[cfg(windows)]
    pub(crate) rr_denoise: u8,
    /// The terrain virtual texture's page write (`crate::vtbake::is_page_write`).
    #[cfg(windows)]
    pub(crate) page_write: bool,
    /// Its part in the title's culling on the card (`crate::cullwatch`), by its program's name.
    #[cfg(windows)]
    pub(crate) cull: crate::cullwatch::Role,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// (`DILIH_SAMPLE_MASK`) Translated for draws under the console's sample mask
    /// (`dilih_shader::emit::with_pixel_mask`), and that twin of this pixel shader once asked
    /// for ([`Shader::masked`]).
    #[cfg(windows)]
    pub(crate) masked: bool,
    #[cfg(windows)]
    masked_twin: OnceLock<Arc<Shader>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                sky_miss: stage == "compute" && crate::ambient::is_miss(bytes),
                #[cfg(windows)]
                ray_tile_sort: stage == "compute" && make::program_name(bytes).is_some_and(|n| crate::raytiles::is_sort(&n)),
                #[cfg(windows)]
                rt_group: make::program_name(bytes).map_or(0, |n| crate::rtmiss::group(&n)),
                #[cfg(windows)]
                rr_denoise: if stage == "compute" {
                    crate::rrdenoise::pass_of(make::program_name(bytes).as_deref(), &full.to_hex()[..16])
                } else {
                    0
                },
                #[cfg(windows)]
                page_write: crate::vtbake::is_page_write(stage, bytes),
                #[cfg(windows)]
                cull: if matches!(stage, "compute" | "pixel") {
                    make::program_name(bytes).map_or(crate::cullwatch::Role::None, |n| crate::cullwatch::role_of(&n))
                } else {
                    crate::cullwatch::Role::None
                },
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                masked: false,
                #[cfg(windows)]
                masked_twin: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: dilih_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<dilih_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it can store to buffer memory otherwise than through a buffer view
    /// ([`storesbound::stores_past_views`]); true when its code is not known.
    pub(crate) stores_past_views: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
    /// Whether all it stores to buffers goes through views bound to it, once asked
    /// ([`stores_bound`]; `DILIH_INDIRECT_BATCH=4`).
    pub(crate) bound: std::sync::atomic::AtomicU8,
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let mut done = translate(&self.container, self.masked);
                // A program that does not translate, with a replacement whose interface is made from
                // the console layout (`shader_replace::without_translation`).
                let mut without = false;
                if done.is_err()
                    && let Some(t) = untranslated(&self.container, &self.hash, self.stage)
                {
                    done = Ok(t);
                    without = true;
                }
                // `DILIH_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("DILIH_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                // (`DILIH_SHADER_REPLACE`) Our own code for the program in place of the translation's,
                // its bindings the translation's; after the save, which keeps the translator's output.
                match &mut done {
                    Ok(t) => {
                        if crate::shader_replace::apply(&self.hash, self.stage, &mut t.host).is_none() && without {
                            done = Err("it does not translate, and its replacement was refused".to_owned());
                        }
                    }
                    Err(_) => crate::shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(windows)]
impl Shader {
    /// (`DILIH_SAMPLE_MASK`) This pixel shader as translated for draws under the console's sample
    /// mask: another shader to pipelines and the pipeline library (its hash ends in "-mask").
    pub(crate) fn masked(&self) -> Arc<Shader> {
        self.masked_twin
            .get_or_init(|| {
                Arc::new(Shader {
                    stage: self.stage,
                    hash: format!("{}-mask", self.hash),
                    container: self.container.clone(),
                    ambient: self.ambient,
                    sky_miss: self.sky_miss,
                    ray_tile_sort: self.ray_tile_sort,
                    rt_group: self.rt_group,
                    rr_denoise: self.rr_denoise,
                    page_write: self.page_write,
                    cull: self.cull,
                    translated: OnceLock::new(),
                    masked: true,
                    masked_twin: OnceLock::new(),
                })
            })
            .clone()
    }

    /// The program's name as its container carries it (for log lines).
    #[cfg(windows)]
    pub(crate) fn program_name(&self) -> Option<String> {
        make::program_name(&self.container)
    }

    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<dilih_shader::NativeProgram>> {
        use dilih_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        dilih_shader::native_programs(part.data).ok()
    }
}

#[cfg(windows)]
fn translate(container: &[u8], masked: bool) -> Result<Translated, String> {
    use dilih_shader::{Container, FourCC};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => dilih_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = if masked { crate::shader_cache::host_shader_masked(container)? } else { crate::shader_cache::host_shader(container)? };
    Ok(translated_as(container, programs, host))
}

/// For a program that does not translate, what its replacement binds when the folder has one
/// with an interface (`shader_replace::without_translation`), as [`translate`] gives it.
#[cfg(windows)]
fn untranslated(container: &[u8], hash: &str, stage: &str) -> Option<Translated> {
    use dilih_shader::{Container, FourCC, HwStage};
    let c = Container::parse(container).ok()?;
    let programs = dilih_shader::native_programs(c.part(FourCC::DXIL)?.data).ok()?;
    let native = programs.iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))?;
    let host = crate::shader_replace::without_translation(hash, stage, native)?;
    Some(translated_as(container, programs, host))
}

/// The console programs `programs` of `container` with `host` their host shader.
#[cfg(windows)]
fn translated_as(container: &[u8], programs: Vec<dilih_shader::NativeProgram>, host: dilih_shader::emit::HostShader) -> Translated {
    use dilih_shader::HwStage;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        dilih_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let stores_past_views = programs.is_empty() || programs.iter().any(storesbound::stores_past_views);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views, host.table_reads.as_deref());
    #[cfg(windows)]
    crate::hwrt::note_program(container, &host.ray_queries);
    Translated {
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        stores_past_views,
        picks: Default::default(),
        bound: Default::default(),
    }
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `DILIH_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use dilih_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| dilih_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(dilih_shader::spill::is_spilled))
}

/// (#127 DXR-3, `DILIH_DXR=1`) If `shaders` are a compute pipeline whose
/// program tests rays against tree nodes (`image_bvh*`), the name its
/// dispatches are counted under: program name and hash. Said once with its
/// bindings, which a host ray query replacement has to read the same way.
#[cfg(windows)]
fn tracer(shaders: &[Arc<Shader>]) -> Option<Arc<str>> {
    use dilih_shader::{Container, FourCC};
    let [shader] = shaders else { return None };
    if shader.stage != "compute" || !crate::switch::on("DILIH_DXR") {
        return None;
    }
    // (#127) The structure builder's programs are counted too, by hash: whether the ones that
    // rehydrate the title's compressed bottom levels (LeafRehydration, DecompressHeader) run.
    if of_builder(shaders) {
        let name = make::program_name(&shader.container).or_else(|| builder_kernel(&shader.container).map(str::to_owned));
        return Some(Arc::from(format!("builder {} {}", name.as_deref().unwrap_or("?"), shader.hash)));
    }
    let c = Container::parse(&shader.container).ok()?;
    let programs = dilih_shader::native_programs(c.part(FourCC::DXIL)?.data).ok()?;
    let p = programs.iter().find(|p| crate::dxr::traces(&p.code))?;
    let name = make::program_name(&shader.container).unwrap_or_else(|| "compute".into());
    let name: Arc<str> = Arc::from(format!("{name} {}", shader.hash));
    tracing::info!(
        "dxr: trace program {name} made: {} lanes, layout {:?}; reads {:?} (DILIH_DXR=1)",
        if p.wave64 { 64 } else { 32 },
        p.layout,
        p.used
    );
    Some(name)
}

/// (#127) The structure builder's kernel a container is, by the entry names its bitcode keeps
/// (the builder's own names, as `XboxBvhBuilder` carries them), longest first so a name is
/// not taken for one it contains.
#[cfg(windows)]
fn builder_kernel(container: &[u8]) -> Option<&'static str> {
    const KERNELS: [&str; 24] = [
        "ValidateRehydrateAccelerationStructureBuildDesc",
        "InitPartitionedHeaders",
        "ComputeInstanceBounds",
        "BuildNodeGraphLBVH",
        "RearrangeTriangles",
        "BuildApexPointMap",
        "PT_WriteInstances",
        "CopyAndCompactBVH",
        "PT_ConstructBVH4",
        "PT_LoadInstances",
        "CopyForBVHUpdate",
        "DecompressHeader",
        "BuildBVHSplits64",
        "LeafRehydration",
        "ReloadTriangles",
        "SplitInstances",
        "BuildBVHSplits",
        "ConstructBVH4",
        "LoadInstances",
        "LoadTriangles",
        "RearrangeBVHs",
        "InitHeaders",
        "RefitBVH4",
        "BuildKDOP",
    ];
    KERNELS.iter().copied().find(|k| container.windows(k.len()).any(|w| w == k.as_bytes()))
}

/// (#127) The name a pipeline's dispatches are counted under (`DILIH_DXR`), if any.
#[cfg(windows)]
pub(crate) fn counted_name(this: This) -> Option<Arc<str>> {
    (!this.is_null()).then(|| pipeline(this).tracer.clone()).flatten()
}

/// The part of the title's pipeline `this` in its culling on the card (`crate::cullwatch`).
#[cfg(windows)]
pub(crate) fn cull_role(this: This) -> crate::cullwatch::Role {
    if this.is_null() { crate::cullwatch::Role::None } else { pipeline(this).cull }
}

/// (#127) Counts a dispatch of the title's pipeline `this` if it traces.
#[cfg(windows)]
pub(crate) fn note_trace(this: This) {
    if let Some(name) = (!this.is_null()).then(|| pipeline(this).tracer.as_ref()).flatten() {
        crate::dxr::dispatched(name);
    }
}

/// `DILIH_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("DILIH_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// The name the pass times (`DILIH_PASS_TIMES`) sum the title pipeline
/// `this`'s draws and dispatches under.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn label(this: This) -> Arc<str> {
    if this.is_null() {
        return Arc::from("no pipeline");
    }
    let p = pipeline(this);
    p.host.label(p.builder)
}

/// The name the pipeline profile (`DILIH_PSO_PROF`) gives the title
/// pipeline `this`: its programs' names and its shaders' hashes. Any build.
#[cfg(windows)]
pub(crate) fn prof_label(this: This) -> Arc<str> {
    if this.is_null() {
        return Arc::from("no pipeline");
    }
    let p = pipeline(this);
    p.host.prof_label(p.builder)
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// Whether the title's rays find what is there this frame: its structure builder runs, or
/// native ray tracing builds the structures. The stand-ins for traced light
/// (`crate::ambient`, the sky-miss rule) stand aside then.
#[cfg(windows)]
pub(crate) fn rays_found() -> bool {
    builder_runs() || crate::hwrt::active()
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    if !*ALLOWED.get_or_init(|| std::env::var_os("DILIH_BVH_BUILDER").is_some_and(|v| v == "1")) {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures (image
/// instructions) and to the program's own scratch memory do not count:
/// neither reaches a buffer's host copy.
#[cfg(windows)]
fn stores(program: &dilih_shader::NativeProgram) -> bool {
    use dilih_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &dilih_shader::NativeProgram) -> bool {
    use dilih_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
    /// (#127, `DILIH_DXR=1`) Its program traces rays: the name its
    /// dispatches are counted under ([`tracer`]).
    #[cfg(windows)]
    tracer: Option<Arc<str>>,
    /// Its part in the title's culling on the card: its first program's that has one.
    #[cfg(windows)]
    cull: crate::cullwatch::Role,
    /// (`DILIH_SAMPLE_MASK`) What the host pipeline for draws under the console's sample mask is
    /// made from ([`host_pipeline_masked`]); `None` without a pixel shader. And whether a draw
    /// asked for it yet (noted for the next run once).
    #[cfg(windows)]
    masked: OnceLock<Option<Arc<make::Pending>>>,
    #[cfg(windows)]
    masked_noted: std::sync::atomic::AtomicBool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// As [`host_pipeline`], for a draw into render target and depth views of the formats
/// `bound`: if a bound view has another format than the title's pipeline declares for its
/// slot (`host::formats_differ`), the host pipeline of the same shaders and state made
/// for the bound formats (`make::for_formats`). A draw whose views are as declared pays
/// one comparison of nine words.
#[cfg(windows)]
pub(crate) fn host_pipeline_for<'a>(this: This, bound: &host::TargetFormats) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = &pipeline(this).host;
    if p.formats != *bound && host::formats_differ(&p.formats, bound) {
        return make::for_formats(p, bound);
    }
    make::ready(p)
}

/// `DILIH_SAMPLE_MASK=1` (off by default): draws under the console's sample mask
/// (`OMSetSampleMaskX`, list method 0x470; the title's fades between levels of detail) take a
/// pipeline whose pixel shader discards the pixels the mask leaves out, once it is made
/// ([`host_pipeline_masked`]); off, the mask is ignored and those draws cover every pixel.
pub(crate) fn sample_mask_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_SAMPLE_MASK").is_some_and(|v| v == "1");
        if on {
            tracing::info!("draws under the console's sample mask discard the pixels it leaves out (DILIH_SAMPLE_MASK=1)");
        }
        on
    })
}

/// (`DILIH_SAMPLE_MASK`) The host pipeline of a title pipeline for a draw under the console's
/// sample mask into views of the formats `bound`: its pixel shader discards the pixels the mask
/// leaves out (`dilih_shader::emit::with_pixel_mask`). `None` while it is being made (its first
/// use starts that, without waiting) or when there is none; the draw then takes
/// [`host_pipeline_for`].
#[cfg(windows)]
pub(crate) fn host_pipeline_masked<'a>(this: This, bound: &host::TargetFormats) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let masked = pipeline(this).masked_pending(true)?;
    make::made_or_start(masked, bound)
}

#[cfg(windows)]
impl Pipeline {
    /// The sample-mask variant's pending host pipeline (`None` without a pixel shader, or when
    /// the plain one is left out). `drawn`: asked for by a draw, which notes it for the next run
    /// ([`make::masked_drawn`]).
    fn masked_pending(&self, drawn: bool) -> Option<&Arc<make::Pending>> {
        let masked = self
            .masked
            .get_or_init(|| {
                let ps = self.shaders.iter().position(|s| s.stage == "pixel")?;
                if make::is_left_out(&self.host) {
                    return None;
                }
                let mut shaders = self.shaders.clone();
                shaders[ps] = shaders[ps].masked();
                let graphics = self.host.graphics.as_deref().map(|g| Box::new(g.with_formats(&g.formats())));
                Some(Arc::new(make::Pending::new(shaders, graphics)))
            })
            .as_ref();
        if drawn && masked.is_some() && !self.masked_noted.swap(true, std::sync::atomic::Ordering::Relaxed) {
            make::masked_drawn(&self.host);
        }
        masked
    }
}

/// (#75) Whether the host pipeline of `this` (or a variant of it) is still being made.
#[cfg(windows)]
pub(crate) fn being_made(this: This) -> bool {
    !this.is_null() && make::being_made(&pipeline(this).host)
}

/// (#109) As [`make::drop_kind`]; 3 for no pipeline set.
#[cfg(windows)]
pub(crate) fn drop_kind(this: This) -> usize {
    if this.is_null() { 3 } else { make::drop_kind(&pipeline(this).host) }
}

/// Pipelines made again for the formats bound at their draw, since the start.
#[cfg(windows)]
pub(crate) fn variants_made() -> u64 {
    make::VARIANTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "DILIH_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("DILIH_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p).map(|hash| format!("skipped shader {hash}")).or_else(|| {
            let why = make::missing(&p.host);
            if why.is_some() {
                make::note_dropped(&p.host);
            }
            why
        })
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// (diagnostics) Counts a dispatch (`indirect`: an indirect one) of
/// `this` run or dropped, if it is of a program left out by name.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_family(this: This, indirect: bool, ran: bool) {
    if this.is_null() {
        return;
    }
    if let Some(f) = pipeline(this).host.family {
        make::FAMILY_RUNS[f][usize::from(indirect) * 2 + usize::from(!ran)]
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// (diagnostics) The pending-pipelines lines (`make::report`).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn pending_report(frames: f64) {
    make::report(frames);
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    // (C3, `DILIH_PIPELINE_METHODS`) After a failed 0x1c8 / 0x218 call.
    #[cfg(windows)]
    crate::device::methods::made(shaders.iter().any(|s| s.stage == "compute"));
    #[cfg(windows)]
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    #[cfg(windows)]
    let tracer = tracer(&shaders);
    #[cfg(windows)]
    let cull = shaders.iter().map(|s| s.cull).find(|r| *r != crate::cullwatch::Role::None).unwrap_or(crate::cullwatch::Role::None);
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        #[cfg(windows)]
        tracer,
        #[cfg(windows)]
        cull,
        #[cfg(windows)]
        masked: OnceLock::new(),
        #[cfg(windows)]
        masked_noted: std::sync::atomic::AtomicBool::new(false),
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    // (`DILIH_SAMPLE_MASK`) Drawn under a sample mask in an earlier run: its masked variant is
    // started now too (made at its first masked draw it took ~440 ms there; Darner ee0136e).
    #[cfg(windows)]
    if make::masked_wanted(&pipeline.host)
        && let Some(masked) = pipeline.masked_pending(false)
    {
        make::early(masked);
    }
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    #[cfg(windows)]
    graphics.integer_targets_unblended();
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
pub(crate) mod library;
/// Static samplers in one order in every process (`DILIH_SAMPLERS_FIXED`).
mod samplers;
/// (`DILIH_SAMPLERS_FIRST`) The host device was made: static samplers get their places first.
#[cfg(windows)]
pub(crate) fn samplers_at_device(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) {
    samplers::at_device(device);
}
/// (`DILIH_INDIRECT_BATCH=4`) Whether a shader's buffer stores all go through views its bind declares.
#[cfg(windows)]
mod storesbound;
#[cfg(windows)]
pub(crate) use storesbound::{BOUND_SAID, stores_bound};
#[cfg(windows)]
mod make;
/// A program's name as its container carries it (`..._Wrapped`), if any.
#[cfg(windows)]
pub(crate) fn program_name(container: &[u8]) -> Option<String> {
    make::program_name(container)
}
/// In play a frame need not stand still for a pipeline being made
/// (`DILIH_PLAY_WAIT_MS=<ms>`, `DILIH_WAIT_ONCE=1`; off unless given).
#[cfg(windows)]
mod playwait;
/// A pipeline worker the driver's compiler faults under is replaced
/// (`DILIH_COMPILE_GUARD`; on by default on AMD cards).
#[cfg(windows)]
mod driver_guard;
/// (Memory plan lead 2) Whether the driver gives a pipeline's memory back when it is let go.
#[cfg(all(windows, test))]
mod pso_probe;

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
    // (`DILIH_LIBRARY_SAVE_S`) Pipelines waiting to be written.
    library::save_due();
    // (`DILIH_PLAY_WAIT_MS`, `DILIH_WAIT_ONCE`) What the waits in play did, when they did something.
    // (Nothing to say with both off.)
    playwait::say();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
}

#[cfg(test)]
mod tests {
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}
