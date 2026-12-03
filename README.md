# DILIH

**Runs the title in Xbox Series S mode by default and works in Xbox Series X mode too. With a better GPU, use
Series X (`-Console series-x`) for the better picture.**

DILIH runs your own Xbox Series dump of the title on a Windows PC with an NVIDIA card. Its aim is to be the
most stable build with the highest frame rate.

**This repository contains no game files, code or assets.** You need your own copy of the title. It is not
affiliated with or endorsed by the title's developer or publisher.

## What we measured

Same PC (4 cores / 8 threads, RTX A4500 20 GB), Series S mode, standing at the first spawn, release builds:

| | Earlier build | DILIH |
|---|---|---|
| Frame time | 85 ms | 78 ms |
| Submitting thread, preparing | 64 ms | 58 ms |
| Copied back from the card each frame | 21 MB | 0.6 MB |

Of the public builds we have run on this PC, this is the fastest. We have not measured every public build, and
numbers on other hardware will differ.

## Install and run

You need Windows 10 or 11, an NVIDIA RTX card with a recent driver, 32 GB of RAM, [Rust](https://rustup.rs) and
the Visual Studio C++ Build Tools (with the Windows SDK).

1. Build once, from inside this folder:
   ```powershell
   cargo build --release --bin dilih
   ```
2. Start the game:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\dilih.ps1 -Game "C:\path\to\your-game.exe"
   ```

The window title shows `COMPILING SHADERS (n left)` while shaders are being prepared and `WARMED UP` when they
are done. The first start is the slowest; the picture can have black or missing parts until it says `WARMED UP`.
Logs are written to `runs\`.

## Options

Add these to the start command.

| Option | What it does |
|---|---|
| `-Console series-x` | Runs the title as an Xbox Series X: better picture, more work for the card. The default is Series S. The optimisations work in both; on a higher-end GPU choose Series X. |
| `-ProbeRays` | Lights the scene with the title's own light probes instead of the estimate. Brighter, more natural shade and nights; costs a few milliseconds a frame on the card. |
| `-MipDrop N` | Top levels left out of large textures (0 to 3; `DILIH_TEXTURE_MIP_DROP`). Not given, the layer decides by the card's memory: full detail (`0`) with 12 GB or more, `1` on smaller cards. |
| `-RayTracing` | Native ray tracing, DILIH's main ray tracing (`DILIH_RT_NATIVE=1`, with `DILIH_HEAP_HOOKS=1` and `DILIH_BARRIER_MERGE=1`): the card's ray-tracing hardware traces the title's rays against structures built from its real geometry. Needs DirectX Raytracing 1.1. |
| `-Dxr` | Legacy DXR, the earlier ray tracing that decodes the title's console structures on the card each frame (`DILIH_DXR`, `DILIH_BVH_BUILDER`, the `DILIH_DXR_SPLICE` / `DILIH_DXR_STREAM` / `DILIH_DXR_DECODE` / `DILIH_RT_INJECT` set). Wins over `-RayTracing`. |
| `-Raycast` | The title's own ray casting (`DILIH_BVH_BUILDER=1`): its builder and software walk on the card, much slower. For a card without DirectX Raytracing 1.1. |
| `-Prewarm` | Translates all shaders again before the start. Without it they are translated automatically whenever this build, the game folder or the switches changed (a stamp in `%LOCALAPPDATA%\dilih`), and the pipelines earlier runs asked for are compiled on every start. |
| `-NoPrewarm` | Skips the automatic shader translation and pipeline compile (the first scenes then compile while playing, with objects missing for a while). |
| `-AutoA 200` | Presses A through the start screens for that many seconds. |
| `-Borderless`, `-Sharpen 0.5`, `-Aniso 16` (`-AnisoTiled`), `-LodBias -0.5`, `-AmbientOcclusion 0.6`, `-ReflectFilter 0.5` | The picture options (below), each off unless given: `DILIH_DISPLAY=borderless`, `DILIH_SHARPEN=cas:0.5`, `DILIH_ANISO=16` (`16,tiled`), `DILIH_LOD_BIAS=-0.5`, `DILIH_AMBIENT_OCCLUSION=0.6` (without ray tracing), `DILIH_RT_REFLECT_FILTER=0.5` (with `-RayTracing`). |

Test harnesses: `DILIH_PRESS_FILE=<file>` presses what is appended to the file, one line at a time, in release builds too: pad names (`A`, `DOWN,DOWN,A`, `LB`, `MENU`), `+LT` / `-LT` to hold and let go, `LSUP:5000` (a stick or trigger held for that many ms; `LS`/`RS` with `UP`/`DOWN`/`LEFT`/`RIGHT`, `LT`, `RT`).

The start command runs the newest of `target\fast\dilih.exe` (`cargo build --profile fast -p dilih`: slower
to build, fat LTO) and `target\release\dilih.exe`.

Options for measuring and A/B tests (all off unless given; they change speed or the log, not the picture):

| Option | What it does |
|---|---|
| `-Diag` | Frame-time lines in the log: per frame, and per second for the submitting thread, list translation, draws and dstorage. |
| `-ViewKnown` | Skips the kernel check on views already known to be guarded (`DILIH_VIEW_KNOWN`). |
| `-ArmSpan N` | Joins guard changes over clean gaps of up to N pages (`DILIH_ARM_SPAN`). |
| `-ListIdle N` | Frees host command lists idle for N seconds (`DILIH_LIST_POOL_IDLE_S`). |
| `-ThinThreads N` | Threads translating command lists (`DILIH_THIN_THREADS`; the start command's default is 4). |
| `-SubmitFrames 2` | Lets one more frame queue to be sent (`DILIH_SUBMIT_FRAMES`): one frame more latency. |
| `-WatchTitleAt` | Write-watches title memory reserved at a fixed address, so its copies refresh only written pages (`DILIH_WATCH_TITLE_AT`). |
| `-SubmitSplit` | Prepares the next submission while a thread of its own sends this one (`DILIH_SUBMIT_SPLIT`). |
| `-VramGovernor` | The card-memory governor (`DILIH_VRAM_GOVERNOR=1`, see below), with its ten-second log line. |
| `-LowVram auto\|0\|1\|tight` | The low-VRAM / low-RAM profile (`DILIH_LOW_VRAM`, see below); `auto` by default. |
| `-DxrReplace <hashes>` | With `-Dxr`: counts the dispatches of the trace programs with those hashes (comma-separated, from the `dxr: trace program` lines) on the ten-second `dxr:` line (`DILIH_DXR_REPLACE`). Not swapped yet. |

### Ray tracing names

What was called "RT v2" (or "hardware RT") is now **native ray tracing**, DILIH's main ray tracing:
`DILIH_RT_NATIVE=1`. Its earlier names `DILIH_RT_V2=1` and `DILIH_HW_RT=1` still work, with the same effect,
and share its translated shaders. The older path that decodes the title's console structures
(`DILIH_DXR_SPLICE`, `DILIH_DXR_STREAM`, `DILIH_DXR_DECODE`, `DILIH_RT_INJECT`, ...), once called "native DXR"
or "RTX On", is now **legacy DXR**. In the launcher, Ray tracing "RTX On" is native ray tracing and
"Legacy DXR" the older path; on a card without DirectX Raytracing 1.1 both are the title's own ray casting.

### Ray tracing light (off unless set)

| Variable | What it does |
|---|---|
| `DILIH_AMBIENT_RT=<least>,<most>` | With native ray tracing: the lighting estimate keeps running and the title's traced indirect (diffuse) light is held between `least` and `most` times it (e.g. `0.7,1.5`; `most` left out: 4), so rooms stop flickering or going black where the ray-tracing structures are partly wrong. Reflections and fog stay the title's. The estimate's share is `DILIH_AMBIENT` (0.8 when unset; off or `constant:` turns the band off). Wins over `DILIH_RT_DARK_LIFT` when both are set. |

### Picture options (off unless set)

Taste settings past the console's picture, for a card with time to spare. None of them changes a shader's
translation. `DILIH_ANISO` and `DILIH_LOD_BIAS` change samplers inside pipelines: those pipelines are other
pipelines to the library, and the pipeline warm-up compiles them once. Card time is an estimate for
2560x1440 on an RTX 5080-class card, not yet measured in the game.

| Variable | What it does | Card time |
|---|---|---|
| `DILIH_DISPLAY=borderless` | The game's window without caption or borders, over the whole main monitor. With a caption, a picture as big as the monitor does not fit the work area: the window is made smaller (2458x1353 inside for a 2560x1440 picture on a 2560x1440 screen) and the picture is stretched into it, every pixel resampled and the shape 2 % off. Borderless shows a picture of the monitor's size pixel for pixel. Alt+Tab works as with any window; Alt+F4 or the taskbar close it. | none |
| `DILIH_SHARPEN=cas[:<0..1>]` | Sharpens the finished picture, which the title's anti-aliasing leaves soft: a contrast-adaptive sharpen of our own, after the method of AMD's FidelityFX CAS (`nis[:<0..1>]`: NVIDIA's NVSharpen). Strength 0.5 when not given (also `DILIH_SHARPEN_STRENGTH`). On the Series X profile it runs in front of the title's interface composite, so the map and the text keep their own edges, and at the present for frames without one (`DILIH_SHARPEN_EARLY=0`: always at the present); on the Series S profile where the two planes are composed. Before this, `DILIH_CAS` (which the start command sets) sharpened only the Series S profile's two planes: on Series X nothing was sharpened. `DILIH_CAS` alone still means only that. | 0.1 to 0.2 ms |
| `DILIH_ANISO=<2..16>[,tiled]` | The samplers the title made anisotropic take at least that many samples (it asks for 4 to 8): surfaces seen at a slant stay sharp farther away. With `,tiled` its trilinear samplers of tiling textures (wrap or mirror on both axes) become anisotropic too. Samplers of data are never changed: comparisons, point and bilinear filters, and trilinear ones that clamp (tables, page atlases, screen buffers). | a few percent of the scene's passes |
| `DILIH_LOD_BIAS=<-3..3>` | Added to the LOD bias of the same samplers. Under 0 a finer level is sampled: sharper surfaces, and shimmer when taken too far; `-0.5` is the usual choice with the title's anti-aliasing or DLSS. | small |
| `DILIH_AMBIENT_OCCLUSION=<strength>[,<metres>]` | Without ray tracing (the lighting stand-in, `DILIH_AMBIENT`): what stands around a point, out to `metres` (2), shades it, and its light comes from the open side, e.g. `0.6`. The stand-in's light otherwise has no shape but the creases'. | 0.4 to 0.8 ms |
| `DILIH_AMBIENT_STEADY=<share>` | Without ray tracing: each cell of the stand-in keeps that share of its light from frame to frame (e.g. `0.75`), so a lamp or a glint crossing the picture no longer switches a room's light. | none |
| `DILIH_RT_REFLECT_FILTER=<strength>[,<spark>]` | With native ray tracing: the reflections the card traces (half the picture's size, from the title's low-detail world) are evened out right after the title's miss program: a lone spark is held to `spark` (2) times its brightest neighbour, and texels of one surface are blended where they are about as bright, so edges in what is reflected stay. Before the title's own filtering over time. Experimental: its line in the log says whether the title lights the rays' hits before the miss program (then all of it is smoothed) or after (then only the sky of the rays that missed). | 0.15 ms |

## Launcher

A settings window that starts the game:

```powershell
cargo build --release -p dilih
powershell -ExecutionPolicy Bypass -File .\scriptsuild-launcher.ps1   # -> target
elease\DILIH-Launcher.exe
```

It starts the title with this repository's launcher settings (`scripts\dilih.ps1 -PrintEnv`) plus its own
choices (resolution and console profile, DLSS, frame generation, texture detail, water, dark areas, frame rate,
profile), prepares the shaders and pipelines behind a loading screen before every start, and keeps its settings
in `%LOCALAPPDATA%\dilih`. See `launcher\README.txt`. The picture options above have a window of their own
there (the "Picture options" button of the settings): Window, Sharpening, Texture filtering, Texture detail,
Shade (RTX Off) and Reflections (RTX On), all off until chosen.

A tester package (#70; see `TESTERS.md`), in one command from the checked-out commit:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\package-testers.ps1   # -> target\testers\DILIH-testers-<branch>-<commit>.zip
```

It builds `dilih.exe` (release, `--locked`, without this PC's paths) and the launcher, and zips them with
`scripts\dilih.ps1`, `README.txt`, `README.md`, `CREDITS.md`, `LICENSE`, `TESTERS.md`, a `BUILD.txt` (branch,
commit) and a `package.ini` the launcher applies once (Ray tracing RTX On = native ray tracing, Log full, no
`DILIH_LOW_VRAM` left in Further switches, so the low-VRAM profile is `auto`). No game files and no NVIDIA
DLLs: it refuses to zip anything else. `-Exe <path>` packages an already built `dilih.exe`; `-RayTracing
legacy|off` another default; `-AllowDirty` uncommitted changes. Not while the game or another build runs.

## DLSS and frame generation (off by default)

Nothing changes unless one of these is set:

| Switch | What it does |
|---|---|
| `DILIH_DLSS=1` | NVIDIA DLSS Super Resolution in place of the title's FidelityFX upscaling (the title is patched onto its FidelityFX path; DLSS records the upscale at the same place in its command list). |
| `DILIH_DLSS_MODE` | `dlaa`, `quality`, `balanced`, `performance`, `ultraperformance`: the scene's size. `dlaa`: the scene at full size, anti-aliased by DLSS in place of the title's own pass. |
| `DILIH_DLSS_PRESET` | `default`, `e`, `f`, `j`, `k`, `l`, `m`: the Super Resolution model (NVIDIA's preset letters). |
| `DILIH_DLSS_RR=1` | NVIDIA DLSS Ray Reconstruction (RTX) in place of Super Resolution. Needs `DILIH_DLSS=1` and ray tracing (`DILIH_RT_NATIVE=1` or `DILIH_DXR=1`; the start command's `-RayReconstruction` sets it with DLSS), and `sl.dlss_d.dll` and `nvngx_dlssd.dll` in the Streamline folder (both are in the SDK's `bin\x64`). Its guides (diffuse and specular albedo, normals, roughness) come from the title's G-buffer; the title's own denoisers still run. Experimental: falls back to Super Resolution, with a line in the log, when anything is missing. |
| `DILIH_DLSS_RR_PRESET` | `default`, `d`, `e`, `f`: the ray reconstruction model. |
| `DILIH_DLSS_RR_GBUFFER` | Which G-buffer target holds which guide, e.g. `albedo=0,specular=2,normals=1,roughness=a` (the default; `a`: roughness in the normals' alpha, a number: that target's red channel). Not yet confirmed against a capture of the title. |
| `DILIH_FRAMEGEN=1` | DLSS Frame Generation (RTX 40 or later) through Streamline's swap chain. Needs `DILIH_ASYNC_SUBMIT=1` (the start command sets it) or `DILIH_THIN=1`. |
| `DILIH_FSR_FRAMEGEN=1` | AMD FSR 3 frame generation (any card); needs AMD's FidelityFX DLLs in a `fidelityfx` folder beside `dilih.exe`. |
| `DILIH_NATIVE_1440P=1` | A native 2560x1440 output: on Series X instead of 4K; on Series S (`--console series-s`) instead of 1080p, with the title's output reservation grown from 82 to 94 MiB. |
| `DILIH_STREAMLINE_DIR` | The folder with `sl.interposer.dll`. NVIDIA's Streamline SDK is not shipped (its licence): download `streamline-sdk-v2.14.16.zip` from <https://github.com/NVIDIA-RTX/Streamline/releases>. |

Anything missing (the folder, a signature, the feature on this card) leaves the title's own upscaling and the
plain present in place, with a warning in the log. Do not combine with outside tools that hook DLSS or the
swap chain (OptiScaler, a Streamline DLL in the game folder).

## Card memory and driver compiles

- Texture detail: without `DILIH_TEXTURE_MIP_DROP` (the start command no longer sets it unless `-MipDrop` is
  given) host copies keep every level on cards with 12 GB or more and leave the top level of textures of
  1024 texels and more out on smaller cards. `DILIH_TEXTURE_MIP_DROP=0..3` overrides it.
- The card-memory governor (`DILIH_VRAM_GOVERNOR=1`, off until measured): the card's line is the live budget
  the system gives (read once a second) less `DILIH_VRAM_KEEP_FREE_MB` (512), and at most 80 % of the budget
  with frame generation (`DILIH_VRAM_CEILING_PERCENT` sets that share for every run). New texture blocks and
  page heaps are made on the card only under the line; a texture that fits no hole then is made whole in the
  PC's memory ("parked", never made smaller; at most `DILIH_VRAM_PARK_MAX_MB`, 4096, and never past the PC's
  free memory and commit floors). While the card is over the line, title slots a draw's table showed but has
  not for `DILIH_SLOT_RELEASE_FRAMES` (900) frames are released and the idle copies only they showed let go;
  slots only shaders pick by index are never released. Its line in the log (`dilih_gpu::governor`, every
  10 s): budget, in use, line, parked textures and MB, released slots.
- The low-VRAM / low-RAM profile (`DILIH_LOW_VRAM=auto|0|1|tight`, #48), chosen once from the card's budget
  at the start: 10,240 MB or more normal (the layer as before), under that low (10-11 GB cards), under 8,704 MB
  tight (8 GB and less); a PC of 16.5 GB or less is low RAM. Low / tight: empty texture blocks kept 16 / 6
  (`DILIH_TEXTURE_SPARE_BLOCKS`, 64 before), new texture blocks under 92 / 88 % of the budget (`DILIH_POOL_CAP`,
  `DILIH_POOL_RAW_PCT`), 768 / 1024 MB kept free (`DILIH_VRAM_KEEP_FREE_MB`), BLAS budget 8 % up to 768 MB /
  6 % up to 448 MB (`DILIH_BLAS_BUDGET_SHARE`, `_LEAST_MB`, `_MB`), staging spares 4 / 2
  (`DILIH_STAGING_SPARE_BLOCKS`), spares by headroom on, ray-tracing structures at high residency priority
  (`DILIH_AS_RESIDENCY_HIGH`); tight also leaves out the graphics heap's 174 MB mirror (`DILIH_TWIN_MIRROR`),
  caps the pipeline library at 1024 MB (`DILIH_PSO_LIBRARY_MB`) and parked textures at 3072 MB. Low RAM:
  parked at most 2048 MB, staging spares 2, library 1024 MB. A switch given wins. Its line in the log
  (`dilih_gpu::lowvram`) says the tier and each cap, and warns when ray tracing is on in the low or tight tier.
- Past the card's budget (`DILIH_VRAM_EVICT`, on; `=0` off): once the card's use passes its budget the pools keep
  only two empty blocks, the BLAS budget is cut to four fifths of what is alive (least recently named go),
  again every 5 s still over (three steps at most), until the use is under 95 % of the budget; each change is
  logged once (`dilih_gpu::lowvram::evict`).
- The VRAM census (#70, `dilih_gpu::lowvram::census`, info; the launcher's "Full" log has it): every 10 s
  both memory groups (the card's own: budget, in use, percent; the PC's shared with the card: budget, in use),
  the low-VRAM tier and `DILIH_LOW_VRAM`, native-RT structures (all, BLASes alive, BLAS budget, evicted),
  texture card blocks, page heaps, parked and staging blocks, card copies of title buffers, the rest, and
  whether the card is past its budget; the first line names the card and driver. While the card is past
  its budget a warning at once and every 60 s: by how much, how much the driver pages to the PC's memory,
  the biggest holder and what to try (`DILIH_LOW_VRAM=tight`, RTX Off, texture loading, frame generation).
- Hot memory held on the card (#175, `DILIH_HOT_RESIDENCY`, on: high; `=2` highest; `=0` off, as before), every
  profile: what shaders read every frame and is meant for the card (the heap's mirror, card buffers, CPU-mapped
  card buffers, RT structures and scratch, targets) gets a high residency priority, so past the budget the system
  moves textures and texture blocks to the PC's memory first. Not set when `DILIH_RESIDENCY_PRIORITY` is given.
  The system's budget-change event (`DILIH_BUDGET_EVENT`, on; `=0` off) hands a new budget to the reaction past
  it at once instead of within a second. Every 5 s (`DILIH_VIDMEM_LINE`, on; `=0` off) a line
  (`dilih_gpu::host::vidbook`, "video memory by pool") says the card's own and the PC's shared memory, in use
  against budget, ours by pool meant for the card and for the PC, and how much of ours meant for the card the
  system moved to the PC's memory (at least / at most); a warning, at most once a minute, when it moved 64 MB or more.
- Compile admission (`DILIH_COMPILE_ADMIT`, on; `=0` turns it off): a driver compile starts beside others only
  while the commit left and the free memory, less what the running compiles are expected to take (learned),
  stay above `DILIH_COMPILE_COMMIT_FLOOR_MB` (4096) and `DILIH_COMPILE_RAM_FLOOR_MB` (1024). One always runs and
  none is refused: a compile that waited past its patience (60 s on a pipeline worker) starts anyway.

## What is different from earlier builds

Code:
- Copy-back limit (`DILIH_GPU_BACK_MAX_KB`): large buffers the title's shaders write stay on the card.
- Title writes handled beside the write guards (`DILIH_COPY_BESIDE`, `DILIH_STORE_BESIDE`): fewer write faults.
- The lighting stand-in, reflections stand-in (`DILIH_AMBIENT_SPECULAR`) and BC7 rotation fix.
- Window title with the shader state.
- More switches that are off unless set: `DILIH_TILED`, `DILIH_ASK_QUIET`, `DILIH_VIEW_KNOWN`,
  `DILIH_ARM_SPAN`, `DILIH_AMBIENT_ONCE`, `DILIH_AMBIENT_LEFTOVER`.

Launcher defaults (`scripts\dilih.ps1`):
- `DILIH_REFRESH_ONCE=0`: with 1, stretched meshes and corrupted posters.
- The water's two tiled light programs are left out (`5dc3b25986622949`, `6f225b641c5b0708`): on NVIDIA cards
  they leave dark tiles and black foam on open water. The water is a little darker and bluer without them.
- `DILIH_COPY_BESIDE=1`, `DILIH_STORE_BESIDE=1`, `DILIH_GPU_BACK_MAX_KB=1024`, `DILIH_AMBIENT_SPECULAR=1`.

## Known limits

- About 1,100 pipelines are rebuilt at every start: loading them from
  disk can give wrong colour grading on NVIDIA cards. On a slow CPU this takes several minutes.
- With the default lighting estimate, deep shade and nights are darker than they should be. `-ProbeRays` is the
  fix for now.
- A first start with an empty shader cache has not been timed on this build.

## Credits and licence

DILIH is free software under the GNU General Public License, version 3 or later (`LICENSE`). The projects
whose code it uses, their authors and their licences are listed in `CREDITS.md`.
