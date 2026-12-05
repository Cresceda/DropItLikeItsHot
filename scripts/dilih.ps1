<#
.SYNOPSIS
Starts the game with DILIH from the command line: the developers' and the test harness's start script.

.DESCRIPTION
Players and testers use DILIH-Launcher.exe (launcher\README.txt), which takes this script's settings
(-PrintEnv) as its base and puts its own choices on top. This script alone starts a plain run: no ray tracing,
no DLSS, a window with a caption, unless the switches below say otherwise.

The switches, by what they are for (each is described where it is declared, in the param block):

  Start         -Game (required), -Console series-s|series-x, -Prewarm, -NoPrewarm, -AutoA, -PrintEnv
  Picture       -RayTracing (native DXR), -Raycast, -RayReconstruction, -FrameGen, -FrameGenFrames, -Borderless,
                -TitleOutput, -Sharpen, -Cas, -Aniso, -AnisoTiled, -LodBias, -AmbientOcclusion, -ReflectFilter,
                -EnginePreset, -ProbeRays
  Memory        -LowVram, -LowRam, -MipDrop, -CardBuffersMB, -CardWindowsMB, -MeshFallback, -PretendGpu
  Diagnostics   -Diag, -VramGovernor
  Experiments   every other switch: one A/B lever each, off unless given, named in its comment

-PrintEnv prints the settings a start would use (KEY=VALUE lines, then CONSOLE=<mode>) and starts nothing.
The test harness starts its runs from that output: a change here that changes it changes every measured run.
tests\printenv-contract.ps1 compares it with another commit's.

.EXAMPLE
.\scripts\dilih.ps1 -Game E:\Games\game.exe -Console series-x -RayTracing -RayReconstruction -Borderless
The set the measured runs use: Series X profile at 1440p, native ray tracing, DLSS with Ray Reconstruction.

