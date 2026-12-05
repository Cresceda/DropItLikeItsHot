//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) mod camera_log;

use dilih_shader::resource::RootIndexedView;
use dilih_shader::{ResourceType, RootType, UsedResource};

use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;

/// Small tables' slots from a run the list holds (`DILIH_DYNAMIC_SLAB=1`).
mod slab;
/// A table's slot numbers without a list made for each.
mod upto;
/// Tables found as the list left them (`DILIH_MEMO_STAMP`,
/// `DILIH_TABLE_GROUPS`, `DILIH_ALIAS_STAMP`).
pub(crate) mod quick;
use quick::{Mode, Stamp};
/// Descriptor tables on synthetic draws, timed (by hand: ignored).
#[cfg(test)]
mod table_bench;
/// The quick ways against the old one, on the device.
#[cfg(test)]
mod quick_tests;
/// (`DILIH_BAKE_TRACE`) The textures a draw may pick, and what is held of each.
mod sources;
/// (`DILIH_LIST_REUSE`) A reset that keeps the state's memory.
mod reuse;
mod tablecount;
// (`DILIH_HEAP_PENDING_BITS`) The heap buffer pass's waiting slots told by a bit each.
pub(crate) mod pending_bits;
// (`DILIH_TABLE_MEMO_DIRECT`, after Darner) The table memo in a fixed table a thread.
pub(crate) mod memo_table;
/// (`DILIH_THIN_DIRECT`) Root constants kept in place.
mod words;
pub(crate) use words::{inline_constants, tell as tell_inline_constants};
use words::Words;
/// (`DILIH_HEAP_TEXTURES_ASIDE`) The texture pass beside the lists.
pub(crate) mod texaside;
/// (`DILIH_CUT_TABLES`) Tables made again in the part after a cut.
pub(crate) mod cut_tables;
mod passcap; // DILIH_TEXTURE_PASS_FRAME_MS (live): a frame's texture passes within a cap
mod texprefetch; // DILIH_TEX_PASS_PREFETCH (live): the texture pass's askings of title memory ahead, on the view threads (OP-lite)
/// (`DILIH_ELSEWHERE_LOOKS`) Textures written through another view looked at every frame or two.
mod elsewhere;
use crate::pipeline::host::HostPipeline;
use texaside::{End, How};

/// Shader interface metadata shared by every pipeline variant and draw.
pub(crate) struct TablePlan {
    groups: Vec<TableGroup>,
    // Direct entries can interleave slots. Preserve their declaration order
    // when recording resource reads, writes, and transitions.
    direct: Vec<(usize, usize)>,
}

struct TableGroup {
    slot: u8,
    has_cbv: bool,
    has_uav: bool,
    max_dword: u32,
    entries: Vec<UsedResource>,
    indexed: Vec<RootIndexedView>,
    // Descriptor number -> first declaration, matching the bind-time search.
    by_descriptor: Vec<(u32, usize)>,
    /// The descriptors of the table the program can read
    /// (`HostShader::table_reads`) and those its used-resource list names,
    /// sorted; `None`: any (read at a computed place, picked by a root
    /// constant, or not known).
    named: Option<Vec<u32>>,
    /// (`DILIH_TABLE_GROUPS`) Its entries, and those but its constant buffers:
    /// their numbers ([`quick::shape_of`]), and how many the latter are.
    shape: u32,
    shape_rest: u32,
    rest: usize,
    /// The entries of the groups before it.
    before: usize,
}

impl TablePlan {
    pub(crate) fn new(used: &[UsedResource], indexed: &[RootIndexedView], reads: Option<&[(u8, u32)]>) -> Self {
        let mut slots: Vec<_> = used
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut groups: Vec<_> = slots
            .iter()
            .map(|&slot| TableGroup {
                slot,
                has_cbv: false,
                has_uav: false,
                max_dword: 0,
                entries: Vec::new(),
                by_descriptor: Vec::new(),
                indexed: indexed.iter().filter(|v| v.table_slot == slot).copied().collect(),
                named: None,
                shape: 0,
                shape_rest: 0,
                rest: 0,
                before: 0,
            })
            .collect();
        let mut direct = Vec::new();
        for &u in used.iter().filter(|u| u.root == RootType::Table) {
            let i = slots
                .binary_search(&u.slot)
                .expect("table slot collected from these declarations");
            let group = &mut groups[i];
            group.has_cbv |= u.kind == ResourceType::Cbv;
            group.has_uav |= u.kind == ResourceType::Uav;
            group.max_dword = group.max_dword.max(u.table_offset_dwords);
            direct.push((i, group.entries.len()));
            group
                .by_descriptor
                .push((u.table_offset_dwords / 8, group.entries.len()));
            group.entries.push(u);
        }
        let mut before = 0;
        for group in &mut groups {
            let entry = |u: &UsedResource| (u.table_offset_dwords, u.kind);
            group.shape = quick::shape_of(group.entries.iter().map(entry));
            group.shape_rest = quick::shape_of(group.rest().map(entry));
            group.rest = group.rest().count();
            group.before = before;
            before += group.entries.len();
            group.by_descriptor.sort_unstable();
            group.by_descriptor.dedup_by_key(|item| item.0);
            group.named = reads.and_then(|reads| {
                let mut named: Vec<u32> = group.by_descriptor.iter().map(|d| d.0).collect();
                for &(_, k) in reads.iter().filter(|r| r.0 == group.slot) {
                    if k == u32::MAX {
                        return None;
                    }
                    named.push(k);
                }
                named.sort_unstable();
                named.dedup();
                group.indexed.is_empty().then_some(named)
            });
        }
        Self { groups, direct }
    }
}

impl TableGroup {
    /// The entries a table made afresh has gone through again when it is
    /// reused: all but its constant buffers.
    fn rest(&self) -> impl Iterator<Item = &UsedResource> + Clone {
        self.entries.iter().filter(|u| u.kind != ResourceType::Cbv)
    }

    fn entry(&self, descriptor: u32) -> Option<&UsedResource> {
        let i = self
            .by_descriptor
            .binary_search_by_key(&descriptor, |item| item.0)
            .ok()?;
        Some(&self.entries[self.by_descriptor[i].1])
    }

    fn needs_snapshot(&self, heap: &crate::descriptor::Heap, host_count: u32, table: u64) -> bool {
        let index_at = |dword: u32| {
            table
                .checked_add(u64::from(dword) * 4)
                .and_then(|end| heap.index(end))
        };
        match index_at(self.max_dword) {
            Some(i) => i >= host_count,
            None => self
                .entries
                .iter()
                .any(|u| index_at(u.table_offset_dwords).is_some_and(|i| i >= host_count)),
        }
    }
}

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Words),
    /// A root view's GPU address.
    View(u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// Host states of a depth target, and of a texture shaders read.
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;
const SHADER_RESOURCE: u32 = 0x40 | 0x80;

thread_local! {
    /// While a draw is prepared (`State::bind`, then its targets' states):
    /// the depth target the draw only tests (0: none, or one it writes),
    /// and whether a view its shaders read is of that same texture.
    static TESTED_DEPTH: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
    /// While a stage's tables are walked (`State::tables`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// While `State::early_textures` runs the texture pass: the
    /// milliseconds and the bytes that run may take, in place of the
    /// pass's own per frame.
    static PASS_BUDGET: std::cell::Cell<Option<(u64, u64, bool)>> = const { std::cell::Cell::new(None) };
}

/// The milliseconds of every frame the pass that uploads textures picked
/// by index takes before a shader that picks by index has asked for it
/// (`DILIH_EARLY_TEXTURES_MS`, 12; 0: never, as before), and the
/// milliseconds it may take just before a draw of the title's decoration
/// bake (`DILIH_BAKE_TEXTURES_MS`, 1500; 0: nothing special).
///
/// The pass ran only from the first world frame on, where it met some
/// 24,000 slots at once and needed 60-80 frames for them. The title bakes
/// its characters' skin and decorations into textures of its own while it
/// loads, 159-1,165 frames before that (runs 156-174), with a pixel shader
/// that picks its sources by index: whatever was not on the card then was
/// baked as nothing, once, for the run. On the console a texture is there
/// when its bytes are.
fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
        };
        (ms("DILIH_EARLY_TEXTURES_MS", 12), ms("DILIH_BAKE_TEXTURES_MS", 1500))
    })
}

/// Whether a draw of the title's bake finds the textures it picks by index
/// as title memory has them at that moment (`DILIH_BAKE_EXACT=0`: as the
/// pass leaves them, as before). The pass looks at a slot whose memory was
/// written or mapped a frame or two later, by when the rest of it has
/// landed, and at one uploaded whole a few frames later again, for a title
/// that fills memory unnoticed: a bake in between took the bytes from before
/// (another texture's), and what it bakes stays: coloured specks all over
/// the waitress's face for the whole diner scene (run n01), none in other
/// runs. So the pass ahead of a bake takes those slots too, and its uploads
/// wait for title memory that is being remapped (`crate::texture` `BAKING`).
fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_BAKE_EXACT").is_none_or(|v| v != "0"))
}

/// Whether a texture found changed with nothing to tell of it is looked at
/// again in the next frame (`DILIH_RECHECK_SOON=0`: after four, as
/// before).
fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_RECHECK_SOON").is_none_or(|v| v != "0"))
}

/// Frames ahead the pass before a bake takes slots from that are due only
/// then ([`bake_exact`]): those of notices (1 and 2), and the first looks
/// again ([`RECHECK_FRAMES`]), these at the frame's first bake alone (a
/// look reads 48 KiB, and a frame bakes up to sixteen times).
const BAKE_AHEAD: [u64; 2] = [12, 2];

/// What [`crate::descriptor::host::HostHeap::texture_news`] said when the
/// pass before a bake last served all there was, plus one (0: it did not):
/// until something is new, the next bakes of the frame need no pass.
static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

/// Free-threaded wrapper around a reusable upload-only [`HostList`] protected
/// by [`BAKE_UPLOAD`]. D3D12 command allocators, lists, and retained COM
/// resources are free-threaded when externally synchronized.
struct BakeList(HostList);
// SAFETY: accessed exclusively under `BAKE_UPLOAD`'s mutex.
unsafe impl Send for BakeList {}

/// (#59, `crate::vtbake`) Held through the texture passes ahead of a bind:
/// for a terrain virtual-texture page write (`.0`), the textures uploaded
/// since `.1` (all threads': a count for the line, not exact) are counted
/// and the line said when it is dropped.
struct PageWriteSaid(bool, u64);

impl Drop for PageWriteSaid {
    fn drop(&mut self) {
        if self.0 {
            crate::vtbake::served(HEAP_TEXTURES.load(Ordering::Relaxed).saturating_sub(self.1));
            crate::vtbake::say();
        }
    }
}

/// Serializes synchronous one-shot ped/decoration bake uploads across
/// concurrent `DILIH_THIN=1` recording threads and owns the reusable
/// upload-only host command list.
static BAKE_UPLOAD: std::sync::Mutex<Option<BakeList>> = std::sync::Mutex::new(None);

/// Pending descriptor publications for a synchronous bake upload pass: slots
/// stay on `neutral()` (or their previous compatible view) until the dedicated
/// upload list has finished executing on the host GPU.
struct BakeSync {
    publish: Vec<(u32, u64, u64)>,
    keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 7] = [
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    "fa455c8a3c32577b",
    "d126bcae5d5d8d26",
    "fcee612943c008e0",
];

/// Geometry stages shared by every ped texture compositor / decoration bake
/// permutation (`vertex 089d6271be6650ef` fullscreen-triangle ped baker and
/// `mesh d4111a6e6ea49d91` decoration projection mesh), catching pixel-shader
/// permutations beyond `BAKE_PIXEL_SHADERS`.
const BAKE_GEOMETRY_SHADERS: [&str; 2] = ["089d6271be6650ef", "d4111a6e6ea49d91"];

/// Since the start: early runs of the texture pass, and those of them
/// made for a bake draw.
pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Whether a buffer range a shader names through an unordered access view
/// is given to shaders as written (snapshot before the submission, compare
/// and write back after) only if that shader's code can store to buffers.
/// The title binds buffers its shaders only read through such views, and
/// every range declared costs a snapshot and a compare of its bytes: 3.97
/// GB a frame in 31 submissions, 0.49 s of snapshots and 0.28 s of
/// comparing (run 28). On by default; `DILIH_WRITE_SKIP=0` declares
/// every such range, as before.
fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_WRITE_SKIP").is_none_or(|v| v != "0"))
}

/// A run of indirect records clamped in one pass ([`windows`]): the host
/// copy they came from (its number), their kind and stride, the offset of
/// the first in that copy, how many, and the list's scratch buffer that
/// holds them clamped, record `i` at `i * step`.
#[derive(Clone)]
struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    /// How far apart the records are in the copy, and in the scratch
    /// buffer: what the title walks them by ([`windows`]).
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

/// The most records clamped in one pass ([`windows`]).
const WINDOW_MOST: u64 = 64;

/// Whether indirect draws that read record after record of one argument
/// buffer are clamped a window at a time (`DILIH_INDIRECT_WINDOW=1`; off
/// by default).
///
/// The title issues its mesh draws one record per call, each from the next
/// slot of the same argument buffer: 3,460 a frame in gameplay, and before
/// each our clamp ran as a compute dispatch of its own between two waits,
/// so the card went from drawing to compute and back for every record. In
/// the timing run of the lit scene (run 79) a shadow draw of next to
/// nothing cost 14-16 microseconds, 4,126 records a frame.
///
/// With the switch, when a draw asks for a record a short step after the
/// one drawn before, the clamp takes that record and the ones that step
/// apart after it (16, then twice as many each time, [`WINDOW_MOST`] at
/// most, never past the buffer) into
/// the list's scratch buffer in one pass, and the draws that follow read
/// their record there with no pass of ours and no barrier (the scratch
/// buffer stays readable as arguments until the next clamp), until one of
/// these: a compute
/// dispatch, a direct draw, an indirect call with a count buffer or more
/// than one record, a draw whose shaders can store to buffers, a record
/// outside the window, another host list.
///
/// The step is the one the title is seen to take, not the stride its
/// command signature names: it draws one record a call, for which the
/// stride means nothing, and the title names 12 bytes (the three
/// words of a mesh dispatch) for records it keeps 32 bytes apart (2,173 of
/// a frame's 3,349 mesh records in run 87's listed frame; 283 are 16
/// apart, which ends a window). Walked by the named stride the window
/// never opened: run 87, with the switch, still clamped 5,068 records a
/// frame one at a time.
///
/// What it costs the guard against garbage records: nothing against a
/// hang (every record is bounded as before and charged to the list's
/// budget as before), but the budget is charged when a window is clamped,
/// so also for records of the window's tail that are never drawn. Those
/// hold garbage in this title (slots of all ones: run 93 spent lists'
/// budgets on them and emptied the draws after), so in a window a record
/// that asks for more than can run is left empty and charges nothing
/// (`crate::indirect::bound_ahead`); a tail record that looks real is
/// charged what it asks, a few thousand of 2^27. And arguments the title's CPU side changes are seen as
/// before, at the next submission.
fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

/// Whether indirect executions of one record are clamped in batches
/// (`crate::indirect::batch`; `DILIH_INDIRECT_BATCH=0`: each on its own,
/// or in windows ([`windows`])).
///
/// A frame of gameplay has 4,809 indirect executions (a capture: 3,523 mesh
/// draws, 948 dispatches, 338 draws), and with the windows still 2,355
/// clamps: each a dispatch between two full waits, with the scratch buffer
/// moved twice. The replayed frame's 84.6 ms are 75.3 ms with the clamps in
/// 133 passes, and 77.7 ms in the 980 of this.
///
/// A batch is opened by the first execution after a point where arguments
/// may have changed, and all executions up to the next such point read
/// theirs from it, each exactly the record it asks for (windows guess which
/// are next, and clamp what they do not know). Arguments in buffers change
/// by dispatches and by draws whose shaders store to buffers; those end the
/// batch, so the record an execution reads is clamped after all that was
/// recorded before it, and the pass waits for all of it, exactly as the
/// clamp of its own did. Between two executions of a batch is no wait of
/// ours: there is nothing between them to wait for but draws that store to
/// no buffer.
///
/// `DILIH_INDIRECT_BATCH=2`: a dispatch does not end the batch before the
/// title waits for it (a barrier, or a pipeline sync) or draws: what a
/// dispatch writes is not there for a later command without a wait, and
/// dispatches the title runs side by side (its tile classes, up to 92 at a
/// time) are not held up by waits of ours. Off: whether the title has ways
/// to wait that do not pass through its lists' methods is not known.
///
/// `DILIH_INDIRECT_BATCH=3`: as 2, but neither the title's waits nor its
/// draws end the batch: an execution whose record lies in a range shaders
/// were declared to write since the pass (`HostList::batch_written`)
/// opens a new one. After a shader that stores by address (it may write
/// anywhere) the batch ends as with 2.
///
/// `DILIH_INDIRECT_BATCH=4` (exact; from OP-lite, ported there from
/// ProjectLeonida/mandy 120ffc2a): as 3, but a batch ends at once at a
/// program that can store to buffers otherwise than through the views its
/// bind declares (by address, scalar stores, views picked from the heap or at
/// offsets it computes, past the first view of a range, code not known, the
/// structure builder: [`stores_declared`]) or whose bind did not go through
/// all its views of unordered access ([`State::views_untold`]); past every
/// other storing program it stays open, and a record is clamped anew in a
/// batch behind its writer if a range declared since the batch's pass
/// touches it. Their notes: level 2 got that wrong there, records clamped
/// before the culling passes wrote them (the sea's surface missing for a
/// frame). The list's epoch moves when a batch opens, so the memos of tables
/// and views declare every view again behind the pass.
pub(crate) fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("DILIH_INDIRECT_BATCH").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("2") => 2,
        Ok("3") => 3,
        Ok("4") => 4,
        _ => 1,
    })
}

/// Whether all that the shaders of `p` can store to buffers goes through views bound to it,
/// which a list is told of at every bind (`crate::shadow::Shadow::gpu_writes`): no stage that
/// stores does so otherwise than through a buffer view
/// (`crate::pipeline::Translated::stores_past_views`) or picks its views from the heap or a
/// table by a number it computes, and every store of every stage goes through a table entry or
/// root view that the bind declares (`crate::pipeline::stores_bound`; no until a thread of its
/// own has looked). `builder`: the structure builder's.
///
/// With [`heap_reads_declared`] a stage that picks views from the heap or a table by a number it
/// computes is asked like any other: `stores_bound` already says no of every store through a
/// descriptor it did not find at a fixed place of a table or around a root view.
fn stores_declared(p: &HostPipeline, builder: bool) -> bool {
    use dilih_shader::emit::{SLOT_STRIDES, SLOT_TABLE_STRIDES, SLOT_WALK};
    let heap_reads = heap_reads_declared();
    !builder
        && p.stages.iter().all(|stage| {
            let t = stage.translated();
            !t.stores
                || (!(t.stores_past_views
                    || t.stores_by_address
                    || t.host.root_srvs.iter().any(|&s| {
                        s == SLOT_WALK || (!heap_reads && (s == SLOT_STRIDES || s == SLOT_TABLE_STRIDES))
                    }))
                    && crate::pipeline::stores_bound(&stage.shader, t))
        })
}

/// Whether a stage of `p` that stores picks buffer views from the heap or a table by a number it
/// computes (for [`BATCH_TOLD`]).
fn picks_views(p: &HostPipeline) -> bool {
    use dilih_shader::emit::{SLOT_STRIDES, SLOT_TABLE_STRIDES};
    p.stages.iter().any(|stage| {
        let t = stage.translated();
        t.stores && t.host.root_srvs.iter().any(|&s| s == SLOT_STRIDES || s == SLOT_TABLE_STRIDES)
    })
}

/// Whether a program that picks buffer views from the heap (or a table) by a number it computes
/// keeps a batch of indirect records open past it when every store it makes goes through views
/// its bind declares ([`stores_declared`], `DILIH_INDIRECT_BATCH=4`):
/// `DILIH_BATCH_HEAP_READS=1` (off by default). Off, any such program ends the batch.
///
/// From OP-lite's `VICTORY_BATCH_HEAP_READS`, ported there from ProjectLeonida/mandy 19d3484d7
/// and 955e7d9cf (`LEONIDA_BATCH_HEAP_READS`, NotRexed): 928 clamp passes a frame became 175 to
/// 186, the card -3.67 +-0.43 ms a frame, the frame's median -2.11 +-0.69 (RTX 4060 Ti 16 GB).
/// The walk meter's root view (`SLOT_WALK`, a store of its own) still ends the batch.
pub(crate) fn heap_reads_declared() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_BATCH_HEAP_READS").is_ok_and(|v| v.trim() == "1"))
}

/// What level 4 of [`batches`] did since the last frame-rate line: batches kept open past a
/// storing program whose stores are all declared, and batches ended by one whose are not.
/// The third: of those kept open, past programs that pick views by a number they compute
/// (`DILIH_BATCH_HEAP_READS=1`).
static BATCH_TOLD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the frame-rate line ([`BATCH_TOLD`]).
pub(crate) fn batch_told_line(frames: f64) {
    if batches() != 4 {
        return;
    }
    let [kept, ended, picked] = BATCH_TOLD.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    let said = crate::pipeline::BOUND_SAID.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    tracing::info!(
        "indirect batches per frame (DILIH_INDIRECT_BATCH=4): kept open past {kept:.1} storing programs with declared stores          ({picked:.1} picking views, DILIH_BATCH_HEAP_READS), ended by {ended:.1} with undeclared ones; shaders looked at          since: {} store through bound views alone, {} not",
        said[0],
        said[1]
    );
}

/// The records clamped by the pass opened last ([`batches`]).
struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    /// Dispatches since, which may have written arguments
    /// (`DILIH_INDIRECT_BATCH=2`).
    wrote: bool,
    /// A shader since that stores by address (`DILIH_INDIRECT_BATCH=3`).
    anywhere: bool,
}

/// The host copies arguments were read from last: what a batch opens with,
/// as the executions after the first may read theirs from another one.
static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`ARGUMENT_COPIES`] that live, and `first` put in front of them.
fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

/// What one title list has set, and what its host list was last given. Root
/// arguments a draw would give the host list again unchanged are left out.
/// D3D12 keeps root arguments from one draw to the next until a root
/// signature is set; the base sets the root signature only when it changes
/// (`State::host_roots`, zeroed by every pass of ours that binds its own and
/// by `replay`), and this record is cleared with it. The `BIND_CACHE`
/// covers targets and pipelines only. Counted in "bind filter: root arguments
/// given N, left out M" with the copystat lines. `DILIH_BIND_FILTER`: on by
/// default; `=0` turns it off.
pub(crate) fn bind_filter() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_BIND_FILTER").is_none_or(|v| v != "0"))
}

/// (`DILIH_BIND_FILTER`) Since the start: root arguments given, left out.
pub(crate) static FILTERED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts one root argument given or left out; a line every 2^20 of them.
fn filtered(same: bool) {
    let n = FILTERED[usize::from(same)].fetch_add(1, Ordering::Relaxed) + 1;
    if !same && n.is_multiple_of(1 << 20) {
        tracing::info!(
            "bind filter (DILIH_BIND_FILTER), since the start: root arguments given {}, left out as unchanged {}",
            n,
            FILTERED[1].load(Ordering::Relaxed)
        );
    }
}

/// (`DILIH_BIND_FILTER`) A root argument as last given to the host list.
#[derive(Debug, Clone, PartialEq, Default)]
enum GivenRoot {
    #[default]
    None,
    /// Root constants, all the parameter's words.
    Words(Vec<u32>),
    /// A root view: constant buffer 0, shader resource 1, unordered access 2;
    /// its GPU address.
    View(u8, u64),
    /// A descriptor table's first host descriptor.
    Table(u64),
}

#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    /// (`DILIH_RT_BARRIER`) The last dispatch on this list was of a ray-tracing builder or
    /// trace program: the next one waits for its writes.
    after_tracer: bool,
    /// (`DILIH_DISPATCH_BARRIER=2|3`) A draw was recorded on this list since its last dispatch.
    drew_since_dispatch: bool,
    /// (`DILIH_BARRIER_MERGE`) Nothing that can store through unordered access was recorded
    /// since the title's last wait for every shader write ([`State::wait_needed`]).
    uav_clean: bool,
    /// (`DILIH_QUIET_WAITS`) A full wait was recorded in this host list, and nothing that may
    /// write since ([`State::full_wait_kept`]).
    quiet_since_wait: bool,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The host state the bound depth view needs ([`depth_state`]).
    depth_state: u32,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The formats of the views [`State::set_targets`] bound on the host list: a draw's
    /// pipeline is one for them (`crate::pipeline::host_pipeline_for`).
    target_formats: crate::pipeline::host::TargetFormats,
    /// The render target views and the depth view the host list has, once
    /// it has any ([`State::set_targets`]): per view the host texture (0:
    /// a null view) and what its descriptor says.
    host_targets: Option<(Vec<TargetKey>, Option<TargetKey>)>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// (`DILIH_SAMPLE_MASK`) The console's sample mask later draws are made under
    /// (`OMSetSampleMaskX`); `None` while it keeps every sample ([`State::pixel_mask`]).
    sample_mask: Option<u64>,
    /// The indirect records clamped last, if later draws may still read
    /// them ([`windows`]).
    window: Option<Window>,
    /// The records clamped in a batch, if later executions may still read
    /// them ([`batches`]).
    batch: Option<Batch>,
    /// The last bind left a view of unordered access of a storing stage
    /// that its tables were not gone through for: what the stage writes
    /// there was declared nowhere (`DILIH_INDIRECT_BATCH=4`,
    /// [`State::stores_told`]).
    views_untold: bool,
    /// The user data bound last, of the last stage that has some (for the
    /// report of a removed device, `crate::host::indirects`).
    #[cfg(feature = "diagnostics")]
    user: Vec<u32>,
    /// The tables the last bind made afresh for a program the stand-in for
    /// the indirect light follows (`crate::ambient`): root parameter, bytes
    /// into the view heap.
    ambient_tables: Vec<(u8, u32)>,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// (`DILIH_BIND_FILTER`) Root arguments as last given to
    /// the host list, graphics and compute, by parameter.
    given: [Vec<GivenRoot>; 2],
    /// (`DILIH_PLACED_OFFSET`) The strides and placed words' address for these heaps
    /// ([`State::heap_strides`] asked once).
    placed_strides: Option<([usize; 2], u64)>,
    host_heaps: [usize; 2],
    host_heaps_set: bool,
    /// (`DILIH_IA_FILTER`) The vertex buffer views and the index buffer view
    /// the host list was last given (`crate::iafilter`).
    ia: crate::iafilter::Given,
    /// Tables made afresh in this list: (table, slot count, contents) → first
    /// dynamic slot.
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// (`DILIH_CUT_TABLES`) Cuts at waits so far ([`State::replay_cut`]): the host list's part.
    part: u32,
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// Root SRVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_srv_slots: std::collections::HashMap<(usize, u64), RootSlot>,
    /// Root UAVs bound as one-view tables in this list, likewise.
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// This recording, for [`crate::descriptor::host::HostHeap::make_listed`]
    /// (0: it has none yet).
    recording: u64,
    /// What the last whole bind was made from, and the tested-depth
    /// answer it left ([`BindKey`]).
    last_bind: Option<(BindKey, (usize, bool))>,
    /// Table entries made readable in this list, by what they are: the epoch
    /// the list had after it, and whether it read the depth target the draw
    /// tests ([`State::entry_begin`]).
    entry_memo: std::collections::HashMap<EntryKey, Remembered, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// (`DILIH_TABLE_GROUPS`) Entries of one table all made readable.
    groups: quick::Groups,
    /// Reused: the descriptors the entries of a plan were taken with.
    group_bytes: Vec<[u64; 4]>,
    /// Entries passed over as remembered, since the state began.
    memo_hits: u64,
    /// Root views brought up to date in this list: (address, kind) ->
    /// (epoch after, host address).
    view_memo: std::collections::HashMap<(u64, u8), (u64, Option<u64>), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// New tables' (slot count, descriptors' hash) in this list.
    #[cfg(feature = "diagnostics")]
    fresh_contents: std::collections::HashSet<(u32, u64)>,
    /// Reused for each new table's copies.
    copy_batch: crate::descriptor::host::CopyBatch,
    /// The run of dynamic slots small tables are made in (`DILIH_DYNAMIC_SLAB`).
    slab: slab::Slab,
    /// (`crate::meshfall`) The half of the fallback's buffer the list's next mesh draw
    /// without mesh shaders writes and reads: the other one than the one before it.
    mesh_half: bool,
    /// (`DILIH_LIST_REUSE`) Emptied readers' lists of fresh tables gone, for
    /// the next ones ([`FreshTable::ready`]).
    spare_ready: Vec<Vec<(Reader, bool)>>,
}

/// A table entry as [`readable`] takes it: the descriptor's address and its
/// 32 bytes in title memory, how the shader reads it, whether the shader
/// stores, and the depth target the draw tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct EntryKey(u64, [u64; 4], ResourceType, bool, usize);

/// In one pass of multiplications folded: some 170,000 are looked up a frame,
/// and word by word they cost more than the rest of the lookup.
impl std::hash::Hash for EntryKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let &EntryKey(handle, [a, b, c, d], kind, stores, tested) = self;
        let kind = match kind {
            ResourceType::Srv => 0,
            ResourceType::Sampler => 1,
            ResourceType::Cbv => 2,
            ResourceType::Uav => 3,
            ResourceType::Other(n) => 4 + u64::from(n),
        };
        let how = kind << 1 | u64::from(stores);
        let x = fold(a ^ 0x2d35_8dcc_aa6c_78a5, b ^ 0x8bb8_4b93_962e_acc9);
        let y = fold(c ^ 0x4b33_a62e_d433_d4a3, d ^ 0x4d5a_2da5_1de1_aa47);
        let z = fold(handle ^ 0xa076_1d64_78bd_642f, how ^ (tested as u64).rotate_left(16) ^ 0xe703_7ed1_a0b4_28db);
        state.write_u64(x ^ y.rotate_left(21) ^ z.rotate_left(42));
    }
}

/// The high and low halves of a product, folded.
#[inline]
fn fold(x: u64, y: u64) -> u64 {
    let p = u128::from(x) * u128::from(y);
    p as u64 ^ (p >> 64) as u64
}

/// What [`State::entry_begin`] says: skip the entry, or do it (and tell
/// [`State::entry_end`]).
enum EntryMemo {
    Off,
    /// (With the descriptor's bytes as it was looked up.)
    Skip([u64; 4]),
    Do { key: EntryKey, hit: bool, epoch: u64, steps: usize, depth_before: (usize, bool), depth_hit: bool },
}

/// (`DILIH_TABLE_MEMO`) What a remembered entry's work depended on beyond
/// the list: nothing (a buffer: its refresh is the list's); a texture and its
/// host copy as it was (another copy, made since, is another entry: its first
/// use in the list registers it, `HostList::transition`); or a texture placed
/// in memory, found by the view's memory (`placed_texture`), and its copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Seen {
    Nothing,
    Texture(usize, usize),
    Placed(usize, usize),
}

/// What is known of an entry made readable in the list: the epoch the list had
/// after it, whether it read the depth target the draw tests, what it
/// depended on beside, and (`DILIH_MEMO_STAMP`) when that last stood.
#[derive(Clone, Copy)]
struct Remembered {
    epoch: u64,
    depth: bool,
    seen: Seen,
    stamp: Stamp,
}

fn copy_of(r: usize) -> usize {
    crate::resource::copy_address(r as This, false)
}

/// What an entry of `view` is remembered with ([`Seen`]); `None`: not at all.
fn memo_copy(view: &crate::descriptor::View) -> Option<Seen> {
    use crate::descriptor::View;
    let texture = |r: usize| -> Option<(usize, usize)> {
        if crate::resource::buffer_bytes(r as This).is_some() { None } else { Some((r, copy_of(r))) }
    };
    // A view in another format over a texture the card writes: its texels
    // are copied in when the source was written since the last copy
    // (`crate::texture::alias`), which no change of the list's says.
    let aliased = |r: usize| crate::resource::alias_of(r as This).is_some();
    if let View::Shader(r, _) | View::Unordered(r, _, _) = view
        && aliased(*r)
    {
        return None;
    }
    if let View::Placed(..) = view
        && let Some(View::Shader(r, _) | View::Unordered(r, _, _)) = crate::descriptor::host::placed_texture(view)
        && aliased(r)
    {
        return None;
    }
    match view {
        View::Shader(r, _) | View::Unordered(r, _, _) => Some(texture(*r).map_or(Seen::Nothing, |(r, c)| Seen::Texture(r, c))),
        View::Constant(..) => Some(Seen::Nothing),
        View::Placed(..) => match crate::descriptor::host::placed_texture(view) {
            Some(View::Shader(r, _) | View::Unordered(r, _, _)) => Some(texture(r).map_or(Seen::Nothing, |(r, c)| Seen::Placed(r, c))),
            Some(_) => None,
            // A buffer in memory (its refresh is the list's), or unordered
            // access to memory, which `readable` brings nothing for.
            None => Some(Seen::Nothing),
        },
        _ => None,
    }
}

impl Remembered {
    /// [`copy_stands`], or (`DILIH_MEMO_STAMP`) known to without a look.
    fn stands(&mut self, handle: u64) -> bool {
        let mode = quick::memo_stamp();
        if mode == Mode::Off || self.seen == Seen::Nothing {
            return copy_stands(self.seen, handle);
        }
        let now = Stamp::now();
        let known = self.stamp == now;
        if known {
            quick::count(quick::c::MEMO_STAMPED, 1);
            if mode == Mode::On {
                return true;
            }
        } else {
            quick::count(quick::c::MEMO_LOOKED, 1);
        }
        let began = quick::began();
        let stands = copy_stands(self.seen, handle);
        quick::timed(quick::c::T_COPY, began);
        if known && !stands {
            quick::differed(quick::c::MEMO_BAD, now, format_args!("an entry's host copy changed: {:?}", self.seen));
        }
        if stands {
            self.stamp = now;
        }
        stands
    }
}

/// Whether what a remembered entry at `handle` saw still stands.
fn copy_stands(seen: Seen, handle: u64) -> bool {
    match seen {
        Seen::Nothing => true,
        Seen::Texture(r, copy) => copy_of(r) == copy,
        Seen::Placed(r, copy) => crate::descriptor::view(handle).is_some_and(|view| {
            matches!(
                crate::descriptor::host::placed_texture(&view),
                Some(crate::descriptor::View::Shader(p, _) | crate::descriptor::View::Unordered(p, _, _)) if p == r
            ) && copy_of(r) == copy
        }),
    }
}

/// `DILIH_TABLE_MEMO_SLOTS=1` (with `DILIH_TABLE_MEMO`): the memo also for
/// the slots of tables made afresh (listed views not known ready, views made
/// from the title's).
fn table_memo_slots() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    table_memo() != 0 && *ON.get_or_init(|| std::env::var_os("DILIH_TABLE_MEMO_SLOTS").is_some_and(|v| v == "1"))
}

/// `DILIH_TABLE_MEMO`: 0 off (default), 1 on, 2 verify (memo hits are done
/// whole anyway; any that changed something is counted, which must be none).
fn table_memo() -> u8 {
    #[cfg(test)]
    if let Some(mode) = MEMO_IN_TEST.get() {
        return mode;
    }
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("DILIH_TABLE_MEMO").as_deref() {
        Ok("1") => 1,
        Ok("verify") => 2,
        _ => 0,
    })
}

#[cfg(test)]
thread_local! {
    /// Tests: `DILIH_TABLE_MEMO`, and with it `DILIH_LIST_ALIAS_EXACT` and
    /// `DILIH_TABLE_NAMED_ONLY`, on this thread (`None`: the environment).
    static MEMO_IN_TEST: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// (`DILIH_TABLE_MEMO`) Entries looked at, hits; verify: hits whose whole
/// path changed the epoch, queued steps, read the tested depth otherwise;
/// root views looked at, hits; verify: hits whose whole path changed the
/// epoch or queued steps or gave another address.
static MEMO: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

thread_local! {
    static MEMO_LOCAL: std::cell::RefCell<([u64; 13], u32)> = const { std::cell::RefCell::new(([0; 13], 0)) };
}

fn memo_count(i: usize) {
    MEMO_LOCAL.with_borrow_mut(|(c, n)| {
        c[i] += 1;
        *n += 1;
        if *n >= 4096 {
            *n = 0;
            for (k, v) in c.iter_mut().enumerate() {
                MEMO[k].fetch_add(std::mem::take(v), Ordering::Relaxed);
            }
        }
    });
}

/// `DILIH_TABLE_SAME=1` (off by default): a table entry made readable earlier in the same list,
/// from the same descriptor bytes read the same way, with nothing changed in the list since, is
/// left as it is: not looked up, made or brought up to date again. Entries read as unordered
/// access are always done again. It is the memo of `DILIH_TABLE_MEMO` for those entries alone,
/// for measuring by itself; with `DILIH_TABLE_MEMO` set, that switch's own rules hold.
fn table_same() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_TABLE_SAME").is_some_and(|v| v == "1"))
}

/// For the frame lines.
pub(crate) fn table_memo_line(frames: f64) {
    quick::line(frames);
    if table_memo() == 0 && table_same() {
        let v: [u64; 13] = std::array::from_fn(|i| MEMO[i].swap(0, Ordering::Relaxed));
        let f = frames.max(1.0);
        tracing::info!(
            "table entries per frame (DILIH_TABLE_SAME): {:.0} looked at, {:.0} skipped as made readable earlier in the list with \
             nothing changed since ({:.1} %); misses: first in the list {:.0}, list changed since {:.0}, texture copy changed {:.0}, \
             not to be remembered {:.0}",
            v[0] as f64 / f,
            v[1] as f64 / f,
            100.0 * v[1] as f64 / v[0].max(1) as f64,
            v[9] as f64 / f,
            v[10] as f64 / f,
            v[11] as f64 / f,
            v[12] as f64 / f,
        );
        return;
    }
    if table_memo() == 0 {
        return;
    }
    let v: [u64; 13] = std::array::from_fn(|i| MEMO[i].swap(0, Ordering::Relaxed));
    let f = frames.max(1.0);
    tracing::info!(
        "table memo (DILIH_TABLE_MEMO={}) per frame: table entries {:.0}, of them done earlier in the list with nothing changed since {:.0} ({:.1} %); \
         root views {:.0}, hits {:.0} ({:.1} %); verify, hits the whole path changed something on: entries epoch {:.1}, steps {:.1}, tested depth {:.1}; \
         root views epoch or steps {:.1}, address {:.1} (all must be 0); entry misses: first in the list {:.0}, epoch changed {:.0}, host copy changed {:.0}, not to be remembered {:.0}",
        if table_memo() == 2 { "verify" } else { "1" },
        v[0] as f64 / f,
        v[1] as f64 / f,
        100.0 * v[1] as f64 / v[0].max(1) as f64,
        v[5] as f64 / f,
        v[6] as f64 / f,
        100.0 * v[6] as f64 / v[5].max(1) as f64,
        v[2] as f64 / f,
        v[3] as f64 / f,
        v[4] as f64 / f,
        v[7] as f64 / f,
        v[8] as f64 / f,
        v[9] as f64 / f,
        v[10] as f64 / f,
        v[11] as f64 / f,
        v[12] as f64 / f,
    );
}

