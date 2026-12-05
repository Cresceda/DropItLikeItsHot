//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

#[cfg(windows)]
mod ambient;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(windows)]
mod compose;
#[cfg(windows)]
mod nis; // DILIH_SHARPEN=nis|cas: the composed picture's sharpening
mod notzeroed; // DILIH_NOT_ZEROED: card memory the title overwrites made without zeros (after Darner)
pub mod pieces; // DILIH_STREAM_PIECES=count|1: streamed buffers' host copies sized to the buffer (after larp)
pub mod finals; // DILIH_STREAM_FINALS=1: streamed chunks final from placement to release, taken once (from larp)
mod placed; // DILIH_PLACED_BUFFERS: buffers of ours on hot paths placed in heaps that stay (after larp)
#[cfg(windows)]
mod reflect; // DILIH_RT_REFLECT_FILTER: traced reflections smoothed after the title's miss program
#[cfg(windows)]
mod sharpen; // DILIH_SHARPEN: a picture presented as one plane sharpened too (our own pass)
#[cfg(windows)]
mod texfilter; // DILIH_ANISO, DILIH_LOD_BIAS: surface samplers past the title's own
mod ripsample; // where the presenting thread runs (DILIH_RIP_SAMPLE, diagnostics)
pub mod console;
mod gpu_detile; // detiling on the card (DILIH_GPU_DETILE: the shader, and the texture refresh that uses it)
pub mod lazy; // DILIH_COMMIT_ON_TOUCH=1: title memory committed when first touched
pub mod aliaspool; // DILIH_ALIAS_POOL_RESERVE=count|1: the alias pool's pages never committed (from larp)
pub mod rtarena; // DILIH_RT_ARENA_RESERVE=count|1: the title's RT structure memory not committed (after larp)
#[cfg(windows)]
pub mod poolshare; // DILIH_POOL_SHARE=count|1: the alias pool's targets share one heap where the title shares their pages (from larp)
pub mod wcdemand; // DILIH_WC_HEAP_ON_DEMAND=1: the write-combined heap committed as allocated (from larp)
pub mod live; // DILIH_LIVE_FILE: switches changed while the title runs, a line per segment
#[cfg(all(windows, feature = "diagnostics"))]
mod copystat;
mod copystep; // (coder W) DILIH_REFRESH_ACCOUNT=1 (per-copy refresh account)
mod regionacct; // (plan step 0) DILIH_REFRESH_ACCOUNT=1: the per-region table
mod askcut; // (plan step 1) DILIH_ASK_CUT: the submission's asking leaves out what the rules answer
pub mod coherent; // (plan step 3) DILIH_COHERENT_SET: no copy-back outside the coherent set
pub mod gpu_ro; // DILIH_GPU_RO_SKIP / _CHECK: read-only GPU memory left out of declared shader writes (foxhound)
#[cfg(all(windows, feature = "diagnostics"))]
mod faultbook;
#[cfg(windows)]
pub mod cores;
pub mod descriptor;
pub mod device;
#[cfg(windows)]
pub mod display; // DILIH_DISPLAY=borderless: the picture's window over the whole monitor, pixel for pixel
#[cfg(windows)]
mod draw;
mod listreuse; // DILIH_LIST_REUSE (live): a list's reset keeps its tables' memory
mod listrepeat; // DILIH_LIST_REPEAT_COUNT (live): how much of the title's list recording repeats from frame to frame (a count)
mod tablerepeat; // DILIH_TABLE_REPEAT_COUNT (live): how much of a rebuilt descriptor table's view slots repeats (a count)
mod listcpu; // DILIH_KEEP_LEAN, _PLACED_CACHE, _VIEW_CACHE, _HOSTED_LEAN, _FOUND_LOOSE (live): less list-translation CPU
mod streambound; // DILIH_STREAM_BOUND (live): vertex streams up to the next texture in use
mod rootreach; // DILIH_ROOT_REACH (live, on): root views near their cell's end read 2 MiB past it (Darner)
mod addrset; // address sets for a submission's membership tests (card_take, card_record)
pub mod dxgi;
// DLSS/FSR work recorded into a title list in place of its FidelityFX upscaling
#[cfg(windows)]
mod external;
pub mod fence;
pub mod frame;
pub mod chunks; // F21 arena chunk meter (DILIH_CHUNK_METER)
#[cfg(windows)] pub mod framelog; // frame log, DILIH_FRAME_LOG
#[cfg(windows)] pub mod streamlog; // DILIH_STREAM_LINE: one line a second of everything that streams
#[cfg(windows)]
mod smooth; // the smoothness line every 5 s (DILIH_SMOOTH_LINE): lows, bands, what held slow frames up
#[cfg(windows)]
mod drops; // big things dropped by a thread of ours (DILIH_DROP_ASIDE=1)
pub mod hangwatch; // DILIH_HANG_WATCH_S
pub mod lockmeter; // (coder H) F23 engine buffer lock meter (DILIH_LOCK_METER)
// (`DILIH_LOCK_FLAGS`, after a Darner audit) Locks skipped on a clear flag.
pub(crate) mod lockflags;
pub mod knownwrites; // (coder J) own dirty ledger for buffer copies (DILIH_KNOWN_WRITES=verify|1)
pub mod hlehooks; // runtime notes with no GPU function yet (title_memory_unmapped)
#[cfg(windows)] pub mod shell; // caption text and the game's logo icons
#[cfg(all(windows, feature = "diagnostics"))]
mod book;
#[cfg(windows)]
mod iafilter; // DILIH_IA_FILTER=1: vertex and index buffer views given to a host list when they change
mod loadphase; // DILIH_LOAD_PHASES: where a start's time goes, in a line
#[cfg(windows)]
mod holders; // DILIH_HOLDERS: which buffer of ours lies where in the PC's memory
#[cfg(windows)]
mod memline; // (#163) the -Diag memory line, in every build
pub mod mapsplit; // DILIH_MAP_SPLIT (on unless 0): the title's mapping calls by step, a line every 5 s
mod commitahead; // DILIH_COMMIT_AHEAD (live): the page file grown ahead of need, a cushion of commit
#[cfg(windows)] mod wsfloor; // DILIH_WS_FLOOR (live): a hard working-set minimum, so Windows trims others first
pub mod keepawake; // DILIH_KEEP_AWAKE (on unless 0): the screen on and the PC awake while the title runs
#[cfg(windows)]
pub mod menu; // the in-game settings menu (F1), the frame-rate overlay and the stats panel (F3)
#[cfg(windows)]
mod memplan; // (#170) RAM-aware defaults of the spare pools and the memory plan line
mod growth; // buffer sizes: doubling up to 16 MiB, then 16 MiB steps
#[cfg(windows)]
mod heap_marks;
#[cfg(windows)]
pub mod heap_hooks;
// DILIH_ALLOC=mimalloc, in a build with the `mimalloc` feature (off by default): our own allocations from
// mimalloc, not the process heap.
#[cfg(all(windows, feature = "mimalloc"))]
pub mod heap_switch;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod indirect;
// The title's culling on the card and its level-of-detail inputs (DILIH_CULL_LINE, DILIH_CULL_FIRST).
mod cullwatch;
#[cfg(windows)]
mod inplace;
#[cfg(windows)]
mod port;
// The graphics heap as private write-watched memory mirrored in card memory
// (DILIH_HEAP_TWIN; DILIH_CBV_ALIGN on top of it), both on by default (`=0` turns each off).
#[cfg(windows)]
mod heap_twin;