.EXAMPLE
.\scripts\dilih.ps1 -Game E:\Games\game.exe -Console series-x -RayTracing -PrintEnv
Only prints what that start would set.
#>
param(
    [Parameter(Mandatory)][string]$Game,
    [ValidateSet('series-s', 'series-x')][string]$Console = 'series-s',
    # The output: a native 2560x1440 (DILIH_NATIVE_1440P=1) on Series X by default; -TitleOutput keeps the title's
    # own output size (not recommended). Series S keeps its own 1080p output for now (see below).
    [switch]$TitleOutput,
    # Top texture levels left out of large textures. -1 (the default): the layer decides by the card's memory,
    # none with 12 GB or more (full detail), one below (DILIH_TEXTURE_MIP_DROP is then not set).
    [ValidateRange(-1, 3)][int]$MipDrop = -1,
    [int]$CardBuffersMB = 1024,
    [int]$CardWindowsMB = 512,
    [ValidateRange(0.0, 1.0)][double]$Cas = 0.7,
    [switch]$NoThin,
    # The card-memory governor (DILIH_VRAM_GOVERNOR; on by default, =0 turns it off): the card's line is its live budget less
    # 512 MB (80 % with frame generation); over it, textures go whole to the PC's memory and slots no draw has
    # shown for a while are released. This switch only lets its ten-second log line through.
    [switch]$VramGovernor,
    # The stutter set, on by default: idle sweep wrap, out-of-memory texture retry, async
    # pipeline-library saves, table re-reads, spare blocks by headroom, helpers at normal priority,
    # a 16 ms texture stage, 8 spare staging blocks. -NoWhip leaves them all out.
    [switch]$NoWhip,
    [switch]$NoTiled,
    [switch]$Tiled,
    # (mem step 2) The write-combined pool mirrored on the card, kept by region (DILIH_POOL_MIRROR=1), and the
    # check of the card's images against title memory (DILIH_MIRROR_CHECK=1). Both off until a run checks the picture.
    [switch]$PoolMirror,
    [switch]$MirrorCheck,
    [switch]$NoHooks,
    [switch]$Hooks,
    [switch]$ProbeRays,
    # Native ray tracing, DILIH's main ray tracing (DILIH_RT_NATIVE=1; its earlier names DILIH_RT_V2 and
    # DILIH_HW_RT still work): the card's ray-tracing hardware traces the title's rays against structures built
    # from its real geometry. With DILIH_HEAP_HOOKS=1 and DILIH_BARRIER_MERGE=1, as the test runs use; no
    # lighting stand-in. Needs DirectX Raytracing 1.1.
    [switch]$RayTracing,
    # The title's own ray casting: its structure builder and its software walk on the card (DILIH_BVH_BUILDER=1;
    # slow), for a card without DirectX Raytracing 1.1. No lighting stand-in. -RayTracing wins over it.
    [switch]$Raycast,
    # (#75) Compute pipelines (the skinning passes) waited for like passes over the screen, not dropped.
    [switch]$ComputeFirst,
    # (#86) Colour draws over a depth pass (G-buffer after its prepass) waited for, not dropped to black.
    [switch]$ColourFirst,
    # (#86) A texture slot whose memory stays unmapped leaves the per-pass queue until it is mapped.
    [switch]$ParkUnmapped,
    # (#86) A title copy flushes refreshes and re-checks textures over the bytes it writes only.
    [switch]$NarrowWrites,
    # NVIDIA DLSS Ray Reconstruction in place of Super Resolution (DILIH_DLSS_RR=1, with DILIH_DLSS=1): only with
    # -RayTracing, and the Streamline folder (DILIH_STREAMLINE_DIR) holding sl.dlss_d.dll and
    # nvngx_dlssd.dll. Without any of that the layer says so in its log and DLSS Super Resolution upscales.
    [switch]$RayReconstruction,
    # NVIDIA DLSS Frame Generation (DILIH_FRAMEGEN=1), with DLSS on (DILIH_DLSS=1, Balanced) and the Streamline
    # folder named by DILIH_STREAMLINE_DIR. -FrameGenFrames: frames shown for each rendered one, 2 (the default),
    # 3 or 4 (3 and 4: DLSS Multi Frame Generation, RTX 50 cards). Needs Windows' hardware-accelerated GPU
    # scheduling, and the game's window in front: frame generation shows no generated frame for a window without
    # focus. Every 5 s the log says "frame generation: base fps X, presented fps Y, generated per present Z, status ...".
    [switch]$FrameGen,
    [ValidateRange(2, 4)][int]$FrameGenFrames = 2,
    # Legacy DXR is no longer a choice: -Dxr, which test scripts still pass, is -RayTracing (native), with a warning.
    [switch]$Dxr,
    # (#93) T-pose A/B: what shaders write is copied back into title memory whatever its size.
    [switch]$BackAll,
    # The title's 32-bit graphics heap in place in the PC's memory (renderer port #1), as before.
    [switch]$Port,
    # (#93) T-pose A/B: a root UAV bound null (no host copy yet) is looked up again at its next bind in the list.
    [switch]$UavRetry,
    # (#135) Frame-time diagnostics into the log: the per-frame log (DILIH_FRAME_LOG) and the per-second lines
    # of the submit thread, THIN translation, draw (heap pass) and dstorage; (#163) the memory line every 5 s, the memory map
    # every 30 s with our buffers named in it (DILIH_HOLDERS); the memory-by-owner line, the commit guard's and the VRAM census (dilih_gpu::lowvram).
    [switch]$Diag,
    # (#137) Guard settings this launcher turns off: skip kernel checks on known guarded views; join protection
    # changes over clean gaps of up to N pages (0: off).
    [switch]$ViewKnown,
    [ValidateRange(0, 4096)][int]$ArmSpan = 0,
    # (#138) Seconds an idle host list and its allocator are kept before they go (0: kept for good).
    [ValidateRange(0, 3600)][int]$ListIdle = 0,
    # (#140) Threads translating list calls (DILIH_THIN); 0 keeps this launcher's 4.
    [ValidateRange(0, 16)][int]$ThinThreads = 0,
    # Our thread pools sized from this PC's cores (DILIH_THREADS_AUTO=1); this launcher's 4 list threads then
    # step aside for the layer's count unless -ThinThreads is given.
    [switch]$ThreadsAuto,
    # (#136) Presents that may still be waiting to be sent when a present returns (DILIH_SUBMIT_FRAMES;
    # 0: keep the default 1). 2: one more frame of latency, the title runs on while the frame before is sent.
    [ValidateRange(0, 4)][int]$SubmitFrames = 0,
    # (#136) Prepare the next submission while a thread of its own sends this one (DILIH_SUBMIT_SPLIT; needs
    # this launcher's relay settings, warns and stays off without them). Off by default: not measured here yet.
    [switch]$SubmitSplit,
    # (#139) Write-watch title memory reserved at an address the title chose (DILIH_WATCH_TITLE_AT), so its
    # copies refresh only the written pages instead of whole each frame.
    [switch]$WatchTitleAt,
    # (#167, #168, #164) Low-risk RAM settings together: smaller spare send buffers, snapshot pool and list
    # scratch, pool pages discarded from 8 GB free RAM on, no windows on the card (unless -CardWindowsMB is
    # given) and texture blocks packed. Not -ListIdle (#138).
    [switch]$LowRam,
    # (#48) The layer's low-VRAM / low-RAM profile (DILIH_LOW_VRAM): auto (the default) picks it from the card's
    # budget at the start (under 10,240 MB low, under 8,704 MB tight, under 6,656 MB minimal: smaller texture pools,
    # BLAS budget and spare blocks, no graphics heap mirror on tight and minimal, memory given back past the card's
    # budget; minimal, for 6 GB cards, also lets unshown textures go sooner and starts big ones a level further down);
    # 0 off; 1 at least low; tight or min to try those caps on a bigger card. Each cap is a DILIH_* switch of its own
    # (the layer's log says which).
    [ValidateSet('auto', '0', '1', 'tight', 'min')][string]$LowVram = 'auto',
    # Mesh draws on a card without mesh shaders (DILIH_MESH_FALLBACK; GTX 10 series, GTX 16 series on old drivers,
    # RX 5000, Vega): auto (the default) runs each mesh program as a compute program that writes its vertices and
    # primitives to a buffer, then draws that buffer, only where the card has no mesh shaders; 1 on any card (to
    # try that path where mesh shaders work: slower, the picture should be the same); 0 never (such a card then
    # draws no world).
    [ValidateSet('auto', '0', '1')][string]$MeshFallback = 'auto',
    # Take this PC's card for another (DILIH_PRETEND_GPU), to try that card's ways here: pascal, a GeForce GTX 1080 Ti
    # (no mesh shaders: the mesh fallback; no ray-tracing hardware: -RayTracing is left out; no DLSS: the
    # title's own FidelityFX; no variable-rate shading, no GPU upload heaps, legacy barriers; 11 GB: the card's
    # budget held to 10,496 MB and this script's sizes for an 11 GB card). Not its speed.
    [ValidateSet('', 'pascal')][string]$PretendGpu = '',
    # Shaders are translated before the start whenever this build, the game folder or the switches changed since
    # the last translation (a stamp in %LOCALAPPDATA%\dilih), and the pipelines earlier runs asked for are
    # compiled on every start (seconds once warm). -Prewarm translates again regardless; -NoPrewarm skips both.
    [switch]$Prewarm,
    [switch]$NoPrewarm,
    # Picture options, taste settings that are all off unless given (README, "Picture options").
    # The game's window without caption or borders over the whole main monitor (DILIH_DISPLAY=borderless): a
    # picture of the monitor's size is then shown pixel for pixel, not stretched into a smaller window.
    [switch]$Borderless,
    # The picture sharpened where the title's temporal pass left it soft, also when the title presents one plane
    # (Series X), in front of its interface (DILIH_SHARPEN=cas:<strength>; 0: off). -Cas above is the older
    # switch, which only acts where two planes are composed (Series S).
    [ValidateRange(0.0, 1.0)][double]$Sharpen = 0,
    # The samples the title's anisotropic samplers take at least (DILIH_ANISO; 0: the title's own, 4 to 8); with
    # -AnisoTiled its trilinear samplers of tiling textures become anisotropic too.
    [ValidateRange(0, 16)][int]$Aniso = 0,
    [switch]$AnisoTiled,
    # Added to the LOD bias of the same samplers (DILIH_LOD_BIAS; under 0: a finer level, sharper surfaces).
    [ValidateRange(-3.0, 3.0)][double]$LodBias = 0,
    # Without ray tracing: what stands around a point shades it, out to 2 m, and its light comes from the open
    # side (DILIH_AMBIENT_OCCLUSION=<strength>; 0: off).
    [ValidateRange(0.0, 1.5)][double]$AmbientOcclusion = 0,
    # With -RayTracing: the traced reflections smoothed right after the title's miss program
    # (DILIH_RT_REFLECT_FILTER=<strength>; 0: off).
    [ValidateRange(0.0, 1.0)][double]$ReflectFilter = 0,
    # Seconds after the start during which A is pressed by itself (0: off).
    [int]$AutoA = 0,
    # The title's own draw-distance settings, a set at a time (DILIH_ENGINE_PRESET; off unless given): performance
    # is the Series S profile's draw distance (0.5 against 0.75), small far things left out, vehicles simpler
    # sooner and 1,280 px shadows; low goes further (0.35, 1,024 px). Fewer draws, so less work for the processor;
    # things far away are simpler. A switch of its own (DILIH_LOD_SCALE, ...) set beside it wins. Not measured yet.
    [ValidateSet('', 'performance', 'low')][string]$EnginePreset = '',
    # The layer's own memory from mimalloc, not the Windows heap (DILIH_ALLOC=mimalloc; off unless given). Not
    # measured here yet. Only a build with the cargo feature `mimalloc` has it (scripts\build-fast.ps1 -Mimalloc);
    # any other build says in its first lines that the switch does nothing there, and keeps the Windows heap.
    [switch]$Mimalloc,
    # Print the settings this launcher would start the title with (KEY=VALUE lines, then CONSOLE=<mode>)
    # and exit without starting anything: the test harness starts runs the same way as this script.
    [switch]$PrintEnv
)
$ErrorActionPreference = 'Stop'
if ($Dxr) {
    Write-Host "-Dxr: legacy DXR is no longer a choice; native ray tracing (-RayTracing) instead." -ForegroundColor Yellow
    $RayTracing = $true
}