/// What a bind's work depends on, beyond the list's epoch: the same key
/// twice in a row with the same epoch means the second bind would record
/// nothing (the host list has the pipeline, root signature, heaps and root
/// arguments; every texture and buffer it would bring up to date was brought
/// up to date in this list, and nothing changed since: each change bumps the
/// epoch, `HostList::changed_something`; a refresh of a range already
/// refreshed in the list is no step, until a step writes title memory, which
/// bumps the epoch too).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct BindKey {
    epoch: u64,
    pso: usize,
    compute: bool,
    heaps: [usize; 2],
    depth: usize,
    depth_state: u32,
    /// The title's root arguments of this kind, and the bytes of every
    /// descriptor the stages' tables name.
    roots: u64,
    descriptors: u64,
}

/// `DILIH_BIND_SAME`: 0 off (default), 1 on, 2 verify (the whole bind runs
/// anyway; what it changed on a would-be hit is counted, which must be none).
/// Live (2026-12-03), read once per bind: while off, a bind forgets the last
/// one, so a bind after it is turned on again is never compared with one from
/// before the binds made while off.
fn bind_same() -> u8 {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_BIND_SAME", |v| match v.map(str::trim) {
        Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    });
    ON.get() as u8
}

/// (`DILIH_BIND_SAME`) Binds looked at, hits; hits the whole bind changed
/// something on (verify): epoch, deferred steps, dynamic tables, root
/// arguments; binds of pipelines never cached. Per thread, summed at the line.
#[derive(Default)]
struct SameCounts([u64; 8]);

static BIND_SAME: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

impl Drop for SameCounts {
    fn drop(&mut self) {
        for (i, &n) in self.0.iter().enumerate() {
            BIND_SAME[i].fetch_add(n, Ordering::Relaxed);
        }
    }
}

thread_local! {
    /// (`DILIH_BIND_SAME=verify`) Root arguments a bind gave that differ
    /// from what the host list held.
    static ROOT_DIFFS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Counts of this thread, flushed into [`BIND_SAME`] every 1024 binds.
    static SAME: std::cell::RefCell<(SameCounts, u32)> = std::cell::RefCell::new((SameCounts::default(), 0));
}

fn same_count(i: usize) {
    SAME.with_borrow_mut(|(c, n)| {
        c.0[i] += 1;
        if i == 0 {
            *n += 1;
            if *n >= 1024 {
                *n = 0;
                for (k, v) in c.0.iter_mut().enumerate() {
                    BIND_SAME[k].fetch_add(std::mem::take(v), Ordering::Relaxed);
                }
            }
        }
    });
}

/// For the frame lines.
pub(crate) fn bind_same_line(frames: f64) {
    crate::listcpu::line(frames);
    crate::streambound::line(frames);
    crate::rootreach::line(frames);
    elsewhere::line(frames);
    crate::descriptor::shape_memo::line();
    crate::descriptor::placed_pad::line();
    crate::host::constdedup::line(frames);
    crate::barscope::line(frames);
    if bind_same() == 0 {
        return;
    }
    let v: [u64; 8] = std::array::from_fn(|i| BIND_SAME[i].swap(0, Ordering::Relaxed));
    let f = frames.max(1.0);
    tracing::info!(
        "same binds (DILIH_BIND_SAME={}) per frame: {:.0} binds looked at, {:.0} hits ({:.1} %), {:.0} of pipelines never cached; \
         verify, hits the whole bind changed something on: epoch {:.1}, deferred steps {:.1}, dynamic tables {:.1}, root arguments {:.1} (all must be 0)",
        if bind_same() == 2 { "verify" } else { "1" },
        v[0] as f64 / f,
        v[1] as f64 / f,
        100.0 * v[1] as f64 / v[0].max(1) as f64,
        v[6] as f64 / f,
        v[2] as f64 / f,
        v[3] as f64 / f,
        v[4] as f64 / f,
        v[5] as f64 / f,
    );
}

/// `State::tables` in parts, all recording threads: 0 groups (needs_snapshot,
/// halves); 1 direct entries; 2 fresh tables already made in the list, taken
/// whole; 3 fresh tables already made, their entries made readable again; 4 a
/// table's key (its descriptors' bytes hashed) and a new table's slots found;
/// 5 this meter's own comparing of new tables (until 2026-12-03 in 4); 6 the
/// rest; 7-10 a new table's slots made. Counts: calls, direct entries, fresh tables taken whole, made
/// readable again, new tables, their slots, of those copied from a view made
/// before in the list (`make_listed`), new tables with the same descriptors
/// as one made before in the list at another address, and of the slots copied
/// those whose view was new to the list's views (made then, `make_twinned`).
#[cfg(feature = "diagnostics")]
const TS_PARTS: usize = 11;
#[cfg(feature = "diagnostics")]
const TS_COUNTS: usize = 9;
#[cfg(feature = "diagnostics")]
static TS: [AtomicU64; TS_PARTS + TS_COUNTS] = [const { AtomicU64::new(0) }; TS_PARTS + TS_COUNTS];

#[cfg(feature = "diagnostics")]
thread_local! {
    static TS_LOCAL: std::cell::RefCell<([u64; TS_PARTS + TS_COUNTS], u32)> =
        const { std::cell::RefCell::new(([0; TS_PARTS + TS_COUNTS], 0)) };
}

#[cfg(feature = "diagnostics")]
struct TableSplit(Option<std::time::Instant>);

#[cfg(feature = "diagnostics")]
impl TableSplit {
    fn begin() -> Self {
        if !crate::copystep::list_meter() {
            return TableSplit(None);
        }
        TableSplit::count(0);
        TableSplit(Some(std::time::Instant::now()))
    }
    fn lap(&mut self, part: usize) {
        let Some(was) = self.0 else { return };
        let now = std::time::Instant::now();
        let ns = (now - was).as_nanos() as u64;
        TS_LOCAL.with_borrow_mut(|(v, _)| v[part] += ns);
        self.0 = Some(now);
    }
    fn count(i: usize) {
        if !crate::copystep::list_meter() {
            return;
        }
        TS_LOCAL.with_borrow_mut(|(v, n)| {
            v[TS_PARTS + i] += 1;
            if i == 0 {
                *n += 1;
                if *n >= 256 {
                    *n = 0;
                    for (k, x) in v.iter_mut().enumerate() {
                        TS[k].fetch_add(std::mem::take(x), Ordering::Relaxed);
                    }
                }
            }
        });
    }
}

/// For the frame lines.
#[cfg(feature = "diagnostics")]
pub(crate) fn tables_line(frames: f64) {
    if !crate::copystep::list_meter() {
        return;
    }
    let v: [u64; TS_PARTS + TS_COUNTS] = std::array::from_fn(|i| TS[i].swap(0, Ordering::Relaxed));
    let f = frames.max(1.0);
    let calls = v[TS_PARTS].max(1) as f64;
    const NAMES: [&str; TS_PARTS] = [
        "groups (needs_snapshot, halves)",
        "direct entries",
        "fresh tables taken whole",
        "fresh tables made readable again",
        "keys hashed and new tables' slots found",
        "the meter's own comparing of new tables with the frame before (not there without DILIH_LIST_CALLS)",
        "the rest",
        "new slots: copied from the list's views, made there if new (make_listed)",
        "new slots: made readable (or known ready)",
        "new slots: slot notes (tabled, mirror_after, note_listed)",
        "new slots: made from the title's view (make_at, constants, nulls)",
    ];
    let parts: Vec<String> = (0..TS_PARTS)
        .map(|i| format!("{} {:.2} ms ({:.2} us a call)", NAMES[i], v[i] as f64 / 1e6 / f, v[i] as f64 / 1e3 / calls))
        .collect();
    let c = |i: usize| v[TS_PARTS + i] as f64 / f;
    tracing::info!(
        "descriptor tables per frame, all recording threads (DILIH_LIST_CALLS): {:.0} calls; {}; counts per frame: direct entries {:.0}, \
         fresh tables taken whole {:.0}, made readable again {:.0}, new tables {:.0} with {:.0} slots ({:.0} copied from the list's views, {:.0} of them made there for it), \
         new tables with the same descriptors as one made before at another address {:.0}",
        calls / f,
        parts.join(", "),
        c(1),
        c(2),
        c(3),
        c(4),
        c(5),
        c(6),
        c(8),
        c(7),
    );
    if crate::descriptor::host::list_batch() {
        let copied = crate::descriptor::host::LIST_BATCHED.swap(0, Ordering::Relaxed) as f64 / f;
        let calls = crate::descriptor::host::LIST_FLUSHES.swap(0, Ordering::Relaxed) as f64 / f;
        tracing::info!("new tables' copied slots (DILIH_LIST_BATCH=1) per frame: {copied:.0} descriptors in {calls:.0} CopyDescriptors calls");
    }
}

/// `DILIH_LIST_ALIAS_EXACT=1` (default off): views of new tables known
/// ready in the list (`make_listed`'s `ready`) are made readable again when
/// they show an aliased texture ([`aliased_view`]).
fn list_alias_exact() -> bool {
    #[cfg(test)]
    if MEMO_IN_TEST.get().is_some() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_LIST_ALIAS_EXACT").is_some_and(|v| v == "1"))
}

/// (`DILIH_LIST_ALIAS_EXACT`) Ready skips refused for an aliased texture,
/// and of them those whose readable() did something (the copy was due).
static LIST_ALIAS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether `view` (directly or placed in memory) shows a texture read through
/// an alias copy (`crate::texture::alias`).
fn aliased_view(view: &View) -> bool {
    let resource = match view {
        View::Shader(r, _) => Some(*r),
        View::Placed(..) => match crate::descriptor::host::placed_texture(view) {
            Some(View::Shader(r, _)) => Some(r),
            _ => None,
        },
        _ => None,
    };
    resource.is_some_and(|r| crate::resource::alias_of(r as This).is_some())
}

/// (`DILIH_LIST_ALIAS_EXACT`) The list's view of the record `words`, if it
/// shows an aliased texture; with `DILIH_ALIAS_STAMP`, known not to by when
/// that was last looked up.
fn listed_alias(recording: u64, words: [u32; 3], listed: &mut crate::descriptor::host::Listed) -> Option<View> {
    let mode = quick::alias_stamp();
    let look = |listed: &_| crate::descriptor::host::listed_view(recording, words, listed).filter(aliased_view);
    if mode == Mode::Off {
        return look(listed);
    }
    let now = Stamp::now();
    let known = listed.plain == now;
    quick::count(if known { quick::c::ALIAS_STAMPED } else { quick::c::ALIAS_LOOKED }, 1);
    if known && mode == Mode::On {
        return None;
    }
    let began = quick::began();
    let view = look(listed);
    quick::timed(quick::c::T_ALIAS, began);
    match &view {
        None => listed.plain = now,
        Some(view) if known => quick::differed(quick::c::ALIAS_BAD, now, format_args!("an aliased texture is shown: {}", alias_label(view))),
        Some(_) => {}
    }
    view
}

/// The texture an aliased view shows, for the log: size, format.
fn alias_label(view: &View) -> String {
    let resource = match view {
        View::Shader(r, _) => Some(*r),
        View::Placed(..) => match crate::descriptor::host::placed_texture(view) {
            Some(View::Shader(r, _)) => Some(r),
            _ => None,
        },
        _ => None,
    };
    match resource.and_then(|r| crate::resource::host_resource(r as This)) {
        Some(t) => {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{}x{} format {} levels {}", d.Width, d.Height, d.DepthOrArraySize, d.Format.0, d.MipLevels)
        }
        None => "(no host texture)".into(),
    }
}

/// For the frame lines.
pub(crate) fn list_alias_line(frames: f64) {
    if !list_alias_exact() {
        return;
    }
    let f = frames.max(1.0);
    let [a, b] = [0, 1].map(|i| LIST_ALIAS[i].swap(0, Ordering::Relaxed) as f64 / f);
    tracing::info!(
        "aliased views of new tables (DILIH_LIST_ALIAS_EXACT=1) per frame: {a:.1} taken as ready made readable again, {b:.1} of them had their copy redone (a stale read without the switch)"
    );
}

/// Binds of programs with node tests that were told the structures are
/// empty.
pub(crate) static PROBE_EMPTY: AtomicU64 = AtomicU64::new(0);

/// New tables against those of the frame before, all recording threads:
/// tables, slots; tables whose descriptor records (the records' words: view
/// index and generation) were a table's of the frame before, and their slots;
/// tables whose views (what the records describe, whatever their index) were,
/// and their slots; tables at the same address with as many slots.
#[cfg(feature = "diagnostics")]
static CROSS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct CrossFrame {
    frame: u64,
    records: [std::collections::HashSet<(u32, u64)>; 2],
    views: [std::collections::HashSet<(u32, u64)>; 2],
    places: [std::collections::HashSet<(u64, u32)>; 2],
}

#[cfg(feature = "diagnostics")]
static CROSS_SETS: std::sync::Mutex<Option<CrossFrame>> = std::sync::Mutex::new(None);

/// What a view describes, hashed (whatever record holds it).
#[cfg(feature = "diagnostics")]
fn view_hash(h: &mut u64, view: Option<&View>) {
    let Some(view) = view else {
        mix(h, 0);
        return;
    };
    let words: Vec<u64> = match view {
        View::Constant(a, s) => vec![1, *a, u64::from(*s)],
        View::Shader(r, d) => std::iter::once(2).chain([*r as u64]).chain(d.iter().flatten().map(|&w| u64::from(w))).collect(),
        View::Unordered(r, c, d) => std::iter::once(3).chain([*r as u64, *c as u64]).chain(d.iter().flatten().map(|&w| u64::from(w))).collect(),
        View::Sampler(w) => std::iter::once(4).chain(w.iter().map(|&w| u64::from(w))).collect(),
        View::ConsoleSampler(w) => std::iter::once(5).chain(w.iter().map(|&w| u64::from(w))).collect(),
        View::Placed(u, a, b) => std::iter::once(6 + u64::from(*u)).chain(a.iter().chain(b.iter()).map(|&w| u64::from(w))).collect(),
    };
    words.into_iter().for_each(|w| mix(h, w));
}

/// A new table (at `table`, `n` slots, its records hashed `records`) made.
#[cfg(feature = "diagnostics")]
fn cross_frame_seen(table: u64, n: u32, records: u64) {
    let mut views = 0xcbf2_9ce4_8422_2325u64;
    for k in 0..n {
        view_hash(&mut views, crate::descriptor::view(table + u64::from(k) * 32).as_ref());
    }
    let frame = crate::frame::current();
    let mut sets = CROSS_SETS.lock().unwrap_or_else(|e| e.into_inner());
    let s = sets.get_or_insert_with(CrossFrame::default);
    if s.frame != frame {
        s.frame = frame;
        for set in [&mut s.records, &mut s.views] {
            set[0] = std::mem::take(&mut set[1]);
        }
        s.places[0] = std::mem::take(&mut s.places[1]);
    }
    let n64 = u64::from(n);
    CROSS[0].fetch_add(1, Ordering::Relaxed);
    CROSS[1].fetch_add(n64, Ordering::Relaxed);
    if s.records[0].contains(&(n, records)) {
        CROSS[2].fetch_add(1, Ordering::Relaxed);
        CROSS[3].fetch_add(n64, Ordering::Relaxed);
    }
    if s.views[0].contains(&(n, views)) {
        CROSS[4].fetch_add(1, Ordering::Relaxed);
        CROSS[5].fetch_add(n64, Ordering::Relaxed);
    }
    if s.places[0].contains(&(table, n)) {
        CROSS[6].fetch_add(1, Ordering::Relaxed);
        CROSS[7].fetch_add(n64, Ordering::Relaxed);
    }
    s.records[1].insert((n, records));
    s.views[1].insert((n, views));
    s.places[1].insert((table, n));
}

/// New tables without and with slots picked by a root constant: tables,
/// slots built, slots the program names.
#[cfg(feature = "diagnostics")]
static NAMED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// For the frame lines.
#[cfg(feature = "diagnostics")]
pub(crate) fn cross_frame_line(frames: f64) {
    if !crate::copystep::list_meter() {
        return;
    }
    {
        let v: [u64; 6] = std::array::from_fn(|i| NAMED[i].swap(0, Ordering::Relaxed));
        let f = frames.max(1.0);
        tracing::info!(
            "new tables' slots built vs named by the program per frame (DILIH_LIST_CALLS): without picked slots {:.0} tables, {:.0} slots built, {:.0} named ({:.1} %); with slots picked by a root constant {:.0} tables, {:.0} built, {:.0} named",
            v[0] as f64 / f,
            v[1] as f64 / f,
            v[2] as f64 / f,
            100.0 * v[2] as f64 / v[1].max(1) as f64,
            v[3] as f64 / f,
            v[4] as f64 / f,
            v[5] as f64 / f,
        );
    }
    let v: [u64; 8] = std::array::from_fn(|i| CROSS[i].swap(0, Ordering::Relaxed));
    if v[0] == 0 {
        return;
    }
    let f = frames.max(1.0);
    let pct = |a: u64, b: u64| 100.0 * a as f64 / b.max(1) as f64;
    tracing::info!(
        "new tables against the frame before (DILIH_LIST_CALLS) per frame: {:.0} tables, {:.0} slots; the same records as a table of the frame before {:.0} ({:.1} %, slots {:.1} %); the same views (whatever their records) {:.0} ({:.1} %, slots {:.1} %); at the same address with as many slots {:.0} ({:.1} %)",
        v[0] as f64 / f,
        v[1] as f64 / f,
        v[2] as f64 / f,
        pct(v[2], v[0]),
        pct(v[3], v[1]),
        v[4] as f64 / f,
        pct(v[4], v[0]),
        pct(v[5], v[1]),
        v[6] as f64 / f,
        pct(v[6], v[0]),
    );
}

/// `DILIH_TABLE_NAMED_ONLY`: 0 off (default); 1 a new table's slots made
/// only where the program can read them ([`TableGroup::named`]), the others
/// left as they are (no shader reads them), and made when a later program of
/// the list that reuses the table reads them; 2 verify (every slot made as
/// before; what named-only would have made is kept and checked).
fn table_named_only() -> u8 {
    #[cfg(test)]
    if MEMO_IN_TEST.get().is_some() {
        return 1;
    }
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("DILIH_TABLE_NAMED_ONLY").as_deref() {
        Ok("1") => 1,
        Ok("verify") => 2,
        _ => 0,
    })
}

/// The slots below `n` a program reads of `group`'s table; `None`: any.
fn named_need(group: &TableGroup, n: u32) -> Option<&[u32]> {
    let named = group.named.as_deref()?;
    Some(&named[..named.partition_point(|&k| k < n)])
}

/// A bit for each slot of a table; of up to 64 slots, as nearly all are,
/// without memory of the heap.
#[derive(Debug, Clone, Default)]
struct Bits {
    first: u64,
    more: Vec<u64>,
}

impl Bits {
    /// `n` bits, none set.
    fn new(n: u32) -> Bits {
        Bits { first: 0, more: if n > 64 { vec![0; n.div_ceil(64) as usize - 1] } else { Vec::new() } }
    }

    fn has(&self, k: u32) -> bool {
        let word = if k < 64 { Some(&self.first) } else { self.more.get((k / 64) as usize - 1) };
        word.is_some_and(|w| w >> (k % 64) & 1 != 0)
    }

    fn set(&mut self, k: u32) {
        let word = if k < 64 { Some(&mut self.first) } else { self.more.get_mut((k / 64) as usize - 1) };
        if let Some(w) = word {
            *w |= 1 << (k % 64);
        }
    }
}

/// (`DILIH_TABLE_NAMED_ONLY`) 0 slots left as they are (verify: would
/// be); 1 reused tables with slots added, 2 the slots; 3 verify: slots a
/// program names not ready (must be 0); 4 verify: slots the code reads past
/// the table (made by neither path); 5 verify: slots the code reads that its
/// used-resource list does not name; 6 new tables named-only applies to; 7
/// new tables.
static NAMED_ONLY: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

thread_local! {
    static NAMED_ONLY_LOCAL: std::cell::RefCell<([u64; 8], u32)> = const { std::cell::RefCell::new(([0; 8], 0)) };
}

fn named_count(i: usize, by: u64) {
    if table_named_only() == 0 {
        return;
    }
    NAMED_ONLY_LOCAL.with_borrow_mut(|(c, n)| {
        c[i] += by;
        *n += 1;
        if *n >= 2048 {
            *n = 0;
            for (k, v) in c.iter_mut().enumerate() {
                NAMED_ONLY[k].fetch_add(std::mem::take(v), Ordering::Relaxed);
            }
        }
    });
}

/// For the frame lines.
pub(crate) fn table_named_only_line(frames: f64) {
    if table_named_only() == 0 {
        return;
    }
    let v: [u64; 8] = std::array::from_fn(|i| NAMED_ONLY[i].swap(0, Ordering::Relaxed));
    let f = frames.max(1.0);
    tracing::info!(
        "named-only tables (DILIH_TABLE_NAMED_ONLY={}) per frame: new tables {:.0}, of them named-only {:.0}; slots skipped {:.0}; \
         tables reused with slots added {:.1} ({:.1} slots); verify: slots a program names not ready {:.1} (must be 0), \
         slots the code reads past the table {:.1}, slots the code reads that its used list does not name {:.1}",
        if table_named_only() == 2 { "verify" } else { "1" },
        v[7] as f64 / f,
        v[6] as f64 / f,
        v[0] as f64 / f,
        v[1] as f64 / f,
        v[2] as f64 / f,
        v[3] as f64 / f,
        v[4] as f64 / f,
        v[5] as f64 / f,
    );
}

#[cfg(not(feature = "diagnostics"))]
struct TableSplit;

#[cfg(not(feature = "diagnostics"))]
impl TableSplit {
    fn begin() -> Self {
        TableSplit
    }
    #[allow(dead_code)]
    fn lap(&mut self, _: usize) {}
    #[allow(dead_code)]
    fn count(_: usize) {}
}

/// FNV-1a over 64-bit words.
fn mix(h: &mut u64, x: u64) {
    *h ^= x;
    *h = h.wrapping_mul(0x0000_0100_0000_01b3);
}

impl Drop for State {
    fn drop(&mut self) {
        crate::descriptor::release_dynamic_all(&self.dynamic);
    }
}

/// `DILIH_RT_BARRIER=1`: UAV barriers around the title's ray-tracing builder and trace
/// dispatches only ([`State::dispatch`]); the narrow form of [`dispatch_barrier`].
fn rt_barrier() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_RT_BARRIER").is_some_and(|v| v == "1"))
}

/// `DILIH_DISPATCH_BARRIER` (a diagnostic; off): a UAV barrier before every compute dispatch
/// (`1`), only before one that follows another dispatch (`2`), or only before the first after a
/// draw (`3`) ([`State::dispatch`]).
/// `DILIH_BARRIER_MERGE=1`: the title's waits for every shader write left out where nothing
/// that can store was recorded since the last ([`State::wait_needed`]).
fn barrier_merge() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_BARRIER_MERGE").is_some_and(|v| v == "1"))
}

/// Since the start: the title's waits kept, and left out ([`State::wait_needed`]).
pub(crate) static WAITS_MERGED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `DILIH_QUIET_WAITS` (on by default; `=0` turns it off): a full wait (the one we add for a title barrier on
/// buffers, a pipeline sync, a barrier group) is left out when nothing that may write was
/// recorded in the same host list since the last full wait there; and the one we add for
/// buffers is folded into a wait on every resource that the same barrier call already holds.
///
/// Each full wait drains the card. The title waits after its compute passes, often twice or
/// three times with only bindings between, and its barrier calls name buffers beside a wait on
/// every resource. What counts as writing: dispatches, indirect executions, draws whose shaders
/// can store, copies, clears, resolves, query resolves, and work of ours put in the list. Draws
/// that write only render targets and depth do not count: their textures change state where
/// they are next used, and no full wait orders those. The first full wait in each host list is
/// always kept. With `DILIH_BARRIER_MERGE` on too, a wait either leaves out is left out.
pub(crate) fn quiet_waits() -> bool {
    // On by default (owner); =0 turns it off. Note: its "nothing written since the last wait" may
    // not see native RT's own structure builds (run AO4 showed race-like splotches with it on).
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_QUIET_WAITS").is_none_or(|v| v != "0"))
}

/// (`DILIH_QUIET_WAITS`) A key of [`HostList::first_use`]: true when the host list is new to us,
/// or was reset, since we last asked.
const QUIET_USE: usize = usize::MAX - 0x76;

/// (`DILIH_QUIET_WAITS`) Since the last frame line: full waits kept, left out as nothing wrote
/// since the last, and our waits for buffers folded into the title's wait on every resource in
/// the same call.
static QUIET: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the frame lines (`DILIH_QUIET_WAITS`).
pub(crate) fn quiet_waits_line(frames: f64) {
    if !quiet_waits() {
        return;
    }
    let [kept, quiet, folded] = std::array::from_fn(|i| QUIET[i].swap(0, Ordering::Relaxed) as f64 / frames.max(1.0));
    tracing::info!(
        "full waits per frame (DILIH_QUIET_WAITS): {kept:.0} kept, {quiet:.0} left out with nothing written since the last \
         in the list, {folded:.0} waits for buffers folded into a wait on every resource in the same barrier call"
    );
}

/// `DILIH_BVH_BARRIER=1`: a UAV barrier before each of the structure builder's dispatches and
/// before the dispatch after one ([`State::dispatch`]).
fn bvh_barrier() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_BVH_BARRIER").is_some_and(|v| v == "1"))
}

fn dispatch_barrier() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| std::env::var("DILIH_DISPATCH_BARRIER").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

impl State {
    /// (`DILIH_TABLES_EARLY`) The dynamic slots of a list the card has run, taken to be given back by the caller.
    pub(crate) fn take_dynamic(&mut self) -> Vec<(usize, u32, u32)> {
        std::mem::take(&mut self.dynamic)
    }

    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its tables were made in are given back, not kept
    /// until the title resets the list. A frame of the opening cutscene
    /// asks for 12,500 tables; held until the resets they ran the 131,072
    /// slots out, and up to 4,900 draws a frame went without their tables.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a list ran again after its descriptor tables were given back"));
        }
        crate::descriptor::release_dynamic_all(&self.dynamic);
        self.dynamic.clear();
        self.slab = slab::Slab::default();
        if crate::listreuse::on() {
            self.spare_readers();
        }
        self.fresh_tables.clear();
        self.entry_memo.clear();
        self.groups.clear();
        self.view_memo.clear();
        #[cfg(feature = "diagnostics")]
        self.fresh_contents.clear();
        self.recording = 0;
        self.root_srv_slots.clear();
        self.root_uav_slots.clear();
        self.tables_gone = true;
    }
}

/// An experiment on the title's scissor rectangles (`DILIH_SCISSOR_TEST=full`):
/// they are all widened to the whole target. The title's room at
/// the start of the prologue lost its walls in five runs of seven, and in
/// those runs the player's body and the world outside were cut by one
/// rectangle around the window (run 85, frame 2046): one run with this on
/// says whether the walls are drawn and cut away by such a rectangle, or
/// not drawn at all. Off by default: a rectangle the title sets is part of
/// its picture.
fn scissor_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_SCISSOR_TEST").as_deref() == Ok("full"))
}

/// An experiment on mesh draws (`DILIH_MESH_TEST`): 1 for `skip` (none
/// is issued), 2 for `scissor` (each runs its shaders but rasterises one
/// pixel), 0 otherwise. It tells a card hung by a mesh shader from one hung
/// by what the shader's triangles cover.
fn mesh_test() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("DILIH_MESH_TEST").as_deref() {
        Ok("skip") => 1,
        Ok("scissor") => 2,
        _ => 0,
    })
}

/// `DILIH_MESH_TEST=keep:<hex digits>[:<hex digits>]`: only the mesh
/// draws whose mesh shader's hash ends in one of the first digits (and
/// whose digit before it is one of the second, if given) are issued: a
/// search for the shaders that stop the card.
fn mesh_kept(pipeline: usize) -> bool {
    static KEEP: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let Some((last, before)) = KEEP.get_or_init(|| {
        let value = std::env::var("DILIH_MESH_TEST").ok()?;
        let mut parts = value.strip_prefix("keep:")?.split(':');
        Some((parts.next()?.to_owned(), parts.next().unwrap_or("").to_owned()))
    }) else {
        return true;
    };
    let Some(p) = crate::pipeline::host_pipeline(pipeline as This) else {
        return true;
    };
    let Some(at) = p.name.find("mesh ") else {
        return true;
    };
    let hash = p.name[at + 5..].as_bytes();
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}
/// Of [`take_dropped`]'s, those left out on purpose (the ray-tracing structure builder while it
/// is off, as with native DXR; shaders skipped by hash): the stats panel shows them apart.
pub(crate) fn take_skipped() -> u64 {
    SKIPPED.swap(0, Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree; with `DILIH_VIEW_EXTENT=0` it counts the views that were
/// read stale.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Of the passes, nanoseconds since the last frame line: looking at slots,
/// the spans and refreshes of their copies, the texture side.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Passes after which every buffer slot of the heap was looked at again.
const HEAP_ROUND: u64 = 16;

/// Whether the slots looked at again for no write are a part of them at
/// every pass, each slot at every sixteenth (`DILIH_HEAP_SPREAD=0`: all of
/// them at every sixteenth pass, as before).
///
/// All at once was some 115 ms on a thread that records the frame, every
/// sixteenth frame (72,000 slots; run record-1: 11 ms a pass in the lines
/// without such a pass, 22 in those of ten frames with one). A slot is
/// looked at as often as before.
fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

fn heap_parts() -> u64 {
    static PARTS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PARTS.get_or_init(|| {
        std::env::var("DILIH_HEAP_PARTS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n >= 1)
            .map(|n| n.min(u32::MAX as u64))
            .unwrap_or(HEAP_ROUND)
    })
}

/// The least milliseconds between two of the sweeps the pass over the
/// heap's views runs when it finds the card full (`heap_textures`):
/// `DILIH_FULL_SWEEP_MS`, 250 by default; 0 runs them at every such pass,
/// as before.
fn full_sweep_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| std::env::var("DILIH_FULL_SWEEP_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250))
}

/// When the pass last ran its full-card sweeps (`crate::host::now_ms`;
/// `u64::MAX`: never).
static FULL_SWEEP_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether the full-card sweeps run at `now`: never run yet, or `every` ms
/// or more after the last time (`every` 0: always). Of several threads
/// asking at once one gets it.
fn full_sweep_due(last: &AtomicU64, now: u64, every: u64) -> bool {
    if every == 0 {
        return true;
    }
    let was = last.load(Ordering::Relaxed);
    if was != u64::MAX && now < was.saturating_add(every) {
        return false;
    }
    last.compare_exchange(was, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

/// `DILIH_HEAP_WRITTEN_FIRST` (on unless `0`): with [`heap_spread`], a pass of
/// the heap's buffer views looks at the slots written since the last pass
/// first, oldest first, and fills what room [`pass_limit`] leaves with its part
/// of the others; only those it looks at forget their ranges.
///
/// Before, the part came first and the written slots after it, and what went
/// past the limit was put back sorted by slot number. The part of a heap of
/// 72,000 buffer views is some 4,500 slots, more than the limit (2,048; the
/// launcher's 4,096): the written slots then waited pass after pass (the
/// lowest numbers first), and the part's slots past the limit had forgotten
/// their ranges, so the buffers they show were not brought up to date for a
/// frame or more. A slot written that frame (the title writes views of each
/// frame's data) showed its old buffer, and a part's slot showed bytes the
/// title had since rewritten: parts of things drawn with them could come and
/// go from frame to frame (thought to be why a standing car's doors and boot
/// flickered). `=0`: as before.
fn written_first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HEAP_WRITTEN_FIRST").is_none_or(|v| v != "0"))
}

/// (`DILIH_HEAP_WRITTEN_FIRST`) Passes whose part of the heap's buffer views
/// did not fit in the room the written ones left, since the last line.
pub(crate) static HEAP_PART_CUT: AtomicU64 = AtomicU64::new(0);

fn changed_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        // (RT v2, `DILIH_RT_V2_HEAP_ALL=1`, off) Every slot written since the last pass is
        // looked at in this one (0: no cap). Capped, the slots past the cap wait for later
        // passes, behind the spread part's slots put off by `DILIH_HEAP_PASS_MAX`; while they
        // wait their host slots show the views they held before. The hit shading of the title's
        // rays picks the vertices and materials of whatever a ray hit, on screen or not, from
        // those slots; a raster draw only those of what it draws.
        if dilih_shader::emit::rt_native_set() && std::env::var_os("DILIH_RT_V2_HEAP_ALL").is_some_and(|v| v == "1") {
            tracing::info!("RT v2: every heap slot written since the last pass is looked at in the next (DILIH_RT_V2_HEAP_ALL=1; DILIH_HEAP_CHANGED_MAX stands aside)");
            return 0;
        }
        std::env::var("DILIH_HEAP_CHANGED_MAX")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(4096)
    })
}

/// (RT v2, `DILIH_RT_V2_HEAP_FAIR` with `DILIH_RT_V2=1`; on by default, `=0` turns it off;
/// only with `DILIH_HEAP_WRITTEN_FIRST=0`, as oldest first is fair already) When more slots
/// wait than a pass takes ([`changed_limit`]), a pass takes them from the one after the last the
/// pass before took, round the heap, not from the lowest number up. The waiting slots are kept in
/// order of their number, so while more than the cap were written every frame the same low
/// slots were taken each pass and the high ones never: their host slots kept the views they held
/// before for as long as that lasted. Hit shading picks from all of the heap.
fn heap_fair() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        dilih_shader::emit::rt_native_set() && std::env::var_os("DILIH_RT_V2_HEAP_FAIR").is_none_or(|v| v != "0")
    })
}

fn pass_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("DILIH_HEAP_PASS_MAX")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(2048)
    })
}

/// The host copy and range the buffer view of each of a heap's slots reads
/// ([`State::heap_buffers`]), by slot; and a bit for each slot that has one
/// ([`heap_ranges_set`]).
struct HeapRanges<T>(Vec<Option<(T, u64, u64)>>, Vec<u64>);

/// Whether a pass over the heap's buffer views goes through the slots that
/// have a range by their bits (`DILIH_HEAP_RANGES_SET=1`; off by default until
/// a run in the game has shown the picture: past every slot of the heap, as
/// before).
///
/// The ranges are kept by slot number, so the table is as long as the highest
/// slot with a buffer view (24 bytes a slot; the title's heap has 1,245,184
/// slots, 97,000 of them with a buffer view picked by index). Every pass went
/// past all of them for the spans of its copies (a part of "their copies' spans
/// and refreshes", 2.1 ms of a pass of 11 to 18 ms that a list's close and the
/// submissions that need it wait for; how much of it is the walk is not
/// measured), and once a second again for its line. The bits name the same
/// slots in the same order, 64 slots a word.
fn heap_ranges_set() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HEAP_RANGES_SET").is_some_and(|v| v == "1"))
}

/// Descriptor-derived references belong to the heap that produced them.
pub(crate) struct BufferSweep {
    passes: u64,
    ranges: HeapRanges<std::sync::Arc<crate::shadow::Shadow>>,
    // Last refresh frame and covered interval for throttled, unwatched copies.
    unwatched: std::collections::HashMap<u64, (u64, u64, u64)>,
    // Written slots a pass did not get to, for the next one.
    pending: Vec<u32>,
    // (`heap_fair`) The last slot a capped pass took of `pending`: the next starts past it.
    cursor: u32,
    // (`DILIH_HEAP_PENDING_BITS`) Which slots are in `pending`.
    in_pending: pending_bits::Bits,
}

impl Default for BufferSweep {
    fn default() -> Self {
        Self {
            passes: 0,
            ranges: HeapRanges::new(),
            unwatched: Default::default(),
            pending: Vec::new(),
            cursor: 0,
            in_pending: Default::default(),
        }
    }
}

impl<T> HeapRanges<T> {
    const fn new() -> Self {
        HeapRanges(Vec::new(), Vec::new())
    }

    fn clear(&mut self) {
        self.0.clear();
        self.1.clear();
    }

    /// Notes whether `slot` has a range.
    fn mark(bits: &mut Vec<u64>, slot: usize, there: bool) {
        let (word, bit) = (slot / 64, 1u64 << (slot % 64));
        if there {
            if word >= bits.len() {
                bits.resize(word + 1, 0);
            }
            bits[word] |= bit;
        } else if let Some(w) = bits.get_mut(word) {
            *w &= !bit;
        }
    }

    fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let slot = slot as usize;
        if range.is_none() && slot >= self.0.len() {
            return;
        }
        if slot >= self.0.len() {
            self.0.resize_with(slot + 1, || None);
        }
        Self::mark(&mut self.1, slot, range.is_some());
        self.0[slot] = range;
    }

    /// Forgets the slots of one of `parts` parts
    /// (`HostHeap::buffer_slots_of`).
    fn forget_part(&mut self, part: u32, parts: u32) {
        for slot in (part as usize..self.0.len()).step_by(parts.max(1) as usize) {
            self.0[slot] = None;
            Self::mark(&mut self.1, slot, false);
        }
    }

    fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.0.iter().flatten()
    }

    /// Calls `f` with every range, in the slots' order ([`HeapRanges::ranges`]'s):
    /// `by_bits`, through the slots that have one only ([`heap_ranges_set`]).
    fn each(&self, by_bits: bool, mut f: impl FnMut(&(T, u64, u64))) {
        if !by_bits {
            return self.ranges().for_each(f);
        }
        for (w, &word) in self.1.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let slot = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if let Some(Some(range)) = self.0.get(slot) {
                    f(range);
                }
            }
        }
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    /// Round by round every slot is looked at again once, whatever was
    /// written between, and what a slot holds is what was found last.
    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges::new();
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.0[slot as usize].is_none(), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    /// Through the bits the ranges come as past every slot: the same ones in
    /// the same order, whatever was set, forgotten and cleared before.
    #[test]
    fn the_bits_name_the_slots_that_have_a_range() {
        let mut ranges = HeapRanges::new();
        let mut seed = 5u64;
        let mut next = |below: u32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as u32) % below
        };
        let mut most = 0;
        for round in 0..4000u32 {
            match next(24) {
                0 => {
                    let part = next(16);
                    ranges.forget_part(part, 16);
                }
                1 if round % 1000 == 999 => ranges.clear(),
                2..=7 => {
                    let slot = next(5000);
                    ranges.set(slot, None);
                }
                _ => {
                    let slot = next(5000);
                    ranges.set(slot, Some((round, u64::from(slot), u64::from(slot) + 8)));
                }
            }
            if round % 40 == 0 {
                let (mut past_all, mut by_bits) = (Vec::new(), Vec::new());
                ranges.each(false, |r| past_all.push(*r));
                ranges.each(true, |r| by_bits.push(*r));
                assert_eq!(past_all, by_bits, "round {round}");
                assert_eq!(past_all.len(), ranges.ranges().count());
                most = most.max(by_bits.len());
            }
        }
        assert!(most > 100, "the table held ranges ({most} at most)");
        // A slot never set past the table's end is not there, by either way.
        ranges.clear();
        ranges.set(70_000, None);
        ranges.set(3, Some((0, 1, 2)));
        ranges.set(130, Some((0, 5, 6)));
        ranges.set(3, None);
        let mut by_bits = Vec::new();
        ranges.each(true, |r| by_bits.push(*r));
        assert_eq!(by_bits, [(0, 5, 6)]);
    }

    /// The spans of 4,400 copies from the ranges of 72,000 slots, as a pass
    /// makes them, by slot and from the table they were in. Run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges::new());
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

