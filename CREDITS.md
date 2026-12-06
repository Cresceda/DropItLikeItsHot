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
- `LARP_SHARPEN_MODE=cas` (the CAS path of `crates/larp-gpu/src/sharpen.rs`), `LARP_LUMASHARPEN` and `LARP_VIBRANCE`
  (`crates/larp-gpu/src/postfx.rs`) and their launcher rows are ours, made for larp-dilih; luma sharpening and
  vibrance are written from the published algorithms, with no ReShade or SweetFX source.

- `LARP_FILLED_LEVELS` (`crates/larp-gpu/src/texevents.rs`: `filled_on` and what follows it, `find`) and
  `LARP_CULL_FIRST` (`crates/larp-gpu/src/cullfirst.rs`, its program-name reader and chain names as they were)
  are ours, ported from DropItLikeItsHot (commit 827990626 `DILIH_FILLED_LEVELS`/`DILIH_FILLED_WATCH`, `dilih-gpu`
  `filled.rs`; commit d9bfc1cf9 `DILIH_CULL_FIRST`, `dilih-gpu` `cullwatch.rs` and `pipeline/make.rs`
  `program_name`), fitted to larp's texture registry and pipeline waits.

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
- DirectStorage (`crates/larp-hle/src/modules/dstorage/`) is ours where ported from DropItLikeItsHot: the
  decoded-result store written round under its cap with the index written aside and renamed over, and no growing
  under 20 GB free (ba9803b76, `DILIH_DSTORAGE_DISK_CACHE_GB`; into larp's `store.rs`, `LARP_DSTORAGE_CACHE_GB`),
  hits read straight into the destination (`LARP_DSTORAGE_HIT_DIRECT`) and the workers' stage timing
  (`LARP_DSTORAGE_STAGES`, in `stats.rs`) (0d6870a78), and `same.rs` (`LARP_DSTORAGE_SAME`, 36749795e), which
  DropItLikeItsHot took from readmet3xt-lab/foxhound's DSTORAGE_SAME switch (its 0433dc9, ad49c2d, d406463;
  GPL-3.0).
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

From gamingwithhomie/larp (the larp community repository, github.com/gamingwithhomie/larp, GPL-3.0; branch
`port/larp-homie`): its fixes are cherry-picked with `-x`, keeping each author (translator, crash, saves, storage,
pipeline cache, readback and GPU CPU-overhead fixes; DualSense/DualShock 4 HID, adaptive triggers and PlayStation
prompts, b8c34eb5a). Hand-ported parts, credited in their commits:
- the AMD breakable-glass prepass skip and `LARP_LEAVE_OUT`, HDR10 output (`LARP_HDR`, `crates/larp-gpu/src/hdr.rs`,
  ported there from Darner) and live exposure (`LARP_EXPOSURE`): gamingwithhomie, dfb445b01;
- the DirectStorage and preload tuning switches (`LARP_DSTORAGE_STAGING_MB`, `LARP_DSTORAGE_WORKERS`,
  `LARP_PRELOAD_THREADS`): gamingwithhomie, 6ad6d8778.
- full keyboard and mouse without `bindings.ini` (`LARP_CONTROLS`, the Raw Input mouse look and `controls.ini`,
  `crates/larp-hle/src/modules/gameinput/mouse.rs`): gamingwithhomie, 6ad6d8778.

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