# Card copies and windows sized by the card's memory unless given: the 1024 / 512 MB above are for 8 GB cards.
# With 12 GB or more, 4096 / 4096: RTX 5080 16 GB, Series X (4K output), prison cell, port off: 1024 / 512 MB
# 14-16 fps (the card waiting on title memory read over the bus), 4096 / 4096 MB 34-37 fps (27-29 ms a frame).
$cardMB = 0
try {
    Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}' -ErrorAction SilentlyContinue |
        ForEach-Object {
            $bytes = (Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue).'HardwareInformation.qwMemorySize'
            if ($bytes -and [int64]($bytes / 1MB) -gt $cardMB) { $cardMB = [int64]($bytes / 1MB) }
        }
} catch { $cardMB = 0 }
# -PretendGpu pascal: an 11 GB card, without ray-tracing hardware.
if ($PretendGpu -eq 'pascal') {
    $cardMB = 11264
    if ($RayTracing) {
        Write-Host "-PretendGpu pascal: a GTX 1080 Ti has no ray-tracing hardware; -RayTracing left out (RTX Off, the launcher's default on such a card)." -ForegroundColor Yellow
        $RayTracing = $false
    }
}
# The PC's memory (MB; 0: not known), for the low-RAM side of the low-VRAM profile (#48).
$ramMB = 0
try { $ramMB = [int64]((Get-CimInstance Win32_ComputerSystem -ErrorAction Stop).TotalPhysicalMemory / 1MB) } catch { $ramMB = 0 }
if ($cardMB -ge 12000) {
    if (-not $PSBoundParameters.ContainsKey('CardBuffersMB')) { $CardBuffersMB = 4096 }
    if (-not $PSBoundParameters.ContainsKey('CardWindowsMB')) { $CardWindowsMB = 4096 }
}
# Cards under 12 GB: windows of title memory off the card leave ~1 GB to textures (distant buildings
# no longer black, +3-4 fps in the city there).
elseif ($cardMB -gt 0 -and -not $PSBoundParameters.ContainsKey('CardWindowsMB')) { $CardWindowsMB = 0 }
# 6 GB cards (under 7 GB: the layer's minimal low-VRAM tier): 768 MB of card copies of title buffers where 8 GB
# cards get 1024, the rest to textures, which are left one to two gigabytes of such a card (reckoned, not run).
$tinyCard = $cardMB -gt 0 -and $cardMB -lt 7000
if ($tinyCard -and -not $PSBoundParameters.ContainsKey('CardBuffersMB')) { $CardBuffersMB = 768 }
$root = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path -LiteralPath $Game)) {
    throw "Game not found: $Game"
}
if (-not $PrintEnv) {
    # (#140) The newest of the fast and release builds, so a stale fast build never runs in place of fresh code.
    $builds = 'target\fast\dilih.exe', 'target\release\dilih.exe', 'dilih.exe' | ForEach-Object { Join-Path $root $_ }
    $exe = $builds | Where-Object { Test-Path -LiteralPath $_ } | Get-Item |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
    if (-not $exe) {
        throw "dilih.exe not found in target\fast, target\release or next to the script"
    }
    if (Get-Process dilih -ErrorAction SilentlyContinue) {
        Write-Host "dilih.exe is already running." -ForegroundColor Yellow
        exit 1
    }
}

# Clear inherited DILIH_* except path overrides (keeps default save & cache)
$keep = 'DILIH_CONFIG', 'DILIH_GAME_DIR', 'DILIH_CACHE_DIR', 'DILIH_DATA_DIR'
# (The Streamline folder, for -RayReconstruction and -FrameGen, if the caller named one.)
$streamlineDir = $env:DILIH_STREAMLINE_DIR
Get-ChildItem Env:DILIH_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notin $keep } | ForEach-Object { Remove-Item "Env:$($_.Name)" }