/// Textures brought up to date for shaders that pick them by index
/// ([`State::heap_textures`]), the bytes of their memory, and the slots
/// still waiting.
pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
/// Passes that made no texture because the card had no room
/// (`crate::resource::room`), for the memory line.
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);

/// Frames after a whole upload of a texture picked by index at which its
/// memory is looked at again, each counted from the look before.
const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

/// Looks at uploaded textures picked by index that found the memory as it
/// was, and that found it changed (uploaded again), since the start.
pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Uploads of textures already on the card made while it had no room for
/// new ones, since the start.
pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a pass over the textures picked by index on a full card holds
/// back the slots that need a new host copy (`DILIH_FULL_CARD_PASS=0`:
/// no, as before: they stay due, each pass looks at the same ones again
/// and stops at the 257th). Held back, such a slot is looked at again
/// after about four seconds or as soon as the card has room, and the pass
/// goes on to the slots behind it: the ones whose host copy exists and
/// only wants bringing up to date, and the ones whose memory went (letting
/// their host copies go is what makes room). What is uploaded while the
/// card has room is the same either way.
fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

/// Whether a texture that has its host copy is still brought up to date
/// while the card has no room for new ones (`DILIH_REUPLOAD_WHEN_FULL=0`:
/// no).
fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

/// Whether textures picked by index are looked at again after their upload
/// (`DILIH_HEAP_RECHECK=0`: no).
fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HEAP_RECHECK").is_none_or(|v| v != "0"))
}
/// Times a placed texture's slot was passed over because its memory is not
/// mapped.
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);
/// Slots the pass found up to date already: their texture is uploaded by
/// the draws that read it through a table (it has a staging buffer).
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
/// The queue of textures picked by index at the last pass
/// (`TextureQueue::census`): slots in it, due, waiting for their memory,
/// uploaded in part, and the frames the oldest due one has waited.
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Since the start: looks at a slot uploaded in part that found no more of
/// its memory mapped; uploads of textures not all mapped; and of those,
/// the ones whose first page was not there (asked by the first page alone,
/// as before, they counted as not there at all).
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// (#75) Passes over the textures picked by index since the last line that stopped at their
/// budget of bytes or time with slots still due, and that found no room on the card.
pub(crate) static HEAP_PASS_SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// Of [`DROPPED`]: left out on purpose ([`take_skipped`]), since the last line.
static SKIPPED: AtomicU64 = AtomicU64::new(0);
/// (#75) Of [`DROPPED`]: those whose host pipeline was still being made, since the last line.
pub(crate) static DROPPED_MAKING: AtomicU64 = AtomicU64::new(0);
/// (#75) Of [`DROPPED_MAKING`]: the compute dispatches (the skinning passes are compute: one
/// dropped leaves its characters unposed).
pub(crate) static DROPPED_MAKING_DISPATCHES: AtomicU64 = AtomicU64::new(0);
/// (#109) Of [`DROPPED`], not being made, by `pipeline::drop_kind`, since the last line.
pub(crate) static DROPPED_BY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// (#93) Root UAVs at an address bound as a null view, so the shader's writes go nowhere and the
/// dispatch still runs (not in [`DROPPED`]): [no host copy there (each bind), host copy shaders
/// can't write (each lookup)], since the last line.
pub(crate) static ROOT_UAV_NULL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// (#93, `DILIH_ROOT_UAV_RETRY=1`, off by default) A root UAV bound null is not kept for the rest
/// of the list: the next bind of that address looks for its host copy again and binds it once made.
fn root_uav_retry() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_ROOT_UAV_RETRY").is_ok_and(|v| v.trim() == "1"))
}

/// Counts a draw or dispatch of `pipeline` not run on the host.
fn note_dropped(pipeline: usize, dispatch: bool) {
    DROPPED.fetch_add(1, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    if crate::pipeline::is_skipped(pipeline as This) {
        SKIPPED.fetch_add(1, Ordering::Relaxed);
    }
    let making = crate::pipeline::being_made(pipeline as This);
    crate::cullwatch::dropped(crate::pipeline::cull_role(pipeline as This), making);
    if making {
        DROPPED_MAKING.fetch_add(1, Ordering::Relaxed);
        if dispatch {
            DROPPED_MAKING_DISPATCHES.fetch_add(1, Ordering::Relaxed);
        }
    } else {
        DROPPED_BY[crate::pipeline::drop_kind(pipeline as This)].fetch_add(1, Ordering::Relaxed);
    }
}

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// What a render target or depth view of the host is made from: the host
/// texture, and [`crate::descriptor::RtvRecord::key`].
type TargetKey = (usize, (usize, [u32; 7]));

/// The host address of a root view: its buffer's host copy, or for a
/// constant buffer not 256-byte aligned there (the console needs 16) a
/// copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end), other views as all that is left of their
/// buffer. (They were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
/// streams of a cutscene frame reach further, and what lay past the first
/// megabyte was never brought up to date - meshes without bodies, exploded
/// triangles. `DILIH_ROOT_VIEW_MB` sets a limit again.)
fn root_view(list: &HostList, address: u64, srv: bool) -> Option<u64> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("DILIH_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    // (`DILIH_STREAM_BOUND`: a shader resource view up to the next texture.)
    let shadow = if srv { crate::streambound::find(address)? } else { crate::shadow::find(address, 1)? };
    let len = shadow
        .left(address)
        .min(if srv { limit } else { 1 << 16 });
    let gpu = shadow.gpu(address);
    if srv || gpu % 256 == 0 {
        #[cfg(feature = "diagnostics")]
        crate::host::refresh_kind(0);
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        crate::book::root(gpu, len);
        return Some(gpu);
    }
    list.fill_scratch(address as *const u8, len)
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

// (`crate::meshfall`) Mesh draws on a card without mesh shaders.
mod meshfall;

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

/// The pass over the buffer views of `heap` that shaders pick by index
/// ([`State::heap_buffers`]): their host slots are made, and the host copies
/// they show are to be refreshed.
fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> Vec<crate::host::aside::Refresh> {
    let started = std::time::Instant::now();
    // Per host heap: the host copy and range each slot's buffer view
    // reads, kept from pass to pass. Only the slots written since the
    // last pass are looked at again (83,000 slots a pass otherwise, 0.1 s
    // at best); all of them every 16 passes, because a view of a
    // released resource goes stale without a write, and a slot written
    // before its memory had a host copy is only made then.
    let mut kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
    let spread = heap_spread();
    let parts = heap_parts();
    let changed = host.buffer_changes();
    let first = written_first();
    let changed = if spread {
        let BufferSweep { pending, cursor, in_pending, .. } = &mut *kept;
        if first {
            // Oldest first: what earlier passes did not get to, then this
            // pass's writes that are not among them.
            pending_bits::extend(in_pending, pending, changed);
        } else {
            in_pending.forget();
            pending.extend(changed);
            pending.sort_unstable();
            pending.dedup();
        }
        let limit = changed_limit();
        let take = if limit == 0 { pending.len() } else { pending.len().min(limit) };
        if take < pending.len() && !first && heap_fair() {
            // From the slot after the last one taken, round the heap (only
            // with `pending` in slot order; oldest first is fair already).
            let from = pending.partition_point(|&k| k <= *cursor);
            pending.rotate_left(from);
            let taken: Vec<u32> = pending.drain(..take).collect();
            *cursor = taken.last().copied().unwrap_or(0);
            taken
        } else {
            let taken: Vec<u32> = pending.drain(..take).collect();
            in_pending.taken(&taken);
            taken
        }
    } else {
        changed
    };
    let BufferSweep { passes, ranges, unwatched, pending, in_pending, .. } = &mut *kept;
    let all = !spread && (*passes == 0 || *passes % parts == 0);
    let slots = if all {
        ranges.clear();
        host.buffer_slots()
    } else if spread && first {
        // (`DILIH_HEAP_WRITTEN_FIRST`) The written ones first, then as much
        // of this pass's part of the others as the limit leaves room for;
        // only the slots looked at now forget their ranges.
        let (part, parts_u32) = ((*passes % parts) as u32, parts as u32);
        let limit = pass_limit();
        let mut slots = changed;
        if limit > 0 && slots.len() > limit {
            let later = slots.split_off(limit);
            in_pending.put_back(&later);
            let rest = std::mem::take(pending);
            pending.extend(later);
            pending.extend(rest);
        }
        let room = if limit == 0 { usize::MAX } else { limit - slots.len() };
        let mut others = host.buffer_slots_of(part, parts_u32);
        if others.len() > room {
            // A part bigger than the room: another stretch of it each round,
            // the rest keeping the ranges they had until their turn.
            let start = ((*passes / parts) as usize).wrapping_mul(room.max(1)) % others.len();
            others.rotate_left(start);
            others.truncate(room);
            HEAP_PART_CUT.fetch_add(1, Ordering::Relaxed);
        }
        for &slot in &others {
            ranges.set(slot, None);
        }
        slots.extend(others);
        slots
    } else if spread {
        // The written ones, and this pass's part of the others.
        let (part, parts_u32) = ((*passes % parts) as u32, parts as u32);
        ranges.forget_part(part, parts_u32);
        let mut slots = host.buffer_slots_of(part, parts_u32);
        slots.extend(changed);
        let limit = pass_limit();
        if limit > 0 && slots.len() > limit {
            let deferred = slots.split_off(limit);
            pending.extend(deferred);
            pending.sort_unstable();
            pending.dedup();
        }
        slots
    } else {
        changed
    };
    *passes += 1;
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    /// The title's heap, for the threads that look.
    struct Shared<'a>(&'a crate::descriptor::Heap);
    // SAFETY: a heap is free-threaded (its methods are called by any thread of
    // the title's), and it lives until all of them have looked.
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    // What a slot of the title's shows: its copy and range, and whether it is
    // an unordered view.
    let look = |index: u32| {
        // A draw's table's: the draw brings what it reads up to date.
        if host.copied_tabled(index, frame) {
            return None;
        }
        let view = host.mirror(index, heap.handle(index)?, true)?;
        // The copy the slot shows (`buffer_copy`), not the one the
        // view's range alone would find.
        let (shadow, address, len) = crate::descriptor::host::buffer_copy(&view)?;
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        Some(((shadow, address, address + len), written))
    };
    // Some slots at a time, on several threads.
    const AT_A_TIME: usize = 256;
    let parts: Vec<&[u32]> = slots.chunks(AT_A_TIME).collect();
    let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
    crate::land::each_view(false, parts.len(), &|n| {
        let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(index))).collect();
        // (After each piece while the device lives: a cheap query.)
        if alive
            && let Some(why) = crate::descriptor::host::device_removed()
            && !GONE.swap(true, Ordering::Relaxed)
        {
            let last: Vec<String> = parts[n]
                .iter()
                .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                .map(|s| s.chars().take(200).collect())
                .collect();
            tracing::error!(why, "the host device went while buffer views of the heap were made; perhaps one of: {last:#?}");
            crate::host::log_removal_context();
        }
        let _ = found[n].set(looked);
    });
    for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
        let range = shows.map(|(range, written)| {
            if written {
                unordered.push(range.clone());
            }
            range
        });
        ranges.set(index, range);
    }
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    // Per host copy, the span its picked views cover.
    let mut spans: crate::host::ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
    let mut views = 0u32;
    ranges.each(heap_ranges_set(), |(shadow, from, to)| {
        views += 1;
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let span = spans.entry(key).or_insert_with(|| (shadow.clone(), *from, *to));
        span.1 = span.1.min(*from);
        span.2 = span.2.max(*to);
    });
    let bytes: u64 = spans.values().map(|s| s.2 - s.1).sum();
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in run 11, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // cost some 30 ms a frame this way then. (#139) No more: in every run
    // since the "unwatched copies per frame" line came (AO1-AO12 among
    // them) no copy was refreshed whole: what the line below calls
    // `unwatched_mb` (174 MB in all of them) is title memory in place or
    // on the tiled image, whose refresh copies nothing (`copied_whole_mb`
    // says what is not). Raising this saves nothing there and only risks
    // stale bytes.
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("DILIH_UNWATCHED_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    });
    let mut found = Vec::with_capacity(spans.len());
    let mut next_unwatched = std::collections::HashMap::new();
    for (shadow, from, to) in spans.values() {
        if every > 1 && shadow.unwatched() {
            let id = shadow.id();
            if let Some(&(last, low, high)) = unwatched.get(&id)
                && frame >= last && frame - last < every && low <= *from && *to <= high
            {
                next_unwatched.insert(id, (last, low, high));
                continue;
            }
            next_unwatched.insert(id, (frame, *from, *to));
        }
        found.push((shadow.clone(), *from, (*to).min(*from + shadow.left(*from))));
    }
    *unwatched = next_unwatched;
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    // The first pass and every growth of the set by half.
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies = spans.len(),
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    // Once a second (#86: frame time grows over a session): what the pass
    // asks to refresh, to tell in a run whether that grows. Watched copies
    // copy only what was written of it at submission (`Shadow::update`),
    // unwatched ones all of it; `covered_mb` is what the views themselves
    // cover of the spans (the rest lies between them).
    static SECOND: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    let last = SECOND.load(Ordering::Relaxed);
    if now >= last + 1000 && SECOND.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let asked: u64 = found.iter().map(|r| r.2 - r.1).sum();
        let whole: u64 = found.iter().filter(|r| r.0.unwatched()).map(|r| r.2 - r.1).sum();
        // (#139) Of those, what a refresh really copies whole: not in place, not on the tiled image.
        let copied_whole: u64 =
            found.iter().filter(|r| r.0.unwatched() && !r.0.in_place() && !r.0.tiled()).map(|r| r.2 - r.1).sum();
        let kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
        let mut views: Vec<(usize, u64, u64)> = Vec::new();
        kept.ranges.each(heap_ranges_set(), |(s, a, e)| views.push((std::sync::Arc::as_ptr(s) as usize, *a, *e)));
        drop(kept);
        let (slots, copies, refreshes, ms) = (slots.len(), spans.len(), found.len(), started.elapsed().as_millis());
        // What the views cover takes them in order: a sort of 97,000 of them (milliseconds, not
        // measured) where the line is logged, and the pass's list (at its close) and the
        // submissions that need the pass wait for it once a second. With
        // `DILIH_HEAP_LINE_AFTER=1` (off by default until a run has tested it) the line is
        // written behind the pass, on the thread that does the passes; its `ms` then does not
        // count the sort.
        let mut line = move || {
            tracing::info!(
                frame,
                slots,
                views = views.len(),
                copies,
                mb = bytes >> 20,
                covered_mb = covered(&mut views) >> 20,
                refreshes,
                refreshed_mb = asked >> 20,
                unwatched_mb = whole >> 20,
                copied_whole_mb = copied_whole >> 20,
                ms,
                "buffer views of the heap this second: what the frame's pass asks to refresh"
            );
        };
        static AFTER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *AFTER.get_or_init(|| std::env::var_os("DILIH_HEAP_LINE_AFTER").is_some_and(|v| v == "1")) {
            // (Work of that thread is done one after the other: this pass's is handed over first.)
            let _ = crate::host::aside::begin(move || {
                line();
                Vec::new()
            });
        } else {
            line();
        }
    }
    found
}

/// The bytes that `(copy, from, to)` ranges cover, each byte once.
fn covered(ranges: &mut [(usize, u64, u64)]) -> u64 {
    ranges.sort_unstable();
    let mut sum = 0;
    let mut at: Option<(usize, u64, u64)> = None;
    for &(copy, from, to) in ranges.iter() {
        match &mut at {
            Some((c, _, end)) if *c == copy && from <= *end => *end = (*end).max(to),
            _ => {
                if let Some((_, a, e)) = at {
                    sum += e - a;
                }
                at = Some((copy, from, to));
            }
        }
    }
    sum + at.map_or(0, |(_, a, e)| e - a)
}

