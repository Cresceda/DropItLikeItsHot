//! Native GFX10 programs that the console compiler stores in a `DXIL` part.
//!
//! An `XDAT` index after the program header lists blobs stored around the
//! bitcode; one or more of them hold native programs, zlib-packed (a vertex
//! shader can carry two: compiled for use with and without a geometry
//! shader). Layout as observed in shipped titles (index offsets are relative
//! to the part data):
//!
//! ```text
//! +0x18 "XDAT"  u32 entry count, u32 (0x24 seen), then per entry:
//!               u32 kind, u32 offset, u32 size
//! kind 0x0d     "XBCH" u32 version (3), u64 packed size, u64 unpacked size,
//!               zlib stream
//! unpacked      "FSSM" u32 version (0x101), u64 payload size, payload
//! payload +0x00 u64 graphics slot count (6)
//!         +0x08 u64 record offsets: LS HS ES GS VS PS (0x08..0x30),
//!               mesh 0x48, compute 0x60; unused ones are 0xDEADBEEF_DEADBEEF
//! record  +0x00 u64 code offset, +0x08 u64 code size (payload-relative),
//!         +0x14 u32 flags: bit 5 wave32 (else wave64)
//!         +0x28 u64 root layout table, +0x30 u64 used-resource table
//!               (payload-relative), +0x38 u32 and +0x3c u32 their counts
//!         +0x50 u32 bits 0-9 VGPRs used, bits 20-27 SGPRs used
//! layout  20 B: u32 root type, u32 table offset (dwords), u32 user SGPRs,
//!               u32 base register, u8 first user-data dword, u8 root slot,
//!               u16 0
//! used    20 B: u8 resource type, u8 root type, u16 0, u32 table offset
//!               (dwords), u32 lower bound, u32 stride, u8 descriptor
//!               dwords, u8 first user-data dword, u8 root slot, u8 0
//! ```
//!
//! Stage data follows the record; offsets from its end (E = record + 0x54):
//!
//! ```text
//! PS  E+0x24  32 inputs of 8 B: u8 usage, u8 signature row, u8 channel
//!             mask, u8 attribute (v_interp `attr`), u8 default, u8 second
//!             row (of a packed pair), u8 parameter slot, u8 flags (bit 0
//!             flat, 1 linear, 3 fp16, 4 fp16 packed); E+0x124 u32 count
//!     E+0x134 u32 SPI_PS_INPUT_ADDR, E+0x138 u32 DB_SHADER_CONTROL
//!     E+0x148 u32 export patch size (dwords), E+0x14c 8 patches, one per
//!             MRT: u32 code offset (dwords, -1 none), then the export code
//!             for each color format in 10 slots of 10 dwords (ZERO, 32_R,
//!             32_GR, 32_AR, FP16, UNORM16, SNORM16, UINT16, SINT16, 32_ABGR)
//! VS  E+0x24  32 inputs of 5 B: u8 usage, u8 row, u8 channel mask, u8 VGPR
//!             of channel 0 (channel k in VGPR + k), u8 highest channel;
//!             E+0xc4 u32 count
//!     E+0xc8  32 outputs of 6 B: u8 usage, u8 row, u8 parameter (`exp
//!             param<n>`), u8 row again, u8 slot, u8 flags (bit 0 fp16,
//!             bit 1 two fp16 values per dword); E+0x188 u32 count
//! CS  E+0x24  u32 COMPUTE_PGM_RSRC2, E+0x28 u32 x3 thread-group size
//! MS  E+0xc8  outputs as VS, E+0x188 count; the param byte's bit 7 marks a
//!             per-primitive output (`PSG1` row); the 3 bytes more are the
//!             second row of a packed pair, a slot, flags (bit 0 fp16, bit 1
//!             two fp16 elements packed)
//!     E+0x18c u32 SPI_VS_OUT_CONFIG, SPI_SHADER_POS_FORMAT,
//!             PA_CL_VS_OUT_CNTL, VGT_STRMOUT_CONFIG, SPI_SHADER_PGM_RSRC2_GS,
//!             VGT_GS_OUT_PRIM_TYPE, VGT_GS_INSTANCE_CNT, SPI_SHADER_IDX_FORMAT
//!     E+0x448 u16 thread-group size in lanes, u16 maximum vertices,
//!             u16 maximum primitives, u8 user SGPRs, u8 output topology
//!             (2 triangles); code follows at E+0x45c
//! record +0x4c u32 LDS bytes (`lds_byte_size`; mesh programs read it here)
//! ```
//!
//! Rows are registers of the container's signature parts (`ISG1`, `OSG1`).
//! Merged stages keep their stage data in another layout (not read).
//!
//! Other kinds seen: 0x07 program header + bitcode (or a stub when stripped),
//! 0x0a `xbop` (compiler options), 0x0e a table not decoded yet, 0x10 and
//! 0x12 16-byte blobs (0x10 is the shader hash).
//! Unknown versions are rejected so a format change shows up as an error.

use crate::ShaderError::{self, Malformed};
use crate::dxbc::{u32_at, u64_at};

const XDAT_OFFSET: usize = 0x18;
const MAX_XDAT_ENTRIES: usize = 64;
const KIND_NATIVE: u32 = 0x0d;
const XBCH_VERSION: u32 = 3;
const XBCH_HEADER: usize = 0x18;
const FSSM_VERSION: u32 = 0x101;
const FSSM_HEADER: usize = 0x10;
const GRAPHICS_SLOT_COUNT: u64 = 6;
/// Where each stage's record offset sits in the FSSM payload.
const SLOTS: [(HwStage, usize); 8] = [
    (HwStage::Ls, 0x08),
    (HwStage::Hs, 0x10),
    (HwStage::Es, 0x18),
    (HwStage::Gs, 0x20),
    (HwStage::Vs, 0x28),
    (HwStage::Ps, 0x30),
    (HwStage::Ms, 0x48),
    (HwStage::Cs, 0x60),
];
const ABSENT: u64 = 0xDEAD_BEEF_DEAD_BEEF;
const RECORD_SIZE: u64 = 0x54;
const RECORD_FLAGS: usize = 0x14;
const FLAG_WAVE32: u32 = 1 << 5;
const RECORD_REGS: usize = 0x50;
const RECORD_LAYOUT: usize = 0x28;
const RECORD_USED: usize = 0x30;
const RECORD_COUNTS: usize = 0x38;
const ENTRY_SIZE: u64 = 20;
const MAX_SEMANTICS: u32 = 32;
const PS_INPUTS: usize = 0x24;
const PS_INPUT_COUNT: usize = 0x124;
const PS_INPUT_ADDR: usize = 0x134;
const PS_DB_SHADER_CONTROL: usize = 0x138;
const PS_PATCH_SIZE: usize = 0x148;
const PS_PATCHES: usize = 0x14c;
const PATCH_SLOT_DWORDS: usize = 10;
/// The variant that exports every channel as a raw 32-bit value.
const PATCH_FULL: usize = 9;
const PATCH_BYTES: usize = 4 + 10 * PATCH_SLOT_DWORDS * 4;
const MRTS: usize = 8;
const VS_INPUTS: usize = 0x24;
const VS_INPUT_COUNT: usize = 0xc4;
const VS_OUTPUTS: usize = 0xc8;
const VS_OUTPUT_COUNT: usize = 0x188;
const CS_RSRC2: usize = 0x24;
const CS_THREADS: usize = 0x28;
const RECORD_LDS: usize = 0x4c;
const MS_CLIP_CNTL: usize = 0x194;
const MS_INFO: usize = 0x448;
const FSPX_VERSION: u32 = 1;
const FSPX_HEADER: usize = 0x10;
const FSPX_PACKET: u32 = 0;
const FSPX_CODE: u32 = 6;
const FSPX_METADATA: u32 = 7;
const PACKET_THREADS: usize = 0x0c;
const PACKET_FLAGS: usize = 0x12;
const PACKET_WAVE32: u16 = 1 << 4;
const PACKET_RSRC1: usize = 0x14;
const PACKET_RSRC2: usize = 0x18;
const FSPX_RECORDS: usize = 0x18;
const FSPX_RECORD: usize = 32;
/// Unpacked blobs are a few KiB; refuse to allocate for absurd sizes.
const MAX_UNPACKED: u64 = 16 << 20;

/// Hardware shader stage a native program runs as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HwStage {
    Ls,
    Hs,
    Es,
    Gs,
    Vs,
    Ps,
    /// Mesh shader.
    Ms,
    Cs,
}

impl HwStage {
    /// The SGPR holding user-data dword `index`: merged stages (and mesh
    /// shaders, which run as one) have 8 system SGPRs first.
    pub fn user_sgpr(self, index: u8) -> u8 {
        match self {
            HwStage::Ls | HwStage::Hs | HwStage::Es | HwStage::Gs | HwStage::Ms => index + 8,
            HwStage::Vs | HwStage::Ps | HwStage::Cs => index,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeProgram {
    pub stage: HwStage,
    /// Runs as 64 lanes per wave (else 32); sizes lane masks.
    pub wave64: bool,
    /// VGPRs the program uses (v0 up to this), the bound of indexed access.
    pub vgprs: u16,
    /// Where the root signature's parameters arrive (user SGPRs).
    pub layout: Vec<RootParam>,
    /// The descriptors the program reads, by root parameter.
    pub used: Vec<UsedResource>,
    pub io: StageIo,
    /// GFX10 machine code, as stored.
    pub code: Vec<u8>,
}

impl NativeProgram {
    /// The code with each render target's export patched for its full
    /// 32-bit format, so exports carry the shader's values unconverted (as
    /// the console does at pipeline creation for that format).
    pub fn patched_code(&self) -> Vec<u8> {
        let mut code = self.code.clone();
        dxr_splice(&mut code);
        if let StageIo::Ps { patches, .. } = &self.io {
            for p in patches {
                let at = p.offset as usize * 4;
                for (i, word) in p.code.iter().enumerate() {
                    code[at + 4 * i..at + 4 * i + 4].copy_from_slice(&word.to_le_bytes());
                }
            }
        }
        code
    }
}

/// What a semantic is, as the stage data names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Usage {
    Generic,
    ClipDistance,
    Other(u8),
}

impl Usage {
    fn from_raw(raw: u8) -> Self {
        match raw {
            6 => Usage::Generic,
            7 => Usage::ClipDistance,
            n => Usage::Other(n),
        }
    }
}

/// A pixel shader input: what `v_interp` of attribute `attr` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsInput {
    pub usage: Usage,
    /// Register in the input signature.
    pub row: u8,
    pub mask: u8,
    pub attr: u8,
    pub flat: bool,
    pub fp16: bool,
    /// Two 16-bit values per dword ([`VsOutput::pack2`]); `row2` is the
    /// second element's register.
    pub pack2: bool,
    pub row2: u8,
}

/// A vertex attribute the fetch shader loads: channel k into VGPR `vgpr + k`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsInput {
    pub usage: Usage,
    pub row: u8,
    pub mask: u8,
    pub vgpr: u8,
}

/// What `exp param<param>` of a vertex shader writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsOutput {
    pub usage: Usage,
    /// Register in the output signature.
    pub row: u8,
    pub param: u8,
    /// 16-bit values, one per dword (low half) unless `pack2`: then two per
    /// dword, channel c of this row in dword c / 2 (odd channels in the
    /// high half), then a second 16-bit row from the next whole dword (the
    /// next 16-bit row of the signature no entry names).
    pub fp16: bool,
    pub pack2: bool,
}

/// The export code of one render target for its full 32-bit format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPatch {
    pub mrt: u8,
    /// Where it goes in the code, in dwords.
    pub offset: u32,
    pub code: Vec<u32>,
}

/// Inputs and outputs, for the stages whose stage data is read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StageIo {
    #[default]
    None,
    Vs {
        inputs: Vec<VsInput>,
        outputs: Vec<VsOutput>,
    },
    Ps {
        inputs: Vec<PsInput>,
        /// `SPI_PS_INPUT_ADDR`: which system values arrive in VGPRs.
        input_addr: u32,
        /// `DB_SHADER_CONTROL`: depth export, kill.
        db_shader_control: u32,
        patches: Vec<ExportPatch>,
    },
    Cs(ComputeIo),
    Ms(MeshIo),
}

/// A mesh program's outputs and limits. It runs as one hardware NGG stage:
/// lane n of the group (`threads` lanes) exports vertex n (`exp pos`,
/// `exp param`) and primitive n (`exp prim`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshIo {
    /// `exp param<n>` targets; `param` bit 7 set: a per-primitive output,
    /// `row` then a row of the primitive signature (`PSG1`).
    pub outputs: Vec<VsOutput>,
    /// `PA_CL_VS_OUT_CNTL`: which clip and cull distances `pos1+` carry.
    pub clip_cntl: u32,
    /// Thread-group size in lanes (the HLSL group rounded up to waves).
    pub threads: u32,
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
    pub lds_bytes: u32,
}

/// A compute program's dispatch settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeIo {
    /// `COMPUTE_PGM_RSRC2`: user SGPRs, which system SGPRs and VGPRs
    /// follow them, LDS size.
    pub rsrc2: u32,
    /// Thread-group size (`numthreads`).
    pub threads: [u32; 3],
}

impl ComputeIo {
    /// User SGPRs before the system ones.
    pub fn user_sgprs(&self) -> u8 {
        (self.rsrc2 >> 1 & 0x1F) as u8
    }

    /// The SGPR of each enabled thread-group id component, in order after
    /// the user SGPRs, then the thread-group info SGPR if enabled.
    pub fn system_sgprs(&self) -> ([Option<u8>; 3], Option<u8>) {
        let mut next = self.user_sgprs();
        let mut take = |bit: u32| {
            (self.rsrc2 >> bit & 1 != 0).then(|| {
                next += 1;
                next - 1
            })
        };
        let ids = [take(7), take(8), take(9)];
        (ids, take(10))
    }

    /// SGPRs the hardware initializes: the user SGPRs, the enabled system
    /// ones, then the scratch wave offset when scratch is enabled (bit 0).
    /// The ones above hold whatever the previous wave left.
    pub fn initialized_sgprs(&self) -> u8 {
        let (ids, info) = self.system_sgprs();
        let end = ids.into_iter().chain([info]).flatten().map(|s| s + 1).max();
        end.unwrap_or(0).max(self.user_sgprs()) + (self.rsrc2 & 1) as u8
    }

    /// Thread id components in v0, v1, v2 (1 to 3).
    pub fn thread_id_vgprs(&self) -> u8 {
        (self.rsrc2 >> 11 & 3) as u8 + 1
    }

    /// LDS bytes per thread group (512-byte granules).
    pub fn lds_bytes(&self) -> u32 {
        (self.rsrc2 >> 15 & 0x1FF) * 512
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootType {
    Constants,
    /// A 64-bit buffer address.
    Descriptor,
    /// The 32-bit heap address of a descriptor table range.
    Table,
    /// A sampler the root signature fixes.
    ImmediateSampler,
    /// The 32-bit address of the CBV/SRV/UAV heap (SM 6.6 dynamic resources).
    ResourceHeap,
    /// The 32-bit address of the sampler heap.
    SamplerHeap,
    Other(u32),
}

impl RootType {
    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => RootType::Constants,
            1 => RootType::Descriptor,
            3 => RootType::Table,
            4 => RootType::ImmediateSampler,
            5 => RootType::ResourceHeap,
            6 => RootType::SamplerHeap,
            n => RootType::Other(n),
        }
    }
}

/// One root parameter (or table range) and the user SGPRs holding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootParam {
    pub root: RootType,
    /// Of the range within its table.
    pub table_offset_dwords: u32,
    /// User SGPRs from `user_data` on.
    pub sgprs: u32,
    /// Shader register of the first descriptor (`b`/`t`/`u`/`s` number).
    pub base_register: u32,
    /// First user-data dword ([`HwStage::user_sgpr`]).
    pub user_data: u8,
    /// Index of the parameter in the root signature.
    pub slot: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceType {
    Srv,
    Sampler,
    Cbv,
    Uav,
    Other(u8),
}

/// A descriptor range the program reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsedResource {
    pub kind: ResourceType,
    pub root: RootType,
    pub table_offset_dwords: u32,
    /// Shader register of the first descriptor read.
    pub lower_bound: u32,
    pub stride: u32,
    /// Size of the descriptor (4 or 8).
    pub dwords: u8,
    pub user_data: u8,
    pub slot: u8,
}

/// The native programs in a `DXIL` part's data, or in an `ACCC` part's
/// ([`fspx_program`]); empty for the PC layout.
pub fn native_programs(part: &[u8]) -> Result<Vec<NativeProgram>, ShaderError> {
    if part.starts_with(b"FSPX") {
        return Ok(vec![fspx_program(part)?]);
    }
    if part.get(XDAT_OFFSET..XDAT_OFFSET + 4) != Some(b"XDAT") {
        return Ok(Vec::new());
    }
    let count = u32_at(part, XDAT_OFFSET + 4)? as usize;
    if count > MAX_XDAT_ENTRIES {
        return Err(Malformed("implausible XDAT entry count"));
    }
    let mut out = Vec::new();
    for i in 0..count {
        let at = XDAT_OFFSET + 12 + 12 * i;
        if u32_at(part, at)? != KIND_NATIVE {
            continue;
        }
        let offset = u32_at(part, at + 4)?.into();
        let size = u32_at(part, at + 8)?.into();
        let blob = bytes(part, offset, size).ok_or(Malformed("XDAT entry out of bounds"))?;
        out.extend(programs(&unpack(blob)?)?);
    }
    Ok(out)
}