$gameDir = Split-Path -Parent (Resolve-Path -LiteralPath $Game)
$set = [ordered]@{
    DILIH_GAME_DIR             = $gameDir
    DILIH_PIPELINE_BOOK        = '1'
    DILIH_LOG                  = 'error'
    DILIH_FRAME_INTERVAL_MS    = '16.667'

    # RTX 3070 8GB VRAM budget + Scarlett page pool (-1.2 GB texture VRAM)
    DILIH_DYNAMIC_SLOTS        = '524288'
    # Run AO192 (2026-12-04): 737,856 title slots in place (was 500,000) left 262,143 dynamic slots, 0 tables refused,
    # tables rebuilt 10,347 -> 8,893 a frame. 934,464 (AO193) ran out of dynamic slots: draws dropped. Keep 737856.
    DILIH_TITLE_IN_PLACE       = '737856'
    # Run AO194 (2026-12-04): placed-buffer views as one whole-copy view plus offset words: ~8,000 views a frame not
    # made, CPU a translated call 2.87 -> 2.74 us, frames over 100 ms 3.5 -> 0.5, verify 0 differences; card +2.4 ms (AO195).
    # Changes the translation: precompile with it. =0 (or unset) for the old shaders.
    DILIH_PLACED_OFFSET        = '1'
    DILIH_MAX_PRELUDES         = '32'
    DILIH_CARD_BUFFERS_MB      = "$CardBuffersMB"
    DILIH_CARD_WINDOWS_MB      = "$CardWindowsMB"
    DILIH_TEXTURE_ROOM_PERCENT = '94'
    DILIH_PAGE_POOL            = '1'
    DILIH_STAGING_PACK         = '1'
    DILIH_LEVELS_ON_DEMAND     = '0'

    # Scarlett CPU submit & upload wins (+ 3050 Nsight A/B tweaks)
    DILIH_WAIT_RESIDENT        = '0'
    DILIH_JOIN_COPIES          = '1'
    DILIH_REFRESH_ONCE         = '0'   # merged build: 1 stretched meshes and corrupted posters
    DILIH_CARD_REHASH_RUNS     = '1'
    DILIH_WIDE_MERGE           = '1'
    DILIH_PIPELINE_WAIT_MS     = '20'
    DILIH_NO_WATCHDOG          = '1'   # LOCAL: the title's own watchdog does not end a long frame
    DILIH_ASYNC_SUBMIT         = '1'
    DILIH_INDIRECT_WINDOW      = '1'
    DILIH_TEXTURE_NO_WAIT      = '1'
    DILIH_WIDE_TEXTURES        = '1'
    DILIH_LATE_WAIT_LISTS      = '256'
    DILIH_CARD_FILLS_BATCH     = '0'
    DILIH_RELAY                = '2'
    DILIH_WIDE_BACK            = '1'
    DILIH_RELAY_COPY           = '1'
    DILIH_CARD_STEPS           = '2'
    DILIH_INDIRECT_BATCH       = '2'
    DILIH_MAP_THREADS          = '1'
    DILIH_CARD_AWAKE           = '0'   # 1 stalled RTX 4080 GPU by +5-8 ms/frame
    DILIH_SHOW_AFTER           = '1'
    DILIH_JOIN_PARTS           = '8'
    DILIH_UPLOAD_AHEAD         = '1'
    # 64 KiB, as before: 4 (tried with the graphics heap in place) let shading read stale small buffers - black
    # shade outdoors and a black patch on the cell wall in 3 of 7 runs - and with renderer port #1 off it is not
    # needed for speed (64 KiB, port off: 36.6-37.6 fps, no patch in 5 of 5 runs).
    DILIH_CARD_BUFFERS_MIN_KB  = '64'
    # (DILIH_CARD_BIG_ROOM is set on cards under 12 GB only, below. DILIH_SEND_WARM_MB stays off: with both on
    # an RTX 5080 ran the open world at 23.0-25.7 fps against 26.1-28.0 with both off, runs W1 and W2.)
    # Windows of title memory cut on a 1 MiB grid instead of 4 MiB, longer tails taking over shorter ones, and
    # windows wholly inside a live one let go: RTX 5080, Series X native 1440p, cell: windows 3,548 -> 2,906 MB,
    # card memory in use 12,050 -> 11,427 MB, 35.3-36.7 fps (32.1-35.9 with 4 MiB).
    DILIH_WINDOW_KB            = '1024'
    DILIH_WINDOW_TAILS         = '1'
    DILIH_WINDOW_COVERED       = '1'
    # Variable rate shading off by default (owner's call, 2026-11-30: it made no fps difference in the open world,
    # 16-20 fps either way, and softens the picture). VRS=auto in Further switches turns it on by need: full rate
    # while the CPU is the limit, coarser on the HDR lighting and forward passes only while the card is.
    DILIH_VRS                  = '0'
    DILIH_POOL_DISCARD         = '1'
    DILIH_FILL_TITLE           = '1'
    DILIH_PARTIAL_DELTA        = '1'
    DILIH_BAKE_DELTA           = '1'
    DILIH_MAP_LOCK_FINE        = '1'
    DILIH_POOL_CAP             = '1'
    DILIH_TABLE_MEMO           = '1'
    DILIH_LIST_ALIAS_EXACT     = '1'
    DILIH_LIST_HOLD            = '1'
    DILIH_EARLY_TEXTURES_MS    = '4'    # default 12 ms: avoids 40 ms driving hitches without starving world textures
    DILIH_BAKE_TEXTURES_MS     = '10000'
    DILIH_HEAP_PASS_MAX        = '4096'  # high enough so buildings/character skinning never go stale, still caps huge spikes
    DILIH_HEAP_CHANGED_MAX     = '8192'  # prevents stretched meshes / missing walls while avoiding 20 ms spikes
    DILIH_LEAVE_OUT            = '02384a60fda6f2d0,731a39171b568298'   # face relocation + heat haze; the water's two light programs run (their dark tiles are fixed by DILIH_LDS_SEED)
    DILIH_WC_NO_BACK           = '1'
    DILIH_WC_NO_BACK_MIN_KB    = '1024'  # keep <1024 KiB skinning/visibility buffers copying back so NPCs/walls don't glitch
    DILIH_SYNC_IN_PLACE        = '1'
    DILIH_SPANS_QUICK          = '1'
    DILIH_SYNC_FINE            = '1'
    DILIH_HEAP_SYNC_FIRST      = '1'
    DILIH_HEAP_SYNC_AT_SUBMIT  = '1'
    DILIH_HEAP_HOOKS           = '1'    # the title's view-heap stores report their slots: house H1 vs K1 13.4/13.3 fps, guard faults 1500/1738, freezes >200 ms 7/17
    DILIH_SOFT_VIEWS           = 'copies'
    DILIH_SAMPLERS_MADE        = '1'   # 0 loads them from the saved library (faster starts) but colour grading comes out posterized: dark, banded light
    DILIH_TABLE_NAMED_ONLY     = '1'
    DILIH_QUEUE_MARKS          = '1'
    # Renderer port #1 off: the title's 32-bit graphics heap (its ring of constants, 174 MB) gets a copy in the
    # card's memory instead of being read in place from the PC's memory over the bus. RTX 5080, Series S, prison
    # cell: in place, runs came out at 22-24 or 10.5-12 fps by chance (every pass 2-4x slower in the slow ones);
    # a copy, 3 of 3 runs at 31.9-34.1 fps (29-31 ms a frame), characters posed. -Port puts it back in place.
    DILIH_PORT_CONSTANTS       = '0'
    DILIH_EARLY_DEPTH          = '1'

    # Merged build (scarlett 80 ms changes on this fork) + 7800X3D / RTX 4080 open-world tuning
    DILIH_COPY_BESIDE          = '1'
    DILIH_STORE_BESIDE         = '1'
    DILIH_GPU_BACK_MAX_KB      = '1024'  # restore 1024 KiB so 512-1024 KiB character/building buffers don't stretch or disappear
    DILIH_THIN                 = '1'    # offload 45k-60k list calls/frame to 6 worker threads (8 starved submit thread by +6 ms)
    DILIH_THIN_THREADS         = '4'
    DILIH_WINDOWS_BAR_MB       = '1024' # Resizable BAR GPU upload heap for windows (proven sweet spot on RTX 40-series)
    # DILIH_WC_BAR is left unset so DILIH_REBAR decides (its copies take the smart rule); '0' here used to turn them off.
    DILIH_VIEW_KNOWN           = '0'    # skip redundant kernel checks on known guarded view memory
    DILIH_ARM_SPAN             = '0'    # coalesce VirtualProtect TLB shootdowns across small clean gaps
    DILIH_CAS                  = $Cas.ToString([System.Globalization.CultureInfo]::InvariantCulture)
}
# Only when given: without it the layer leaves no level out on cards of 12 GB or more, one on smaller cards.
if ($MipDrop -ge 0) {
    $set.DILIH_TEXTURE_MIP_DROP = "$MipDrop"
}
if ($PoolMirror) {
    $set.DILIH_POOL_MIRROR = '1'
}
if ($MirrorCheck) {
    $set.DILIH_MIRROR_CHECK = '1'
}
if ($Tiled -and -not $NoTiled) {
    $set.DILIH_TILED = '1'
    $set.DILIH_TILED_MB = '4096'
    $set.DILIH_TILED_MIN_KB = '1024'
}
if ($ComputeFirst) {
    $set.DILIH_COMPUTE_FIRST = '1'
}
if ($ColourFirst) {
    $set.DILIH_COLOUR_FIRST = '1'
}
if ($ParkUnmapped) {
    $set.DILIH_PARK_UNMAPPED = '1'
}
if ($NarrowWrites) {
    $set.DILIH_NARROW_WRITES = '1'
}
# Windows of title memory in the card's memory the CPU maps (Resizable BAR) have no CPU's side in the PC's
# memory: with 12 GB or more of card memory, up to 4096 MB of them (1024 for smaller cards). RTX 5080, Series X,
# native 1440p: 36.6-37.9 fps as before, 2.3 GB more RAM free while playing (5.8 against 3.4 GB), peak commit
# 27.2 against 29.6 GB.
if ($cardMB -ge 12000) { $set.DILIH_WINDOWS_BAR_MB = '4096' }
# The reserve for render targets not made yet is 3,072 MB unless given, and is never given back on
# Series S: on cards under 12 GB 768 MB, the rest to textures.
if ($cardMB -gt 0 -and $cardMB -lt 12000) { $set.DILIH_CARD_ROOM_FOR_TARGETS_MB = '768' }
# With 64 KiB copies allowed, small copies can fill the copies' cap (512 MB on cards of 12 GB or
# less) before the upscaler's 24 MB network is made, which then runs from PC memory. 256 MB past the
# cap for buffers of 16 MiB or more there; not on bigger cards (cost fps on a 5080).
if ($cardMB -gt 0 -and $cardMB -lt 12000) { $set.DILIH_CARD_BIG_ROOM = '256' }
# Ray tracing, one mode: native ray tracing (-RayTracing), else the title's own ray casting (-Raycast). Either
# leaves the lighting stand-in out.
$rtNative = $RayTracing
$rtRaycast = $Raycast -and -not $RayTracing
$rtAny = $RayTracing -or $Raycast
if ($LowVram -ne 'auto') { $set.DILIH_LOW_VRAM = $LowVram }
if ($MeshFallback -ne 'auto') { $set.DILIH_MESH_FALLBACK = $MeshFallback }
if ($PretendGpu) { $set.DILIH_PRETEND_GPU = $PretendGpu }
# (#48) Ray tracing is asked for by hand here (it is off unless -RayTracing / -Raycast is given): on a card
# under 10 GB it runs out of the card's memory and can fall to 2-3 fps. Said, not overruled.
if ($rtAny -and $tinyCard -and $LowVram -ne '0') {
    # A 6 GB card: said louder, still not overruled (the layer's log says it too).
    Write-Host ("Ray tracing on a {0:0} GB card: this card has no room for it. Its structures take what the textures need and the game falls to a few fps once the card's memory runs out. Leave out -RayTracing / -Raycast (RTX Off, the launcher's default on this card)." -f ($cardMB / 1024)) -ForegroundColor Red
}
elseif ($rtAny -and $cardMB -gt 0 -and $cardMB -lt 10000 -and $LowVram -ne '0') {
    Write-Host ("Ray tracing on a {0:0} GB card: once the card's memory runs out it can fall to 2-3 fps. The layer's low-VRAM profile caps its structures; leave out -RayTracing / -Raycast if it still falls (the launcher's default under 10 GB)." -f ($cardMB / 1024)) -ForegroundColor Yellow
}
if ($rtNative) {
    $set.DILIH_RT_NATIVE = '1'
    $set.DILIH_HEAP_HOOKS = '1'
    $set.DILIH_BARRIER_MERGE = '1'
}
if ($RayReconstruction) {
    if (-not $rtNative) {
        Write-Host "-RayReconstruction needs -RayTracing: the layer will use DLSS Super Resolution instead." -ForegroundColor Yellow
    }
    $set.DILIH_DLSS = '1'
    $set.DILIH_DLSS_RR = '1'
    if ($streamlineDir) { $set.DILIH_STREAMLINE_DIR = $streamlineDir }
}
if ($BackAll) {
    $set.Remove('DILIH_GPU_BACK_MAX_KB')
    $set.DILIH_WC_NO_BACK = '0'
}
if ($Port) {
    $set.DILIH_PORT_CONSTANTS = '1'
}
if ($UavRetry) {
    $set.DILIH_ROOT_UAV_RETRY = '1'
}
if ($Diag) {
    $set.DILIH_FRAME_LOG = '1'
    $set.DILIH_HOLDERS = '1'
    $set.DILIH_LOG = 'error,dilih_gpu::framelog=info,dilih_gpu::queue::behind=info,dilih_gpu::list::thin=info,dilih_gpu::draw=info,dilih_hle::modules::dstorage=info,dilih_gpu::lowvram=info'
}
if ($ViewKnown) {
    $set.DILIH_VIEW_KNOWN = '1'
}
if ($ArmSpan -gt 0) {
    $set.DILIH_ARM_SPAN = "$ArmSpan"
}
if ($ListIdle -gt 0) {
    $set.DILIH_LIST_POOL_IDLE_S = "$ListIdle"
}
if ($ThinThreads -gt 0) {
    $set.DILIH_THIN_THREADS = "$ThinThreads"
}
if ($ThreadsAuto) {
    $set.DILIH_THREADS_AUTO = '1'
    if ($ThinThreads -le 0) { $set.Remove('DILIH_THIN_THREADS') }
}
if ($SubmitFrames -gt 0) {
    $set.DILIH_SUBMIT_FRAMES = "$SubmitFrames"
}
if ($WatchTitleAt) {
    $set.DILIH_WATCH_TITLE_AT = '1'
}
if ($SubmitSplit) {
    $set.DILIH_SUBMIT_SPLIT = '1'
}
if ($EnginePreset) {
    $set.DILIH_ENGINE_PRESET = $EnginePreset
}
if ($Mimalloc) {
    $set.DILIH_ALLOC = 'mimalloc'
}
if ($LowRam) {
    $low = [ordered]@{
        DILIH_SEND_SPARE_MB         = '128'
        DILIH_SNAPSHOT_POOL         = '1'
        DILIH_LIST_SCRATCH_MB       = '32'
        DILIH_POOL_DISCARD_BELOW_MB = '8192'
        DILIH_HEAP_PACK             = '1'
        # (#170) The layer's RAM plan items that wait for a game test: staging blocks at most 512 MB, snapshot pool
        # 256 MB, idle host lists gone after 2 min (on PCs of 32 GB or less), windows let go on the title's unmap.
        DILIH_MEM_PLAN              = '1'
    }
    foreach ($k in $low.Keys) { if (-not $set.Contains($k)) { $set[$k] = $low[$k] } }
    # (Windows on the card stay when the card's memory sized them: 12 GB or more, see above.)
    if (-not $PSBoundParameters.ContainsKey('CardWindowsMB') -and $cardMB -lt 12000) { $set.DILIH_CARD_WINDOWS_MB = '0' }
}
if (-not $NoWhip) {
    $set.DILIH_SWEEP_WRAP = '1'
    $set.DILIH_TEXTURE_RETRY = '1'
    $set.DILIH_ASYNC_PSO_SAVE = '1'
    $set.DILIH_TABLED_REREAD = '1'
    $set.DILIH_SPARES_BY_HEADROOM = '1'
    $set.DILIH_HELPER_PRIORITY = '0'
    $set.DILIH_TEXTURE_STAGE_MS = '16'
    # (#48) Staging blocks are the PC's memory: on a card under 10 GB or a PC of 16 GB or less the layer's
    # low-VRAM profile picks fewer (4 / 2), as with -LowVram 1, tight or min.
    $smallCard = $cardMB -gt 0 -and $cardMB -lt 10000
    $smallPc = $ramMB -gt 0 -and $ramMB -le 16896
    $profiled = ($smallCard -or $smallPc -or $LowVram -eq '1' -or $LowVram -eq 'tight' -or $LowVram -eq 'min') -and $LowVram -ne '0'
    if (-not $profiled) { $set.DILIH_STAGING_SPARE_BLOCKS = '8' }
}
if ($NoThin) {
    $set.Remove('DILIH_THIN')
    $set.Remove('DILIH_THIN_THREADS')
}
if ($Hooks -and -not $NoHooks) {
    $set.DILIH_GPU_ONLY = '1'
    $set.DILIH_KNOWN_WRITES = '1'
}
if ($ProbeRays -and -not $rtAny) {
    $set.DILIH_PROBE_RAYS = '1'
    $set.DILIH_PLANE_NOW = '1'
    $set.DILIH_AMBIENT_FLOOR = '0.035'   # subtle moonlit floor so night ground doesn't crush to pitch black
} elseif (-not $rtAny) {
    $set.DILIH_AMBIENT = '0.8'
    $set.DILIH_AMBIENT_AIR = '0.6'       # trimmed from 1.5 to reduce washed-out haze and deepen blacks
    $set.DILIH_AMBIENT_ALPHA = '1'       # dust and particles held to the light around: no white specks indoors
    $set.DILIH_AMBIENT_SHADE = '0.5,0.4' # contact-shadow crease contrast
    $set.DILIH_AMBIENT_FLOOR = '0.035'   # subtle moonlit floor so night ground doesn't crush to pitch black
    $set.DILIH_AMBIENT_SPECULAR = '1'    # reflections stand-in
}
if ($rtRaycast) { $set.DILIH_BVH_BUILDER = '1' }
# Picture options (off unless given; none of them changes a shader's translation).
$invariant = [System.Globalization.CultureInfo]::InvariantCulture
if ($Borderless) { $set.DILIH_DISPLAY = 'borderless' }
# shortcut: Series S is left at its own output: native 1440p there stops the title ~2 s in; add it when the fix
# (feature/series-s-1440p) lands.
if (-not $TitleOutput -and $Console -eq 'series-x') { $set.DILIH_NATIVE_1440P = '1' }
if ($Sharpen -gt 0) { $set.DILIH_SHARPEN = 'cas:' + $Sharpen.ToString($invariant) }
if ($Aniso -gt 1) { $set.DILIH_ANISO = if ($AnisoTiled) { "$Aniso,tiled" } else { "$Aniso" } }
elseif ($AnisoTiled -and $LodBias -ne 0) { $set.DILIH_ANISO = '1,tiled' }   # only who gets the bias changes
if ($LodBias -ne 0) { $set.DILIH_LOD_BIAS = $LodBias.ToString($invariant) }
if ($AmbientOcclusion -gt 0) {
    if ($rtAny) { Write-Host "-AmbientOcclusion shades the lighting stand-in, which ray tracing leaves out: not set." -ForegroundColor Yellow }
    else { $set.DILIH_AMBIENT_OCCLUSION = $AmbientOcclusion.ToString($invariant) }
}
if ($ReflectFilter -gt 0) {
    if ($rtNative) { $set.DILIH_RT_REFLECT_FILTER = $ReflectFilter.ToString($invariant) }
    else { Write-Host "-ReflectFilter smooths the reflections native ray tracing traces (-RayTracing): not set." -ForegroundColor Yellow }
}
# Their lines in the log (what was sharpened where, how many samplers changed), beside DILIH_LOG=error.
$picture = 'DILIH_DISPLAY', 'DILIH_SHARPEN', 'DILIH_ANISO', 'DILIH_LOD_BIAS', 'DILIH_AMBIENT_OCCLUSION', 'DILIH_RT_REFLECT_FILTER' | Where-Object { $set.Contains($_) }
if ($picture) {
    $pictureLog = 'dilih_gpu::sharpen=info,dilih_gpu::texfilter=info,dilih_gpu::reflect=info,dilih_gpu::ambient=info,dilih_gpu::display=info'
    $set.DILIH_LOG = if ($set.Contains('DILIH_LOG') -and $set.DILIH_LOG) { "$($set.DILIH_LOG),$pictureLog" } else { $pictureLog }
}
if ($AutoA -gt 0) { $set.DILIH_AUTO_A = "$AutoA" }
if ($VramGovernor) {
    $set.DILIH_VRAM_GOVERNOR = '1'
    $governorLog = 'dilih_gpu::governor=info,dilih_gpu::compileadmit=info'
    $set.DILIH_LOG = if ($set.Contains('DILIH_LOG') -and $set.DILIH_LOG) { "$($set.DILIH_LOG),$governorLog" } else { $governorLog }
}