#[cfg(test)]
mod covered_tests {
    /// Overlaps count once, gaps not at all, and copies apart.
    #[test]
    fn overlaps_once_gaps_not() {
        let mut ranges = [(2, 0, 10), (1, 50, 60), (1, 0, 10), (1, 5, 20), (1, 20, 30), (2, 5, 8)];
        assert_eq!(super::covered(&mut ranges), 30 + 10 + 10);
        assert_eq!(super::covered(&mut []), 0);
    }
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        // (`DILIH_LIST_REUSE`, live: read here, between recordings.)
        if crate::listreuse::on() {
            self.reset_kept();
        } else {
            *self = State::default();
        }
        self.pipeline = pipeline as usize;
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        self.topology = topology;
        self.topology_set = true;
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "console topology drawn as a triangle list");
                4
            }
            t => t,
        };
        // (`DILIH_IA_FILTER=1`) Left out where the host list has this one.
        if !self.ia.topology_changed(host) {
            return;
        }
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        set(self.roots(compute), slot, Root::View(address));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Words::new(crate::list::thin::direct::on())));
        }
        if let Root::Constants(c) = &mut roots[s] {
            c.write(offset as usize, values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        if crate::loadmeter::on() {
            for v in views {
                crate::loadmeter::view(v.address, u64::from(v.size), crate::loadmeter::ViewKind::Vertex);
            }
        }
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            *slot = VertexView::default();
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        if let Some(v) = view
            && crate::loadmeter::on()
        {
            crate::loadmeter::view(v.address, u64::from(v.size), crate::loadmeter::ViewKind::Index);
        }
        self.index = view.copied().unwrap_or_default();
    }

    /// Render targets and depth, set on the host list at once, unless it has
    /// the same ones already: the title sets the same targets again and
    /// again, each time a host view per target and a call of the driver
    /// (25,662 times in a frame of another fork). `DILIH_BIND_CACHE=0`
    /// sets them every time.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        let Some(host) = crate::host::host() else {
            return;
        };
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.targets.clear();
        let mut views = Vec::with_capacity(handles.len());
        let mut keys = Vec::with_capacity(handles.len());
        // The formats of the host views, for the draws' pipelines.
        let mut formats = [0u32; 9];
        // The title's resources by colour slot (DLSS Ray Reconstruction's G-buffer).
        let mut slots = [0usize; 8];
        for &h in handles {
            let Some(record) = crate::descriptor::rtv_record(h) else {
                once!(
                    handle = format_args!("{h:#x}"),
                    "render target without a recorded view"
                );
                continue;
            };
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    if views.len() < 8 {
                        formats[views.len()] = desc.Format.0 as u32;
                    }
                    views.push((None, Some(desc)));
                    keys.push((0, record.key()));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            if views.len() < 8 {
                formats[views.len()] = bound_format(texture, record.desc().map(|d| d.Format));
                slots[views.len()] = record.resource as usize;
            }
            views.push((Some(texture), record.desc()));
            keys.push((texture.as_raw() as usize, record.key()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = crate::descriptor::dsv_record(depth).and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            formats[8] = bound_format(texture, record.depth_desc().map(|d| d.Format));
            if crate::resource::depth_and_unordered(record.resource) {
                crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, record))
        });
        if depth != 0 && dsv.is_none() {
            crate::resource::SHADOW_PATHS[0].fetch_add(1, Ordering::Relaxed);
        }
        self.target_formats = formats;
        crate::streamline::rr::targets_bound(&formats, &slots);
        let now = (keys, dsv.as_ref().map(|(texture, record)| (texture.as_raw() as usize, record.key())));
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CACHE.get_or_init(|| std::env::var("DILIH_BIND_CACHE").map_or(true, |v| v != "0"))
            && self.host_targets.as_ref() == Some(&now)
        {
            return;
        }
        self.host_targets = Some(now);
        let rtvs: Vec<_> = views.iter().map(|(texture, desc)| host.rtv(*texture, desc.as_ref())).collect();
        let dsv = dsv.map(|(texture, record)| host.dsv(texture, record.depth_desc().as_ref()));
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        vrs_apply(list, &formats);
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        if let Some(v) = viewports.first() {
            crate::letterbox::viewport(v.TopLeftX, v.TopLeftY, v.Width, v.Height);
        }
        #[cfg(feature = "diagnostics")]
        if let Some(v) = viewports.first() {
            crate::host::spans::viewport(v.Width as u32, v.Height as u32);
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        if scissor_test() {
            // The experiment: every rectangle the title sets is widened to
            // the largest target there is, so nothing is cut by one. What
            // the listing shows (`op_text`) stays the title's own.
            let full = RECT {
                left: 0,
                top: 0,
                right: 16384,
                bottom: 16384,
            };
            crate::draw::scissors(list, &vec![full; rects.len()]);
            return;
        }
        crate::draw::scissors(list, rects);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        self.blend = factor.copied();
        crate::draw::blend_factor(list, factor);
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        self.stencil = Some(reference);
        crate::draw::stencil_ref(list, reference);
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        self.depth_bounds = Some([min, max]);
        crate::draw::depth_bounds(list, min, max);
    }

    /// (`DILIH_SAMPLE_MASK`) `OMSetSampleMaskX(mask)`: the mask later draws are made under
    /// ([`State::pixel_mask`]). Nothing goes onto the host list: a draw picks its pipeline by it.
    pub(crate) fn set_sample_mask(&mut self, mask: u64) {
        self.sample_mask = (mask != u64::MAX).then_some(mask);
    }

    /// The pixels of each 2x2 quad the sample mask keeps, as the masked pixel shaders read them
    /// (`dilih_shader::emit::USER_PIXEL_MASK`): bit `i` is sample 0 of pixel `i` (16 mask bits a
    /// pixel). `None` when it keeps all four.
    fn pixel_mask(&self) -> Option<u32> {
        let mask = self.sample_mask?;
        let pixels = (0..4).fold(0, |m, i| m | (((mask >> (16 * i)) & 1) as u32) << i);
        (pixels != 0xf).then_some(pixels)
    }

    /// [`State::replay`] at a cut at a wait for a memory value (`crate::list::cut`): the part
    /// after it begins. (`DILIH_CUT_TABLES=1`) The tables made before the cut are made again:
    /// their constant views show the earlier host list's upload memory, which is used again
    /// once that part has run, maybe before this part runs (it waits for a value).
    pub(crate) fn replay_cut(&mut self, list: &HostList) {
        cut_tables::cut(self);
        self.replay(list);
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by the next
    /// draw (what they were last given is forgotten here: `DILIH_BIND_FILTER`,
    /// `DILIH_IA_FILTER`). The dynamic descriptor slots and the tables made in
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list is reset.
    /// shortcut: the render target views are made again from the handles'
    /// descriptors as they are now, not as they were when the title set
    /// the targets (a descriptor rewritten in between names another view).
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.given = [Vec::new(), Vec::new()];
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        // (`DILIH_IA_FILTER`) Another host list, or this one's state set anew.
        self.ia.forget();
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        self.host_targets = None;
        if self.targets_set {
            let handles = std::mem::take(&mut self.target_handles);
            self.set_targets(list, &handles, self.depth_handle);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table outside the bound heaps"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`dilih_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use dilih_shader::emit::{USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS};
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == dilih_shader::emit::USER_PIXEL_MASK {
            return self.pixel_mask().unwrap_or(0xf);
        }
        // All of every group, unless the dispatch says otherwise. The groups as the host
        // numbers them, unless a wide dispatch says otherwise (`wide_dispatch`).
        if kind == dilih_shader::emit::USER_DISPATCH_THREADS_X || kind == dilih_shader::emit::USER_WIDE_GROUPS_X {
            return 0;
        }
        // (#127, `DILIH_DXR_SPLICE`) The title addresses of the frame's two big top levels the
        // host has its own of (low, high; the first's, then the second's).
        if kind == dilih_shader::emit::USER_DXR_BASES {
            let ((a, a_host), (b, _)) = crate::dxr_frame::pair();
            // Dword 4: a top level is bound (the slots' fallback is the builder's last).
            if dword == 4 {
                return u32::from(a_host != 0 || crate::dxr_build::published() != 0);
            }
            // Dwords 5, 6: the third's (the near field).
            let at = match dword {
                0 | 1 => a,
                2 | 3 => b,
                _ => crate::dxr_frame::third().0,
            };
            return if matches!(dword, 0 | 2 | 5) { at as u32 } else { (at >> 32) as u32 };
        }
        // The structures are empty: never built.
        if kind == dilih_shader::emit::USER_BVH_EMPTY {
            let empty = !crate::pipeline::builder_runs();
            if empty {
                PROBE_EMPTY.fetch_add(1, Ordering::Relaxed);
            }
            return u32::from(empty);
        }
        // The program's place in the counts.
        if kind == dilih_shader::emit::USER_NAN_SLOT {
            #[cfg(feature = "diagnostics")]
            return crate::nanmeter::slot(self.pipeline, || crate::pipeline::label(self.pipeline as This));
            #[cfg(not(feature = "diagnostics"))]
            return 0;
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            // The view begins on 16 bytes of the copy the address finds
            // (`root_uav`, `root_srv_table`).
            // shortcut: found again here, not taken from the list's slot.
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::find(address, 1).map_or(0, |s| {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    ((s.gpu(address) - base) & 15) as u32
                }),
                _ => 0,
            };
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "a shader reads a host value this build does not know");
            return 0;
        }
        let address = self.view_address(compute, slot, dword);
        if address == 0 {
            // The first few say what lies there instead.
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                let view = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                    _ => None,
                };
                tracing::warn!(slot, dword, ?view, "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// The title address the view at dword `dword` of the table in root
    /// slot `slot` starts at, 0 without one.
    fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// (RT v2) The console structure a lifted ray query's table view names, as the host's top
    /// levels are keyed: [`State::view_address`], or, when no top level was made for that
    /// address, the location the structure's view holds
    /// ([`crate::descriptor::host::structure_location`]; a view of placed memory reads as a
    /// buffer there). On by default; `DILIH_RT_V2_TLAS_LOCATION=0` turns it off (the view's
    /// address alone).
    fn structure_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let address = self.view_address(compute, slot, dword);
        if !*ON.get_or_init(|| std::env::var_os("DILIH_RT_V2_TLAS_LOCATION").is_none_or(|v| v != "0"))
            || crate::hwrt::tlas_known(address)
        {
            return address;
        }
        let location = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::structure_location(&view)),
            _ => None,
        };
        match location {
            Some(at) if at != address && crate::hwrt::tlas_known(at) => {
                once!(
                    view_address = format_args!("{address:#x}"),
                    location = format_args!("{at:#x}"),
                    "RT v2: a ray query's structure found by the location its view holds, not by the view's address (DILIH_RT_V2_TLAS_LOCATION)"
                );
                at
            }
            _ => address,
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages made ready of the root views the list has set and of
    /// the views whose addresses it takes (`t`: the ray-tracing structures
    /// it walks).
    fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let (mut addresses, mut constants) = (Vec::new(), Vec::new());
        // (What it may write: its root views of unordered access.)
        let written: Vec<u64> = t
            .used
            .iter()
            .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor)
            .filter_map(|u| match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(&Root::View(address)) => Some(address),
                _ => None,
            })
            .collect();
        for root in self.roots_ref(compute) {
            match root {
                // (Of a program that only walks structures, the structures'
                // views below: its root views are constants and tables.)
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        for u in &t.host.user_data {
            if u.root == RootType::Other(dilih_shader::emit::USER_VIEW_ADDRESS) {
                addresses.push(self.view_address(compute, u.slot, u.dword));
            }
        }
        crate::memory::ready(list, heap, &addresses, &written, &constants, use_, t.threads)
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    /// As [`State::prepare_for_once`], with a depth plane used before its pass
    /// given its twin's contents first (`DILIH_PLANE_NOW`), and logged.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        // (`DILIH_CULL_LINE`) A draw of the culling chain (the pyramid's downsample), and what it draws into.
        let role = crate::pipeline::cull_role(self.pipeline as This);
        let _cull = crate::cullwatch::recorded(role);
        if role == crate::cullwatch::Role::Pyramid
            && let Some(&target) = self.targets.iter().find(|&&t| t != 0)
        {
            crate::cullwatch::texture_used(target as This, true);
        }
        #[cfg(feature = "diagnostics")]
        if crate::resource::e5_meter() {
            for (i, &t) in self.targets.iter().enumerate() {
                if crate::resource::e5_stand_in(t as This) {
                    crate::resource::e5_draw(&crate::pipeline::label(self.pipeline as This), i);
                }
            }
        }
        let done = self.prepare_for_once(list, indexed, mesh);
        if done && self.planes_due(list) {
            return self.prepare_for_once(list, indexed, mesh);
        }
        done
    }

    /// After a bind: depth planes this draw or dispatch uses before their
    /// pass. Logged (the first 30, with the pipeline); with
    /// `DILIH_PLANE_NOW=1` the pass is recorded now and the title's state set
    /// again: true then, and the caller binds anew.
    fn planes_due(&mut self, list: &HostList) -> bool {
        let late = list.take_plane_late();
        if late.is_empty() {
            return false;
        }
        crate::host::PLANE_LATE[0].fetch_add(late.len() as u64, Ordering::Relaxed);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 30 {
            #[cfg(feature = "diagnostics")]
            let pipeline = crate::pipeline::label(self.pipeline as This);
            #[cfg(not(feature = "diagnostics"))]
            let pipeline = "";
            for (depth, _) in &late {
                // SAFETY: a live texture.
                let d = unsafe { depth.texture.GetDesc() };
                tracing::warn!(
                    %pipeline,
                    depth = format_args!("{}x{}x{} format {}", d.Width, d.Height, d.DepthOrArraySize, d.Format.0),
                    now = crate::host::plane_now(),
                    "a depth plane used before the pass that gives it its twin's contents (DILIH_PLANE_NOW=1: the pass before this use)"
                );
            }
        }
        if !crate::host::plane_now() {
            return false;
        }
        list.planes_now(&late);
        crate::host::PLANE_LATE[1].fetch_add(late.len() as u64, Ordering::Relaxed);
        self.replay(list);
        true
    }

    fn prepare_for_once(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        // (`DILIH_SAMPLE_MASK=1`) Under a sample mask: the pipeline whose pixel shader discards
        // the pixels it leaves out, once made (the plain one meanwhile).
        let masked = if self.sample_mask.is_some() && crate::pipeline::sample_mask_on() && self.pixel_mask().is_some() {
            crate::pipeline::host_pipeline_masked(self.pipeline as This, &self.target_formats)
        } else {
            None
        };
        let Some(p) = masked.or_else(|| crate::pipeline::host_pipeline_for(self.pipeline as This, &self.target_formats)) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("a rectangle pipeline drawn with another topology");
        }
        if !self.bind(list, p, false) {
            return false;
        }
        let l = &list.list;
        #[cfg(feature = "diagnostics")]
        let step = LayerStep::begin(list, "vertex and index buffers brought up to date");
        // Vertex buffers the input layout reads.
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
        let mut count = 0;
        for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
            if p.slots & 1 << slot == 0 {
                continue;
            }
            count = slot + 1;
            if v.address == 0 || v.size == 0 {
                continue;
            }
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                continue;
            };
            #[cfg(feature = "diagnostics")]
            crate::host::refresh_kind(1);
            shadow.refresh(list, v.address, u64::from(v.size));
            *view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                StrideInBytes: v.stride,
            };
        }
        // (`DILIH_IA_FILTER=1`) Left out where the list holds exactly these views. Without the
        // switch the call is made with every draw, as before, and nothing is compared.
        if count > 0
            && self.ia.vertex_changed_of(views[..count].iter().map(|v| (v.BufferLocation, v.SizeInBytes, v.StrideInBytes)))
        {
            // SAFETY: an open list; the views name live host buffers.
            unsafe { l.IASetVertexBuffers(0, Some(&views[..count])) };
        }
        if indexed {
            let v = self.index;
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                return false;
            };
            #[cfg(feature = "diagnostics")]
            crate::host::refresh_kind(2);
            shadow.refresh(list, v.address, u64::from(v.size));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                Format: DXGI_FORMAT(v.format as i32),
            };
            // (`DILIH_IA_FILTER=1`) Left out where the list holds this view.
            if self.ia.index_changed((view.BufferLocation, view.SizeInBytes, view.Format.0)) {
                // SAFETY: an open list; the view names a live host buffer.
                unsafe { l.IASetIndexBuffer(Some(&view)) };
            }
        }
        #[cfg(feature = "diagnostics")]
        drop(step);
        #[cfg(feature = "diagnostics")]
        let step = LayerStep::begin(list, "render targets and depth moved to their states (twins)");
        const RENDER_TARGET: u32 = 0x4;
        for &t in &self.targets {
            crate::list::ensure_state(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(self.depth as This, false, true);
            // A view that writes neither plane keeps the texture readable:
            // the depth read state, together with the shader read states
            // if this draw's shaders read the same texture (the write state
            // put it out of the state those views need, and a move to it
            // and back for every such draw).
            let state = if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            };
            crate::list::ensure_state(list, self.depth as This, state);
        }
        #[cfg(feature = "diagnostics")]
        drop(step);
        true
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    /// (`DILIH_BIND_FILTER`) Whether root parameter `param` holds `value`
    /// on the host list; noted as what it holds if not (the caller sets it).
    fn same_root(&mut self, compute: bool, param: u32, value: GivenRoot) -> bool {
        if !bind_filter() {
            if bind_same() == 2 {
                let roots = &mut self.given[usize::from(compute)];
                let p = param as usize;
                if roots.len() <= p {
                    roots.resize(p + 1, GivenRoot::None);
                }
                if roots[p] != value {
                    roots[p] = value;
                    ROOT_DIFFS.set(ROOT_DIFFS.get() + 1);
                }
            }
            return false;
        }
        let roots = &mut self.given[usize::from(compute)];
        let p = param as usize;
        if roots.len() <= p {
            roots.resize(p + 1, GivenRoot::None);
        }
        let same = roots[p] == value;
        if !same {
            roots[p] = value;
        }
        filtered(same);
        same
    }

    /// [`State::same_root`] for root constants given whole.
    fn same_words(&mut self, compute: bool, param: u32, values: &[u32]) -> bool {
        if !bind_filter() {
            if bind_same() == 2 {
                let roots = &mut self.given[usize::from(compute)];
                let p = param as usize;
                if roots.len() <= p {
                    roots.resize(p + 1, GivenRoot::None);
                }
                if !matches!(&roots[p], GivenRoot::Words(w) if w.as_slice() == values) {
                    roots[p] = GivenRoot::Words(values.to_vec());
                    ROOT_DIFFS.set(ROOT_DIFFS.get() + 1);
                }
            }
            return false;
        }
        let roots = &mut self.given[usize::from(compute)];
        let p = param as usize;
        if roots.len() <= p {
            roots.resize(p + 1, GivenRoot::None);
        }
        let same = matches!(&roots[p], GivenRoot::Words(w) if w.as_slice() == values);
        if !same {
            match &mut roots[p] {
                GivenRoot::Words(w) => {
                    w.clear();
                    w.extend_from_slice(values);
                }
                r => *r = GivenRoot::Words(values.to_vec()),
            }
        }
        filtered(same);
        same
    }

    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        // (Coder W, diagnostics) Where a bind's time goes (`crate::copystep::BindSplit`).
        #[cfg(feature = "diagnostics")]
        let mut split = crate::copystep::BindSplit::begin();
        // Textures picked by index, before anything asks for them.
        #[cfg(feature = "diagnostics")]
        let step = LayerStep::begin(list, "early textures (picked by index)");
        self.early_textures(list, p, compute);
        camera_log::bound(self, compute);
        #[cfg(feature = "diagnostics")]
        split.part(0);
        #[cfg(feature = "diagnostics")]
        drop(step);
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
        }
        // The same bind as the last one, with nothing changed in the
        // list since: nothing to record.
        let same = bind_same();
        if same == 0 {
            self.last_bind = None;
        }
        let key = if same != 0 { self.bind_key(list, p, compute) } else { None };
        if let Some(k) = key {
            same_count(0);
            if let Some((last, tested)) = self.last_bind
                && last == k
            {
                same_count(1);
                if same == 1 {
                    TESTED_DEPTH.set(tested);
                    STORES.set(true);
                    list.twins_written();
                    #[cfg(feature = "diagnostics")]
                    split.part(6);
                    return true;
                }
                // Verify: the whole bind, and what it changed.
                let (copies, dynamic) = (list.deferred_steps(), self.slab.takes);
                ROOT_DIFFS.set(0);
                #[cfg(feature = "diagnostics")]
                let done = self.bind_rest(list, p, compute, &mut split);
                #[cfg(not(feature = "diagnostics"))]
                let done = self.bind_rest(list, p, compute);
                if list.epoch() != k.epoch {
                    same_count(2);
                }
                if list.deferred_steps() != copies {
                    same_count(3);
                }
                if self.slab.takes != dynamic {
                    same_count(4);
                }
                if ROOT_DIFFS.get() != 0 {
                    same_count(5);
                }
                self.remember_bind(list, p, compute, done);
                return done;
            }
        } else if same != 0 {
            same_count(0);
            same_count(6);
        }
        #[cfg(feature = "diagnostics")]
        let done = self.bind_rest(list, p, compute, &mut split);
        #[cfg(not(feature = "diagnostics"))]
        let done = self.bind_rest(list, p, compute);
        if same != 0 {
            self.remember_bind(list, p, compute, done);
        }
        done
    }

    /// After a whole bind: its key as the list is now (the bind's own changes
    /// included), and its tested-depth answer.
    fn remember_bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool, done: bool) {
        self.last_bind = if done { self.bind_key(list, p, compute).map(|k| (k, TESTED_DEPTH.get())) } else { None };
    }

    /// The key of a bind of `p`, if its work depends on nothing beyond it:
    /// not for programs that read title memory by address, pick views or
    /// buffers from the heap by a computed index, move 16-bit halves, store
    /// through views they pick, feed the stand-in for the indirect light, or
    /// are the structure builder's; nor when the host list does not hold
    /// this pipeline, root signature and heaps.
    fn bind_key(&self, list: &HostList, p: &HostPipeline, compute: bool) -> Option<BindKey> {
        use dilih_shader::emit::{SLOT_DXR_MAP, SLOT_DXR_MAP_B, SLOT_DXR_NODES, SLOT_DXR_TLAS, SLOT_DXR_TLAS_B, SLOT_DXR_TLAS_C, SLOT_DXR_TRIS, SLOT_MEMORY, SLOT_STRIDES, SLOT_TABLE_STRIDES, SLOT_WALK};
        if crate::pipeline::is_builder(self.pipeline as This) || crate::ambient::on() {
            return None;
        }
        if self.host_pipeline != p.pso.as_raw() as usize
            || self.host_roots[usize::from(compute)] != p.root.as_raw() as usize
            || !self.host_heaps_set
            || self.host_heaps != self.heaps
        {
            return None;
        }
        let mut descriptors = 0xcbf2_9ce4_8422_2325u64;
        for stage in &p.stages {
            let t = stage.translated();
            let h = &t.host;
            if h.root_srvs.iter().any(|&s| s == SLOT_MEMORY || s == SLOT_STRIDES || s == SLOT_TABLE_STRIDES || s == SLOT_DXR_TLAS || s == SLOT_DXR_TRIS || s == SLOT_DXR_TLAS_B || s == SLOT_DXR_TLAS_C || s == SLOT_DXR_NODES || s == SLOT_DXR_MAP || s == SLOT_DXR_MAP_B)
                || h.root_uavs.contains(&SLOT_WALK)
                || !h.ray_queries.tlas_srvs.is_empty()
                || !h.half_views.is_empty()
                || !h.root_indexed_views.is_empty()
                || stage.shader.ambient.is_some()
                || stage.shader.masked
                || (t.stores && crate::picked::on())
            {
                return None;
            }
            for group in &t.tables.groups {
                if !group.indexed.is_empty() {
                    return None;
                }
                let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(group.slot)) else {
                    mix(&mut descriptors, 0);
                    continue;
                };
                mix(&mut descriptors, table);
                for k in 0..=u64::from(group.max_dword / 8) {
                    let at = table + k * 32;
                    // SAFETY: a descriptor slot in title memory, as `tables` reads it.
                    let words = unsafe { (at as *const [u64; 4]).read_unaligned() };
                    words.iter().for_each(|&w| mix(&mut descriptors, w));
                }
            }
        }
        let mut roots = 0xcbf2_9ce4_8422_2325u64;
        for r in self.roots_ref(compute) {
            match r {
                Root::None => mix(&mut roots, 1),
                Root::Table(a) => {
                    mix(&mut roots, 2);
                    mix(&mut roots, *a);
                }
                Root::Constants(v) => {
                    mix(&mut roots, 3);
                    mix(&mut roots, v.len() as u64);
                    v.iter().for_each(|&w| mix(&mut roots, u64::from(w)));
                }
                Root::View(a) => {
                    mix(&mut roots, 4);
                    mix(&mut roots, *a);
                }
            }
        }
        Some(BindKey {
            epoch: list.epoch(),
            pso: p.pso.as_raw() as usize,
            compute,
            heaps: self.heaps,
            depth: self.depth,
            depth_state: self.depth_state,
            roots,
            descriptors,
        })
    }

    /// The rest of [`State::bind`]: heaps, depth, root signature, pipeline,
    /// and per stage the root arguments, tables and views.
    fn bind_rest(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        compute: bool,
        #[cfg(feature = "diagnostics")] split: &mut crate::copystep::BindSplit,
    ) -> bool {
        let l = &list.list;
        // A list without a view heap: one of the title's for the views the
        // host itself puts into heap slots.
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!("a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them, with both a view heap and a sampler heap bound.
        if !self.host_heaps_set || self.host_heaps != self.heaps {
            let mut view_heap: Option<ID3D12DescriptorHeap> = None;
            let mut sampler_heap: Option<ID3D12DescriptorHeap> = None;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let title_heap = crate::descriptor::heap(h as This);
                if let Some(host_heap) = title_heap.host() {
                    if title_heap.samplers() {
                        sampler_heap = Some(host_heap.heap.clone());
                    } else {
                        view_heap = Some(host_heap.heap.clone());
                    }
                }
            }
            if view_heap.is_none() {
                view_heap = crate::host::host().and_then(|h| h.fallback_view_heap().cloned());
            }
            if sampler_heap.is_none() {
                sampler_heap = crate::host::host().and_then(|h| h.fallback_sampler_heap().cloned());
            }
            let mut heaps: Vec<Option<ID3D12DescriptorHeap>> = Vec::with_capacity(2);
            if let Some(h) = view_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if let Some(h) = sampler_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if !heaps.is_empty() {
                // SAFETY: an open list and shader-visible heaps.
                unsafe { l.SetDescriptorHeaps(&heaps) };
            }
            self.host_heaps = self.heaps;
            self.host_heaps_set = true;
            self.host_roots = [0; 2];
        }
        // The depth target a draw only tests, for the views of it that the
        // draw's shaders read (`readable`).
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            0
        };
        TESTED_DEPTH.set((tested, false));
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // (`DILIH_BIND_FILTER`) The host list's root arguments of this kind are gone.
            self.given[usize::from(compute)].clear();
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
        }
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        #[cfg(feature = "diagnostics")]
        split.part(1);
        if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(&p.pso) };
            self.host_pipeline = p.pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            list.bind_pipeline(&p.name, &p.pso, &p.root);
        }
        self.views_untold = false;
        for stage in &p.stages {
            let t = stage.translated();
            STORES.set(t.stores);
            // The table places this stage moves 16-bit halves through.
            HALF_PLACES.with_borrow_mut(|h| {
                h.clear();
                h.extend_from_slice(&t.host.half_views);
            });
            if !t.host.half_views.is_empty() {
                note_half_views(&p.name, &stage.shader.hash, &t.host.half_views);
            }
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            #[cfg(feature = "diagnostics")]
            split.part(2);
            // Timed by its parts (`readable`): the rest of it is in the gaps.
            let made = self.tables(list, &t.tables, compute);
            #[cfg(feature = "diagnostics")]
            split.part(3);
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!("a draw whose descriptor table found no free slots is dropped");
                return false;
            }
            if stage.shader.ambient.is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            // Title memory by address: what the shader finds it by.
            let memory = if t.host.root_srvs.contains(&dilih_shader::emit::SLOT_MEMORY) {
                // Only through a store by address: what it stores through
                // views is declared with them.
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    if let Some(b) = &mut self.batch {
                        b.anywhere = true;
                    }
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                #[cfg(feature = "diagnostics")]
                let step = LayerStep::begin(list, "title memory by address made ready");
                let ready = self.memory_ready(list, t, compute, use_);
                #[cfg(feature = "diagnostics")]
                drop(step);
                let Some(ready) = ready else {
                    once!("a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                // (A root signature holds 64 dwords.)
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                for u in &t.host.user_data {
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let fresh = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match fresh {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                #[cfg(feature = "diagnostics")]
                {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                }
                if !self.same_words(compute, param, values) {
                    // SAFETY: an open list; `values` covers the parameter.
                    unsafe {
                        if compute {
                            l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                        } else {
                            l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                        }
                    }
                }
            }
            #[cfg(feature = "diagnostics")]
            split.part(4);
            #[cfg(feature = "diagnostics")]
            let step = LayerStep::begin(list, "root views (buffers brought up to date)");
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    // (#127, `DILIH_DXR_SPLICE`) Ours: the host's last finished top level, for a
                    // spliced traversal's ray query (0 before the first: every ray misses).
                    if srv
                        && (slot == dilih_shader::emit::SLOT_DXR_TLAS
                            || slot == dilih_shader::emit::SLOT_DXR_TLAS_B
                            || slot == dilih_shader::emit::SLOT_DXR_TLAS_C)
                    {
                        // The frame's biggest title top level's (B: its second's, C: its third's,
                        // else the biggest's again), else the builder's last.
                        let ((_, a), (_, b)) = crate::dxr_frame::pair();
                        let (_, c) = crate::dxr_frame::third();
                        let at = match (slot, a) {
                            (s, _) if s == dilih_shader::emit::SLOT_DXR_TLAS_B && b != 0 => b,
                            (s, _) if s == dilih_shader::emit::SLOT_DXR_TLAS_C && c != 0 => c,
                            (_, 0) => crate::dxr_build::published(),
                            (_, a) => a,
                        };
                        crate::dxr::spliced_bind(at != 0);
                        if !self.same_root(compute, param, GivenRoot::View(1, at)) {
                            // SAFETY: an open list; the top level outlives the title's frames in
                            // flight (the builder's grace).
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, at);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, at);
                                }
                            }
                        }
                        continue;
                    }
                    // A lifted ray query's structure: the host's build of the console structure
                    // whose address is in the buffer descriptor the title's table holds there (an
                    // empty structure until it is built: every ray misses).
                    if srv
                        && (dilih_shader::emit::SLOT_HW_TLAS_FIRST..=dilih_shader::emit::SLOT_HW_TLAS_LAST).contains(&slot)
                    {
                        let console_va = t
                            .host
                            .ray_queries
                            .tlas_srvs
                            .iter()
                            .find(|&&(s, _, _)| s == slot)
                            .map_or(0, |&(_, table, dword)| self.structure_address(compute, table, dword));
                        crate::rtmiss::note_bind(p, console_va);
                        // (`DILIH_RT_OFF_*`, live) The program's group of effects switched off:
                        // the empty structure, every ray misses.
                        let gpu = if crate::rtmiss::misses(p) {
                            crate::hwrt::empty_tlas_gpu_va(list)
                        } else {
                            crate::hwrt::tlas_gpu_va(list, console_va)
                        };
                        if gpu == 0 {
                            once!(slot, "a lifted ray query without native ray tracing on: the dispatch is dropped");
                            return false;
                        }
                        // (`tlas_gpu_va` keeps the host structure on the list.)
                        if !self.same_root(compute, param, GivenRoot::View(1, gpu)) {
                            // SAFETY: an open list; the structure is kept on the list.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            }
                        }
                        continue;
                    }
                    // (`DILIH_HW_RT_REAL_VERTS`) A lifted query's instance records (with its structure's
                    // slot) and the vertex store, for its hits' real vertices.
                    if srv
                        && let Some(at) = crate::hwrt::real_verts_view(list, slot, crate::rtmiss::misses(p), |tlas_slot| {
                            t.host
                                .ray_queries
                                .tlas_srvs
                                .iter()
                                .find(|&&(s, _, _)| s == tlas_slot)
                                .map_or(0, |&(_, table, dword)| self.structure_address(compute, table, dword))
                        })
                    {
                        if !self.same_root(compute, param, GivenRoot::View(1, at)) {
                            // SAFETY: an open list; the buffer is kept on it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, at);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, at);
                                }
                            }
                        }
                        continue;
                    }
                    // (#127, hit identity) Ours: the host bottom levels' triangles (0 before any), their
                    // title nodes, and the frame's maps from instance index to the title's leaf node.
                    let ours = match slot {
                        s if s == dilih_shader::emit::SLOT_DXR_TRIS => Some(crate::dxr_build::tris_at()),
                        s if s == dilih_shader::emit::SLOT_DXR_NODES => Some(crate::dxr_build::nodes_at()),
                        s if s == dilih_shader::emit::SLOT_DXR_MAP => Some(crate::dxr_leaves::map_at(false)),
                        s if s == dilih_shader::emit::SLOT_DXR_MAP_B => Some(crate::dxr_leaves::map_at(true)),
                        _ => None,
                    };
                    if srv && let Some(at) = ours {
                        // (A map before ours is made: the small zeroed buffer, every node 0.)
                        let at = if at == 0 { crate::dxr_build::tris_at() } else { at };
                        if !self.same_root(compute, param, GivenRoot::View(1, at)) {
                            // SAFETY: an open list; the buffer lives as long as the builder.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, at);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, at);
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == dilih_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            if !self.same_root(compute, param, GivenRoot::View(1, m.directory)) {
                                unsafe {
                                    if compute {
                                        l.SetComputeRootShaderResourceView(param, m.directory);
                                    } else {
                                        l.SetGraphicsRootShaderResourceView(param, m.directory);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == dilih_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader picks buffers from a view heap that is not set"),
                        }
                        continue;
                    }
                    if srv && slot == dilih_shader::emit::SLOT_TABLE_STRIDES {
                        // Ours: the shader inspects typed view kinds for its
                        // descriptor tables only (already mirrored by `tables`),
                        // so bind the strides buffer without sweeping the heap.
                        // (`DILIH_PLACED_OFFSET`) Every shader that reads a table's buffer
                        // has it then: found once for the list's heaps, given when it changes.
                        let placed = crate::descriptor::host::placed_offset::words_kept();
                        let gpu = match self.placed_strides {
                            Some((heaps, gpu)) if placed && heaps == self.heaps => Some(gpu),
                            _ => {
                                let gpu = self.heap_strides(list);
                                self.placed_strides = gpu.filter(|_| placed).map(|gpu| (self.heaps, gpu));
                                gpu
                            }
                        };
                        match gpu {
                            Some(gpu) if placed && self.same_root(compute, param, GivenRoot::View(1, gpu)) => {}
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            None => once!("a shader inspects table view kinds without a view heap set"),
                        }
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "a shader reads a root view the title did not set");
                        // A table left unset is undefined: a null view.
                        if tabled && !self.root_srv_table(list, None, param, compute, false) {
                            return false;
                        }
                        continue;
                    };
                    // The shader adds the bytes a raw view begins early by.
                    let biased = srv
                        && t.host.user_data.iter().any(|u| {
                            u.slot == slot
                                && u.root == RootType::Other(dilih_shader::emit::USER_VIEW_BIAS)
                        });
                    if tabled {
                        if !self.root_srv_table(list, Some(address), param, compute, biased) {
                            return false;
                        }
                        continue;
                    }
                    let Some(mut gpu) = self.root_view_memo(list, address, srv) else {
                        continue;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            dilih_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                        ));
                    }
                    if self.same_root(compute, param, GivenRoot::View(u8::from(srv), gpu)) {
                        continue;
                    }
                    // SAFETY: an open list; the address is in live memory.
                    unsafe {
                        match (compute, srv) {
                            (false, false) => l.SetGraphicsRootConstantBufferView(param, gpu),
                            (false, true) => l.SetGraphicsRootShaderResourceView(param, gpu),
                            (true, false) => l.SetComputeRootConstantBufferView(param, gpu),
                            (true, true) => l.SetComputeRootShaderResourceView(param, gpu),
                        }
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                // Ours: where NaNs are counted.
                #[cfg(feature = "diagnostics")]
                if slot == dilih_shader::emit::SLOT_NAN {
                    if let Some(at) = crate::nanmeter::address() {
                        // SAFETY: an open list; the buffer lives as long as the process.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, at);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, at);
                            }
                        }
                    }
                    continue;
                }
                // Ours: where node tests are counted.
                #[cfg(feature = "diagnostics")]
                if slot == dilih_shader::emit::SLOT_WALK {
                    if let Some(at) = crate::host::walk::address() {
                        // SAFETY: an open list; the buffer lives as long as the process.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, at);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, at);
                            }
                        }
                    }
                    continue;
                }
                if slot == dilih_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, m.faults);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, m.faults);
                            }
                        }
                        // (`DILIH_BIND_FILTER`) Set outside the record.
                        if let Some(g) = self.given[usize::from(compute)].get_mut(param as usize) {
                            *g = GivenRoot::None;
                        }
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, "a shader writes through a root view the title did not set");
                        None
                    }
                };
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
            }
            #[cfg(feature = "diagnostics")]
            drop(step);
            #[cfg(feature = "diagnostics")]
            split.part(5);
        }
        // Depth textures it writes through unordered access: their colour
        // twins hold what they lack from here on.
        list.twins_written();
        #[cfg(feature = "diagnostics")]
        split.part(6);
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes), or as a root descriptor with
    /// `DILIH_ROOT_SRV_DIRECT=1` (the dispatch is dropped then if there
    /// is nothing to bind). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer
    /// (`DILIH_ROOT_UAV_MB` sets a limit for all three).
    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: bool,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("DILIH_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            // SAFETY: a live buffer.
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!("a root UAV of a buffer whose host copy shaders cannot write");
                ROOT_UAV_NULL[1].fetch_add(1, Ordering::Relaxed);
                return None;
            }
            Some(s)
        };
        #[cfg(feature = "diagnostics")]
        let pipeline = self.pipeline;
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a).min(limit);
            #[cfg(feature = "diagnostics")]
            crate::host::refresh_kind(3);
            s.refresh(list, a, len);
            if writes {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(a, len, pipeline);
                s.shader_writes(list, a, len);
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!("a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            // From the 16 bytes below: the shader adds the rest.
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let gpu = base + ((s.gpu(a) - base) & !15);
            // (`DILIH_BIND_FILTER`) A root UAV the host list already holds is
            // not given again (its refresh above is done all the same).
            if self.same_root(compute, param, GivenRoot::View(2, gpu)) {
                return true;
            }
            // SAFETY: an open list; the address is in a live buffer.
            unsafe {
                if compute {
                    list.list.SetComputeRootUnorderedAccessView(param, gpu);
                } else {
                    list.list.SetGraphicsRootUnorderedAccessView(param, gpu);
                }
            }
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = self.slab.take(
                    slab::dynamic_slab(),
                    key.0,
                    1,
                    |k| host.dynamic(k),
                    |k| {
                        host.dynamic(k).or_else(|| crate::host::tables_early::slots(|| host.dynamic(k)))
                    },
                    &mut self.dynamic,
                ) else {
                    return false;
                };
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`dilih_shader::emit::USER_VIEW_BIAS`). (An address
                    // not on 16 bytes got a null view at first: the
                    // builder's counters are at such addresses.)
                    let bias = offset & 15;
                    host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                }
                // shortcut: under the retry each null bind takes its own slot, fine for an A/B;
                // reuse the slot if the switch becomes the default.
                if shadow.is_some() || address.is_none() || !root_uav_retry() {
                    self.root_uav_slots
                        .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                }
                (index, shadow)
            }
        };
        if address.is_some() && shadow.is_none() {
            ROOT_UAV_NULL[0].fetch_add(1, Ordering::Relaxed);
        }
        if let Some((a, s)) = &shadow
            && !self.root_ready_memo(list, (*a, 3 + u8::from(writes)), |_| ready(*a, s))
        {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        if self.same_root(compute, param, GivenRoot::Table(handle.ptr)) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// Binds a root SRV as a one-view table
    /// ([`crate::pipeline::host::bounded_root_srvs`]): a raw view of the
    /// title buffer's host copy from `address` to the copy's end, or a null
    /// view (no address, no host copy, or an address not on 16 bytes). One
    /// dynamic slot per address per list, given back with the list's
    /// others. False if no slot could be had or no view heap is bound.
    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
    ) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        // A view that begins early is another view than one that does not
        // (title addresses stay below bit 63).
        let key = (
            std::ptr::from_ref(heap) as usize,
            address.unwrap_or(0) | u64::from(biased) << 63,
        );
        let (index, shadow) = match self.root_srv_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| crate::streambound::find(a).map(|s| (a, s)));
                let Some(index) = self.slab.take(
                    slab::dynamic_slab(),
                    key.0,
                    1,
                    |k| host.dynamic(k),
                    |k| {
                        host.dynamic(k).or_else(|| crate::host::tables_early::slots(|| host.dynamic(k)))
                    },
                    &mut self.dynamic,
                ) else {
                    return false;
                };
                self.root_srv_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                match &shadow {
                    Some((a, s)) => {
                        // SAFETY: a live buffer.
                        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                        let offset = s.gpu(*a) - base;
                        if biased {
                            // From the 16 bytes below; the shader adds the
                            // rest (`dilih_shader::emit::USER_VIEW_BIAS`).
                            let bias = offset & 15;
                            host.raw_at(index, &s.buffer, offset - bias, s.left(*a) + bias);
                        } else if offset.is_multiple_of(16) {
                            host.raw_at(index, &s.buffer, offset, s.left(*a));
                        } else {
                            // Raw views start on 16 bytes; one from the
                            // aligned start would shift every read.
                            once!(
                                address = format_args!("{a:#x}"),
                                "a root SRV not on 16 bytes reads zeros"
                            );
                            host.null_raw_at(index);
                        }
                    }
                    None => host.null_raw_at(index),
                }
                (index, shadow)
            }
        };
        // As for root descriptors (`root_view`): all that is left of the
        // buffer is brought up to date. The first 1 MiB only left what lay
        // past it stale (most mesh vertex streams reach further).
        #[cfg(feature = "diagnostics")]
        crate::host::refresh_kind(4);
        if let Some((a, s)) = &shadow
            && !self.root_ready_memo(list, (*a, 2), |list| s.refresh(list, *a, s.left(*a)))
        {
            s.refresh(list, *a, s.left(*a));
        }
        let handle = host.gpu_handle(index);
        if self.same_root(compute, param, GivenRoot::Table(handle.ptr)) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Stride buffers have aligned GPU addresses. Tag the list key so it
        // is distinct from aligned guest resource pointers.
        if !list.first_use(gpu as usize | 1) {
            return Some(gpu);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // (`DILIH_PICKED_ALIAS`) Textures picked by index in the memory of a
        // texture the host writes: copied from it, once a frame, before this
        // list's draws pick them (`crate::texture::PICKED_ALIASES`).
        if crate::texture::picked_alias_on() {
            // (`DILIH_PSO_PROF`) The frame's copies are a run of their own in the
            // profile, not the pipeline's whose draw happened to find them due.
            let mut marked = false;
            crate::texture::picked_aliases_due(crate::frame::current(), |resource| {
                if crate::resource::alias_of(resource).is_none() {
                    return false;
                }
                if !marked {
                    marked = true;
                    list.prof_ours(crate::texture::direct::RUN);
                }
                readable(list, ResourceType::Srv, &View::Shader(resource as usize, None), 0);
                true
            });
            if marked {
                list.prof_back(crate::texture::direct::RUN);
            }
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame (2026-11-24, run 11).
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        let frame = crate::frame::current();
        // (`DILIH_THIN_HEAP_ORDER`) In the gate from before the frame's pass
        // is marked done until what it finds is handed over for the next
        // submission, on whichever thread does the pass (`crate::thinorder`).
        let ordered = crate::thinorder::heap_entry(frame, std::ptr::from_ref(list) as usize);
        // (AcqRel: a list that finds the pass done finds its entry too, `crate::thinframes`.)
        if host.buffer_frame.swap(frame, Ordering::AcqRel) == frame {
            list.note_heap_pass(false, frame);
            return Some(gpu);
        }
        list.note_heap_pass(true, frame);
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(move || {
                let found = crate::descriptor::with_heap(at, |heap| {
                    // The list retains the original stride buffer. A newly
                    // allocated heap at the same CPU address has another one.
                    heap.host().filter(|h| h.strides_gpu() == Some(gpu)).map(|h| heap_buffer_pass(heap, h, frame))
                })
                    .flatten()
                    .unwrap_or_default();
                if let Some(entry) = ordered {
                    crate::thinorder::hand_refreshes(entry, &found);
                }
                found
            });
        } else {
            let found = heap_buffer_pass(heap, host, frame);
            if let Some(entry) = ordered {
                crate::thinorder::hand_refreshes(entry, &found);
            }
            for (shadow, from, to) in found {
                #[cfg(feature = "diagnostics")]
                crate::host::refresh_kind(5);
                shadow.refresh(list, from, to - from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        // (`DILIH_HEAP_TEXTURES_ASIDE`) Asked of the thread beside the lists,
        // and this list goes on; it takes on a few of the slots handed back.
        if !texaside::beside(list, heap, host, texaside::HANDED_MS) {
            let _ = self.heap_textures(list, heap, host, None);
        }
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(gpu)
    }

    /// The GPU address of the bound view heap's stride/kind table without
    /// running the bindless heap buffer/texture sweep (for shaders that only
    /// inspect descriptors already mirrored via their descriptor tables).
    fn heap_strides(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Tag bit 1 (distinct from `heap_buffers`'s `| 1` and aligned guest pointers).
        if list.first_use(gpu as usize | 2)
            && let Some(buffer) = host.strides_buffer()
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// Ensures textures claimed by background copy-queue uploads
    /// (`DILIH_UPLOAD_AHEAD=1`) or deferred behind the `neutral()` gray
    /// stand-in (`DILIH_SHOW_AFTER=1` / `shows_other`) have finished
    /// uploading and flipped to their real descriptors before a one-shot
    /// decoration bake draw samples them.
    fn flush_for_bake(
        &self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) {
        static RESCUED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        let drained = crate::texture::ahead::drain();
        let mut settled = false;
        let mut flipped = 0usize;
        for _ in 0..4 {
            let need_settle = host.needs_gpu_settle_for_bake();
            if need_settle {
                settled = true;
                crate::host::settle_for_fence();
            }
            flipped += host.texture_views_remade();
            flipped += host.texture_slots_flip();
            if !need_settle || !host.needs_gpu_settle_for_bake() {
                break;
            }
        }
        let pending = host.take_pending_list_flips();
        let mut promoted = 0usize;
        if !pending.is_empty() {
            let this_list = (std::ptr::from_ref(list) as usize, list.epoch());
            let sampled = UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            };
            for item in pending {
                let (origin, index, handle, key) = (item.origin, item.index(), item.handle(), item.key());
                if !host.slot_still_at(handle, key) {
                    continue;
                }
                let Some(view) = crate::descriptor::view(handle) else {
                    continue;
                };
                if let View::Placed(_, resource, desc) = &view {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                    if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                        host.restore_pending_list_flip(item);
                        continue;
                    }
                }
                if sync.is_some() || origin != this_list {
                    let placed = crate::descriptor::host::placed_texture(&view);
                    if let Some(&View::Shader(resource, _)) = placed.as_ref().or(Some(&view)) {
                        let resource = resource as This;
                        let texture = crate::resource::host_resource(resource);
                        let title_fills = texture.is_some_and(crate::texture::title_written);
                        let first = match (&placed, &view) {
                            (Some(_), View::Placed(_, _, desc)) => crate::resource::first_mip(desc),
                            _ => 0,
                        };
                        if let (Some(sync), Some(copy)) = (sync.as_deref_mut(), crate::resource::host_copy(resource)) {
                            sync.keep.push(copy);
                        }
                        // (C3, `DILIH_BAKE_DELTA=1`) The real cause of the bake
                        // uploads (run-119: 6,584 a 5 s, 2.5 GB, only 46 of a clean
                        // staging): with a synchronous bake every slot waiting to
                        // be shown after its list ran was read again and uploaded
                        // whole into the bake's list, its staging made anew, without
                        // the `unchanged` look. Now a texture whose host copy holds
                        // exactly what its memory holds now (`unchanged`: the whole
                        // memory digested, set only once the upload's list was
                        // submitted) is not, once submitted work has been settled
                        // (that upload has then run on the card before the bake).
                        let held_already = sync.is_some()
                            && title_fills
                            && crate::texture::bake_delta_on()
                            && !crate::texture::ahead::there(resource)
                            && crate::texture::unchanged(resource, first);
                        if held_already {
                            if !settled {
                                settled = true;
                                crate::host::settle_for_fence();
                            }
                            crate::texture::BAKE_SKIPPED[2].fetch_add(1, Ordering::Relaxed);
                        }
                        if title_fills
                            && !held_already
                            && !crate::texture::ahead::there(resource)
                            && (sync.is_some() || !crate::texture::unchanged(resource, first))
                        {
                            let was_staged = crate::texture::is_staged(resource);
                            let _ = crate::residency::take_staging_deferred();
                            readable(list, sampled.kind, &view, 0);
                            let failed = crate::residency::take_staging_deferred() || crate::residency::upload_refused();
                            if !was_staged {
                                crate::texture::unstage(resource);
                            }
                            if failed {
                                host.restore_pending_list_flip(item);
                                continue;
                            }
                        }
                    }
                }
                if let Some(sync) = sync.as_deref_mut() {
                    sync.publish.push((index, handle, key));
                } else {
                    let _ = host.mirror(index, handle, true);
                }
                promoted += 1;
            }
        }
        if drained > 0 || settled || flipped > 0 || promoted > 0 {
            let n = RESCUED[0].fetch_add(1, Ordering::Relaxed) + 1;
            let all_drained = RESCUED[1].fetch_add(drained as u64, Ordering::Relaxed) + drained as u64;
            let all_flipped = RESCUED[2].fetch_add(flipped as u64, Ordering::Relaxed) + flipped as u64;
            let all_promoted = RESCUED[3].fetch_add(promoted as u64, Ordering::Relaxed) + promoted as u64;
            if n.is_power_of_two() {
                tracing::info!(
                    frame = crate::frame::current(),
                    flushes = n,
                    drained_ahead = all_drained,
                    flipped = all_flipped,
                    promoted_from_lists = all_promoted,
                    settled,
                    "flushed deferred texture stand-ins before decoration bake"
                );
            }
        }
    }

    /// The line of the bake pass just run (`crate::bakemap::end`): the
    /// draw's programs and its first target's size.
    fn bake_said(&self, p: &HostPipeline, frame: u64, page_write: bool) {
        let programs = p
            .stages
            .iter()
            .map(|s| s.shader.hash.get(..16).unwrap_or(s.shader.hash.as_str()))
            .collect::<Vec<_>>()
            .join("+");
        let target = self
            .targets
            .first()
            .and_then(|&t| crate::resource::texture_kind(t as This))
            .map(|(w, h, _)| (w, h));
        crate::bakemap::end(frame, &programs, target, page_write);
        // (`DILIH_BAKE_SOURCES`) And which slots were not all there.
        crate::bakesrc::end(frame);
    }

    /// Whether a graphics draw is a one-shot texture compositor / decoration
    /// bake whose bindless texture inputs must be flushed and up to date
    /// before recording the draw. Matches known bake pixel/geometry shaders
    /// and structurally detects depth-less 4+ MRT square atlas bakes
    /// (`>= 512x512`) so unseen NPC/head/clothing shader permutations never
    /// bake `neutral()` or `null` stand-ins into permanent ped textures.
    fn is_bake_draw(&self, p: &HostPipeline) -> bool {
        // (#59) The terrain virtual texture's page write bakes a page once.
        if crate::vtbake::bakes(
            p.stages.iter().map(|s| s.shader.page_write),
            crate::vtbake::on(),
        ) {
            return true;
        }
        // (with the mesh fallback the mesh stage is the pipeline's compute pipeline's)
        if p.title_stages().any(|s| {
            let h = s.shader.hash.as_str();
            BAKE_PIXEL_SHADERS.contains(&h) || BAKE_GEOMETRY_SHADERS.contains(&h)
        }) {
            return true;
        }
        self.depth == 0
            && self.targets.len() >= 4
            && self
                .targets
                .first()
                .and_then(|&t| crate::resource::texture_kind(t as This))
                .is_some_and(|(w, h, _)| w >= 512 && w == u64::from(h))
    }

    /// Runs the pass that uploads textures picked by index
    /// ([`State::heap_textures`]) where nothing has asked for it yet
    /// ([`early_budgets`]): once a frame for a few milliseconds, at the
    /// frame's first draw with a view heap set, and with a larger budget
    /// of its own before every draw whose pixel shader is one of the
    /// title's bake programs. For decoration bakes, uploads run synchronously
    /// on a dedicated internal command list and descriptors are published only
    /// after the GPU copy finishes so concurrent `DILIH_THIN=1` lists can
    /// never submit a bake draw ahead of its texture uploads.
    fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        // (#59) Terrain virtual-texture page writes, counted whatever the switches.
        let page_write = !compute && p.stages.iter().any(|s| s.shader.page_write);
        if page_write {
            let due = HEAP_TEXTURES_QUEUE[1].load(Ordering::Relaxed);
            if crate::vtbake::drawn(due) == 1 {
                // What it draws into: whether the decoration bake's shape
                // (four or more square targets, no depth) caught it already.
                let target = self
                    .targets
                    .first()
                    .and_then(|&t| crate::resource::texture_kind(t as This));
                tracing::info!(
                    frame = crate::frame::current(),
                    targets = self.targets.len(),
                    depth = self.depth != 0,
                    ?target,
                    due,
                    vt_bake = crate::vtbake::on(),
                    "the first terrain virtual-texture page write (PS_VirtualTextureWrite): textures picked by index due now"
                );
            }
        }
        let _said = PageWriteSaid(page_write, HEAP_TEXTURES.load(Ordering::Relaxed));
        let (early_ms, bake_ms) = early_budgets();
        if compute || (early_ms == 0 && bake_ms == 0) {
            return;
        }
        let is_bake = bake_ms > 0 && self.is_bake_draw(p);
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        // The milliseconds this frame's bake draws have taken so far: a
        // frame has several, and together they get `bake_ms`.
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        let first = FRAME.swap(frame, Ordering::Relaxed) != frame;
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
        }
        // (`DILIH_BAKE_TRACE`) One frame every few seconds: the textures this
        // draw may pick that the host does not hold whole.
        if !is_bake && crate::baketrace::census_frame(frame) {
            self.draw_traced(p);
        }
        if !is_bake && !(first && early_ms > 0) {
            return;
        }
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        if is_bake {
            let began = std::time::Instant::now();
            // (`DILIH_HEAP_TEXTURES_ASIDE`) A bake samples what it picks now:
            // the pass beside the lists ends its piece and waits until this
            // one is done; `flush_for_bake` lands the uploads ahead it sent
            // and flips their slots first.
            let _held = texaside::textures_aside().then(crate::host::aside::texture_pass_here);
            // (`DILIH_BAKE_TRACE`) When the pass begins to read; the terrain's
            // page writes only where asked for.
            let traced = crate::baketrace::on() && (!page_write || crate::baketrace::page_writes());
            let read_us = if traced { crate::baketrace::now_us() } else { 0 };
            let mut met = (Vec::new(), 0);
            // (`DILIH_BAKE_SYNC`, `crate::bakesync`) The slots the title wrote
            // up to this draw are made known first: a round of the heaps'
            // records, waited for. Without it one written since the last
            // round is not in the queue, its texture is not uploaded by the
            // pass below, and the bake samples nothing there.
            if crate::bakesync::on() && crate::bakesync::take() {
                let written = host.texture_news().0;
                if crate::descriptor::sync_heaps_now() {
                    crate::bakesync::synced(host.texture_news().0.saturating_sub(written), began.elapsed().as_micros() as u64, frame);
                }
            }
            let mut bake_slot = BAKE_UPLOAD.lock().unwrap_or_else(|e| e.into_inner());
            let gpu = crate::host::host();
            if bake_slot.is_none()
                && let Some(gpu) = gpu
            {
                match gpu.new_list() {
                    Ok(upload_list) => *bake_slot = Some(BakeList(upload_list)),
                    Err(e) => tracing::warn!(error = %e, "no host list for synchronous bake uploads"),
                }
            }
            let exact = bake_exact();
            if let (Some(gpu), Some(BakeList(bake_list))) = (gpu, bake_slot.as_ref()) {
                let mut sync = BakeSync { publish: Vec::new(), keep: Vec::new() };
                crate::texture::BAKING.set(exact);
                self.flush_for_bake(bake_list, host, Some(&mut sync));
                let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
                let run_pass = left > 0
                    && (first
                        || !exact
                        || {
                            let (writes, noted) = host.texture_news();
                            noted || BAKE_SERVED.load(Ordering::Relaxed) != writes + 1
                        });
                let mut served = false;
                if run_pass {
                    let n = EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() {
                        let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
                        tracing::info!(
                            frame,
                            bakes = n,
                            queued_at_the_last_pass = slots,
                            due_at_the_last_pass = due,
                            uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                            "a draw of the title's decoration bake: textures picked by index are uploaded synchronously first (DILIH_BAKE_TEXTURES_MS=0: not)"
                        );
                    }
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                    PASS_BUDGET.set(Some((left, 2 << 30, true)));
                    crate::bakemap::begin();
                    crate::bakesrc::begin();
                    let pass_began = std::time::Instant::now();
                    served = self.heap_textures(bake_list, heap, host, Some(&mut sync));
                    crate::bakemap::note(|c| c.us = pass_began.elapsed().as_micros() as u64);
                    if traced {
                        met = crate::bakesrc::met();
                    }
                    self.bake_said(p, frame, page_write);
                    PASS_BUDGET.set(None);
                }
                crate::texture::BAKING.set(false);
                if bake_list.has_recorded_work() {
                    bake_list.close();
                    gpu.execute_sync_internal(bake_list);
                    bake_list.reset();
                } else if !sync.publish.is_empty() {
                    crate::host::settle_for_fence();
                }
                for (index, handle, key) in sync.publish {
                    let _ = host.publish_uploaded_slot(index, handle, key);
                }
                host.texture_views_remade();
                host.texture_slots_flip();
                drop(sync.keep);
                if run_pass && served && exact {
                    BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
                }
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                // (`DILIH_BAKE_TRACE`) What the draw may pick, as it is now
                // that the pass's uploads have run and its slots are made.
                if traced {
                    self.bake_traced(list, p, heap, host, frame, read_us, &met, run_pass);
                }
                return;
            }
            // Fallback when no host GPU list can be created (e.g. headless tests).
            crate::texture::BAKING.set(exact);
            self.flush_for_bake(list, host, None);
            crate::texture::BAKING.set(false);
            let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
            if left == 0 {
                return;
            }
            if !first && exact {
                let (writes, noted) = host.texture_news();
                if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                    return;
                }
            }
            EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed);
            PASS_BUDGET.set(Some((left, 2 << 30, true)));
            crate::texture::BAKING.set(exact);
            crate::bakemap::begin();
            crate::bakesrc::begin();
            let pass_began = std::time::Instant::now();
            let _ = self.heap_textures(list, heap, host, None);
            crate::bakemap::note(|c| c.us = pass_began.elapsed().as_micros() as u64);
            self.bake_said(p, frame, page_write);
            crate::texture::BAKING.set(false);
            PASS_BUDGET.set(None);
            BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            return;
        }
        let budget = if first && early_ms > 0 {
            (early_ms, 64 << 20)
        } else {
            return;
        };
        EARLY_TEXTURE_PASSES[0].fetch_add(1, Ordering::Relaxed);
        if texaside::beside(list, heap, host, budget.0.min(texaside::HANDED_MS)) {
            return;
        }
        PASS_BUDGET.set(Some((budget.0, budget.1, false)));
        let _ = self.heap_textures(list, heap, host, None);
        PASS_BUDGET.set(None);
    }

    /// The queue's side of the card accounting line
    /// (`crate::resource::card_accounting`, which says what the line
    /// holds): the slots that are due, by what their texture has on the
    /// card. Off unless `DILIH_CARD_ACCOUNTING=1`; then at the first pass
    /// that finds the card without room, and every five seconds after it.
    /// Nothing is made, uploaded or counted as used here. For 18,000 due
    /// slots: 18,000 looks at a title slot and at the texture it views, a
    /// lock each, some milliseconds of the thread that records the frame.
    fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("DILIH_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        // When the next line is due (0: none yet, the card has had room).
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        // (With levels on demand the card may never be without room: the
        // lines then start with the first texture made that way.)
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        // Due slots; of them uploaded before; of them viewing nothing the
        // title fills; and the textures (each once) whose host copy is
        // alive, with their bytes on the card.
        let mut due = [0u64; 5];
        // Textures (each once) that never had a host copy, and ones whose
        // host copy was let go: where their memory is, and its bytes.
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        // No title texture was made for it: the pass never
                        // got as far as making one.
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }

    /// The texture side of [`State::heap_buffers`]: textures the title fills
    /// itself (streamed pages, layout-library copies) whose views sit in the
    /// view heap are created (placed textures have no host texture until
    /// something reads them) and uploaded, as a table read would do, for
    /// shaders that pick them by a computed index. Within a budget of bytes
    /// per frame and in all; the rest waits for later lists and frames.
    /// The most recently written slots first (`TextureQueue::due`); slots
    /// draws read through tables are not in the queue.
    /// shortcut: uploaded once, and again only when the title rewrites the
    /// slot. A placed texture not all mapped yet is uploaded with what is
    /// there and looked at again (1, 2, 4, ... frames later, at most about
    /// a second): uploaded again when more of it is mapped. Pages mapped
    /// in place of others, and contents changed with no descriptor write,
    /// are missed (hook the page-mapping events for those).
    /// `DILIH_HEAP_TEXTURES=0` turns it off.
    /// The whole pass, here and now, its uploads recorded into `list`.
    fn heap_textures(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        sync: Option<&mut BakeSync>,
    ) -> bool {
        let began = std::time::Instant::now();
        let (served, _) = Self::texture_pass(Some(list), heap, host, sync, How::Whole);
        texaside::PASS_NS[1].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        served
    }

    /// [`State::heap_textures`] as `how` says: the whole pass with a list; a
    /// piece of it on the thread beside the lists without one, the slots that
    /// need a list handed back to the lists (`HostHeap::handed`); or those
    /// slots, with a list (`crate::draw::texaside`). Whether all it was given
    /// was served, and how it ended.
    fn texture_pass(
        list: Option<&HostList>,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
        how: How,
    ) -> (bool, End) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("DILIH_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return (true, End::Done);
        }
        // (The queue's own steps once a pass: not again for each piece of one
        // beside the lists, nor for the slots handed back.)
        let first_piece = match how {
            How::Whole => true,
            How::Aside { first, .. } => first,
            How::Handed { .. } => false,
        };
        let aside = matches!(how, How::Aside { .. });
        let handed_back = matches!(how, How::Handed { .. });
        let memory = crate::host::host().and_then(|h| h.video_memory());
        // `DILIH_TEXTURE_STAGE_MB` sets it: a backlog of tens of thousands of
        // textures (a scene's first minutes) then drains in fewer frames.
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("DILIH_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => {
                let base = staging_budget_per_frame(memory.map(|[budget, ..]| budget));
                if crate::residency::soft_caps() && crate::residency::limited_host_ram() {
                    base.min(128 << 20)
                } else {
                    base
                }
            }
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        // No more of them are made while the card has no room
        // (`resource::room`): by what is alive now, not by what was ever
        // staged (4 GB in all, after which later textures stayed empty for
        // the run). The ones nothing names any more are let go, which
        // makes room again: so the slots are still looked at (the pass
        // returned here, and a slot whose texture had been streamed out
        // kept its host copy for as long as the card was full).
        // The sweeps walk every host copy (100,000 and more textures; with
        // `DILIH_UNMAP_EXACT` / `DILIH_WINDOW_UNMAP` also the copies under
        // memory the title unmapped, each asked of the kernel): run at every
        // pass while the card was full, they made the heap pass spike. At
        // most once in `full_sweep_ms` here; the housekeeping sweep runs
        // once a second besides.
        let mut room = crate::resource::room(memory);
        if !room && full_sweep_due(&FULL_SWEEP_AT, crate::host::now_ms(), full_sweep_ms()) {
            crate::shadow::let_go_idle();
            crate::resource::let_go_idle();
            room = crate::resource::room(crate::host::host().and_then(|h| h.video_memory()));
        }
        // Bytes uploaded by this pass since the card was last asked
        // whether it has room: asked again every 32 MiB (a pass may upload
        // 192 MB and more, and one asking a pass let the queue run some
        // 400 MB past its line while the world loaded: run 193).
        let mut since_asked = 0u64;
        if !room {
            HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed);
            HEAP_PASS_SHORT[1].fetch_add(1, Ordering::Relaxed);
            once!("textures picked by index: the card has no room for more; they wait");
        }
        let mut refused = 0;
        let baking = crate::texture::BAKING.get();
        if first_piece {
            // Room again: the slots held back while the card was full are due
            // now (`full_card_pass`).
            if room {
                host.texture_slots_room(frame);
                // (`DILIH_SMALL_WHEN_FULL`) And stand-ins of small levels grow back.
                crate::resource::grow_small(crate::resource::GROW_PER_PASS);
            }
            // Slots whose texture's memory the runtime mapped, unmapped or
            // wrote since the last pass are due again.
            host.texture_slots_remapped(frame);
            // (`DILIH_TEX_RECHECK=1`) Slots a whole hash found changed are due too.
            crate::texrecheck::tick(host, frame);
            if baking {
                host.texture_slots_bake_written(frame);
            }
            host.texture_slots_short(frame);
            // (`DILIH_FILLED_WATCH`, `crate::filled`) Textures shown from a later
            // level because a larger one held no bytes at their upload, whose
            // bytes there have changed since: looked at again now, whether a draw
            // read their slots through a table lately or not (a staging buffer
            // such a draw left goes: nothing may be checking it any more). Every
            // one of them ahead of a bake, a few a pass else.
            for (start, texture) in crate::filled::arrived(frame, baking) {
                crate::texture::unstage(texture as This);
                host.texture_slots_at_due(start, frame);
            }
            // (`DILIH_SLOT_AUDIT`, `crate::slotaudit`) A few slots a pass are
            // looked at: one that has not shown the title's view of a texture
            // that is there for a while, with nothing on its way, is due again.
            // (Not with the card-memory governor on: it lets slots go on purpose.)
            if !baking && sync.is_none() && crate::slotaudit::on() && !crate::governor::on() {
                host.audit_slots(frame, |index| heap.handle(index));
            }
            // The slots of textures whose first level with memory (levels on
            // demand), or whose host copy for one with more levels, changed since
            // the last pass are made again from it; those whose new view's upload
            // has run are made from that.
            host.texture_views_remade();
            host.texture_slots_flip();
            // And with room, the textures whose upload left a held level
            // without the card's memory are uploaded again.
            if room {
                host.texture_slots_waiting(frame);
            }
        }
        let required = PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake);
        // (`DILIH_THIN_UPLOAD_ORDER`) In the gate from before slots are taken
        // out of the queue until the pass ends: a submission first claims the
        // uploads recorded here, ahead of a list that reads a slot taken out
        // (`crate::thinorder`). Not for a bake's pass, whose list runs at once.
        // (Not beside the lists: no upload is recorded there.)
        let mut ordered = if sync.is_none() && !baking && list.is_some() { crate::thinorder::upload_pass() } else { None };
        // Slots handed back to the lists by the pass beside them, each with
        // what that pass found of it.
        let mut handed = Vec::new();
        let (mut due, census) = if handed_back {
            let taken = host.handed.lock().unwrap_or_else(|e| e.into_inner()).take(texaside::HANDED_TAKE);
            // (Served since by another pass, or written again: what the queue
            // holds now is the pass's.)
            let (now, gone): (Vec<_>, Vec<_>) =
                taken.into_iter().partition(|&(index, slot)| host.texture_slot_due_as(index, slot.write, frame));
            texaside::SLOTS[3].fetch_add(gone.len() as u64, Ordering::Relaxed);
            host.handed.lock().unwrap_or_else(|e| e.into_inner()).release(&gone);
            handed = now;
            (handed.iter().map(|&(index, slot)| (index, slot.write)).collect(), None)
        } else {
            let (mut due, census) = host.texture_slots_due(frame, if baking { 1 << 16 } else { 4096 });
            if aside {
                // Not those handed back to the lists and waiting there.
                let held = host.handed.lock().unwrap_or_else(|e| e.into_inner());
                if held.len() > 0 {
                    due.retain(|&(index, write)| !held.holds(index, write));
                }
            }
            (due, Some(census))
        };
        if due.is_empty() {
            drop(ordered.take());
        }
        // (Those that are due later after all that are due; for the slots
        // handed back, the queue's at its last pass.)
        let on_time = if handed_back { HEAP_TEXTURES_QUEUE[1].load(Ordering::Relaxed) as usize } else { due.len() };
        if baking {
            let known: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
            static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
            let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
            let (ahead, _) = host.texture_slots_due(frame + BAKE_AHEAD[usize::from(again)], 1 << 16);
            due.extend(ahead.into_iter().filter(|(index, _)| !known.contains(index)));
            // (`DILIH_BAKE_SYNC`) At a later bake of the frame also the slots
            // never looked at that wait some frames for a table's draw: the
            // round ahead of this bake may have just made them known, and the
            // frame's first bake alone looks that far ahead.
            if crate::bakesync::takes_new(crate::bakesync::on(), again) {
                let known: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
                due.extend(host.texture_slots_new(frame + BAKE_AHEAD[0]).into_iter().filter(|(index, _)| !known.contains(index)));
            }
        }
        let all_due = due.len() as u64;
        crate::bakemap::note(|c| c.due += all_due);
        if let Some(census) = census {
            HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
            for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
                count.store(now, Ordering::Relaxed);
            }
        }
        // (`DILIH_STREAM_LINE`) Once a second: what the queue holds, the new
        // slots told from those looked at before.
        if first_piece && crate::streamlog::queue_wanted() {
            crate::streamlog::queue(host.texture_queue_ages(frame));
        }
        // Where the card's memory is, and what the due slots would need
        // (`DILIH_CARD_ACCOUNTING=1`; a line when the card first has no
        // room, and every five seconds after it).
        if first_piece {
            Self::card_accounting(heap, host, frame, room);
        }
        // The frames in about four seconds, between 16 and 256: how long a
        // slot with nothing to upload waits at most for its next look. In
        // frames alone it was 120: four minutes at the opening cutscene's
        // half a frame per second, while the title streams by the clock.
        // (About a second before the runtime told of the memory it maps:
        // the looks are now only for what that does not tell.)
        static PASSED: AtomicU64 = AtomicU64::new(0);
        // (What the last whole pass found, for the pieces after the first and
        // the slots handed back: their time since would be a piece's.)
        static MOST: AtomicU64 = AtomicU64::new(16);
        let most = if first_piece {
            let now = crate::host::now_ms();
            let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
            let most = (4000 / took).clamp(16, 256);
            MOST.store(most, Ordering::Relaxed);
            most
        } else {
            MOST.load(Ordering::Relaxed)
        };
        // What a table entry of a texture a shader samples says.
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        // Also within a time per pass: the pass runs on a thread that
        // records the frame, and making and staging 192 MB of textures took
        // 1.6-2.2 s of each of the world's first twenty frames (run 20).
        // The rest waits for the next frames, as it does past the bytes.
        static SPAN_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let span = std::time::Duration::from_millis(*SPAN_MS.get_or_init(|| {
            std::env::var("DILIH_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250)
        }));
        // A backlog (a scene's first minutes: 22,000 slots due, 2-3 minutes of black
        // surfaces at 192 MB a frame) gets three times the bytes and the time until it
        // drains; `DILIH_TEXTURE_CATCHUP=0` keeps the plain budget.
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("DILIH_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        let (per_frame, span) = if catchup && on_time >= 1024 { (per_frame * 3, span * 3) } else { (per_frame, span) };
        // A run made early (`State::early_textures`) has a budget of its
        // own: its bytes on top of what the frame has spent so far.
        // (Not `most`: that is the longest wait between looks, used below.)
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        // (`DILIH_TEXTURE_PASS_FRAME_MS`) The frame's passes together within a cap.
        let span = if aside { span } else { passcap::span(frame, span, required) };
        // Apply the shared frame ceiling after early-pass and catch-up budgets.
        // A bake samples its inputs immediately and cannot retry that draw.
        // (`DILIH_SMALL_PAST_CAP`) Past the cut, small textures only, up to `small_room` more;
        // not for slots handed back (those before the stop are let go as served).
        let (bytes_at_most, small_room) = if required || asked.is_some() {
            (bytes_at_most, 0)
        } else {
            let (limit, room) = crate::residency::texture_pass_limit(bytes_at_most);
            (limit, if handed_back { 0 } else { room })
        };
        let mut past_cap = false;

        // A pass beside the lists counts its time from its first piece and
        // ends a piece at its end (or when a bake wants the pass); the slots
        // handed back have a time of their own.
        let (began, until) = match how {
            How::Whole => (std::time::Instant::now(), None),
            How::Aside { began, until, .. } => (began, Some(until)),
            How::Handed { until } => (std::time::Instant::now(), Some(until)),
        };
        if sync.is_none() && !handed_back {
            BAKE_SERVED.store(0, Ordering::Relaxed);
        }
        let mut served = true;
        let mut end = End::Done;
        // How far into `due` the pass got, for the slots handed back it did
        // not get to.
        let mut reached = 0usize;
        // (`DILIH_TEX_PASS_PREFETCH`) The loop's askings of title memory, ahead and at once.
        let prefetch = texprefetch::mode() != 0;
        let prefetched = if prefetch { texprefetch::answers(heap, host, &due) } else { Vec::new() };
        for (index, write) in due {
            reached += 1;
            let answer = prefetched.get(reached - 1);
            let spent = SPENT.load(Ordering::Relaxed);
            if spent >= bytes_at_most || began.elapsed() > span {
                let small_go = began.elapsed() <= span && spent < bytes_at_most.saturating_add(small_room);
                if !past_cap {
                    HEAP_PASS_SHORT[0].fetch_add(1, Ordering::Relaxed);
                }
                served = false;
                end = End::Budget;
                if !small_go {
                    break;
                }
                past_cap = true;
            }
            if until.is_some_and(|until| std::time::Instant::now() >= until)
                || (aside && crate::host::aside::TEXTURE_PASS_WANTED.load(Ordering::Relaxed) > 0)
            {
                served = false;
                end = End::Piece;
                break;
            }
            let handed_slot = if handed_back { handed.get(reached - 1).map(|&(_, slot)| slot) } else { None };
            // A slot that needs a list, on the thread beside the lists: left
            // to them, the queue as it is (`crate::host::aside::Handed`).
            let hand_back = |same: bool, soon: bool| {
                texaside::SLOTS[1].fetch_add(1, Ordering::Relaxed);
                host.handed.lock().unwrap_or_else(|e| e.into_inner()).hand(
                    index,
                    crate::host::aside::HandedSlot { write, same, soon, frame },
                );
            };
            // A placed texture whose memory is not mapped (not streamed in
            // yet, or streamed out again: the heap keeps tens of thousands
            // of such views) gets no host texture; looked at again soon (a
            // title writes a texture's view before its pages are mapped,
            // and the pass runs early in a frame). One of which some is
            // mapped (a texture streaming in: its smaller mips lie at the
            // start of its memory and arrive first) is uploaded with what
            // is there, and again when more is. (It was uploaded again
            // every 120 frames, changed or not; and asked by its first
            // page alone, one whose first page is the one missing counted
            // as not there.)
            // A slot uploaded whole is looked at again a few times
            // (`RECHECK_FRAMES`): the title writes a texture's view, and
            // may fill the texture's memory itself only afterwards, with
            // no descriptor write and nothing from the runtime to tell of
            // it. The host copy then kept what the memory held at the
            // first look for the rest of the run. The look reads 48 KiB;
            // only a changed texture is uploaded again.
            // `DILIH_HEAP_RECHECK=0`: uploaded once, as before.
            // One found changed by such a look is looked at in the next frame
            // again: the textures left that change unnoticed are ones the
            // title paints all the time through another view of their pages
            // (all their blocks are shown at other addresses too), and each
            // was shown four frames late, over and over.
            let mut again_in = RECHECK_FRAMES[0];
            // (A slot handed back was looked at by the pass that handed it:
            // found changed, if it was one to look at again.)
            if handed_slot.is_some_and(|slot| slot.soon) {
                again_in = 1;
            }
            // (C3) Why an upload recorded below happens (`texture::cause`).
            let mut cause = crate::texture::cause::OTHER;
            let checked = if handed_slot.is_some() { None } else { host.texture_slot_checked(index) };
            if let Some((at, len, print, looks, uploaded)) = checked {
                let ahead = answer.and_then(|a| a.0).map(|(a, l, p)| ((a, l), p));
                if texprefetch::take(ahead, (at, len), || crate::texture::fingerprint(at, len)) == print {
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    crate::bakemap::note(|c| c.unchanged += 1);
                    // (`DILIH_RECHECK_ON`, `crate::requeue`) Past the last of
                    // these looks the slot left the queue for good; with the
                    // switch it is looked at on and on.
                    match crate::requeue::next_look(elsewhere::schedule(at, len, &RECHECK_FRAMES), looks, crate::requeue::recheck_on()) {
                        Some((wait, looks)) => {
                            host.texture_slot_recheck(index, write, frame + wait, (at, len), print, looks, uploaded)
                        }
                        None => host.texture_slot_done(index, write, None),
                    }
                    continue;
                }
                if recheck_soon() {
                    again_in = 1;
                }
                cause = crate::texture::cause::CHANGED;
                let n = HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed);
                // Every one counted on the "texture rechecks" line (the warnings stop at 200).
                crate::texrecheck::untold(looks, len);
                if n < 200 || n.is_multiple_of(1000) {
                    // Whether its pages are the title's at other addresses
                    // too: what is written there is told of there alone.
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    tracing::warn!(
                        first_level = first,
                        blocks_shown_elsewhere = elsewhere.len(),
                        slot = index,
                        address = format_args!("{at:#x}"),
                        bytes = len,
                        frames_after_upload = frame.saturating_sub(uploaded),
                        looks,
                        changed = n + 1,
                        "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                    );
                }
            }
            let mut partly = None;
            let mut there = None;
            let mut placed_len = None;
            if let Some(View::Placed(false, resource, desc)) = heap.handle(index).and_then(crate::descriptor::view) {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(&desc);
                let len = crate::resource::placed_bytes_from(&resource, first).unwrap_or(1);
                placed_len = Some(len);
                // Past the cut (`DILIH_SMALL_PAST_CAP`): a larger texture stays due for the next
                // pass, asked before its memory is.
                if past_cap && !crate::residency::small_passes(placed_len) {
                    continue;
                }
                let ahead = answer.and_then(|a| a.1).map(|(a, l, m)| ((a, l), m));
                let mapped = texprefetch::take(ahead, (address, len), || crate::texture::mapped_bytes(address as *const u8, len as usize));
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    crate::bakemap::note(|c| c.away += 1);
                    // Streamed out: what the slot showed is let go. Not by a
                    // bake's pass (`DILIH_BAKE_KEEP_AWAY`): the bake samples
                    // what the slot shows now, and null stays in what it bakes.
                    if crate::bakemap::let_go(baking || sync.is_some(), crate::bakemap::keep_away_on()) {
                        host.texture_slot_gone(index);
                        crate::texrecheck::untrack(host, index);
                    } else {
                        crate::bakemap::kept();
                    }
                    crate::bakesrc::note(index, || {
                        let what = if host.shows_none(index) { "memory away, the slot shows nothing" } else { "memory away, the slot keeps what it showed" };
                        crate::bakesrc::slot(what, index, &crate::bakesrc::shape_viewed(&resource, &desc), first, 0, len)
                    });
                    host.texture_slot_away(index, write, frame, most);
                    continue;
                }
                host.texture_slot_here(index);
                there = Some(mapped);
                if mapped < len {
                    // (`DILIH_PART_RECHECK`, `crate::requeue`) With no more of
                    // it mapped than at its last upload it is left as it is,
                    // unless the bytes that are mapped are no longer the ones
                    // its host copy was filled from: the title maps pages
                    // before it writes them.
                    let no_more = mapped <= host.texture_slot_mapped(index);
                    let again = no_more
                        && crate::requeue::part(crate::requeue::part_recheck(), || {
                            crate::resource::placed_known(address, &resource).is_some_and(crate::texture::held_differs)
                        }) == crate::requeue::Part::Again;
                    if again {
                        crate::requeue::part_again(index, &crate::bakesrc::shape_viewed(&resource, &desc), mapped, len, frame);
                    }
                    if no_more && !again {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        crate::bakemap::note(|c| c.later += 1);
                        crate::bakesrc::note(index, || {
                            crate::bakesrc::slot("in part, no more than at its last upload: left as it is", index, &crate::bakesrc::shape_viewed(&resource, &desc), first, mapped, len)
                        });
                        host.texture_slot_later(index, write, frame, most);
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some(mapped);
                    crate::bakemap::note(|c| c.partly += 1);
                    crate::bakesrc::note(index, || crate::bakesrc::slot("uploaded in part", index, &crate::bakesrc::shape_viewed(&resource, &desc), first, mapped, len));
                }
            }
            // Past the cut: one of no known size stays due for the next pass.
            if past_cap && placed_len.is_none() && !crate::residency::small_passes(None) {
                continue;
            }
            // A texture object the host renders to or writes holds the
            // host's own contents: nothing to bring up to date, and this
            // pass is no use of it (its host copy is made when something
            // uses it, and its slots then: `descriptor::make_waiting`).
            if let Some(View::Shader(object, _)) = heap.handle(index).and_then(crate::descriptor::view)
                && crate::resource::buffer_bytes(object as This).is_none()
                && !crate::resource::title_fills(object as This)
            {
                crate::bakemap::note(|c| c.own += 1);
                host.texture_slot_done(index, write, None);
                continue;
            }
            // From here on a host texture is made: not without room. The
            // slot stays due.
            // Not so a slot already made from this very view: its host
            // texture exists, and uploading it again takes none of the
            // card's memory. It was refused all the same, so a texture the
            // title filled after its first upload kept its empty host copy
            // from the moment the card reached the line, which is the first
            // world frame in eight launches of nine: the same slots were
            // found changed again at every pass and never uploaded (run
            // 179: 33,000 such findings), and the main character's face
            // had its colour only in the launches that entered the world
            // under the line. `DILIH_REUPLOAD_WHEN_FULL=0`: refused, as
            // before.
            if !room {
                let has_its_texture = reupload_when_full()
                    && heap.handle(index).is_some_and(|handle| host.texture_slot_made_from(index, handle));
                // (`DILIH_SMALL_WHEN_FULL`) Or shown from its small levels until there is room.
                let small = !has_its_texture && crate::resource::stand_in(|| heap.handle(index).and_then(crate::descriptor::view), memory);
                if !has_its_texture && !small {
                    refused += 1;
                    crate::bakemap::note(|c| c.refused += 1);
                    if full_card_pass() {
                        // Held back for the frames of about four seconds
                        // (`most`), or until the card has room; the pass
                        // goes on, within a count that bounds one pass.
                        host.texture_slot_held(index, write, frame + most);
                        if refused > 1024 {
                            end = End::Budget;
                            break;
                        }
                    } else if refused > 256 {
                        end = End::Budget;
                        break;
                    }
                    continue;
                }
                let n = if small { 0 } else { HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1 };
                if n == 1 || n != 0 && n.is_multiple_of(500) {
                    tracing::info!(
                        so_far = n,
                        slot = index,
                        "a texture already on the card is brought up to date although the card has no room for new ones"
                    );
                }
            }
            // Gate new host texture creation / staging on commit reserve after
            // `mapped == 0` reclamation (`texture_slot_gone`) has run, and
            // before mirroring a slot to an unuploaded texture.
            if !crate::residency::admit_texture_pass(required) {
                // (`DILIH_STREAM_LINE`) The slot stays due: taken up again
                // when the PC has memory to commit.
                crate::streamlog::add(crate::streamlog::S::PassRefused, 1);
                served = false;
                end = End::Budget;
                break;
            }
            // A slot that shows the texture by an earlier view of it (one
            // from another level) goes on doing so until the upload of what
            // the new one shows has run.
            let sync_bake = sync.is_some();
            let shows_other = !baking
                && !sync_bake
                && crate::resource::held_only()
                && heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle));
            // A slot that shows nothing of it yet, or something else, shows it
            // when the upload has run too.
            let late = !shows_other
                && !baking
                && !sync_bake
                && crate::descriptor::host::show_after()
                && heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle));
            let (view, bake_key) = if sync_bake {
                match heap.handle(index).and_then(|handle| host.prepare_bake_slot(index, handle)) {
                    Some((view, key)) => (Some(view), Some(key)),
                    None => (None, None),
                }
            } else {
                let view = heap.handle(index).and_then(|handle| {
                    if shows_other || late { crate::descriptor::view(handle) } else { host.mirror(index, handle, true) }
                });
                (view, None)
            };
            let at_once = || {
                if (late || bake_key.is_some()) && let Some(handle) = heap.handle(index) {
                    let _ = host.mirror(index, handle, true);
                }
            };
            let placed = view.as_ref().and_then(crate::descriptor::host::placed_texture);
            if crate::residency::upload_refused() {
                served = false;
                end = End::Budget;
                break;
            }
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    crate::bakemap::note(|c| c.no_view += 1);
                    at_once();
                    host.texture_slot_done(index, write, None);
                    continue;
                }
            };
            let texture = crate::resource::host_resource(resource);
            if crate::residency::upload_refused() {
                served = false;
                end = End::Budget;
                break;
            }
            let title_fills = texture.is_some_and(crate::texture::title_written);
            if !title_fills {
                crate::bakemap::note(|c| if texture.is_some() { c.own += 1 } else { c.no_copy += 1 });
                // (`DILIH_NO_COPY_RETRY`, `crate::requeue`) A texture the title
                // fills that got no host copy at this look (no memory for one
                // at this moment): looked at again with the queue's back-off,
                // and what the slot shows stays. Done, it was null for good
                // where shaders pick the slot by index: no draw asks again.
                if texture.is_none() {
                    let again = crate::requeue::no_copy(
                        crate::requeue::no_copy_retry(),
                        crate::resource::title_fills(resource),
                        crate::resource::retrying(resource),
                    ) == crate::requeue::NoCopy::Again;
                    crate::bakesrc::note(index, || {
                        let (width, height, format) = crate::resource::texture_kind(resource).unwrap_or((0, 0, 0));
                        let what = if again { "looked at again" } else { "refused for good, or no texture the title fills" };
                        format!("slot {index} {width}x{height} format {format}: no host copy ({what})")
                    });
                    if again {
                        crate::requeue::count(0, 1);
                        host.texture_slot_later(index, write, frame, most);
                        continue;
                    }
                }
                // (`DILIH_ALIAS_SHARE=1`) A placed view sharing the host copy of the
                // texture it lies over: put in the read state once a frame, as its copy was.
                if crate::texture::picked_alias_on() && crate::texture::share::on() && crate::resource::alias_of(resource).is_some() {
                    crate::texture::note_picked_alias(resource);
                }
                at_once();
                // a render target, a depth or unordered access texture: the host's own
                host.texture_slot_done(index, write, None);
                continue;
            }
            // (`DILIH_PICKED_ALIAS`) One in the memory of a texture the host
            // writes is copied from it once a frame from now on
            // (`crate::texture::PICKED_ALIASES`): this slot is due again only
            // when its title memory changes, which the card's writes never do.
            if crate::texture::picked_alias_on() && crate::resource::alias_of(resource).is_some() {
                crate::texture::note_picked_alias(resource);
            }
            // A texture that has a staging buffer now is one draws read
            // through a table: they upload it, and check it at every
            // submission that samples it.
            let mut tabled = crate::texture::is_staged(resource);
            // (`DILIH_TABLED_REMAP`, `crate::requeue`) Unless no list has used
            // that buffer for some frames: the draws have stopped, and the
            // pass uploads the texture itself.
            let remap = crate::requeue::tabled_remap();
            if crate::requeue::takes_over(remap, tabled, remap && tabled && crate::texture::staging_idle(resource)) {
                crate::texture::unstage(resource);
                crate::requeue::count(2, 1);
                tabled = false;
            }
            // The host copy holds these very bytes: nothing to upload.
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            // (A slot handed back as one to upload is not read through again:
            // the pass that handed it back found it changed.)
            let ahead = answer.and_then(|a| a.2).map(|(r, f, same)| ((r, f), same));
            let same = !tabled
                && handed_slot.is_none_or(|slot| slot.same)
                && texprefetch::take(ahead, (resource as usize, first), || crate::texture::unchanged(resource, first));
            // Its bytes are in, or on the way there in a list before: shown
            // after a list of ours, which the pass beside the lists has not.
            let after_list = same && late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource);
            if after_list && list.is_none() {
                hand_back(true, again_in == 1);
                continue;
            }
            if same {
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                crate::bakemap::note(|c| c.same += 1);
                if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                    if let Some(copy) = crate::resource::host_copy(resource) {
                        sync.keep.push(copy);
                    }
                    sync.publish.push((index, handle, key));
                } else {
                    if shows_other && let Some(handle) = heap.handle(index) {
                        let _ = host.mirror(index, handle, true);
                    }
                    if after_list {
                        if let Some(handle) = heap.handle(index)
                            && let Some(list) = list
                        {
                            host.texture_slot_show_after(list, index, handle);
                        }
                    } else {
                        at_once();
                    }
                }
                let again = partly.map(|mapped| (frame + 1, mapped));
                let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                match memory {
                    Some((at, len)) => {
                        let print = crate::texture::fingerprint(at, len);
                        crate::texrecheck::track(host, index, at, len, frame, true);
                        let again_in = elsewhere::first_wait(at, len, again_in, &RECHECK_FRAMES);
                        host.texture_slot_recheck(index, write, frame + again_in, (at, len), print, 0, frame);
                    }
                    None => host.texture_slot_done(index, write, again),
                }
                continue;
            }
            // The first upload of a texture no list has used: on a queue of
            // its own, and the slot shows it as soon as that has run.
            let to_ahead = late && !tabled && texture.is_some_and(crate::pool::fresh);
            // Beside the lists, every other upload is the lists' to record.
            if list.is_none() && !to_ahead {
                if crate::residency::take_staging_deferred() || crate::residency::upload_refused() {
                    served = false;
                    end = End::Budget;
                    break;
                }
                hand_back(false, again_in == 1);
                continue;
            }
            // There what the copy queue would turn down for the bytes on
            // their way waits for room (the lists would record it), within
            // this piece, or stays due for the next.
            if aside {
                if !crate::residency::allow_staging_growth(false) {
                    served = false;
                    end = End::Budget;
                    break;
                }
                let wait_until = until.unwrap_or_else(std::time::Instant::now).min(began + span);
                if crate::texture::ahead::busy() && !crate::texture::ahead::wait_room(wait_until) {
                    served = false;
                    end = End::Piece;
                    break;
                }
                let _ = crate::residency::take_staging_deferred();
            }
            let ahead = if to_ahead {
                crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                if list.is_none() {
                    texaside::SLOTS[0].fetch_add(1, Ordering::Relaxed);
                }
                crate::bakemap::note(|c| c.ahead += 1);
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                if let Some(handle) = heap.handle(index) {
                    host.texture_slot_show_ahead(job, index, handle);
                }
                if let Taken::New(job) = ahead {
                    crate::texture::ahead::send(job);
                }
            }
            if ahead.is_none() && crate::residency::upload_refused() {
                served = false;
                end = End::Budget;
                break;
            }
            // (The copy queue turned it down: the lists' to make.)
            if ahead.is_none() && list.is_none() {
                hand_back(false, again_in == 1);
                continue;
            }
            let late = late && ahead.is_none();
            let _ = crate::residency::take_staging_deferred();
            if let Some(view) = &view
                && ahead.is_none()
                && let Some(list) = list
            {
                // (What was found mapped of it a moment ago is not asked
                // again, unless the host copy may need more.)
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                crate::texture::cause::NEXT.set(if partly.is_some() { crate::texture::cause::PARTIAL } else { cause });
                readable(list, sampled.kind, view, 0);
                crate::texture::cause::NEXT.set(crate::texture::cause::OTHER);
                crate::texture::PICKING.set(None);
            }
            // A failed or deferred staging allocation leaves this slot due.
            // Publishing it or marking it served would lose the only retry for
            // some materials.
            if ahead.is_none()
                && (crate::residency::take_staging_deferred() || crate::residency::upload_refused())
            {
                crate::streamlog::add(crate::streamlog::S::PassRefused, 1);
                served = false;
                end = End::Budget;
                break;
            }
            if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                if let Some(copy) = crate::resource::host_copy(resource) {
                    sync.keep.push(copy);
                }
                sync.publish.push((index, handle, key));
            }
            // (Beside the lists only an upload ahead gets here, which shows
            // the slot itself: neither of these.)
            if shows_other
                && let Some(handle) = heap.handle(index)
                && let Some(list) = list
            {
                host.texture_slot_flip(list, index, handle);
            }
            if late
                && let Some(handle) = heap.handle(index)
                && let Some(list) = list
            {
                host.texture_slot_show_after(list, index, handle);
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
                && let Some(list) = list
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            // A texture view the host refuses removes the device: name it.
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = crate::descriptor::host::device_removed()
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, "the host device went while textures picked by index were made ready; last: {text}");
                crate::host::log_removal_context();
                if handed_back {
                    host.handed.lock().unwrap_or_else(|e| e.into_inner()).release(&handed);
                }
                return (false, End::Done);
            }
            let (bytes, whole) = crate::texture::staged(resource, there.is_none()).unwrap_or((0, true));
            // Not all of it there: looked at again next frame, and from
            // then on as a slot with nothing new (a placed texture: until
            // more of it is mapped; a texture object at an address the
            // title mapped: again in 120 frames, as before).
            let again = match partly {
                Some(mapped) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                // Nothing was staged here, so nothing is counted or spent,
                // and the staging buffer stays: taking it away made the
                // next draw that reads the texture through a table stage,
                // detile and upload all of it once more.
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                crate::bakemap::note(|c| c.tabled += 1);
                host.texture_slot_done(index, write, again);
                continue;
            }
            // Uploaded: the list holds the staging buffer until it has run;
            // a table read, or the next look at a texture not all mapped
            // yet, makes it anew. (Kept for those until now: every partly
            // streamed texture of the heap held a staging buffer of its full
            // size for good.)
            let memory = if again.is_none() && heap_recheck() {
                crate::texture::staged_memory(resource)
            } else {
                None
            };
            // (C3) `DILIH_REMAP_MARKS=guard`: writes through another view
            // of its pages are told from now on (`watch::remap_marks`).
            if crate::watch::remap_marks() != 0 {
                if crate::watch::remap_marks() & 2 != 0
                    && let Some((at, len)) = crate::texture::staged_memory(resource)
                {
                    crate::watch::guard_shown_elsewhere(at as usize, len as usize);
                }
                crate::watch::remap_marks_line();
            }
            crate::texture::unstage(resource);
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if room && since_asked >= 32 << 20 {
                since_asked = 0;
                room = crate::resource::room(crate::host::host().and_then(|h| h.video_memory()));
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            crate::bakemap::note(|c| c.uploaded += 1);
            match memory {
                // Whole and uploaded: looked at again (see above).
                Some((at, len)) => {
                    let print = crate::texture::fingerprint(at, len);
                    crate::texrecheck::track(host, index, at, len, frame, false);
                    let again_in = elsewhere::first_wait(at, len, again_in, &RECHECK_FRAMES);
                    host.texture_slot_recheck(index, write, frame + again_in, (at, len), print, 0, frame);
                }
                None => host.texture_slot_done(index, write, again),
            }
        }
        if prefetch {
            texprefetch::looked(reached);
        }
        if sync.is_none() && baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        if !served {
            crate::bakemap::note(|c| c.cut = true);
        }
        // The slots handed back this list did not get to: the next list's.
        // (Every break above says why in `end`.)
        if handed_back {
            let upto = if end == End::Done { handed.len() } else { reached.saturating_sub(1) };
            let late = handed[..upto].iter().filter(|(_, slot)| slot.frame < frame).count();
            texaside::SLOTS[2].fetch_add(late as u64, Ordering::Relaxed);
            let mut back = host.handed.lock().unwrap_or_else(|e| e.into_inner());
            back.release(&handed[..upto]);
            back.put_back(&handed[upto..]);
        }
        if !aside {
            passcap::spent(frame, began.elapsed());
        }
        (served, end)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written (the
    /// ray-tracing structure builder passes its buffers this way).
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// After a dispatch of `p`: its node-test counts are taken, if it has them.
    #[cfg(feature = "diagnostics")]
    fn walked(&mut self, list: &HostList, p: &HostPipeline) {
        if crate::host::walk::on()
            && p.stages.first().is_some_and(|s| s.translated().host.root_uavs.contains(&dilih_shader::emit::SLOT_WALK))
        {
            crate::host::walk::after(&list.walks, &list.list, crate::pipeline::label(self.pipeline as This));
            // The copies moved our buffer only; the title's bindings stand.
        }
    }

    /// Runs a dispatch on the host.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        // (`DILIH_CULL_LINE`) Counted by its part in the culling; its tables' textures noted under it.
        let _cull = crate::cullwatch::recorded(crate::pipeline::cull_role(self.pipeline as This));
        self.uav_clean = false;
        self.quiet_since_wait = false;
        // It may write the arguments a window holds clamped.
        self.window = None;
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            SKIPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        crate::pipeline::note_trace(self.pipeline as This);
        self.note_rehydration();
        self.note_top_build(Some([x, y, z]));
        // The ray-tracing structure builder's stages run all or none.
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            DROPPED_BY[0].fetch_add(1, Ordering::Relaxed);
            SKIPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_why("a stage of the ray-tracing structure builder, which is off".to_owned());
                self.list_dropped_roots([x, y, z]);
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "a dispatch without a host pipeline dropped"
            );
            note_dropped(self.pipeline, true);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                crate::pipeline::note_family(self.pipeline as This, false, false);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::pipeline::note_family(self.pipeline as This, false, true);
        if !p.compute {
            once!("a dispatch with a graphics pipeline");
            return;
        }
        // (`DILIH_PSO_PROF`) Before the layer's work for it.
        list.prof_mark(self.pipeline, crate::host::psoprof::Class::Compute);
        // (#127, `DILIH_DXR_SPLICE`) Before a spliced program's first dispatch of a frame: the
        // maps from instance index to the title's leaf node of the frame's top levels (built by
        // now); then the title's root signature and pipeline are set again.
        if dilih_shader::native::dxr_splice_on()
            && p.stages.iter().any(|s| s.translated().host.root_srvs.contains(&dilih_shader::emit::SLOT_DXR_TLAS))
            && crate::dxr_leaves::record(&list.list)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        if self.sky_miss_left_out(p) {
            once!("reflections' miss program left out for opaque and transparent surfaces (DILIH_RAYMISS_KEEP=1 runs it)");
            return;
        }
        // (`DILIH_RAY_TILE_SORT`) The sort of the fog and cloud tiles, which can lose some.
        if crate::raytiles::left_out(p) {
            return;
        }
        // (`DILIH_RR_SKIP_DENOISE`) The title's denoisers, under DLSS Ray Reconstruction.
        if crate::rrdenoise::left_out(p) {
            return;
        }
        if crate::waterlight::left_out(p) {
            return;
        }
        if !self.bind(list, p, true) || (self.planes_due(list) && !self.bind(list, p, true)) {
            note_dropped(self.pipeline, true);
            // A stage of the structure builder that cannot be bound is a
            // dropped stage: the others stop too.
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        // (`DILIH_PASS_SIZES`) The temporal and blur passes' sizes for the frame lines.
        crate::passsize::note(self.pipeline, &p.name, x, y);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots([x, y, z]);
        }
        // Counted in threads: whole groups of them, and the program is told
        // how many of the last one run, where it asks (its `bind` set that to
        // all of them).
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let [x, y, z] = size.map_or(threads, |size| dispatch_groups(threads, size));
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name, "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, dilih_shader::emit::USER_DISPATCH_THREADS_X) {
                // SAFETY: an open list; the root signature has the word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
                // (`DILIH_BIND_FILTER`) Set outside the record.
                if let Some(g) = self.given[1].get_mut(param as usize) {
                    *g = GivenRoot::None;
                }
            }
        }
        let [x, y, z] = self.wide_dispatch(list, p, [x, y, z]);
        #[cfg(feature = "diagnostics")]
        list.pass_begin(crate::host::passtimes::Kind::Dispatch, || crate::pipeline::label(self.pipeline as This));
        // (`DILIH_DISPATCH_BARRIER=1`, a diagnostic) Every earlier shader write of the list
        // finished before this dispatch reads: tells a missing wait between passes (the ray
        // tracing builder's output read half-written) from anything else. (`DILIH_RT_BARRIER=1`)
        // Only around the title's ray-tracing builder and trace programs: before each (the
        // structures they walk finished), and before the dispatch after one (what they wrote
        // finished): with these passes reading each other's unfinished writes, lighting patches
        // faded in and out on still surfaces. The same around the structure builder's stages: a
        // stage reads what the one before it stored (the header's node count, scratch counters),
        // and with no wait the size stage answered from a header not yet written, too small, and
        // the copy sized by it ran over its neighbours.
        let tracer = (rt_barrier() && crate::pipeline::counted_name(self.pipeline as This).is_some())
            || (bvh_barrier() && crate::pipeline::is_builder(self.pipeline as This));
        let after_draw = std::mem::replace(&mut self.drew_since_dispatch, false);
        let every = match dispatch_barrier() {
            1 => true,
            2 => !after_draw,
            3 => after_draw,
            _ => false,
        };
        if every || tracer || std::mem::replace(&mut self.after_tracer, tracer) {
            crate::barscope::full(crate::barscope::Origin::Dispatch, false);
            // SAFETY: an open list.
            unsafe { list.list.ResourceBarrier(&[crate::dxr_decode::uav_barrier()]) };
        }
        #[cfg(windows)]
        if crate::hwrt::requested()
            && let Some(s) = p.stages.first()
        {
            crate::hwrt::note_dispatch(&s.translated().host.ray_queries);
        }
        // SAFETY: an open list with everything set.
        unsafe { list.list.Dispatch(x, y, z) };
        // (#127, `DILIH_DXR_SPLICE`) The host's top level of the same frame, right after the
        // title's top-level step; then the title's root signature and pipeline are set again.
        if dilih_shader::native::dxr_splice_on() && self.same_frame_top(list) {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        #[cfg(feature = "diagnostics")]
        list.pass_end();
        #[cfg(feature = "diagnostics")]
        self.walked(list, p);
        self.dispatched(p);
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
        // (`DILIH_RT_REFLECT_FILTER`: the miss program is followed for it too, `crate::reflect`.)
        if crate::reflect::on() {
            crate::reflect::note_shading(&p.name);
        }
        if let Some(role) = p.stages.first().and_then(|s| s.shader.ambient)
            && (crate::ambient::on() || (role == crate::ambient::Role::Miss && crate::reflect::on()))
        {
            let ran = self.ambient(list, p, role);
            if role == crate::ambient::Role::Resolve {
                crate::ambient::RESOLVES[usize::from(ran)].fetch_add(1, Ordering::Relaxed);
            }
            if ran {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
        }
    }

    /// (`DILIH_WIDE_SPLIT`, `crate::indirect::splits`) The groups to dispatch for the
    /// title's `groups`: more than 65,535 along X (the most D3D12 runs in a dimension) and 1
    /// along Y and Z run as rows of 65,535, the program told the title's count
    /// (`dilih_shader::emit::USER_WIDE_GROUPS_X`) to number them as the title does. Else
    /// as asked.
    fn wide_dispatch(&mut self, list: &HostList, p: &HostPipeline, groups: [u32; 3]) -> [u32; 3] {
        let [x, y, z] = groups;
        if x <= dilih_shader::emit::WIDE_ROW {
            return groups;
        }
        WIDE_DIRECT[0].fetch_add(1, Ordering::Relaxed);
        let word = compute_word(p, dilih_shader::emit::USER_WIDE_GROUPS_X);
        let (Some((param, word)), [1, 1]) = (word.filter(|_| crate::indirect::splits()), [y, z]) else {
            return groups;
        };
        WIDE_DIRECT[1].fetch_add(1, Ordering::Relaxed);
        // SAFETY: an open list; the root signature has the word.
        unsafe { list.list.SetComputeRoot32BitConstant(param, x, word) };
        // (`DILIH_BIND_FILTER`) Set outside the record.
        if let Some(g) = self.given[1].get_mut(param as usize) {
            *g = GivenRoot::None;
        }
        wide_rows(x)
    }

    /// The stand-in for the indirect light after a dispatch of `p`
    /// (`crate::ambient`). Whether it recorded anything.
    fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, DEPTH, LIGHT, MISS_DEPTH, MISS_LIGHT, MissNote, RADIANCE, Role, Views};
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        // Which surfaces the miss program's rays are of (its first root
        // constant): water's reflections are left as they are (the depth
        // here is of what lies under it).
        let layer = match role {
            Role::Miss => t
                .used
                .iter()
                .find(|u| u.root == RootType::Constants)
                .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                    Some(Root::Constants(c)) => c.first().copied(),
                    _ => None,
                })
                .unwrap_or(u32::MAX),
            _ => 0,
        };
        // The alpha layer only with DILIH_AMBIENT_SPECULAR_ALPHA=1: its pixels
        // are of transparent surfaces (glass, foam, wakes on water) and the
        // depth read is the opaque one behind them; outdoors on water that is
        // the bottom, the reflected direction is wrong and the estimate dark
        // (play session 2026-11-27: dark patches on the water around a boat).
        let alpha_too = crate::ambient::specular_alpha();
        if role == Role::Miss
            && !(layer == crate::ambient::MISS_OPAQUE || (alpha_too && layer == crate::ambient::MISS_ALPHA))
        {
            crate::ambient::note_miss(MissNote::Water);
            return false;
        }
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            // A view of a texture the title placed in its memory is a placed
            // record; its host texture is the one placed_texture names (run
            // final-3: the miss program's depth and most of its textures).
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let resource = match view {
                View::Shader(r, _) | View::Unordered(r, ..) => r,
                _ => return None,
            };
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            Some((desc, heap.gpu_handle((start + offset * 4) / 32)))
        };
        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            Role::Alpha => crate::ambient::ALPHA,
            Role::Miss => MISS_LIGHT,
        };
        // Variants of the miss program bind the rays' image and the depth at
        // other places of their tables than the one found first (run
        // final-1: 416 of 472 dispatches had "other tables"): where the
        // usual place has none, the first table entry of that kind that
        // fits (a 2D R11G11B10 image; a 2D 32-bit depth at least its size).
        // A depth-stencil texture's view of its stencil plane (formats
        // X32_TYPELESS_G8X24_UINT, X24_TYPELESS_G8_UINT, or a 2D view of plane
        // 1) is no depth: the estimate made of it puts every point far away
        // with its normal to the camera (flat floors). Seen in the capture
        // haze2: after the _ReflectiveCaustics variant 34fb51b8a0312e82 the
        // place (0,464) named #6481's stencil plane.
        // (The description's words are D3D12_SHADER_RESOURCE_VIEW_DESC's: its
        // union starts at word 4, so a 2D view's plane is word 6; word 5 is
        // its levels, which run final-3 mistook for the plane.)
        fn stencil_view(view: Option<View>) -> bool {
            let view = view.map(|v| crate::descriptor::host::placed_texture(&v).unwrap_or(v));
            match view {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |(slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4))
        };
        let depth_like = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        | DXGI_FORMAT_R24G8_TYPELESS
                        | DXGI_FORMAT_D24_UNORM_S8_UINT
                )
        };
        let scan = |kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            t.used
                .iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at((u.slot, u.table_offset_dwords)))
                .filter_map(|u| entry(kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, _)| fits(desc))
        };
        let image = match role {
            Role::Miss => entry(ResourceType::Uav, at).or_else(|| {
                scan(ResourceType::Uav, &|d| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26
                })
            }),
            _ => entry(ResourceType::Uav, at),
        };
        let usual_depth = |at: (u8, u32)| {
            if stencil_at(at) {
                static STENCIL: AtomicU64 = AtomicU64::new(0);
                if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(?role, ?at, "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)");
                }
                None
            } else {
                entry(ResourceType::Srv, at)
            }
        };
        let depth = match role {
            Role::Resolve => usual_depth(DEPTH).or_else(|| {
                let size = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                scan(ResourceType::Srv, &|d| depth_like(d) && size == Some((d.Width, d.Height)))
            }),
            Role::Miss => usual_depth(MISS_DEPTH)
                .filter(|(d, _)| {
                    image.as_ref().is_some_and(|(i, _)| {
                        d.Width.abs_diff(i.Width * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(i.Height) * 2) <= 1
                    })
                })
                .or_else(|| {
                let half = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                // The picture's depth: twice the rays' image each way (run
                // final-4: a looser match took another depth texture, which the
                // size check then refused, "another image").
                scan(ResourceType::Srv, &|d| {
                    use windows::Win32::Graphics::Dxgi::Common::{
                        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                        DXGI_FORMAT_R32G8X24_TYPELESS,
                    };
                    depth_like(d)
                        && matches!(
                            d.Format,
                            DXGI_FORMAT_R32_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT
                                | DXGI_FORMAT_R32G8X24_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        )
                        && half.is_some_and(|(w, h)| {
                            d.Width.abs_diff(w * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1
                        })
                })
            }),
            Role::Radiance | Role::Air | Role::Alpha => image,
        };
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            once!(?role, "no stand-in for the indirect light: other tables");
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
                // Once per program: what its tables hold, so one run names
                // the place of the rays' image and of the depth.
                static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                if seen.len() < 16 && !seen.contains(&p.name) {
                    seen.push(p.name.clone());
                    let held: Vec<String> = t
                        .used
                        .iter()
                        .filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Uav | ResourceType::Srv))
                        .map(|u| {
                            let at = (u.slot, u.table_offset_dwords);
                            match entry(u.kind, at) {
                                Some((d, _)) => format!(
                                    "{:?}{:?} {}x{} f{} dim{}{}",
                                    u.kind,
                                    at,
                                    d.Width,
                                    d.Height,
                                    d.Format.0,
                                    d.Dimension.0,
                                    if stencil_at(at) { " stencil" } else { "" }
                                ),
                                None => format!("{:?}{:?} -", u.kind, at),
                            }
                        })
                        .collect();
                    tracing::info!(program = %p.name, tables = %held.join("; "), "reflections stand-in: a miss program whose rays' image or depth was not found");
                }
            }
            return false;
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT.)
        let format = if role == Role::Resolve { 42 } else { 26 };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        // The miss program's image is of half the picture's size, its depth
        // (32-bit) of the whole.
        let sizes = match role {
            Role::Miss => {
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_FLOAT,
                    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
                };
                matches!(
                    seen.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_R32_FLOAT
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                ) && seen.Width >= of.Width
                    && seen.Height >= of.Height
                    && seen.Width <= of.Width * 4
            }
            _ => (seen.Width, seen.Height) == (of.Width, of.Height),
        };
        if of.Format.0 != format || !sizes || volume != matches!(role, Role::Air | Role::Alpha) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        }
        let views = Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size: [seen.Width as u32, seen.Height],
        };
        // (The stand-in's own passes only where it is on: the miss program is followed for the
        // reflections' filter too.)
        let ran = crate::ambient::on() && crate::ambient::after(list, role, &views);
        if ran && role == Role::Miss {
            crate::ambient::note_miss(MissNote::Ran(layer));
        }
        // (`DILIH_RT_REFLECT_FILTER`) With native ray tracing, the traced reflections of opaque
        // surfaces smoothed (`crate::reflect`), after the stand-in's texels if it wrote any.
        let smoothed = role == Role::Miss && layer == crate::ambient::MISS_OPAQUE && crate::reflect::after(list, &views);
        ran || smoothed
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        if !compute && !list_slots().is_empty() {
            text.push_str(&self.slots_text());
        }
        text
    }

    /// For the frame listing, after a draw whose shader `DILIH_LIST_SLOTS`
    /// names: the heap slots it will pick textures from by index, and what
    /// the title and the host hold there (one `~slot` line each), with the
    /// words they were read from (`~raw` lines, to decode offline what is
    /// not decoded here).
    ///
    /// Where the slots are, for the title's character shaders
    /// (`PS_DeferredPedTexturedNC`, from their native code): in the small
    /// buffers and constants of the draw's own table (every word of those
    /// that names a texture view gets a line); in the material record, at
    /// the byte offset the draw's constants (table 1, dword 56) hold at
    /// 0x1c, of the buffer at table 0, dword 160; and in the record at the
    /// byte offset the second root constant holds of the buffer at table 0,
    /// dword 688. A word that is a small number by chance and names a
    /// texture gets a line too.
    #[cfg(feature = "diagnostics")]
    fn slots_text(&self) -> String {
        use std::fmt::Write;
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let wanted = list_slots();
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return String::new();
        };
        let Some(stage) = p.stages.iter().find(|s| wanted.iter().any(|w| s.shader.hash.starts_with(w.as_str())))
        else {
            return String::new();
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return String::new();
        };
        let t = stage.translated();
        let mut text = String::new();
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let label = format!("s{}+{}", u.slot, u.table_offset_dwords);
            let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                let _ = write!(text, "\n    ~table {label} no view");
                continue;
            };
            let range = match &view {
                View::Constant(address, size) => Some((*address, u64::from(*size))),
                other => crate::descriptor::host::buffer_range(other),
            };
            match range {
                // A small buffer or constants: its words.
                Some((address, len)) if len <= 2048 => {
                    Self::slot_words(&mut text, heap, &label, address, len as usize);
                    if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                        let mut word = [0u8; 4];
                        if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                            material = Some(u32::from_le_bytes(word));
                        }
                    }
                }
                Some(_) => {}
                // A texture read through the table: the title slot it sits in.
                None => {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    match heap.index(table + u64::from(u.table_offset_dwords) * 4) {
                        Some(index) => text.push_str(&Self::slot_line(heap, &format!("table:{label}"), 0, index)),
                        None => {
                            let _ = write!(text, "\n    ~table {label} title=[{}]", view_state(Some(&view)));
                        }
                    }
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~material record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "M", base + at, 64);
            }
            if at + 1936 + 512 <= len {
                Self::slot_words(&mut text, heap, "M+1936", base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(words)) = self.roots_ref(false).get(usize::from(slot))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~root constants {words:08x?}: record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "G", base + at, 64);
            }
        }
        text
    }

    /// Up to 512 bytes of title memory at `address` as hex words (a `~raw`
    /// line), and a `~slot` line for every word of them that names a
    /// texture view in `heap`.
    #[cfg(feature = "diagnostics")]
    fn slot_words(text: &mut String, heap: &crate::descriptor::Heap, label: &str, address: u64, len: usize) {
        use std::fmt::Write;
        let mut bytes = vec![0u8; len.min(512) & !3];
        if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
            let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}: unreadable");
            return;
        }
        let words: Vec<u32> =
            bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}:");
        for w in &words {
            let _ = write!(text, " {w:08x}");
        }
        for (i, &index) in words.iter().enumerate() {
            let names = index != 0
                && heap
                    .handle(index)
                    .and_then(crate::descriptor::view)
                    .as_ref()
                    .is_some_and(crate::descriptor::host::is_texture_view);
            if names {
                text.push_str(&Self::slot_line(heap, label, i * 4, index));
            }
        }
    }

    /// One `~slot` line: where the slot number was read (`from`, byte
    /// `at`), what the title's heap holds in slot `index` with the state
    /// of that texture ([`view_state`]), what the host slot was made from,
    /// and what the queue of textures picked by index knows of it.
    #[cfg(feature = "diagnostics")]
    fn slot_line(heap: &crate::descriptor::Heap, from: &str, at: usize, index: u32) -> String {
        let title = heap.handle(index).and_then(crate::descriptor::view);
        let host: String = heap
            .host()
            .and_then(|h| h.describe_slot(index))
            .unwrap_or_else(|| "none".into())
            .chars()
            .take(90)
            .collect();
        let queue = match heap.host() {
            Some(h) => h.texture_slot_state(index, crate::frame::current()),
            None => "no host heap".into(),
        };
        format!(
            "\n    ~slot from={from}+{at:#x} slot={index} title=[{}] host=[{host}] queue=[{queue}]",
            view_state(title.as_ref())
        )
    }

    /// A mesh draw under `DILIH_MESH_TEST=scissor` rasterises one pixel:
    /// the scissors before it (`on`), the title's after it.
    fn mesh_scissor(&self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = RECT { left: 0, top: 0, right: 1, bottom: 1 };
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.drew_since_dispatch = true;
        self.stored_maybe();
        self.window = None;
        list.prof_mark(self.pipeline, crate::host::psoprof::Class::Mesh);
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        // (`crate::meshfall`) On a card without mesh shaders: the mesh program's compute form,
        // then the draw of what it wrote.
        if let Some(ran) = self.fallback_dispatch_mesh(list, x) {
            if !ran {
                crate::meshfall::note(crate::meshfall::DROPPED);
                list.taint_queries();
                note_dropped(self.pipeline, false);
                #[cfg(feature = "diagnostics")]
                dropped(self.pipeline);
            }
            return;
        }
        let ran = mesh_test() != 1
            && mesh_kept(self.pipeline)
            && self.prepare_for(list, false, true)
            && match list.list.cast::<ID3D12GraphicsCommandList6>() {
                Ok(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    self.mesh_scissor(list, true);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, x, &self.user);
                    }
                    // (The host takes 65,535 groups in a dimension: more is
                    // undefined there.)
                    if x > 65_535 {
                        once!(x, "a mesh dispatch of more groups than the host takes: cut");
                    }
                    #[cfg(feature = "diagnostics")]
                    list.pass_begin(crate::host::passtimes::Kind::Mesh, || crate::pipeline::label(self.pipeline as This));
                    // SAFETY: an open list with everything set.
                    unsafe { l6.DispatchMesh(x.min(65_535), 1, 1) };
                    #[cfg(feature = "diagnostics")]
                    list.pass_end();
                    self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
                    self.mesh_scissor(list, false);
                    DRAWN.fetch_add(1, Ordering::Relaxed);
                    true
                }
                Err(_) => false,
            };
        if !ran {
            list.taint_queries();
            // (`crate::meshfall`) Counted where the fallback is on: a mesh pipeline it has not
            // made (yet), and so no draw.
            if crate::meshfall::active() {
                crate::meshfall::note(crate::meshfall::DROPPED);
            }
            note_dropped(self.pipeline, false);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// The walls trace (`crate::host::walls_trace`): one log line per
    /// frame with the draws of its main pass (four or more colour targets)
    /// by scissor rectangle, and how often each of the title's culling
    /// programs was dispatched. The title clips what it draws
    /// through a window or door to that opening's rectangle while it holds
    /// the camera to be in a room (run 182, frame 1529: 1,386 draws under
    /// `531 0 1789 1337`); in a launch without the room's walls the same
    /// shot has no such rectangle (run 187, frame 1414). The line shows
    /// the frame in which that changes.
    fn walls_census(&self, p: &HostPipeline, compute: bool) {
        const CULL: [(&str, &str); 9] = [
            ("55679a0547649d0b", "tree"),
            ("89d08e561897d4e5", "tree_imposter"),
            ("9209777e8face9dd", "grass"),
            ("17af15c4015cb4b6", "prop"),
            ("fdd56d97a806bcca", "prop_nocull"),
            ("42f717f1b4d18e94", "simple"),
            ("1c4b3c0547e3e6fa", "slod"),
            ("9146291b38ea9ce1", "meshlet_args"),
            ("42683eebec081520", "depth_pyramid_cpu_occlusion"),
        ];
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{}={n}", c.1))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, c) in CULL.iter().enumerate() {
                if p.stages.iter().any(|s| s.shader.hash.as_str() == c.0) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }

    /// Which surfaces a dispatch of the reflections' miss program (`CS_RayMiss`) is of: its first
    /// root constant (`crate::ambient::MISS_OPAQUE`, `MISS_ALPHA`, then water's); `u32::MAX` if
    /// unknown.
    fn miss_layer(&self, p: &HostPipeline) -> u32 {
        p.stages
            .first()
            .map(|s| s.translated())
            .and_then(|t| t.used.iter().find(|u| u.root == RootType::Constants))
            .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                Some(Root::Constants(c)) => c.first().copied(),
                _ => None,
            })
            .unwrap_or(u32::MAX)
    }

    /// Whether this dispatch of `p` is the reflections' miss program for opaque or transparent
    /// surfaces, which is left out (`DILIH_RAYMISS_KEEP=1`: run, as before). With the rays
    /// answered as misses, nearly every ray the screen-space march does not resolve reaches it,
    /// and it gives each the sky's light: on floors seen at a grazing angle, a white grain or a
    /// frosted gloss the title's denoiser cannot smooth (the house's parquet). Left out, those
    /// rays keep what the screen-space passes found. Water's are kept: without them its
    /// reflections hold earlier frames' bytes.
    ///
    /// (`DILIH_RAYMISS_STANDIN`, on by default; `=0` turns it off) Not left out where the stand-in for
    /// reflections follows it (`DILIH_AMBIENT_SPECULAR` set; opaque surfaces, and the alpha
    /// layer with `DILIH_AMBIENT_SPECULAR_ALPHA=1`): the stand-in runs right after the miss
    /// program's dispatch (`State::ambient`), so leaving that out left it out too, and the rays
    /// the screen-space march does not resolve kept whatever the reflections' image held
    /// before, earlier frames' bytes or memory never written. With the stand-in after it, the
    /// sky the miss program puts in is replaced by the estimate (its sky share, 0 unless
    /// given), so the frosted grain does not come back.
    fn sky_miss_left_out(&self, p: &HostPipeline) -> bool {
        static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static STANDIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        // Left out with ray tracing on too (2026-12-02, run FL1): the frosted parquet showed with
        // the title's structures as well (the title's own walk, LV5): indoor reflection rays its
        // walk does not resolve reach the miss program and take the sky's light. Without it the
        // house's floor is plain wood again.
        if !(p.stages.first().is_some_and(|s| s.shader.sky_miss)
            // With native RT the rays hit real structures, so a miss is a real miss: run it there.
            && !crate::hwrt::active()
            && !*KEEP.get_or_init(|| crate::switch::on("DILIH_RAYMISS_KEEP")))
        {
            return false;
        }
        let layer = self.miss_layer(p);
        if !matches!(layer, crate::ambient::MISS_OPAQUE | crate::ambient::MISS_ALPHA) {
            return false;
        }
        let followed = *STANDIN.get_or_init(|| crate::switch::default_on("DILIH_RAYMISS_STANDIN"))
            && crate::ambient::specular_on()
            && (layer == crate::ambient::MISS_OPAQUE || crate::ambient::specular_alpha());
        !followed
    }

    /// (#127, `DILIH_DXR`) A dispatch of the builder's rehydration (LeafRehydration,
    /// DecompressHeader): the root views it reads and writes, for the mirror.
    fn note_rehydration(&self) {
        let Some(name) = crate::pipeline::counted_name(self.pipeline as This) else { return };
        if !name.starts_with("builder") {
            return;
        }
        let views: Vec<(usize, u64)> =
            self.compute.iter().enumerate().filter_map(|(slot, r)| if let Root::View(a) = r { Some((slot, *a)) } else { None }).collect();
        // Every builder program's views, by kernel, for the mirror's unreadable ones.
        crate::dxr::builder_views(&name, &views);
        if !(name.contains("LeafRehydration") || name.contains("DecompressHeader")) {
            return;
        }
        crate::dxr::rehydrated(name.contains("LeafRehydration"), &views);
        // (LeafRehydration reads its buffers' addresses at user-data byte 0x4c, past its 19
        // constants: its first two root views, which name one buffer, rewritten in place.)
        let constants: Vec<u32> = self.compute.iter().find_map(|r| if let Root::Constants(c) = r { Some(c.to_vec()) } else { None }).unwrap_or_default();
        crate::dxr::rehydration_constants(name.contains("LeafRehydration"), &constants, &views);
    }

    /// (#127, `DILIH_DXR`) A dispatch of the builder's top-level steps (ComputeInstanceBounds,
    /// SplitInstances): its constants, views and groups (`None`: indirect), for the
    /// instance count the mirror reads the instance block by.
    fn note_top_build(&self, groups: Option<[u32; 3]>) {
        let Some(name) = crate::pipeline::counted_name(self.pipeline as This) else { return };
        if !(name.contains("ComputeInstanceBounds") || name.contains("SplitInstances")) {
            return;
        }
        let views: Vec<(usize, u64)> =
            self.compute.iter().enumerate().filter_map(|(slot, r)| if let Root::View(a) = r { Some((slot, *a)) } else { None }).collect();
        let constants: Vec<u32> = self.compute.iter().find_map(|r| if let Root::Constants(c) = r { Some(c.to_vec()) } else { None }).unwrap_or_default();
        crate::dxr::top_build_dispatch(&name, &constants, &views, groups);
        // (Run D16: ComputeInstanceBounds' constant dwords 2-3 name the instance descriptions,
        // dword 6 counts them.)
        // (#127) With the same-frame top level on the title's queue, the mirror reads them only
        // to find bottom levels to list: every 8th frame is enough.
        let seldom = dilih_shader::native::dxr_splice_on() && !crate::frame::current().is_multiple_of(8);
        if name.contains("ComputeInstanceBounds")
            && !seldom
            && let (Some(&lo), Some(&hi), Some(&count)) = (constants.get(2), constants.get(3), constants.get(6))
        {
            crate::memory::note_top_instances(u64::from(lo) | u64::from(hi) << 32, count);
        }
    }

    /// (#127) After a dispatch of the builder's ComputeInstanceBounds: the host's top level of
    /// the same descriptions ([`crate::dxr_frame::record`], constant dwords 2-3 and 6). Whether
    /// it recorded anything.
    fn same_frame_top(&self, list: &HostList) -> bool {
        let Some(name) = crate::pipeline::counted_name(self.pipeline as This) else { return false };
        if !name.contains("ComputeInstanceBounds") {
            return false;
        }
        let Some(c) = self.compute.iter().find_map(|r| if let Root::Constants(c) = r { Some(c) } else { None }) else { return false };
        let (Some(&b0), Some(&b1), Some(&lo), Some(&hi), Some(&count)) = (c.first(), c.get(1), c.get(2), c.get(3), c.get(6)) else {
            return false;
        };
        // (Its view 0: where its leaves start; dword 7 their budget, split instances included.)
        let leaves = self.compute.iter().find_map(|r| if let Root::View(a) = r { Some(*a) } else { None }).unwrap_or(0);
        let budget = c.get(7).copied().unwrap_or(count);
        crate::dxr_frame::record(&list.list, u64::from(b0) | u64::from(b1) << 32, u64::from(lo) | u64::from(hi) << 32, count, leaves, budget)
    }

    /// Series S with a 1440p output (`DILIH_NATIVE_1440P=1`, set by the app
    /// when it patches the image for it): the interface composite
    /// ([`crate::streamline::interface_composite`]) is drawn in output pixels,
    /// but some screens project it against the legacy 3840x2160 interface
    /// canvas; for that draw the viewport is the canvas, so the projection
    /// lands on the 2560x1440 target. Scissor and target stay 1440p. (Port of
    /// jaxe++'s `native_frontend_viewport`.)
    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| {
            std::env::var("DILIH_NATIVE_1440P").as_deref() == Ok("1")
                && crate::console::current() == crate::console::Console::SeriesS
        }) || self.depth != 0
        {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 2560.0, 1440.0) {
            return None;
        }
        if !crate::streamline::interface_composite(crate::pipeline::host_pipeline(self.pipeline as This)?) {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        legacy_projection(&matrix).then(|| {
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| tracing::info!("the interface's legacy 4K projection drawn on the 1440p target"));
            D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport }
        })
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// Before a table entry at `handle` read as `kind` is made readable:
    /// skip it if this list made the same entry (the same descriptor bytes,
    /// read the same way) readable and nothing changed in the list since;
    /// what it does then (its views, refreshes, texture states, twins) is
    /// all done, and every change bumps the epoch.
    fn entry_begin(&mut self, list: &HostList, handle: u64, kind: ResourceType) -> EntryMemo {
        // (`DILIH_TABLE_SAME` alone: entries not read as unordered access only.)
        let same_only = table_memo() == 0 && table_same() && kind != ResourceType::Uav;
        if table_memo() == 0 && !same_only {
            return EntryMemo::Off;
        }
        // SAFETY: a descriptor slot in title memory, as `tables` reads it.
        let bytes = unsafe { (handle as *const [u64; 4]).read_unaligned() };
        let tested = TESTED_DEPTH.get();
        let key = EntryKey(handle, bytes, kind, STORES.get(), tested.0);
        let epoch = list.epoch();
        memo_count(0);
        let look = |known: Option<&mut Remembered>| match known {
            None => {
                memo_count(9);
                (false, false)
            }
            Some(known) if known.epoch != epoch => {
                memo_count(10);
                (false, false)
            }
            Some(known) => {
                if known.stands(handle) {
                    (true, known.depth)
                } else {
                    memo_count(11);
                    (false, false)
                }
            }
        };
        let (hit, depth_hit) = if memo_table::on() { memo_table::with(&key, look) } else { look(self.entry_memo.get_mut(&key)) };
        if hit {
            memo_count(1);
            self.memo_hits += 1;
            if table_memo() == 1 || same_only {
                if depth_hit {
                    TESTED_DEPTH.set((tested.0, true));
                }
                return EntryMemo::Skip(bytes);
            }
        }
        TESTED_DEPTH.set((tested.0, false));
        EntryMemo::Do { key, hit, epoch, steps: list.deferred_steps(), depth_before: tested, depth_hit }
    }

    /// After the entry of [`State::entry_begin`].
    /// The descriptor's bytes, if the entry is remembered.
    fn entry_end(&mut self, list: &HostList, memo: EntryMemo, view: Option<&crate::descriptor::View>) -> Option<[u64; 4]> {
        let EntryMemo::Do { key, hit, epoch, steps, depth_before, depth_hit } = memo else {
            return None;
        };
        let depth = TESTED_DEPTH.get().1;
        TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
        if hit {
            if list.epoch() != epoch {
                memo_count(2);
                static SAID: AtomicU64 = AtomicU64::new(0);
                if SAID.fetch_add(1, Ordering::Relaxed) < 20 {
                    tracing::warn!(
                        handle = format_args!("{:#x}", key.0),
                        kind = ?key.2,
                        stores = key.3,
                        tested = format_args!("{:#x}", key.4),
                        ?view,
                        "table memo (verify): a remembered entry's whole path changed the list"
                    );
                }
            }
            if list.deferred_steps() != steps {
                memo_count(3);
            }
            if depth != depth_hit {
                memo_count(4);
            }
        }
        let direct = memo_table::on();
        if !direct && self.entry_memo.len() >= 1 << 16 {
            self.entry_memo.clear();
        }
        // (Read before what it is a stamp of is looked up.)
        let stamp = if quick::memo_stamp() == Mode::Off { Stamp::default() } else { Stamp::now() };
        match view.and_then(memo_copy) {
            Some(seen) => {
                let remembered = Remembered { epoch: list.epoch(), depth, seen, stamp };
                if direct {
                    memo_table::insert(key, remembered);
                } else {
                    self.entry_memo.insert(key, remembered);
                }
                Some(key.1)
            }
            None => {
                memo_count(12);
                if direct {
                    memo_table::remove(&key);
                } else {
                    self.entry_memo.remove(&key);
                }
                None
            }
        }
    }

    /// [`root_view`], once per list for the same address and kind while
    /// nothing changes in the list.
    fn root_view_memo(&mut self, list: &HostList, address: u64, srv: bool) -> Option<u64> {
        if table_memo() == 0 {
            return root_view(list, address, srv);
        }
        let key = (address, u8::from(srv));
        let epoch = list.epoch();
        memo_count(5);
        let known = self.view_memo.get(&key).copied().filter(|&(e, _)| e == epoch);
        if let Some((_, gpu)) = known {
            memo_count(6);
            if table_memo() == 1 {
                return gpu;
            }
        }
        let steps = list.deferred_steps();
        let gpu = root_view(list, address, srv);
        if let Some((_, was)) = known {
            if list.epoch() != epoch || list.deferred_steps() != steps {
                memo_count(7);
            }
            if was != gpu {
                memo_count(8);
            }
        }
        if self.view_memo.len() >= 1 << 14 {
            self.view_memo.clear();
        }
        self.view_memo.insert(key, (list.epoch(), gpu));
        gpu
    }

    /// A root view's bringing up to date (`key`: address and kind) done
    /// earlier in the list with nothing changed since: true if it was, and
    /// `whole` need not run (verify: `whole` runs here, and what it changed is
    /// counted). False: the caller runs it.
    fn root_ready_memo(&mut self, list: &HostList, key: (u64, u8), whole: impl FnOnce(&HostList)) -> bool {
        if table_memo() == 0 {
            return false;
        }
        let epoch = list.epoch();
        memo_count(5);
        let known = self.view_memo.get(&key).is_some_and(|&(e, _)| e == epoch);
        if !known {
            // The caller does it: a refresh and a declared write are steps
            // of their own, no change of the epoch.
            if self.view_memo.len() >= 1 << 14 {
                self.view_memo.clear();
            }
            self.view_memo.insert(key, (epoch, None));
            return false;
        }
        memo_count(6);
        if table_memo() == 2 {
            let steps = list.deferred_steps();
            whole(list);
            if list.epoch() != epoch || list.deferred_steps() != steps {
                memo_count(7);
            }
        }
        true
    }

    /// The descriptor's bytes, if the entry was passed over as remembered, or
    /// is remembered now.
    fn table_entry(&mut self, list: &HostList, u: &UsedResource, compute: bool) -> Option<[u64; 4]> {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            self.untold(u.kind);
            return None;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let memo = self.entry_begin(list, handle, u.kind);
        if let EntryMemo::Skip(bytes) = memo {
            return Some(bytes);
        }
        let view = self.table_entry_whole(list, u, handle);
        if view.is_none() {
            self.untold(u.kind);
        }
        self.entry_end(list, memo, view.as_ref())
    }

    /// (`DILIH_INDIRECT_BATCH=4`) An entry of `kind` was not gone through: if it is a view of
    /// unordered access of a storing stage, what the stage writes there was declared nowhere.
    fn untold(&mut self, kind: ResourceType) {
        if kind == ResourceType::Uav && STORES.get() {
            self.views_untold = true;
        }
    }

    /// An entry of a table made afresh, whose slots another draw of the list
    /// had made: as [`State::table_entry`], without the title's own slot.
    fn fresh_entry(&mut self, list: &HostList, u: &UsedResource, table: u64) -> Option<[u64; 4]> {
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let memo = self.entry_begin(list, handle, u.kind);
        if let EntryMemo::Skip(bytes) = memo {
            return Some(bytes);
        }
        let view = crate::descriptor::view(handle);
        match &view {
            Some(view) => readable(list, u.kind, view, handle),
            None => self.untold(u.kind),
        }
        self.entry_end(list, memo, view.as_ref())
    }

    /// The entries of tables used in place, those of the slots `fresh` left
    /// out, in the order the program declares them. With
    /// `DILIH_TABLE_GROUPS`, the entries of a table all known ready are passed
    /// over together, each as long as the list has not changed since they were
    /// found so: an entry of another table in between may move a texture one
    /// of them reads, and then it is gone through as it would have been.
    fn direct_entries(&mut self, list: &HostList, plan: &TablePlan, compute: bool, fresh: &[u64; 4]) {
        let mode = quick::table_groups();
        let in_place = |group: &TableGroup| fresh[usize::from(group.slot / 64)] & (1u64 << (group.slot % 64)) == 0;
        if mode == Mode::Off {
            for &(g, e) in &plan.direct {
                let group = &plan.groups[g];
                if in_place(group) {
                    #[cfg(feature = "diagnostics")]
                    TableSplit::count(1);
                    self.table_entry(list, &group.entries[e], compute);
                }
            }
            return;
        }
        let (epoch, stamp) = (list.epoch(), Stamp::now());
        let (began, hits) = (quick::began(), self.memo_hits);
        let mut bytes = std::mem::take(&mut self.group_bytes);
        bytes.clear();
        bytes.resize(plan.direct.len(), [0; 4]);
        let mut looks = [GroupLook::default(); GROUP_LOOKS];
        for &(g, e) in &plan.direct {
            let group = &plan.groups[g];
            if !in_place(group) {
                continue;
            }
            #[cfg(feature = "diagnostics")]
            TableSplit::count(1);
            let mut look = looks.get_mut(g).filter(|_| group.entries.len() > 1);
            if let Some(look) = &mut look {
                if !look.asked {
                    look.asked = true;
                    look.ready = true;
                    look.known = self.group_look(compute, group, false, epoch, stamp);
                }
                if let Some(depth) = look.known
                    && mode == Mode::On
                    && list.epoch() == epoch
                {
                    if depth {
                        TESTED_DEPTH.set((TESTED_DEPTH.get().0, true));
                    }
                    continue;
                }
            }
            let before = TESTED_DEPTH.get();
            TESTED_DEPTH.set((before.0, false));
            // (Verify: passed over, as a group known ready is?)
            let passed = self.memo_hits;
            let done = self.table_entry(list, &group.entries[e], compute);
            let depth = TESTED_DEPTH.get().1;
            TESTED_DEPTH.set((before.0, before.1 || depth));
            let Some(look) = look else { continue };
            look.depth |= depth;
            look.one_by_one |= true;
            match done {
                Some(of) => bytes[group.before + e] = of,
                None => look.ready = false,
            }
            if look.known.is_some() && list.epoch() == epoch && self.memo_hits == passed {
                quick::differed(quick::c::GROUPS_BAD, stamp, format_args!("a table's entry was not passed over: {:?}", group.entries[e]));
            }
        }
        if list.epoch() == epoch {
            for (look, group) in looks.iter().zip(&plan.groups).filter(|(look, _)| look.asked && look.one_by_one && look.ready) {
                if let Some(known) = look.known
                    && known != look.depth
                {
                    quick::differed(quick::c::GROUPS_BAD, stamp, format_args!("a table's entries read the tested depth otherwise"));
                }
                let of = &bytes[group.before..group.before + group.entries.len()];
                self.group_note(compute, group, false, (epoch, stamp), look.depth, of);
            }
        }
        // (For the line: of one table alone, passed over one way or the other.)
        if began.is_some() {
            let mut tables = plan.groups.iter().filter(|g| in_place(g));
            if let (Some(one), None) = (tables.next(), tables.next()) {
                if self.memo_hits - hits == one.entries.len() as u64 {
                    quick::timed(quick::c::T_ENTRIES, began);
                } else if looks.iter().any(|l| l.known.is_some() && !l.one_by_one) {
                    quick::timed(quick::c::T_WHOLE, began);
                }
            }
        }
        self.group_bytes = bytes;
    }

    /// The group `group` as this draw reads it (`rest`: without its constant
    /// buffers).
    fn group_key(&self, compute: bool, group: &TableGroup, rest: bool) -> Option<quick::GroupKey> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(group.slot)) else {
            return None;
        };
        let shape = if rest { group.shape_rest } else { group.shape };
        Some(quick::GroupKey { table, shape, stores: STORES.get(), tested: TESTED_DEPTH.get().0 })
    }

    /// (`DILIH_TABLE_GROUPS`) Whether every entry of `group` is known to be
    /// readable at `epoch` with nothing to do, by its descriptors' bytes as
    /// they are now: then whether one reads the tested depth target.
    fn group_look(&self, compute: bool, group: &TableGroup, rest: bool, epoch: u64, stamp: Stamp) -> Option<bool> {
        let key = self.group_key(compute, group, rest)?;
        quick::count(quick::c::GROUPS, 1);
        // SAFETY: descriptor slots in title memory, as `entry_begin` reads them.
        let now = |u: &UsedResource| unsafe { ((key.table + u64::from(u.table_offset_dwords) * 4) as *const [u64; 4]).read_unaligned() };
        let known = if rest {
            self.groups.look(&key, epoch, stamp, group.rest().map(now))
        } else {
            self.groups.look(&key, epoch, stamp, group.entries.iter().map(now))
        };
        if known.is_some() {
            quick::count(quick::c::GROUPS_WHOLE, 1);
            quick::count(quick::c::GROUPS_ENTRIES, if rest { group.rest } else { group.entries.len() } as u64);
        }
        known
    }

    fn group_note(&mut self, compute: bool, group: &TableGroup, rest: bool, when: (u64, Stamp), depth: bool, bytes: &[[u64; 4]]) {
        if let Some(key) = self.group_key(compute, group, rest) {
            self.groups.note(key, when.0, when.1, depth, bytes);
        }
    }

    /// The entries but constant buffers of a table made afresh earlier in the
    /// list, made readable again (with `DILIH_TABLE_GROUPS` together, as
    /// [`State::direct_entries`]).
    fn fresh_entries(&mut self, list: &HostList, group: &TableGroup, table: u64, compute: bool) {
        let mode = quick::table_groups();
        if mode == Mode::Off || group.rest < 2 {
            for u in group.rest() {
                self.fresh_entry(list, u, table);
            }
            return;
        }
        let (epoch, stamp) = (list.epoch(), Stamp::now());
        let began = quick::began();
        let known = self.group_look(compute, group, true, epoch, stamp);
        if let Some(depth) = known
            && mode == Mode::On
        {
            if depth {
                TESTED_DEPTH.set((TESTED_DEPTH.get().0, true));
            }
            return quick::timed(quick::c::T_WHOLE, began);
        }
        let mut bytes = std::mem::take(&mut self.group_bytes);
        bytes.clear();
        let before = TESTED_DEPTH.get();
        TESTED_DEPTH.set((before.0, false));
        let passed = self.memo_hits;
        for u in group.rest() {
            bytes.extend(self.fresh_entry(list, u, table));
        }
        let depth = TESTED_DEPTH.get().1;
        TESTED_DEPTH.set((before.0, before.1 || depth));
        let all_passed = self.memo_hits - passed == group.rest as u64;
        if all_passed {
            quick::timed(quick::c::T_ENTRIES, began);
        }
        if let Some(was) = known
            && (!all_passed || was != depth)
        {
            quick::differed(quick::c::GROUPS_BAD, stamp, format_args!("a reused table's entries were not all passed over"));
        }
        if list.epoch() == epoch && bytes.len() == group.rest {
            self.group_note(compute, group, true, (epoch, stamp), depth, &bytes);
        }
        self.group_bytes = bytes;
    }

    fn table_entry_whole(&self, list: &HostList, u: &UsedResource, handle: u64) -> Option<crate::descriptor::View> {
        let heap = self.heap_of(handle)?;
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return None;
        };
        let view = host.mirror(index, handle, true)?;
        readable(list, u.kind, &view, handle);
        // Up to date by this draw: not the texture pass's to make.
        if crate::descriptor::host::is_texture_view(&view) {
            host.texture_slot_tabled(index, true);
        } else {
            host.slot_tabled(index);
        }
        Some(view)
    }

    /// The descriptors a shader reads through tables. Tables holding a
    /// constant buffer are made afresh for the draw in dynamic slots, with
    /// the constant data copied to upload memory when the list is
    /// submitted: the host wants constant buffers 256-byte aligned, the
    /// console only 16. Returns those tables' new byte offsets by root
    /// parameter; the other tables' slots are made from the title's.
    ///
    /// Within a list, the same table holding the same descriptors is made
    /// once: its constant data is copied at submission either way, and the
    /// big tables the world binds would otherwise take hundreds of slots per
    /// draw, wrapping the dynamic slots onto lists not yet submitted.
    pub(crate) fn tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
    ) -> Few<(u8, u32), 16> {
        let nulled_before = crate::descriptor::host::null_twins_here();
        let mut ts = TableSplit::begin();
        let mut fresh = [0u64; 4];
        let selected_slot = |mask: &[u64; 4], slot: u8| mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0;
        let cbv_direct = crate::heap_twin::cbv_direct();
        for group in &plan.groups {
            let slot = group.slot;
            // (`DILIH_CBV_ALIGN`) A table whose constant buffers all bind in the
            // graphics heap's mirror is used from the title's heap like others.
            let cbvs_rebuilt = group.has_cbv
                && !(cbv_direct
                    && matches!(self.roots_ref(compute).get(usize::from(slot)), Some(&Root::Table(table)) if cbvs_in_mirror(group, table)));
            if group.has_cbv && cbv_direct {
                crate::heap_twin::table_counted(cbvs_rebuilt);
            }
            let needs_snapshot = cbvs_rebuilt
                || match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => self.heap_of(table).is_some_and(|heap| {
                        heap.host()
                            .is_some_and(|host| group.needs_snapshot(heap, host.count(), table))
                    }),
                    _ => false,
                };
            if needs_snapshot {
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            }
        }
        // A table with a 16-bit float or signed buffer view at a place the shader moves
        // halves through is made afresh too, with that view in the unsigned format of the
        // same layout (`descriptor::host::half_view`); the title's own slot keeps the
        // title's format for the shaders that read it as floats.
        let half: Vec<(u8, u32)> = HALF_PLACES.with_borrow(|h| h.clone());
        for &(slot, at) in &half {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let Some(view) = crate::descriptor::view(table + u64::from(at) * 4) else {
                continue;
            };
            if crate::descriptor::host::half_view(&view).is_some() {
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            } else if let Some(format) = crate::descriptor::host::half_inexact(&view) {
                once!(
                    format,
                    "a shader moves a buffer's 16-bit channels as integers through a view whose values the console converts: they are read and written unconverted"
                );
            }
        }
        #[cfg(feature = "diagnostics")]
        ts.lap(0);
        self.direct_entries(list, plan, compute, &fresh);
        #[cfg(feature = "diagnostics")]
        ts.lap(1);
        let mut made = Few::default();
        for group in &plan.groups {
            #[cfg(feature = "diagnostics")]
            ts.lap(6);
            let slot = group.slot;
            if !selected_slot(&fresh, slot) {
                continue;
            }
            // (`views_untold`: a storing stage's views of unordered access not gone through.)
            let untold = group.has_uav && STORES.get();
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                self.views_untold |= untold;
                continue;
            };
            let Some(heap) = self.heap_of(table) else {
                self.views_untold |= untold;
                continue;
            };
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                self.views_untold |= untold;
                continue;
            }
            let Some(host) = heap.host() else {
                self.views_untold |= untold;
                continue;
            };
            let mut selected: Vec<u32> = group
                .indexed
                .iter()
                .map(|index| {
                    let constant = self.user_value(
                        compute,
                        index.constant_slot,
                        RootType::Constants,
                        index.constant_dword,
                    );
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                })
                .collect();
            selected.sort_unstable();
            selected.dedup();
            let n = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, "fresh descriptor table exceeds the available span");
                self.views_untold |= untold;
                continue;
            }
            // The table and what its entries hold (record words).
            let key = {
                let mut h = RecordHash::default();
                for k in 0..n {
                    let at = table + u64::from(k) * 32;
                    // SAFETY: a descriptor slot in title memory.
                    h.add(unsafe { (at as *const [u32; 3]).read_unaligned() });
                }
                // A table made with unsigned twins is another table.
                let twins = half.iter().any(|&(s, _)| s == slot);
                (table, n, if twins { h.0 ^ 0x9e37_79b9_7f4a_7c15 } else { h.0 })
            };
            // (`DILIH_LIST_REPEAT_COUNT`: what this recording was translated from beside its words.)
            crate::listrepeat::input(n, key.2);
            #[cfg(feature = "diagnostics")]
            ts.lap(4);
            // Who reads of it, and as what, as far as [`readable`] goes by it.
            let reader = (std::ptr::from_ref(plan) as usize, plan.direct.len(), STORES.get(), TESTED_DEPTH.get().0);
            if let Some(known) = self.fresh_tables.get_mut(&key) {
                if known.part != self.part {
                    cut_tables::COUNTS[1].fetch_add(1, Ordering::Relaxed);
                }
                let first = known.first;
                // Slots this program reads that the table was made without: made
                // now (verify: only noted, the table has all).
                let mut fill: Vec<u32> = Vec::new();
                if table_named_only() != 0
                    && let Some(built) = known.built.as_mut()
                {
                    let mut spare = Vec::new();
                    let need: &[u32] = match named_need(group, n) {
                        Some(need) => need,
                        None => upto::upto(n, &mut spare),
                    };
                    let missing: Vec<u32> = need.iter().copied().filter(|&k| !built.has(k)).collect();
                    if !missing.is_empty() {
                        for &k in &missing {
                            built.set(k);
                        }
                        named_count(1, 1);
                        named_count(2, missing.len() as u64);
                        if table_named_only() == 1 {
                            fill = missing;
                        }
                    }
                }
                if !fill.is_empty() {
                    let title_first = heap.index(table).filter(|first| first + n <= host.count());
                    self.build_slots(list, heap, host, table, first, slot, group, &selected, &half, title_first, &fill, &mut ts);
                }
                let Some(known) = self.fresh_tables.get_mut(&key) else {
                    self.views_untold |= untold;
                    continue;
                };
                if table_named_only() == 2
                    && let Some(built) = known.built.as_ref()
                {
                    // Every slot this program names ready, whatever path follows.
                    let short = match named_need(group, n) {
                        Some(need) => need.iter().filter(|&&k| !built.has(k)).count(),
                        None => (0..n).filter(|&k| !built.has(k)).count(),
                    };
                    named_count(3, short as u64);
                }
                // This reader had it brought up to date, and nothing in the
                // list changed since: nothing to do again.
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once
                    && known.epoch == list.epoch()
                    && let Some((_, depth)) = known.ready.iter().find(|(r, _)| *r == reader)
                {
                    if *depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    made.push((slot, first * 32));
                    #[cfg(feature = "diagnostics")]
                    {
                        TableSplit::count(2);
                        ts.lap(2);
                    }
                    continue;
                }
                let depth_before = TESTED_DEPTH.get();
                TESTED_DEPTH.set((depth_before.0, false));
                self.fresh_entries(list, group, table, compute);
                for k in selected {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = crate::descriptor::view(handle)
                        && let Some(kind) = view_kind(&view)
                    {
                        readable(list, kind, &view, handle);
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once && let Some(known) = self.fresh_tables.get_mut(&key) {
                    // (The epoch as it is now: what this changed itself it
                    // need not do again.)
                    let epoch = list.epoch();
                    if known.epoch != epoch {
                        known.epoch = epoch;
                        known.ready.clear();
                    }
                    if known.ready.len() < 16 {
                        State::spare_for(&mut self.spare_ready, known);
                        known.ready.push((reader, depth));
                    }
                }
                made.push((slot, first * 32));
                #[cfg(feature = "diagnostics")]
                {
                    TableSplit::count(3);
                    ts.lap(3);
                }
                continue;
            }
            let Some(first) = self.slab.take(
                slab::dynamic_slab(),
                std::ptr::from_ref(heap) as usize,
                n,
                |k| host.dynamic(k),
                |k| {
                    host.dynamic(k).or_else(|| crate::host::tables_early::slots(|| host.dynamic(k)))
                },
                &mut self.dynamic,
            ) else {
                // No room: the draw must not run with the title's own
                // offsets (slots never made for it); `bind` drops it.
                crate::tablerepeat::refused();
                made.push((slot, u32::MAX));
                continue;
            };
            #[cfg(feature = "diagnostics")]
            {
                ts.lap(4);
                TableSplit::count(4);
                if crate::copystep::list_meter() && !self.fresh_contents.insert((key.1, key.2)) {
                    TableSplit::count(7);
                }
                if crate::copystep::list_meter() {
                    cross_frame_seen(table, n, key.2);
                    // (b) Slots the program names (its used-resource list and
                    // the ones picked by a root constant) against those built.
                    let named = (0..n).filter(|&k| group.entry(k).is_some() || selected.binary_search(&k).is_ok()).count() as u64;
                    let i = if group.indexed.is_empty() { 0 } else { 3 };
                    NAMED[i].fetch_add(1, Ordering::Relaxed);
                    NAMED[i + 1].fetch_add(u64::from(n), Ordering::Relaxed);
                    NAMED[i + 2].fetch_add(named, Ordering::Relaxed);
                }
                // (What the meter itself compares with the frame before: it
                // takes one lock of all threads and reads every view.)
                ts.lap(5);
            }
            // The slots made (as if, verify).
            let built = match named_need(group, n) {
                Some(need) if table_named_only() != 0 => {
                    let mut bits = Bits::new(n);
                    for &k in need {
                        bits.set(k);
                    }
                    named_count(6, 1);
                    // (Verify) What the code reads past the table's slots (never
                    // made, as before), and what it reads that the used-resource
                    // list does not name.
                    if table_named_only() == 2
                        && let Some(named) = &group.named
                    {
                        named_count(4, named.iter().filter(|&&k| k >= n).count() as u64);
                        named_count(5, need.iter().filter(|&&k| group.entry(k).is_none()).count() as u64);
                        named_count(0, u64::from(n) - need.len() as u64);
                    }
                    Some(bits)
                }
                _ => None,
            };
            named_count(7, 1);
            // (Its slots are the list's already: `slab::Slab::take`.)
            self.fresh_tables.insert(key, FreshTable { first, part: self.part, epoch: 0, ready: Vec::new(), built });
            // The title's own slots of this table: what the draw reads of
            // them it brings up to date here, in the dynamic slots.
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            // They are such a table's, whatever they hold. (Of a big one,
            // which may lie over slots shaders pick by index, only the ones
            // the shader names.)
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            let mut spare = Vec::new();
            let ks: &[u32] = match named_need(group, n) {
                Some(need) if table_named_only() == 1 => {
                    named_count(0, u64::from(n) - need.len() as u64);
                    need
                }
                _ => upto::upto(n, &mut spare),
            };
            // (`DILIH_TABLE_REPEAT_COUNT`, a count: how much of it an earlier table held.)
            if crate::tablerepeat::on() {
                self.count_rebuilt(heap, host.count(), table, group, &half, ks);
            }
            self.build_slots(list, heap, host, table, first, slot, group, &selected, &half, title_first, ks, &mut ts);
            // (`DILIH_TABLE_NAMED_ONLY=1`) The slots left as they are: of a
            // big table, a texture view's title slot is a table's all the
            // same, as building it says (`texture_slot_tabled`, not read).
            if ks.len() as u32 != n
                && n > 64
                && let Some(title) = title_first
            {
                for k in (0..n).filter(|k| ks.binary_search(k).is_err()) {
                    if crate::descriptor::view(table + u64::from(k) * 32).is_some_and(|v| crate::descriptor::host::is_texture_view(&v)) {
                        host.texture_slot_tabled(title + k, false);
                    }
                }
            }
            made.push((slot, first * 32));
            #[cfg(feature = "diagnostics")]
            ts.lap(10);
        }
        #[cfg(feature = "diagnostics")]
        ts.lap(6);
        crate::descriptor::host::null_twins_after(nulled_before, self.pipeline);
        made
    }

    /// The number of this recording of the list (never 0), given at its first
    /// new table and until its tables are given back.
    fn recording_id(&mut self) -> u64 {
        if self.recording == 0 {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
        }
        self.recording
    }

    /// The slots `ks` of the table at `table` made afresh at dynamic slot
    /// `first` (`State::tables`): views copied or made, and what the draw
    /// reads of them made readable.
    #[allow(clippy::too_many_arguments)]
    fn build_slots(
        &mut self,
        list: &HostList,
        heap: &'static crate::descriptor::Heap,
        host: &'static crate::descriptor::host::HostHeap,
        table: u64,
        first: u32,
        slot: u8,
        group: &TableGroup,
        selected: &[u32],
        half: &[(u8, u32)],
        title_first: Option<u32>,
        ks: &[u32],
        #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))] ts: &mut TableSplit,
    ) {
        let list_views = crate::descriptor::host::list_views();
        let recording = self.recording_id();
        #[cfg(feature = "diagnostics")]
        ts.lap(4);
        let batching = crate::descriptor::host::list_batch() || crate::descriptor::host::list_hold();
        let mut batch = std::mem::take(&mut self.copy_batch);
        batch.now = !crate::descriptor::host::list_batch();
        // The whole range unless `ks` says otherwise
        // (`DILIH_TABLE_NAMED_ONLY`): a shader may index past the entries
        // its used-resource list names (descriptor arrays).
        for &k in ks {
            #[cfg(feature = "diagnostics")]
            {
                TableSplit::count(5);
                ts.lap(10);
            }
            #[cfg(feature = "diagnostics")]
            let new_before = crate::descriptor::host::LISTED_NEW.get();
            let index = first + k;
            // A view this list has made before: its descriptor copied,
            // and nothing more if nothing changed in the list since.
            if list_views
                && !half.contains(&(slot, k * 8))
                && let Some(words) = crate::descriptor::record_at(table + u64::from(k) * 32)
                && let Some(mut listed) = if batching {
                    host.make_listed_batched(recording, words, index, &mut batch)
                } else {
                    host.make_listed(recording, words, index)
                }
            {
                #[cfg(feature = "diagnostics")]
                ts.lap(7);
                let kind = group
                    .entry(k)
                    .map(|u| u.kind)
                    .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                let was = (listed.ready, listed.tabled, listed.plain);
                if let Some(kind) = kind {
                    let tested = TESTED_DEPTH.get();
                    // A view of an aliased texture is not known ready by the
                    // epoch: its copy follows the source's writes
                    // (`crate::texture::alias`).
                    let alias_view = if kind == ResourceType::Srv
                        && list_alias_exact()
                        && listed.ready.0 == list.epoch()
                        && listed.ready.1 == tested.0
                    {
                        listed_alias(recording, words, &mut listed)
                    } else {
                        None
                    };
                    if let Some(view) = alias_view {
                        let (epoch, steps) = (list.epoch(), list.deferred_steps());
                        TESTED_DEPTH.set((tested.0, false));
                        readable(list, kind, &view, 0);
                        let depth = TESTED_DEPTH.get().1;
                        TESTED_DEPTH.set((tested.0, tested.1 || depth));
                        LIST_ALIAS[0].fetch_add(1, Ordering::Relaxed);
                        if list.epoch() != epoch || list.deferred_steps() != steps {
                            // The skip would have read stale texels.
                            LIST_ALIAS[1].fetch_add(1, Ordering::Relaxed);
                            listed.ready = (list.epoch(), tested.0, depth);
                            static SAID: AtomicU64 = AtomicU64::new(0);
                            if SAID.fetch_add(1, Ordering::Relaxed) < 30 {
                                #[cfg(feature = "diagnostics")]
                                let pipeline = crate::pipeline::label(self.pipeline as This);
                                #[cfg(not(feature = "diagnostics"))]
                                let pipeline = "";
                                tracing::warn!(
                                    view = %alias_label(&view),
                                    %pipeline,
                                    "an aliased texture's copy redone where the list's views took it as ready (DILIH_LIST_ALIAS_EXACT): without it this draw reads the copy as it was"
                                );
                            }
                        }
                    } else if kind == ResourceType::Srv && listed.ready.0 == list.epoch() && listed.ready.1 == tested.0 {
                        if listed.ready.2 {
                            TESTED_DEPTH.set((tested.0, true));
                        }
                    } else {
                        // The same entry made readable earlier in the list,
                        // nothing changed since.
                        let handle = table + u64::from(k) * 32;
                        let memo = if table_memo_slots() { self.entry_begin(list, handle, kind) } else { EntryMemo::Off };
                        let view = if matches!(memo, EntryMemo::Skip(_)) {
                            None
                        } else {
                            let view = crate::descriptor::host::listed_view(recording, words, &listed);
                            if view.is_none() {
                                self.untold(kind);
                            }
                            view
                        };
                        if let Some(view) = view {
                            let _ = crate::residency::take_staging_deferred();
                            let tested = TESTED_DEPTH.get();
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view, 0);
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv && !crate::residency::take_staging_deferred() {
                                listed.ready = (list.epoch(), tested.0, depth);
                            }
                            self.entry_end(list, memo, Some(&view));
                        }
                    }
                }
                #[cfg(feature = "diagnostics")]
                ts.lap(8);
                if let Some(title) = title_first
                    && listed.texture
                    && listed.tabled != Some((title + k, kind.is_some()))
                {
                    listed.tabled = Some((title + k, kind.is_some()));
                    host.texture_slot_tabled(title + k, kind.is_some());
                    if kind.is_some() {
                        host.mirror_after(list, title + k, table + u64::from(k) * 32);
                    }
                }
                if was != (listed.ready, listed.tabled, listed.plain) {
                    crate::descriptor::host::note_listed(recording, words, listed);
                }
                #[cfg(feature = "diagnostics")]
                {
                    TableSplit::count(6);
                    if crate::descriptor::host::LISTED_NEW.get() != new_before {
                        TableSplit::count(8);
                    }
                    ts.lap(9);
                }
                continue;
            }
            let used = group.entry(k);
            match crate::descriptor::view(table + u64::from(k) * 32) {
                Some(View::Constant(address, size)) => {
                    let slot = (std::ptr::from_ref(heap) as usize, index);
                    // (`DILIH_CONST_DEDUP`) Perhaps an earlier view's scratch and fill.
                    let Some((buffer, gpu)) = list.table_constants(address as *const u8, size as usize, slot) else {
                        host.make_null(index);
                        continue;
                    };
                    host.constant_at(index, &buffer, gpu, size);
                }
                Some(view) => {
                    // The unsigned twin where the shader moves halves.
                    let twin = if half.contains(&(slot, k * 8)) {
                        crate::descriptor::host::half_view(&view)
                    } else {
                        None
                    };
                    match twin {
                        Some(twin) => {
                            HALF_VIEWS_SHOWN.fetch_add(1, Ordering::Relaxed);
                            host.make_at(index, &twin);
                        }
                        None => host.make_at(index, &view),
                    }
                    let kind = used.map(|u| u.kind).or_else(|| {
                        selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                    });
                    if let Some(kind) = kind {
                        let handle = table + u64::from(k) * 32;
                        let memo = if table_memo_slots() { self.entry_begin(list, handle, kind) } else { EntryMemo::Off };
                        if !matches!(memo, EntryMemo::Skip(_)) {
                            readable(list, kind, &view, 0);
                            self.entry_end(list, memo, Some(&view));
                        }
                    }
                    // The title's slot is a table's: out of the queue
                    // of textures picked by index if the draw read it
                    // (its texture is up to date now), and made in
                    // place as the texture pass would have made it,
                    // for a shader that picks it by index all the same.
                    if let Some(title) = title_first
                        && crate::descriptor::host::is_texture_view(&view)
                    {
                        host.texture_slot_tabled(title + k, kind.is_some());
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                }
                None => {
                    host.make_null(index);
                    if let Some(u) = used {
                        once!(slot, "a table entry without a view");
                        self.untold(u.kind);
                    }
                }
            }
        }
        if batching {
            crate::descriptor::host::flush_copies(&mut batch);
            for resource in batch.keep.drain(..) {
                list.keep(&resource);
            }
        }
        self.copy_batch = batch;
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        self.drew_since_dispatch = true;
        self.stored_maybe();
        self.window = None;
        list.prof_mark(self.pipeline, crate::host::psoprof::Class::Draw);
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        // (`DILIH_SHARPEN`) The frame sharpened in front of the title's interface composite
        // (`crate::sharpen`), before the copy frame generation takes there. Our pass set its
        // own view heap, compute root signature and pipeline: the draw's bind sets the
        // title's again.
        if vertices == 3 && instances == 1 && crate::sharpen::early() && self.sharpen_before_interface(list) {
            self.host_pipeline = 0;
            self.host_roots = [0; 2];
            self.given = [Vec::new(), Vec::new()];
            self.host_heaps = [0; 2];
            self.host_heaps_set = false;
        }
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        // (`DILIH_IA_FILTER`) The expansion sets slots on their own: they no
        // longer hold what the draw's own call gave them.
        if ready && rects {
            self.ia.forget_vertex();
        }
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(feature = "diagnostics")]
            list.pass_begin(crate::host::passtimes::Kind::Draw, || crate::pipeline::label(self.pipeline as This));
            let frontend = if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None };
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            list.pass_end();
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            list.taint_queries();
            note_dropped(self.pipeline, false);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    /// With frame generation (`crate::streamline`), before a draw into one
    /// colour target without depth: if the target is one the title presents,
    /// the draw is told there, where the colour without the interface is
    /// copied in front of the title's interface composite. `triangle`: one
    /// triangle, one instance (the composite's shape). Only copies and
    /// barriers are recorded; the target is moved back to a render target by
    /// the draw's own preparation.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::streamline::before_target_draw(list, target as This, p, triangle);
    }

    /// (`DILIH_SHARPEN`) Before a draw of one triangle into one target without depth: the
    /// frame sharpened in place if the draw is the title's interface composite into a texture
    /// it presents (`crate::sharpen::before_interface`). Whether the pass was recorded.
    fn sharpen_before_interface(&self, list: &HostList) -> bool {
        if self.depth != 0 {
            return false;
        }
        let &[target] = self.targets.as_slice() else {
            return false;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        !p.compute && !p.mesh && crate::sharpen::before_interface(list, target as This, p)
    }

    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangle vertices outside their buffer");
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from, n * 3 * stride, move || {
                // The vertices are read through the kernel, at submission; in
                // place only if that fails, with no change of mapping under
                // the read (see `crate::watch::title_memory_reading`): while
                // the world streams a change is under way most of the time,
                // and this is the thread that submits.
                let mut read = vec![0u8; n * 3 * stride];
                let held = (!crate::host::read_into(from as *const u8, &mut read)).then(crate::watch::title_memory_reading);
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded) and the scratch memory is the list's.
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            // (`DILIH_IA_FILTER`: the caller forgets what the draw's own call gave the slots.)
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        self.drew_since_dispatch = true;
        self.stored_maybe();
        self.window = None;
        list.prof_mark(self.pipeline, crate::host::psoprof::Class::Draw);
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, false);
        }
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("indexed rectangles not drawn");
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(feature = "diagnostics")]
            list.pass_begin(crate::host::passtimes::Kind::Draw, || crate::pipeline::label(self.pipeline as This));
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            #[cfg(feature = "diagnostics")]
            list.pass_end();
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            list.taint_queries();
            note_dropped(self.pipeline, false);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Shaders that can write buffers were recorded: arguments may be others
    /// from here on.
    fn buffers_written(&mut self) {
        match &mut self.batch {
            Some(batch) if batches() >= 2 => batch.wrote = true,
            batch => *batch = None,
        }
    }

    /// A dispatch of `p` was recorded ([`State::buffers_written`], or with
    /// `DILIH_INDIRECT_BATCH=4` [`State::stores_told`]).
    fn dispatched(&mut self, p: &HostPipeline) {
        if !self.stores_told(p) {
            self.buffers_written();
        }
    }

    /// With `DILIH_INDIRECT_BATCH=4`: a dispatch or draw of `p` was recorded whose shaders
    /// may store to buffers. Whether the open batch stays open past it (true: the caller does
    /// nothing more): only if all it can store goes through views the list was told of when it
    /// was bound ([`stores_declared`]), and the bind went through all of them
    /// ([`State::views_untold`]); what it may have written is then known by address when a
    /// record is asked for. Else the batch ends here.
    fn stores_told(&mut self, p: &HostPipeline) -> bool {
        if batches() != 4 {
            return false;
        }
        if !self.views_untold && stores_declared(p, crate::pipeline::is_builder(self.pipeline as This)) {
            if let Some(batch) = &mut self.batch {
                batch.wrote = true;
                BATCH_TOLD[0].fetch_add(1, Ordering::Relaxed);
                if heap_reads_declared() && picks_views(p) {
                    BATCH_TOLD[2].fetch_add(1, Ordering::Relaxed);
                }
            }
        } else {
            if self.batch.is_some() {
                BATCH_TOLD[1].fetch_add(1, Ordering::Relaxed);
            }
            self.batch = None;
        }
        true
    }

    /// A draw with the pipeline `p` was recorded (as [`State::buffers_written`]
    /// if its shaders can store to buffers; with `DILIH_INDIRECT_BATCH=4` a
    /// known pipeline's stores are told apart by address if they are all declared).
    fn drew(&mut self, p: Option<&HostPipeline>) {
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) && !p.is_some_and(|p| self.stores_told(p)) {
            self.batch = None;
        }
    }

    /// (`DILIH_BARRIER_MERGE`, `DILIH_QUIET_WAITS`) A draw was recorded: its shaders may store.
    fn stored_maybe(&mut self) {
        if (self.uav_clean || self.quiet_since_wait)
            && crate::pipeline::host_pipeline(self.pipeline as This).is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores))
        {
            self.uav_clean = false;
            self.quiet_since_wait = false;
        }
    }

    /// (`DILIH_QUIET_WAITS`) Something that may write was recorded: the next full wait has
    /// something to wait for.
    pub(crate) fn wrote(&mut self) {
        self.quiet_since_wait = false;
    }

    /// Whether a full wait about to be recorded in `list` is kept (`DILIH_QUIET_WAITS`, and with
    /// `merge` [`State::wait_needed`]); if it is, it is counted as recorded.
    pub(crate) fn full_wait_kept(&mut self, list: &HostList, merge: bool) -> bool {
        let quiet = quiet_waits();
        if quiet {
            if list.first_use(QUIET_USE) {
                self.quiet_since_wait = false;
            }
            if self.quiet_since_wait {
                QUIET[1].fetch_add(1, Ordering::Relaxed);
                return false;
            }
        }
        let kept = !merge || self.wait_needed();
        if kept && quiet {
            self.quiet_since_wait = true;
            QUIET[0].fetch_add(1, Ordering::Relaxed);
        }
        kept
    }

    /// (`DILIH_BARRIER_SCOPE`) Whether a full wait stands in `list` with nothing that may write
    /// recorded since (`DILIH_QUIET_WAITS`' own record of it; false with that off).
    pub(crate) fn wait_standing(&mut self, list: &HostList) -> bool {
        if !quiet_waits() {
            return false;
        }
        if list.first_use(QUIET_USE) {
            self.quiet_since_wait = false;
        }
        self.quiet_since_wait
    }

    /// (`DILIH_BARRIER_SCOPE`) Before an argument clamp's pass: whether it leaves out its own wait
    /// (one stands), handed to the clamp ([`crate::barscope::set_lead_skip`]).
    fn clamp_lead(&mut self, list: &HostList) {
        if !crate::barscope::active() {
            return;
        }
        let standing = crate::barscope::clamp_lead(self.wait_standing(list));
        crate::barscope::set_lead_skip(standing);
    }

    /// (`DILIH_BARRIER_SCOPE`) After an argument clamp's pass: what it wrote (the budget) is not
    /// ordered by a later clamp's wait it may leave out, so the next full wait is kept.
    fn clamp_done(&mut self) {
        crate::barscope::set_lead_skip(false);
        if crate::barscope::on() {
            self.quiet_since_wait = false;
        }
    }

    /// (`DILIH_QUIET_WAITS`) A wait on every resource of the title's own was recorded in `list`:
    /// it counts as our full wait. `ours_folded`: the one we would have added for buffers in
    /// the same call was left out for it.
    pub(crate) fn title_waited(&mut self, list: &HostList, ours_folded: bool) {
        // (Asked here too, so that a later ask does not take the list for new.)
        let _ = list.first_use(QUIET_USE);
        self.quiet_since_wait = true;
        if ours_folded {
            QUIET[2].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Whether the title's wait for every shader write has anything to wait for: not when nothing
    /// that can store through unordered access was recorded since its last one in this list.
    /// Back-to-back waits each drained the card.
    pub(crate) fn wait_needed(&mut self) -> bool {
        if !barrier_merge() {
            return true;
        }
        if self.uav_clean {
            WAITS_MERGED[1].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.uav_clean = true;
        WAITS_MERGED[0].fetch_add(1, Ordering::Relaxed);
        true
    }

    /// A buffer was copied to: what was clamped of it ahead is clamped anew.
    pub(crate) fn copied(&mut self) {
        self.window = None;
        self.batch = None;
        self.quiet_since_wait = false;
    }

    /// The title waits for earlier work (a barrier or a pipeline sync).
    pub(crate) fn synced(&mut self) {
        // (3 and 4: what shaders were declared to write is looked at by address, `batched`.)
        if self.batch.as_ref().is_some_and(|b| b.wrote && (!matches!(batches(), 3 | 4) || b.anywhere)) {
            self.batch = None;
        }
    }

    /// Where the clamped record of `kind` at `arguments` of the copy `args`
    /// is, from the open batch or a new one ([`batches`]). `None` if it
    /// cannot be clamped in one. `extra`: the job's last word (0 but for a mesh
    /// record drawn without mesh shaders, `crate::indirect::batch::mesh_draw`).
    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        kind: u32,
        extra: u32,
    ) -> Option<(ID3D12Resource, u64)> {
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(BATCH_USE) {
            self.batch = None;
        }
        // A draw after dispatches waits for them.
        if kind != DISPATCH {
            self.synced();
        }
        // (3 and 4) A record in a range shaders were declared to write since the pass: clamped
        // anew, behind its writer.
        if matches!(batches(), 3 | 4) && self.batch.is_some() && list.batch_written(arguments, u64::from(crate::indirect::batch::words(kind)?) * 4) {
            self.batch = None;
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        if let Some(b) = &mut self.batch
            && let Some(at) = b.table.place_with(id, offset, kind, extra)
        {
            return Some((b.scratch.clone(), at));
        }
        self.batch = None;
        #[cfg(feature = "diagnostics")]
        list.pass_begin(crate::host::passtimes::Kind::Clamp, || std::sync::Arc::from("indirect arguments clamped in a batch (DILIH_INDIRECT_BATCH)"));
        self.clamp_lead(list);
        let opened = crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args));
        self.clamp_done();
        #[cfg(feature = "diagnostics")]
        list.pass_end();
        let (mut table, scratch) = opened?;
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let at = table.place_with(id, offset, kind, extra)?;
        self.batch = Some(Batch { table, scratch: scratch.clone(), wrote: false, anywhere: false });
        if matches!(batches(), 3 | 4) {
            list.batch_opened();
        }
        // (4) What memos of this list's tables and views took as declared was declared before
        // the pass: every view is declared again behind it.
        if batches() == 4 {
            list.changed_something();
        }
        Some((scratch, at))
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        shape: (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // (`DILIH_CULL_LINE`) An indirect dispatch of the culling chain, counted (draws are, in
        // `prepare_for`), and dropped if it does not run.
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        if shape.0 != DISPATCH {
            let ran = self.execute_indirect_once(list, shape, arguments, count);
            // (`crate::meshfall`) A mesh record not drawn where the fallback is on.
            if !ran && shape.0 == MESH && crate::meshfall::active() {
                crate::meshfall::note(crate::meshfall::DROPPED);
            }
            return ran;
        }
        let role = crate::pipeline::cull_role(self.pipeline as This);
        let _cull = crate::cullwatch::recorded(role);
        let ran = self.execute_indirect_once(list, shape, arguments, count);
        if !ran {
            crate::cullwatch::dropped(role, crate::pipeline::being_made(self.pipeline as This));
        }
        ran
    }

    /// As [`State::execute_indirect`], without the culling's count.
    fn execute_indirect_once(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // (`DILIH_BARRIER_MERGE`, `DILIH_QUIET_WAITS`) An indirect call may dispatch or store.
        self.uav_clean = false;
        self.quiet_since_wait = false;
        // (Coder W, diagnostics) Where a call's time goes (`crate::copystep::ei_split`).
        #[cfg(feature = "diagnostics")]
        let mut split = crate::copystep::EiSplit::begin();
        // Skip before the argument clamp can mutate the indirect buffer.
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        crate::pipeline::note_trace(self.pipeline as This);
        self.note_rehydration();
        self.note_top_build(None);
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                crate::pipeline::note_family(self.pipeline as This, true, false);
            }
            return false;
        };
        #[cfg(feature = "diagnostics")]
        crate::pipeline::note_family(self.pipeline as This, true, true);
        #[cfg(feature = "diagnostics")]
        split.part(0);
        if kind == DISPATCH && self.sky_miss_left_out(p) {
            once!("reflections' miss program left out for opaque and transparent surfaces (DILIH_RAYMISS_KEEP=1 runs it)");
            return false;
        }
        if kind == DISPATCH && crate::raytiles::left_out(p) {
            return false;
        }
        if kind == DISPATCH && crate::rrdenoise::left_out(p) {
            return false;
        }
        if kind == DISPATCH && crate::waterlight::left_out(p) {
            return false;
        }
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("indirect rectangles without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        // (`DILIH_PSO_PROF`) Before the layer's work for it (the clamp included).
        list.prof_mark(
            self.pipeline,
            match kind {
                DISPATCH => crate::host::psoprof::Class::Compute,
                MESH => crate::host::psoprof::Class::Mesh,
                _ => crate::host::psoprof::Class::Draw,
            },
        );
        // (#127, `DILIH_DXR_SPLICE`) As in `dispatch`: the frame's leaf maps before a spliced
        // program's first indirect dispatch (the ray-binned passes run so).
        if kind == DISPATCH
            && dilih_shader::native::dxr_splice_on()
            && p.stages.iter().any(|s| s.translated().host.root_srvs.contains(&dilih_shader::emit::SLOT_DXR_TLAS))
            && crate::dxr_leaves::record(&list.list)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        // (`crate::meshfall`) A mesh record of a pipeline made for a card without mesh shaders.
        if kind == MESH && p.fallback.is_some() {
            let ran = self.fallback_execute_indirect(list, (stride, max), arguments, count.is_some());
            if !ran {
                why("the mesh fallback did not draw it");
            }
            return ran;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        #[cfg(feature = "diagnostics")]
        split.part(1);
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (DILIH_MESH_TEST=skip)");
            return false;
        }
        #[cfg(feature = "diagnostics")]
        split.part(2);
        // One record without a count: clamped in a batch (`batches`).
        let batch = if batches() > 0 && max == 1 && count.is_none() {
            #[cfg(feature = "diagnostics")]
            crate::host::refresh_kind(6);
            args.refresh(list, arguments, len);
            self.batched(list, &args, arguments, kind, 0)
        } else {
            None
        };
        let batched = batch.is_some();
        if batched {
            self.window = None;
        }
        // A window of records clamped in one pass (`windows`): for single
        // records without a count buffer, drawn by shaders that store to no
        // buffer. Anything else ends the window: it uses the scratch buffer
        // or may write the arguments.
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        let windowed = windows()
            && kind != DISPATCH
            && max == 1
            && count.is_none()
            && !p.stages.iter().any(|stage| stage.translated().stores);
        // Another host list (a new one after a cut, or this one after its
        // reset) has another scratch buffer, or this one's with old bytes.
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base) % u64::from(w.step) == 0 && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (w.scratch.clone(), offset - w.base));
        let (bounded, at) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                // A record a short step after the last window's last one
                // (the same step as that window's, if it had one): the
                // title walks the buffer, so the ones that step apart
                // after it are clamped with it.
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit).max(1))
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                #[cfg(feature = "diagnostics")]
                crate::host::refresh_kind(6);
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = &counter {
                    #[cfg(feature = "diagnostics")]
                    crate::host::refresh_kind(6);
                    s.refresh(list, *at, 4);
                }
                // Bounded first: the clamp binds a compute pipeline of its
                // own and copies clamped active records into a scratch
                // buffer at offset 0.
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                // More than the record asked for: a window clamped ahead,
                // whose unfilled slots must not spend the list's budget.
                #[cfg(feature = "diagnostics")]
                list.pass_begin(crate::host::passtimes::Kind::Clamp, || {
                    std::sync::Arc::from(if windowed && records > 1 {
                        "indirect arguments clamped in a window (DILIH_INDIRECT_WINDOW)"
                    } else {
                        "indirect arguments clamped on their own"
                    })
                });
                self.clamp_lead(list);
                let bounded = if windowed && records > 1 {
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records))
                } else {
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records))
                };
                self.clamp_done();
                #[cfg(feature = "diagnostics")]
                list.pass_end();
                let Some(bounded) = bounded else {
                    self.window = None;
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded.clone(),
                });
                (bounded, 0)
            }
        };
        #[cfg(feature = "diagnostics")]
        split.part(3);
        let ran = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => self.bind(list, p, true) && (!self.planes_due(list) || self.bind(list, p, true)),
            _ => false,
        };
        #[cfg(feature = "diagnostics")]
        split.part(4);
        if !ran {
            why("prepare failed");
            return false;
        }
        // (`DILIH_WIDE_SPLIT`) The record's wide form, for a program that numbers its groups
        // as the title does (`crate::indirect::WIDE_AT`): a record of more than 65,535 groups
        // along X runs as rows of 65,535.
        let wide = (kind == DISPATCH && max == 1 && (batched || crate::indirect::wide_slot((kind, stride, max))) && crate::indirect::splits())
            .then(|| {
                WIDE_INDIRECT[0].fetch_add(1, Ordering::Relaxed);
                compute_word(p, dilih_shader::emit::USER_WIDE_GROUPS_X)
            })
            .flatten()
            .and_then(|(param, word)| {
                WIDE_INDIRECT[1].fetch_add(1, Ordering::Relaxed);
                Some((crate::indirect::wide_signature(&p.root, param, word)?, param))
            });
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == MESH {
            self.mesh_scissor(list, true);
        }
        #[cfg(feature = "diagnostics")]
        list.pass_begin(
            match kind {
                DISPATCH => crate::host::passtimes::Kind::IndirectDispatch,
                MESH => crate::host::passtimes::Kind::IndirectMesh,
                _ => crate::host::passtimes::Kind::IndirectDraw,
            },
            || crate::pipeline::label(self.pipeline as This),
        );
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        unsafe {
            list.list.ExecuteIndirect(
                wide.as_ref().map_or(&signature, |w| &w.0),
                max,
                &bounded,
                at + wide.as_ref().map_or(0, |_| u64::from(crate::indirect::WIDE_AT)),
                counter.as_ref().map(|(s, _)| &s.buffer),
                counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
            )
        };
        if let Some((_, param)) = wide {
            WIDE_INDIRECT[2].fetch_add(1, Ordering::Relaxed);
            // The signature set the word: the next bind sets it again (`DILIH_BIND_FILTER`).
            if let Some(g) = self.given[1].get_mut(param as usize) {
                *g = GivenRoot::None;
            }
        }
        #[cfg(feature = "diagnostics")]
        list.pass_end();
        #[cfg(feature = "diagnostics")]
        split.part(5);
        #[cfg(feature = "diagnostics")]
        if kind == DISPATCH {
            self.walked(list, p);
        }
        if kind == MESH {
            self.mesh_scissor(list, false);
        }
        if kind == DISPATCH {
            self.dispatched(p);
        } else {
            self.drew(Some(p));
        }
        if kind == DISPATCH && crate::reflect::on() {
            crate::reflect::note_shading(&p.name);
        }
        // The stand-in for reflections after the program that gives rays that found nothing the sky
        // (`crate::ambient`, `Role::Miss`).
        if kind == DISPATCH
            && let Some(role @ crate::ambient::Role::Miss) = p.stages.first().and_then(|s| s.shader.ambient)
            && (crate::ambient::on() || crate::reflect::on())
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        // The scratch buffer stays readable as arguments: the next draw of
        // the window reads it with no barrier, and the next clamp moves it
        // back (`crate::indirect`).
        if kind == DISPATCH {
            DISPATCHED.fetch_add(1, Ordering::Relaxed);
        } else {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        split.part(6);
        true
    }
}

