# Credits

This branch (`larp-base`) is **larp** by CNF, imported on 2026-12-05 from the
source archive the owner provided (`src.zip`); updated the same day from a newer archive (SHA-256 `936c4c11afc04b820ba17ac63f12114678adad36cccf2d78339cf5ce776a193b`).
larp is GPL-3.0-or-later (`LICENSE`) and is based on VIctory by Marvisak and its contributors (GPL-3.0).
Changes made at import: the `xtask` policy check and hook, `LARP_SHADERS_DIR` in `apps/larp/build.rs`, this file. Later changes are the commits on top.

Not in the repository: `shaders/replace/*.hlsl|.views|.interface|.hlsli` are larp's translations
of the title's own shader programs, which `docs/asset-policy.md` keeps out. The build reads
them from `LARP_SHADERS_DIR` (on the owner's PC: `C:/path/to/larp-shaders`).

Third-party code shipped by larp:
- D3D12 Memory Allocator (AMD, MIT): `crates/larp-gpu/d3d12ma/` (`LICENSE.txt`, `NOTICES.txt`).
- NVIDIA Image Scaling (NVIDIA, MIT): `crates/larp-gpu/src/nis/NIS_Scaler.h`.
- AMD FidelityFX CAS 1.20190610 (AMD, MIT): `crates/larp-gpu/src/cas/ffx_a.h`, `ffx_cas.h` (`cas/LICENSE.txt`),
  from GPUOpen-Effects/FidelityFX-CAS, unchanged but for `ffx_a.h`'s CPU-only half float tables, cut out (marked there).
- `xtask/` (asset-policy check, git hook) is ours, from DropItLikeItsHot.
- fontdue 0.9.5 (MIT OR Apache-2.0 OR Zlib) with ttf-parser, core_maths and libm (MIT), compiled into larp.exe for
  the overlay's text; the fonts the package ships in `bin\fonts` (Chakra Petch, Inter, JetBrains Mono: SIL OFL 1.1).
  Their licence texts and sources: `package/licenses/fontdue`, `package/licenses/fonts`, `SOURCES.txt`.
- `package/configure.cmd`, `series-x.cmd`, `series-s.cmd`, `bin/configure.ps1`, `bin/launch.ps1` are CNF's, verbatim
  from larp's release package (the tester package, `scripts/package-testers.ps1`, ships them as larp's does).
- `launcher/` and `scripts/build-launcher.ps1` (the larp launcher) are ours, from DropItLikeItsHot's DILIH launcher
  (`launcher/Launcher.cs`, `scripts/build-launcher.ps1`): its theme, controls, options rows and `launcher.ini` taken
  over, its settings remade for larp's `LARP_*` variables.
- Ray-tracing position fetch (`LARP_RT_POSITION_FETCH`: `crates/larp-gpu/src/posfetch.rs`,
  `xtask posfetch610`) is ported from DropItLikeItsHot's prototype (branch `feat/rt-position-fetch`,
  commit 42d3b0ad9, `dilih-gpu` `hwrt/posfetch.rs`). The preview runtime and compiler it uses (Agility SDK
  1.722.0-preview, DXC 1.10.2605.37-preview, Microsoft) are fetched locally, not committed.
- DLSS Ray Reconstruction (`LARP_UPSCALER=dlss-rr`: `crates/larp-gpu/src/gbuffer.rs`, `rrdecode.rs`, the RR path of
  `dlss.rs`) is ours, ported from DropItLikeItsHot (`dilih-gpu` `streamline/rr.rs`, `streamline/rr_decode.rs`; the
  denoiser hashes in `README.md` from its `rrdenoise.rs`), moved from Streamline to direct NGX. NGX feature and
  parameter names are from NVIDIA's public DLSS SDK headers (`nvsdk_ngx_defs_dlssd.h`,
  `nvsdk_ngx_helpers_dlssd_d3d.h`); nothing of NVIDIA's is in the repository.
- `LARP_RT_FAST_TRACE` (`crates/larp-gpu/src/rt.rs`, `fast_trace_flags`) is ours, after DropItLikeItsHot's
  `DILIH_HW_RT_FAST_TRACE` (`dilih-gpu` `hwrt.rs`, branch `integrate/all-on`).