if ($FrameGen) {
    $set.DILIH_DLSS = '1'
    if (-not $set.Contains('DILIH_DLSS_MODE')) { $set.DILIH_DLSS_MODE = 'balanced' }
    $set.DILIH_FRAMEGEN = '1'
    if ($FrameGenFrames -gt 2) { $set.DILIH_FRAMEGEN_FRAMES = "$FrameGenFrames" }
    if ($streamlineDir) { $set.DILIH_STREAMLINE_DIR = $streamlineDir }
    else { Write-Host "-FrameGen: DILIH_STREAMLINE_DIR (the Streamline SDK's bind folder) is not set; the layer looks in its default folder." -ForegroundColor Yellow }
    # The per-second DLSS line and the five-second frame generation line.
    $fgLog = 'dilih_gpu::streamline=info'
    $set.DILIH_LOG = if ($set.Contains('DILIH_LOG') -and $set.DILIH_LOG) { "$($set.DILIH_LOG),$fgLog" } else { "error,$fgLog" }
}

if ($PrintEnv) {
    foreach ($k in $set.Keys) { Write-Output "$k=$($set[$k])" }
    Write-Output "CONSOLE=$Console"
    exit 0
}

# A switch already in the environment (a test harness's --env, or one the user set) wins over these defaults:
# before, DILIH_WC_BAR=0 here silently turned off DILIH_REBAR's copies in runs AO98/AO99.
foreach ($k in $set.Keys) { if (-not (Test-Path "Env:$k")) { Set-Item -Path "Env:$k" -Value $set[$k] } }