/// The compute program of an `ACCC` part, which a container carries in place
/// of `DXIL` when another compiler made the native code (the AMD
/// FidelityFX upscaler's shaders). Layout as observed (offsets from "FSPX"):
///
/// ```text
/// +0x00 "FSPX" u32 version (1), u32 entry count, u32 size; entries of 16 B
///       from +0x10: u32 kind, u32 offset, u32 size, u32 0
/// kind 0  pipeline registers, 0x1c B: +0x0c u16 x3 thread-group size,
///         +0x12 u16 flags (bit 4 wave32), +0x14 COMPUTE_PGM_RSRC1,
///         +0x18 COMPUTE_PGM_RSRC2
/// kind 1  pipeline metadata (a hash); kind 6 the GFX10 code
/// kind 7  program metadata: u32 0x403, u32 size - 0x14, u32 code dwords,
///         u64 0, u8 0x40, u8 first user-data dword, u8 count of 0x41
///         records, u8 0; then 32-byte records from +0x18, each a u32 tag:
///   0x41  a resource the code reads: u8 resource type (as FSSM's used
///         entries), u8 root type, u16 0, u32 table offset (dwords), u32
///         register, u32 view dimension (1 buffer, 4 2D, 0 root view),
///         u8 descriptor dwords, u8 user-data dword, u8 root slot, u8 0,
///         u32 -1, u32 0
///   0x42  a view declaration: u32 0, u8 1, u8 class (0 SRV, 1 UAV),
///         u8 resource kind (DXIL's), u8 0, u32 register
///   0x43  the shader hash (16 B); the last record
/// ```
pub fn fspx_program(part: &[u8]) -> Result<NativeProgram, ShaderError> {
    if u32_at(part, 4)? != FSPX_VERSION {
        return Err(Malformed("unknown FSPX version"));
    }
    let count = u32_at(part, 8)? as usize;
    if count > MAX_XDAT_ENTRIES {
        return Err(Malformed("implausible FSPX entry count"));
    }
    let entry = |kind: u32| -> Result<&[u8], ShaderError> {
        for i in 0..count {
            let at = FSPX_HEADER + 16 * i;
            if u32_at(part, at)? == kind {
                let (offset, size) = (u32_at(part, at + 4)?, u32_at(part, at + 8)?);
                return bytes(part, offset.into(), size.into())
                    .ok_or(Malformed("FSPX entry out of bounds"));
            }
        }
        Err(Malformed("FSPX entry missing"))
    };
    let packet = entry(FSPX_PACKET)?;
    let code = entry(FSPX_CODE)?;
    let meta = entry(FSPX_METADATA)?;
    if u32_at(meta, 8)? as usize * 4 != code.len() {
        return Err(Malformed("FSPX code size disagrees"));
    }
    let wave64 = u16_at(packet, PACKET_FLAGS)? & PACKET_WAVE32 == 0;
    // VGPRs in granules of 4 (wave64) or 8 (wave32).
    let granules = (u32_at(packet, PACKET_RSRC1)? & 0x3F) + 1;
    let vgprs = (granules * if wave64 { 4 } else { 8 }).min(256) as u16;
    let threads = |i: usize| u16_at(packet, PACKET_THREADS + 2 * i).map(u32::from);
    let mut layout: Vec<RootParam> = Vec::new();
    let mut used = Vec::new();
    for e in meta
        .get(FSPX_RECORDS..)
        .unwrap_or(&[])
        .as_chunks::<FSPX_RECORD>()
        .0
    {
        match e[0] {
            0x41 => {}
            0x42 => continue,
            0x43 => break,
            _ => return Err(Malformed("unknown FSPX metadata record")),
        }
        let root = RootType::from_raw(e[5].into());
        let u = UsedResource {
            kind: match e[4] {
                0 => ResourceType::Srv,
                1 => ResourceType::Sampler,
                2 => ResourceType::Cbv,
                3 => ResourceType::Uav,
                n => ResourceType::Other(n),
            },
            root,
            table_offset_dwords: le32(e, 8),
            lower_bound: le32(e, 12),
            stride: 0,
            dwords: e[20],
            user_data: e[21],
            slot: e[22],
        };
        let sgprs = match root {
            RootType::Table => 1,
            RootType::Descriptor => 2,
            // The code holds its words; no user data.
            RootType::ImmediateSampler => 0,
            _ => return Err(Malformed("an FSPX resource of an unknown root type")),
        };
        if sgprs > 0 && !layout.iter().any(|p| p.slot == u.slot) {
            layout.push(RootParam {
                root,
                table_offset_dwords: 0,
                sgprs,
                base_register: u.lower_bound,
                user_data: u.user_data,
                slot: u.slot,
            });
        }
        used.push(u);
    }
    Ok(NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs,
        layout,
        used,
        io: StageIo::Cs(ComputeIo {
            rsrc2: u32_at(packet, PACKET_RSRC2)?,
            threads: [threads(0)?, threads(1)?, threads(2)?],
        }),
        code: code.to_vec(),
    })
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, ShaderError> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or(Malformed("FSPX data out of bounds"))
}

fn unpack(blob: &[u8]) -> Result<Vec<u8>, ShaderError> {
    if blob.get(0..4) != Some(b"XBCH") {
        return Err(Malformed("native blob lacks XBCH magic"));
    }
    if u32_at(blob, 4)? != XBCH_VERSION {
        return Err(Malformed("unknown XBCH version"));
    }
    let packed = u64_at(blob, 8)?;
    let unpacked = u64_at(blob, 16)?;
    if unpacked > MAX_UNPACKED {
        return Err(Malformed("implausible XBCH unpacked size"));
    }
    let stream =
        bytes(blob, XBCH_HEADER as u64, packed).ok_or(Malformed("XBCH stream out of bounds"))?;
    let out = inflate_zlib_exact(stream, unpacked as usize)
        .ok_or(Malformed("XBCH stream does not inflate to its stated size"))?;
    Ok(out)
}

/// Inflates a zlib stream incrementally up to `expected` bytes, rejecting
/// truncated, corrupt, under-filled, or oversized streams without eagerly
/// allocating the full declared size up front.
fn inflate_zlib_exact(source: &[u8], expected: usize) -> Option<Vec<u8>> {
    let mut state = zlib_rs::Inflate::new(true, 15);
    let mut out = Vec::new();
    let (mut in_pos, mut out_pos) = (0usize, 0usize);
    loop {
        if out_pos == expected {
            let mut extra = [0u8; 1];
            let status = state
                .decompress(
                    &source[in_pos..],
                    &mut extra,
                    zlib_rs::InflateFlush::NoFlush,
                )
                .ok()?;
            return (status == zlib_rs::Status::StreamEnd
                && state.total_out() as usize == expected)
                .then_some(out);
        }
        if out_pos == out.len() {
            let next_len = if out.is_empty() {
                expected.min(source.len().saturating_mul(4).max(4096))
            } else {
                out.len().saturating_mul(2).min(expected)
            };
            out.resize(next_len, 0);
        }
        let status = state
            .decompress(
                &source[in_pos..],
                &mut out[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            )
            .ok()?;
        let next_in = state.total_in() as usize;
        let next_out = state.total_out() as usize;
        match status {
            zlib_rs::Status::StreamEnd => {
                out.truncate(next_out);
                return (next_out == expected).then_some(out);
            }
            zlib_rs::Status::Ok if next_in != in_pos || next_out != out_pos => {
                in_pos = next_in;
                out_pos = next_out;
            }
            zlib_rs::Status::Ok | zlib_rs::Status::BufError => return None,
        }
    }
}

fn programs(fssm: &[u8]) -> Result<Vec<NativeProgram>, ShaderError> {
    if fssm.get(0..4) != Some(b"FSSM") {
        return Err(Malformed("native blob lacks FSSM magic"));
    }
    if u32_at(fssm, 4)? != FSSM_VERSION {
        return Err(Malformed("unknown FSSM version"));
    }
    let payload = &fssm[FSSM_HEADER.min(fssm.len())..];
    if u64_at(fssm, 8)? != payload.len() as u64 {
        return Err(Malformed("FSSM payload size disagrees"));
    }
    if u64_at(payload, 0)? != GRAPHICS_SLOT_COUNT {
        return Err(Malformed("unexpected FSSM slot count"));
    }
    let mut out = Vec::new();
    for (stage, at) in SLOTS {
        let start = u64_at(payload, at)?;
        if start == ABSENT {
            continue;
        }
        let record =
            bytes(payload, start, RECORD_SIZE).ok_or(Malformed("FSSM record out of bounds"))?;
        let code = bytes(payload, u64_at(record, 0)?, u64_at(record, 8)?)
            .ok_or(Malformed("native code out of bounds"))?;
        let vgprs = (u32_at(record, RECORD_REGS)? & 0x3FF) as u16;
        if vgprs > 256 {
            return Err(Malformed("implausible VGPR count"));
        }
        let table = |at: usize, count_at: usize| -> Result<&[u8], ShaderError> {
            let len = ENTRY_SIZE * u64::from(u32_at(record, count_at)?);
            if len == 0 {
                return Ok(&[]);
            }
            bytes(payload, u64_at(record, at)?, len)
                .ok_or(Malformed("FSSM root table out of bounds"))
        };
        let layout = table(RECORD_LAYOUT, RECORD_COUNTS)?
            .as_chunks::<{ ENTRY_SIZE as usize }>()
            .0
            .iter()
            .map(|e| RootParam {
                root: RootType::from_raw(le32(e, 0)),
                table_offset_dwords: le32(e, 4),
                sgprs: le32(e, 8),
                base_register: le32(e, 12),
                user_data: e[16],
                slot: e[17],
            })
            .collect();
        let used = table(RECORD_USED, RECORD_COUNTS + 4)?
            .as_chunks::<{ ENTRY_SIZE as usize }>()
            .0
            .iter()
            .map(|e| UsedResource {
                kind: match e[0] {
                    0 => ResourceType::Srv,
                    1 => ResourceType::Sampler,
                    2 => ResourceType::Cbv,
                    3 => ResourceType::Uav,
                    n => ResourceType::Other(n),
                },
                root: RootType::from_raw(e[1].into()),
                table_offset_dwords: le32(e, 4),
                lower_bound: le32(e, 8),
                stride: le32(e, 12),
                dwords: e[16],
                user_data: e[17],
                slot: e[18],
            })
            .collect();
        // The record is in bounds, so its end is too.
        let stage_data = &payload[(start + RECORD_SIZE) as usize..];
        let io = match stage {
            HwStage::Ps => ps_io(stage_data, code.len())?,
            HwStage::Vs => vs_io(stage_data)?,
            HwStage::Cs => StageIo::Cs(ComputeIo {
                rsrc2: u32_at(stage_data, CS_RSRC2)?,
                threads: [
                    u32_at(stage_data, CS_THREADS)?,
                    u32_at(stage_data, CS_THREADS + 4)?,
                    u32_at(stage_data, CS_THREADS + 8)?,
                ],
            }),
            HwStage::Ms => ms_io(stage_data, u32_at(record, RECORD_LDS)?)?,
            _ => StageIo::None,
        };
        out.push(NativeProgram {
            stage,
            wave64: u32_at(record, RECORD_FLAGS)? & FLAG_WAVE32 == 0,
            vgprs,
            layout,
            used,
            io,
            code: code.to_vec(),
        });
    }
    Ok(out)
}

/// The entries of `size` bytes from `at`, with their count at `count_at`.
fn semantics(data: &[u8], at: usize, size: usize, count_at: usize) -> Result<&[u8], ShaderError> {
    let count = u32_at(data, count_at)?;
    if count > MAX_SEMANTICS {
        return Err(Malformed("implausible semantic count"));
    }
    data.get(at..at + size * count as usize)
        .ok_or(Malformed("stage data out of bounds"))
}

fn ps_io(data: &[u8], code_len: usize) -> Result<StageIo, ShaderError> {
    let inputs = semantics(data, PS_INPUTS, 8, PS_INPUT_COUNT)?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|e| PsInput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            mask: e[2] & 0xf,
            attr: e[3],
            flat: e[7] & 1 != 0,
            fp16: e[7] & 8 != 0,
            pack2: e[7] & 0x10 != 0,
            row2: e[5],
        })
        .collect();
    let size = u32_at(data, PS_PATCH_SIZE)? as usize;
    if size > PATCH_SLOT_DWORDS {
        return Err(Malformed("implausible export patch size"));
    }
    let mut patches = Vec::new();
    for mrt in 0..MRTS {
        let at = PS_PATCHES + mrt * PATCH_BYTES;
        let offset = u32_at(data, at)?;
        if offset == u32::MAX {
            continue;
        }
        if (offset as usize + size) * 4 > code_len {
            return Err(Malformed("export patch outside the code"));
        }
        let full = at + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
        let code = (0..size)
            .map(|i| u32_at(data, full + 4 * i))
            .collect::<Result<_, _>>()?;
        patches.push(ExportPatch {
            mrt: mrt as u8,
            offset,
            code,
        });
    }
    Ok(StageIo::Ps {
        inputs,
        input_addr: u32_at(data, PS_INPUT_ADDR)?,
        db_shader_control: u32_at(data, PS_DB_SHADER_CONTROL)?,
        patches,
    })
}

fn vs_outputs(data: &[u8]) -> Result<Vec<VsOutput>, ShaderError> {
    Ok(semantics(data, VS_OUTPUTS, 6, VS_OUTPUT_COUNT)?
        .as_chunks::<6>()
        .0
        .iter()
        .map(|e| VsOutput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            param: e[2],
            fp16: e[5] & 1 != 0,
            pack2: e[5] & 2 != 0,
        })
        .collect())
}

fn vs_io(data: &[u8]) -> Result<StageIo, ShaderError> {
    let inputs = semantics(data, VS_INPUTS, 5, VS_INPUT_COUNT)?
        .as_chunks::<5>()
        .0
        .iter()
        .map(|e| VsInput {
            usage: Usage::from_raw(e[0]),
            row: e[1],
            mask: e[2] & 0xf,
            vgpr: e[3],
        })
        .collect();
    let outputs = vs_outputs(data)?;
    Ok(StageIo::Vs { inputs, outputs })
}

fn ms_io(data: &[u8], lds_bytes: u32) -> Result<StageIo, ShaderError> {
    let outputs = vs_outputs(data)?;
    let info = data
        .get(MS_INFO..MS_INFO + 8)
        .ok_or(Malformed("stage data out of bounds"))?;
    let half = |at: usize| u32::from(u16::from_le_bytes([info[at], info[at + 1]]));
    Ok(StageIo::Ms(MeshIo {
        outputs,
        clip_cntl: u32_at(data, MS_CLIP_CNTL)?,
        threads: half(0),
        max_vertices: half(2),
        max_primitives: half(4),
        topology: info[7],
        lds_bytes,
    }))
}

/// For entries already sized by `as_chunks`.
fn le32(entry: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(entry[at..at + 4].try_into().unwrap())
}