/// A step of the layer's before a draw or dispatch, timed as a pass
/// of kind `layer-step`.
#[cfg(feature = "diagnostics")]
struct LayerStep<'a>(Option<&'a HostList>);

#[cfg(feature = "diagnostics")]
impl<'a> LayerStep<'a> {
    fn begin(list: &'a HostList, name: &'static str) -> Self {
        Self::named(list, || std::sync::Arc::from(name))
    }

    fn named(list: &'a HostList, name: impl FnOnce() -> std::sync::Arc<str>) -> Self {
        if !crate::host::passtimes::steps() {
            return LayerStep(None);
        }
        list.pass_begin(crate::host::passtimes::Kind::Layer, name);
        LayerStep(Some(list))
    }
}

/// `what` and the host texture of title resource `resource`: size,
/// format, levels, flags (render target 1, depth 2, unordered access
/// 4), for the pass times.
#[cfg(feature = "diagnostics")]
fn texture_label(what: &str, resource: usize) -> std::sync::Arc<str> {
    match crate::resource::host_resource(resource as This) {
        // SAFETY: a live resource.
        Some(t) => {
            let d = unsafe { t.GetDesc() };
            std::sync::Arc::from(format!(
                "{what} {}x{}x{} format {} levels {} flags {:#x}",
                d.Width, d.Height, d.DepthOrArraySize, d.Format.0, d.MipLevels, d.Flags.0
            ))
        }
        None => std::sync::Arc::from(format!("{what} (no host texture)")),
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for LayerStep<'_> {
    fn drop(&mut self) {
        if let Some(list) = self.0 {
            list.pass_end();
        }
    }
}

/// `DispatchX`: the counts are threads. Taken for groups, a rehydration
/// stage of the structure builder ran up to 64 times its threads and stored
/// over the structures after its own (runs light-1 to light-9).
const THREAD_DIMENSIONS: u32 = 0x20;

/// `DILIH_THREAD_DIMENSIONS=0`: such counts are taken for groups, as before.
fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

/// The groups of `size` threads that hold `threads`.
fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

/// Where a compute pipeline's user data has a word the host computes: the
/// root parameter and the dword in it.
fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn wide_dispatches_run_as_rows_of_65535() {
        assert_eq!(wide_rows(65_536), [65_535, 2, 1]);
        assert_eq!(wide_rows(67_440), [65_535, 2, 1]);
        assert_eq!(wide_rows(131_070), [65_535, 2, 1]);
        assert_eq!(wide_rows(131_071), [65_535, 3, 1]);
        assert_eq!(wide_rows(1 << 20), [65_535, 17, 1]);
        // Every group of the title's once, numbered `x + y * 65,535`, the rest past it.
        for x in [65_536u32, 67_440, 131_071] {
            let [w, h, _] = wide_rows(x);
            assert!(u64::from(w) * u64::from(h) >= u64::from(x));
            assert!(u64::from(w) * u64::from(h - 1) < u64::from(x), "a whole row past {x}");
        }
    }

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}