if (-not $NoPrewarm) {
    # Switches that do not change a shader's translation stay out of the stamp (as in launcher\Launcher.cs).
    $notOfShaders = 'DILIH_GAME_DIR', 'DILIH_LOG', 'DILIH_FRAME_INTERVAL_MS', 'DILIH_AUTO_A', 'DILIH_DLSS',
        'DILIH_DLSS_MODE', 'DILIH_DLSS_PRESET', 'DILIH_DLSS_RR', 'DILIH_DLSS_RR_PRESET', 'DILIH_DLSS_RR_GBUFFER', 'DILIH_FRAMEGEN', 'DILIH_FRAMEGEN_FRAMES', 'DILIH_FRAMEGEN_SLEEP', 'DILIH_FRAMEGEN_TEARING', 'DILIH_FSR_FRAMEGEN',
        'DILIH_STREAMLINE_DIR', 'DILIH_AMBIENT', 'DILIH_AMBIENT_AIR', 'DILIH_AMBIENT_ALPHA', 'DILIH_VRS', 'DILIH_AMBIENT_SHADE', 'DILIH_AMBIENT_FLOOR',
        'DILIH_AMBIENT_SPECULAR', 'DILIH_LEVELS_ON_DEMAND', 'DILIH_DATA_DIR', 'DILIH_TEXTURE_MIP_DROP', 'DILIH_VRAM_GOVERNOR',
        'DILIH_COMPILE_ADMIT', 'DILIH_LOW_VRAM', 'DILIH_MESH_FALLBACK', 'DILIH_MESH_FALLBACK_MB', 'DILIH_PRETEND_GPU',
        # (Picture options: our own passes and the samplers' descriptions. Pipelines whose static samplers
        # DILIH_ANISO or DILIH_LOD_BIAS changes are other pipelines: the warm-up below compiles them.)
        'DILIH_DISPLAY', 'DILIH_SHARPEN', 'DILIH_SHARPEN_STRENGTH', 'DILIH_SHARPEN_EARLY', 'DILIH_ANISO', 'DILIH_LOD_BIAS',
        'DILIH_AMBIENT_OCCLUSION', 'DILIH_AMBIENT_STEADY', 'DILIH_RT_REFLECT_FILTER'
    $layer = Get-Item -LiteralPath $exe
    # (Neither the title's engine settings as a set nor our own allocator is the shaders' business.)
    $notOfShaders += 'DILIH_ENGINE_PRESET', 'DILIH_ALLOC'
    $parts = $set.Keys | Where-Object { $_ -notin $notOfShaders } | Sort-Object | ForEach-Object { "$_=$($set[$_])" }
    $stamp = "$($layer.Length) $($layer.LastWriteTimeUtc.Ticks) $gameDir $($parts -join ' ')"
    $stampDir = Join-Path $env:LOCALAPPDATA 'dilih'
    $stampFile = Join-Path $stampDir 'prepared-script.txt'
    $before = if (Test-Path -LiteralPath $stampFile) { Get-Content -LiteralPath $stampFile -Raw } else { '' }
    if ($Prewarm -or $before.Trim() -ne $stamp) {
        Write-Host "Translating the title's shaders (this build or its switches changed: a few minutes, once)..." -ForegroundColor Cyan
        # The last pass's count (the title 1.0.2.1 has 25,758) for the progress bar.
        $totalFile = Join-Path $stampDir 'shader-total.txt'
        $total = 25758
        if (Test-Path -LiteralPath $totalFile) { [int]::TryParse((Get-Content -LiteralPath $totalFile -Raw).Trim(), [ref]$total) | Out-Null }
        $began = Get-Date
        $last = 0
        & $exe shaders $gameDir 2>&1 | ForEach-Object {
            $line = "$_"
            if ($line -match '^(\d+) shaders in the cache') {
                $last = [int]$Matches[1]
                $pct = [Math]::Min(100, [int](100 * $last / [Math]::Max(1, $total)))
                Write-Progress -Id 1 -Activity "Translating the title's shaders" -Status ("{0:N0} of about {1:N0}" -f $last, $total) -PercentComplete $pct
            }
        }
        $shadersExit = $LASTEXITCODE
        Write-Progress -Id 1 -Activity "Translating the title's shaders" -Completed
        Write-Host ("{0:N0} shaders in the cache, {1:N0} s" -f $last, ((Get-Date) - $began).TotalSeconds)
        if ($shadersExit -eq 0) {
            New-Item -ItemType Directory -Force -Path $stampDir | Out-Null
            Set-Content -LiteralPath $stampFile -Value $stamp -Encoding utf8
            if ($last -gt 0) { Set-Content -LiteralPath $totalFile -Value $last -Encoding utf8 }
        } else {
            Write-Host "Shader translation exited with $LASTEXITCODE; the game translates the rest while it plays." -ForegroundColor Yellow
        }
    }
    Write-Host "Compiling the pipelines earlier runs asked for (seconds; longer after a driver or build update)..." -ForegroundColor Cyan
    $began = Get-Date
    & $exe warm 2>&1 | ForEach-Object {
        $line = "$_"
        if ($line -match '^(\d+) of (\d+), ') {
            $done = [int]$Matches[1]; $all = [int]$Matches[2]
            $spent = ((Get-Date) - $began).TotalSeconds
            $left = if ($done -gt 0) { $spent * ($all - $done) / $done } else { 0 }
            Write-Progress -Id 2 -Activity 'Compiling pipelines' -Status ("{0:N0} of {1:N0}" -f $done, $all) -PercentComplete ([Math]::Min(100, [int](100 * $done / [Math]::Max(1, $all)))) -SecondsRemaining ([int]$left)
        } elseif ($line -match 'pipelines known|made in') {
            Write-Host $line
        }
    }
    Write-Progress -Id 2 -Activity 'Compiling pipelines' -Completed
}

$runsDir = Join-Path $root 'runs'
New-Item -ItemType Directory -Force -Path $runsDir | Out-Null
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$logPath = Join-Path $runsDir "dilih-$stamp.log"

# What this start has on, in the launcher's and the stats panel's words.
$cardText = if ($cardMB -gt 0) { '{0:0} GB card' -f ($cardMB / 1024) } else { 'card not found' }
$rtText = if ($rtNative) { 'on (DXR)' } elseif ($rtRaycast) { 'on (raycast, emulation)' } else { 'off' }
$dlssText = if ($set.Contains('DILIH_DLSS_RR')) { 'on + Ray Reconstruction' } elseif ($set.Contains('DILIH_DLSS')) { 'on' } else { 'off' }
$fgText = if ($FrameGen) { 'on' } else { 'off' }
$windowText = if ($Borderless) { 'borderless' } else { 'window' }
Write-Host "=== DILIH: $Console, $cardText, ray tracing $rtText, DLSS $dlssText, frame generation $fgText, $windowText ===" -ForegroundColor Green
Write-Host "Log: $logPath"
$ErrorActionPreference = 'Continue'
& $exe run $Game --execute --console $Console 2>&1 | Tee-Object -FilePath $logPath
exit $LASTEXITCODE