/// `data[offset..offset + len]` with untrusted 64-bit bounds.
fn bytes(data: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    data.get(start..start.checked_add(usize::try_from(len).ok()?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VS_CODE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    const PS_CODE: [u8; 4] = [9, 10, 11, 12];
    const VGPRS: u32 = 28;

    fn slot(stage: HwStage) -> usize {
        SLOTS.iter().find(|s| s.0 == stage).unwrap().1
    }

    /// Stage data: no semantics, and every export patch absent.
    const STAGE_DATA: usize = PS_PATCHES + MRTS * PATCH_BYTES;

    fn empty_stage_data() -> Vec<u8> {
        let mut data = vec![0; STAGE_DATA];
        for mrt in 0..MRTS {
            let at = PS_PATCHES + mrt * PATCH_BYTES;
            data[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        data
    }

    /// Where a one-program blob's stage data starts.
    fn stage_data_at(blob: &[u8], stage: HwStage) -> usize {
        FSSM_HEADER
            + u64_at(blob, FSSM_HEADER + slot(stage)).unwrap() as usize
            + RECORD_SIZE as usize
    }

    /// FSSM blob with `programs` as (stage, code) pairs.
    fn fssm(programs: &[(HwStage, &[u8])]) -> Vec<u8> {
        let mut payload = GRAPHICS_SLOT_COUNT.to_le_bytes().to_vec();
        payload.resize(slot(HwStage::Cs) + 8, 0);
        for (_, at) in SLOTS {
            payload[at..at + 8].copy_from_slice(&ABSENT.to_le_bytes());
        }
        for &(stage, code) in programs {
            let slot = slot(stage);
            let record = payload.len() as u64;
            payload[slot..slot + 8].copy_from_slice(&record.to_le_bytes());
            let code_at = record + RECORD_SIZE + STAGE_DATA as u64;
            payload.extend_from_slice(&code_at.to_le_bytes());
            payload.extend_from_slice(&(code.len() as u64).to_le_bytes());
            let flags = if stage == HwStage::Ps { FLAG_WAVE32 } else { 0 };
            payload.extend_from_slice(&[0; 4]);
            payload.extend_from_slice(&flags.to_le_bytes());
            payload.resize(record as usize + RECORD_REGS, 0);
            payload.extend_from_slice(&(VGPRS | 31 << 20).to_le_bytes());
            payload.extend_from_slice(&empty_stage_data());
            payload.extend_from_slice(code);
        }
        let mut out = b"FSSM".to_vec();
        out.extend_from_slice(&FSSM_VERSION.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    fn xbch(unpacked: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(unpacked.len())];
        let (stream, rc) =
            zlib_rs::compress_slice(&mut buf, unpacked, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let mut out = b"XBCH".to_vec();
        out.extend_from_slice(&XBCH_VERSION.to_le_bytes());
        out.extend_from_slice(&(stream.len() as u64).to_le_bytes());
        out.extend_from_slice(&(unpacked.len() as u64).to_le_bytes());
        out.extend_from_slice(stream);
        out
    }

    /// `DXIL` part data: program header, XDAT index, then the blobs.
    fn part(blobs: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = vec![0u8; XDAT_OFFSET];
        out.extend_from_slice(b"XDAT");
        out.extend_from_slice(&(blobs.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x24u32.to_le_bytes());
        let mut offset = out.len() + 12 * blobs.len();
        for (kind, blob) in blobs {
            for v in [*kind, offset as u32, blob.len() as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            offset += blob.len();
        }
        for (_, blob) in blobs {
            out.extend_from_slice(blob);
        }
        out
    }

    #[test]
    fn finds_graphics_programs() {
        let native = xbch(&fssm(&[(HwStage::Vs, &VS_CODE), (HwStage::Ps, &PS_CODE)]));
        let data = part(&[(0x0a, b"xbop"), (KIND_NATIVE, &native)]);
        let found = native_programs(&data).unwrap();
        assert_eq!(
            found,
            [
                NativeProgram {
                    stage: HwStage::Vs,
                    wave64: true,
                    vgprs: 28,
                    layout: vec![],
                    used: vec![],
                    io: StageIo::Vs {
                        inputs: vec![],
                        outputs: vec![],
                    },
                    code: VS_CODE.to_vec()
                },
                NativeProgram {
                    stage: HwStage::Ps,
                    wave64: false,
                    vgprs: 28,
                    layout: vec![],
                    used: vec![],
                    io: StageIo::Ps {
                        inputs: vec![],
                        input_addr: 0,
                        db_shader_control: 0,
                        patches: vec![],
                    },
                    code: PS_CODE.to_vec()
                },
            ]
        );
    }

    #[test]
    fn reads_root_tables() {
        let mut blob = fssm(&[(HwStage::Ps, &PS_CODE)]);
        let record = FSSM_HEADER + u64_at(&blob, FSSM_HEADER + slot(HwStage::Ps)).unwrap() as usize;
        let tables = (blob.len() - FSSM_HEADER) as u64;
        // A table range in s9 (root slot 1), and an SRV read from it.
        for v in [3u32, 2, 1, 5] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        blob.extend_from_slice(&[9, 1, 0, 0, 0, 3, 0, 0]);
        for v in [2u32, 5, 4] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        blob.extend_from_slice(&[8, 9, 1, 0]);
        let payload = (blob.len() - FSSM_HEADER) as u64;
        blob[8..16].copy_from_slice(&payload.to_le_bytes());
        blob[record + RECORD_LAYOUT..][..8].copy_from_slice(&tables.to_le_bytes());
        blob[record + RECORD_USED..][..8].copy_from_slice(&(tables + ENTRY_SIZE).to_le_bytes());
        blob[record + RECORD_COUNTS..][..8].copy_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0]);

        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        assert_eq!(
            p.layout,
            [RootParam {
                root: RootType::Table,
                table_offset_dwords: 2,
                sgprs: 1,
                base_register: 5,
                user_data: 9,
                slot: 1
            }]
        );
        assert_eq!(
            p.used,
            [UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 2,
                lower_bound: 5,
                stride: 4,
                dwords: 8,
                user_data: 9,
                slot: 1
            }]
        );

        blob[record + RECORD_COUNTS] = 9;
        assert!(native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).is_err());
    }

    #[test]
    fn reads_pixel_io_and_applies_the_full_export_patch() {
        let code = [0xBF80_0000u32; 4]; // s_nop
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut blob = fssm(&[(HwStage::Ps, &bytes)]);
        let e = stage_data_at(&blob, HwStage::Ps);
        // TEXCOORD in row 1 (xy), read as attr0, flat.
        blob[e + PS_INPUTS..][..8].copy_from_slice(&[6, 1, 3, 0, 0, 0, 1, 1]);
        blob[e + PS_INPUT_COUNT..][..4].copy_from_slice(&1u32.to_le_bytes());
        blob[e + PS_INPUT_ADDR..][..4].copy_from_slice(&2u32.to_le_bytes());
        blob[e + PS_PATCH_SIZE..][..4].copy_from_slice(&2u32.to_le_bytes());
        // MRT1 at dword 1: the 32_ABGR variant is `exp mrt1 v0-v3 done`.
        let patch = e + PS_PATCHES + PATCH_BYTES;
        blob[patch..][..4].copy_from_slice(&1u32.to_le_bytes());
        let full = patch + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
        blob[full..][..8].copy_from_slice(&[0x1f, 0x18, 0, 0xf8, 0, 1, 2, 3]);

        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        let StageIo::Ps {
            inputs,
            input_addr,
            patches,
            ..
        } = &p.io
        else {
            panic!("{:?}", p.io)
        };
        let input = PsInput {
            usage: Usage::Generic,
            row: 1,
            mask: 3,
            attr: 0,
            flat: true,
            fp16: false,
            pack2: false,
            row2: 0,
        };
        assert_eq!((&inputs[..], *input_addr), (&[input][..], 2));
        assert_eq!(patches.len(), 1);
        assert_eq!((patches[0].mrt, patches[0].offset), (1, 1));
        let patched = p.patched_code();
        assert_eq!(patched[..4], p.code[..4]);
        assert_eq!(patched[4..12], [0x1f, 0x18, 0, 0xf8, 0, 1, 2, 3]);
        assert_eq!(patched[12..], p.code[12..]);

        blob[patch..][..4].copy_from_slice(&3u32.to_le_bytes());
        assert!(native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).is_err());
    }

    #[test]
    fn finds_mesh_and_compute_programs() {
        for stage in [HwStage::Ms, HwStage::Cs] {
            let data = part(&[(KIND_NATIVE, &xbch(&fssm(&[(stage, &VS_CODE)])))]);
            let found = native_programs(&data).unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].stage, stage);
        }
    }

    #[test]
    fn reads_mesh_outputs_and_limits() {
        let mut blob = fssm(&[(HwStage::Ms, &VS_CODE)]);
        let e = stage_data_at(&blob, HwStage::Ms);
        // param0 is row 1 per vertex, param2 row 0 of the primitive signature.
        blob[e + VS_OUTPUTS..][..12].copy_from_slice(&[6, 1, 0, 0, 0, 0, 6, 0, 0x82, 0, 0, 0]);
        blob[e + VS_OUTPUT_COUNT..][..4].copy_from_slice(&2u32.to_le_bytes());
        blob[e + MS_CLIP_CNTL..][..4].copy_from_slice(&0x0040_000Fu32.to_le_bytes());
        // 128 lanes, 128 vertices, 64 primitives, 13 user SGPRs, triangles.
        blob[e + MS_INFO..][..8].copy_from_slice(&[0x80, 0, 0x80, 0, 0x40, 0, 13, 2]);
        let record = e - RECORD_SIZE as usize;
        blob[record + RECORD_LDS..][..4].copy_from_slice(&16u32.to_le_bytes());
        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        let out = |row, param| VsOutput {
            usage: Usage::Generic,
            row,
            param,
            fp16: false,
            pack2: false,
        };
        assert_eq!(
            p.io,
            StageIo::Ms(MeshIo {
                outputs: vec![out(1, 0), out(0, 0x82)],
                clip_cntl: 0x0040_000F,
                threads: 128,
                max_vertices: 128,
                max_primitives: 64,
                topology: 2,
                lds_bytes: 16,
            })
        );
    }

    #[test]
    fn mesh_stage_io_ignores_unused_vs_input_count() {
        let mut blob = fssm(&[(HwStage::Ms, &VS_CODE)]);
        let e = stage_data_at(&blob, HwStage::Ms);
        // Mesh stage data has no vertex inputs; E+0xc4 is unused by MS.
        blob[e + VS_INPUT_COUNT..][..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let p = &native_programs(&part(&[(KIND_NATIVE, &xbch(&blob))])).unwrap()[0];
        assert!(matches!(p.io, StageIo::Ms(_)));
    }

    #[test]
    fn compute_dispatch_settings() {
        // 5 user SGPRs, group id x and y, thread ids in v0-v1, 1 KiB LDS.
        let cs = ComputeIo {
            rsrc2: 0x1098A,
            threads: [16, 16, 1],
        };
        assert_eq!(cs.user_sgprs(), 5);
        assert_eq!(cs.system_sgprs(), ([Some(5), Some(6), None], None));
        assert_eq!((cs.thread_id_vgprs(), cs.lds_bytes()), (2, 1024));
        // 6 user SGPRs, all three group ids, v0-v2, no LDS.
        let cs = ComputeIo {
            rsrc2: 0x138C,
            threads: [8, 8, 1],
        };
        assert_eq!(cs.system_sgprs(), ([Some(6), Some(7), Some(8)], None));
        assert_eq!((cs.thread_id_vgprs(), cs.lds_bytes()), (3, 0));
    }

    #[test]
    fn initialized_sgprs_covers_user_system_and_scratch() {
        // 5 user SGPRs, group ids x and y (s5, s6), no scratch: s0..=s6.
        let cs = ComputeIo {
            rsrc2: 0x1098A,
            threads: [16, 16, 1],
        };
        assert_eq!(cs.initialized_sgprs(), 7);
        // All three group ids after 6 user SGPRs, plus the info SGPR: s0..=s9.
        let cs = ComputeIo {
            rsrc2: 0x78C,
            threads: [8, 8, 1],
        };
        assert_eq!(cs.initialized_sgprs(), 10);
        // The same with scratch enabled adds the wave offset: s0..=s10.
        let cs = ComputeIo {
            rsrc2: 0x78D,
            threads: [8, 8, 1],
        };
        assert_eq!(cs.initialized_sgprs(), 11);
    }

    #[test]
    fn reads_every_native_blob() {
        let es = xbch(&fssm(&[(HwStage::Es, &VS_CODE)]));
        let vs = xbch(&fssm(&[(HwStage::Vs, &VS_CODE)]));
        let data = part(&[(0x12, &[0; 16]), (KIND_NATIVE, &es), (KIND_NATIVE, &vs)]);
        let stages: Vec<_> = native_programs(&data)
            .unwrap()
            .iter()
            .map(|p| p.stage)
            .collect();
        assert_eq!(stages, [HwStage::Es, HwStage::Vs]);
    }

    #[test]
    fn pc_layout_has_none() {
        assert!(native_programs(&[0u8; 64]).unwrap().is_empty());
        assert!(
            native_programs(&part(&[(0x0a, b"xbop")]))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_corrupt_blobs() {
        let good = xbch(&fssm(&[(HwStage::Ls, &VS_CODE)]));
        let corrupt = |at: usize, byte: u8| {
            let mut blob = good.clone();
            blob[at] = byte;
            native_programs(&part(&[(KIND_NATIVE, &blob)]))
        };
        assert!(corrupt(4, 9).is_err(), "unknown version");
        assert!(corrupt(16, 0xFF).is_err(), "stated size");
        assert!(corrupt(XBCH_HEADER + 2, 0xFF).is_err(), "zlib stream");
        assert!(native_programs(&part(&[(KIND_NATIVE, &good[..20])])).is_err());

        let mut bad_record = fssm(&[(HwStage::Ls, &VS_CODE)]);
        let at = FSSM_HEADER + slot(HwStage::Ls);
        bad_record[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(native_programs(&part(&[(KIND_NATIVE, &xbch(&bad_record))])).is_err());
    }

    #[test]
    fn rejects_truncated_oversized_and_bad_checksum_xbch_streams() {
        let plain = fssm(&[(HwStage::Vs, &VS_CODE)]);
        let good = xbch(&plain);
        assert_eq!(unpack(&good).unwrap(), plain);

        // Truncated zlib stream (drop last byte, update packed length).
        let mut truncated = good[..good.len() - 1].to_vec();
        let new_packed = (truncated.len() - XBCH_HEADER) as u64;
        truncated[8..16].copy_from_slice(&new_packed.to_le_bytes());
        assert!(unpack(&truncated).is_err());

        // Stated unpacked size smaller than the inflated output.
        let mut oversized = good.clone();
        oversized[16..24].copy_from_slice(&((plain.len() - 1) as u64).to_le_bytes());
        assert!(unpack(&oversized).is_err());

        // Stated unpacked size larger than the inflated output.
        let mut underfilled = good.clone();
        underfilled[16..24].copy_from_slice(&((plain.len() + 1) as u64).to_le_bytes());
        assert!(unpack(&underfilled).is_err());

        // Corrupt Adler-32 trailer.
        let mut bad_adler = good.clone();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert!(unpack(&bad_adler).is_err());
    }
}

/// (#127) `VICTORY_DXR_SPLICE=1` (default off): the title's sun-shadow traversal is replaced by
/// one hardware ray query against the host's top level (`emit::SLOT_DXR_TLAS`). Part of the
/// translation: the shader cache keys on it.
pub fn dxr_splice_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DXR_SPLICE").is_some_and(|v| v == "1"))
}

/// One traversal to splice: the program (its code's tag, `emit::code_tag`), the byte its
/// loop's set-up starts at with the words found there (checked: another build of the program
/// is left alone), and the words put there up to the loop's head.
struct Splice {
    tag: u64,
    at: usize,
    found: &'static [u32],
    words: &'static [u32],
    /// No-ops from the words' end up to here (nothing reaches what lay there now: the walk and,
    /// where the splice says so, all the code up to where it branches).
    head: usize,
    /// Where the words' last one (a branch) goes: past the loop.
    past: usize,
    /// (#127) A candidate stream's splice: applied only with `VICTORY_DXR_STREAM=1` as well.
    stream: bool,
    /// (#127) The switch of the ray-tracing element the splice belongs to (global illumination,
    /// reflections, shadows, irradiance): set to 0, that element keeps the title's own walks (the
    /// launcher's Ray tracing rows).
    switch: Option<&'static str>,
}

/// `CS_RaytraceShadows_Mixed_22f3acbc` (host hash 0873f80dd84a3c5c): its first traversal
/// (the sun's ray against the top level its descriptor at table byte 0x80 names; code 0x62C up
/// to the loop's head at 0x6D8). The words put there: the descriptor's load, the LDS stack's
/// pointer v13 and the saved EXEC s9 that the code after the loop reads, then the node test
/// with `unorm` clear (the spliced trace: extent v8, origin v4-v6, direction v9-v11, smallest
/// distance v7 where the inverse direction's first dword goes), its hit into v15 (the loop's
/// result: nonzero a hit, kind 1), a branch past the loop (0xDE0), no-ops to the head.
/// Misses still walk the second top level the title's way (the loop at 0x1658).
const SHADOWS_SUN: Splice = Splice {
    tag: 0x0022_57ff_1290_96eb,
    at: 0x62C,
    found: &[0xF408_0005, 0xFA00_0080, 0xD765_000D, 0x0001_00C1, 0x7E48_02C1],
    words: &[
        0xF408_0005, 0xFA00_0080, // s_load_dwordx4 s[0:3], s[10:11], 0x80
        0xD765_000D, 0x0001_00C1, // v_mbcnt_lo_u32_b32 v13, -1, 0
        0x341A_1A82, // v_lshlrev_b32 v13, 2, v13
        0xBE89_037E, // s_mov_b32 s9, exec_lo
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E4E_0200, // v_mov_b32 v39, s0 (the top level's descriptor words, as data)
        0x7E50_0201, // v_mov_b32 v40, s1
        // s[0:3] as the walk makes its node tests' descriptor (numbers, not the descriptor loaded
        // from the table: a loaded one used as a resource cannot be read as data, run D31)
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0B81, // s_brev_b32 s1, 1
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s3, 0x890003ff
        // image_bvh64_intersect_ray v[39:42], [v39, v40, v8, v4, v5, v6, v9, v10, v11, v7,
        // v39, v40], s[0:3] (unorm clear: the spliced trace; the last two its top level's base)
        0xF19C_8F07, 0x0000_2727, 0x0504_0828, 0x0B0A_0906, 0x0028_2707,
        0x7E1E_0327, // v_mov_b32 v15, v39
        0xBF82_01D8, // s_branch 0xDE0
    ],
    head: 0xDE0,
    past: 0xDE0,
    stream: false,
    switch: Some("VICTORY_RT_SHADOWS"),
};

/// `CS_TraceShadowRays_Checkerboard_c568be8a` (host hash 559d9f0184e15fe3): the sun's shadow
/// rays in daylight scenes (run D17: once a frame). A wave walks one node stream for its lanes
/// with rays (`s22`): the loop 0x14A8..0x20A8 over the top level (its descriptor at table byte
/// 0x60), the bottom levels' loop inside it. Spliced at 0x1464, after the check that some lane
/// has a ray: the walk for the lanes of `s22` only (EXEC saved in s2), the node test with
/// `unorm` clear (32-bit form: extent v15, origin v11 v14 v13, direction v18 v19 v53, smallest
/// distance v17, 0 here), its hit into v17 (nonzero a hit, kind 1) and its distance into v15
/// (what the code after the loop takes as the occluder's), EXEC back, the step count v24 0 (no
/// overflow), a branch to the code after the loop (0x20B8).
///
/// Its walk is over the near-field top level (the title's table + 0x60, 40-80 instances): with
/// only the frame's two big top levels bound the hardware trace fell back to the main one (run
/// D50: 3.6 ms a frame against the title's own walk's 0.5-1.3 ms); with the third bound
/// ([`crate::emit::SLOT_DXR_TLAS_C`]) it is under 0.24 ms (run D53).
const SHADOWS_CHECKERBOARD: Splice = Splice {
    tag: 0x8cf4_fea5_e616_778d,
    at: 0x1464,
    found: &[0xD54A_0011, 0x0201_00FF, 0xFFFF_FF80, 0x7E36_0280, 0x7E2A_5535],
    words: &[
        0xBE82_3C16, // s_and_saveexec_b32 s2, s22
        0x7E3E_0204, // v_mov_b32 v31, s4 (the top level's descriptor words, as data)
        0x7E40_0205, // v_mov_b32 v32, s5
        // image_bvh_intersect_ray v[31:34], [v31, v15, v11, v14, v13, v18, v19, v53, v17, v31,
        // v32], s[4:7] (unorm clear: the spliced trace; the last two its top level's base)
        0xF198_8F07, 0x0001_1F1F, 0x0D0E_0B0F, 0x1135_1312, 0x0000_201F,
        0x7E22_031F, // v_mov_b32 v17, v31
        0x7E1E_0320, // v_mov_b32 v15, v32
        0xBEFE_0302, // s_mov_b32 exec_lo, s2
        0x7E30_0280, // v_mov_b32 v24, 0
        0xBF82_0308, // s_branch 0x20B8
    ],
    head: 0x14A8,
    past: 0x20B8,
    stream: false,
    switch: Some("VICTORY_RT_SHADOWS"),
};

/// `CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar_43a82a92` (host hash
/// f22a76fcb967ee59): its first walk (code 0x7BC up to the code after its hit is read, 0x147C),
/// a closest-hit walk with the title's material rules, then what reads the hit. Replaced by the
/// spliced walk (modes 3, 4, 5: the material table's descriptor words s16 s17 in the pointer
/// operands, the walk's top level's base s6 s3 in the last two) and the registers the code at 0x147C reads, as the walk and its reading left them:
///
/// | | hit | none |
/// |---|---|---|
/// | v39 | object index | -1 |
/// | v18 | its triangle's node word at 48, shifted down 8 | -1 |
/// | v19 | instance index | -1 |
/// | v22 | primitive index | -1 |
/// | v23 | distance + 1e-4 | -1.0 |
/// | v24 | front face | 0 |
/// | v25, v20 | barycentrics | 0 |
/// | v26, v21 | 1 | 0 |
/// | v15 | nearest bit-9 material if at or before the hit, else 31 | the same against the extent |
///
/// The ray: origin v10 v12 v13 moved 1e-4 along the direction v7 v8 v9 (as the title moves it),
/// extent 10000. Temporaries v40-v56 (the walk wrote them too). s6 and s3 are set first as there.
const PROBES_FIRST: Splice = Splice {
    tag: 0xead3_8add_9ea8_5e08,
    at: 0x7BC,
    found: &[0x8706_FF14, 0xFFFF_FF00, 0x8703_FF15, 0x0000_00FF, 0x8801_B006],
    words: &[
        0x8706_FF14, 0xFFFF_FF00, // s_and_b32 s6, s20, 0xffffff00
        0x8703_FF15, 0x0000_00FF, // s_and_b32 s3, s21, 0xff
        0x7E1E_030A, // v_mov_b32 v15, v10
        0x7E26_030D, // v_mov_b32 v19, v13
        0x7E24_030C, // v_mov_b32 v18, v12
        0x5626_12FF, 0x38D1_B717, // v_fmac_f32 v19, 1e-4, v9
        0x561E_0EFF, 0x38D1_B717, // v_fmac_f32 v15, 1e-4, v7
        0x5624_10FF, 0x38D1_B717, // v_fmac_f32 v18, 1e-4, v8
        // The material table's descriptor words 0, 1 loaded again (s16-s19 are a resource of
        // the program's: their words are not read as data, run D31), into s22 s23 (which the
        // walk wrote and what follows writes before it reads)
        0xF404_0582, 0xFA00_0260, // s_load_dwordx2 s[22:23], s[4:5], 0x260
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E50_0216, // v_mov_b32 v40, s22
        0x7E52_0217, // v_mov_b32 v41, s23
        0x7E54_02FF, 0x461C_4000, // v_mov_b32 v42, 10000.0
        0x7E56_0280, // v_mov_b32 v43, 0
        0x7E70_0206, // v_mov_b32 v56, s6 (the walk's top level's base, as it masks it)
        0x7E72_0203, // v_mov_b32 v57, s3
        // s[24:27] as the walk makes its node tests' descriptor (numbers)
        0xBE98_0380, // s_mov_b32 s24, 0
        0xBE99_0B81, // s_brev_b32 s25, 1
        0xBE9A_03C1, // s_mov_b32 s26, -1
        0xBE9B_03FF, 0x8900_03FF, // s_mov_b32 s27, 0x890003ff
        // image_bvh64_intersect_ray v[44:47] (mode 3), v[48:51] (4), v[52:55] (5),
        // [v40, v41, v42, v15, v18, v19, v7, v8, v9, v43, v56, v57], s[24:27] (the last two
        // the walk's top level's base: which host top level the trace takes)
        0xF19C_8F1F, 0x0006_2C28, 0x120F_2A29, 0x0908_0713, 0x0039_382B,
        0xF19C_8F27, 0x0006_3028, 0x120F_2A29, 0x0908_0713, 0x0039_382B,
        0xF19C_8F2F, 0x0006_3428, 0x120F_2A29, 0x0908_0713, 0x0039_382B,
        0x7D8A_5880, // v_cmp_ne_u32 vcc, 0, v44 (a hit)
        0x024E_5CC1, // v_cndmask_b32 v39, -1, v46
        0x0224_6EC1, // v_cndmask_b32 v18, -1, v55
        0x0226_5EC1, // v_cndmask_b32 v19, -1, v47
        0x022C_60C1, // v_cndmask_b32 v22, -1, v48
        0x0670_5AFF, 0x38D1_B717, // v_add_f32 v56, 1e-4, v45
        0x022E_70F3, // v_cndmask_b32 v23, -1.0, v56
        0x7E34_032C, // v_mov_b32 v26, v44
        0x7E2A_032C, // v_mov_b32 v21, v44
        0x7E32_0331, // v_mov_b32 v25, v49
        0x7E28_0332, // v_mov_b32 v20, v50
        0x7D84_66FF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v51 (front face)
        0xD501_0018, 0x01A9_0280, // v_cndmask_b32 v24, 0, 1, vcc
        0x7C06_5B34, // v_cmp_le_f32 vcc, v52, v45 (nearest bit-9 at or before the hit)
        0x021E_6A9F, // v_cndmask_b32 v15, 31, v53
        0xBF82_02F2, // s_branch 0x147C
    ],
    head: 0x147C,
    past: 0x147C,
    stream: false,
    switch: Some("VICTORY_RT_PROBES"),
};

/// (#127) The screen probes' second and third walks (same program as [`PROBES_FIRST`]): the
/// near field over the top level at table + 0x60 from the probe ray's start; where it misses, to
/// the edge of a sphere of radius s34 about the origin (where s34 > 0) and the far field over
/// the main top level (s20 s21) for what is left of the ray; then what the title's code after
/// both (to 0x2EF0) leaves: v15 v17 (near field: bit-9 material, transparent identity), v18 v19
/// v20-v27 v29 v39 (hit: object part, instance index, barycentrics, far flag, primitive, distance
/// from the probe, front face, hit, 0x800 material + 1; 0x1000 flag; object index). Its walk
/// budget (s32) is never spent: a hardware trace has none.
const PROBES_NEAR: Splice = Splice {
    tag: 0xead3_8add_9ea8_5e08,
    at: 0x1620,
    found: &[0xF408_060E, 0xFA00_0060, 0x7E24_030A],
    words: &[
        // The near field's top level (the title's own load) and the material table's words 0, 1
        0xF408_060E, 0xFA00_0060, // s_load_dwordx4 s[24:27], s[28:29], 0x60
        0xF404_0582, 0xFA00_0260, // s_load_dwordx2 s[22:23], s[4:5], 0x260
        0x7E24_030A, // v_mov_b32 v18, v10 (the origin, 1e-4 along the ray)
        0x7E26_030C, // v_mov_b32 v19, v12
        0x7E28_030D, // v_mov_b32 v20, v13
        0x5624_0EFF, 0x38D1_B717, // v_fmac_f32 v18, 0x38d1b717, v7 (1e-4)
        0x5626_10FF, 0x38D1_B717, // v_fmac_f32 v19, 0x38d1b717, v8
        0x5628_12FF, 0x38D1_B717, // v_fmac_f32 v20, 0x38d1b717, v9
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E50_0216, // v_mov_b32 v40, s22 (the table)
        0x7E52_0217, // v_mov_b32 v41, s23
        0x7E54_031C, // v_mov_b32 v42, v28 (the extent: the probe ray's length)
        0x7E56_0280, // v_mov_b32 v43, 0
        0x7E70_0218, // v_mov_b32 v56, s24 (the top level's base words, as data)
        0x7E72_0219, // v_mov_b32 v57, s25
        // s[24:27] as the walk makes its node tests' descriptor (numbers)
        0xBE98_0380, // s_mov_b32 s24, 0
        0xBE99_0B81, // s_brev_b32 s25, 1
        0xBE9A_03C1, // s_mov_b32 s26, -1
        0xBE9B_03FF, 0x8900_03FF, // s_mov_b32 s27, 0x890003ff
        // mode 6 (near walk) v[44:47], 4 v[48:51], 5 v[52:55], 4+glc v[58:61];
        // [v40, v41, v42, v18, v19, v20, v7, v8, v9, v43, v56, v57], s[24:27]
        0xF19C_8F37, 0x0006_2C28, 0x1312_2A29, 0x0908_0714, 0x0039_382B, // image_bvh64_intersect_ray v[44:47] (mode 6)
        0xF19C_8F27, 0x0006_3028, 0x1312_2A29, 0x0908_0714, 0x0039_382B, // image_bvh64_intersect_ray v[48:51] (mode 4)
        0xF19C_8F2F, 0x0006_3428, 0x1312_2A29, 0x0908_0714, 0x0039_382B, // image_bvh64_intersect_ray v[52:55] (mode 5)
        0xF19C_AF27, 0x0006_3A28, 0x1312_2A29, 0x0908_0714, 0x0039_382B, // image_bvh64_intersect_ray v[58:61] (mode 4 glc)
        0x7C02_5B36, // v_cmp_lt_f32 vcc, v54, v45 (the nearest transparent before the hit)
        0x0222_7A80, // v_cndmask_b32 v17, 0, v61 (its identity)
        0x7C06_5B34, // v_cmp_le_f32 vcc, v52, v45 (the nearest bit-9 at or before the hit)
        0x021E_6A9F, // v_cndmask_b32 v15, 31, v53
        0x7E4C_0280, // v_mov_b32 v38, 0 (the far field's start along the ray)
        0x7E4A_0280, // v_mov_b32 v37, 0 (the far-field flag)
        // Lanes the near field missed: to the sphere's edge (radius s34)
        0x7D84_5880, // v_cmp_eq_u32 vcc, 0, v44
        0xBEA9_3C6A, // s_and_saveexec_b32 s41, vcc
        0x0E4E_2713, // v_mul_legacy_f32 v39, v19, v19
        0x0E3A_1113, // v_mul_legacy_f32 v29, v19, v8
        0x564E_2512, // v_fmac_f32 v39, v18, v18
        0x563A_0F12, // v_fmac_f32 v29, v18, v7
        0x564E_2914, // v_fmac_f32 v39, v20, v20
        0x563A_1314, // v_fmac_f32 v29, v20, v9
        0xD54B_001A, 0x849C_4422, // v_fma_f32 v26, s34, s34, -v39
        0x5634_3B1D, // v_fmac_f32 v26, v29, v29
        0x7E34_671A, // v_sqrt_f32 v26, v26
        0x084C_3B1A, // v_sub_f32 v38, v26, v29
        0xD404_006A, 0x0001_0022, // v_cmp_gt_f32 vcc, s34, 0 (a sphere)
        0x024C_4C80, // v_cndmask_b32 v38, 0, v38
        0x087C_4D1C, // v_sub_f32 v62, v28, v38 (what is left of the ray)
        0x7C02_7C80, // v_cmp_lt_f32 vcc, 0, v62
        0xBEAA_3C6A, // s_and_saveexec_b32 s42, vcc
        // The far field over the main top level (s20 s21) from there
        0x7E42_0312, // v_mov_b32 v33, v18
        0x7E44_0313, // v_mov_b32 v34, v19
        0x7E46_0314, // v_mov_b32 v35, v20
        0x5642_0F26, // v_fmac_f32 v33, v38, v7
        0x5644_1126, // v_fmac_f32 v34, v38, v8
        0x5646_1326, // v_fmac_f32 v35, v38, v9
        0x7E70_0214, // v_mov_b32 v56, s20
        0x7E72_0215, // v_mov_b32 v57, s21
        0x7E4A_0281, // v_mov_b32 v37, 1
        // mode 7 (far walk) v[44:47], 4 v[48:51], 5 v[52:55], 4+glc v[28:31];
        // [v40, v41, v62, v33, v34, v35, v7, v8, v9, v43, v56, v57], s[24:27]
        0xF19C_8F3F, 0x0006_2C28, 0x2221_3E29, 0x0908_0723, 0x0039_382B, // image_bvh64_intersect_ray v[44:47] (mode 7)
        0xF19C_8F27, 0x0006_3028, 0x2221_3E29, 0x0908_0723, 0x0039_382B, // image_bvh64_intersect_ray v[48:51] (mode 4)
        0xF19C_8F2F, 0x0006_3428, 0x2221_3E29, 0x0908_0723, 0x0039_382B, // image_bvh64_intersect_ray v[52:55] (mode 5)
        0xF19C_AF27, 0x0006_1C28, 0x2221_3E29, 0x0908_0723, 0x0039_382B, // image_bvh64_intersect_ray v[28:31] (mode 4 glc)
        // Its kept distances after the near field's (the title keeps them across both)
        0x1E74_393A, // v_min_f32 v58, v58, v28
        0x7C02_771D, // v_cmp_lt_f32 vcc, v29, v59
        0x0276_3B3B, // v_cndmask_b32 v59, v59, v29
        0x0278_3D3C, // v_cndmask_b32 v60, v60, v30
        0xBEFE_0329, // s_mov_b32 exec_lo, s41
        // What the title's code after both leaves
        0x7C06_5B3A, // v_cmp_le_f32 vcc, v58, v45 (the nearest 0x1000 at or before the hit)
        0xD501_001D, 0x01A9_0280, // v_cndmask_b32 v29, 0, 1, vcc
        0x7C06_5B3B, // v_cmp_le_f32 vcc, v59, v45 (the nearest 0x800 at or before the hit)
        0x0236_7880, // v_cndmask_b32 v27, 0, v60 (its material + 1)
        0x063C_4CFF, 0x38D1_B717, // v_add_f32 v30, 0x38d1b717, v38
        0x063C_5B1E, // v_add_f32 v30, v30, v45 (the hit's distance from the probe)
        0x365E_5EFF, 0x0000_FFFF, // v_and_b32 v47, 0xffff, v47
        0x7D84_66FF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v51 (front face)
        0xD501_0018, 0x01A9_0280, // v_cndmask_b32 v24, 0, 1, vcc
        0x7D8A_5880, // v_cmp_ne_u32 vcc, 0, v44 (a hit)
        0x024E_5CC1, // v_cndmask_b32 v39, -1, v46
        0x0224_6EC1, // v_cndmask_b32 v18, -1, v55
        0x0226_5EC1, // v_cndmask_b32 v19, -1, v47
        0x022C_60C1, // v_cndmask_b32 v22, -1, v48
        0x022E_3CF3, // v_cndmask_b32 v23, -1.0, v30
        0x0232_6280, // v_cndmask_b32 v25, 0, v49
        0x0228_6480, // v_cndmask_b32 v20, 0, v50
        0x022A_4A80, // v_cndmask_b32 v21, 0, v37
        0x0230_3080, // v_cndmask_b32 v24, 0, v24
        0x0236_3680, // v_cndmask_b32 v27, 0, v27
        0x7E34_032C, // v_mov_b32 v26, v44
        0xBF82_05B1, // s_branch 0x2ef0
    ],
    head: 0x2EF0,
    past: 0x2EF0,
    stream: false,
    switch: Some("VICTORY_RT_PROBES"),
};

/// (#127) The screen probes' fourth walk (same program): lanes the near and far fields left
/// without a hit test whether the probe is inside geometry, over the top level at table + 0xC0
/// (s20 s21), from the probe for 10000: back faces commit, front faces keep the nearest. Its
/// loop's state as the title's exit block (0x3818, kept) reads it: v16 the committed distance,
/// v28 the nearest front face, v31 a hit, v49 0 (the walk budget not spent), s23 the lanes.
const PROBES_INSIDE: Splice = Splice {
    tag: 0xead3_8add_9ea8_5e08,
    at: 0x2F38,
    found: &[0x8706_FF14, 0xFFFF_FF00, 0x8707_FF15, 0x0000_00FF],
    words: &[
        0xBE97_037E, // s_mov_b32 s23, exec_lo (the lanes the exit block restores)
        0x7E50_0280, // v_mov_b32 v40, 0 (no material table)
        0x7E52_0280, // v_mov_b32 v41, 0
        0x7E54_02FF, 0x461C_4000, // v_mov_b32 v42, 0x461c4000 (the extent)
        0x7E56_0280, // v_mov_b32 v43, 0
        0x7E70_0214, // v_mov_b32 v56, s20 (the top level's base words, as data)
        0x7E72_0215, // v_mov_b32 v57, s21
        // s[0:3] as the walk makes its node tests' descriptor (numbers)
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0B81, // s_brev_b32 s1, 1
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s3, 0x890003ff
        // mode 0 + glc (back faces commit) v[44:47], [v40, v41, v42, v10, v12, v13, v7, v8, v9,
        // v43, v56, v57], s[0:3]
        0xF19C_AF07, 0x0000_2C28, 0x0C0A_2A29, 0x0908_070D, 0x0039_382B, // image_bvh64_intersect_ray v[44:47] (mode 0 glc)
        0x7E20_032D, // v_mov_b32 v16, v45 (the nearest back face: the walk's extent)
        0x7E38_032E, // v_mov_b32 v28, v46 (the nearest front face)
        0x7E3E_032C, // v_mov_b32 v31, v44 (a hit)
        0x7E62_0280, // v_mov_b32 v49, 0 (the walk budget not spent)
        0xBF82_0221, // s_branch 0x3818 (the title's exit block)
    ],
    head: 0x3818,
    past: 0x3818,
    stream: false,
    switch: Some("VICTORY_RT_PROBES"),
};

/// (#127) The screen probes' fifth walk (same program): lanes the near or far field hit (with
/// neither the far flag nor the constant at 0x4C) take the same walk as [`PROBES_INSIDE`] over
/// the same top level, for the title's exit block at 0x4220 (kept) to weigh against the hit's
/// distance: v28 the committed distance, v30 the nearest front face, v33 a hit, v51 0, s17
/// the lanes.
const PROBES_OUTSIDE: Splice = Splice {
    tag: 0xead3_8add_9ea8_5e08,
    at: 0x3944,
    found: &[0x8706_FF14, 0xFFFF_FF00, 0x8707_FF15, 0x0000_00FF],
    words: &[
        0xBE91_037E, // s_mov_b32 s17, exec_lo (the lanes the exit block restores)
        0x7E50_0280, // v_mov_b32 v40, 0 (no material table)
        0x7E52_0280, // v_mov_b32 v41, 0
        0x7E54_02FF, 0x461C_4000, // v_mov_b32 v42, 0x461c4000 (the extent)
        0x7E56_0280, // v_mov_b32 v43, 0
        0x7E70_0214, // v_mov_b32 v56, s20 (the top level's base words, as data)
        0x7E72_0215, // v_mov_b32 v57, s21
        // s[0:3] as the walk makes its node tests' descriptor (numbers)
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0B81, // s_brev_b32 s1, 1
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s3, 0x890003ff
        // mode 0 + glc (back faces commit) v[44:47], [v40, v41, v42, v10, v12, v13, v7, v8, v9,
        // v43, v56, v57], s[0:3]
        0xF19C_AF07, 0x0000_2C28, 0x0C0A_2A29, 0x0908_070D, 0x0039_382B, // image_bvh64_intersect_ray v[44:47] (mode 0 glc)
        0x7E38_032D, // v_mov_b32 v28, v45 (the nearest back face: the walk's extent)
        0x7E3C_032E, // v_mov_b32 v30, v46 (the nearest front face)
        0x7E42_032C, // v_mov_b32 v33, v44 (a hit)
        0x7E66_0280, // v_mov_b32 v51, 0 (the walk budget not spent)
        0xBF82_0220, // s_branch 0x4220 (the title's exit block)
    ],
    head: 0x4220,
    past: 0x4220,
    stream: false,
    switch: Some("VICTORY_RT_PROBES"),
};

/// (#127) The mixed shadow program's second walk (same program as [`SHADOWS_SUN`]): an any-hit
/// shadow ray over the top level s4 s5 from v4-v6 along v9-v11 for v8. Its exit block (0x1630,
/// kept) tests v14 (a hit) with the lanes in s5.
const SHADOWS_SECOND: Splice = Splice {
    tag: 0x0022_57ff_1290_96eb,
    at: 0xE90,
    found: &[0x8706_FF04, 0xFFFF_FF00],
    words: &[
        0x7E4C_0204, // v_mov_b32 v38, s4 (the top level's base words, as data)
        0x7E4E_0205, // v_mov_b32 v39, s5
        0xBE85_037E, // s_mov_b32 s5, exec_lo (the lanes the exit block restores)
        0x7E46_0280, // v_mov_b32 v35, 0 (no pointer)
        0x7E48_0280, // v_mov_b32 v36, 0
        0x7E4A_0280, // v_mov_b32 v37, 0 (the smallest distance)
        // s[0:3] as the walk makes its node tests' descriptor (numbers)
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0B81, // s_brev_b32 s1, 1
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s3, 0x890003ff
        // mode 0 (any hit) v[40:43], [v35, v36, v8, v4, v5, v6, v9, v10, v11, v37, v38, v39], s[0:3]
        0xF19C_8F07, 0x0000_2823, 0x0504_0824, 0x0B0A_0906, 0x0027_2625, // image_bvh64_intersect_ray v[40:43] (mode 0)
        0x7E1C_0328, // v_mov_b32 v14, v40 (a hit: what the exit block tests)
        0xBF82_01D6, // s_branch 0x1630 (the title's exit block)
    ],
    head: 0x1630,
    past: 0x1630,
    stream: false,
    switch: Some("VICTORY_RT_SHADOWS"),
};

/// (#127) The mixed shadow program's third walk: the same ray as [`SHADOWS_SECOND`] for the
/// other lanes, its exit block at 0x1D70 (kept). Its setup ends where the second walk's begins.
const SHADOWS_THIRD: Splice = Splice {
    tag: 0x0022_57ff_1290_96eb,
    at: 0xE00,
    found: &[0x8706_FF04, 0xFFFF_FF00],
    words: &[
        0x7E4C_0204, // v_mov_b32 v38, s4 (the top level's base words, as data)
        0x7E4E_0205, // v_mov_b32 v39, s5
        0xBE85_037E, // s_mov_b32 s5, exec_lo (the lanes the exit block restores)
        0x7E46_0280, // v_mov_b32 v35, 0 (no pointer)
        0x7E48_0280, // v_mov_b32 v36, 0
        0x7E4A_0280, // v_mov_b32 v37, 0 (the smallest distance)
        // s[0:3] as the walk makes its node tests' descriptor (numbers)
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0B81, // s_brev_b32 s1, 1
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s3, 0x890003ff
        // mode 0 (any hit) v[40:43], [v35, v36, v8, v4, v5, v6, v9, v10, v11, v37, v38, v39], s[0:3]
        0xF19C_8F07, 0x0000_2823, 0x0504_0824, 0x0B0A_0906, 0x0027_2625, // image_bvh64_intersect_ray v[40:43] (mode 0)
        0x7E1C_0328, // v_mov_b32 v14, v40 (a hit: what the exit block tests)
        0xBF82_03CA, // s_branch 0x1d70 (the title's exit block)
    ],
    head: 0xE90,
    past: 0x1D70,
    stream: false,
    switch: Some("VICTORY_RT_SHADOWS"),
};

/// `CS_LaserLightShadowRaytracing_c3ab3042` (host hash 32ed072b9f845048): laser lights' beams,
/// each lane's ray from the beam's start to where it stops. The title's walk is wave-coherent
/// (the node pointer scalar, s32; the top level's stack in lanes of v5; a per-lane walk with an
/// LDS stack and parent pointers in the bottom levels) and keeps the nearest hit in [0, extent)
/// that the instance's facing rules let through: v7 its node (nonzero a hit), v4 its distance;
/// the exit (0xCC8) stores the distance + 0.04, FLT_MAX for none. The words at its loop head
/// (0x170): the node test's descriptor (numbers), then a nearest-hit trace (mode 0 with slc:
/// extent v4, origin v1-v3, direction v6 v9 v11, smallest distance 0, the top level's
/// descriptor words s20 and s1 as data), its hit into v7 and distance into v4, one iteration
/// into v14 (the give-up count the exit reads), a branch to the exit.
// shortcut: the instance's facing rules (+52, bits 24-25: which faces it culls) are not known
// to the host's top level: every face stops a beam.
const LASER: Splice = Splice {
    tag: 0x0487_af5c_d93b_33bd,
    at: 0x170,
    found: &[0xD51A_001B, 0x0001_030D, 0x7E28_02C1, 0x8706_8720, 0x4A1C_1C81],
    words: &[
        // 0x170, the walk's loop head (first entered from 0x16C): one nearest-hit trace instead
        0xBE80_0314, 0xBE81_0B81, 0xBE82_03C1, 0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s0, s20; s_brev_b32 s1, 1; s_mov_b32 s2, -1; s_mov_b32 s3, 0x890003ff (the walk's node-test descriptor, numbers)
        0x7E38_0280, // v_mov_b32 v28, 0 (no pointer)
        0x7E3A_0280, // v_mov_b32 v29, 0
        0x7E3C_0280, // v_mov_b32 v30, 0 (the smallest distance: the title takes hits from 0)
        0x7E3E_0214, // v_mov_b32 v31, s20 (the top level's descriptor word 0, as the walk makes it)
        0x7E40_0201, // v_mov_b32 v32, s1 (word 1)
        // mode 0 + slc (nearest) v[41:44]: hit, distance (the extent for none); extent v4, origin v1-v3, direction v6 v9 v11
        0xF39C_8F07, 0x0000_291C, 0x0201_041D, 0x0B09_0603, 0x0020_1F1E, // image_bvh64_intersect_ray v[41:44] (mode 0 slc)
        0x7E0E_0329, // v_mov_b32 v7, v41 (the hit: nonzero for one, as the exit reads it)
        0x7E08_032A, // v_mov_b32 v4, v42 (its distance: the exit gives it + 0.04, FLT_MAX for none)
        0x7E1C_0281, // v_mov_b32 v14, 1 (one iteration: under the give-up count)
        0xBF82_02C3, // s_branch 0xcc8 (the walk's exit)
    ],
    head: 0x1BC,
    past: 0xCC8,
    stream: false,
    switch: Some("VICTORY_RT_SHADOWS"),
};

/// (#127) The irradiance cache's shadow program (CS_IrradianceCache_ShadowTrace_WithFar), its
/// first walk: an any-hit ray toward the light over the top level s4 s5 (masked) from v16 v47
/// v17 along v19 v21 v5 for v14, spliced at its setup's last word (the branch into the loop);
/// its exit block (0xB38, kept) tests v7 with the lanes in s7.
const IRRADIANCE_NEAR: Splice = Splice {
    tag: 0x8ea4_b86c_aa7f_f0dd,
    at: 0x428,
    found: &[0xBF82_0003],
    words: &[
        0x7E50_0280, // v_mov_b32 v40, 0 (no pointer)
        0x7E52_0280, // v_mov_b32 v41, 0
        0x7E54_0280, // v_mov_b32 v42, 0 (the smallest distance)
        0x7E70_0204, // v_mov_b32 v56, s4 (the top level's base words, masked as the walk masks them)
        0x7E72_0205, // v_mov_b32 v57, s5
        // s[0:3] as the walk makes its node tests' descriptor (numbers)
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0B81, // s_brev_b32 s1, 1
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s3, 0x890003ff
        // mode 0 (any hit) v[48:51], [v40, v41, v14, v16, v47, v17, v19, v21, v5, v42, v56, v57], s[0:3]
        0xF19C_8F07, 0x0000_3028, 0x2F10_0E29, 0x0515_1311, 0x0039_382A, // image_bvh64_intersect_ray v[48:51] (mode 0)
        0x7E0E_0330, // v_mov_b32 v7, v48 (a hit: what the exit block tests)
        0xBF82_01B3, // s_branch 0xb38 (the title's exit block)
    ],
    head: 0xB38,
    past: 0xB38,
    stream: false,
    switch: Some("VICTORY_RT_IRRADIANCE"),
};

/// (#127) The irradiance cache's shadow program, its second walk (the far field, for lanes the
/// first missed): over the top level s20 s21 (masked) from v14 v15 v9 along v17 v18 v13 for
/// v46; its exit block (0x1340, kept) turns v7 into the shadow.
const IRRADIANCE_FAR: Splice = Splice {
    tag: 0x8ea4_b86c_aa7f_f0dd,
    at: 0xC24,
    found: &[0xBF82_0002, 0x877E_0600, 0xBF80_0000],
    words: &[
        0x7E50_0280, // v_mov_b32 v40, 0 (no pointer)
        0x7E52_0280, // v_mov_b32 v41, 0
        0x7E54_0280, // v_mov_b32 v42, 0 (the smallest distance)
        0x7E70_0214, // v_mov_b32 v56, s20 (the top level's base words, masked as the walk masks them)
        0x7E72_0215, // v_mov_b32 v57, s21
        // s[0:3] as the walk makes its node tests' descriptor (numbers)
        0xBE80_0380, // s_mov_b32 s0, 0
        0xBE81_0B81, // s_brev_b32 s1, 1
        0xBE82_03C1, // s_mov_b32 s2, -1
        0xBE83_03FF, 0x8900_03FF, // s_mov_b32 s3, 0x890003ff
        // mode 0 (any hit) v[48:51], [v40, v41, v46, v14, v15, v9, v17, v18, v13, v42, v56, v57], s[0:3]
        0xF19C_8F07, 0x0000_3028, 0x0F0E_2E29, 0x0D12_1109, 0x0039_382A, // image_bvh64_intersect_ray v[48:51] (mode 0)
        0x7E0E_0330, // v_mov_b32 v7, v48 (a hit: what the exit block tests)
        0xBF82_01B6, // s_branch 0x1340 (the title's exit block)
    ],
    head: 0x1340,
    past: 0x1340,
    stream: false,
    switch: Some("VICTORY_RT_IRRADIANCE"),
};

/// (#127, candidate stream, `VICTORY_DXR_STREAM`) Reflections' first walk (CS_RaytraceVBuffer,
/// loop 0xB80..0x1BFC): the title's own candidate code (0x10F0..0x1BE8, which alpha-tests with
/// its bindless fetches and a texture sample) is fed one hardware candidate per iteration. The
/// walk is first entered at 0xB88 (from 0x8F4): there the stream begins; the loop's back edge
/// comes to 0xB80, the title's loop head, then past the begin. Each iteration: the next candidate
/// (none: the lane leaves, v52 0); its instance node's words +48..+60 and the walk's state from
/// them (the title's own code, copied: 0xE18..0xE4C, 0x1064..0x10D0), its triangle node and kind,
/// and the node test's results (t*d, d, u*d, v*d) with d = +-1 so the title's facing is the
/// hardware's; then the candidate code, which keeps its own nearest hit.
const REFLECTIONS_FIRST: Splice = Splice {
    tag: 0x819b_5549_368a_f520,
    at: 0xB80,
    found: &[0x877E_3803, 0xBF80_0000, 0x7E68_0283],
    words: &[
        0x877E_3803, // s_and_b32 exec_lo, s3, s56 (the title's loop head: the lanes still walking)
        0xBF82_000F, // s_branch 0xbc4 (NEXT, past the begin)
        // 0xB88, where the walk is first entered (0x8F4): the stream begins
        // s[16:19] as the walk makes its node tests' descriptor (numbers)
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s_mov_b32 s16, 0; s_brev_b32 s17, 1; s_mov_b32 s18, -1; s_mov_b32 s19, 0x890003ff
        0x7E88_0234, // v_mov_b32 v68, s52 (the ray mask of the walk, s52)
        0x7E8A_0280, // v_mov_b32 v69, 0
        0x7E8C_0280, // v_mov_b32 v70, 0 (the smallest distance)
        0x7E8E_020C, // v_mov_b32 v71, s12 (the top level's base, as the walk keeps it)
        0x7E90_0207, // v_mov_b32 v72, s7
        // mode 1 + glc (begin) v[60:63], [v68, v69, v22, v24, v23, v21, v0, v7, v9, v70, v71, v72], s[16:19]
        0xF19C_AF0F, 0x0004_3C44, 0x1718_1645, 0x0907_0015, 0x0048_4746, // image_bvh64_intersect_ray v[60:63] (mode 1 glc)
        // NEXT: each iteration, the next candidate
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s_mov_b32 s16, 0; s_brev_b32 s17, 1; s_mov_b32 s18, -1; s_mov_b32 s19, 0x890003ff
        0xBEB9_037E, // s_mov_b32 s57, s126 (the lanes of this iteration, as the loop bottom restores them)
        // mode 2 + glc (next) v[60:63]: more, distance, instance node, triangle node; mode 4 v[64:67]: u, v, kind, index
        0xF19C_AF17, 0x0004_3C44, 0x1718_1645, 0x0907_0015, 0x0048_4746, // image_bvh64_intersect_ray v[60:63] (mode 2 glc)
        0xF19C_8F27, 0x0004_4044, 0x1718_1645, 0x0907_0015, 0x0048_4746, // image_bvh64_intersect_ray v[64:67] (mode 4)
        0x7E68_0280, // v_mov_b32 v52, 0 (no candidate: the lane leaves the loop; the title sets 3 for the rest)
        0x7D8A_7880, // v_cmp_ne_u32 vcc, 0, v60
        0x8706_6A7E, // s_and_b32 s6, exec_lo, vcc_lo (the lanes with a candidate: 0x10F0 takes them)
        // The instance node's words +48..+60 as the title's walk reads them (0xE18..0xE4C, copied):
        // from v54 (the instance node) and v51:v52 (the top level base >> 8, s14 at the top level)
        0x7E76_0280, // v_mov_b32 v59, 0 (no instance kind: the copied block keeps the ray)
        0x7E6C_033E, // v_mov_b32 v54, v62
        0x7E66_020E, // v_mov_b32 v51, s14
        0x2C58_6C83, // v_lshrrev_b32 v44, 3, v54
        0x7E5A_0280, // v_mov_b32 v45, 0
        0xD6FF_002E, 0x0002_6688, // v_lshlrev_b64 v[46:47], 8, v[51:52]
        0xD6FF_002C, 0x0002_5886, // v_lshlrev_b64 v[44:45], 6, v[44:45]
        0xD70F_6A2C, 0x0002_592E, // v_add_co_u32 v44, vcc_lo, v46, v44
        0x505A_5B2F, // v_add_co_ci_u32 v45, vcc_lo, v47, v45, vcc_lo
        0x3858_58B0, // v_or_b32 v44, 48, v44
        0xDC38_8000, 0x2C7D_002C, // global_load_dwordx4 v[44:47], v[44:45], off
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x7E46_033E, // v_mov_b32 v35, v62 (the instance node)
        0x7E6C_033F, // v_mov_b32 v54, v63 (the triangle node)
        0x7E32_033F, // v_mov_b32 v25, v63
        0x3676_7E87, // v_and_b32 v59, 7, v63 (its kind: which triangle of its node)
        // The walk's instance state from +52 (0x1064..0x10D0, copied): v48's facing, culling, contribution
        0x2C66_5A98, // v_lshrrev_b32 v51, 24, v45
        0xBE90_038C, // s_mov_b32 s16, 12
        0xD54A_0030, 0x04C2_6682, // v_bfi_b32 v48, 2, v51, v48
        0x7E66_0281, // v_mov_b32 v51, 1
        0x3A66_66F9, 0x0603_062D, // v_xor_b32 v51, v45, v51 src0_sel:BYTE_3
        0xD549_0033, 0x0209_0133, // v_bfe_i32 v51, v51, 0, 2
        0x3668_6681, // v_and_b32 v52, 1, v51
        0x1266_6933, // v_mul_i32_i24 v51, v51, v52
        0x3668_5AF9, 0x0386_0610, // v_and_b32 v52, s16, v45 src1_sel:BYTE_3
        0x1266_6681, // v_mul_i32_i24 v51, 1, v51
        0xD771_0033, 0x04D1_0733, // v_and_or_b32 v51, v51, 3, v52
        0x3466_6682, // v_lshlrev_b32 v51, 2, v51
        0xD54A_0030, 0x04C2_66BC, // v_bfi_b32 v48, 60, v51, v48
        0x3466_5A87, // v_lshlrev_b32 v51, 7, v45
        0x3666_66FF, 0x7FFF_FF80, // v_and_b32 v51, 0x7fffff80, v51
        0xD54A_0030, 0x04C2_66FF, 0xFFFF_FF80, // v_bfi_b32 v48, 0xffffff80, v51, v48
        0x7E68_0280, // v_mov_b32 v52, 0 (again: the lanes without a candidate leave)
        0x7E66_032F, // v_mov_b32 v51, v47 (the instance's bottom level >> 8, as the walk keeps it)
        // The node test's results as the title reads them: (t*d, d, u*d, v*d), d = +-1 so that its
        // facing (1/d > 0 ? 0xFE : 0xFF, flipped by v48 bit 1) is the hardware's
        0x2C6A_6081, // v_lshrrev_b32 v53, 1, v48
        0x366A_6A81, // v_and_b32 v53, 1, v53 (the flip bit)
        0x7D84_84FF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v66 (front)
        0xD501_003C, 0x01A9_0280, // v_cndmask_b32 v60, 0, 1, vcc
        0x3A78_7935, // v_xor_b32 v60, v53, v60
        0x7D8A_7880, // v_cmp_ne_u32 vcc, 0, v60
        0xD501_0038, 0x01A9_E4F3, // v_cndmask_b32 v56, -1.0, 1.0, vcc (d)
        0x106E_713D, // v_mul_f32 v55, v61, v56 (t * d)
        0x1072_7140, // v_mul_f32 v57, v64, v56 (u * d)
        0x1074_7141, // v_mul_f32 v58, v65, v56 (v * d)
        0xBF82_00FB, // s_branch 0x10f0 (the title's candidate code)
    ],
    head: 0x10F0,
    past: 0x10F0,
    stream: true,
    switch: Some("VICTORY_RT_REFLECTIONS"),
};

/// (#127, candidate stream) Reflections' second walk (loop 0x2528..0x36CC, first entered at
/// 0x2530 from 0x2520), as [`REFLECTIONS_FIRST`] in its own registers: candidate code at 0x2A88
/// (lanes s6), node pointer v59 and v21, instance node v41, its +48 word v51, the walk's state v42,
/// results v60..v63, kind v64, the lanes leaving with v57 not 3, the iteration's lanes s56.
const REFLECTIONS_SECOND: Splice = Splice {
    tag: 0x819b_5549_368a_f520,
    at: 0x2528,
    found: &[0x877E_1B03, 0xBF80_0000, 0x8147_8147],
    words: &[
        0x877E_1B03, // s_and_b32 exec_lo, s3, s27 (the title's loop head: the lanes still walking)
        0xBF82_000F, // s_branch 0x256c (NEXT, past the begin)
        // 0x2530, where the walk is first entered (0x2520): the stream begins
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] as the walk makes its node tests' descriptor (numbers)
        0x7E92_0234, // v_mov_b32 v73, s52 (the ray mask of the walk, s52)
        0x7E94_0280, // v_mov_b32 v74, 0
        0x7E96_0280, // v_mov_b32 v75, 0 (the smallest distance)
        0x7E98_020C, // v_mov_b32 v76, s12 (the top level's base, as the walk keeps it)
        0x7E9A_0207, // v_mov_b32 v77, s7
        0xF19C_AF0F, 0x0004_4149, 0x2C2B_274A, 0x3730_2F2E, 0x004D_4C4B, // image_bvh64_intersect_ray v[65:68] (mode 1 glc)
        // NEXT: each iteration, the next candidate
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] again (the candidate code writes s16)
        0xBEB8_037E, // s_mov_b32 s56, s126 (the lanes of this iteration, as the loop bottom restores them)
        // mode 2 + glc v[65:68]: more, distance, instance node, triangle node; mode 4 v[69:72]: u, v, kind, index
        0xF19C_AF17, 0x0004_4149, 0x2C2B_274A, 0x3730_2F2E, 0x004D_4C4B, // image_bvh64_intersect_ray v[65:68] (mode 2 glc)
        0xF19C_8F27, 0x0004_4549, 0x2C2B_274A, 0x3730_2F2E, 0x004D_4C4B, // image_bvh64_intersect_ray v[69:72] (mode 4)
        0x7E72_0280, // v_mov_b32 v57, 0 (no candidate: the lane leaves the loop; the title sets 3 for the rest)
        0x7D8A_8280, // v_cmp_ne_u32 vcc, 0, v65
        0x8706_6A7E, // s_and_b32 s6, exec_lo, vcc_lo (the lanes with a candidate: 0x2A88 takes them)
        // The instance node's words +48..+60 as the title's walk reads them (0x27B0..0x27E4, copied):
        // from v59 (the instance node) and v56:v57 (the top level base >> 8, s14 at the top level)
        0x7E76_0343, // v_mov_b32 v59, v67
        0x7E70_020E, // v_mov_b32 v56, s14
        0x2C66_7683, // v_lshrrev_b32 v51, 3, v59
        0x7E68_0280, // v_mov_b32 v52, 0
        0xD6FF_0035, 0x0002_7088, // v_lshlrev_b64 v[53:54], 8, v[56:57]
        0xD6FF_0033, 0x0002_6686, // v_lshlrev_b64 v[51:52], 6, v[51:52]
        0xD70F_6A33, 0x0002_6735, // v_add_co_u32 v51, vcc_lo, v53, v51
        0x5068_6936, // v_add_co_ci_u32 v52, vcc_lo, v54, v52, vcc_lo
        0x3866_66B0, // v_or_b32 v51, 48, v51
        0xDC38_8000, 0x337D_0033, // global_load_dwordx4 v[51:54], v[51:52], off
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x7E52_0343, // v_mov_b32 v41, v67 (the instance node)
        0x7E76_0344, // v_mov_b32 v59, v68 (the triangle node)
        0x7E2A_0344, // v_mov_b32 v21, v68
        0x3680_8887, // v_and_b32 v64, 7, v68 (its kind: which triangle of its node)
        // The walk's instance state from +52 (0x29FC..0x2A68, copied): v42's facing, culling, contribution
        0x2C70_6898, // v_lshrrev_b32 v56, 24, v52
        0xBE90_038C, // s_mov_b32 s16, 12
        0xD54A_002A, 0x04AA_7082, // v_bfi_b32 v42, 2, v56, v42
        0x7E70_0281, // v_mov_b32 v56, 1
        0x3A70_70F9, 0x0603_0634, // v_xor_b32 v56, v52, v56 src0_sel:BYTE_3
        0xD549_0038, 0x0209_0138, // v_bfe_i32 v56, v56, 0, 2
        0x3672_7081, // v_and_b32 v57, 1, v56
        0x1270_7338, // v_mul_i32_i24 v56, v56, v57
        0x3672_68F9, 0x0386_0610, // v_and_b32 v57, s16, v52 src1_sel:BYTE_3
        0x1270_7081, // v_mul_i32_i24 v56, 1, v56
        0xD771_0038, 0x04E5_0738, // v_and_or_b32 v56, v56, 3, v57
        0x3470_7082, // v_lshlrev_b32 v56, 2, v56
        0xD54A_002A, 0x04AA_70BC, // v_bfi_b32 v42, 60, v56, v42
        0x3470_6887, // v_lshlrev_b32 v56, 7, v52
        0x3670_70FF, 0x7FFF_FF80, // v_and_b32 v56, 0x7fffff80, v56
        0xD54A_002A, 0x04AA_70FF, 0xFFFF_FF80, // v_bfi_b32 v42, 0xffffff80, v56, v42
        0x7E72_0280, // v_mov_b32 v57, 0 (again: the lanes without a candidate leave)
        0x7E70_0336, // v_mov_b32 v56, v54 (the instance's bottom level >> 8, as the walk keeps it)
        // The node test's results (t*d, d, u*d, v*d), d = +-1 so the title's facing is the hardware's
        0x2C92_5481, // v_lshrrev_b32 v73, 1, v42
        0x3692_9281, // v_and_b32 v73, 1, v73 (the flip bit)
        0x7D84_8EFF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v71 (front)
        0xD501_004A, 0x01A9_0280, // v_cndmask_b32 v74, 0, 1, vcc
        0x3A94_9549, // v_xor_b32 v74, v73, v74
        0x7D8A_9480, // v_cmp_ne_u32 vcc, 0, v74
        0xD501_003D, 0x01A9_E4F3, // v_cndmask_b32 v61, -1.0, 1.0, vcc (d)
        0x1078_7B42, // v_mul_f32 v60, v66, v61 (t * d)
        0x107C_7B45, // v_mul_f32 v62, v69, v61 (u * d)
        0x107E_7B46, // v_mul_f32 v63, v70, v61 (v * d)
        0xBF82_00F8, // s_branch 0x2a88 (the title's candidate code)
    ],
    head: 0x2A88,
    past: 0x2A88,
    stream: true,
    switch: Some("VICTORY_RT_REFLECTIONS"),
};

/// (#127, candidate stream) Reflections' third walk (loop 0x3810..0x479C, first entered at
/// 0x3818 from 0xB7C), as [`REFLECTIONS_FIRST`] in its own registers: candidate code at 0x3D80,
/// node v53 and v25, instance v35, its +48 word v44, the walk's state v43, results v54..v57, kind
/// v58, the lanes leaving with v51 not 3, the iteration's lanes s58, those walking s57.
const REFLECTIONS_THIRD: Splice = Splice {
    tag: 0x819b_5549_368a_f520,
    at: 0x3810,
    found: &[0x877E_3903, 0xBF80_0000, 0x7E66_0283],
    words: &[
        0x877E_3903, // s_and_b32 exec_lo, s3, s57 (the title's loop head: the lanes still walking)
        0xBF82_000F, // s_branch 0x3854 (NEXT, past the begin)
        // the first entry: the stream begins
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] as the walk makes its node tests' descriptor (numbers)
        0x7E86_0234, // v_mov_b32 v67, s52 (the ray mask of the walk, s52)
        0x7E88_0280, // v_mov_b32 v68, 0
        0x7E8A_0280, // v_mov_b32 v69, 0 (the smallest distance)
        0x7E8C_020C, // v_mov_b32 v70, s12 (the top level's base, as the walk keeps it)
        0x7E8E_0207, // v_mov_b32 v71, s7
        0xF19C_AF0F, 0x0004_3B43, 0x2725_1644, 0x302A_2928, 0x0047_4645, // image_bvh64_intersect_ray v[59:62] (mode 1 glc)
        // NEXT: each iteration, the next candidate
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] again (the candidate code writes s16)
        0xBEBA_037E, // s_mov_b32 s58, s126 (the lanes of this iteration, as the loop bottom restores them)
        0xF19C_AF17, 0x0004_3B43, 0x2725_1644, 0x302A_2928, 0x0047_4645, // image_bvh64_intersect_ray v[59:62] (mode 2 glc)
        0xF19C_8F27, 0x0004_3F43, 0x2725_1644, 0x302A_2928, 0x0047_4645, // image_bvh64_intersect_ray v[63:66] (mode 4)
        0x7E66_0280, // v_mov_b32 v51, 0 (no candidate: the lane leaves; the title sets 3 for the rest)
        0x7D8A_7680, // v_cmp_ne_u32 vcc, 0, v59
        0x8706_6A7E, // s_and_b32 s6, exec_lo, vcc_lo (the lanes with a candidate)
        // the instance node's words, as the title's walk reads them (copied), from its node pointer and base
        0x7E74_0280, // v_mov_b32 v58, 0 (no instance kind)
        0x7E6A_033D, // v_mov_b32 v53, v61
        0x7E64_020E, // v_mov_b32 v50, s14
        0x7E66_0280, // v_mov_b32 v51, 0
        0x2C58_6A83, // copied
        0x7E5A_0280, // copied
        0xD6FF_002E, 0x0002_6488, // copied
        0xD6FF_002C, 0x0002_5886, // copied
        0xD70F_6A2C, 0x0002_592E, // copied
        0x505A_5B2F, // copied
        0x3858_58B0, // copied
        0xDC38_8000, 0x2C7D_002C, // copied
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x7E46_033D, // v_mov_b32 v35, v61 (the instance node)
        0x7E6A_033E, // v_mov_b32 v53, v62 (the triangle node)
        0x7E32_033E, // v_mov_b32 v25, v62
        0x3674_7C87, // v_and_b32 v58, 7, v62 (its kind)
        // the walk's instance state from +52 (copied)
        0x2C64_5A98, // copied
        0xBE90_038C, // copied
        0xD54A_002B, 0x04AE_6482, // copied
        0x7E64_0281, // copied
        0x3A64_64F9, 0x0603_062D, // copied
        0xD549_0032, 0x0209_0132, // copied
        0x3666_6481, // copied
        0x1264_6732, // copied
        0x3666_5AF9, 0x0386_0610, // copied
        0x1264_6481, // copied
        0xD771_0032, 0x04CD_0732, // copied
        0x3464_6482, // copied
        0xD54A_002B, 0x04AE_64BC, // copied
        0x3464_5A87, // copied
        0x3664_64FF, 0x7FFF_FF80, // copied
        0xD54A_002B, 0x04AE_64FF, 0xFFFF_FF80, // copied
        0x7E66_0280, // v_mov_b32 v51, 0 (again: the lanes without a candidate leave)
        0x7E64_032F, // v_mov_b32 v50, v47 (the instance's bottom level >> 8)
        // the node test's results (t*d, d, u*d, v*d), d = +-1 so the title's facing is the hardware's
        0x2C86_5681, // v_lshrrev_b32 v67, 1, v43
        0x3686_8681, // v_and_b32 v67, 1, v67 (the flip bit)
        0x7D84_82FF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v65 (front)
        0xD501_0044, 0x01A9_0280, // v_cndmask_b32 v68, 0, 1, vcc
        0x3A88_8943, // v_xor_b32 v68, v67, v68
        0x7D8A_8880, // v_cmp_ne_u32 vcc, 0, v68
        0xD501_0037, 0x01A9_E4F3, // v_cndmask_b32 v55, -1.0, 1.0, vcc (d)
        0x106C_6F3C, // v_mul_f32 v54, v60, v55 (t * d)
        0x1070_6F3F, // v_mul_f32 v56, v63, v55 (u * d)
        0x1072_6F40, // v_mul_f32 v57, v64, v55 (v * d)
        0xBF82_00FA, // s_branch 0x3d80 (the title's candidate code)
    ],
    head: 0x3D80,
    past: 0x3D80,
    stream: true,
    switch: Some("VICTORY_RT_REFLECTIONS"),
};

/// (#127, candidate stream) Reflections' fourth walk (loop 0x50C0..), as [`REFLECTIONS_FIRST`] in
/// its own registers (read from the program by the generator): candidate code at 0x5620, node
/// v58 and v21, instance v40, words v49.., state v41, results v59..,
/// kind v63, the lanes leaving with v56 not 3, the iteration's lanes s56.
const REFLECTIONS_FOURTH: Splice = Splice {
    tag: 0x819b_5549_368a_f520,
    at: 0x50C0,
    found: &[0x877E_1B03, 0xBF80_0000, 0x8149_8149],
    words: &[
        0x877E_1B03, // s_and_b32 exec_lo, s3, s27 (the title's loop head: the lanes still walking)
        0xBF82_000F, // s_branch 0x5104 (NEXT, past the begin)
        // the first entry: the stream begins
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] as the walk makes its node tests' descriptor (numbers)
        0x7E90_0234, // v_mov_b32 v72, s52 (the ray mask of the walk, s52)
        0x7E92_0280, // v_mov_b32 v73, 0
        0x7E94_0280, // v_mov_b32 v74, 0 (the smallest distance)
        0x7E96_020C, // v_mov_b32 v75, s12 (the top level's base, as the walk keeps it)
        0x7E98_0207, // v_mov_b32 v76, s7
        0xF19C_AF0F, 0x0004_4048, 0x2C2A_2649, 0x3530_2E2D, 0x004C_4B4A, // image_bvh64_intersect_ray v[64:67] (mode 1 glc)
        // NEXT: each iteration, the next candidate
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] again (the candidate code writes s16)
        0xBEB8_037E, // s_mov_b32 s56, s126 (the lanes of this iteration, as the loop bottom restores them)
        0xF19C_AF17, 0x0004_4048, 0x2C2A_2649, 0x3530_2E2D, 0x004C_4B4A, // image_bvh64_intersect_ray v[64:67] (mode 2 glc)
        0xF19C_8F27, 0x0004_4448, 0x2C2A_2649, 0x3530_2E2D, 0x004C_4B4A, // image_bvh64_intersect_ray v[68:71] (mode 4)
        0x7E70_0280, // v_mov_b32 v56, 0 (no candidate: the lane leaves; the title sets 3 for the rest)
        0x7D8A_8080, // v_cmp_ne_u32 vcc, 0, v64
        0x8706_6A7E, // s_and_b32 s6, exec_lo, vcc_lo (the lanes with a candidate)
        // the instance node's words, as the title's walk reads them (copied), from its node pointer and base
        0x7E7E_0280, // v_mov_b32 v63, 0 (no instance kind)
        0x7E74_0342, // v_mov_b32 v58, v66
        0x7E6E_020E, // v_mov_b32 v55, s14
        0x7E70_0280, // v_mov_b32 v56, 0
        0x2C62_7483, // copied
        0x7E64_0280, // copied
        0xD6FF_0033, 0x0002_6E88, // copied
        0xD6FF_0031, 0x0002_6286, // copied
        0xD70F_6A31, 0x0002_6333, // copied
        0x5064_6534, // copied
        0x3862_62B0, // copied
        0xDC38_8000, 0x317D_0031, // copied
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x7E50_0342, // v_mov_b32 v40, v66 (the instance node)
        0x7E74_0343, // v_mov_b32 v58, v67 (the triangle node)
        0x7E2A_0343, // v_mov_b32 v21, v67
        0x367E_8687, // v_and_b32 v63, 7, v67 (its kind)
        // the walk's instance state from +52 (copied)
        0x2C6E_6498, // copied
        0xBE90_038C, // copied
        0xD54A_0029, 0x04A6_6E82, // copied
        0x7E6E_0281, // copied
        0x3A6E_6EF9, 0x0603_0632, // copied
        0xD549_0037, 0x0209_0137, // copied
        0x3670_6E81, // copied
        0x126E_7137, // copied
        0x3670_64F9, 0x0386_0610, // copied
        0x126E_6E81, // copied
        0xD771_0037, 0x04E1_0737, // copied
        0x346E_6E82, // copied
        0xD54A_0029, 0x04A6_6EBC, // copied
        0x346E_6487, // copied
        0x366E_6EFF, 0x7FFF_FF80, // copied
        0xD54A_0029, 0x04A6_6EFF, 0xFFFF_FF80, // copied
        0x7E70_0280, // v_mov_b32 v56, 0 (again: the lanes without a candidate leave)
        0x7E6E_0334, // v_mov_b32 v55, v52 (the instance's bottom level >> 8)
        // the node test's results (t*d, d, u*d, v*d), d = +-1 so the title's facing is the hardware's
        0x2C90_5281, // v_lshrrev_b32 v72, 1, v41
        0x3690_9081, // v_and_b32 v72, 1, v72 (the flip bit)
        0x7D84_8CFF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v70 (front)
        0xD501_0049, 0x01A9_0280, // v_cndmask_b32 v73, 0, 1, vcc
        0x3A92_9348, // v_xor_b32 v73, v72, v73
        0x7D8A_9280, // v_cmp_ne_u32 vcc, 0, v73
        0xD501_003C, 0x01A9_E4F3, // v_cndmask_b32 v60, -1.0, 1.0, vcc (d)
        0x1076_7941, // v_mul_f32 v59, v65, v60 (t * d)
        0x107A_7944, // v_mul_f32 v61, v68, v60 (u * d)
        0x107C_7945, // v_mul_f32 v62, v69, v60 (v * d)
        0xBF82_00F6, // s_branch 0x5620 (the title's candidate code)
    ],
    head: 0x5620,
    past: 0x5620,
    stream: true,
    switch: Some("VICTORY_RT_REFLECTIONS"),
};