/// The groups that run the title's `x` groups along X (more than 65,535) as rows of 65,535
/// (`dilih_shader::emit::USER_WIDE_GROUPS_X`; the rows' last groups past `x` leave).
fn wide_rows(x: u32) -> [u32; 3] {
    let row = dilih_shader::emit::WIDE_ROW;
    [row, x.div_ceil(row), 1]
}

/// (`DILIH_WIDE_SPLIT`) Direct dispatches of more than 65,535 groups along X, and those
/// of them run as rows (`State::wide_dispatch`).
pub(crate) static WIDE_DIRECT: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// (`DILIH_WIDE_SPLIT`) Indirect dispatches of one record with a wide form, those whose
/// program asks for the title's count, and those that read the wide form.
pub(crate) static WIDE_INDIRECT: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    // (Coder W, `DILIH_SIGNATURE_LOCAL=1`, default off) Each recording thread keeps the
    // signatures it was given: the same objects as the shared list's, no lock shared by the
    // recorders on every indirect call.
    static LOCAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *LOCAL.get_or_init(|| std::env::var_os("DILIH_SIGNATURE_LOCAL").is_some_and(|v| v == "1")) {
        thread_local! {
            static MINE: std::cell::RefCell<Vec<((u32, u32), ID3D12CommandSignature)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        if let Some(s) = MINE.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| s.clone())) {
            return Some(s);
        }
        let s = host_signature_shared(kind, stride)?;
        MINE.with_borrow_mut(|m| m.push(((kind, stride), s.clone())));
        return Some(s);
    }
    host_signature_shared(kind, stride)
}