/// The shape of the title's graphics heap (`dilih-game`), given before the
/// title runs: with `DILIH_HEAP_TWIN` on (the default) the reservation of `total` bytes with
/// allocation type `kind` becomes private write-watched memory, and its bytes
/// after `prefix` are mirrored in card memory (`heap_twin`). Without this
/// call the switch does nothing.
#[cfg(windows)]
pub fn heap_twin_layout(total: usize, prefix: usize, kind: u32) {
    heap_twin::set_layout(heap_twin::Layout { total, prefix, kind });
}

/// With `DILIH_HEAP_TWIN` on and the heap's shape given: the allocation type
/// and size of the reservation `xmem` makes private memory (`None`: the heap
/// is reserved as always).
#[cfg(windows)]
pub fn heap_twin_wanted() -> Option<(u32, usize)> {
    heap_twin::wanted().map(|l| (l.kind, l.total))
}

/// `xmem` made the title's graphics heap private write-watched memory at
/// `[at, at + len)` ([`heap_twin_wanted`]): its mirror is made.
#[cfg(windows)]
pub fn title_heap_private(at: usize, len: usize) {
    heap_twin::heap_private(at, len);
}

/// `DILIH_CBV_ALIGN` with `DILIH_HEAP_TWIN` (both on by default; else false): the
/// app moves the title's transient-pool constant buffers to 256-byte
/// placement, and those in the heap's mirror bind where the title wrote them.
#[cfg(windows)]
pub fn cbv_align_on() -> bool {
    heap_twin::cbv_align_on()
}
#[cfg(windows)]
mod land;
pub mod list;
pub mod object;
pub mod pipeline;
#[cfg(windows)]
mod picked;
#[cfg(windows)]
mod pool;
// The card-memory governor (DILIH_VRAM_GOVERNOR, on by default): parked textures, released slots.
#[cfg(windows)]
mod governor;
// The low-VRAM / low-RAM profile (DILIH_LOW_VRAM=auto) and the reaction past the card's budget (DILIH_VRAM_EVICT).
#[cfg(windows)]
mod lowvram;
#[cfg(windows)]
mod meshfall; // DILIH_MESH_FALLBACK: mesh draws on a card without mesh shaders
// What the card lacks and what the layer does instead; DILIH_PRETEND_GPU=pascal.
#[cfg(windows)]
mod hostcaps;
// Driver compiles started only while the PC's commit has room (DILIH_COMPILE_ADMIT).
#[cfg(windows)]
mod compileadmit;
#[cfg(all(windows, feature = "diagnostics"))]
mod popwatch;
#[cfg(windows)]
mod primitive;
pub mod query;
pub mod ramspeed; // DILIH_RAM_CHECK: desktop memory under its sticks' speed (XMP/EXPO off), said at the start
pub mod queue;
#[cfg(all(windows, feature = "diagnostics"))]
pub mod replay;
#[cfg(windows)]
pub mod subrec; // DILIH_SUBMIT_RECORD and `dilih replay-bench`: the submitting thread's work recorded and run again
#[cfg(windows)]
mod residency;
pub mod resource;
pub mod root;
#[cfg(windows)]
mod safecopy;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
pub mod shader_cache;
#[cfg(windows)]
pub mod shader_replace;
#[cfg(windows)]
mod dxr;
#[cfg(windows)]
#[allow(dead_code)] // (#127) nothing calls the build from the game path yet
mod dxr_build;
#[cfg(windows)]
pub mod dxr_decode; // (#127) bottom levels decoded and built on the card at the title's builder call
#[cfg(windows)]
mod dxr_load; // (#127) the title's bottom levels written from their inputs in place of its builder
#[cfg(windows)]
mod dxr_frame;
mod dxr_leaves;
#[cfg(windows)]
#[allow(dead_code)] // (#127 DXR-3) nothing dispatches the kernel from the game path yet
mod dxr_trace;
/// Native BLAS/TLAS from the title's `XboxBvhBuilder` calls.
pub mod hwrt;
// DILIH_HW_RT_DEFERRED_TRANSFORM: a deferred BLAS build's transform as recorded with its request
mod hwrt_tx;
// DILIH_HW_RT_BLAS / _TLAS_INSTANCES / _REHYDRATE =0: native RT parts left out, to isolate a device loss
mod hwrt_isolate;
mod cardledger;
mod pagemap;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod shadow;
// DILIH_SHARED_LEAN, DILIH_WINDOWS_BAR_RESERVE, DILIH_CPU_SIDE_PLAIN: less memory shared with the card
#[cfg(windows)]
mod sharedlean;
// DILIH_REBAR: card memory the CPU maps for list scratch and write-combined copies (Darner's way)
#[cfg(windows)]
mod rebar;
// DILIH_REFRESH_STALE=verify: the stale-page refresh's verify harness (W's hook calls it)
mod stalecheck;
// DILIH_HEAP_HEATMAP=1: compares, read-backs and uploads over title memory by 1 MiB bucket
mod heatmap;
// DILIH_NAN_METER=1: NaNs and infinities counted per program where they are stored
#[cfg(feature = "diagnostics")]
mod nanmeter;
mod motionline; // the motion check line: RT moving structures, top levels, DLSS inputs (DILIH_MOTION_PROBE)
mod passsize; // DILIH_PASS_SIZES: the temporal and blur passes' sizes per frame line
#[cfg(windows)]
mod raytiles; // DILIH_RAY_TILE_SORT: the sort of the fog and cloud tiles left out with DLSS
#[cfg(windows)]
mod rtmiss; // DILIH_RT_OFF_*: one group of ray-traced effects made to miss every ray (live)
#[cfg(windows)]
mod rrdenoise; // DILIH_RR_SKIP_DENOISE: the title's denoisers left out under DLSS Ray Reconstruction (live)
#[cfg(windows)]
mod waterlight; // DILIH_WATER_LIGHT_OFF: the water's tiled light left out (live; Darner WATER_LIGHT)
#[cfg(windows)]
mod tiles;
#[cfg(windows)]
pub mod tiled;
// Windows of title memory on the card tile by tile (`DILIH_WINDOWS_TILED`; blackbebec's sparse windows).
#[cfg(windows)]
mod wintiles;
// (mem step 2) The write-combined pool mirrored on the card, kept by region (`DILIH_POOL_MIRROR`).
#[cfg(windows)]
mod pool_mirror;
// (mem step 2) Samples of the card's images of title memory against it (`DILIH_MIRROR_CHECK`).
#[cfg(windows)]
mod mirrorcheck;
pub mod signature;
// NVIDIA DLSS Super Resolution / Frame Generation and FSR 3 frame generation
#[cfg(windows)]
pub mod streamline;
// DILIH_REFLEX: NVIDIA Reflex without frame generation (NvAPI)
#[cfg(windows)]
mod reflex;
mod switch;
#[cfg(all(windows, feature = "diagnostics"))]
mod ab;
#[cfg(windows)]
mod tdr;
// DILIH_HOST_WRITTEN_WHOLE: a texture the host wrote by a copy keeps its host copy, with every level
#[cfg(windows)]
mod hostwhole;
// DILIH_LETTERBOX_LINE: when the title's large viewports change shape (idle camera bars)
#[cfg(windows)]
mod letterbox;
// DILIH_BAKE_MAPPED_CHECK / DILIH_BAKE_KEEP_AWAY: a bake's sources judged by the host, slots away kept
#[cfg(windows)]
mod bakemap;
// DILIH_VT_BAKE: the terrain virtual texture's page writes baked like the decoration bake (#59)
#[cfg(windows)]
mod vtbake;
// DILIH_FILLED_LEVELS / DILIH_FILLED_WATCH: a texture shown from the first level that holds bytes, looked at again when the rest come
#[cfg(windows)]
mod filled;
// DILIH_NO_COPY_RETRY / DILIH_TABLED_REMAP: slots the texture pass let go of with their texture not up to date stay in its queue
#[cfg(windows)]
mod requeue;
#[cfg(windows)]
mod texrecheck; // DILIH_TEX_RECHECK=1: whole hashes of textures picked by index on a worker (OP-lite)
// DILIH_SLOT_AUDIT: texture slots that do not show the title's view, with nothing on its way, made due again
#[cfg(windows)]
mod slotaudit;
// DILIH_BAKE_SOURCES: which slots a bake's pass found not all there
#[cfg(windows)]
mod bakesrc;
// DILIH_BAKE_SYNC: the heaps' records brought up to date before a bake's pass
#[cfg(windows)]
mod bakesync;
mod barscope; // DILIH_BARRIER_STATS / DILIH_BARRIER_SCOPE: the title's waits and ours, counted; ours cut to the title's scope
/// (`DILIH_THIN_UPLOAD_EXACT`, off) A pass upload's own copy after the upload
/// gate's: counted, read again, left out when the gate's copy holds its bytes.
#[cfg(windows)]
mod thinstale;
/// Placed texture views made stale by a neighbour's newer view: counted;
/// the rule spares neighbours shorter than 4 KiB (`DILIH_STALE_TEXTURES=start`: not).
#[cfg(windows)]
mod stalelog;
/// (`DILIH_BAKE_TRACE=1`, off) A bake's sources, and one frame's draws', against
/// what the host holds and when their memory was mapped and unmapped.
#[cfg(windows)]
mod baketrace;
#[cfg(windows)]
mod texture;
// DILIH_THIN_UPLOAD_ORDER / DILIH_THIN_HEAP_ORDER: thin lists' pass work claimed in submission order
#[cfg(windows)]
mod thinorder;
// DILIH_THIN_HEAP_FRAMES: the heap pass's refreshes waited for and taken by the frame of the pass
#[cfg(windows)]
mod thinframes;
// DILIH_CPU_SAMPLE: which functions the processor time goes to (cargo xtask cpu-report)
#[cfg(windows)]
mod cpusample;
// DILIH_THREAD_CPU: processor time by thread every 5 s
#[cfg(windows)]
mod threadcpu;
// DILIH_THIN_UPLOAD_ONCE: a claimed upload's own copy left out when its prelude copied the same bytes
#[cfg(windows)]
mod thinonce;
// DILIH_READ_BACK_POOL: read-back buffers of the title's texture copies used again
#[cfg(windows)]
mod backpool;
// DILIH_TWIN_WHOLE: no copy from a depth texture's twin before a write over all of it
#[cfg(windows)]
mod twinwhole;
pub mod timeline;
// DILIH_TITLE_WAITS: the title's threads' waits by thread (the line "title threads")
#[cfg(windows)]
pub mod titlewait;
// DILIH_DLSS_WINDOW_HOLD: the title's address window held while NVIDIA's libraries load
#[cfg(windows)]
pub mod titlewindow;
// DILIH_AMD_LOSS_GUARD, DILIH_AMD_GLASS_PREPASS: AMD-only defaults (Darner's)
#[cfg(windows)]
mod amdguard;
#[cfg(windows)]
pub mod prof; // Tracy zones (--features tracy), DILIH_PIX_MARKERS, DILIH_FRAME_CSV
#[cfg(windows)]
pub mod titlewrite;
#[cfg(windows)]
mod upload;
#[cfg(windows)]
mod askfit; // DILIH_ASK_COST: write-watch calls joined by their fitted cost
mod checklean; // DILIH_CHECK_SPLIT: where checking the copies of title memory goes (5 s line)
mod lookgen; // DILIH_LOOK_GEN: a copy found clean stays clean until a block of its range changes
#[cfg(windows)]
mod watch;
#[cfg(windows)]
pub mod loadmeter; // (coder G) DILIH_LOAD_READ_METER
#[cfg(windows)]
pub mod cardonly; // DILIH_GPU_ONLY_CARD: GPU-only title memory on the card only
#[cfg(windows)]
pub mod cardmips; // DILIH_CARD_MIPS: streamed levels kept on the card by content, repeats served from there (from larp)
pub mod pagekinds; // (coder G) DILIH_PAGE_KINDS (F24/F25)
#[cfg(windows)]
mod texback;
// F11 texture detail meter (DILIH_TEXTURE_DETAIL, off by default).
#[cfg(all(windows, feature = "diagnostics"))]
mod texdetail;