/// (#127, candidate stream) Reflections' fifth walk (loop 0x62A0..), as [`REFLECTIONS_FIRST`] in
/// its own registers (read from the program by the generator): candidate code at 0x6800, node
/// v57 and v39, instance v41, words v45.., state v35, results v58..,
/// kind v62, the lanes leaving with v55 not 3, the iteration's lanes s53.
const REFLECTIONS_FIFTH: Splice = Splice {
    tag: 0x819b_5549_368a_f520,
    at: 0x62A0,
    found: &[0x877E_1F03, 0xBF80_0000, 0x8146_8146],
    words: &[
        0x877E_1F03, // s_and_b32 exec_lo, s3, s31 (the title's loop head: the lanes still walking)
        0xBF82_000F, // s_branch 0x62e4 (NEXT, past the begin)
        // the first entry: the stream begins
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] as the walk makes its node tests' descriptor (numbers)
        0x7E8E_0234, // v_mov_b32 v71, s52 (the ray mask of the walk, s52)
        0x7E90_0280, // v_mov_b32 v72, 0
        0x7E92_0280, // v_mov_b32 v73, 0 (the smallest distance)
        0x7E94_020C, // v_mov_b32 v74, s12 (the top level's base, as the walk keeps it)
        0x7E96_0207, // v_mov_b32 v75, s7
        0xF19C_AF0F, 0x0004_3F47, 0x2B2A_2848, 0x3433_3231, 0x004B_4A49, // image_bvh64_intersect_ray v[63:66] (mode 1 glc)
        // NEXT: each iteration, the next candidate
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] again (the candidate code writes s16)
        0xBEB5_037E, // s_mov_b32 s53, s126 (the lanes of this iteration, as the loop bottom restores them)
        0xF19C_AF17, 0x0004_3F47, 0x2B2A_2848, 0x3433_3231, 0x004B_4A49, // image_bvh64_intersect_ray v[63:66] (mode 2 glc)
        0xF19C_8F27, 0x0004_4347, 0x2B2A_2848, 0x3433_3231, 0x004B_4A49, // image_bvh64_intersect_ray v[67:70] (mode 4)
        0x7E6E_0280, // v_mov_b32 v55, 0 (no candidate: the lane leaves; the title sets 3 for the rest)
        0x7D8A_7E80, // v_cmp_ne_u32 vcc, 0, v63
        0x8706_6A7E, // s_and_b32 s6, exec_lo, vcc_lo (the lanes with a candidate)
        // the instance node's words, as the title's walk reads them (copied), from its node pointer and base
        0x7E7C_0280, // v_mov_b32 v62, 0 (no instance kind)
        0x7E72_0341, // v_mov_b32 v57, v65
        0x7E6C_020E, // v_mov_b32 v54, s14
        0x7E6E_0280, // v_mov_b32 v55, 0
        0x2C5A_7283, // copied
        0x7E5C_0280, // copied
        0xD6FF_002F, 0x0002_6C88, // copied
        0xD6FF_002D, 0x0002_5A86, // copied
        0xD70F_6A2D, 0x0002_5B2F, // copied
        0x505C_5D30, // copied
        0x385A_5AB0, // copied
        0xDC38_8000, 0x2D7D_002D, // copied
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x7E52_0341, // v_mov_b32 v41, v65 (the instance node)
        0x7E72_0342, // v_mov_b32 v57, v66 (the triangle node)
        0x7E4E_0342, // v_mov_b32 v39, v66
        0x367C_8487, // v_and_b32 v62, 7, v66 (its kind)
        // the walk's instance state from +52 (copied)
        0x2C6C_5C98, // copied
        0xBE90_038C, // copied
        0xD54A_0023, 0x048E_6C82, // copied
        0x7E6C_0281, // copied
        0x3A6C_6CF9, 0x0603_062E, // copied
        0xD549_0036, 0x0209_0136, // copied
        0x366E_6C81, // copied
        0x126C_6F36, // copied
        0x366E_5CF9, 0x0386_0610, // copied
        0x126C_6C81, // copied
        0xD771_0036, 0x04DD_0736, // copied
        0x346C_6C82, // copied
        0xD54A_0023, 0x048E_6CBC, // copied
        0x346C_5C87, // copied
        0x366C_6CFF, 0x7FFF_FF80, // copied
        0xD54A_0023, 0x048E_6CFF, 0xFFFF_FF80, // copied
        0x7E6E_0280, // v_mov_b32 v55, 0 (again: the lanes without a candidate leave)
        0x7E6C_0330, // v_mov_b32 v54, v48 (the instance's bottom level >> 8)
        // the node test's results (t*d, d, u*d, v*d), d = +-1 so the title's facing is the hardware's
        0x2C8E_4681, // v_lshrrev_b32 v71, 1, v35
        0x368E_8E81, // v_and_b32 v71, 1, v71 (the flip bit)
        0x7D84_8AFF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v69 (front)
        0xD501_0048, 0x01A9_0280, // v_cndmask_b32 v72, 0, 1, vcc
        0x3A90_9147, // v_xor_b32 v72, v71, v72
        0x7D8A_9080, // v_cmp_ne_u32 vcc, 0, v72
        0xD501_003B, 0x01A9_E4F3, // v_cndmask_b32 v59, -1.0, 1.0, vcc (d)
        0x1074_7740, // v_mul_f32 v58, v64, v59 (t * d)
        0x1078_7743, // v_mul_f32 v60, v67, v59 (u * d)
        0x107A_7744, // v_mul_f32 v61, v68, v59 (v * d)
        0xBF82_00F6, // s_branch 0x6800 (the title's candidate code)
    ],
    head: 0x6800,
    past: 0x6800,
    stream: true,
    switch: Some("VICTORY_RT_REFLECTIONS"),
};