- `LARP_NO_VIGNETTE` (`crates/larp-shader/src/emit/by_hash/no_vignette.rs`, its switch in `by_hash.rs` and the
  launcher's Vignette row) is ours, made for larp-dilih.
- `crates/larp-shader/src/emit/postfx.rs` (`LARP_NO_VIGNETTE`'s radial guard, `LARP_NO_SCREEN_GRADIENT`,
  `LARP_NO_SCREEN_OVERLAY`, `LARP_NO_DOF`) is ported from Darner (TrustNo1/Darner, GPL-3.0) PR #483 by
  theforgotten669, `darner-shader` `emit/postfx.rs`, itself ported from VIda (`victory-shader`'s `emit`); the
  screen gradient after the idea of ZiZc3's VI-Patch "No Dark Edges" (github.com/ZiZc3/VI-Patch; no code or bytes
  of it are here). The PR's executable patches (`vi_patch.rs`: no aim vignette, no lens flare) are not ported:
  they are VI-Patch's, which has no licence. The launcher rows are ours.
- `LARP_NO_LENS_FLARE` (`crates/larp-shader/src/emit/by_hash/no_lens_flare.rs`, its switch in `by_hash.rs` and the
  launcher's Lens flare row) is ours, made for larp-dilih from the title's own programs; no VI-Patch or Darner code
  or bytes.
- `LARP_SHARPEN_MODE=cas` (the CAS path of `crates/larp-gpu/src/sharpen.rs`), `LARP_LUMASHARPEN` and `LARP_VIBRANCE`
  (`crates/larp-gpu/src/postfx.rs`) and their launcher rows are ours, made for larp-dilih; luma sharpening and
  vibrance are written from the published algorithms, with no ReShade or SweetFX source.

- `LARP_FILLED_LEVELS` (`crates/larp-gpu/src/texevents.rs`: `filled_on` and what follows it, `find`) and
  `LARP_CULL_FIRST` (`crates/larp-gpu/src/cullfirst.rs`, its program-name reader and chain names as they were)
  are ours, ported from DropItLikeItsHot (commit 827990626 `DILIH_FILLED_LEVELS`/`DILIH_FILLED_WATCH`, `dilih-gpu`
  `filled.rs`; commit d9bfc1cf9 `DILIH_CULL_FIRST`, `dilih-gpu` `cullwatch.rs` and `pipeline/make.rs`
  `program_name`), fitted to larp's texture registry and pipeline waits.

- From GIMZZY's larp fork v3.0.0 (GPL-3.0-or-later, `COPYRIGHT-GIMZZY.txt`), fitted to larp-dilih:
  `LARP_RECORD_SIDE` (`crates/larp-hle/src/modules/recordside.rs`), `LARP_PRIORITY_BOOST`, `LARP_DENORMALS` and the
  title's `SetThreadPriority` (`modules/placement.rs`), `LARP_BULK_CORES` (`crates/larp-gpu/src/cpus.rs`),
  `LARP_FIRST_DRAW` (`pipeline/make.rs`, its creation-in-play part), `LARP_WC_KEEP` (`wcdemand.rs`),
  `LARP_HEAPL_KEEP` (`modules/heapkeep.rs`, its `1` mode; GIMZZY ported it from the old layer's
  `VICTORY_HEAPL_KEEP`), `LARP_MEMORY_SAVER` (`host.rs` `ram_idle_ms`; GIMZZY credits StarRock, GPL-3.0),
  `LARP_AUDIO_DEVICE_MS` (`modules/audio/device.rs`, the `Initialize` hook of its `audio/dev.rs`) and
  `LARP_NVPROFILE` (`nvprofile.rs`).

- Refused pipelines (`crates/larp-gpu/src/hostcaps.rs`; `retry_conservative` and `LARP_REFUSE_PIPELINES` in
  `pipeline/host.rs`; `indirect::guard`/`bound`; the device-removed data mark in `host.rs`; `translate_conservative`
  and `set_host_min_wave` in `larp-shader`) are ours, from DropItLikeItsHot (branch `fix/larp-refused-pipelines`),
  after a player's report on a larp fork; shared with other larp forks as a patch under GPL-3.0-or-later.

Ported into larp's translator (`crates/larp-shader/src/emit/levers.rs`, each off unless its switch is `1`):
- From DropItLikeItsHot (RicerBoy/DropItLikeItsHot, GPL-3.0-or-later), `crates/dilih-shader/src/emit/`:
  - `LARP_MINMAX_NONZERO` (its `minmax_nz.rs`, after Darner de329bf `DARNER_MINMAX_NONZERO`, GPL-3.0);
  - `LARP_BFE_NATIVE` (its `bfe_native.rs`, after Tidewalk's `bfe_native`, GPL-3.0);
  - `LARP_COLOUR_GUARD` (its `colour_guard.rs`: `DILIH_NAN_GUARD` with `DILIH_HDR_CLAMP`, the bound after Darner);
  - `LARP_BARRIER_UAV` (its `barrier_uav.rs`, after Tidewalk's `barrier_uav` by jarvixaiassistant-glitch, GPL-3.0-or-later);
  - `Module::float_k` in `emit/bitcode/opt.rs` (its `bitcode/opt.rs`).
- Keeping the XMA rings full (`LARP_AUDIO_PRIORITY`, `LARP_AUDIO_BUFFER_MS`, `LARP_XMA_HOLD_MS`, `LARP_XMA_REFILL`:
  `crates/larp-hle/src/modules/audio.rs`) is ours, ported from DropItLikeItsHot's crackle fix (commit a5bf04829,
  defaults from caa712a1b; `dilih-hle` `modules/audio.rs`), fitted to larp's two locks per context.
- An XMA frame read on across the end of its input buffer (`LARP_XMA_CARRY`, `LARP_XMA_KEEP_DRY`;
  `xma::read_frame_across` in `crates/larp-formats/src/xma.rs`, `modules/audio.rs`): ported from DropItLikeItsHot
  4da900355 and 1fa25c727 (`victory-formats` `xma.rs`, `victory-hle` `modules/audio.rs`), with their tests.
- The audio DSP's submissions in turn per stream, its status block of atomics (`crates/larp-hle/src/modules/dsp.rs`):
  ported from DropItLikeItsHot fba29a4a9 by fuzeofficial.
- DirectStorage (`crates/larp-hle/src/modules/dstorage/`) is ours where ported from DropItLikeItsHot: the
  decoded-result store written round under its cap with the index written aside and renamed over, and no growing
  under 20 GB free (ba9803b76, `DILIH_DSTORAGE_DISK_CACHE_GB`; into larp's `store.rs`, `LARP_DSTORAGE_CACHE_GB`),
  hits read straight into the destination (`LARP_DSTORAGE_HIT_DIRECT`) and the workers' stage timing
  (`LARP_DSTORAGE_STAGES`, in `stats.rs`) (0d6870a78), and `same.rs` (`LARP_DSTORAGE_SAME`, 36749795e), which
  DropItLikeItsHot took from readmet3xt-lab/foxhound's DSTORAGE_SAME switch (its 0433dc9, ad49c2d, d406463;
  GPL-3.0).
- BCPack's lanes on AVX2 (`crates/larp-formats/src/bcpack/avx2.rs`, the dispatch and tests in `bcpack.rs`;
  `LARP_BCPACK_SCALAR=1` turns it off): ported from DropItLikeItsHot e4d8ad75c (`DILIH_BCPACK_AVX2`), which
  ported readmet3xt-lab/foxhound's `lanes_slice_avx2`, `ModelTable` and `decode_symbol_model` (its 2262afb by
  Texbirds, "accelerate BCPack CPU decompression"; GPL-3.0). DILIH's `verify` mode is left out.
- From Darner (tyr0nsur/Darner, GPL-3.0), commits by cafe:
  - `LARP_LEGACY_NEUTRAL` (6f070e3, `rdna::NEUTRAL` with `DARNER_RDNA_FLOAT`'s legacy products);
  - `LARP_LEGACY_FINITE` and `Module::assumed_finite` (de329bf, `DARNER_LEGACY_FINITE`);
  - `LARP_MOVREL_WATERFALL` in `src/resource.rs` (de329bf, `DARNER_MOVREL_WATERFALL`);
  - `LARP_TILE_BALANCE_CAP`, off unless `1` (de329bf, `DARNER_SHADER_LOOP_LIMIT_OF`'s default for
    `CS_ShadowTileBalanceRTCost`; cafe measured 0.88 ms less a frame on an RTX 2080 Ti, but here it left
    16 x 16 shadow tiles as staircases, so it is off by default).
- Vendor support (`docs/vendor-support.md`; `crates/larp-gpu/src/vendor.rs` is ours). From gamingwithhomie/larp's
  `amd-test` branch (GPL-3.0): `LARP_LOOP_EXIT` and `LARP_JOIN_EDGES` (ca64b8f7f by ambrosia-works, after
  cool_fox 6becc5fc2 and 1e316adbe); by gamingwithhomie: `LARP_BVH_FENCES` and `LARP_FSR_VERSION` (63a8adf4b, the fences after
  Belobug's AMD fork 72e748ea and Darner's `builder_fences`), `LARP_FSR_AUTO_EXPOSURE` and `LARP_FSR_PRE_EXPOSURE`
  (e576f3f25, after lobomfz's xmem fork PR #442), the 1,000,000-view heap with `LARP_VIEW_HEAP=uncapped` (88f695029,
  after iceboerg00/larp-amd 45cc4f60); here the shader switches are on by default for AMD cards only. `LARP_MAD64_CARRY_DWORDS` is
  ported from DropItLikeItsHot (79c0c93f9, `DILIH_MAD64_CARRY_DWORDS`).
- The AMD retry for console wave64 compute programs a 64-lane host refused (`larp_shader::emit::translate`,
  `with_forced_wave32`): iceboerg00/larp-amd (GPL-3.0), 750aabb by larp-amd-fix, cherry-picked as ae8ef35. Its four
  replacement shaders' `WaveSize(32)` is made here at build time (`apps/larp/build.rs`), the sources not being in
  this repository.

From gamingwithhomie/larp (the larp community repository, github.com/gamingwithhomie/larp, GPL-3.0; branch
`port/larp-homie`): its fixes are cherry-picked with `-x`, keeping each author (translator, crash, saves, storage,
pipeline cache, readback and GPU CPU-overhead fixes; DualSense/DualShock 4 HID, adaptive triggers and PlayStation
prompts, b8c34eb5a). Hand-ported parts, credited in their commits:
- the AMD breakable-glass prepass skip and `LARP_LEAVE_OUT`, HDR10 output (`LARP_HDR`, `crates/larp-gpu/src/hdr.rs`,
  ported there from Darner) and live exposure (`LARP_EXPOSURE`): gamingwithhomie, dfb445b01;
- HDR fixes (GPL-3.0): the HDR10 scene plane as the present's base, Mathi5 (gamingwithhomie/larp 0271a2a76, #1146);
  premultiplied HUD over PQ and PQ-aware frame generation, ZerefDragnee1l (gamingwithhomie/larp 2e9e9fd87);
  `pq_encode`/`pq_word`, their ST 2084 tests and the HDR display pick, after Darner's `host/hdr.rs`
  (d416116ad, 0c5888c9d from Broadside-RT, 45faf75ff #129 by trustno1-coder);
- the DirectStorage and preload tuning switches (`LARP_DSTORAGE_STAGING_MB`, `LARP_DSTORAGE_WORKERS`,
  `LARP_PRELOAD_THREADS`): gamingwithhomie, 6ad6d8778.
- full keyboard and mouse without `bindings.ini` (`LARP_CONTROLS`, the Raw Input mouse look and `controls.ini`,
  `crates/larp-hle/src/modules/gameinput/mouse.rs`): gamingwithhomie, 6ad6d8778.
- the direct 1:1 mouse camera for `controls.ini`'s keyboard and mouse (`LARP_MOUSE_MODE`): the look hook is larp's
  own port of Darner's `mousehook.rs` (TrustNo1, GPL-3.0; `crates/larp-hle/src/mouselook.rs`), the same hook as
  gamingwithhomie's `LARP_MOUSE_CAMERA=direct` (41d8c5f1d by IndianStalker, PR #46); after it, the mouse on the right
  stick while the title has not run the look in 100 ms, and Alt held for the stick (449414335's `right_stick_mouse`,
  greedtv92). The vehicle camera's auto-centre hold (`LARP_VEHICLE_AUTO_CENTER`, `crates/larp-hle/src/vehicle.rs`):
  reduced from gamingwithhomie's `vehicle.rs` (cb4b72167 by r32601366, the 1.5 s `auto` mode 449414335 by greedtv92),
  itself from Darner.

From the community repository gamingwithhomie/larp (GPL-3.0, the public mirror of larp with community PRs):
- PR #432 by Bruno Magalhães (brunofgmag), "Shaders: the tiled shadow programs translate exactly on 32-lane hosts"
  (commit 4f98d8ec0, itself ported from his earlier commit 077f9da): the six `CS_ShadowRenderTiledCascades*` /
  `MiscAlphaPPPC` programs moved from `Rule::LanePairs` to `STRIPPED_GONE`, and in `crates/larp-shader/src/ir.rs` the
  far-jump early-out, scalar phis followed by `without_skips(deep)` and parked pairs in reused lanes (`unspill`), with
  their tests (`ir/tests.rs`), and its `LOOPS_OPEN` list (`emit/by_hash.rs`), which opens the cautious half of
  the stall guard (ported from port/larp-homie) for those programs.
- PR #452 by ZerefDragnee1l, "skip 191ecaed66eea3b1 replacement on NVIDIA 616.x" (commit 3df749625): the NVIDIA driver
  version query (`Host::nvidia_driver_version`) and the skip in `shader_replace::apply`, narrowed to 616.x.
- PR #27 by yyc160, "Index outstanding DirectStorage destinations for pager reuse" (commit 9a25ae90e, merged as
  d5c2908ad; here 25304780c): `crates/larp-hle/src/modules/dstorage/destinations.rs`, the index of the queued reads'
  destinations the streaming pager asks (`destination_in_flight`), and its tests. The commit says it was
  AI-assisted; contributed under the repository's GPL-3.0.

From gamingwithhomie/larp, second port batch (branch `port/homie-fixes-2`; each commit names its upstream commit):
- gamingwithhomie: phone call audio (1250552dd): xapu `DECODE_CONVERT_OPUS`/`CONVERT_PCM` in
  `crates/larp-hle/src/modules/apu.rs`, the XMA2 overlap carry in `crates/larp-formats/src/xma.rs` and
  `modules/audio.rs` (fitted to the XMA rings fix above), `ApuHeapGetState`, the coprocessor table's spare entries.
- susu (860776819): the pipeline bar says "Loading cached pipelines" when the batch comes from the driver's cache
  (01fc8c85c; English only here, larp-dilih has no locales).
- yyc160: the window's picture keeps the run's output size when the UI plane is larger
  (3bde1023c, `crates/larp-gpu/src/output_mode.rs`).
- iws322112: replacement shaders built for both view heap sizes, the wide (2,097,152-view) variants in
  `heap-2097152/` and the larger heap only when every replacement has one (9c0d435c6; Rust and build side only,
  the HLSL is local); gamingwithhomie: no DXIL validator pin (c36328d1a).
- feng: opt-in NVAPI CPU-visible VRAM (`LARP_CVV=1`, F10 "NVAPI CPU-Visible VRAM (CVV)", off by default;
  `crates/larp-gpu/src/nvapi.rs`) for NVIDIA cards with a large BAR where D3D12 has no GPU upload heaps (54064444f).
From gamingwithhomie/larp (GPL-3.0-or-later; branch `port/community-features`), each credited in its commit:
- Monitors that are not 16:9: the letterbox / pillarbox (`planes::aspect_viewport`, `LARP_STRETCH`), c0b99185e by
  gamingwithhomie; the F10 menu and corner panels squeezed to keep their shape (`overlay.rs` `squeeze`), 8c1bd5396 by
  compl3xity1337.
- Native ultrawide output (`apps/larp` hooks `ultrawide_output`, the settings cave, `larp_core::NATIVE_OUTPUT`, the
  dxgi mode, the pillarboxed UI plane and the frontend viewport in `draw.rs`): 8e0097f14 by j, itself Darner's native
  output profile (GPL-3.0-or-later); here for every size wider than 16:9. The swap chain at the native size after
  3bde1023c by yyc160.
- Ultrawide HUD placement and scale (`crates/larp-gpu/src/hud_layout.rs`, the radar viewports in `draw.rs`,
  `hud_placement`, `hud_scale`): 1558f093c by Kassadd (its experimental virtual HUD not ported).
- `LARP_DISPLAY_MODE` (borderless at start): after 6ad6d8778 by gamingwithhomie and bd01a134e.
- First-person view (`crates/larp-hle/src/firstperson.rs`, `first_person`, F7, the camera selector's detour):
  93042a52c by Christopher Helmbold (PR #86 from SheppardX), with gamingwithhomie's merge fix 1d69211c2.
- NVIDIA CPU-visible VRAM (`crates/larp-gpu/src/nvapi.rs`, `LARP_CVV`): 54064444f by feng (PR #104).
- Skipping Bink movies (`crates/larp-hle/src/modules/bink.rs`, `LARP_SKIP_INTRO`, `LARP_SKIP_BINK`): eaf0d1c26 by
  niiniiniintje, from lobomfz/VIctory-xmem (0a4aadf, 25b1a09), written by C-GDev (fork PR 613).
- Mouse buttons bindable in `controls.ini` and the `melee` name: after d2a79dd64 by gamingwithhomie; the one-key Focus
  (`focus`, LS+RS): after c5b085494 by greedtv92.
- The log line naming every `controls.ini` path searched when none is found: 8e294100f by gamingwithhomie.
- From dfb445b01 by gamingwithhomie (HDR10, exposure and the AMD glass skip came earlier, see above; nv-profile is
  CNF's own `nvprofile.rs` here): keyboard key-cap prompts (`LARP_PROMPTS=keys`, fed controls.ini's keys as upstream's
  later `bound_keys` does) and the Z-ROX controller hold (`LARP_TRAINER`, `gameinput.rs` `menu_share`, from Darner /
  Zettrox's `cgbj-controller-hold.patch`).
From other public larp forks (all GPL-3.0; branch `port/other-forks`), each in a commit of its own that names
the fork's commit and keeps its author:
- Bad3r/larp (branch `linux-support`), by Bad3r: the range allocator's `slot_ensure` run under the title's own
  lock and `is_free_node` refusing 0xFFFF (ce57e0e9b, 21809aacd; after VIctory pull request 466 via larp-linux
  94fe1ed, 38dc0ce); 16-bit wave sums over the lanes that run on a 64-lane host (149dc4e1e, after larp-linux
  58d61c9 by Spel0 and f704fb9); a saved frame's rows read only to the last row's texels (86f424933); a released
  piece's queued uploads cancelled before its space rests (the `pieces.rs` part of d541cd53c).
- brunofgmag/larp (gamingwithhomie/larp PR #595), by Bruno Magalhaes (brunofgmag): empty texture heaps kept while
  the card has room (b776ea1bf; `crates/larp-gpu/d3d12ma/` changes marked `larp:`, `cardmem.rs`, `texheap.rs`).
- tomasoft/larp, by Tom Stefanou: 64-bit integer compares dword by dword (1c7f13e89, after
  Victory-Nvidia-optimized), here `LARP_I64_COMPARE_DWORDS`, on by default on AMD cards.
- larpcity/larp pull request #905 (open), by Lakanya, as TrinityForever15/larp-rdna2 carries it (9132ea6d1 port,
  75e58a00f type-safety fix, 69fcca0fd opt-in; by TrinityForever15): `LARP_KEPT_SWEEP`, stale view-heap slots let
  go of released buffers (`crates/larp-gpu/src/descriptor/keptsweep.rs`, `HostHeap::sweep_stale_kept`).
- TrinityForever15/larp-rdna2, by TrinityForever15: no global barrier from a texture access to COMMON
  (56861f089, `Global::global_takes`).
- java1202/larp (gamingwithhomie/larp PR #716), by java1202: oversized indirect dispatches split in four parts
  (780f73ff5, `indirect::SPLIT`).
DLSS frame generation (`crates/larp-gpu/src/dlssfg.rs`, `dlss.rs`, `streamline.rs`):
- The NGX path (the feature made and evaluated through NGX's core, `DLSSG.MultiFrameCount`/`MultiFrameIndex` for
  3x and 4x, shown and paced by larp) is CNF's, from larp's first import (f29cc5efb); larp's newer archive replaced
  it with Streamline, gamingwithhomie/larp kept it. It is the default again; NGX's frame generation capability
  is read with DLSS's (`fg_capability`).
- Streamline as an explicit opt-in (`LARP_FG_BACKEND=streamline` or `sl`; nothing of it loaded otherwise) follows
  gamingwithhomie/larp e79b2405e by r32601366 ("Streamline frame generation and Reflex backend, explicit opt-in");
  the Streamline integration itself stays CNF's (`streamline.rs`).
- The pacer's fixes are already here: "Skip superseded intermediate frames when the pacer wakes late" by yyc160
  (gamingwithhomie/larp ffa799bf7; here b86ea3bb8) and "pace shown frames from when the first generated one is
  made" by Oliwier Kulczycki (ba5dd55c0; here 8b9ecc3ed, `LARP_FG_PACE_MADE`).
- More swap chain buffers for 3x and 4x (`swap_chain_buffers`) after DropItLikeItsHot's victory-line commit
  04a98cb3b by dheerajc8073 (#1233, 8 buffers for up to 6x); here one more than the pictures shown per frame.
- The mods loader and MFG Unlocker loading (`apps/larp/src/mods.rs`; `LARP_MFG_UNLOCKER`, `LARP_MFG_UNLOCKER_DLL`,
  `LARP_NO_MODS`) are gamingwithhomie's, from gamingwithhomie/larp dfb445b01; the `winmm.dll` proxy handling (`load_all`,
  `load_winmm`; its delay-load is left out, larp.exe imports nothing of `winmm.dll`) and `LARP_HOST_NAME` (`apps/larp/src/host_name.rs`) are ABDULKADİR ATEŞ's
  (kadiratesdev), fc2b6b3b0. Here: a `winmm.dll` beside larp.exe counts as MFG Unlocker, `LARP_MFG_UNLOCKER=0` leaves it
  unloaded, and NGX's frame generation capability is logged with the unlocker's state. The MFG Unlocker DLL itself is
  a third party's and is not in the repository or the package.
- The colour without the interface for frame generation (`crates/larp-gpu/src/hudless.rs`, its hooks in `draw.rs`
  and `host.rs`, `DLSSG.HUDLess` and FSR's `hudless` in `dlssfg.rs`/`fsrfg.rs`) is SophieTheDoe's, gamingwithhomie/larp
  0739949c2 (itself after the victory line's hudless capture), with `LARP_FG_HUDLESS=0` from gamingwithhomie,
  334be942a. Here it is not taken while Streamline (which tags its own) generates.
- MVFG, the layer's own motion-vector frame generator for any card (`crates/larp-gpu/src/mvfg.rs`, `mvfg.hlsl`, its
  generator in `dlssfg.rs`, `frame_generator=mvfg`), is Yve's (omnicrash), gamingwithhomie/larp 8f9b63f9f (PR #98),
  ported there from the PS5 version's frame generator as `mvfg.hlsl` says; its `interface` pass is Iván's (7bee226a3).
- DittoSR as an upscaler (`LARP_UPSCALER=dittosr`) and frame generator (`frame_generator=ditto`), a second FidelityFX
  runtime beside AMD's (`ffx::Library`; `crates/larp-gpu/src/ffx.rs`, `fsr.rs`, `fsrfg.rs`, `dlss.rs`, `dlssfg.rs`,
  `apps/larp/src/run.rs`), is Iván's (vancete07), gamingwithhomie/larp 7bee226a3 (PR #170); here the upscaler is 4
  (3 is DLSS Ray Reconstruction) and `LARP_FSR_VERSION` applies to AMD's runtime only. DittoSR's DLL is a third
  party's and is not in the repository or the package. cf5e53051 (its i18n catalogs) has no counterpart here.
- Skodar: the Skodar frame generator (`crates/larp-gpu/src/skodar.rs`, DLSS frame generation through NVIDIA
  Streamline; larp-dilih 1.2.2 Skodar build), after Darner's Streamline driver; `skodar/abi.rs` taken from
  Darner (TrustNo1/Darner, GPL-3.0-or-later).
- cnf-extras public package (7 Dec), GPL-3.0-or-later; authors as stated in the package (additions to CNF's larp,
  source drop 67a25de, which is larp-base e2095cb27 here). Ported, each behind the package's own switch and off by
  default: `LARP_HEAP_AHEAD` (`crates/larp-gpu/src/heaps.rs`), `LARP_COPY_SLABS` and `LARP_ONE_MAKER`
  (`copyslab.rs`, its hooks in `shadow.rs`), `LARP_BUFFER_AHEAD` (`bufahead.rs`, its hooks in `descriptor/host.rs`),
  `LARP_CARD_WAIT` (`host/cardwait.rs`), the end-of-run summary lines (`stall.rs` `on_exit`),
  `LARP_VIEW_FINISH_GUARD` (`apps/larp/src/heap_events/view_guard.rs`), `LARP_FEED_ON_STALL`
  (`crates/larp-hle/src/stallfeed.rs`) and `LARP_RECSET_GUARD` (`recguard.rs`, itself from DILIH's, with the
  package's `hookguard.rs` around it). Here the card slabs are placed as our GPU-owned copies are (the
  enhanced-barrier API, a458e2ef9), and the package's report-only hooks (host stall, view hold, bus account, place
  line, RAM manager) are left out.

From larpcity/larp (the main larp project, github.com/larpcity/larp, GPL-3.0-or-later; branch `port/larpcity-123`):
commits after gamingwithhomie's v1.2.0, cherry-picked with `-x` keeping each author, adapted where larp-dilih
differs (noted in each commit): aptenstudio (3782be1c2, the exact wave32 rules for the shadow-mask, probe and
reflection programs), hederbrian (d241fd198), smacket (658645a97), Pavan Rikhi (1e2ebf448, `larp-core`
`switch.rs`), eyyun (56e8ad001, 419f724ad), vanya890 (c8cbcec70, bc426bfc8), Zeref / ZerefDragnee1l (e108d2478,
a9a94f505), ExzoTikStyle (ff772f36e, 297d8852c), P2xe1 (0b83a2186, 4e27c791e).

From CNF's larp source of 2026-12-07 (the owner's `CNF-larp-source-2026-12-07.zip`, GPL-3.0-or-later; branch
`port/cnf-1207`), each in a commit of its own naming its origin as that source credits it:
- the static sampler order on NVIDIA (`crates/larp-gpu/src/pipeline/samplers.rs`): larpcity/larp 3a4c0c782
  (#1858) by Oztürk Yunus, cherry-picked with `-x` (the source carries the same fix from DelusionFix 1.5.2);
- `LARP_SEND_AS_PREPARED` (`crates/larp-gpu/src/host/sendprep.rs`, taken whole, its hooks in `host.rs` and
  `queue.rs`): cnf-extras (`public-package-7dec`) by MackarelGhost, as the source ports it;
- `LARP_SCOPED_COPY_BARRIER`, `LARP_BARRIER_DEDUP` (`crates/larp-gpu/src/barriers.rs`), `LARP_DENORMALS`
  (`crates/larp-hle/src/modules/placement.rs` `console_float_mode`, off by default here) and the swap chain made
  again for a destroyed window (`host.rs`): DelusionFix (DelusionalWizard/DelusionFix 1.5.0 and 1.5.2,
  GPL-3.0-or-later), by DelusionalWizard, as the source ports them;
- `LARP_TILE_ALLOC_PATCH` (`crates/larp-shader/src/tile_alloc.rs`, taken whole, off by default here): DelusionFix
  v1.2.0 (833665428) by DelusionalWizard, as the source carries it.

From DelusionFix v1.6.0 (github.com/DelusionalWizard/DelusionFix, GPL-3.0, by DelusionalWizard; branch
`port/delusionfix-160`), each in a commit of its own, fitted to larp-dilih and off by default here:
`LARP_BYPASS_GAME_TAA` (`crates/larp-hle/src/settings.rs` `bypass_taa`, `crates/larp-gpu/src/dlss.rs`
`external_active`; DelusionFix carries it from CNF's larp source of 2026-12-07, `external_active` from larp 1.1.11
by gamingwithhomie); `LARP_EVEN_PACING` (`crates/larp-gpu/src/frame.rs` `even_pacing`, `even_begin`; from VIda-LARP
by Zelbrad, via larp-frontier and CNF's source); `LARP_KEPT_MAX_MB` (`crates/larp-gpu/src/mips.rs` `kept_cap`;
DelusionFix's budget-based kept-mip cap, which it credits to community larp 1.2).

A community patch via nullpaste.org/rAgI_uV_eEkj (author not known; branch `fix/shadow-blocks`): the whole-wave
rules for the deferred lighting pass and the ray-traced local shadows trace pass, `OPT_PASSES`,
`LARP_SHADER_SAVE_ONLY`, and edits to six local replacement shaders (not in the repository). Its lane-pair rules
for eleven tiled shadow programs are left out: larp-dilih translates those in the stripped form (ef6f8cf13).

- GIMZZY's larp fork v3.0.0 (GPL-3.0-or-later; `COPYRIGHT-GIMZZY.txt` there, parts from Darner, GPL-3.0):
  `LARP_RT_STRUCT_CACHE` (`crates/larp-gpu/src/rt/cache.rs` and its hooks in `rt.rs`), `LARP_SLFG_*` (`dlssfg.rs`),
  `LARP_CARD_WAIT` (`crates/larp-gpu/src/host/cardwait.rs`), `LARP_INTERP_HIGH_HALF`
  (`crates/larp-shader/src/emit/interphigh.rs`; its lowering is Darner's fix, VIctory e29391f, as GIMZZY notes),
  `LARP_F16_NATIVE` (`crates/larp-shader/src/emit/f16native.rs`, `Lower::f16_short`), `LARP_CARD_RESERVE_MB`
  (`cardmem.rs`). Ported in part (report modes left out where noted in the code); no replacement shaders of it are here.

From larpcity/larp's open pull requests (github.com/larpcity/larp, GPL-3.0-or-later; branch
`port/upstream-prs-124`, for 1.2.4): read from each PR's diff and ported by hand, one commit per PR naming it and
its author:
- #2120 by scratchyone: `LARP_VRS` (`crates/larp-gpu/src/vrs.rs` and its list slots).
- #2112 by scratchyone: `LARP_BATCH_TRANSITIONS` (`crates/larp-gpu/src/barriers.rs` `title_transitions`).
- #1925 by MoonYueya (after #481 by ZerefDragnee1l): `LARP_WARM_ROOT_SKIP` (`pipeline/blobs.rs`
  `pass_over_if_on_disk`, `pipeline/host.rs` `serialize_root_signature`).
- #2133 by amazedturnip: checked arithmetic in `apps/larp/src/agility.rs` `exported_sdk_version` (and its tests).
- #2161 by amazedturnip: `crates/larp-pipeline/src/cache.rs` `create_tmp`.
- #2096 by egemego: `LARP_W32_DST_READS` (`crates/larp-shader/src/emit/lower.rs` `lane_uniform_with`, the DPP
  write masks; switch in `emit/levers.rs`).
- #2095 by egemego (in part): `LARP_ISA_EXACT` (`crates/larp-shader/src/emit/lower.rs` `src_bits`, the
  `v_mov_b32`/`v_cndmask_b32` and `v_cvt_rpi_i32_f32` paths; switch in `emit/levers.rs`).
- #2073 by RussianSanta12 (after #1017 by Doffi4), in part: `LARP_TEX_BLOCK_MB` (`crates/larp-gpu/src/texheap.rs`
  `block_for`), `LARP_ALIAS_RESIDENCY` (`poolheap.rs` `high_residency`).
- #2136 by 4ledmt and #1122 (merged upstream) by skid: `LARP_STREAM_AUTO` (`crates/larp-gpu/src/pager.rs`
  `auto_stream_budget`, `card_memory`).
- #2004 by egemego: `LARP_RT_SANITIZE` (`crates/larp-gpu/src/rt.rs` `DECODE`/`POSITIONS` guards, `decode_limit`).
- #2010 by egemego, in part: self-copy and zero-flag depth clear guards, `resolve_range_fits`
  (`crates/larp-gpu/src/list.rs`).
- #2035 by egemego: `crates/larp-hle/src/modules/lifecycle.rs` `close_request`.
- #2111 by scratchyone: `LARP_DLSS_CROP_PADDING` (`crates/larp-gpu/src/dlss.rs` `crop_grid_padding`).
- #1774 by AntoanBG3: `crates/larp-gpu/src/copyback/readbacks.rs` `compare_seqlocked`, `begin_land`/`finish_land`/
  `finish_upload` (and its tests).
- #553 by dot-mike: `LARP_TINT_FIX` (`apps/larp/src/tintfix.rs`; its empty-slot test made exact with `vpabsb`).


For 1.2.4 (branch `next/1.2.4`):
- hawttawtyprincess's larp fork (GPL-3.0), commit a1ee1819a: the dynamic weather fix (`crates/larp-hle/src/weatherfix.rs`,
  `apps/larp/src/hooks.rs` `weather_fix`), itself a port of ZiZc3's VI-Patch weather fix (story flag mapping by ZiZc3,
  TaPiOn- and idarius) and lowbit's ps5-gta6-weather (GPL-3.0). Adapted: only the weather pieces are taken.
- Bad3r/larp (branch `linux-support`), commit 631cbf0f1 (from larp-linux 9a1a24e): the back-buffer pool size and the
  removed unused-space break (`apps/larp/src/hooks.rs`, `crates/larp-game/src/hooks.rs` `backbuffer_pool`).
