# Vendor support: AMD, NVIDIA and Intel cards; AMD and Intel processors

larp is built and measured on one PC: an AMD Ryzen 7 9800X3D with an NVIDIA RTX 5080. Everything below
marked "untested" has not been run on that hardware here. It comes from other forks' reports and from
code that is unit-tested only.

At start larp prints one line about the card (`gpu ...`, also in the log as `host GPU: ...`): maker,
name, driver, shader model, wave sizes, mesh and ray-tracing tiers, 64-bit integer ops, GPU upload
heaps (ReBAR), memory, and what larp does differently on that card. Testers: always send this line.

## What each card needs

| Needs | Why |
|---|---|
| D3D12, shader model 6.6, enhanced barriers | Translated shaders and the layer's barriers. Without them there is no host device. |
| Mesh shaders (tier 1) | The title's geometry programs are translated to mesh shaders. There is no fallback, so a card without them loses those draws. |
| Ray tracing tier 1.1 | Hardware ray tracing (inline ray queries). Below 1.1 the RT path is off. |
| A discrete card | On a laptop whose default GPU is integrated, larp picks the first discrete SM 6.6 card. `LARP_D3D12_ADAPTER=<index or name part>` picks another. |

## Matrix by GPU maker

| | NVIDIA (RTX 20 and later) | AMD (RDNA 2 and later) | Intel Arc (Alchemist, Battlemage) |
|---|---|---|---|
| Status | Tested (RTX 5080) | Untested here; community reports | Untested anywhere we know of |
| Upscaler default | DLSS, else FSR | FSR (FSR 4 on RDNA 4, else 3.1) | FSR 3.1 |
| DLSS / DLSS-RR asked | Used | Gives FSR | Gives FSR |
| Frame generation | DLSS-FG through NGX (RTX 40 2x, RTX 50 up to 4x) or FSR | FSR (DLSS asked gives FSR) | FSR |
| Streamline | Loaded only with `LARP_FG_BACKEND=streamline` and its folder | Not loaded | Not loaded |
| Reflex | Driver's NVAPI, or through Streamline | Off (no AMD Anti-Lag in larp) | Off |
| Driver profile (`larp nvprofile`) | Shader heap setting | Nothing to do | Nothing to do |
| Console wave64 compute | 32-lane forms (the console's wave split into two host waves) | Runs at wave64, as on the console; a program that does not translate so gets the 32-lane forms | 32-lane forms |
| AMD shader switches | Off | On (see below) | Off |
| View heap | 1,000,000 views (the driver's cap) | 1,000,000 by default (was 2,097,152) | 1,000,000, or the driver's cap |
| Known issues | - | Breakable glass prepass crashes `amdxc64` (left out; `LARP_AMD_GLASS_PREPASS=1` keeps it); amdxc64 null fault on buffer size queries (fixed, from port/larp-homie) | Arc B580 hung with a mesh pipeline left bound (upstream fix 63d8873c2); not ported (see below) |

### NVIDIA

Nothing changes: the defaults are the ones the project measures. DLSS, Ray Reconstruction, DLSS frame
generation, Reflex and the driver profile are used where the driver and the model files are there.

### AMD

- **Upscaler and frame generation.** DLSS and DLSS-RR settings (the launcher's or `settings.ini`'s)
  give FSR on a card without NGX. NGX is not loaded on a non-NVIDIA card, nor are Streamline and NVAPI.
  Before this change, a saved `dlss` or `dlss-rr` choice on an AMD card ran the title's own upscaler.
- **Wave64.** RDNA runs both wave32 and wave64 (`WaveLaneCountMax` 64). A console wave64 compute
  program that reads other lanes gets `WaveSize(64)` and runs as the console runs it. There is no
  half-wave exchange through group memory, none of the wave32 by-hash replacements, and it is exact.
  On NVIDIA and Intel the same programs need the 32-lane forms (exchanges, lane pairs, local waves),
  some of them approximate. So native wave64 should be the faster and more exact path on AMD.
  It has not been measured. `LARP_HOST_MAX_WAVE=32` makes the 32-lane forms on AMD too, for an A/B.
  A wave64 program refused where not every lane runs (16-bit wave sums under a per-lane branch,
  lane masks read as data) is tried again without its early-outs and skips. One that still does
  not translate is translated with the 32-lane forms and declares `WaveSize(32)`, which RDNA also
  runs. Before this, such programs were dropped on AMD. Every program that translated before is
  unchanged (iceboerg00/larp-amd@750aabb, by larp-amd-fix). The replacement shaders, made on NVIDIA, run in
  waves of 32 on AMD too: the build pins `[WaveSize(32)]` on each compute replacement that declares
  no wave size (750aabb pinned four in the sources, which are not in this repository).
- **View heap.** The replacement shaders are built for the 1,000,000-view heap: null slot 999,999,
  the title's end and heap view at fixed slots. An AMD card takes a 2,097,152-view heap, and
  the replacements then read other slots, giving black textures and black RT lighting (homie
  amd-test 88f695029, issues #4, #8, #21, #39). The heap is now 1,000,000 views on every card.
  `LARP_VIEW_HEAP=uncapped` asks for the larger one.
- **AMD shader switches** (on by default on AMD cards under Windows; `=0` turns each off, `=1` turns
  it on elsewhere; off under Wine, where they were never measured):

  | Switch | What | From |
  |---|---|---|
  | `LARP_LOOP_EXIT` | A loop's iteration limit leaves through the loop's exit instead of a return in the latch. AMD's compiler kept every value live through such loops (256 VGPRs and spills, 144 without). | cool_fox 6becc5fc2 via homie amd-test ca64b8f7f |
  | `LARP_JOIN_EDGES` | Empty edge blocks are left out, so a loop has one exit block. Exact (144 to 72 VGPRs on one program). | cool_fox 1e316adbe via ca64b8f7f |
  | `LARP_MAD64_CARRY_DWORDS` | The `v_mad_u64_u32` carry is compared dword by dword. AMD's compiler got the 64-bit compare wrong in 124 of 324 cases on an RX 7900 XT. Exact everywhere. | DILIH 79c0c93f9 |
  | `LARP_I64_COMPARE_DWORDS` | Every 64-bit integer compare (`v_cmp_*_u64`/`_i64`) is made dword by dword, high first. AMD's compiler orders 64-bit integers as if their dwords were swapped when the operands share a dword (RX 9070, gfx1036, R9700). Exact everywhere. | tomasoft/larp 1c7f13e89 (Tom Stefanou, after Victory-Nvidia-optimized) |
  | `LARP_BVH_FENCES` | A device memory fence before each atomic in the console's BVH builder programs. | Belobug's AMD fork 72e748ea, Darner `builder_fences`, homie amd-test 63a8adf4b |

- **FSR switches** (any card, off unless set): `LARP_FSR_VERSION=3` (or `3.1`, `4.0.2`, ...) takes
  that upscaler from AMD's runtime instead of the newest. `LARP_FSR_AUTO_EXPOSURE=0` makes the
  upscaler without auto exposure. `LARP_FSR_PRE_EXPOSURE=<number>` replaces the pre-exposure (`0.25`
  with auto exposure off was reported against FSR 4's dark shadows on RDNA 3/4).
- **From port/larp-homie:** the `amdxc64` buffer-size handle fix (RX 9060 XT/9070/9070 XT exit
  -1073741819) and leaving out the breakable glass prepass (`LARP_AMD_GLASS_PREPASS=1` keeps it).
- **Not ported:** DILIH's AMD loss guard (it turns DILIH's relay off; larp has no relay). DILIH's
  "at most eight warm processes on AMD" (larp has no warm processes). `LARP_LEGACY_FINITE`, which
  Darner kept off for speckles, is already off by default in larp.

### Intel Arc

- Upscaler, frame generation, Reflex, Streamline and the driver profile behave as on AMD: FSR, with
  NVIDIA's features left out.
- Waves: Arc reports at most 32 lanes, so the 32-lane forms are used, as on NVIDIA.
- **Known risk: mesh pipelines.** In the upstream layer an Arc B580 hung (`DXGI_ERROR_DEVICE_HUNG`) whenever a
  mesh pipeline stayed bound while copies, clears, dispatches or barriers were recorded after it.
  The upstream fix (63d8873c2) binds a vertex-only "rest" pipeline before such work. larp's list
  recording is structured differently (no `title_call` seam), so the fix was not ported blind. If an
  Arc tester's run hangs, this is the first suspect.
- Pixel and vertex programs run at whatever wave size the driver picks (8, 16 or 32 lanes on Intel).
  Translated code that treats a lane mask as data assumes 32 or 64 lanes. Untested.

## Matrix by processor

| | AMD (Zen 2 and later) | Intel (12th gen and later, hybrid P/E) |
|---|---|---|
| Console-only instructions | `monitorx`/`mwaitx`, `clzero`, SSE4a run natively | Replaced at their first fault (`LARP_PATCH_WAITS`, `LARP_PATCH_CLZERO`); `extrq`/`insertq` emulated each time |
| Thread placement | `LARP_CORES=fast` (default) | `fast` binds title threads to P-cores. With few P-cores (i5 6P, i3), try `LARP_CORES=free` |
| Status | Tested (9800X3D) | Unit-tested; no Intel run here |

Every GPU maker works with either processor. The two choices are independent.

## Recommended settings

| Card | Settings |
|---|---|
| NVIDIA RTX | Defaults. DLSS Quality + Ray Reconstruction where the model files are there. |
| AMD RDNA 4 | Defaults (FSR 4). If shadows look dark: `LARP_FSR_AUTO_EXPOSURE=0` and `LARP_FSR_PRE_EXPOSURE=0.25`. |
| AMD RDNA 2/3 | Defaults (FSR 3.1). ReBAR on. |
| Intel Arc | Defaults (FSR 3.1). ReBAR on (Arc needs it). |
| Any, laptop | Check the `gpu` line names the discrete card; else `LARP_D3D12_ADAPTER=<name part>`. |

## Tester checklist

Run the build once to the world (load a save), walk or pan for two minutes, then quit. Send back:

1. The `gpu` line from the start output, or the `host GPU:` line from the log. Send it whole.
2. The `dlss` lines from the start output: which upscaler answered, and why the others are not there.
3. The log file, and `crashes.log` if there is one.
4. A screenshot in the world, and a note: black textures, black or flickering lighting, missing geometry,
   speckles, a hang, or a crash.
5. The frame rate the F3 panel shows.

By tester:

- **AMD card:**
  - Send the items above.
  - Run once more with `LARP_HOST_MAX_WAVE=32`: is it faster or slower than native wave64, and does the
    picture differ?
  - If something looks wrong, turn the AMD switches off one at a time (`LARP_LOOP_EXIT=0`,
    `LARP_JOIN_EDGES=0`, `LARP_MAD64_CARRY_DWORDS=0`, `LARP_I64_COMPARE_DWORDS=0`, `LARP_BVH_FENCES=0`) and say which one changes
    it.
  - On RDNA 4 with dark shadows, try `LARP_FSR_AUTO_EXPOSURE=0` and `LARP_FSR_PRE_EXPOSURE=0.25`.
- **Intel Arc card:**
  - Send the items above.
  - Say whether the run hung or lost the device, and when: at the menu, while loading, or in the world.
    `DXGI_ERROR_DEVICE_HUNG` in the log points at the mesh-pipeline issue above.
- **Intel processor (any card):**
  - Send the items above.
  - Name the processor model.
  - If frame times are uneven, run once with `LARP_CORES=free` and compare.
  - Grep the log for `console instruction`: the lines about replaced instructions should appear a few
    times, not thousands.