/// (#127, candidate stream) Reflections' sixth walk (loop 0x79D0..), as [`REFLECTIONS_FIRST`] in
/// its own registers (read from the program by the generator): candidate code at 0x7F30, node
/// v56 and v38, instance v41, words v42.., state v27, results v57..,
/// kind v61, the lanes leaving with v54 not 3, the iteration's lanes s53.
const REFLECTIONS_SIXTH: Splice = Splice {
    tag: 0x819b_5549_368a_f520,
    at: 0x79D0,
    found: &[0x877E_1F03, 0xBF80_0000, 0x8147_8147],
    words: &[
        0x877E_1F03, // s_and_b32 exec_lo, s3, s31 (the title's loop head: the lanes still walking)
        0xBF82_000F, // s_branch 0x7a14 (NEXT, past the begin)
        // the first entry: the stream begins
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] as the walk makes its node tests' descriptor (numbers)
        0x7E8C_0234, // v_mov_b32 v70, s52 (the ray mask of the walk, s52)
        0x7E8E_0280, // v_mov_b32 v71, 0
        0x7E90_0280, // v_mov_b32 v72, 0 (the smallest distance)
        0x7E92_020C, // v_mov_b32 v73, s12 (the top level's base, as the walk keeps it)
        0x7E94_0207, // v_mov_b32 v74, s7
        0xF19C_AF0F, 0x0004_3E46, 0x2F2E_2847, 0x3332_3130, 0x004A_4948, // image_bvh64_intersect_ray v[62:65] (mode 1 glc)
        // NEXT: each iteration, the next candidate
        0xBE90_0380, 0xBE91_0B81, 0xBE92_03C1, 0xBE93_03FF, 0x8900_03FF, // s[16:19] again (the candidate code writes s16)
        0xBEB5_037E, // s_mov_b32 s53, s126 (the lanes of this iteration, as the loop bottom restores them)
        0xF19C_AF17, 0x0004_3E46, 0x2F2E_2847, 0x3332_3130, 0x004A_4948, // image_bvh64_intersect_ray v[62:65] (mode 2 glc)
        0xF19C_8F27, 0x0004_4246, 0x2F2E_2847, 0x3332_3130, 0x004A_4948, // image_bvh64_intersect_ray v[66:69] (mode 4)
        0x7E6C_0280, // v_mov_b32 v54, 0 (no candidate: the lane leaves; the title sets 3 for the rest)
        0x7D8A_7C80, // v_cmp_ne_u32 vcc, 0, v62
        0x8706_6A7E, // s_and_b32 s6, exec_lo, vcc_lo (the lanes with a candidate)
        // the instance node's words, as the title's walk reads them (copied), from its node pointer and base
        0x7E7A_0280, // v_mov_b32 v61, 0 (no instance kind)
        0x7E70_0340, // v_mov_b32 v56, v64
        0x7E6A_020E, // v_mov_b32 v53, s14
        0x7E6C_0280, // v_mov_b32 v54, 0
        0x2C54_7083, // copied
        0x7E56_0280, // copied
        0xD6FF_002C, 0x0002_6A88, // copied
        0xD6FF_002A, 0x0002_5486, // copied
        0xD70F_6A2A, 0x0002_552C, // copied
        0x5056_572D, // copied
        0x3854_54B0, // copied
        0xDC38_8000, 0x2A7D_002A, // copied
        0xBF8C_3F70, // s_waitcnt vmcnt(0)
        0x7E52_0340, // v_mov_b32 v41, v64 (the instance node)
        0x7E70_0341, // v_mov_b32 v56, v65 (the triangle node)
        0x7E4C_0341, // v_mov_b32 v38, v65
        0x367A_8287, // v_and_b32 v61, 7, v65 (its kind)
        // the walk's instance state from +52 (copied)
        0x2C6A_5698, // copied
        0xBE90_038C, // copied
        0xD54A_001B, 0x046E_6A82, // copied
        0x7E6A_0281, // copied
        0x3A6A_6AF9, 0x0603_062B, // copied
        0xD549_0035, 0x0209_0135, // copied
        0x366C_6A81, // copied
        0x126A_6D35, // copied
        0x366C_56F9, 0x0386_0610, // copied
        0x126A_6A81, // copied
        0xD771_0035, 0x04D9_0735, // copied
        0x346A_6A82, // copied
        0xD54A_001B, 0x046E_6ABC, // copied
        0x346A_5687, // copied
        0x366A_6AFF, 0x7FFF_FF80, // copied
        0xD54A_001B, 0x046E_6AFF, 0xFFFF_FF80, // copied
        0x7E6C_0280, // v_mov_b32 v54, 0 (again: the lanes without a candidate leave)
        0x7E6A_032D, // v_mov_b32 v53, v45 (the instance's bottom level >> 8)
        // the node test's results (t*d, d, u*d, v*d), d = +-1 so the title's facing is the hardware's
        0x2C8C_3681, // v_lshrrev_b32 v70, 1, v27
        0x368C_8C81, // v_and_b32 v70, 1, v70 (the flip bit)
        0x7D84_88FF, 0x0000_00FE, // v_cmp_eq_u32 vcc, 0xfe, v68 (front)
        0xD501_0047, 0x01A9_0280, // v_cndmask_b32 v71, 0, 1, vcc
        0x3A8E_8F46, // v_xor_b32 v71, v70, v71
        0x7D8A_8E80, // v_cmp_ne_u32 vcc, 0, v71
        0xD501_003A, 0x01A9_E4F3, // v_cndmask_b32 v58, -1.0, 1.0, vcc (d)
        0x1072_753F, // v_mul_f32 v57, v63, v58 (t * d)
        0x1076_7542, // v_mul_f32 v59, v66, v58 (u * d)
        0x1078_7543, // v_mul_f32 v60, v67, v58 (v * d)
        0xBF82_00F6, // s_branch 0x7f30 (the title's candidate code)
    ],
    head: 0x7F30,
    past: 0x7F30,
    stream: true,
    switch: Some("VICTORY_RT_REFLECTIONS"),
};

