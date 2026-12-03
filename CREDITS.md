# Credits

DILIH is free software under the GNU General Public License, version 3 or later (see `LICENSE`).
It is built on the VIctory emulator and contains code and ideas from the projects below, whose
authors keep their copyright. Their code is used under the licences listed; the GPL requires
this list and the licence to stay with every copy of DILIH and its source.

| Project | Licence | Where DILIH uses it (files that carried the notice) |
|---|---|---|
| readmet3xt-lab/foxhound: launcher, DLSS/frame generation, meters and ports | GPL-3.0 | `README.md`, `apps/dilih/src/run.rs`, `crates/dilih-gpu/src/chunks.rs`, `crates/dilih-gpu/src/copystep.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/draw.rs` and 37 more |
| Darner (tyr0nsur/Darner mirror): hardware ray tracing (native ray tracing, once called RT v2); the ideas of comparing big card copies in part, leaving out full waits with nothing written since, and skipping unchanged table entries (rewritten); frame pacing and evenness, fitted write-watch ask cost, allocation ahead and recycled buffers, unlocked write faults, the graphics heap mirror and 256-byte constant buffers, the card-memory governor, compile admission and texture detiling on the card recorded in the list prelude (ported); the shader translation levers: finite reads for the legacy product, waterfall loops over an M0 index, constant buffer rows out of loops, per-program loop limits, the unfolded wave64 programs (rewritten); 1440p output on the Series S profile, its output reservation grown (ported); with thin lists, the texture pass's uploads and the heap buffer pass's refreshes claimed by the next submission in submission order (rewritten); float colour exports held to what every float target keeps (the largest 10-bit float), gray stand-ins for 1D, 3D and cube views while their texture is not there (rewritten) | GPL-3.0 | `crates/dilih-shader/src/emit/colour_guard.rs`, `crates/dilih-gpu/src/descriptor/host/neutral.rs`, `crates/dilih-gpu/src/gpu_detile.rs`, `crates/dilih-gpu/src/texture.rs`, `crates/dilih-gpu/src/thinorder.rs` (prelude-recorded detile), `crates/dilih-gpu/src/heap_twin.rs`, `crates/dilih-gpu/src/governor.rs`, `crates/dilih-gpu/src/compileadmit.rs`, `crates/dilih-gpu/src/askfit.rs`, `crates/dilih-gpu/src/host/standby.rs`, `crates/dilih-gpu/src/host/recycle.rs`, `crates/dilih-gpu/src/host/pace.rs`, `crates/dilih-gpu/src/host/evenness.rs`, `crates/dilih-gpu/src/host/fetchstep.rs`, `crates/dilih-gpu/src/host/partial.rs`, `crates/dilih-gpu/src/watch.rs` (unlocked faults), `crates/dilih-game/src/graphics.rs`, `crates/dilih-hle/src/modules/xmem.rs` (private heap), `crates/dilih-gpu/src/list.rs`, `crates/dilih-gpu/src/cardledger.rs`, `crates/dilih-gpu/src/descriptor.rs`, `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/dxr_frame.rs`, `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/hwrt.rs`, `crates/dilih-shader/src/emit/levers.rs`, `crates/dilih-shader/src/emit/bitcode/finite.rs`, `crates/dilih-shader/src/emit/bitcode/rows.rs` and 14 more |
| fxceless/victory-fork and victory-gta6: the VIctory fork DILIH is based on | GPL-3.0-or-later | `README.md`, `crates/dilih-gpu/src/cores.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/pipeline.rs` and 13 more |
| cool_fox: wave-wide defaults, view kinds | GPL-3.0 | `crates/dilih-gpu/src/chunks.rs`, `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/host/send.rs`, `crates/dilih-gpu/src/list.rs`, `crates/dilih-gpu/src/pipeline/library.rs` and 10 more |
| Prometheus: legacy DXR ray-query injection (once called native DXR) | GPL-3.0-or-later | `apps/dilih/src/run.rs`, `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/dxr_decode.rs`, `crates/dilih-gpu/src/dxr_load.rs`, `crates/dilih-gpu/src/lib.rs`, `crates/dilih-gpu/src/memory.rs` and 9 more |
| UranusT | GPL-3.0 | `crates/dilih-gpu/src/copystep.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/frame.rs`, `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/host/card_steps.rs`, `crates/dilih-gpu/src/pool.rs` and 8 more |
| DexNom/VIctory: native 1440p, ray dispatch thread counts, cube gradients | GPL-3.0-or-later | `apps/dilih/src/native_1440p.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/external.rs`, `crates/dilih-gpu/src/streamline.rs`, `crates/dilih-gpu/src/streamline/plan.rs` and 7 more |
| Kryogenik and Whiplash forks: stutter fixes | GPL-3.0 | `apps/dilih/src/run.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/dxr_decode.rs`, `crates/dilih-gpu/src/indirect.rs`, `crates/dilih-gpu/src/pipeline/library.rs` and 7 more |
| Belobug/VIctory-Belobug-AMD (beloooo): builder fences, ambient stand-in idea, pipeline workers | GPL-3.0 | `crates/dilih-gpu/src/ambient.rs`, `crates/dilih-gpu/src/descriptor.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/heap_marks.rs`, `crates/dilih-gpu/src/pipeline/host.rs`, `crates/dilih-gpu/src/pipeline/make.rs` and 5 more |
| VIctory-RDNA4-share (the RX 9070 XT fork; commits by "mega", and beloooo's RX 9070 XT fixes it carries): driver compiler fault guard, adapter choice, AMD warm process cap, RDNA legacy-product zeros, array-view levels, sampler bounds, arena budget (ideas re-implemented, no code copied) | GPL-3.0-or-later | `apps/dilih/src/warm.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/pipeline/driver_guard.rs`, `crates/dilih-gpu/src/pipeline/make.rs`, `crates/dilih-gpu/src/sampler.rs`, `crates/dilih-gpu/src/shadow.rs`, `crates/dilih-shader/src/emit/mod.rs` |
| Neptune: profiling findings (barrier narrowing, heap sync) | GPL-3.0 | `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/host/card_steps.rs`, `crates/dilih-gpu/src/lib.rs`, `crates/dilih-gpu/src/shadow.rs`, `crates/dilih-gpu/src/tiled.rs` and 4 more |
| trustno1-coder/VIctory-NVIDIA: lighting and reflections stand-ins, BC7 fix, open-water fix | GPL-3.0 | `README.md`, `crates/dilih-formats/src/bcpack.rs`, `crates/dilih-gpu/src/ambient.rs`, `crates/dilih-gpu/src/cores.rs`, `crates/dilih-gpu/src/descriptor/host.rs`, `crates/dilih-gpu/src/draw.rs` and 3 more |
| Leslie-d-a/VIctory-NVIDIA-HWRT: hardware ray tracing | GPL-3.0 | `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/hwrt.rs`, `crates/dilih-hle/src/modules/xboxbvh.rs`, `crates/dilih-shader/src/emit/lift.rs`, `crates/dilih-shader/src/emit/lower.rs`, `crates/dilih-shader/src/emit/mod.rs` and 1 more |
| dakisback2/VIctory-Nvidia-Linux: hardware ray tracing (original) | GPL-3.0 | `crates/dilih-gpu/src/hwrt.rs`, `crates/dilih-hle/src/modules/xboxbvh.rs`, `crates/dilih-shader/src/emit/lift.rs`, `crates/dilih-shader/src/emit/lower.rs`, `crates/dilih-shader/src/emit/mod.rs`, `crates/dilih-shader/src/emit/shader.rs` |
| Marvisak/VIctory: the original VIctory emulator | GPL-3.0-or-later | `README.md`, `apps/dilih/src/run.rs`, `crates/dilih-loader/src/lib.rs`, `docs/README-fxceless.md`, `docs/findings.md` |
| HotScarlett: reflection miss rule, ambient tweaks | GPL-3.0-or-later | `crates/dilih-gpu/src/ambient.rs`, `crates/dilih-gpu/src/draw.rs`, `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/texture.rs` |
| XCL (ivall/xcl): the texture tiler's test digests and pipe/packer findings; the design of the tile image (its code in `tiled.rs` was replaced by DILIH's own); the console-only instruction decoder and its emulation, once used unchanged, were replaced by DILIH's own code written from the processor manuals, after their behaviour was recorded as the tests in `console_insn_tests.rs`; the ideas of emulating the title's `clzero` loop in one exception and of the SSE4a prefix rules stay | GPL-2.0-only (none of its code remains in DILIH) | `crates/dilih-formats/src/texture.rs`, `crates/dilih-gpu/src/tiled.rs` (design only), `crates/dilih-loader/src/console_insn.rs` and `console_insn_tests.rs` (ideas and recorded behaviour only) |
| soldsawn: pixel ordered-section fix | GPL-3.0 | `crates/dilih-hle/src/modules/dstorage.rs`, `crates/dilih-shader/src/emit/container.rs`, `crates/dilih-shader/src/emit/lower.rs`, `crates/dilih-shader/src/emit/mod.rs` |
| ToLIManl/VIctory-Hydra | GPL-3.0 | `crates/dilih-loader/src/engine.rs`, `crates/dilih-loader/src/lib.rs`, `crates/dilih-loader/src/site_patch.rs` |
| vesper | GPL-3.0 | `crates/dilih-gpu/src/frame.rs`, `crates/dilih-gpu/src/host/send.rs`, `crates/dilih-hle/src/modules/gameinput.rs` |
| Biskwit/VIctory-reloaded | GPL-3.0 | `crates/dilih-gpu/src/host.rs`, `crates/dilih-gpu/src/host/card_steps.rs` |
| Yaekai/victory-scarlett-3070: NVIDIA-tuned renderer base | GPL-3.0 | `README.md`, `crates/dilih-gpu/src/ambient.rs` |
| avatarmanz/VIctory-7900XTX | GPL-3.0 | `crates/dilih-gpu/src/watch.rs`, `crates/dilih-shader/src/emit/lower.rs` |
| myokex/victory-amd | GPL-3.0 | `crates/dilih-shader/src/emit/lower.rs`, `docs/README-fxceless.md` |
| rorodev6/victory-nvidia-megafork | GPL-3.0 | `crates/dilih-loader/src/lib.rs`, `crates/dilih-loader/src/watchdog.rs` |
| Dolberthi | GPL-3.0 | `crates/dilih-core/src/logging.rs` |
| El1xr | GPL-3.0 | `crates/dilih-gpu/src/ambient.rs` |
| FQY55kai/ZJOU-VICTORY | GPL-3.0 | `docs/findings.md` |
| KyleS98/VIctory-Neo | GPL-3.0 | `crates/dilih-gpu/src/ambient.rs` |
| LloydNicholson/VIctory-Linux | GPL-3.0 | `crates/dilih-gpu/src/indirect.rs` |
| Op-lite/victory-scarlett: scarlett renderer | GPL-3.0 | `README.md` |
| PalmVIDev | GPL-3.0 | `crates/dilih-gpu/src/shadow.rs` |
| ProjectLeonida/mandy | see project | `crates/dilih-gpu/src/ambient.rs` |
| Trexies | GPL-3.0 | `crates/dilih-formats/src/texture.rs` |
| TuxBox | GPL-3.0 | `crates/dilih-gpu/src/hwrt.rs` |
| ZigZagBoi1/ScarlettPort | see project | `crates/dilih-loader/src/watchdog.rs` |
| akimfomin/VIctory-NVIDIA-Lab: scratch/instance lease pool idea | GPL-3.0 | `crates/dilih-gpu/src/hwrt.rs` |
| allforks | GPL-3.0 | `crates/dilih-gpu/src/device.rs` |
| lucaseddd/victory-rea | GPL-3.0 | `crates/dilih-loader/src/engine.rs` |
| mrvdkpro/VIctory-NativeRT: safe structure inputs (index clamp, vertex sanitising) | GPL-3.0 | `crates/dilih-gpu/src/hwrt.rs` |
| triippywhale | GPL-3.0 | `crates/dilih-gpu/src/list.rs` |
| vitutu1/victory-perf | GPL-3.0 | `crates/dilih-loader/src/watchdog.rs` |
| jaxe (eikkapine/jaxe): the LDS accumulator starts stored by every thread before the program (the water's tiled light programs), and a wave64 `ds_bpermute_b32` reading its own 32-lane half only (rewritten) | GPL-3.0 | `crates/dilih-shader/src/emit/lds_seed.rs`, `crates/dilih-shader/src/emit/half_permute.rs`, `crates/dilih-shader/src/emit/wave64_tests.rs` |
| FFmpeg: the XMA (WMA Pro) frame decoder follows `wmaprodec.c`; its tables are converted from `wmaprodata.h` | LGPL-2.1-or-later | `crates/dilih-formats/src/xma.rs`, `crates/dilih-formats/src/xma/tables.rs` |
| Mesa (AMD's address library, addrlib): the GFX10 texture tiling algorithm | MIT | `crates/dilih-formats/src/texture.rs` |

Earlier versions of these files carried the notices in place; this file collects them. The full
history of each change, with its source, is in the git log.