#[cfg(windows)]
pub use host::on_failure;

/// Whether `switch` is on now, if it is one of those `DILIH_AB` turns on and
/// off while the title runs (`ab`).
#[cfg(all(windows, feature = "diagnostics"))]
pub fn switched(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

/// What the frame is at (`copystat::phase`), for the sampling profiler.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    copystat::phase()
}
#[cfg(windows)]
pub use inplace::{title_memory_freeing, title_memory_section, title_memory_section_gone, title_memory_view};
#[cfg(windows)]
pub use shadow::title_memory_write_combined;
#[cfg(windows)]
pub use watch::{
    kernel_writing, title_memory_allocated, title_memory_freed, title_memory_reading, title_memory_remapped,
    Remapping, title_memory_remapping, title_memory_remapping_in, remap_notes_take, title_memory_splitting, title_memory_unmapping, title_memory_written,
};
// (`DILIH_MAP_ONCE`) A page-mapping copy's notes for the texture pass recorded at its end.
#[cfg(windows)]
pub use descriptor::host::remap_gather::{gathered as title_memory_notes_gathered, take_counts as title_memory_notes_gathered_counts};
// (V2, `DILIH_SOFT_VIEWS`) Views of the page-mapping copies kept in the runtime's books alone.
#[cfg(windows)]
pub use watch::{
    SOFT_BY_OUR_FAULT, SOFT_BY_OUR_WRITE, SOFT_BY_TITLE_CALL, SOFT_BY_TITLE_FAULT, SoftViews, soft_make_real, soft_view_counts,
    soft_view_gone, soft_view_noted, soft_view_real, soft_view_would, use_soft_views,
};
#[cfg(windows)]
pub use lockmeter::kernel_will_write; // (coder H) watch::writing, noted for the F23 meter first