/// (#127) Reflections' seventh walk (loop 0xA330..0xAAB4): the inside-geometry test, as the
/// screen probes' fourth ([`PROBES_INSIDE`]): from its setup's last word (0xA32C, the branch into
/// the loop) a back-face walk over the walk's ray (v31 v33 v39 along v30 v32 v38 for v12), then
/// the walk's state as its exit block (0xAAB8, kept) reads it: v12 the committed distance, v13
/// the nearest front face, v20 a hit, v52 0 (the walk budget not spent); the lanes in s9.
const REFLECTIONS_INSIDE: Splice = Splice {
    tag: 0x819b_5549_368a_f520,
    at: 0xA32C,
    found: &[0xBF82_0002, 0x877E_1201],
    words: &[
        0x7E70_0280, // v_mov_b32 v56, 0 (no pointer)
        0x7E72_0280, // v_mov_b32 v57, 0
        0x7E74_0280, // v_mov_b32 v58, 0 (the smallest distance)
        0x7E76_0206, // v_mov_b32 v59, s6 (the top level's base, masked as the walk masks it)
        0x7E78_0203, // v_mov_b32 v60, s3
        0xBE94_0380, 0xBE95_0B81, 0xBE96_03C1, 0xBE97_03FF, 0x8900_03FF, // s[20:23] as the walk makes its node tests' descriptor (numbers; s16 is live after)
        // mode 0 + glc (back faces commit) v[61:64], [v56, v57, v12, v31, v33, v39, v30, v32, v38, v58, v59, v60], s[20:23]
        0xF19C_AF07, 0x0005_3D38, 0x211F_0C39, 0x2620_1E27, 0x003C_3B3A, // image_bvh64_intersect_ray v[61:64] (mode 0 glc)
        0x7E18_033E, // v_mov_b32 v12, v62 (the nearest back face: the walk's extent)
        0x7E1A_033F, // v_mov_b32 v13, v63 (the nearest front face)
        0x7E28_033D, // v_mov_b32 v20, v61 (a hit)
        0x7E68_0280, // v_mov_b32 v52, 0 (the walk budget not spent)
        0xBF82_01CF, // s_branch 0xaab8 (the title's exit block)
    ],
    head: 0xAAB8,
    past: 0xAAB8,
    stream: false,
    switch: Some("VICTORY_RT_REFLECTIONS"),
};