/// [`host_signature`] through the list all threads share.
fn host_signature_shared(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature refused");
        return None;
    }
    let signature = signature?;
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// Gets what a shader reads or writes through a view ready: buffer data
/// copied, textures moved to the state they need.
pub(crate) fn view_kind(view: &View) -> Option<ResourceType> {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Some(ResourceType::Srv),
        View::Unordered(..) | View::Placed(true, ..) => Some(ResourceType::Uav),
        _ => None,
    }
}

thread_local! {
    /// While a stage's tables are made: the table places it moves 16-bit halves through
    /// (`HostShader::half_views`).
    static HALF_PLACES: std::cell::RefCell<Vec<(u8, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Since the start: host slots of tables made with the unsigned twin of a 16-bit float or
/// signed buffer view (`descriptor::host::half_view`).
pub(crate) static HALF_VIEWS_SHOWN: AtomicU64 = AtomicU64::new(0);

/// Logs, once per shader (at most 256), that a stage moves 16-bit halves as unsigned
/// integers through table places: the face programs (`compute_graph_ops`,
/// `ped_standard_head_cs`, `ped_skinning_cs`) should show here.
fn note_half_views(pipeline: &str, shader: &str, places: &[(u8, u32)]) {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() >= 256 || !seen.insert(shader.to_owned()) {
        return;
    }
    tracing::info!(
        pipeline,
        shader,
        places = ?places,
        "a shader moves 16-bit halves as unsigned integers through these table places (root parameter, dword): 16-bit float views there are shown as their unsigned twin (DILIH_HALF_VIEWS=0: off, needs a re-warmed shader cache)"
    );
}

/// The format of a host view of `texture` whose description names `described` (none
/// without a description): that one, or the texture's own, which is what the host gives a
/// view without a format.
fn bound_format(texture: &ID3D12Resource, described: Option<DXGI_FORMAT>) -> u32 {
    match described {
        Some(format) if format.0 != 0 => format.0 as u32,
        // SAFETY: a live texture.
        _ => unsafe { texture.GetDesc() }.Format.0 as u32,
    }
}

/// The host state a depth view needs of its texture: the read state if the
/// view writes no plane the format has (the title's read-only flags), else
/// the write state.
/// shortcut: whole textures have one state, so a view that writes one of
/// two planes counts as writing.
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// A few things, up to `N` of them without memory of the heap: what a draw's
/// tables are gone through with, some six lists a stage.
pub(crate) struct Few<T, const N: usize> {
    few: [T; N],
    len: usize,
    /// All of them, if they are more.
    many: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { few: [T::default(); N], len: 0, many: Vec::new() }
    }
}

impl<T: Copy, const N: usize> Few<T, N> {
    fn push(&mut self, what: T) {
        if self.many.is_empty() && self.len < N {
            self.few[self.len] = what;
            self.len += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push(what);
        }
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.many.is_empty() { &self.few[..self.len] } else { &self.many }
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.many.is_empty() { &mut self.few[..self.len] } else { &mut self.many }
    }
}

/// (`DILIH_TABLE_GROUPS`) What [`State::direct_entries`] knows of a table's
/// entries while it goes through them.
#[derive(Clone, Copy, Default)]
struct GroupLook {
    asked: bool,
    /// Known ready before ([`quick::Groups::look`]).
    known: Option<bool>,
    /// Some were gone through one by one; all of those are remembered.
    one_by_one: bool,
    ready: bool,
    /// One of those read the tested depth target.
    depth: bool,
}

/// Tables of a program gone through so (the ones past it one by one; a root
/// signature has few).
const GROUP_LOOKS: usize = 16;

/// A table made afresh in dynamic slots, in a list ([`State::tables`]).
struct FreshTable {
    first: u32,
    /// (`DILIH_CUT_TABLES`) The part of the list it was made in ([`State::part`]).
    part: u32,
    /// Its slots made, one bit each (verify: those named-only would
    /// have made); `None`: all.
    built: Option<Bits>,
    /// The list's epoch ([`HostList::epoch`]) at which all its entries that
    /// these readers (a stage's list of what it reads, whether it stores, the
    /// tested depth target) read were brought up to date, and whether that read the
    /// tested depth target.
    epoch: u64,
    ready: Vec<(Reader, bool)>,
}

/// Who reads of a fresh table, and as what ([`State::tables`]): the stage's
/// plan and how many entries it reads in place, whether it stores, and the
/// tested depth target.
type Reader = (usize, usize, bool, usize);

/// Whether a table a list reads again, with nothing changed in the list
/// since, is left as it is (`DILIH_READY_ONCE=0`: every entry is gone
/// through again at every draw).
fn ready_once() -> bool {
    crate::toggled!("DILIH_READY_ONCE")
}

/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

/// (`DILIH_CBV_ALIGN`) A constant buffer view that binds where the title wrote
/// it, in the graphics heap's mirror (`crate::heap_twin`): nothing to refresh
/// and no 256-byte copy to make.
fn constants_in_mirror(view: &View) -> bool {
    let &View::Constant(address, size) = view else {
        return false;
    };
    let bytes = u64::from(size).next_multiple_of(256).max(256);
    crate::heap_twin::constants_gpu(address, bytes).is_some()
}

/// Whether every constant buffer view of `group`'s table at `table` binds in
/// the mirror ([`constants_in_mirror`]).
fn cbvs_in_mirror(group: &TableGroup, table: u64) -> bool {
    group.entries.iter().filter(|u| u.kind == ResourceType::Cbv).all(|u| {
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        crate::descriptor::view(handle).is_some_and(|view| constants_in_mirror(&view))
    })
}

/// `record`: the title descriptor the view is in (0: not known), for the
/// texture detail meter (`DILIH_TEXTURE_DETAIL`).
fn readable(list: &HostList, kind: ResourceType, view: &View, record: u64) {
    // (`DILIH_CBV_ALIGN`) Kept current by the mirror's passes.
    if kind == ResourceType::Cbv && crate::heap_twin::cbv_direct() && constants_in_mirror(view) {
        return;
    }
    const UNORDERED_ACCESS: u32 = 0x8;
    let placed = crate::descriptor::host::placed_texture(view);
    // (F11) The texture views draws bind, meter only.
    #[cfg(feature = "diagnostics")]
    if kind == ResourceType::Srv {
        crate::texdetail::bound(view, placed.as_ref(), record);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = record;
    let view = placed.as_ref().unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        #[cfg(feature = "diagnostics")]
        let step = LayerStep::begin(list, "tables: a buffer view's range refreshed");
        #[cfg(feature = "diagnostics")]
        crate::host::refresh_kind(7);
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        drop(step);
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() || !write_skip() {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(address, len, 0);
                shadow.shader_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            #[cfg(feature = "diagnostics")]
            let step = LayerStep::named(list, || texture_label("tables: alias copy into", *resource));
            let aliased = crate::resource::alias_of(*resource as This)
                .is_some_and(|source| crate::texture::alias(list, *resource as This, source));
            #[cfg(feature = "diagnostics")]
            drop(step);
            if !aliased
                && let Some(t) = crate::resource::host_copy(*resource as This)
                && t.flags() & 0x7 == 0
            {
                // (A texture the title writes: no target, depth or unordered
                // access, `crate::texture::title_written`.)
                // Of a texture the title placed, the levels the view shows.
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                #[cfg(feature = "diagnostics")]
                let step = LayerStep::named(list, || texture_label("tables: upload of", *resource));
                crate::texture::upload_from(list, *resource as This, first);
                #[cfg(feature = "diagnostics")]
                drop(step);
            }
            // (`DILIH_CULL_LINE`) Read by a pyramid build: its source.
            crate::cullwatch::texture_used(*resource as This, false);
            // A depth texture shaders also write: what they wrote, first.
            #[cfg(feature = "diagnostics")]
            let step = LayerStep::named(list, || texture_label("tables: depth twin before a read of", *resource));
            list.twin_use(*resource as This, false, false);
            #[cfg(feature = "diagnostics")]
            drop(step);
            // The depth target the draw only tests is read in both ways at
            // once: both read states, which its preparation asks for too.
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            #[cfg(feature = "diagnostics")]
            let step = LayerStep::named(list, || texture_label("tables: to the read state:", *resource));
            crate::list::ensure_state(list, *resource as This, state);
            #[cfg(feature = "diagnostics")]
            drop(step);
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Some compute-written textures are also read by the title CPU.
            list.texture_written(*resource as This);
            // (`DILIH_CULL_LINE`) Written by a pyramid build: the pyramid.
            crate::cullwatch::texture_used(*resource as This, true);
            // Unordered access to a depth texture is its colour twin's.
            #[cfg(feature = "diagnostics")]
            let step = LayerStep::named(list, || texture_label("tables: to unordered access (or its depth twin):", *resource));
            if !list.twin_use(*resource as This, true, true) {
                crate::list::ensure_state(list, *resource as This, UNORDERED_ACCESS);
            }
            #[cfg(feature = "diagnostics")]
            drop(step);
        }
        _ => {}
    }
}

/// The pixel shaders whose draws get their slots listed
/// ([`State::slots_text`]): `DILIH_LIST_SLOTS`, hash prefixes separated
/// by commas. None by default.
#[cfg(feature = "diagnostics")]
fn list_slots() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("DILIH_LIST_SLOTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

/// A fingerprint of the 4 KiB of title memory at `at` (FNV-1a, 64 bits; of
/// 4 KiB of zeros it is always the same value, which `slots.py` knows), or
/// "unreadable".
#[cfg(feature = "diagnostics")]
fn print_4k(at: u64) -> String {
    let mut bytes = [0u8; 4096];
    if at == 0 || !crate::host::read_into(at as *const u8, &mut bytes) {
        return "unreadable".into();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The `bytes` of title memory at `at`: how many are mapped, and the
/// fingerprints of the first and the last 4 KiB (a texture's smallest
/// levels lie first, its largest last).
#[cfg(feature = "diagnostics")]
fn memory_state(at: u64, bytes: u64) -> String {
    let mapped = crate::texture::mapped_bytes(at as *const u8, bytes as usize);
    let last = at + bytes.saturating_sub(4096);
    format!("memory={at:#x} mapped={mapped}/{bytes} first4k={} last4k={}", print_4k(at), print_4k(last))
}

/// Title texture `this` for the frame listing: its size, whether it has a
/// host copy (not made here), its staging buffer's state, whether the host
/// copied into it, and its memory ([`memory_state`]).
#[cfg(feature = "diagnostics")]
fn texture_state(this: This) -> String {
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return "not a texture".into();
    };
    // SAFETY: 56 bytes in the description's layout.
    let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
    let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
    let staged = match crate::texture::staged_state(this) {
        Some((uploaded, dirty)) => format!("staged=yes uploaded={uploaded} dirty={dirty}"),
        None => "staged=no".into(),
    };
    format!(
        "{}x{} f{} levels={} host_copy={} {staged} host_written={} title_fills={} {}",
        u64::from(words[4]) | u64::from(words[5]) << 32,
        words[6],
        words[8],
        words[7] >> 16,
        crate::resource::host_made(this).is_some(),
        crate::texture::host_wrote(this as usize),
        crate::resource::title_fills(this),
        memory_state(at as u64, bytes)
    )
}

/// A view of the title's heap for the frame listing: a texture with its
/// state ([`texture_state`]; a placed one that has no resource yet with
/// its memory alone), anything else in a few words.
#[cfg(feature = "diagnostics")]
fn view_state(view: Option<&View>) -> String {
    match view {
        None => "no view".into(),
        Some(View::Placed(false, r, d)) if r[0] != 1 => {
            let address = u64::from(d[10]) | u64::from(d[11]) << 32;
            let state = match crate::resource::texture_at_made(address, r) {
                Some(this) => texture_state(this),
                None => format!(
                    "{}x{} f{} levels={} resource=none {}",
                    u64::from(r[4]) | u64::from(r[5]) << 32,
                    r[6],
                    r[8],
                    r[7] >> 16,
                    memory_state(address, crate::resource::placed_bytes(r).unwrap_or(0))
                ),
            };
            // (Last, so that readers of the older lines still find
            // theirs: the level the view starts at, and how many it shows.)
            format!("placed texture view_format={} {state} view_levels={}+{}", d[0], d[4], d[5] as i32)
        }
        Some(View::Shader(r, d)) if crate::resource::texture_memory(*r as This).is_some() => {
            format!(
                "texture object {r:#x} view_format={} {} view_levels={}",
                d.as_ref().map_or(0, |d| d[0]),
                texture_state(*r as This),
                d.as_ref().map_or("all".to_owned(), |d| format!("{}+{}", d[4], d[5] as i32))
            )
        }
        Some(v) => format!("{v:?}").chars().take(80).collect(),
    }
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // SAFETY: 16 committed bytes of title memory.
            let v = unsafe { (*address as *const [f32; 4]).read_unaligned() };
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// Fixed-function state, straight onto the host list.
/// Whether `matrix` (16 little-endian floats) is the interface's projection
/// onto the legacy 3840x2160 canvas.
fn legacy_projection(matrix: &[u8; 64]) -> bool {
    #[rustfmt::skip]
    let legacy: [f32; 16] = [
        2.0 / 3840.0, 0.0, 0.0, 0.0,
        0.0, -2.0 / 2160.0, 0.0, 0.0,
        0.0, 0.0, -1.0, 0.0,
        -1.0, 1.0, 0.0, 1.0,
    ];
    matrix.as_chunks::<4>().0.iter().zip(legacy).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
}

pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds())
        && let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>()
    {
        // SAFETY: an open list on a device that supports depth bounds.
        unsafe { l1.OMSetDepthBounds(min, max) };
    }
}

/// Per-frame texture staging byte budget scaled from the adapter's local VRAM
/// budget (`None` keeps the 192 MiB 12 GiB baseline).
fn staging_budget_per_frame(vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    match vram_budget {
        Some(budget) if budget <= 6 * GIB => 96 * MIB,
        Some(budget) if budget >= 20 * GIB => 384 * MIB,
        Some(budget) if budget > 12 * GIB => 256 * MIB,
        _ => 192 * MIB,
    }
}

#[cfg(test)]
mod tests {
    use super::staging_budget_per_frame;

    /// (`DILIH_SAMPLE_MASK`) The masked pixel shaders' dword: sample 0 of each pixel of a quad
    /// (16 mask bits a pixel); a mask that keeps every pixel is none.
    #[test]
    fn the_sample_mask_keeps_sample_zero_of_each_pixel() {
        let mut s = super::State::default();
        assert_eq!(s.pixel_mask(), None);
        s.set_sample_mask(u64::MAX);
        assert_eq!(s.pixel_mask(), None);
        s.set_sample_mask(0x0000_ffff_0000_ffff);
        assert_eq!(s.pixel_mask(), Some(0b0101));
        s.set_sample_mask(!1);
        assert_eq!(s.pixel_mask(), Some(0b1110));
        // Samples past the first of a pixel do not count.
        s.set_sample_mask(0x0001_0001_0001_0001);
        assert_eq!(s.pixel_mask(), None);
        s.set_sample_mask(0);
        assert_eq!(s.pixel_mask(), Some(0));
    }

    /// The full-card sweeps run at the first ask, then not again until the
    /// interval has passed; with 0, at every ask.
    #[test]
    fn full_card_sweeps_run_at_most_once_an_interval() {
        use super::full_sweep_due;
        use std::sync::atomic::AtomicU64;
        let last = AtomicU64::new(u64::MAX);
        assert!(full_sweep_due(&last, 1_000, 250), "never run: now");
        assert!(!full_sweep_due(&last, 1_000, 250));
        assert!(!full_sweep_due(&last, 1_249, 250));
        assert!(full_sweep_due(&last, 1_250, 250));
        assert!(!full_sweep_due(&last, 1_300, 250));
        // The clock's first moments (0 ms) are no "never".
        let early = AtomicU64::new(u64::MAX);
        assert!(full_sweep_due(&early, 0, 250));
        assert!(!full_sweep_due(&early, 10, 250));
        // 0: as before, every pass.
        assert!(full_sweep_due(&last, 1_300, 0));
        assert!(full_sweep_due(&last, 1_300, 0));
    }

    #[test]
    fn staging_budget_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(staging_budget_per_frame(None), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(4 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(6 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(8 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(12 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(13 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(14 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(16 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(20 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(24 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(32 * GIB)), 384 * MIB);
    }

    /// Only the projection onto the 3840x2160 canvas is the legacy one; a
    /// 2560x1440 one (drawn right as it is) is not.
    #[test]
    fn knows_the_legacy_interface_projection() {
        let bytes = |m: [f32; 16]| -> [u8; 64] { std::array::from_fn(|i| m[i / 4].to_le_bytes()[i % 4]) };
        let projection = |w: f32, h: f32| [2.0 / w, 0.0, 0.0, 0.0, 0.0, -2.0 / h, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, -1.0, 1.0, 0.0, 1.0];
        assert!(super::legacy_projection(&bytes(projection(3840.0, 2160.0))));
        assert!(!super::legacy_projection(&bytes(projection(2560.0, 1440.0))));
        assert!(!super::legacy_projection(&[0; 64]));
    }

    /// A table's named slots: what the code reads and what the used-resource list
    /// names; any when read at a computed place.
    #[test]
    fn named_slots_join_code_reads_and_the_used_list() {
        use dilih_shader::{ResourceType, RootType, UsedResource};
        let used = |slot, at| UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot,
        };
        let plan = super::TablePlan::new(&[used(1, 0), used(1, 24), used(2, 0)], &[], Some(&[(1, 5), (1, 3), (2, u32::MAX)]));
        assert_eq!(plan.groups[0].named.as_deref(), Some([0, 3, 5].as_slice()));
        assert_eq!(super::named_need(&plan.groups[0], 4), Some([0, 3].as_slice()));
        assert_eq!(plan.groups[1].named, None);
        let unknown = super::TablePlan::new(&[used(1, 0)], &[], None);
        assert_eq!(unknown.groups[0].named, None);
        for n in [1u32, 64, 65, 128, 129] {
            let mut bits = super::Bits::new(n);
            for k in (0..n).step_by(3) {
                bits.set(k);
            }
            assert!((0..n).all(|k| bits.has(k) == (k % 3 == 0)), "{n}");
            assert!(!bits.has(n.next_multiple_of(64)));
            bits.set(n.next_multiple_of(64));
        }
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}

/// (`DILIH_VRS`, off by default; it changes the picture) Coarse shading
/// on the colour passes it costs least in, full rate everywhere else: the
/// lit scene into its HDR target with its R32_UINT mask (two targets,
/// RGBA16F and R32_UINT; ~1.9 ms of the card's time at 2x2 in the VRS study,
/// RTX 5080, Series X native 1440p) and forward/transparent colour into the
/// HDR target alone with depth (~0.4 ms). The G-buffer (normals, materials,
/// motion vectors), post-processing, the interface and our composite stay
/// 1x1. The title's own shading-rate calls (list slot 0x3f0, always 1x1 with
/// passthrough) are ignored, so nothing undoes this. Needs VRS tier 1.
///
/// - `1` or `2x2` (also `2x1`, `1x2`, `4x2`, `2x4`, `4x4`): that rate.
/// - `auto`: by need ([`vrs_next_level`]): full rate while the card keeps up
///   (the CPU is the limit: coarse shading would cost picture for nothing),
///   coarser a step at a time while the card is the limit, finer again when
///   it has room.
fn vrs_pass_allowed(formats: &[u32; 9]) -> bool {
    const RGBA16F: u32 = 10;
    const R32_UINT: u32 = 42;
    let colour: Vec<u32> = formats[..8].iter().copied().filter(|&f| f != 0).collect();
    let depth = formats[8] != 0;
    matches!(colour.as_slice(), [RGBA16F, R32_UINT]) || (colour.as_slice() == [RGBA16F] && depth)
}

/// The rates `auto` steps through, finest first ([`vrs_next_level`]).
const VRS_LEVELS: [D3D12_SHADING_RATE; 5] =
    [D3D12_SHADING_RATE_1X1, D3D12_SHADING_RATE_2X1, D3D12_SHADING_RATE_2X2, D3D12_SHADING_RATE_4X2, D3D12_SHADING_RATE_4X4];

#[derive(Clone, Copy, PartialEq, Debug)]
enum VrsMode {
    Off,
    Fixed(D3D12_SHADING_RATE),
    Auto,
}

fn vrs_mode_of(set: Option<&str>) -> VrsMode {
    match set.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "2x2") => VrsMode::Fixed(D3D12_SHADING_RATE_2X2),
        Some("2x1") => VrsMode::Fixed(D3D12_SHADING_RATE_2X1),
        Some("1x2") => VrsMode::Fixed(D3D12_SHADING_RATE_1X2),
        Some("4x2") => VrsMode::Fixed(D3D12_SHADING_RATE_4X2),
        Some("2x4") => VrsMode::Fixed(D3D12_SHADING_RATE_2X4),
        Some("4x4") => VrsMode::Fixed(D3D12_SHADING_RATE_4X4),
        Some("auto") => VrsMode::Auto,
        _ => VrsMode::Off,
    }
}

/// The level `auto` goes to from `level` (an index into [`VRS_LEVELS`], up
/// to `most`): `busy` the card's busy share of the frames sampled, `waited`
/// the share of them the submitting thread stood waiting for the card. The
/// card is the limit when the submitting thread waits for it (5 % of the
/// time or more) or it is busy nearly all the time (97 %): a step coarser.
/// With room (busy under 85 % and almost no waiting): a step finer.
fn vrs_next_level(level: usize, busy: f64, waited: f64, most: usize) -> usize {
    if waited >= 0.05 || busy >= 0.97 {
        (level + 1).min(most)
    } else if busy < 0.85 && waited < 0.01 {
        level.saturating_sub(1)
    } else {
        level
    }
}

/// The mode, and the coarsest level the card has (4x2 and 4x4 are its
/// additional rates); `None` when off or the card has no VRS.
fn vrs_setup() -> Option<(VrsMode, usize)> {
    static SETUP: std::sync::OnceLock<Option<(VrsMode, usize)>> = std::sync::OnceLock::new();
    *SETUP.get_or_init(|| {
        let mode = vrs_mode_of(std::env::var("DILIH_VRS").ok().as_deref());
        if mode == VrsMode::Off {
            return None;
        }
        let host = crate::host::host()?;
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        // SAFETY: a query into our own structure of its size.
        let ok = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, (&raw mut o).cast(), size_of_val(&o) as u32)
        }
        .is_ok();
        // (`DILIH_PRETEND_GPU=pascal`: as a card without it)
        let tier = if ok && !crate::hostcaps::pretend_pascal() { o.VariableShadingRateTier.0 } else { 0 };
        let extra = ok && o.AdditionalShadingRatesSupported.as_bool();
        tracing::info!(
            ?mode,
            tier,
            additional_rates = extra,
            tile = o.ShadingRateImageTileSize,
            "DILIH_VRS: coarse shading on the HDR lighting and forward passes, 1x1 elsewhere"
        );
        (tier >= 1).then_some((mode, if extra { 4 } else { 2 }))
    })
}

/// `auto`'s level now: judged again every 8 frames from the card's clock.
fn vrs_auto_level(most: usize) -> usize {
    use std::sync::Mutex;
    const EVERY: u64 = 8;
    // (frame, when, card idle us, waited us, level) at the last judgement.
    static STATE: Mutex<Option<(u64, std::time::Instant, u64, u64, usize)>> = Mutex::new(None);
    let frame = crate::frame::current();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let totals = [0, 1].map(|i| crate::host::CARD_TOTAL_US[i].load(Ordering::Relaxed));
    let Some((at, when, idle, waited, level)) = *state else {
        *state = Some((frame, std::time::Instant::now(), totals[0], totals[1], 0));
        return 0;
    };
    if frame < at + EVERY {
        return level;
    }
    let wall = when.elapsed().as_micros().max(1) as f64;
    let busy = (1.0 - totals[0].saturating_sub(idle) as f64 / wall).clamp(0.0, 1.0);
    let share = (totals[1].saturating_sub(waited) as f64 / wall).clamp(0.0, 1.0);
    let next = vrs_next_level(level, busy, share, most);
    if next != level {
        tracing::info!(from = ?VRS_LEVELS[level], to = ?VRS_LEVELS[next], busy, waited = share, "DILIH_VRS=auto: shading rate changed");
    }
    *state = Some((frame, std::time::Instant::now(), totals[0], totals[1], next));
    next
}

/// The rate for the targets just bound, set on the list.
fn vrs_apply(list: &HostList, formats: &[u32; 9]) {
    let Some((mode, most)) = vrs_setup() else {
        return;
    };
    let rate = if !vrs_pass_allowed(formats) {
        D3D12_SHADING_RATE_1X1
    } else {
        match mode {
            VrsMode::Fixed(rate) => rate,
            VrsMode::Auto => VRS_LEVELS[vrs_auto_level(most)],
            VrsMode::Off => return,
        }
    };
    if let Ok(l5) = list.list.cast::<ID3D12GraphicsCommandList5>() {
        // SAFETY: an open list; no combiners (passthrough: the rate as set).
        unsafe { l5.RSSetShadingRate(rate, None) };
        if rate != D3D12_SHADING_RATE_1X1 {
            VRS_COARSE.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Target bindings shaded coarse since the start ([`vrs_apply`]).
pub(crate) static VRS_COARSE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod vrs_tests {
    use super::*;

    #[test]
    fn coarse_shading_only_on_the_hdr_lighting_and_forward_passes() {
        let f = |c: &[u32], depth: bool| {
            let mut a = [0u32; 9];
            a[..c.len()].copy_from_slice(c);
            a[8] = if depth { 45 } else { 0 };
            vrs_pass_allowed(&a)
        };
        assert!(f(&[10, 42], true));
        assert!(f(&[10], true));
        // The G-buffer (5 x RGBA8 + R16G16F), a full-screen pass, HDR without depth.
        assert!(!f(&[28, 28, 28, 28, 28, 34], true));
        assert!(!f(&[24], false));
        assert!(!f(&[10], false));
    }

    #[test]
    fn auto_shading_rate_follows_the_card() {
        // The CPU is the limit (card 70 % busy, no waiting): back to full rate.
        assert_eq!(vrs_next_level(2, 0.70, 0.0, 4), 1);
        assert_eq!(vrs_next_level(0, 0.70, 0.0, 4), 0);
        // The card is the limit: coarser, up to the card's coarsest.
        assert_eq!(vrs_next_level(0, 0.99, 0.0, 4), 1);
        assert_eq!(vrs_next_level(1, 0.90, 0.10, 4), 2);
        assert_eq!(vrs_next_level(2, 0.99, 0.2, 2), 2);
        // In between: as it is.
        assert_eq!(vrs_next_level(2, 0.90, 0.02, 4), 2);
    }

    #[test]
    fn vrs_settings() {
        assert_eq!(vrs_mode_of(None), VrsMode::Off);
        assert_eq!(vrs_mode_of(Some("1")), VrsMode::Fixed(D3D12_SHADING_RATE_2X2));
        assert_eq!(vrs_mode_of(Some("4x4")), VrsMode::Fixed(D3D12_SHADING_RATE_4X4));
        assert_eq!(vrs_mode_of(Some("Auto")), VrsMode::Auto);
        assert_eq!(vrs_mode_of(Some("0")), VrsMode::Off);
    }
}