/// Whether candidate-stream splices apply too (`VICTORY_DXR_STREAM=1`, with
/// `VICTORY_DXR_SPLICE`).
pub fn dxr_stream_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_DXR_STREAM").is_ok_and(|v| v == "1"))
}

/// Applies the splices `VICTORY_DXR_SPLICE` asks for to `code` (a program's native code).
fn dxr_splice(code: &mut [u8]) {
    if !dxr_splice_on() {
        return;
    }
    let tag = crate::emit::code_tag(code);
    for s in [&SHADOWS_SUN, &SHADOWS_CHECKERBOARD, &PROBES_FIRST, &PROBES_NEAR, &PROBES_INSIDE, &PROBES_OUTSIDE, &SHADOWS_SECOND, &SHADOWS_THIRD, &IRRADIANCE_NEAR, &IRRADIANCE_FAR, &REFLECTIONS_FIRST, &REFLECTIONS_SECOND, &REFLECTIONS_THIRD, &REFLECTIONS_FOURTH, &REFLECTIONS_FIFTH, &REFLECTIONS_SIXTH, &REFLECTIONS_INSIDE, &LASER] {
        if s.tag != tag || (s.stream && !dxr_stream_on()) || s.switch.is_some_and(|name| std::env::var(name).is_ok_and(|v| v == "0")) {
            continue;
        }
        let word = |code: &[u8], k: usize| code.get(s.at + 4 * k..s.at + 4 * k + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if s.found.iter().enumerate().any(|(k, &w)| word(code, k) != Some(w)) {
            continue;
        }
        // The last word branches past the loop (its offset in words from the word after it).
        let branch = s.at + 4 * (s.words.len() - 1);
        let last = s.words[s.words.len() - 1];
        if last >> 16 != 0xBF82 || branch + 4 + 4 * (last & 0xFFFF) as usize != s.past || s.past > code.len() {
            continue;
        }
        // The branch's offset is from the word after it: its own place is fixed by the list.
        for (k, &w) in s.words.iter().enumerate() {
            code[s.at + 4 * k..s.at + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
        }
        // No-ops up to the loop's head, which nothing reaches now.
        let mut at = s.at + 4 * s.words.len();
        while at < s.head {
            code[at..at + 4].copy_from_slice(&0xBF80_0000u32.to_le_bytes());
            at += 4;
        }
    }
}

#[cfg(test)]
mod splice_tests {
    use super::*;

    #[test]
    fn each_splice_branches_past_its_loop() {
        for s in [&SHADOWS_SUN, &SHADOWS_CHECKERBOARD, &PROBES_FIRST, &PROBES_NEAR, &PROBES_INSIDE, &PROBES_OUTSIDE, &SHADOWS_SECOND, &SHADOWS_THIRD, &IRRADIANCE_NEAR, &IRRADIANCE_FAR, &REFLECTIONS_FIRST, &REFLECTIONS_SECOND, &REFLECTIONS_THIRD, &REFLECTIONS_FOURTH, &REFLECTIONS_FIFTH, &REFLECTIONS_SIXTH, &REFLECTIONS_INSIDE, &LASER] {
            // The branch's place: its offset counts words from the one after it.
            let last = *s.words.last().unwrap();
            assert_eq!(last >> 16, 0xBF82, "ends with s_branch");
            let branch = s.at + 4 * (s.words.len() - 1);
            assert_eq!(branch + 4 + 4 * (last & 0xFFFF) as usize, s.past);
            assert!(s.at + 4 * s.words.len() <= s.head);
        }
    }

    #[test]
    fn the_near_and_far_splice_decodes_as_meant() {
        let s = &PROBES_NEAR;
        let body = &s.words[..s.words.len() - 1];
        let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).unwrap();
        assert_eq!(insts.iter().map(|i| 4 * i.words.len()).sum::<usize>(), bytes.len(), "every word decodes");
        // -1.0 (inline 0xF3) only as the hit distance's default; -1 (0xC1) everywhere else.
        let floats: Vec<String> = insts.iter().map(|i| i.text(false)).filter(|t| t.contains("-1.0")).collect();
        assert_eq!(floats, ["v_cndmask_b32 v23, -1.0, v30, vcc_lo"]);
        let mut walks = Vec::new();
        for i in &insts {
            if let crate::gfx10::Fields::Image { unorm, dim, addr, cache, .. } = i.fields(false) {
                assert!(!unorm);
                let regs: Vec<u8> = addr
                    .iter()
                    .flat_map(|a| match *a {
                        crate::gfx10::Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg + k).collect::<Vec<_>>(),
                        _ => Vec::new(),
                    })
                    .collect();
                walks.push((dim, cache.glc, regs));
            }
        }
        let near = vec![40, 41, 42, 18, 19, 20, 7, 8, 9, 43, 56, 57];
        let far = vec![40, 41, 62, 33, 34, 35, 7, 8, 9, 43, 56, 57];
        assert_eq!(
            walks,
            [
                (6, false, near.clone()),
                (4, false, near.clone()),
                (5, false, near.clone()),
                (4, true, near),
                (7, false, far.clone()),
                (4, false, far.clone()),
                (5, false, far.clone()),
                (4, true, far),
            ]
        );
        let names: Vec<_> = insts.iter().map(|i| i.name().unwrap_or("?")).collect();
        assert!(!names.contains(&"?"), "{names:?}");
        assert_eq!(names.iter().filter(|n| **n == "s_and_saveexec_b32").count(), 2);
    }

    #[test]
    fn the_inside_and_outside_splices_decode_as_meant() {
        for (s, lanes) in [(&PROBES_INSIDE, "s_mov_b32 s23, exec_lo"), (&PROBES_OUTSIDE, "s_mov_b32 s17, exec_lo")] {
            let body = &s.words[..s.words.len() - 1];
            let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
            let insts = crate::gfx10::decode(&bytes).unwrap();
            let texts: Vec<String> = insts.iter().map(|i| i.text(false)).collect();
            assert!(texts.contains(&lanes.to_string()), "{texts:?}");
            assert!(texts.contains(&"s_mov_b32 s2, -1".to_string()), "{texts:?}");
            let walks: Vec<_> = insts
                .iter()
                .filter_map(|i| match i.fields(false) {
                    crate::gfx10::Fields::Image { unorm, dim, cache, rsrc, addr, .. } => Some((unorm, dim, cache.glc, rsrc, addr.len())),
                    _ => None,
                })
                .collect();
            assert_eq!(walks, [(false, 0, true, crate::gfx10::Operand::Scalar { code: 0, dwords: 4 }, 12)]);
        }
    }

    #[test]
    fn the_second_and_third_shadow_splices_decode_as_meant() {
        for s in [&SHADOWS_SECOND, &SHADOWS_THIRD] {
            let body = &s.words[..s.words.len() - 1];
            let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
            let insts = crate::gfx10::decode(&bytes).unwrap();
            let texts: Vec<String> = insts.iter().map(|i| i.text(false)).collect();
            // The base leaves s4 s5 before s5 takes the lanes.
            let base = texts.iter().position(|t| t == "v_mov_b32 v39, s5").unwrap();
            let lanes = texts.iter().position(|t| t == "s_mov_b32 s5, exec_lo").unwrap();
            assert!(base < lanes, "{texts:?}");
            let walks: Vec<_> = insts
                .iter()
                .filter_map(|i| match i.fields(false) {
                    crate::gfx10::Fields::Image { unorm, dim, cache, .. } => Some((unorm, dim, cache.glc)),
                    _ => None,
                })
                .collect();
            assert_eq!(walks, [(false, 0, false)]);
        }
    }

    #[test]
    fn the_irradiance_splices_decode_as_meant() {
        for (s, regs) in [
            (&IRRADIANCE_NEAR, [40, 41, 14, 16, 47, 17, 19, 21, 5, 42, 56, 57]),
            (&IRRADIANCE_FAR, [40, 41, 46, 14, 15, 9, 17, 18, 13, 42, 56, 57]),
        ] {
            let body = &s.words[..s.words.len() - 1];
            let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
            let insts = crate::gfx10::decode(&bytes).unwrap();
            let walks: Vec<_> = insts
                .iter()
                .filter_map(|i| match i.fields(false) {
                    crate::gfx10::Fields::Image { unorm, dim, cache, addr, .. } => {
                        let regs: Vec<u8> = addr
                            .iter()
                            .flat_map(|a| match *a {
                                crate::gfx10::Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg + k).collect::<Vec<_>>(),
                                _ => Vec::new(),
                            })
                            .collect();
                        Some((unorm, dim, cache.glc, regs))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(walks, [(false, 0, false, regs.to_vec())]);
            assert!(insts.iter().any(|i| i.text(false) == "v_mov_b32 v7, v48"));
        }
    }

    #[test]
    fn the_reflection_stream_splices_decode_as_meant() {
        for (s, head_text) in [(&REFLECTIONS_FIRST, "s_and_b32 exec_lo, s3, s56"), (&REFLECTIONS_SECOND, "s_and_b32 exec_lo, s3, s27"), (&REFLECTIONS_THIRD, "s_and_b32 exec_lo, s3, s57"), (&REFLECTIONS_FOURTH, "s_and_b32 exec_lo, s3, s27"), (&REFLECTIONS_FIFTH, "s_and_b32 exec_lo, s3, s31"), (&REFLECTIONS_SIXTH, "s_and_b32 exec_lo, s3, s31")] {
            // From the walk's first entry (word 2; the loop head's two words branch past it, and the
            // decoder leaves out what nothing before it reaches).
            let body = &s.words[2..s.words.len() - 1];
            let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
            let insts = crate::gfx10::decode(&bytes).unwrap();
            assert_eq!(insts.iter().map(|i| 4 * i.words.len()).sum::<usize>(), bytes.len(), "every word decodes");
            let walks: Vec<_> = insts
                .iter()
                .filter_map(|i| match i.fields(false) {
                    crate::gfx10::Fields::Image { unorm, dim, cache, .. } => Some((unorm, dim, cache.glc)),
                    _ => None,
                })
                .collect();
            // Begin, next, its follower.
            assert_eq!(walks, [(false, 1, true), (false, 2, true), (false, 4, false)]);
            // The loop head first, and its branch past the begin lands on the next's descriptor set-up.
            let head = crate::gfx10::decode(&[s.words[0].to_le_bytes(), 0xBF81_0000u32.to_le_bytes()].concat()).unwrap();
            assert_eq!(head[0].text(false), head_text);
            let early = s.words[1];
            assert_eq!(early >> 16, 0xBF82);
            let next = s.at + 8 + 4 * (early & 0xFFFF) as usize;
            let at_next = (next - s.at) / 4;
            assert_eq!(s.words[at_next], 0xBE90_0380, "s_mov_b32 s16, 0 at NEXT");
            // Word 2 (the walk's first entry) starts the begin's set-up.
            assert_eq!(s.words[2], 0xBE90_0380);
            assert!(s.stream);
        }
    }

    #[test]
    fn the_reflection_inside_splice_decodes_as_meant() {
        let s = &REFLECTIONS_INSIDE;
        let body = &s.words[..s.words.len() - 1];
        let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).unwrap();
        let walks: Vec<_> = insts
            .iter()
            .filter_map(|i| match i.fields(false) {
                crate::gfx10::Fields::Image { unorm, dim, cache, rsrc, .. } => Some((unorm, dim, cache.glc, rsrc)),
                _ => None,
            })
            .collect();
        // The back-face walk, its descriptor in s[20:23] (s16 is live after the walk).
        assert_eq!(walks, [(false, 0, true, crate::gfx10::Operand::Scalar { code: 20, dwords: 4 })]);
        assert!(!s.stream);
    }

    #[test]
    fn the_laser_splice_decodes_as_meant() {
        let s = &LASER;
        let body = &s.words[..s.words.len() - 1];
        let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).unwrap();
        let walks: Vec<_> = insts
            .iter()
            .filter_map(|i| match i.fields(false) {
                crate::gfx10::Fields::Image { unorm, dim, cache, addr, .. } => {
                    let regs: Vec<u8> = addr
                        .iter()
                        .flat_map(|a| match *a {
                            crate::gfx10::Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg + k).collect::<Vec<_>>(),
                            _ => Vec::new(),
                        })
                        .collect();
                    Some((unorm, dim, cache.glc, cache.slc, regs))
                }
                _ => None,
            })
            .collect();
        // One nearest-hit trace: mode 0, slc, not glc; extent v4, origin v1-v3, direction v6 v9 v11.
        assert_eq!(walks, [(false, 0, false, true, vec![28, 29, 4, 1, 2, 3, 6, 9, 11, 30, 31, 32])]);
    }

    #[test]
    fn the_checkerboard_splice_decodes_as_meant() {
        let s = &SHADOWS_CHECKERBOARD;
        // (Without the branch, whose target lies outside these words: see the test above.)
        let body = &s.words[..s.words.len() - 1];
        let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).unwrap();
        let names: Vec<_> = insts.iter().map(|i| i.name().unwrap_or("?")).collect();
        assert_eq!(
            names,
            ["s_and_saveexec_b32", "v_mov_b32", "v_mov_b32", "image_bvh_intersect_ray", "v_mov_b32", "v_mov_b32", "s_mov_b32", "v_mov_b32", "s_endpgm"]
        );
        let crate::gfx10::Fields::Image { unorm, addr, .. } = insts[3].fields(false) else { panic!() };
        assert!(!unorm);
        let regs: Vec<u8> = addr
            .iter()
            .flat_map(|a| match *a {
                crate::gfx10::Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg + k).collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(regs, [31, 15, 11, 14, 13, 18, 19, 53, 17, 31, 32]);
    }

    #[test]
    fn the_spliced_node_test_decodes_with_unorm_clear() {
        let words = &SHADOWS_SUN.words[14..19];
        // (Then s_endpgm: the decoder reads to a program's end.)
        let bytes: Vec<u8> = words.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).unwrap();
        assert_eq!(insts[0].name(), Some("image_bvh64_intersect_ray"));
        let crate::gfx10::Fields::Image { unorm, addr, .. } = insts[0].fields(false) else { panic!() };
        assert!(!unorm);
        let regs: Vec<u8> = addr
            .iter()
            .flat_map(|a| match *a {
                crate::gfx10::Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg + k).collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(regs, [39, 40, 8, 4, 5, 6, 9, 10, 11, 7, 39, 40]);
    }

    #[test]
    fn the_first_probe_splice_decodes_as_meant() {
        let s = &PROBES_FIRST;
        let body = &s.words[..s.words.len() - 1];
        let bytes: Vec<u8> = body.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).unwrap();
        let names: Vec<_> = insts.iter().map(|i| i.name().unwrap_or("?")).collect();
        let tests: Vec<u8> = insts
            .iter()
            .filter(|i| i.name() == Some("image_bvh64_intersect_ray"))
            .map(|i| match i.fields(false) {
                crate::gfx10::Fields::Image { unorm: false, dim, .. } => dim,
                _ => 0xFF,
            })
            .collect();
        assert_eq!(tests, [3, 4, 5], "{names:?}");
        assert_eq!(names.iter().filter(|n| n.starts_with("v_cndmask")).count(), 7, "{names:?}");
        assert_eq!(names.last(), Some(&"s_endpgm"));
        let crate::gfx10::Fields::Image { addr, data, .. } = insts.iter().find(|i| i.name() == Some("image_bvh64_intersect_ray")).unwrap().fields(false)
        else {
            panic!()
        };
        let regs: Vec<u8> = addr
            .iter()
            .flat_map(|a| match *a {
                crate::gfx10::Operand::Vector { reg, dwords } => (0..dwords).map(|k| reg + k).collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(regs, [40, 41, 42, 15, 18, 19, 7, 8, 9, 43, 56, 57]);
        assert!(matches!(data, crate::gfx10::Operand::Vector { reg: 44, dwords: 4 }));
    }

    #[test]
    fn other_programs_are_left_alone() {
        let mut code = vec![0u8; 0x800];
        let before = code.clone();
        dxr_splice(&mut code);
        assert_eq!(code, before);
    }
}
