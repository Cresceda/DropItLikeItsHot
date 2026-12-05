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

While the game runs, DILIH asks Windows to keep the screen on and the PC awake (`DILIH_KEEP_AWAKE`, on unless
`0`): a pad read through GameInput does not reset Windows' idle timer, so without it the screen went dark during
play with a pad alone. It is a power request (`powercfg /requests`, as administrator, lists it under DISPLAY and
SYSTEM as DILIH), let go when the game ends; the log says `keep awake: ...` once at the start.

## Options

Add these to the start command.

| Option | What it does |
|---|---|
| `-Console series-x` | Runs the title as an Xbox Series X: better picture, more work for the card. The default is Series S. The optimisations work in both; on a higher-end GPU choose Series X. |
| `-TitleOutput` | Keeps the title's own output size (not recommended). Without it the start command gives the Series X profile a native 2560x1440 output (`DILIH_NATIVE_1440P=1`), the default; the Series S profile keeps its own 1080p output for now (native 1440p stops it about 2 s in; a fix is under way). |
| `-ProbeRays` | Lights the scene with the title's own light probes instead of the estimate. Brighter, more natural shade and nights; costs a few milliseconds a frame on the card. |
| `-MipDrop N` | Top levels left out of large textures (0 to 3; `DILIH_TEXTURE_MIP_DROP`). Not given, the layer decides by the card's memory: full detail (`0`) with 12 GB or more, `1` on smaller cards. |
| `-RayTracing` | Native ray tracing, DILIH's main ray tracing (`DILIH_RT_NATIVE=1`, with `DILIH_HEAP_HOOKS=1` and `DILIH_BARRIER_MERGE=1`): the card's ray-tracing hardware traces the title's rays against structures built from its real geometry. Needs DirectX Raytracing 1.1. |
| `-Dxr` | Kept for old command lines: the same as `-RayTracing`, with a warning. Legacy DXR is no longer a start option (its `DILIH_DXR*` switches still work set by hand). |
| `-Raycast` | The title's own ray casting (`DILIH_BVH_BUILDER=1`): its builder and software walk on the card, much slower. For a card without DirectX Raytracing 1.1. |
| `-Prewarm` | Translates all shaders again before the start. Without it they are translated automatically whenever this build, the game folder or the switches changed (a stamp in `%LOCALAPPDATA%\dilih`), and the pipelines earlier runs asked for are compiled on every start. |
| `-NoPrewarm` | Skips the automatic shader translation and pipeline compile (the first scenes then compile while playing, with objects missing for a while). |
| `-AutoA 200` | Presses A through the start screens for that many seconds. |
| `-Borderless`, `-Sharpen 0.5`, `-Aniso 16` (`-AnisoTiled`), `-LodBias -0.5`, `-AmbientOcclusion 0.6`, `-ReflectFilter 0.5` | The picture options (below), each off unless given: `DILIH_DISPLAY=borderless`, `DILIH_SHARPEN=cas:0.5`, `DILIH_ANISO=16` (`16,tiled`), `DILIH_LOD_BIAS=-0.5`, `DILIH_AMBIENT_OCCLUSION=0.6` (without ray tracing), `DILIH_RT_REFLECT_FILTER=0.5` (with `-RayTracing`). |

Test harnesses: `DILIH_PRESS_FILE=<file>` presses what is appended to the file, one line at a time, in release builds too: pad names (`A`, `DOWN,DOWN,A`, `LB`, `MENU`), `F1` (the settings menu), `F3` (the stats panel), `+LT` / `-LT` to hold and let go, `LSUP:5000` (a stick or trigger held for that many ms; `LS`/`RS` with `UP`/`DOWN`/`LEFT`/`RIGHT`, `LT`, `RT`).

Mouse look: the mouse turns the stand-in pad's right stick. `DILIH_MOUSE_LOOK` unset, `1` or `on`: on at 0.075 (stick
travel per pixel a poll); a number: that sensitivity; `0`: off. The launcher and the F1 menu offer ten steps, all on:
1 to 10 = 0.03, 0.04, 0.05, 0.06, **0.075** (5, the default), 0.09, 0.11, 0.13, 0.16, 0.2. `DILIH_MOUSE_INVERT_Y=1`:
the mouse moved up turns the camera down. The F1 menu's CONTROLS page changes both while playing.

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
| `-ThreadsAuto` | Our thread pools sized from the PC's cores (`DILIH_THREADS_AUTO=1`, see below); the start command's 4 list threads step aside unless `-ThinThreads` is given. |
| `-SubmitFrames 2` | Lets one more frame queue to be sent (`DILIH_SUBMIT_FRAMES`): one frame more latency. |
| `-WatchTitleAt` | Write-watches title memory reserved at a fixed address, so its copies refresh only written pages (`DILIH_WATCH_TITLE_AT`). |
| `-SubmitSplit` | Prepares the next submission while a thread of its own sends this one (`DILIH_SUBMIT_SPLIT`). |
| `-VramGovernor` | The card-memory governor (`DILIH_VRAM_GOVERNOR=1`, see below), with its ten-second log line. |
| `-LowVram auto\|0\|1\|tight\|min` | The low-VRAM / low-RAM profile (`DILIH_LOW_VRAM`, see below); `auto` by default. |
| `-MeshFallback auto\|0\|1` | Mesh draws without mesh shaders (`DILIH_MESH_FALLBACK`, see below); `auto` by default: only on a card that has none. |
| `-PretendGpu pascal` | Takes this PC's card for a GeForce GTX 1080 Ti (`DILIH_PRETEND_GPU`, see below): no mesh shaders, ray-tracing hardware, DLSS, VRS or GPU upload heaps, an 11 GB budget. |

**Threads by the PC (`DILIH_THREADS_AUTO=1`, off for now).** Off, every pool keeps its fixed size. On, the pools
are sized from the PC's cores (`crates/dilih-core/src/cpu_budget.rs`): one fast core is kept for the submitting
thread and half the fast cores (2 to 4) for the title's busiest threads; the pools a frame waits for share what is
left (`spare`), the streaming ones may use a hybrid processor's E-cores too. Each pool's own switch still wins.
The start line `threads this PC: 8 cores / 16 threads (all alike, SMT); ...` says what the rule gives and which
switches win.

| Pool (threads) | Switch | Before | Rule | 4c/8t | 6c/12t | 8c/16t | 16c/32t | 6P+8E |
|---|---|---|---|---|---|---|---|---|
| list translation (`dilih-list-N`) | `DILIH_THIN_THREADS` | 8 (start command 4) | spare + 1, 2-8 | 2 | 3 | 4 | 8 | 3 |
| landing, refreshes, views (`dilih-land`, `-wide`, `-views`) | `DILIH_LAND_THREADS`, -, `DILIH_VIEW_THREADS` | threads / 4; 4 | spare + 1, 2-6 | 2 | 3 | 4 | 6 | 3 |
| heaps' records, bytes under flights (`dilih-records`, `-under`) | `DILIH_VIEW_THREADS`, `DILIH_UNDER_THREADS` | 6 | 2 x spare, 2-8 | 2 | 4 | 6 | 8 | 4 |
| storage (`dstorage N`) | `DILIH_DSTORAGE_WORKERS` | every thread | fast cores - 2 (2-12) + E-cores / 2 | 2 | 4 | 6 | 12 | 8 |
| title's mappings side by side (`mapping N`) | `DILIH_MAP_THREADS` | 8; 16 streaming | threads / 2 (2-8); threads (4-16) | 4; 8 | 6; 12 | 8; 16 | 8; 16 | 8; 16 |
| prefetch (`prefetch N`) | `DILIH_PREFETCH_THREADS` | 4 | fast cores / 2, 2-4 | 2 | 3 | 4 | 4 | 3 |

`spare` is the fast cores less the submitting thread's and the title's: 1, 2, 3, 11 and 2 in the columns above.
Pipeline workers already scale (one per logical processor as far as free RAM goes) and are left alone.

### Live switches (A/B inside one run)

`DILIH_LIVE_FILE=<file>` (release builds too; a bare name such as `live.txt` lies beside `DILIH_PRESS_FILE`,
in the harness's run folder) lets a harness change some switches while the title runs, so one run compares
several settings in the same scene with no load between them. Lines appended to the file are read every half
second; each holds `NAME=value` words (`DILIH_` may be left out; `NAME=` is as if unset), `LABEL=<word>` (the
name of the stretch that starts now) or `MARK` / `MARK=<word>` (a new stretch, switches unchanged); `#` starts
a comment. What one reading finds is applied together at the next shown frame. A switch's variable still sets
its value at the start.

Every change ends a stretch with one line (log target `dilih_gpu::host`):

```
live segment 5 r2.B [DILIH_TAKE_BLOCKS=1]: secs 25.0, measured 22.9, frames 631, mean 36.3, median 35.1, p90 41.0, p99 70.2, worst 120.3, over100 1, over200 0, busy 30.1, stood 4.2, preparing 28.0, copies 9.1, cpu 180.2, draws 9400, windows 21 (...)
```

Frame times in ms (shown frames, as the frame-rate line counts them), then per frame: the async submit thread's
work and stands (`busy`, `stood`, as on its once-a-second lines; `-` without `DILIH_ASYNC_SUBMIT`), preparing
and copies (the frame-rate line's), processor time of all the process's threads, draws. The first
`DILIH_LIVE_SETTLE` seconds after a change (2 unless set) are left out, and a second of the frame-rate line
counts only if it lies wholly after them. Switches that can change this way (each says in its reader why a
frame half under the old value and half under the new is no harm):

| Switch | Read |
|---|---|
| `DILIH_TAKE_BLOCKS` (`0`/`1`; `verify` only as the run starts) | once per take of a copy in the card's memory |
| `DILIH_LAND_ECHO`, `DILIH_SEND_CHANGED` | once per take |
| `DILIH_PAGE_PARTS` | per page the write watch notes, under the journal's lock |
| `DILIH_ASK_FIRST` | once per submission, as it begins |
| `DILIH_JOIN_COPIES` | per title buffer copy recorded |
| `DILIH_SUBMIT_FRAMES` | per present, for its own wait (with `DILIH_ASYNC_SUBMIT`); the room for submissions follows it unless `DILIH_SUBMIT_DEPTH` is set |
| `DILIH_THIN_URGENT` | per submission, by the thread that submits (it only chooses a recording's place in the translating threads' line; every recording in it is translated either way) |
| `DILIH_THIN_DIRECT` | once per piece of a recording, by the thread that translates it (a piece is translated whole one way or the other; both make the same calls on the list in the same order) |
| `DILIH_THIN_MORE=N` | per submission, by the thread that submits (which starts the threads the first time), and by each of those threads before it takes a recording (it only says how many threads take recordings from the translating threads' line; a recording is one thread's to its end and every recording is translated either way) |
| `DILIH_HEAP_WAIT_NEED` | per submission, by the thread that prepares it, ahead of its steps (it only says which heap buffer passes that submission waits for; passes are noted in the gate's round and by frame whatever it says, every list is noted as submitted whatever it says, and taking the refreshes its way closes no round of the gate, so a frame half under each value waits for all either value would) |
| `DILIH_DSTORAGE_PRIORITY` | per storage request, as it decompresses (its thread's priority restored by what it set) |
| `DILIH_DSTORAGE_LATE_DECODERS`, `DILIH_DSTORAGE_LATE_MS`, `DILIH_DSTORAGE_LATE_HOLD_MS` | per request, as it asks for its place (all three live since the camera-turn work; the usual frame with DLSS Quality and ray reconstruction is 35-46 ms, past the 34 ms default) |
| `DILIH_TEXTURE_PASS_FRAME_MS=N` | (off unless set) per texture pass on a list's thread, as its span is set: all of a frame's passes together within N ms (a bake's pass never cut; what is left waits for the next frame, as past `DILIH_TEXTURE_STAGE_MS`, which is per pass). From Darner's `DARNER_TEXSPK_PASS_MS` (8 there). AO232 turning: the pass on the lists' threads 5.2 -> 11-17 ms a frame. Line every 5 s (`dilih_gpu::draw::passcap`): passes cut short of all, and the passes' ms a frame |
| `DILIH_TEX_PASS_PREFETCH` (`1`, `verify`; off by default; `crates/dilih-gpu/src/draw/texprefetch.rs`; from OP-lite `VICTORY_TEX_PASS_PREFETCH`) | per texture pass, as its loop begins: the pass first asks, for the slots it is about to look at (about as many as the last pass looked at, and some), the fingerprint of a slot looked at again, how much of a placed texture's memory is mapped and whether a texture's host copy still holds its memory (`texture::unchanged`) on the view threads at once, and the loop takes those answers where they are about the memory, texture and level it finds (else it asks as before). OP-lite measured the pass's texture part at 33 ms a frame on fast camera turns (5 ms standing). The answers are a moment older than the loop's own (the loop took them tens of ms apart before). `verify`: the loop asks again and counts answers that differed. Line every 5 s (`the texture pass's askings ahead`) |
| `DILIH_LONG_OVER_MS=N` | (off unless set; a measurement) per frame log reading (`DILIH_FRAME_LOG=1`): a frame over N ms is a `long frame` line with its causes whatever the usual frame (the usual rule, half as long again and at least 40 ms more, lists only frames over 77-86 ms at a 35-46 ms usual frame), up to 64 a reading. `=50` for the turns' frames over 50 ms |
| `DILIH_DSTORAGE_SAME=1` | (off unless set) per compressed storage request: a repeat of a piece (same file object, offset, sizes, options) into the same destination (an address or one run of pages) whose bytes still hash (BLAKE3) to what its last read left completes at once, not read nor decompressed; what a write tells (guards, the write noted) is still told. 77-96 % of the turns' requests are such repeats (AO232/AO236/AO237). From foxhound's `VICTORY_DSTORAGE_SAME`. Line every 10 s (`dilih_hle::modules::dstorage::same`) |
| `DILIH_TITLE_PRIORITY_MAX=n` | (-1 to 2; off unless set) per title `SetThreadPriority`, and with the live file every half second for the title threads that asked above normal (each kept by thread id): they are given `min(asked, n)`, time critical kept. From Darner's `DARNER_TITLE_PRIORITY_MAX` (ten title job threads ask for highest and spin while they wait, above our submitting thread and translators). Lines (`dilih_hle::modules::titleprio`): each value the title asks for, once; `title threads above normal (...)` every 10 s; `title threads given the new priority cap` on a change |
| `DILIH_PREP_SPLIT` | per piece of the submitting thread's turn (a piece begun before a change counts its wall time only) |
| `DILIH_ASK_AHEAD` | per submission, as its asking is made (one begun before a change is still taken up or let go) |
| `DILIH_CHECK_SPLIT` (a measurement) | at each place it counts (a piece begun before a change is not counted) |
| `DILIH_ASK_FIT_ROBUST` (`1`, `verify`) | per kernel write-watch call timed, and per asking that joins ranges (any gap is correct: it only chooses between one kernel call and two) |
| `DILIH_JOURNAL_FLAT` (`1`, `verify`) | per look and per refresh's answer, under the journal's lock (the table is kept in every mode, so it is whole whenever the switch comes on) |
| `DILIH_TWIN_ASKED_ONLY` | by the heap mirror's thread each time it wakes (what covers a submission does not change; one not covered makes its own pass) |
| `DILIH_LOOK_GEN` (`1`, `verify`) | per look (a stamp is checked against the watch's block numbers whenever it is asked, so stamps written before a change of the switch stay right; off, none is written or asked) |
| `DILIH_ASK_HOLD_OWN` (`1`, `verify`) | at each of the two parts of a submission's write-watch asking (a part begun under one value ends under it; either way every page asked about is held until its answer is noted) |
| `DILIH_ASK_FAST` (`1`, `verify`) | once as a submission's write-watch asking begins (an asking begun under one value ends under it; pages found without the reset are reset behind by a helper that notes them as any asking does) |
| `DILIH_CLEAN_MIRROR` (`1`, `verify`) | per publishing and per guard's first look (the mirrors are kept in every mode, so either way reads true sets) |
| `DILIH_GUARDS_FAST` (`1`, `verify`) | once per guard call (one begun under one value ends under it; no claim outlives the call) |
| `DILIH_COPY_FANOUT` | per copy of 512 KiB and more (its threads are started when first wanted and kept; `0` leaves them asleep) |
| `DILIH_RAY_TILE_SORT` | per dispatch of the title's ray-tile sort (it only reorders its list in place) |
| `DILIH_RR_SKIP_DENOISE` (`all`, or groups `reflect`, `shadow`, `gi`, `history`, pass names or hashes; `rrdenoise.rs`) | per dispatch of a listed denoiser pass (a pass left out keeps its last output, so a half frame is a half-stale effect for one frame) |
| `DILIH_RR_AS_SR` | per upscaling (`1`: DLSS Super Resolution in place of Ray Reconstruction, which stays loaded; the history is reset when the feature changes) |
| `DILIH_DLSS_CAMERA` | per upscaling (the title's view constants are kept from the change on and found from the next frame; the history is reset when the camera given changes) |
| `DILIH_AMBIENT_CHROMA_SCRUB` | per raise of the ambient stand-in (`1`: acid green, cyan and magenta in the light the title left are cleared first; Darner's) |
| `DILIH_AMBIENT_RT_RAISE` | per resolve (`0`: with `DILIH_AMBIENT_RT` set at the start, the band's raise left out, the title's light as it was) |
| `DILIH_AMBIENT_RT_BAND` (`<least>,<most>`) | per resolve (the band's bounds in place of `DILIH_AMBIENT_RT`'s; only with the band on from the start) |
| `DILIH_EXPOSURE_BIAS` (stops), `DILIH_HIGHLIGHT_ROLLOFF` (`<knee>[,<white>]`) | per DLSS upscaling (the roll-off's mean is the frame before's; the first frame after the pass was off has none and is only scaled) |
| `DILIH_RT_REFLECT_FILTER` (`<strength>[,<spark>]`) | per miss-program dispatch (the reflection smoothing and spark bound; its passes are made at first use) |
| `DILIH_RT_OFF_SHADOWS`, `_REFLECT`, `_DIFFUSE`, `_VOLUME` (`1`: that group of the title's ray-traced effects is bound the empty structure, every ray misses; native ray tracing; groups by program name in `rtmiss.rs`; for bisecting) | per bind of a lifted structure |
| `DILIH_RT_BIND_LOG` (`1`: a line whenever a frame's set of lifted programs and the console structures they are given differs from the frame before, at most 40 a second; diagnostic for the interior pulse) | per bind of a lifted structure |
| `DILIH_WS_FLOOR` | once a frame, on the title's frame thread (a change at most once a second; it only moves the working set's minimum) |
| `DILIH_LIST_POOL_IDLE_S` (seconds) | once a second, at the sweep's last step (host lists idle that long go, at most eight a sweep) |
| `DILIH_SPARE_IDLE_S` (seconds) | once a second, at the sweep's last step (spare send buffers and scratch chunks; nothing in use is touched) |
| `DILIH_SCRATCH_HELD_KEEP` (`1`) | per scratch chunk given back past the spare cap (off again: what it kept past the cap goes at the once-a-second sweep once nothing else holds it) |
| `DILIH_SLOT_LET_GO` (`1`; off by default; `crates/dilih-gpu/src/descriptor/host/slot_let_go.rs`) | per range of dynamic slots a list gives back (slots made while off keep their hold until made again; a slot is made null only while its list still owns it) |
| `DILIH_LIST_SHRINK` (`1`; off by default; `crates/dilih-gpu/src/host/renew.rs`) | once per reset of a list (only how much room its refresh digest keeps) |
| `DILIH_CPU_SIDE_AGES` (`1`; off by default; counts only; `crates/dilih-gpu/src/shadow/sideages.rs`) | every 30 s, on the owners line's thread (the time of each CPU side's last change is noted whatever it says) |
| `DILIH_CARD_CPU_FILE` (`1`; off by default; with `DILIH_CPU_SIDE_PLAIN`; `crates/dilih-gpu/src/shadow/fileback.rs`; after Darner's `fileback.rs`) | per plain CPU side made (sides made before keep what they are) |
| `DILIH_HW_RT_BLAS_HEAPS` (`1`; off by default; `crates/dilih-gpu/src/hwrt/blasheap.rs`; after Darner fa0b1fc) | per BLAS buffer made (placed and committed buffers live side by side; a placed one's units go back when its last holder lets it go) |
| `DILIH_PLACED_BUFFERS` (`1`; off by default; `crates/dilih-gpu/src/placed.rs`; ported from larp (a VIctory fork), `crates/larp-gpu/src/heaps.rs`, GPL-3.0-or-later) | per buffer made on the routed paths (placed and committed buffers live side by side; a piece goes back when its buffer's last holder lets it go) |
| `DILIH_SEND_MOST_MB` (MiB, at least 8; unset or 0: off; `crates/dilih-gpu/src/host/sendmost.rs`; after Darner c772fc6) | per submission's sends (each submission is cut or not as a whole) |
| `DILIH_LIBRARY_TRIM_PIECES` (`1`; off by default; `crates/dilih-gpu/src/pipeline/library.rs`) | at the library's trim (once after each burst of loads; pieces' pages read again come back from the file cache) |
| `DILIH_NOT_ZEROED` (`1`, `2`; 0 unless given; `crates/dilih-gpu/src/notzeroed.rs`; after Darner's `DARNER_NOT_ZEROED`) | per texture, texture block or page heap made |
| `DILIH_ASYNC_PRELUDES` (`1`) | per submission, as its lists' steps begin (a submission's preludes are all recorded one way; the worker's are joined before its lists are put together) |
| `DILIH_CARD_STEPS_ASIDE` (`1`; off by default; `crates/dilih-gpu/src/host/stepsaside.rs`, after foxhound e922ac0) | per submission, as its list of steps done on the card is recorded (the submission keeps the answer and waits for its own recording before it is sent, so a change between submissions is harmless) |
| `DILIH_TABLES_EARLY` (`1`; off by default; `crates/dilih-gpu/src/host/tables_early.rs`; after OP-lite `VICTORY_TABLES_EARLY`, from ProjectLeonida/mandy 4ad46cfc) | at each landing and each table that finds the dynamic-slot ring full (a change only moves one flight's give-back to its landing's end, where it was before). On, the dynamic slots of a flight's tables are given back as soon as the card has run it: at the start of its landing, and by a recording thread that finds no slots, from the flights the card has run that the landing thread has not taken yet, before it waits for every flight in the air. Line every 5 s with the flights' line when a table was helped (`tables without slots at first, per frame (DILIH_TABLES_EARLY)`) |
| `DILIH_CROSS_COPY` (`1`; off by default; `crates/dilih-gpu/src/host/cross.rs`; after OP-lite `VICTORY_CROSS_COPY`, from ProjectLeonida/mandy `LEONIDA_CROSS_COPY`) | per submission, where its refreshes are looked at, and per landing (a crossing missed at a change is left as before). Against torn cars, trailers and people and triangles flung across the screen: a submission that refreshes title memory a flight in the air writes through another host copy (a 4 MiB ring and a small count or list inside it) took the bytes from before the flight; on, of each such range the bytes whose last writer among the flights in the air or being landed is another copy are copied on the card from that copy's card side, behind the submission's sends and ahead of its lists (the writer's card side first takes the title's own changes there; where that cannot be done the flights are settled, as before). Not for published submissions (`DILIH_SUBMIT_SPLIT`), not into a copy in place, not where a copy is both read and written by one submission's crossings. `DILIH_CROSS_PC=0`: only copies whose both sides are in the card's memory. Line every 5 s with the flights' line (`refreshes that cross a flight's writes through another copy, per frame (DILIH_CROSS_COPY)`); `DILIH_UPCOPY_CHECK`'s `up-copy check: ... refreshes of ... read title memory that flights in the air may write` lines count the crossings found either way |
| `DILIH_SUBMIT_SPLIT` (`0`, `1`, `2`) | per submission, as it is sent (one sent by the preparing thread first waits for every one published; mode 2's rules are read once for the submission) |
| `DILIH_THIN_RUSH` (`1`) | each time the submit line stands at a wait (it only reorders the translating threads' line; every recording is translated either way) |
| `DILIH_RELAY_COPY` (`1`; the launcher's default) | per fetch of the thread that lands flights (a fetch is whole on one queue, and what it ran behind is worked out for that queue) |
| `DILIH_MEMORY_BREAKDOWN` (`1`), `DILIH_PAGE_BACK` (MB) | per walk of the address space (`DILIH_MEMORY_MAP=6`: every 30 s; no walk if unset), on the walk's thread |
| `DILIH_LETGO_BOUNDS` (`1`, `verify`) | per note of a mapping change (each note stands alone; the bounds are kept whatever the switch says) |
| `DILIH_COMMIT_AHEAD` | ten times a second, on the `dilih-mapsplit` thread (off: the cushion is let go at its next look) |
| `DILIH_MAP_DEFER` | per mapping call of the title's (turned off, the unmappings still pending are applied before the next call that does not look for them) |
| `DILIH_MAP_DISCARD_YIELD` | per pass of the pool discard (twice a second) |
| `DILIH_MAP_ONCE` (`1`; off by default; `crates/dilih-hle/src/modules/xmem/maponce.rs`, `crates/dilih-gpu/src/descriptor/host/remap_gather.rs`) | once per page-mapping copy of many ranges (`CopyPageMappingsBatchX`), as it begins (a call is done wholly one way; both leave the same mappings, views and notes, and the gathered notes are in the texture pass's list before the call lets go of the change of mapping) |
| `DILIH_MEMO_STAMP`, `DILIH_TABLE_GROUPS`, `DILIH_ALIAS_STAMP` (live since 2026-12-03) | per entry, table or slot gone through (every kept answer is checked at its use against the list's epoch and the stamp, whichever mode kept it) |
| `DILIH_BIND_SAME` (`1`, `verify`; live since 2026-12-03) | once per bind (while off, a bind forgets the last one, so nothing is compared with a bind from before) |
| `DILIH_COPY_KINDS` (counts only) | once per refresh of a copy and per merge of shaders' writes; each row's time is split in asking the write watch, walking the copy's pages, taking the bytes and the rest |
| `DILIH_TEXTURE_BLIND_SKIP` (`1`; off by default) | once per texture refresh, by the thread that makes it (a frame half under each value hashes some unwritten textures and not others, which either value alone may do: the staging buffer keeps what it holds, as in the seven frames of eight between two hashes today). With `1` a guarded texture no write was noted in is not read and hashed when all of it is mapped, no page of it lies in a view kept in the books alone, no page of it is shown at another address, and no hash ever found it changed unseen. The line `texture reads per frame by cause` (every 5 s, whatever the switch says) counts the hashes by class and how many found a change: its "hashes of textures alone in their pages that found a change, since the start" must be 0 for `=1` to leave the picture as it is |
| `DILIH_TEXTURE_GUARD_SKIP` (on since AO206; `=0` off) | once per texture refresh, by the thread that makes it (as `DILIH_TEXTURE_BLIND_SKIP`: a frame half under each value hashes some unwritten textures and not others, which either value alone may do). With `1` a guarded texture no write was noted in is not read and hashed either when its pages are shown at other addresses or lie in views kept in the books alone, provided the guards hold all those views together: `DILIH_VIEW_GUARD` is on (the default), no page of it is shown at more than 64 addresses, all of it is mapped, and no hash ever found it changed unseen. Those are all the hashed textures in the game (34-47 MB a frame, AO186-AO199; none found a change). The line `texture reads per frame by cause` ends, whatever the switch says, with these hashes and "such hashes that found a change, since the start", which must be 0 for `=1` to leave the picture as it is: with the switch off the line is its verify mode |
| `DILIH_HW_RT_IB_MEMO` (on since AO206; `=0` off, `verify`; `crates/dilih-gpu/src/hwrt/ibmemo.rs`) | once per meshlet index buffer of a native RT BLAS build, as its list is submitted (`DILIH_HW_RT_INPUTS_AT_SUBMIT`, on). What is kept under one value is checked against the buffer's bytes before any use, so a change at any moment needs nothing. With `1` the decode of a meshlet index buffer is kept by the buffer's address, counts and winding with a 128-bit digest of the bytes it read; the next decode of the same buffer (a dynamic mesh is built again every frame, with the same index buffer: about 220 a frame in AO199) asks once whether those bytes are mapped, digests them and copies the kept indices instead of decoding. Exact: the kept indices are decoded from a copy of the bytes whose digest is kept, and nothing is kept of a decode that named an index past the mapping. `verify` decodes all the same, uses the decode and counts kept indices that differ. Line (with the native RT lines): `native RT meshlet index memo ...`: decodes copied and made, why made, "differences (must be 0)", buffers and MB kept (64 MB at most) |
| `DILIH_HEAP_PENDING_BITS` (`1`, `verify`; off; perf/cpu-4, `draw/pending_bits.rs`) | once per heap buffer pass, on the pass's thread (off or a pass of another kind lets the bits go; the next pass on makes them again from the waiting slots). With `1` the written slots waiting for a later pass are told from new writes by a bit per slot kept from pass to pass, not a SipHash set of all of them made every pass (AO207: 7.4 of the pass's 13.5 ms a frame; the pass is what the turn's "waiting for the submission lock" waits for). Exact: same slots, same order. Line: `heap buffer passes' written slots waiting ...`, "differences (must be 0)" in `verify` |
| `DILIH_PRESENT_NO_ROUND` (`1`; off; perf/cpu-4, `host/present_round.rs`) | once per present list sent ahead. With `1` the host's present list (copy to the swap chain, composer, sharpening, menu, FSR prepare; all with heaps of their own) goes without a round of the heaps' records and without a heap mirror pass: it had no mark and asked a round of its own every frame ("1.0 had no mark", "anew at the preparing 1.2 (1.6-2.8 ms)" in AO236). Line: `the host's present lists per frame ...` |
| `DILIH_HW_RT_SOFT_READS` (`1`; off; perf/cpu-4, from Darner's `DARNER_HW_RT_SOFT_READS`; `hwrt/softread.rs`) | once per native RT input read. With `1` the meshlet memo's hit check and the transforms (kept with a request, staged by a build, counted when given) are read as the GPU side reads title memory (`host::read_into`), not through `title_readable` (books-only views made real, then `VirtualQuery`); a read that fails goes the old way. Line: `native RT inputs read as the GPU side reads them ...` |
| `DILIH_TABLE_MEMO_DIRECT` (`1`; off; perf/cpu-4, after Darner's `SameEntryCache`; `draw/memo_table.rs`) | once per table entry (the two ways keep apart; an entry of either is only found under the list's epoch, which is new at every change). With `1` the table memo is a fixed table of 4,096 slots a translating thread, keyed by the entry, in place of each list's growing map (AO207: growth 2.1, probes 2.2, inserts 0.6 ms a frame). A slot two entries share keeps the later: a miss, never a wrong hit. Line: `table memo kept in a fixed table a thread ...` (share found) with the table memo's own line |
| `DILIH_LOCK_FLAGS` (`1`; off; perf/cpu-4, after a Darner audit; `lockflags.rs`) | per call (the flags are kept whatever the switch says). With `1` `HostList::twins_written` and a copy's "ranges under flights' writes" (`writes_pending`, `writes_pending_in`, the looks of `nothing_new`) skip their lock when a flag kept under that lock says there is nothing. Line: `locks skipped on a clear flag per frame ...` |
| `DILIH_RETIRE_SHARDS` (`1`; off; perf/cpu-4, after Darner's sharded `RETIRED`; `host/retireshards.rs`) | per retirement (every bury empties the queues of what is due whatever the switch says). With `1` retired objects go to 16 queues, one per group of threads, each kept in order of the number they wait for, and a bury takes each queue's due prefix: no one lock for 20,000 retirements a frame, no window scan for out-of-order numbers. Line: `retired objects in 16 queues in order ...` with the bury line |
| `DILIH_RETIRE_TAIL` (`1`; off; `host/retireshards.rs`) | per retirement, with `DILIH_RETIRE_SHARDS=1`. An entry numbered below its queue's last takes the last one's number and goes at the end: dropped a little later, never earlier, and no `VecDeque::insert` memmove under the shard lock (AO288: 18.5 ms a frame of the translating threads; 40 % of ~44k retirements a frame arrive out of order) |
| `DILIH_HEAP_SYNC_SELF` (on since AO214; `=0` off; `crates/dilih-gpu/src/descriptor/rounds.rs`) | once per wait of the submitting thread for a round of the heaps' records. With `1`, where it would wait for a round that no thread has begun, it makes the round itself; rounds stay one at a time and in order (the claim is taken under the rounds' lock), and a round made so begins after every call that was given its number, as one the `dilih-heap-sync` thread began at that moment would. What a round does is unchanged. The line `the heaps' records' rounds per frame` (every 5 s, always) counts the rounds made by each thread, a round's wall clock and processor time and its parts, how late a round begins, and the submitting thread's waits by what it found (its round done, running, asked for and not begun, behind other rounds) and by why the round was asked for |
| `DILIH_SYNC_ALONE` (`1`; off by default; same file) | once per piece of a round's work. With `1` a round of the heaps' records is done on the thread that makes it and not shared with the `dilih-records` threads: the same calls, in order. A round is about 0.3 ms of processor time (AO187); shared, it ends only when the last helper woken has had a processor. Same line as above ("standing") |
| `DILIH_SHAPE_MEMO` (on since AO215; `=0` off, `verify`; `crates/dilih-gpu/src/descriptor/shape_memo.rs`) | once per view of placed memory the title writes, on the title's own thread (a number is the same from either way, so a change at any moment needs nothing). The title writes about 2,900 such views a frame; each one's shape (both descriptions without the address, 116 bytes) was looked up in a shared tree under the table of views' lock: 1.74 ms a frame of the title's threads in the tree's search alone (AO187), on the lock the recording threads read for every slot. With `1` the number comes from a table of the writing thread's own (256 places, the whole shape compared); anything not there asks the shared table as before and is kept. Exact: shapes are only ever added, so a shape's number never changes. `verify` asks the shared table every time, uses its answer and counts kept numbers that differ. Line at the frame lines (when on, or used): `placed view shapes (DILIH_SHAPE_MEMO=...)` with the views written, those that asked the shared table, and verify's "differences (must be 0)" |
| `DILIH_BARRIER_STATS` (`1`; off by default; `crates/dilih-gpu/src/barscope.rs`) | once per barrier call, pipeline sync, barrier group call and host barrier recorded (counts only). Line at the frame lines: `barriers per frame (DILIH_BARRIER_STATS, live)`: what the title emitted (barrier calls with transitions, named and null UAV barriers, aliasing, entries naming buffers; pipeline syncs by `flags/control`; calls of barrier groups with their buffer, texture and global barriers, how many need a wait by their own access masks and how many are compute to compute only), then the full waits we record by origin (the title barrier as translated, ours for buffers it names, ours for a sync, ours for groups, the argument clamps, the dispatch switches, texture states, in-list copies). AO270 had about 775 full waits a frame (the `DILIH_QUIET_WAITS` line). Card idle behind a wait is not attributed: the pipeline profile stamps run starts, so a drain lands in the run before it |
| `DILIH_BARRIER_SCOPE` (`1`, `2`, `verify`; off by default; same file) | per barrier group call and per argument clamp (each wait is decided alone). Our waits only where the title's own say one is needed. `1`: a call of barrier groups whose every barrier is read to read, or has nothing before or after it (sync none, or no access before), records no wait; a pipeline sync with no shader, block or cache flush bit in its flags records none (of the shapes seen in play, `0xc280` is one; `0x100000` and `0x700000` wait); a title barrier call whose buffer entries are all read-only transitions or split-barrier begins asks for no wait for buffers; an argument clamp records no wait of its own before its pass where a full wait stands in its list with nothing written since (the title's), and after a clamp the next full wait is kept. `2`: that, and a group call that waits does so with one enhanced global barrier in the title's own sync scope (the union of its waiting barriers' sync before and after; access common, every cache flushed as by the legacy wait) where the card has enhanced barriers. Ported in part from VIctory-SandBar's `VICTORY_NARROW_BARRIERS` (CREDITS.md); its per-buffer barriers on the overlapping host copies are not. `verify` keeps every wait and counts where `1` would leave one out, and of those, how many had something written in the list since its last full wait. The groups are read as the PC's layout and bits; anything else keeps its wait (counted as unknown) |
| `DILIH_DESC_WHOLE_RECORDS` (`1`; off by default; `crates/dilih-gpu/src/descriptor.rs`) | once per round of the heaps' records. With `1` the written ranges of a placed shader-visible heap are read as whole records: a run inside one range and one watch page, or a record of its own that crosses a page or a written range's end. Off (as before) the ranges are cut at watch pages and a record across a cut is read by neither side, so when only its second page is written it stays stale (a wrong or old texture or sampler). Records lie across a page only in a heap whose start is not a multiple of the record size. The line `descriptor records the title copied into its heap as bytes` ends with the records per frame mirrored only as such whole records (0 while off). After Darner PR #163 by Remorce, a port of foxhound PR #504 |
| `DILIH_SHAPE_MEMO` (`1`, `verify`; off by default; `crates/dilih-gpu/src/descriptor/shape_memo.rs`) | once per view of placed memory the title writes, on the title's own thread (a number is the same from either way, so a change at any moment needs nothing). The title writes about 2,900 such views a frame; each one's shape (both descriptions without the address, 116 bytes) was looked up in a shared tree under the table of views' lock: 1.74 ms a frame of the title's threads in the tree's search alone (AO187), on the lock the recording threads read for every slot. With `1` the number comes from a table of the writing thread's own (256 places, the whole shape compared); anything not there asks the shared table as before and is kept. Exact: shapes are only ever added, so a shape's number never changes. `verify` asks the shared table every time, uses its answer and counts kept numbers that differ. Line at the frame lines (when on, or used): `placed view shapes (DILIH_SHAPE_MEMO=...)` with the views written, those that asked the shared table, and verify's "differences (must be 0)" |
| `DILIH_PLACED_PAD_IGNORE` (`1`, `verify`; off by default; `crates/dilih-gpu/src/descriptor/placed_pad.rs`; after trustno1 4eead67 / 144aca0 via OP-lite and HotScarlett) | once per view of placed memory the title writes, on the title's own thread (a shape made under either value stays right; only new views take the other words). With `1` a placed view's resource description loses its filler words (1 and 13) and its view description the words its dimension does not use, so the same view written with other stack garbage is one shape, not a new one. The 4,194,304 shapes never go: once full, every new placed view is a table entry kept for the run (trustno1: 16.7 GB after 70 minutes, frame rate halved after ~40). `verify` keeps the words and counts the views that would have changed. Line at the frame lines: `placed view shapes kept: N of 4194304` with the table-entry fallbacks (shapes full, past 1 TiB), the views with words left out and the ownerless entries |
| `DILIH_OWNERLESS_VIEWS_MOST` (a count; unset or 0: all kept; same file; after trustno1 89fd936, HotScarlett ran 1048576) | once per new table entry of a view without a resource (a constant buffer or placed view that did not fit a record): past the count the oldest is freed and the records naming it go stale, as a released resource's views do. Lowering it frees the surplus at the next new entry. Risk: a descriptor the title wrote once and reads for longer than the cap lasts (at ~15,000 new entries a second, a million last about a minute) shows no view; only views that fell back to entries are touched |
| `DILIH_ALLOCATOR_RENEW_S` (seconds, 5 to 3600; unset or 0: off; `crates/dilih-gpu/src/host/ramtrim.rs`; after skornuta's victory-memory-stack via HotScarlett 4ba8fff39) | once per host list reset (every submission of the list has finished there). A D3D12 command allocator keeps the most its list ever recorded; with the switch a list whose allocator is that old takes a new one at its reset and the old one is dropped (preludes keep theirs). Unlike `DILIH_LIST_POOL_IDLE_S` it reaches lists in use. Line at the frame lines: `RAM trims since the start: host list allocators renewed N`, with about how many MB the drops gave back |
| `DILIH_BUDGET_PACK` (`1`; off by default; same file; after skornuta's victory-memory-stack via HotScarlett 4ba8fff39) | once per host list, when it first needs its indirect-work budget (lists made before a change keep theirs). With `1` the 256-byte budget in mapped memory is a slot of a shared 64 KiB buffer instead of a 64 KiB buffer of its own; a slot is zeroed when taken and given back behind the submissions running when its list goes. HotScarlett's known issue: car lights at night turning brighter, then off, after a while (suspected from this switch; check night driving). Same line: budgets packed, held now, and the MB they would take alone |
| `DILIH_HW_RT_TX_SPAN` (`1`, `verify`; off by default; `crates/dilih-gpu/src/hwrt/txspan.rs`) | once per geometry of a BLAS build, rehydration or size question of the title's, on the title's own thread (each answer stands alone; a kept run is used only under its checks). Each geometry's transform (48 bytes) was asked of Windows before it is read: 1.59 ms a frame of `NtQueryVirtualMemory` on the title's threads (AO187). With `1` the run of readable pages Windows named for one transform is kept for the rest of that call of the title's; a later transform whole inside it is readable without a question while the count of mapping changes (`watch::changes`) is the same and even, as read before the question. Only "readable" is kept; everything else asks as before, and books-only views are made real per transform as before. Not covered by that count: pages set to no access or guard without a change of mapping (the old check had the same gap between question and read, shorter). `verify` asks every time, uses that answer and counts kept answers that differ. Line with the native RT lines: `native RT transform spans (DILIH_HW_RT_TX_SPAN=...)` with the transforms answered by the kept run, those asked of Windows, and verify's "differences (must be 0)" |
| `DILIH_SPIN_PAUSE` (microseconds, at most 1000; 5 unless set since AO215; `=0` off; `crates/dilih-gpu/src/titlewait/park.rs`) | once per yield of a title thread (`Sleep(0)`, `SwitchToThread`; each yield stands alone). One title thread yields about 25,000 times a frame and spins 27 ms a frame of a processor on nothing of ours (the `title threads` line of AO198 and AO199: "spinning 26.7 of it with 25,000 yields", fences 0.0), so `DILIH_SPIN_PARK` (a park until a fence of ours moves) cannot hold it. With a number, a thread that has yielded again and again for 150 us stays in the processor's pause instruction for that many microseconds after each yield: its core's other thread has the core meanwhile, and the calls into Windows (2.8 ms a frame, AO187) fall with the yields. The title's yield returns what it returned, later by the pause; what the thread spins for is seen up to that much later, and a spin that ends by a count of yields lasts longer. Watch the `title threads` line: "yields" must fall, and the busiest thread's "waits" should not grow |
| `DILIH_HEAP_SYNC_AT_SUBMIT` (`1`; off by default; live since 2026-12-04) | twice per submission: where the title submits it (on: a round of the heaps' records is asked for there, so it runs while the submission waits in the line) and where our thread prepares it (on: it waits for the round of its mark; off: it asks for a round there, as before). The marks are kept whatever it says (off: the number of the first round nobody asked for yet, and nobody is woken), a wait that goes raises its queue's floor either way, and a step of ours that writes a heap's title memory (a title buffer copy or a placed copy into a heap of descriptors, any step of ours whose writes are not known) raises the floor of every later submission. So a submission submitted under one value and prepared under the other has a mark that names a round begun after its records were written, or none and the old way. Line: `the heaps' records asked for at the title's submit` |
| `DILIH_HEAP_TEXTURES_ASIDE` (`1`; off by default; live since 2026-12-04; `crates/dilih-gpu/src/draw/texaside.rs`, after foxhound bcd8272 and 250e1b7) | once per heap pass, by the list that would run the texture pass. On (with `DILIH_UPLOAD_AHEAD=1` and `DILIH_SHOW_AFTER=1`, which the start command sets; else a warning and off): the texture pass over the heap's views (textures picked by index), 12-14 ms of a 41-43 ms street-drive frame in foxhound's runs, runs on a thread of ours, `dilih-textures`, in pieces of 32 ms; the recording thread only asks for it and goes on. That thread makes host textures and gives first uploads to the copy queue of the uploads ahead (waiting there for room within its piece); what needs a list (a texture lists used already, one the copy queue turns down, one whose slot shows it after a list of ours) is handed back and recorded by the next lists, 2 ms each and 8 ms a frame at most. A decoration bake takes the pass from the thread and lands the uploads ahead first. Off: the pass runs in the list, as before; slots handed back while on stay due in the queue and the next whole pass serves them (the queue's write numbers keep a slot from being served twice). Line: `the texture pass per frame` (ms on its thread and on the lists' threads, slots given to the uploads ahead, handed back, served a frame or more late, waiting) |
| `DILIH_KEEP_LEAN`, `DILIH_PLACED_CACHE`, `DILIH_VIEW_CACHE`, `DILIH_HOSTED_LEAN`, `DILIH_FOUND_LOOSE` (list translation, below) | per slot made, placed view, view, texture or window asked for (each ask stands alone; what a thread keeps is checked at every use, on or off before) |
| `DILIH_LIST_REUSE` (on since AO188; `=0` off; list translation, below) | once per reset of a list, between two recordings (a list reset under either value begins empty: emptied tables or new ones; nothing a recording reads differs) |
| `DILIH_LIST_REUSE_MOST` (`=<entries>`; unset: 4,096, as before; list translation, below) | once per reset of a list (only how much room an emptied container may keep) |
| `DILIH_LIST_REPEAT_COUNT` (`1`; off by default; counts only; list translation, below) | per piece of a recording, by the thread that translates it (a recording with a piece that went by uncounted is left out of the count and counted as left out) |
| `DILIH_TABLE_REPEAT_COUNT` (`1`; off by default; counts only; list translation, below) | per descriptor table made anew for a draw (tables made while it was off are not among those seen, so the first frames after it comes on count low) |
| `DILIH_PLACED_OFFSET_VIEWS` (`1` unless set, `0`, `verify`; only with `DILIH_PLACED_OFFSET=1` at the start, which is not live; list translation, below) | per view new to a list's views (a slot's view and its two placed words are written together by the thread that owns the slot, and a view a list keeps holds both, so slots made under either value are right; `verify` makes every view as before and checks the words it would give: `differences since the start` must be 0) |
| `DILIH_STREAM_BOUND` (`1`, `verify`; off by default; list translation, below) | per root shader resource view looked up (each ask stands alone; a list's root view slots are made anew at its reset; the index of textures it reads is filled only while on and emptied whenever a texture or its memory goes, on or off) |
| `DILIH_FIND_SPAN` (on since AO198; `=0` off, `verify`; list translation, below) | per ask for a host copy (each ask stands alone: a remembered span is checked against both maps' counts of changes at every use; `verify` also looks every such ask up as before and compares: `differences since the start` must be 0) |
| `DILIH_VIEW_REUSE` (`1`, `verify`; off by default; list translation, below) | when a translating thread takes up another recording, for the views it makes for that one (what a thread keeps is found only by the same host resource and description, whether the switch was on or off in between, so it may change at any time; `verify` makes every view as before and compares: its line's `mismatches since the start` must be 0, and after one `=1` goes on as `verify` for the rest of the run) |
| `DILIH_HW_RT_POINTER_TLAS_SKIP`, `DILIH_HW_RT_AABB_STRIDE`, `DILIH_HW_RT_COPY_MODES` (ray tracing checks, below) | per structure build or copy the title records (a structure built before keeps what it was given until the title builds it again) |
| `DILIH_HW_RT_UPDATE_ONCE`, `DILIH_HW_RT_UPDATE_HALF` (`1`; off by default; perf/rt-builds; `crates/dilih-gpu/src/hwrt/lean.rs`) | per BLAS update request the title records. A request left out keeps the structure shown for it; only updates in place (source = destination), without size questions, for a structure shown now (those from another address are counted, never left out). `UPDATE_ONCE`: a second update of a structure in the frame it was built is left out. `UPDATE_HALF`: an update in the frame after a build is left out, so each moving structure is built every other frame (half of them a frame later, by address). Risk: shadows and reflections of moving things lag by a frame every other frame (`HALF`). Counted on or off in `native RT builds per frame` (a second in the frame / the frame after a build / left out / from another address) |
| `DILIH_HW_RT_BUILD_BUDGET_MS` (`<ms>`, e.g. `1.5`; off by default; perf/rt-budget; `crates/dilih-gpu/src/hwrt/budgetms.rs`), `DILIH_HW_RT_BUILD_NS_PER_PRIM` (ns, 5 unless set) | per BLAS request, as a frame's builds are given (a request waiting keeps its place; what changes is how much the next frames give). The BLAS builds and rehydrates a frame gives are bounded by their estimated card time too (5 µs + primitives x ns each), beside the 256 builds / 64 MB a frame. What does not fit waits for the next frames, oldest first, its instances masked until built: a new object is briefly without RT shadows and reflections; a rebuild never shows its old structure meanwhile. Updates of structures in use are always given. A build asked only for sizes no longer goes past the budget: the sizes (as told at prebuild) are answered now and the build waits; a copy of a waiting build moves the request to the copy's address. Line: `native RT build budget ...`: estimated ms a frame given (compare with psoprof's `native RT BLAS builds` + `updates` to set the ns), deferred, answered first, moved, updates past it, longest and oldest wait in frames |
| `DILIH_HW_RT_TLAS_LEAN` (`1`; off by default; perf/rt-builds; `hwrt/lean.rs`) | per TLAS build. The instance remap's counts (two transitions and a 32-byte copy) are copied back only for the builds whose `native RT: built TLAS` line reads them, not at every build (~5 a frame). Nothing the rays see changes. Counted: `TLAS count copies left out` |
| `DILIH_HW_RT_DYNAMIC_FAST_BUILD` (`1` fast build, `2` no preference; off by default; `hwrt/keep.rs`) | per BLAS update built whole. `1`: `PREFER_FAST_BUILD` in place of `PREFER_FAST_TRACE` (AO177: ~0.5 ms, maybe blocky reflections); `2`: neither preference, the driver's balance. A structure built either way is valid |
| `DILIH_COMPOSE_NAN` (picture options, below) | per two-plane compose (a root constant of the pass) |
| `DILIH_SMALL_WHEN_FULL` (`1`: 256 KiB, or KiB; off by default; `crates/dilih-gpu/src/resource/small.rs`; foxhound 2d7cd66) | once per texture the pass finds no room on the card for. On, such a texture gets a host copy of its small levels only and shows **blurred, as a temporary stand-in while the card is full**; with room again it grows back to the levels its views ask for (64 MB of layouts a pass), whatever the switch says then. Nothing is made small while the card has room, so normal play keeps full texture quality. At most 512 a pass, and none past 97 % of the card's budget (else it waits, as with the switch off) |
| `DILIH_TEXTURE_BURST` (`1`: 512 due slots, or a count; off by default; `residency.rs`; foxhound 1b2678b) | once per texture pass. While the queue has that many slots due, host-RAM pressure does not cut the pass's bytes (the 128 MiB a frame of a 32 GB PC, or the catch-up's three times that, stand); the staging guard and the critical 16 MiB still cut it |
| `DILIH_PRESSURE_RELATIVE` (`1`; off by default; `residency.rs`; foxhound 804431e) | at the once-a-second memory sample and per pass. Host memory pressure by the PC's own sizes: entered at max(3 GB, 8 % of the commit limit) of commit left or 6 % of RAM free, left at 1.5 times / 10 % (fixed: 3/4 GB in, 5/6 GB out, which our 32 GB PC is under most of a run), and under it the pass halves instead of 64 MiB |
| `DILIH_SMALL_PAST_CAP` (`1`; off by default; `residency.rs`, `draw.rs`; from Leila V2 `LEILA_SMALL_UPLOAD_KB` / `LEILA_SMALL_UPLOAD_ROOM_MB`) | once per texture pass. When host-RAM pressure cut the pass (64 MiB a frame, or half with `DILIH_PRESSURE_RELATIVE`), textures of at most 512 KiB still go once that is spent, up to 192 MiB more (never past the uncut budget); larger ones stay due for the next pass. Not under the critical 16 MiB clause or the staging guard, not for slots handed back by `DILIH_HEAP_TEXTURES_ASIDE`. Counted in the `texture budget switches` line (small textures past the cut, larger ones left) |
| `DILIH_FLIP_REQUEUE` (`1`; off by default; `crates/dilih-gpu/src/descriptor/host/flip_requeue.rs`; from Leila V2 `LEILA_FLIP_REQUEUE`) | per late flip (`DILIH_SHOW_AFTER`) that finds its texture's memory unmapped. On, the slot goes back in the texture queue, due now, instead of staying on the neutral texture until the title writes it again. Counted in the `slots shown after their texture's upload` line (`queued again`) |
| `DILIH_DUE_INDEX` (`1`, `verify`; off by default; `crates/dilih-gpu/src/descriptor/host/due_index.rs`; from Darner `DARNER_DUE_INDEX`) | once per texture pass, under the texture queue's lock. On, the queue's entries are also kept by (due frame, slot), so a pass taking the slots due walks only those due instead of all 25,000-33,000 (Darner, RTX 3060: the lock held taking the slots due 75 -> 41 ms median per 5 s, longest frame 640 -> 269 ms); the census's other counts are kept as entries change. The index is built from the queue under its lock by the first pass that finds the switch on (a few ms, once) and dropped by the first that finds it off; while it exists every change of an entry keeps it under the same lock, so both ways give the same slots and the served order (made from the write numbers) is the same. With it on the order is made after the lock is let go, as with `DILIH_QUEUE_MARKS=1`. `verify`: the index answers and the full walk is made and compared too. Line every 5 s once it was on in the run (`due index (DILIH_DUE_INDEX=...) per texture pass`): entries and due slots per pass, ms a pass by the index and by the full walk, and verify passes whose answers differed (must be 0) |
| `DILIH_LET_GO_ASIDE` (`1`; off by default; `crates/dilih-gpu/src/queue/behind.rs`; from Leila V2 `let_go`) | per submission unfolded in the submit line (`DILIH_ASYNC_SUBMIT`). On, its recordings are freed on a thread of their own, `dilih-let-go`, instead of under the line's lock (the line's `unfolding` ms) |
| `DILIH_WIDE_SPIN`, `DILIH_WIDE_SPIN_HELPERS`, `DILIH_WIDE_INLINE_US`, `DILIH_WIDE_MEASURE` | per call of the refresh helpers (`shadow::wide`), as it begins; a helper reads `DILIH_WIDE_SPIN` after each job (every job is still done once and waited for) |
| `DILIH_PLAY_WAIT_MS` (`<ms>`; unset: off), `DILIH_WAIT_ONCE` (`1`; off by default; `pipeline::playwait`) | per wait for a host pipeline being made, as it begins (each wait takes the budget it read; a pipeline marked as having outlasted a wait is skipped only while `DILIH_WAIT_ONCE` is on) |
| `DILIH_LOD_SCALE_LIVE` (`0.05..1.0`, `low`/`med`/`high` as `DILIH_LOD_SCALE`; unset: off; read with `DILIH_LIVE_FILE` or the variable set; `crates/dilih-hle/src/titlesettings.rs`) | on our own thread, every 250 ms: the title's world LOD scale and the LOD distance made of it (`clamp(v,0,1)*950+50` m, the two globals ApplySettings writes) are held at the value (written again if the title puts its own back), and the title's come back when unset; a line on each change and `lod scale live: in effect` once a second while set (target `dilih_gpu::host`). With `DILIH_TITLE_SETTING`'s hooks the struct's `<lodScale>` is written too and ApplySettings called again. Not checked yet whether the title reads the globals each frame: compare draws across arms |
| `DILIH_TITLE_SETTING` (`<key>=<value>[,<key>=<value>...]`, no spaces; off by default; needs it or `DILIH_TITLE_SETTINGS_DUMP=1` set at the start, which hooks the title's `CSettingsManager::ApplySettings`; `crates/dilih-hle/src/titlesettings.rs`) | on our own thread, within 250 ms of the change. Writes the title's own graphics settings struct and calls ApplySettings again with the title's last arguments (`DILIH_TITLE_SETTING_REAPPLY=0`: written only, the title's next call takes them); values are written again at each of the title's own calls; a key no longer named gets the title's value back; one log line per value changed (target `dilih_gpu::host`, which runs keep). `lod_scale` also writes the two globals ApplySettings makes of it (the raw scale and the LOD distance `clamp(v,0,1)*950+50` m), so `TITLE_SETTING=lod_scale=0.65` lines in `live.txt` A/B the world LOD scale inside one run (the startup `DILIH_LOD_SCALE` stays as it was). A key is a member's name (`lod_scale`, `small_cull_threshold`, `vehicle_lod_bias`, and the names the dump finds; case and `_` ignored) or `+0x<offset>`; a value with a `.` is a float, else an integer, written as the field's low byte unless it is a 4-aligned u32 holding 256 or more (`:b`, `:i`, `:f` after the key say the width). `DILIH_TITLE_SETTINGS_DUMP=1` logs once the struct is known: its address, the members of the title's parser description of it if found (name or `#hash`, offset, value, 8 raw type bytes) and its first 0x400 bytes. No preset: texture settings (texture LOD scale, streaming budget) are never lowered unless named; frame generation is not among them |

Every other switch is read once. The harness side (`ab_live.sh`, `abstat.py`) cycles the settings every
25 s for some rounds while the character walks and pans, and pairs each round's stretches.

### Ray tracing names

What was called "RT v2" (or "hardware RT") is now **native ray tracing**, DILIH's main ray tracing:
`DILIH_RT_NATIVE=1`. Its earlier names `DILIH_RT_V2=1` and `DILIH_HW_RT=1` still work, with the same effect,
and share its translated shaders. The older path that decodes the title's console structures
(`DILIH_DXR_SPLICE`, `DILIH_DXR_STREAM`, `DILIH_DXR_DECODE`, `DILIH_RT_INJECT`, ...), once called "native DXR"
or "RTX On", is now **legacy DXR**; it is no longer a choice in the launcher, the F1 menu, the start command or
a tester package (a saved `raytracing=legacy` is read as on). In the launcher, Ray tracing "RTX On" is native ray
tracing; on a card without DirectX Raytracing 1.1 it is the title's own ray casting.

### Ray tracing light (off unless set, except where noted)

| Variable | What it does |
|---|---|
| `DILIH_AMBIENT_RT=<least>,<most>` | With native ray tracing: the lighting estimate keeps running and the title's traced indirect (diffuse) light is held between `least` and `most` times it (e.g. `0.7,1.5`; `most` left out: 4), so rooms stop flickering or going black where the ray-tracing structures are partly wrong. Reflections and fog stay the title's. The estimate's share is `DILIH_AMBIENT` (0.8 when unset; off or `constant:` turns the band off). Wins over `DILIH_RT_DARK_LIFT` when both are set. |
| `DILIH_AMBIENT_RT_SPECULAR=1` | Off, not tried in a run. With native ray tracing and `DILIH_AMBIENT_SPECULAR=<share>[,<sky>]`: reflection rays that hit nothing take the lighting estimate in place of the sky. Can dull reflections that are right. |
| `DILIH_HW_RT_MIN_T=1` | Off, not tried in a run. With native ray tracing: a running minimum of hit distances counts only in front of the final hit. |
| `DILIH_HW_RT_TMIN_BIAS=<relative>[,<metres>]` | On by default since 2026-12-03: `1e-6,0.002` against shadow acne; `=0` (or `off`) off. With native ray tracing: rays start at least `relative` x the origin's largest coordinate + `metres` away. Part of the translation: changing it retranslates shaders. |
| `DILIH_HW_RT_POINTER_TLAS_SKIP` | On, live (after jaxe; `=0` turns it off; AO148: never fired in the house, picture clean). With native ray tracing: a top level whose instances the title gives as an array of pointers is not built (its address keeps the top level it had, or every ray misses). Without it the instance remap reads the pointers as 64-byte instances: garbage transforms. The `native RT checks` line every 5 s counts such builds, on or off. |
| `DILIH_HW_RT_AABB_STRIDE` | On, live (after jaxe; `=0` turns it off; AO148: never fired in the house, picture clean). With native ray tracing: a box (procedural) geometry goes to DXR only with a stride DXR takes (0 = packed boxes, given as 24, or a multiple of 8 of at least 24), and the title memory asked for it ends with the last box. Off: a stride under 24 (0 too) is given inactive and any other taken as it is. Counted in `native RT checks`. |
| `DILIH_HW_RT_COPY_MODES=1` | Off, live (after jaxe). With native ray tracing: a structure copy of a mode other than clone and compact (visualization decode, serialize, deserialize) is not done. Off: every mode shares the source's structure with the destination (which carries a serialize then deserialize through). Counted in `native RT checks`. |
| `DILIH_HW_RT_PAIRED_SKIP=1` | Off. With native ray tracing: a program translated in the paired form (a console wave64 program on 32-lane host waves, two console lanes a thread) lifts none of its walks to `RayQuery`, whose result would fill only the lower lane; such a program keeps the software walk. Part of the translation (the shader cache keys it). The ray query line of the program says `paired form`. |
| `DILIH_HW_RT_REFIT=1` | Off, not tried in a run (`crates/dilih-gpu/src/hwrt/refit.rs`; ported from larp, see `CREDITS.md`). With native ray tracing: a title BLAS update is a DXR update in place (source = destination, update scratch from our own prebuild) in place of a whole build, when the structure at its address is ours, built with `ALLOW_UPDATE`, held under no other address, with the same flags and geometry layout, positions not decoded on the CPU, and its last build in a list already sent; else it is built whole as before. The first update of a structure is built whole and at most 16 follow in a row (`DILIH_HW_RT_REFIT_MAX=n`; `=0` off). A structure that may be updated gets positions not finite or past 1e5 at the object's origin, not NaN (an update may not change which triangles are active: why the refits of RV1b, LV1, HW8 and HW9 broke the picture). No card memory more. The line `native RT in-place updates` every 5 s counts updates in place and requests built whole by why. Look for: spikes or slivers on moving characters and vehicles in shadows and reflections, swimming shadows, blocky glass, a drained sea. Not with `DILIH_HW_RT_SAFE_REFIT` (its own refits). |
| `DILIH_PACKED_STORE=0` | On by default since 2026-12-04; `=0` off (as before). A typed image or buffer store of words that integer or bit-field instructions made (packed light, masks, indices, `0xFFFFFFFF` markers) is an integer store that keeps the words' bits, as the console's does. Before, every such store was a float store, and on NVIDIA a word whose bits read as a NaN (bright packed R9G9B9E5 light among them) was written as 0: black probe light with native ray tracing. Part of the translation: changing it retranslates shaders. From Tidewalk. |
| `DILIH_EXACT64_GLASS=0` | On by default with native ray tracing since 2026-12-04; `=0` off (as before). `CS_TemporalResolve1_Alpha` (34992f2b65a789a5) joins the two programs `DILIH_EXACT64` folds exactly by default; without it glass and window reflections vanish with ray tracing on. Only when `DILIH_EXACT64` is unset or empty. Part of the translation: changing it retranslates shaders. From Darner (ca229e8, PR #71). |
| `DILIH_SHADOW_RAYS_BLOCKED=1` | Off, not tried in a run. With ray tracing off (no structures built): the title's shadow programs (`CS_RaytraceShadows*`) find every ray blocked instead of missed, as built structures would in the shade. Off, each of their rays counts as lit: a grid of white dots on shaded walls indoors. Part of the translation: changing it retranslates shaders. From Darner, foxhound (a71fc8e) and VIctory-NVIDIA (8e53c2c5). |
| `DILIH_LEGACY_FINITE=<bits>` | Off (`0`) by default since 2026-12-04; was every bit (31). The values the console's legacy product (`v_mul_legacy_f32`) takes as finite without a proof: 1 constant buffer reads, 2 texture reads, 4 buffer reads, 8 arithmetic of them, 16 a loop's join; `on` every bit. Acts only where the host's zero sign is not kept (AMD RDNA hosts, `DILIH_HOST_FLOAT` without its zero-sign bit) and with `DILIH_ZERO_UNSEEN`. Darner saw dark speckled road blotches with every bit, gone with none (a3ac0c7). Part of the translation. |
| `DILIH_PLANE_TWIN_BARRIER=1` | Off, not tried in a run; read at start. The title's unordered access barrier on a depth texture with a stencil plane is also put on its depth plane's twin, which shaders write too (the tiled lighting's material classes): against dark blocky patches on walls. Not part of the translation. From Tidewalk (`plane_twin_barrier`; its tracer saw the patch in 2 launches of 5 before, 0 of 25 after). |
| `DILIH_NAN_METER_HUGE=<threshold>` | Off. With `DILIH_NAN_METER=1` in a diagnostics build: the log names the programs that write finite values past the threshold. Stores whose values no float operation made directly are not counted. |
| `DILIH_HDR_MAX_OF=<name or hash>[:<max>],...` | Off, not tried in a run. Holds the named programs' colour exports and float-made image stores to `max` (4096). |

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
| `DILIH_COMPOSE_NAN` | On, live (after jaxe; `=0` turns it off; AO148: never fired in the house, picture clean). Where two planes are composed (Series S profile), the clamps of the compose (and of its CAS) keep a NaN or an infinity from coming out black: a NaN or +infinity becomes 1, -infinity 0 (`saturate` makes a NaN 0: black specks, a black sun where the upscaler or frame generation hands one over). A line every 5 s counts the composes with and without it. | none |
| `DILIH_AMBIENT_OCCLUSION=<strength>[,<metres>]` | Without ray tracing (the lighting stand-in, `DILIH_AMBIENT`): what stands around a point, out to `metres` (2), shades it, and its light comes from the open side, e.g. `0.6`. The stand-in's light otherwise has no shape but the creases'. | 0.4 to 0.8 ms |
| `DILIH_AMBIENT_STEADY=<share>` | Without ray tracing: each cell of the stand-in keeps that share of its light from frame to frame (e.g. `0.75`), so a lamp or a glint crossing the picture no longer switches a room's light. | none |
| `DILIH_RT_REFLECT_FILTER=<strength>[,<spark>]` | With native ray tracing: the reflections the card traces (half the picture's size, from the title's low-detail world) are evened out right after the title's miss program: a lone spark is held to `spark` (2) times its brightest neighbour, and texels of one surface are blended where they are about as bright, so edges in what is reflected stay. Before the title's own filtering over time. Experimental: its line in the log says whether the title lights the rays' hits before the miss program (then all of it is smoothed) or after (then only the sky of the rays that missed). | 0.15 ms |
| `DILIH_SHADER_REPLACE=<folder>` | Our own compiled shaders in place of the translator's code for chosen programs, by hash (larp's mechanism, by CNF; `shaders/replace/README.md`). On by default when `shader-replace` is beside `dilih.exe` (the build compiles `shaders/replace/` there); `=0` turns it off, a folder name uses that one. The translation still runs and its binding interface is kept: a replacement that binds anything the translation does not, carries a root signature, or was written for another heap size is refused with a line (`shader replacement refused`, the interface printed) and the translation runs; each program replaced says `shader replaced` once. Two passes so far: the cascade shadows (191ecaed66eea3b1) and the final composite (7c649c422f6208e4), rebound from larp's interface; not yet checked in a run. | Per replaced program; not measured |

## Launcher

A settings window that starts the game:

```powershell
cargo build --release -p dilih
powershell -ExecutionPolicy Bypass -File .\scriptsuild-launcher.ps1   # -> target
elease\DILIH-Launcher.exe
```

It starts the title with this repository's launcher settings (`scripts\dilih.ps1 -PrintEnv`) plus its own
choices (resolution and console profile, 1440p on the Series X profile by default, DLSS, frame generation, texture detail, water, dark areas, frame rate,
profile), prepares the shaders and pipelines behind a loading screen before every start, and keeps its settings
in `%LOCALAPPDATA%\dilih`. See `launcher\README.txt`. The picture options above have a window of their own
there (the "Picture and mouse" button of the settings): Window (fullscreen borderless by default, so the
picture is shown at the monitor's size pixel for pixel; "With a caption" stays a choice), Sharpening, Texture
filtering, Texture detail, Shade (RTX Off) and Reflections (RTX On), all off until chosen, then Mouse sensitivity (1 to 10, 5 the default:
`DILIH_MOUSE_LOOK`, see above) and Invert mouse Y (`DILIH_MOUSE_INVERT_Y=1`).

A tester package (#70; see `TESTERS.md`), in one command from the checked-out commit:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\package-testers.ps1   # -> target\testers\DILIH-testers-<branch>-<commit>.zip
```

It builds `dilih.exe` (release, `--locked`, without this PC's paths) and the launcher, and zips them with
`scripts\dilih.ps1`, `README.txt`, `README.md`, `CREDITS.md`, `LICENSE`, `TESTERS.md`, a `BUILD.txt` (branch,
commit) and a `package.ini` the launcher applies once (Ray tracing RTX On = native ray tracing, Log full, no
`DILIH_LOW_VRAM` left in Further switches, so the low-VRAM profile is `auto`). No game files and no NVIDIA
DLLs: it refuses to zip anything else. `-Exe <path>` packages an already built `dilih.exe`; `-RayTracing
off` another default; `-AllowDirty` uncommitted changes. Not while the game or another build runs.

## F1 menu

While the game runs, **F1** (or **View and Menu held for a second** on a pad) opens DILIH's settings menu
over the picture; F1 again, Esc or B closes it. Up/Down (D-pad) pick a line, Left/Right change it, Enter or
A applies the changes made (closing without Enter drops them); LB/RB, Q/E or Page Up/Down turn the page.
While it is open the game gets no keys, no pad buttons and a still mouse (and after it closed, nothing until
those keys are let go); F1 never reaches the game.

| Page | Lines |
|---|---|
| PICTURE | Ray tracing (Off, Native DXR; **needs restart**: it changes how the shaders are translated), DLSS (Off to Performance), Ray reconstruction, Frame generation (DLSS 2x/3x/4x, FSR 3, Lossless Scaling), Sharpening (`DILIH_SHARPEN`: off, CAS or NIS at three strengths; **live**, on one-plane presents, Series X, and on Series S's two planes), Anisotropic filter (`DILIH_ANISO`), Texture LOD bias (`DILIH_LOD_BIAS`), Window (`DILIH_DISPLAY`: fullscreen borderless, the default with nothing saved, or with a caption), LOD scale (`DILIH_LOD_SCALE`) |
| PERFORMANCE | FPS overlay (**live**; frames a second, ms a frame, the CPU's ms preparing submissions and waiting for the GPU, in the top left corner), Stats panel (F3) (**live**; `DILIH_PANEL`, see below), Low-VRAM profile (`DILIH_LOW_VRAM`: auto, off, on, tight), Motion blur (`DILIH_MOTION_BLUR`) |
| CONTROLS | Mouse sensitivity (**live**; `DILIH_MOUSE_LOOK`: steps 1 to 10, 5 = 0.075 the default; mouse look stays on at every step), Invert mouse Y (**live**; `DILIH_MOUSE_INVERT_Y`) |
| INFO | DILIH version and commit, the GPU and its driver, VRAM in use against the budget (and the PC memory shared with the card), native-RT structures, the low-VRAM tier, the process's RAM commit, what this run uses |
| TOOLS | Open the logs folder (the launcher's `%LOCALAPPDATA%\dilih\logs`, or the repository's `runs`, whichever has the newest log), open the cache folder, write a **report bundle**: `dilih-report-<date>-<time>.zip` on the Desktop with the newest log (its last 256 MB), `launcher.ini` and a summary (the INFO page, the settings saved and running, every `DILIH_` switch) |

Every change applied is written to `%LOCALAPPDATA%\dilih\launcher.ini` at once: the launcher's own keys
(`raytracing`, `dlss`, `rr`, `framegen`, `sharpen`, `aniso`, `lodbias`, `screen`, `mouse_sens` and `mouse_invert`, which it turns into
`DILIH_MOUSE_LOOK=<step>` and `DILIH_MOUSE_INVERT_Y=1`, and `overlay`, which it turns into `DILIH_OVERLAY=1`; FSR 3 or Lossless
Scaling sets DLSS Quality or DLAA to Balanced, as in the launcher) or a line of its
Further switches (`extra`: `DILIH_LOD_SCALE`, `DILIH_LOW_VRAM`, `DILIH_MOTION_BLUR`, `DILIH_PANEL`, and for sharpening
`DILIH_SHARPEN=nis:...` or, with Off, `DILIH_CAS=0`; the default choice removes the line). A line there that
would override a picture setting chosen in the menu is taken out. So the launcher shows the change and the next start uses it. Lines marked
**next start** are read once when the game starts; the start script (`scripts\dilih.ps1`) does not read
`launcher.ini`, so with it the menu's next-start choices apply only through the launcher. The menu costs
nothing while it and the overlay are hidden; shown, it is one small blended draw onto the swap chain's
buffer after the game's frame (a built-in 5x7 dot font, scaled 1x at 720p to 4x at 2160p). Saved frames and frame
captures of the diagnostics build are read before it is drawn, so they never show it.

### F3 stats panel

**F3** shows or hides the stats panel, in every build (also STATS PANEL on the menu's PERFORMANCE page, which
saves it as `DILIH_PANEL=1` for the next start; `DILIH_PANEL=1` shows it from the start). F3 never reaches the
game, and works with the menu open or closed. In the top left corner (under the FPS overlay when that is on):

| Line | What it shows (and where the number comes from) |
|---|---|
| FPS, FRAME | frames presented a second and ms a frame (the frame-rate line, once a second) |
| SHOWN, DLSS FG / FSR 3 FG | frames shown a second with frame generation, and frames shown a present (Streamline's line); FRAME GENERATION OFF without it |
| 1% LOW, P99, WORST | the slowest hundredth of the last minute's frames as fps; 99th percentile and worst frame of the last 5 s, ms (the smoothness line) |
| DRAWS, DROPPED | draws a frame, and draws dropped without a host pipeline (amber when any) |
| GPU BUSY, GPU WAIT | the card's share of the frame with work of ours queued; ms a frame the submitting thread waited for it (the card's clock) |
| SUBMIT BUSY, PREPARING | the submitting thread's share of the wall clock at work (preparing, copying back; not its waits); ms a frame preparing submissions |
| CPU TITLE, OURS | ms of processor time a frame of the title's threads and of ours (the thread line, `DILIH_THREAD_CPU`, every 5 s) |
| COPIES | MB of title memory copied for submissions a frame, and the ms they took |
| RAM FREE, OURS | the PC's free memory (amber under 2 GB) and our commit |
| VRAM | the card's memory in use against the budget Windows gives (amber at 100 %) |
| GOVERNOR | the card-memory governor's line and whether it releases (`DILIH_VRAM_GOVERNOR`) |
| LIMIT | what holds the frame rate (from Darner's advisor): N BUILDS (host pipelines still being made), THE CARD (busy 85 % of the frame, or waited on while busy half of it), else THE CPU |
| WARN / RAM | the most pressing memory warning: COMMIT LOW (under 2 GB left), SHARED MEMORY (90 % of Windows' budget for memory shared with the card), else desktop RAM under its sticks' speed (`DILIH_RAM_CHECK`); NO MEMORY WARNINGS otherwise |

A dash is a number not given yet (the 5-second lines' first). The panel computes nothing of its own: the log's
lines note their figures as they make them (a lock a second each, panel shown or not), and its picture is painted
again from them at most twice a second; hidden, it adds nothing to a frame. Shown, it is one more small blended
draw, like the overlay. It replaces the diagnostics build's earlier white-on-black panel, which F3 also toggled.

## DLSS and frame generation (off by default)

Nothing changes unless one of these is set:

| Switch | What it does |
|---|---|
| `DILIH_DLSS=1` | NVIDIA DLSS Super Resolution in place of the title's FidelityFX upscaling (the title is patched onto its FidelityFX path; DLSS records the upscale at the same place in its command list). |
| `DILIH_DLSS_MODE` | `dlaa`, `quality`, `balanced`, `performance`, `ultraperformance`: the scene's size. `dlaa`: the scene at full size, anti-aliased by DLSS in place of the title's own pass. |
| `DILIH_DLSS_PRESET` | `default`, `e`, `f`, `j`, `k`, `l`, `m`: the Super Resolution model (NVIDIA's preset letters). |
| `DILIH_DLSS_RR=1` | NVIDIA DLSS Ray Reconstruction (RTX) in place of Super Resolution. Needs `DILIH_DLSS=1` and ray tracing (`DILIH_RT_NATIVE=1` or `DILIH_DXR=1`; the start command's `-RayReconstruction` sets it with DLSS), and `sl.dlss_d.dll` and `nvngx_dlssd.dll` in the Streamline folder (both are in the SDK's `bin\x64`). Its guides (diffuse and specular albedo, normals, roughness) come from the title's G-buffer; the title's own denoisers still run. Experimental: falls back to Super Resolution, with a line in the log, when anything is missing. |
| `DILIH_DLSS_RR_PRESET` | `default`, `d`, `e`, `f`: the ray reconstruction model. |
| `DILIH_RR_SKIP_DENOISE` | Off unless set; live. While DLSS Ray Reconstruction does the upscaling, the title's own ray-tracing denoiser passes are left out so ray reconstruction gets the noisier signal and the card skips their time: `all`, or a list of groups (`reflect`: `CS_SpatialFilter_Std`, `CS_SpatialFilterAlpha`, `CS_VarianceFilterAlpha`, `CS_TemporalResolve2_Opaque`, `CS_TemporalResolve1_Alpha`, `CS_TemporalResolve2_Water`; `shadow`: `CS_DenoiseShadowMaskLDSPacked`; `gi`: the screen probes' and irradiance cache's spatial and temporal filters; `history`: `CS_Disocclusion`, `CS_UpdateHistory`), pass names or shader hashes. Experimental: a pass left out writes nothing, so its output keeps its last contents (nothing is copied forward); check the screenshots. Asked for without ray reconstruction running, the log says so once and everything runs. Frame line: `rr skip denoise (DILIH_RR_SKIP_DENOISE): ... left out per frame`, with each pass's card time from `DILIH_PSO_PROF` when it last ran. |
| `DILIH_DLSS_RR_GBUFFER` | Which G-buffer target holds which guide and how. Default `albedo=0,specular=2/sqrt,normals=1/oct24,roughness=1r/smooth`, the title's layout as read from its G-buffer shaders and pipelines (targets RGBA8 sRGB, RGBA8, RGBA8, RGBA8, RG16F motion vectors, RGBA8): diffuse albedo in target 0; smoothness in target 1's red and a 24-bit octahedral normal in its green, blue and alpha; specular F0 in target 2 as `sqrt(1 - sqrt(1 - F0))`. A small compute pass decodes normals, roughness and specular albedo before ray reconstruction. Slots are 0 to 3 and 5; codes: normals `oct24`, `unorm`, `raw`; specular `sqrt`, `raw`; roughness `<slot>[r\|g\|b\|a]` or `a` (the normals' alpha), `/smooth` for `1 - x`. Read from code, not yet checked in a frame. |
| `DILIH_RAY_TILE_SORT` | The title's sort of its fog and cloud tiles (`CS_SortRayTiles`), which only sets the order they are marched in. On cards whose waves have 32 lanes (NVIDIA) the translated sort loses tiles at some list lengths, which short lists (DLSS) meet often: sky-coloured rectangles of the shot before stay on walls, heads and trees. Unset: left out where DLSS does the upscaling, run otherwise; `0`: always left out; `1`: always run. The log says once which, then `ray tiles (DILIH_RAY_TILE_SORT): sorts ... left out per frame: N`. With `DILIH_BARRIER_LOOPS` (on) the translated sort keeps every tile on the card; `1` runs it again (not yet tested in the game). |
| `DILIH_DLSS_CAMERA=1` | The title's own camera for DLSS (Super Resolution, Ray Reconstruction, Frame Generation), off by default, live: at each upscaling the matrices of this frame and the last one are read from the title's 480-byte view constants (the buffer whose projection has the upscaling's jitter and shape) and given to Streamline without jitter, with the history reset at a camera cut. Where they are not found the placeholders are given, as without the switch. Every 5 s the log says `DLSS camera: the title's own found at X % of N upscalings ...`: resets, and by how many pixels `clipToPrevClip` differs from the camera of the frame before. Not tested in the game yet. |
| `DILIH_EXPOSURE_BIAS=<stops>`, `DILIH_HIGHLIGHT_ROLLOFF=<knee>[,<white>]` | Off by default, live; `streamline/highlights.rs`. Overexposed highlights (white clothes, sunlit wood, windows seen from inside going flat white): the title is told the display is SDR and tone-maps to 8 bits itself (our present only copies), with an automatic exposure that opens up where shade and rooms are dark, so bright surfaces run off the top of its curve. With DLSS (`DILIH_DLSS=1`, Super Resolution or Ray Reconstruction) a pass of ours after DLSS changes the linear HDR colour the title's post-processing reads: `DILIH_EXPOSURE_BIAS` scales it by `2^stops` (-4 to 4; if the picture fades back within seconds, the title measures its exposure from this colour); `DILIH_HIGHLIGHT_ROLLOFF` bends luminance above `knee` times the picture's mean (geometric, the frame before) so that it never passes `white` times it (`4 * knee` if left out), hue kept, nothing below the knee changed. Pick by eye in a walk, e.g. `HIGHLIGHT_ROLLOFF=3,10`, `=2,6`, `=4,16`, `EXPOSURE_BIAS=-0.5`. A line in the log on each change (`highlights pass: ...`). Not tested in the game yet. |
| `DILIH_MOTION_PROBE=1` | The motion check reads back the motion vectors DLSS is given, off by default (two barriers and 64 one-texel copies a frame): an 8x8 grid of them after each DLSS upscaling. The check's line (always, every 5 s, log target `dilih_gpu::motionline`, `motion check, ...`) says per frame the native RT structures in use the title updates or builds again (skinned and deforming meshes): how many were built in their own frame, how many waited for a later one with their instances masked, the updates late; the top levels built and how many sampled instance transforms changed; the upscalings asked, recorded, refused with no motion vectors or otherwise, failed. With the switch it adds how many texels move (over 1/20 of a render pixel) while the title's camera moves (`DILIH_DLSS_CAMERA=1`), stands still, or is not known. |
| `DILIH_RR_CAMERA_LOG=1` | Diagnostics for ray reconstruction, off by default: about three times a second, at its evaluation, logs the title's constant buffers that hold what can be a world-to-clip matrix (where bound, the values, c13 and c22 to c25, the same from the frame before, the jitter, how far the view turned). Changes nothing on screen; costs time on the frames it looks at, so no fps from such a run. |
| `DILIH_FRAMEGEN=1` | DLSS Frame Generation (RTX 40 or later) through Streamline's swap chain. Needs `DILIH_ASYNC_SUBMIT=1` (the start command sets it) or `DILIH_THIN=1`. |
| `DILIH_FRAMEGEN_FRAMES` | Frames shown for each rendered one: `2` (default), `3` or `4` (DLSS Multi Frame Generation, RTX 50). The start command's `-FrameGen -FrameGenFrames 4` sets it with DLSS. Needs hardware-accelerated GPU scheduling and the game's window in front (no generated frame is shown for a window without focus). Every 5 s the log says `frame generation: base fps X, presented fps Y, generated per present Z (...), fed by U, status ...`, U the upscaler whose depth, motion vectors and camera it reads: frame generation works with DLSS Super Resolution and with Ray Reconstruction (`DILIH_DLSS_RR=1`; AO241: 1.00 generated per present with the window in front). In a menu or a pause no upscaling runs and frame generation is off (`presents with it on 0`): judge it from in-game stretches with the window in front. |
| `DILIH_FRAMEGEN_SLEEP=0` / `DILIH_FRAMEGEN_TEARING=0` | Frame generation without Reflex's sleep at each frame's start / with its swap chain not allowing tearing (both on by default). |
| `DILIH_REFLEX=1` / `=2` | NVIDIA Reflex without frame generation (off unless set), through the driver's NvAPI: `1` low latency (the driver's sleep before the title's frame begins, so its simulation starts as late as the card allows, and latency markers by the frame: the simulation at the frame's begin, its end and the render submission at the title's first submission, the submission's end at its present, and our present call), `2` the same with boost (the card's clocks kept up while it waits for the CPU). With frame generation on, Streamline's Reflex runs as before and takes the mode (`2`: boost). No NVIDIA card, or NvAPI refusing our device: a line in the log and nothing changes. Line every 5 s: `Reflex (DILIH_REFLEX=..., NvAPI): the driver's sleep X ms a frame`. Not tried in the game yet. |
| `DILIH_REFLEX_LIMIT_US=N` | With `DILIH_REFLEX` (or frame generation's Reflex): the driver's frame limit, N microseconds between frames at least (`33333`: 30 a second); 0 or unset: none. |
| `DILIH_FRAME_RATE=30\|40\|60` | The title's frame rate (unset: its own 30): our frame clock ticks at that interval and the title is given that rate in place of its setting, so its own limiter and its game clock's shortest step (1/rate) follow, as `DILIH_FRAME_INTERVAL_MS=33.333\|25\|16.667` does (the same code; this switch wins over that one, which the launcher sets; `DILIH_UNCAP=1` still wins over both). Other values: a warning, and the interval as without it. |
| `DILIH_FSR_FRAMEGEN=1` | AMD FSR 3 frame generation (any card); needs AMD's FidelityFX DLLs in a `fidelityfx` folder beside `dilih.exe`. |
| `DILIH_NATIVE_1440P=1` | A native 2560x1440 output: on Series X instead of 4K; on Series S (`--console series-s`) instead of 1080p. On Series S the 1440p output goes into the title's own settings (its HUD keeps the 3840x2160 layout it has there, scaled onto 1440p), its output reservation grows from 82 to 94 MiB, and with DLSS or FSR the scene is that mode's share of 2560x1440 (Quality: 1706x960). Before this, Series S with this switch stopped at the title's own assert (`0x80000003` at image `+0x247AF2D`) about 2 s in. |
| `DILIH_NATIVE_1440P=1` | A native 2560x1440 output, the default of the launcher and of the start command on the Series X profile (`-TitleOutput` and the launcher's "Title's own output" leave it out; not recommended). On Series S (`--console series-s`) instead of 1080p, with the title's output reservation grown from 82 to 94 MiB; that stops the title about 2 s in for now, so the launcher and the start command leave Series S at its own output until the fix lands. |
| `DILIH_NATIVE_1440P=1` | A native 2560x1440 output: on Series X instead of 4K; on Series S (`--console series-s`) instead of 1080p. On Series S the 1440p output goes into the title's own settings (its HUD keeps the 3840x2160 layout it has there, scaled onto 1440p), its output reservation grows from 82 to 94 MiB, its render-target pool takes the Series X size (1277 to 2199 MiB: about 0.9 GB more memory), and with DLSS or FSR the scene is that mode's share of 2560x1440 (Quality: 1706x960). Before this, Series S with this switch stopped at the title's own assert (`0x80000003` at image `+0x247AF2D` about 2 s in, then at `+0x2219650`, the render-target pool out of room, while the world loaded). |
| `DILIH_NATIVE_1440P=1` | A native 2560x1440 output: on Series X instead of 4K; on Series S (`--console series-s`) instead of 1080p. On Series S the 1440p output goes into the title's own settings (its HUD keeps the 3840x2160 layout it has there, scaled onto 1440p), its output reservation grows from 82 to 94 MiB, its render-target pool and page budget take the Series X sizes (1277 to 2199 MiB and 297 to 710 MiB: about 1.3 GB more memory), and with DLSS or FSR the scene is that mode's share of 2560x1440 (Quality: 1706x960). Before this, Series S with this switch stopped at the title's own assert (`0x80000003` at image `+0x247AF2D` about 2 s in, then at `+0x2219650`, the render-target pool out of room, while the world loaded, and at `+0x2473E88`, over the page budget, 4 s after the first present). |
| `DILIH_STREAMLINE_DIR` | The folder with `sl.interposer.dll`. NVIDIA's Streamline SDK is not shipped (its licence): download `streamline-sdk-v2.14.16.zip` from <https://github.com/NVIDIA-RTX/Streamline/releases>, or run `powershell -ExecutionPolicy Bypass -File .\scripts\get-nvidia-dlss.ps1`, which downloads that release from NVIDIA's GitHub, checks the archive's SHA-256 against the digest GitHub publishes, keeps only what DILIH loads (`sl.interposer.dll`, `sl.common.dll`, `sl.dlss.dll`, `sl.dlss_g.dll`, `sl.dlss_d.dll`, `sl.reflex.dll`, `sl.pcl.dll`, `nvngx_dlss.dll`, `nvngx_dlssg.dll`, `nvngx_dlssd.dll`) with NVIDIA's licence texts in `%LOCALAPPDATA%\dilih\streamline\v2.14.16`, checks each file's size and NVIDIA signature, writes their SHA-256 to `SHA256SUMS.txt` there and prints how to set this switch. `-DryRun` prints the URL and the folder only; `-Verify` checks a fetched folder again; `-To <folder>` another folder (never inside the repository). |

Anything missing (the folder, a signature, the feature on this card) leaves the title's own upscaling and the
plain present in place, with a warning in the log. Do not combine with outside tools that hook DLSS or the
swap chain (OptiScaler, a Streamline DLL in the game folder).

## Card memory and driver compiles

- Texture detail: without `DILIH_TEXTURE_MIP_DROP` (the start command no longer sets it unless `-MipDrop` is
  given) host copies keep every level on cards with 12 GB or more and leave the top level of textures of
  1024 texels and more out on smaller cards. `DILIH_TEXTURE_MIP_DROP=0..3` overrides it.
- Small textures (`DILIH_POOL_SMALL=auto|0|1|mixed`, from Darner's PR #151): textures whose most detailed level
  is 64 KiB or less lie in the texture blocks at 4 KiB steps instead of 64 KiB steps. `auto` (the default): on
  a discrete NVIDIA card at 4 KiB steps in blocks of their own, where no texture at 64 KiB steps lies; other
  cards at 64 KiB steps (not yet tested there: an AMD fork's two device losses faulted in such a texture).
  `1`: 4 KiB steps in blocks of their own on any card; `0`: 64 KiB steps everywhere; `mixed`: 4 KiB steps in
  any block, as every build before this switch. Darner measured on an RTX 5070 Ti at its VRAM limit 1.5 GB
  less on the card than with 64 KiB steps, the same fps, p99 frame 371 -> 280 ms; mixed with others in one
  block (VIctory-SandBar, RTX 4070 Ti SUPER) the prologue house's walls came out black. Read at the start.
  The 5 s housekeeping line ends with "small textures at 4 KiB steps N (MB, at least MB saved against 64 KiB
  steps), blocks of their own N"; the start says the mode once.
- New texture and staging blocks with the pool's lock let go (`DILIH_POOL_GROW_UNLOCKED=1`, off by default,
  read at the start; `crates/dilih-gpu/src/pool/grow.rs`; from OP-lite, after mandy's ProjectLeonida
  `LEONIDA_POOL_GROW_UNLOCKED`): making a block (`CreateHeap` or a 64 MiB upload buffer, `MakeResident`, the
  wait for its mapping) took up to 270 ms there, and every texture made or let go meanwhile waited on the
  pool's lock. On, the pool decides as before, the block is made outside the lock (one at a time for want of
  room; others wanting one wait for it) and added after. Gain: no texture or staging piece stalls behind a
  block being made (pan stutter as the camera turns). Risk: a block made ahead of need can come a moment
  later. The housekeeping line ends with "blocks made with the pool's lock let go (...) since the start: N,
  ms making them, waits for another thread's block".
- The card-memory governor (`DILIH_VRAM_GOVERNOR=1`, off until measured): the card's line is the live budget
  the system gives (read once a second) less `DILIH_VRAM_KEEP_FREE_MB` (512), and at most 80 % of the budget
  with frame generation (`DILIH_VRAM_CEILING_PERCENT` sets that share for every run). New texture blocks and
  page heaps are made on the card only under the line; a texture that fits no hole then is made whole in the
  PC's memory ("parked", never made smaller; at most `DILIH_VRAM_PARK_MAX_MB`, 4096, and never past the PC's
  free memory and commit floors). While the card is over the line, title slots a draw's table showed but has
  not for `DILIH_SLOT_RELEASE_FRAMES` (900) frames are released and the idle copies only they showed let go;
  slots only shaders pick by index are never released. Its line in the log (`dilih_gpu::governor`, every
  10 s): budget, in use, line, parked textures and MB, released slots.
- Kept card copies (`DILIH_KEEP_CARD_COPIES=<MiB cap>`, e.g. `1024`; off unless set; ported from larp):
  a host copy of a texture the title fills, of 1 MiB or more, made while the card's use with it stays under
  4/5 of the budget and within the cap, is kept for its texture's life: the idle sweep, the room rule and the
  governor's release pass it over, so room is made from the copies not kept (less remaking and re-uploading
  of the same copies). The title's release, free or unmapping still ends it. Card copies of title buffers
  already live as long as their buffer. Lines: "kept card copies (DILIH_KEEP_CARD_COPIES): N kept, MB of MB"
  at 1, 2, 4, ... kept, and once "cap reached". Read at the start.
- Alias pool reserved (`DILIH_ALIAS_POOL_RESERVE=count|1`, off unless set; ported from larp): the title's
  alias pool (0x2C60 physical pages, 710 MiB, for render targets and buffers aliased by render step) is never
  committed. `count` first: the pool is committed as before, its views are mapped guarded, and the first
  access to each 4 KiB page of a view (before the watch's own guard of its block takes the place of ours) is counted ("alias pool (DILIH_ALIAS_POOL_RESERVE): an access of its
  memory" warnings, and a 5 s line "N pages of 4 KiB touched in title views (MB), by the title's code, by
  kernel writes; 64 KiB pages written through our own views"). `1`: the pool's sections stay reserved and its
  views uncommitted; any access commits its page with the same warning and line, a kernel write commits its
  pages first. Saves up to 710 MB of commit and RAM if nothing touches the pool. Render targets, depth and
  shader-written textures are never read from title memory by the layer; title buffers placed in the pool and
  textures without those flags would be copied from it, which `count` shows. Read at the start.
- RT structure memory reserved (`DILIH_RT_ARENA_RESERVE=count|1`, off unless set, only with native ray tracing;
  after larp): every block of the title's ray-tracing structure memory (`xmem_alloc_wc_256_or_break`: the
  arena's block, each top level's, the cube's and the quad's, out of the write-combined heap; build 1.0.2.1,
  entry bytes checked) is noted at its alloc and free. With native ray tracing nothing reads or writes those
  bytes (our structures are our own card buffers, named by the same console addresses as before), so `1`
  decommits each block's whole 64 KiB pages when the title has it; a touch commits its page with a warning,
  a kernel write commits first, a free commits the block again before the heap has it back. Saves commit
  (the page file's room), not working set: the pages are committed but never touched today. `count` first:
  nothing changes, the 5 s line "RT structure memory (DILIH_RT_ARENA_RESERVE=...)" gives the blocks' MB, what
  `1` would leave out, the MB of their pages resident (touched by anyone) and our own reads of a block (TLAS
  instances, BLAS vertices, indices, boxes). With `DILIH_WC_HEAP_ON_DEMAND=1` the heap's "committed now" figure
  still counts the blocks left out. Read at the start.
- Alias pool targets share card memory (`DILIH_POOL_SHARE=count|1`, off unless set; ported from larp): the
  host copies of the render targets, depth targets and shader-written textures the title places in its alias
  pool are placed in one card heap, two of them overlapping only where the title has them share a physical
  page (packed largest first; larp measured 1,072-1,645 MB of separate copies down to 387-476 MB). Where the
  title takes such a texture into use (a texture barrier from the undefined layout, or with the discard flag)
  the layer records an aliasing barrier to its copy and discards it if it is a target; the title's own aliasing
  barriers pass as before. `count` first: members noted and laid out at the first copy asked for, nothing
  changed; a line "pool share (DILIH_POOL_SHARE=count): laid out N targets ...: MB each with memory of its
  own, MB in one heap, MB saved", and every 5 s with the memory owners' line the totals, including "barriers
  taking a member into use" (0 there means `1` is not safe). `1`: copies placed; whatever does not map
  cleanly keeps memory of its own, counted by reason (not on the pool's pages, made after the layout, another
  description, page lists busy, no heap, placement refused, heap tier 1). Read at the start.
- Write-combined heap on demand (`DILIH_WC_HEAP_ON_DEMAND=1`, off unless set; ported from larp): the title's
  write-combined heap (2,199 MB committed at start on Series X) is only reserved; the entries of its
  allocator (`xmem_extheap_alloc_vfn`, `xmem_extheap_free_vfn`, build 1.0.2.1, their bytes checked first)
  are hooked, an allocation's 64 KiB blocks are committed before the title has its address, and a freed
  range's blocks no live allocation touches are decommitted one second later. Unlike
  `DILIH_COMMIT_ON_TOUCH`, nothing in a live allocation waits for a fault, so kernel writes, kernel reads and
  the driver find memory. A stray access to the heap commits its block (a warning, counted); a kernel write
  commits its blocks first. Lines: at the start "write-combined heap reserved, committed as the title
  allocates from it", then every 5 s "write-combined heap (DILIH_WC_HEAP_ON_DEMAND): MB committed now, MB at
  most; allocations, frees, blocks given back; blocks committed by a fault, for a kernel write; commits
  refused". Without both hooks placed the heap stays the title's own commit. Read at the start.
- Pager arena (`DILIH_PAGER_ARENA=count|1`, off unless set; Ported from larp (a VIctory fork),
  crates/larp-gpu/src/pager.rs:1-90, :189-219 and :229-1041, apps/larp/src/hooks.rs:436-690,
  crates/larp-game/src/hooks.rs:1312-1360, GPL-3.0-or-later; `crates/dilih-hle/src/pager.rs`,
  `crates/dilih-hle/src/pagerhooks.rs`): the streaming pager's five entries (`xmem_pager_init`, its map
  hand-out and release, `xmem_pager_span_encode`, `xmem_readback_item_alloc_dest_q`; retail build only, every
  entry's bytes compared first, all or none). `count`: nothing replaced, each entry counted; every 5 s
  "DILIH_PAGER_ARENA=count, a second: would replace N map hand-outs (MB) ... map releases (MB) ... span encodes,
  read-back destinations; held now MB; init (window MB, pool MB)". `1`: windows A and B become one
  write-watched arena of plain title memory (no pool, no pool views, no page-mapping calls): a hand-out commits
  its 64 KiB pages, a release decommits them; storage reads name destinations by address, and a block a read
  still writes stays committed until it has. Releases that do not match a hand-out are refused and said
  ("an invariant of the allocator broken"). Every 5 s "DILIH_PAGER_ARENA, a second: handed out ... given back
  ... commits and decommits ... in use MB ... arena committed MB; broken invariants since the start N".
  `DILIH_PAGER_BUDGET_MB=<MB>` (with `1`) lowers the title's stream pool budget and its category budgets in
  ratio (only lower). Read at the start.
- Streamed chunks final (`DILIH_STREAM_FINALS=1`, off unless set; Ported from larp (a VIctory fork),
  crates/larp-gpu/src/finals.rs:1-470, crates/larp-gpu/src/streamed.rs:1-80, apps/larp/src/hooks.rs:224-415,
  crates/larp-game/src/hooks.rs:1283-1305, GPL-3.0-or-later; `crates/dilih-gpu/src/finals.rs`,
  `crates/dilih-hle/src/streamfinals.rs`): a streamed resource's physical chunks are final from their placement
  (`xmem_pager_writeback_ranges_if_unaliased_q`, replaced) to their release (`xmem_stream_free_single_chunk_q`,
  `xmem_resource_map_release_q`, hooked); host copies take a final range once per generation and never ask the
  write watch or the guards about it again. Any write of ours there (a storage read, shaders' bytes put back, a
  mapping change) ends it first. With or without `DILIH_PAGER_ARENA`. Every 5 s "DILIH_STREAM_FINALS, a second:
  ranges made final, released, ended by a write of ours, replaced; copies took MB and passed over MB without
  asking; final now N ranges, MB". Read at the start.
- Streamed pieces (`DILIH_STREAM_PIECES=count|1`, off unless set; after larp (a VIctory fork),
  crates/larp-gpu/src/pieces.rs:1-80 and apps/larp/src/pieces.rs:1-170, GPL-3.0-or-later, rewritten:
  `crates/dilih-gpu/src/pieces.rs`, `crates/dilih-hle/src/piecehooks.rs`): `gbuf_create_resource` and
  `gbuf_release` get an entry hook (retail build, bytes compared; the title's code runs as it is); a buffer
  object whose memory lies in the pager's windows is a piece from its creation to its release or its memory's
  release. `1`: a sized ask of title memory outside title buffers that a piece holds gets a window of that
  piece (on 4 KiB) in place of the 4 MiB window around it; root views keep the 4 MiB grid. `count`: windows as
  before; every 5 s "DILIH_STREAM_PIECES=count, a second: streamed buffers made, released, ended with their
  memory; sized asks in a piece, not; now N buffers on N pieces, MB". Independent of `DILIH_PAGER_ARENA`.
- The low-VRAM / low-RAM profile (`DILIH_LOW_VRAM=auto|0|1|tight|min`, #48), chosen once from the card's budget
  at the start: 10,240 MB or more normal (the layer as before), under that low (10-11 GB cards), under 8,704 MB
  tight (8 GB), under 6,656 MB minimal (6 GB and less); a PC of 16.5 GB or less is low RAM. Low / tight: empty texture blocks kept 16 / 6
  (`DILIH_TEXTURE_SPARE_BLOCKS`, 64 before), new texture blocks under 92 / 88 % of the budget (`DILIH_POOL_CAP`,
  `DILIH_POOL_RAW_PCT`), 768 / 1024 MB kept free (`DILIH_VRAM_KEEP_FREE_MB`), BLAS budget 8 % up to 768 MB /
  6 % up to 448 MB (`DILIH_BLAS_BUDGET_SHARE`, `_LEAST_MB`, `_MB`), staging spares 4 / 2
  (`DILIH_STAGING_SPARE_BLOCKS`), spares by headroom on, ray-tracing structures at high residency priority
  (`DILIH_AS_RESIDENCY_HIGH`); tight also leaves out the graphics heap's 174 MB mirror (`DILIH_TWIN_MIRROR`),
  caps the pipeline library at 1024 MB (`DILIH_PSO_LIBRARY_MB`) and parked textures at 3072 MB. Low RAM:
  parked at most 2048 MB, staging spares 2, library 1024 MB. A switch given wins. Its line in the log
  (`dilih_gpu::lowvram`) says the tier and each cap, and warns when ray tracing is on in the low or tight tier.
  Minimal (6 GB cards; not yet run on one): the tight caps, and 2 empty texture blocks, new blocks under 84 % of
  the budget, BLAS budget 5 % up to 256 MB, slots no draw shows released after 480 frames instead of 900
  (`DILIH_SLOT_RELEASE_FRAMES`), host copies of textures of 2,048 texels or more one level further down
  (`DILIH_TEXTURE_MIP_DROP_BIG`); the start command gives such a card 768 MB
  of card copies of title buffers. Ray tracing has no room there: off, the profile's line says so; asked for, it
  warns that the card cannot hold it, as the launcher and the start command do.
- Mesh draws on a card without mesh shaders (`DILIH_MESH_FALLBACK=auto|1|0`; GTX 10 series, GTX 16 series on
  old drivers, RX 5000, Vega). The title draws most of its world with mesh shaders, and such a card got no
  pipeline for any of them: every mesh draw was dropped. With `auto` (the default) such a card runs each mesh
  program as a compute program that writes its vertices and primitives to a buffer of ours (128 MB,
  `DILIH_MESH_FALLBACK_MB`), then draws that buffer with a vertex program of ours and the title's pixel program
  (`dilih_shader::emit::mesh_fallback`, `crate::meshfall`). `1` takes that path on a card that has mesh shaders
  (to test it: the picture should be the same, slower); `0` drops the mesh draws as before. Not yet run in
  the game: the translation is tested against the mesh pipeline's picture on the development card and on
  WARP. Every mesh draw costs a dispatch, a wait and a draw; an indirect mesh draw of several records or
  with a count buffer is not drawn (the title has none), and a draw of more groups than half the buffer holds
  is cut to those (reckoned: 2,180 groups of about the largest records D3D12's 32 KiB of mesh outputs allow in
  64 MB; the most one record asked for in the runs so far was 2,124). Its line in the log every 600 frames:
  `dilih_gpu::meshfall`.
- What the card lacks (`crate::hostcaps`): at the start one line lists every feature the layer asks of the card,
  then one warning a missing one, "this card lacks X: Y" (mesh shaders: the mesh fallback; ray-tracing hardware,
  where a GeForce GTX's driver only emulates DXR: native ray tracing refused; DLSS, which needs an NVIDIA RTX card:
  the title's own FidelityFX; VRS, GPU upload heaps, enhanced barriers: done without). `DILIH_PRETEND_GPU=pascal`
  takes this PC's card for a GeForce GTX 1080 Ti (Pascal, 11 GB) to try those ways here: it hides those features
  and holds the card's budget to 10,496 MB (the low-VRAM profile's low tier); not the card's speed.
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
- The commit guard (`DILIH_COMMIT_ROOM_MB=<MB>`; off unless given, until a game run has tested it; 2048 is the
  floor it was written for): every allocation of ours on the card or shared with
  it is commit of the process too, so a card filled to its line has emptied the PC's commit by as much. While
  the PC has less commit left than the floor, host copies of textures that no descriptor slot shows and no list
  holds, not asked for in `DILIH_COMMIT_IDLE_S` (120) seconds and whose title memory is all mapped (the next
  draw makes them again whole) go, the longest idle first, at most 256 MB every 3 s, until 1 GB more than the
  floor is left; spare ray-tracing build memory goes after 2 s meanwhile. The card's own rule keeps such copies
  ten minutes while the card has room. Each change is logged once (`dilih_gpu::lowvram::guard`).
- Growable page files counted as commit left (`DILIH_COMMIT_GROWABLE=1`; off, until a run has tested it): the
  layer's commit floors (the texture pass's 16 MiB cap under 1.5 GB of commit left and its two floors at 1 GB
  and 512 MB, none of which `DILIH_TEXTURE_RAM_CAPS=0` lifts; host memory pressure; the commit guard) go by the
  commit left under the limit of now, and they fire while Windows could still grow a page file it manages. With
  the switch they go by the commit left and what the page files can still grow by: per disk, what its files
  have left to their maximum as Windows reports it, and no more than the disk has free less
  `DILIH_PAGEFILE_MARGIN_MB` (8192, never less). A fixed page file or a disk without that room counts for
  nothing: the floors are as before. The memory-by-owner line says the page files' size, maximum and room.
- Spare ray-tracing build memory (`DILIH_RT_LEASE_IDLE_S=<s>`; off unless given, until a game run has tested it:
  kept for the run, as before; 8 is the time it was written for): a spare piece of the builds' scratch, instance
  or read-back memory that no build took for that long is let go. `DILIH_RT_LEASE_SPARE_MB=<MB>` sets the most
  kept (256 as before unless given); `=tier`: 256 / 128 / 64 by the low-VRAM tier.
- The BLAS budget in card bytes (`DILIH_BLAS_REAL_BYTES=1`; off, until a game run has tested it): every
  structure is a buffer of its own and the host gives a buffer whole 64 KiB, so the budget's count, the
  eviction and the lines now add up what each takes of the card (about a quarter more than was asked).
- Real hit vertices for lifted ray queries (`DILIH_HW_RT_REAL_VERTS=1`; off until the owner has seen it; native RT
  only; part of the translation, so the shader cache keys on it): `CS_RaytraceVBuffer_*` (reflections) read the
  triangle a ray hit from a vertex store (`t242`) through its top level's instance records (`t218..t229`, paired
  with the structure at `t230..t241`) instead of a stand-in facing the ray (flat, blocky reflections). The store
  is one card buffer of `DILIH_HW_RT_REAL_VERTS_MB` (256 by default, 16 to 2048), made at the first build; the
  builds' own copies of positions and indices are written into it and built from there (no copy more for a
  rebuilt skinned mesh); decoded positions, meshlet indices and transforms are copied in after. A geometry
  without float3 positions, or past the store's room, keeps the stand-in. `crates/dilih-gpu/src/hwrt/verts.rs`;
  the TLAS line's `real_verts` field gives the store used, tables made/kept, full, packed and copies.
- RAM: what is paged out, whose the private memory is, and three switches (all off by default, all live;
  `crates/dilih-gpu/src/holders/who.rs`, `host/spareidle.rs`; research note 2026-12-04-ram-cut):
  - With the address-space walk (`DILIH_MEMORY_MAP=6`: every 30 s; since 2026-12-04 no walk if unset): the line `memory map, where committed
    private memory lies` gives, for the title's heaps, the process heaps, the driver's and other private memory and
    write-combined memory, the MB in the working set / trimmed but still in RAM (standby or modified: a touch is a
    soft fault) / in a page file (a touch is a hard fault) / never touched, from `QueryWorkingSetEx` for one page in
    sixteen; the whole PC's hard faults per frame since the walk before; the private working set (what Task
    Manager's Memory column and most overlays show) and the shared commit. The memory-by-owner line ends with the
    page-file and trimmed MB by owner (`out of the working set as last walked`).
  - `DILIH_MEMORY_BREAKDOWN=1`: one more line per walk, `memory breakdown`: the private memory at host addresses
    that is not video memory, by the module its pages point into (up to eight pages in memory of each allocation
    are read and their words that point into a loaded program or library counted: the driver's memory points into
    the driver, ours into `dilih.exe`; an estimate), plain data with no such pointers, heap segments by heap, and
    the twenty biggest groups by size, each with the share of it in memory and the modules they point into. `dilih-image-*.dll` is the title's own program: memory pointing into it is the title's. No byte
    read is logged and the title's own memory is not read. Tens of milliseconds on the walk's thread.
  - `DILIH_PAGE_BACK=<MB>`: after each walk up to that many MB of private pages found in a page file are read back
    in one batch (`PrefetchVirtualMemory`) and touched, on the walk's thread, so no frame waits for the disk for
    them. Use it with `DILIH_WS_FLOOR=1`, which keeps Windows from trimming them again. It takes that much RAM
    from the standby list and other programs; with none to spare Windows pages something else out and the next
    walk reads it back (disk traffic every 30 s): turn it off if `in a page file` does not fall.
  - `DILIH_LIST_POOL_IDLE_S=<n>` (the launcher's `-ListIdle N`) is live since 2026-12-04: host lists that lay
    in the pool for n seconds go, at most eight a second (each is two command allocators with the driver's
    memory for their longest recording; run AO199 had 225 to 336 of 1,457 idle at any time). Unset or `0`: kept.
  - `DILIH_HEAP_SITES=1` (diagnostics builds only; read at the first allocation): our own allocations alive by
    the code that made them (`copystat/sites.rs`): every block of 64 KiB and more and one in 64 of the smaller
    are followed from their making to their release, and a line every 30 s names the 16 sites holding the most
    with their callers. For finding what of ours grows in the process heap. Not for fps runs.
  - `DILIH_SPARE_IDLE_S=<n>`: spare send buffers given back n seconds ago and not taken since go (64 MB stay
    whatever their age), and as many spare list scratch chunks as were spare at every moment of the last n seconds
    (8 stay); at most four of each per second. Unlike the caps (`DILIH_SEND_SPARE_MB`, `DILIH_LIST_SCRATCH_MB`;
    run AO126: buffers made inside frames) nothing a frame takes goes. A line every 10 s, `idle spare upload
    memory`. Run AO195 had 232 MB of send buffers, all spare.
- Memory by owner (`DILIH_MEMORY_OWNERS`, on; `=0` off; `dilih_gpu::lowvram::owners`, info): every 5 s one line
  with the process's commit and what the PC has left, the commit by owner (video memory of ours; the title's
  heaps, the process heap and the driver's memory from the frame log's last walk), what of the video memory
  lies in the PC's RAM (buffer copies, upload memory by use, parked textures), the card by owner (textures
  with what their blocks hold free, targets and how much of them lies several to one title address, buffers,
  ray tracing as asked and as the card gives it, what is not ours) and what the commit guard did. At its end the
  shared-memory switches' figures (below). The video memory line ends with each pool's bytes by maker
  ("by maker"): buffer copies as windows, CPU sides, card sides in the PC, one-sided buffers, arenas, views and
  fetch; upload as staging blocks, send, list scratch, texture staging, RT decode, descriptors, list uploads,
  mirror ring, frame generation, menu; and the raw allocations of the RT builds, `hwrt`, page moves and the
  tiled image, which stood in "not ours" before. "not named" in each pool is what still has no name. Then the
  eight largest allocations of ours of 256 MB or more, each with its maker and pool.
- Less memory shared with the card (Task Manager's "Shared GPU memory"; all off by default, read at the start):
  - `DILIH_WINDOWS_BAR_RESERVE=1` (or `=<MB>` for a cap other than 4096): room on the card kept for windows of
    title memory in card memory the CPU maps (`DILIH_WINDOWS_BAR_MB`). What of that cap no window has taken yet
    counts as used for textures (the queue of textures picked by index, the room rule that lets idle copies
    go, the governor's slot release; not the growth of texture blocks, so no texture is parked in the PC's
    memory for it), and a window may be made up to 97 % of the card's budget instead of 80 %. Saves the windows
    that otherwise went whole to the PC's memory once textures filled the card (about 0.9 GB in run AO116);
    textures have that much less room. The owners line says the room kept and the windows turned down from the
    BAR for room and for its cap.
  - `DILIH_CPU_SIDE_PLAIN=1`: the CPU's sides of title copies with two sides (and of arenas found by address)
    are plain memory of the process instead of buffers in the PC's memory the card could read. With
    `DILIH_SEND_OWN` (on; plain sides stay off with it off) nothing on the card reads them: what changed goes
    up through send buffers, and with plain sides a send never falls back to copying out of the CPU side (it
    waits for memory of another kind, and stops the process with a message after 2 s). Same bytes and commit,
    about 0.8 GB less counted as shared. The owners line counts them.
  - `DILIH_WINDOWS_TILED=1` (after blackbebec's sparse windows): each window of title memory is a reserved
    buffer on the card, and a 64 KiB tile of it gets memory (heaps of 64 MiB) only when a send first brings it a
    byte that is not zero; shaders read zeros elsewhere, as before. The CPU's side is plain memory (pages only
    where refreshes wrote; needs `DILIH_SEND_OWN`, on). `=1`: every window, in place of the BAR and the PC's
    memory (`DILIH_WINDOWS_BAR_RESERVE` keeps no room then): the most card memory saved, the CPU's sides in RAM.
    `=2`: only the windows the BAR turns down, which went whole to the PC's memory. The tiles are mapped on the host's queue by
    the thread that takes the sends, ahead of them; a newly mapped tile goes up whole. A window shaders are
    declared to write in any way (also `DILIH_WC_NO_BACK`'s) has every tile mapped before that submission runs;
    undeclared stores into a tile without memory are lost. A line every 5 s: windows, tiles mapped of reserved,
    MB saved, tiles given and mapping calls, whole-tile MB sent, the submit thread's ms in tile work, tiles mapped
    late (no heap could be had: their bytes wait a submission).
  - `DILIH_SHARED_LEAN=1`: both where the switch of its own is not given (`DILIH_WINDOWS_BAR_RESERVE=1`,
    `DILIH_CPU_SIDE_PLAIN=1`). The spare caps of step A (`DILIH_SEND_SPARE_MB=64`, `DILIH_STAGING_SPARE_BLOCKS=1`,
    `DILIH_TRIM_IDLE=1`) and `DILIH_REBAR=scratch` are not part of it: run AO126 had them, shared memory stayed at
    3.86 GB and the stutter grew (buffers made inside frames).
  - `DILIH_SCRATCH_HELD_KEEP=1` (live): a list's scratch chunk given back past the spare cap (128 MB on a PC of
    32 GB) that something else still holds stays in the spare pool for the next list instead of being dropped. A
    descriptor slot that shows a constant buffer in a chunk holds its buffer until the slot shows something else,
    and what a slot lets go waits out the bury lag, so a dropped chunk's memory stayed in no pool while new chunks
    were made: run AO219's video memory line counted 300-600 MB of list scratch in play against 100-200 MB in the
    lists and the pool (2.6 GB against 0.18 GB at the load), the owners line's "other" upload memory. Once a second
    spare chunks past the cap that nothing else holds go (16 at most, the oldest first). A line every 10 s,
    `scratch chunks still held kept`, says what was kept, let go, and taken again instead of made ("MB saved"). The
    owners line names the gap whatever the switch: "other N (list scratch let go that descriptor slots or
    retirements still hold, or made ahead, N; descriptors N)". Taking a chunk a slot still shows is what the pool
    does under its cap already, and on PCs of more than 32 GB with nearly every chunk (cap 1 GiB).
  - `DILIH_SLOT_LET_GO=1` (live; 2026-12-04, branch `mem/ram-cut-3`): the real fix for that gap. When a list
    gives its descriptor slots back (its submission has run), each slot that shows a constant buffer in its
    scratch gets a null constant buffer view (and a null raw twin) and lets go of the chunk then, retired behind
    the submissions running and the bury lag, instead of when the search for free slots next comes round to it.
    A stale read of the slot reads zeros, not freed memory (session n02's page fault). AO232 without it: "list
    scratch let go that descriptor slots or retirements still hold" median 73 MB, p90 307, most 416 (shared
    with the card and in the private working set). Cost: a descriptor written per such slot, on the thread that
    gives the slots back (the submitting thread for lists run at once); a line every 10 s, `slots let go of list
    scratch when given back`, says how many a second and the ms a second. Bench by hand:
    `cargo test --release -p dilih-gpu --lib slot_let_go -- --ignored --nocapture --test-threads=1`.
  - `DILIH_LIST_SHRINK=1` (live): a reused host list's refresh digest (`DILIH_STEP_DIGEST`, on) lets go of its
    room past `DILIH_LIST_REUSE_MOST` (4,096) copies at the list's reset, as the list's other containers already
    did; it kept all it ever had. AO216's heap sites: its spans and table grew from about 25 to about 140 MB over
    8 min (the spans counted under a folded `grow_one` of another type of the same size). The owners line's
    "the process heap" is the figure to watch.
  - `DILIH_CPU_SIDE_AGES=1` (live, counts only): every 30 s the CPU sides of copies with two sides (1,068 MB of
    shared memory in AO232, each byte on the card too) by the age of their last change: in the last 30 s, 30 s
    to 2 min, longer, never since made; copies and MB, shared and plain. What does not change for minutes is what a
    CPU side kept only while it changes (a hash per piece otherwise) would let go: one run says what that is worth
    before it is built.
  - `DILIH_CARD_CPU_FILE=1` (live, with `DILIH_CPU_SIDE_PLAIN=1`; after Darner's `fileback.rs`, on in darner.exe):
    a plain CPU side is a view of a temporary file (`cpu-sides` in `DILIH_DATA_DIR`, deleted on close; leftovers of
    a PC reset removed at the first use) instead of private memory. The same bytes, still in RAM while used, but no
    private commit and not in the private working set (file pages); under pressure Windows writes them to that file
    instead of the page file. With `DILIH_CPU_SIDE_PLAIN` the CPU sides (1,068 MB in AO232) leave "Shared GPU
    memory" and with this the private working set too. Honest reading: a change of how Windows counts and pages
    them, not fewer bytes in RAM; the system's writer may write dirty pages to the disk. Owners thread line every
    5 s: `CPU sides in temporary files`.
  - `DILIH_SEND_MOST_MB=<MiB>` (live; try 256; after Darner c772fc6): a submission whose sends plan more goes in
    pieces through send memory of about that size (each piece but the last on a list of its own, waited for; the
    submission's list hashes every range again). For world loads (1.2-3.4 GB of upload memory in one buffer with
    0.1 GB RAM free in Darner's and VIctory's runs); a frame in play sends 46-93 MB and is never cut. Line at each
    cut: `submission sends in pieces`.
  - `DILIH_NOT_ZEROED=1|2` (live; after Darner): card memory the title overwrites made without the system's zeros
    (1: texture blocks, page heaps and committed textures the title fills; 2: targets and depth too; never
    unordered access, never buffers). For creation stalls, not a memory cut. Line: `card memory made without zeros`.
- The pipeline library's files are mapped read-only (`DILIH_LIBRARY_MAP`, on): no commit, not private. The owners
  line's "the pipeline library's files N" (3,223 MB in AO239, 2,330 pieces after a full warm; 584 in AO232) was
  printed among "ours in the process heap" though it is neither; it says so now. What it does cost is working set
  (shareable, not Task Manager's Memory column): the pages each load reads stay until Windows trims them. The
  library's trim let the main file's pages go after each burst of loads, not the pieces'; `DILIH_LIBRARY_TRIM_PIECES=1`
  (live) lets the pieces' go too. The blobs cannot be closed while their libraries live (a load reads them), and
  closing a library means the next load of its pipelines compiles.
- Native RT (`DILIH_RT_NATIVE=1`, the `hwrt` path our runs take): `DILIH_HW_RT_BLAS_HEAPS=1` (live; after Darner
  fa0b1fc): BLAS buffers up to 16 MB placed in shared 64 MB heaps instead of a committed buffer each (Darner: 2.6
  against 225-310 us to make, 0.6 against 135-160 us to release, on the thread recording the list). Same card memory
  per BLAS (whole 64 KiB units either way); heaps are kept for the run. Line with the native RT lines: `native RT
  BLAS buffers`. Darner's meshlet arena is not ported: with `DILIH_HW_RT_INPUTS_AT_SUBMIT` (on) our decoded meshlet
  indices go into the submission's staging, not into a buffer each (AO232: "meshlet index cache: 0 buffers"); the
  builds' scratch is already leased per list (`LeasePool`).
- Placed buffers (`DILIH_PLACED_BUFFERS=1`, live; off by default; `crates/dilih-gpu/src/placed.rs`; ported from larp
  (a VIctory fork), `crates/larp-gpu/src/heaps.rs:1-461`, GPL-3.0-or-later): our own buffers made on a miss in hot
  paths are cut from 128 MB heaps per kind (card, upload, read-back, shared) made resident and mapped once, in 64 KiB
  pieces (32 MB and larger stay committed), so the per-buffer `MakeResident` and the aside queue's round trip are
  skipped. Placed memory is not zeroed, so only takers that write every byte they read are routed: list scratch
  chunks and big scratch, list uploads, send buffers, read-back pools (texture copies, texture read-backs, native
  RT feedback), the recycled card scratch (indirect arguments, budgets, batch places), native RT build/remap
  leases and the safe-refit kept positions. Not the BLAS buffers: `DILIH_HW_RT_BLAS_HEAPS=1` cost AO296 8.4 ms of
  card time against AO292, its 26 heaps of 64 MB held for 565 MB of structures took the card to 103 % of its budget
  (RT structures 1,684 against 1,039 MB). Host copies of title memory stay committed. Card heaps are D3D12 `DEFAULT`
  (upload, read-back and shared heaps the same kind as the committed buffers they stand for); an empty heap is
  released unless it is its kind's only empty one, pieces go to the fullest heap with room, and no card heap is
  made while the card's use plus a heap would pass its budget (committed instead). Line every 5 s:
  `placed buffers (DILIH_PLACED_BUFFERS, after larp)`.
- The title's async compute off (`DILIH_TITLE_ASYNC_COMPUTE_OFF=1`; off by default; read at start;
  `crates/dilih-loader/src/engine.rs`; ported from larp (a VIctory fork), `crates/larp-game/src/subrender.rs:247`,
  GPL-3.0-or-later): the title's `mov byte [async compute enabled],1` at title+0x19f4f78 stores 0, compared byte for
  byte first (another build: left alone). The host has no compute queue on the card, so the title's async compute
  only adds cross-queue waits (the submit thread stood ~10 ms a frame at one queue's memory-value waits met by the
  other queue's lists not yet translated). Start line `engine         async compute switch off at title+0x19f4f78: Done`.
- Resizable BAR the way Darner uses it (`DILIH_REBAR=1`; off until a run has measured it): card memory the CPU
  maps (GPU upload heaps) for two things the CPU only writes and the card reads every frame. The lists' scratch
  (root constant buffers, the constant buffers of rebuilt descriptor tables, rectangle vertices, the indirect
  clamp's job tables) is made there instead of in upload memory in the PC's, so draws read it from the card's
  own memory (spare chunks kept up to 192 MiB, new ones only while the card is under 80 % of its budget). And a
  title buffer in write-combined memory that shaders cannot write (made without unordered access) gets one copy
  there instead of a buffer in the PC's memory or two sides: refreshes store into it through the bus, nothing
  is sent on the card or compared. Write-combined buffers shaders write keep their copy-back (their results,
  exposure among them, can be what the title reads); `DILIH_WC_BAR=1` (or `smart`) is this rule alone. (Every
  write-combined buffer, the old `DILIH_WC_BAR=all`, was removed: run AO96's picture washed white, then black.)
  The title's descriptors need not follow the unordered-access flag (run AO146: a 4 KiB buffer was written at
  the load): card writes into a one-copy buffer are not copied back, a warning names the first buffer, the 5 s
  line counts them and the MB refreshed over them, and the copy is let go at the frame's end and made again with
  two sides, so later writes come back. Title copies into such a buffer that `DILIH_COPIES_IN_PLACE` or
  `DILIH_CARD_STEPS` would do on the card are done on the CPU instead (counted on the same line).
  `DILIH_REBAR=scratch` or `=copies` turns on one of the two. Nothing
  of ours reads that memory back. Without Resizable BAR (or GPU upload heaps: Windows 11 24H2 and a recent
  driver) nothing changes and the start's line says why. Lines: `ReBAR (DILIH_REBAR=1, Darner's way)` once at
  the start, and every 5 s what went there per frame (MB of scratch written, chunks, write-combined copies and
  the MB and ms of refreshes into them, writes left on the card, what fell back). From Darner
  (`DARNER_SCRATCH_CARD`, `DARNER_WC_BAR=3`). Card memory: the scratch the lists hold and at most 192 MiB spare;
  the copies count with the card copies of title buffers and their limit; the PC's memory they took is saved.
  Send buffers in card memory (`DILIH_SEND_BAR`) were removed: filling them took the submitting thread 8-9 ms a
  frame instead of 3 (stores through the bus cost more than stores into the PC's memory).
- Texture reads by cause (`crates/dilih-gpu/src/texture/blind.rs`; the line is always written, the switch
  `DILIH_TEXTURE_BLIND_SKIP=1` is live and off by default): the frame line's "textures" (4.6-5.5 ms and 30-37 MB
  a frame in AO185) are textures read whole at a submission. One a write was noted in is read and detiled. One
  with no write noted is still read and hashed every eighth frame, and at every check in its first 64 frames,
  for what the guard cannot see (a write through another view of its pages). The line splits those hashes by
  what could have written the texture unseen (alone in its pages; other views show them; in the books alone;
  partly mapped) with how many found a change. `=1` leaves out the hashes of textures alone in their pages. In the
  game none is alone (all have pages in the books), so `DILIH_TEXTURE_GUARD_SKIP` (live, on since AO206) leaves
  out the classes the guards hold at every view of their pages; the line's end counts them and what they found.
- Copies by title memory (`DILIH_COPY_KINDS=1`, live; off by default): every 5 s, per frame, the MB and ms of
  the submitting thread's refreshes of host copies and the MB of shaders' writes put back into title memory,
  split by the kind of title memory (graphics heap; GPU-only pages, with `DILIH_PAGE_KINDS`/`DILIH_GPU_ONLY` or
  the lock meter; write-combined; cached), by holder (title buffer or window) and by place (the PC's memory, two
  sides, one copy or a window in card memory the CPU maps, in place). Line: `copies by title memory per frame
  (DILIH_COPY_KINDS)`. It sizes what a design without a copy could save: only title memory the title's CPU
  never reads (GPU-only pages, write-combined memory) could live in card memory the CPU maps with no copy.
  Each row's time is split: asking the write watch (with the waits for its locks), walking the copy's pages,
  taking the bytes, the rest. A row's MB per ms is not a copy's speed (AO165's 1.2 MB a ms for cached windows
  in card memory has the asking in it); "taking" is.
- Streamed levels kept on the card by content (`DILIH_CARD_MIPS=count|1`, live within what the start allows; off
  by default; `crates/dilih-gpu/src/cardmips.rs`, `crates/dilih-hle/src/modules/dstorage/cardmips.rs`; Ported from
  larp (a VIctory fork), crates/larp-gpu/src/mips.rs:1-140, :615, :705, :1584, :1675 and apps/larp/src/mips.rs:1-60,
  GPL-3.0-or-later). A pan reads 77-96 % of its level sets again within a minute (AO232). With `=1` the host copy
  of a whole streamed level set (a placed texture at the start of one F25 level allocation, every level, plain, all
  pages GPU-only by the title's table, never read by its CPU) is kept on the card at the texture's release and the
  level's free, named by the reads that filled it (file object, offset, sizes, options, place). A new level
  allocation whose first read matches a kept name gets that copy: its reads are not made (complete at once,
  nothing written or told written, no RAM touched), and the texture at its start takes the copy as its host copy,
  marked host-written (no upload ever, no sweep lets it go). Anything that does not fit (another read, another
  description, a texture made before every read came, one not at the start, the CPU reading it) makes the reads
  not made there and then ("made after all", must stay near 0). Hooks the F24 mapping call and F25 level
  allocator as `DILIH_PAGE_KINDS` does, plus the title's CPU texel readers (`readback_once`, the level-0 block
  reader, the colour ramp's address call); any whose bytes differ leaves `=1` counting only.
  - `=count`: changes nothing; the 5 s line `card mips (DILIH_CARD_MIPS=count)` says what `=1` would keep and
    serve ("would be served N units, reads would be not made N (MB)"). Run it first.
  - `DILIH_MIP_STORE_MB` (1024): the most bytes kept; oldest out first. While the card has no room for new copies
    (the room rule) or is over budget, 256 MB of the store go a second, and nothing is kept.
  - Not ported: larp's first-pass buffer (a level set's first read lands in title memory as today; see
    `DILIH_GPU_ONLY_CARD` for its pages). Commit does not fall.
- GPU-only title memory on the card only (`DILIH_GPU_ONLY_CARD=1|verify|count`, live; off by default;
  `crates/dilih-gpu/src/cardonly.rs`). Pool pages the title maps into its GPU view alone (streamed texture
  levels) are never read by its CPU, yet each lies in the PC's memory besides its host copy on the card.
  - `=count`: the 5 s line only (`card-only (DILIH_GPU_ONLY_CARD=...)`): MB of GPU-only title memory by the
    title's table, how much of it is in RAM now, and what lies over it (texture copies, buffer copies and
    windows, neither). Works in release builds. It hooks the title's mapping call and level allocator, as
    `DILIH_GPU_ONLY=verify` does; nothing else changes.
  - `=1` (implies `DILIH_GPU_ONLY=1`): a host copy of a placed texture that holds its whole texture, with no
    known write since, seen so twice two seconds apart, and whose title memory digests to what it holds, becomes
    the master: the 4 KiB pages wholly inside it are given back to Windows (`DiscardVirtualMemory`, else
    `MEM_RESET`). RAM and page-file use fall; commit does not (a section's pages cannot be decommitted). The copy
    is kept until the title ends it (the idle sweep and the room rule pass it over), and its refresh reads
    nothing. A known write (DirectStorage, a kernel read, a landing) makes title memory the truth again and the
    copy takes it as today; a new level at the address, the title's free or a mapping change end it.
  - Not built: reading a copy back from the card. A page given back that later gets a CPU view, or that anything
    reads, has lost its bytes: counted and logged, the copy stays the master (the picture stays right, a CPU
    reader sees zeros). So run `=verify` first.
  - `=verify` (implies `DILIH_GPU_ONLY=1`): the same copies are taken in the books only; up to
    `DILIH_GPU_ONLY_CARD_VERIFY_MB` (512) of their pages are taken out of the working set, so any access shows.
    Nothing is given back, kept or spared.
  - The line's "fallbacks, must be 0": read by our layer, touched by the title's CPU or the kernel, left the
    GPU-only rule while taken, written again only in part, copy lost while the master.
  - `DILIH_GPU_ONLY_CARD_MIN_KB` (64): the smallest copy taken. `DILIH_GPU_ONLY_CARD_MB` (0: no cap): the most
    held at once. Live: the mode changes among those the start allows (`1` and `verify` need the rule from the
    start); turning it off stops new copies being taken, those taken stay on the card alone.
- Compile admission (`DILIH_COMPILE_ADMIT`, on; `=0` turns it off): a driver compile starts beside others only
  while the commit left and the free memory, less what the running compiles are expected to take (learned),
  stay above `DILIH_COMPILE_COMMIT_FLOOR_MB` (4096) and `DILIH_COMPILE_RAM_FLOOR_MB` (1024). One always runs and
  none is refused: a compile that waited past its patience (60 s on a pipeline worker) starts anyway.
- Pipelines a draw waits for (from OP-lite; both off by default, read at the start;
  `crates/dilih-gpu/src/pipeline/make/boost.rs`):
  - `DILIH_PIPE_BOOST=1`: while a draw waits for its pipeline, the worker making it runs at normal priority
    (the workers run at the lowest, below the title's threads), and workers beside the others, up to all
    logical processors, make only what a draw asked for, only while one waits. With a worker per processor
    already (the PC's free RAM allowing) there are no extra workers, only the raise. Gain: shorter waits on
    pipelines a frame stands for. Risk: a raised compile takes processor time from the title's threads.
  - `DILIH_PIPE_NO_WAIT_SLOW_MS=<ms>` (OP-lite used 5000): a draw does not wait for a pipeline that took at
    least that long before (`slow-pipelines.txt`); its draws are dropped until it is made, instead of each
    frame spending its wait budget on a compile of 20-40 s. Passes over the screen still wait. Risk: those
    draws are missing for the compile's length.
  - The pipelines line (diagnostics builds) ends with "DILIH_PIPE_BOOST: extra workers made N, makers raised
    N; DILIH_PIPE_NO_WAIT_SLOW_MS=..: draws not waited for as known slow N" when either is on.
- Read-only GPU memory out of shader writes (`DILIH_GPU_RO_SKIP=1`, off; from foxhound's `VICTORY_GPU_RO_SKIP`):
  `XMemVirtualAlloc` notes which title memory was asked for with a read-only GPU protection
  (`PAGE_GRAPHICS_READONLY`, `_EXECUTE`, `_EXECUTE_READ`; also the parts of a split placeholder and of the graphics
  heap, which returned early before), and the ranges unordered-access views declare written leave it out: the
  graphics heap's read-only constant ring under the raw view over the whole heap is no longer snapshotted,
  compared and waited on. Any other GPU protection asked for later cuts the noted range (only ever declares more).
  Line: "MB per frame declared written by shaders in read-only GPU memory, left out". foxhound's 3080 A/B: +16 %
  median fps, card_steps fills -74 %, flight waits -69..-94 %. `DILIH_GPU_RO_CHECK=1` (verify): ranges stay whole
  and the card compare warns for every changed piece in read-only memory (none expected). Not its guard.
- Indirect clamps in batches, levels 3 and 4 (`DILIH_INDIRECT_BATCH=3|4`; the start command sets `2`): from
  OP-lite, after ProjectLeonida/mandy. `4` (exact) keeps a batch open past every program whose buffer stores all
  go through views its bind declares (looked at once per shader on a thread of its own), clamps a record anew
  only when a range declared since the batch's pass touches it, and ends the batch at any other storing program
  or a bind that left a storing view undeclared. Their notes: level 2 clamped records before the culling passes
  wrote them (the sea's surface missing for a frame). With it: `DILIH_BATCH_HEAP_READS=1` keeps the batch open
  past programs that pick views from the heap by an index when their stores are still all declared (mandy: 928
  clamp passes a frame to ~180, card -3.67 ms on an RTX 4060 Ti); `DILIH_BATCH_CHARGE_ONCE=1` (any level) reads
  a pass's job and budget at once and charges a one-group pass's records with one atomic (same records and
  budget). Line with 4: "indirect batches per frame (DILIH_INDIRECT_BATCH=4): kept open past ... ended by ...".
- Static samplers placed when the device is made (`DILIH_SAMPLERS_FIRST=1`, off; with `DILIH_SAMPLERS_FIXED`):
  the samplers written down get their places before Streamline or our own passes make any static sampler, so
  their places are those of every process (the warm-up's too). The pipeline library and the warm-up's
  fingerprint get keys of their own with it (one compile of the library's pipelines the first time). From
  OP-lite's `VICTORY_SAMPLERS_KEEP` / VIctory-NVIDIA's `VICTORY_SAMPLER_ORDER`.
- `DILIH_LEVELS_ON_DEMAND=1` works again: a texture asked for reserved is no longer cut from a texture block
  first (which left every such texture made whole). From OP-lite (after ScarlettPort 1deb0be).

### Warm-up, preload tools, LOD fades and start checks (ported from Darner)

- `dilih warm` (the launcher's "Compiling pipelines") makes every pipeline the title created (the pipeline book:
  93,656 on the development PC, 2026-12-04), those earlier runs drew with first. `DILIH_WARM_USED_ONLY=1` (a
  further switch, off): the launcher passes `--used`, only those earlier runs drew with (about 4,000; the rest are
  compiled when first drawn, which can stutter). Within each group the pipelines `slow-pipelines.txt` has a time
  for go first, the longest first (`DILIH_WARM_SLOW_FIRST`, on; `=0`: by key, as before). Before it starts it
  prints an estimate (`estimate: about N min ... and about X GB more in the graphics driver's cache`: recorded
  times of the slow ones, the last warm-up's mean for the others, `warm-pace.txt`, else 60 ms; 85 KB a
  pipeline, as the host pipeline library measured); the launcher shows it. A warm-up that stopped (Skip,
  Cancel) leaves `warm-running.txt`; the next one says `resuming:` and goes on from `warm-done.txt` as before.
- `dilih shaders` leaves out title files an earlier pass finished cleanly under the same translations
  (`DILIH_SHADER_SKIP_DONE`, on; `=0` reads every file): `precompiled-<key>.txt` in the shader cache folder.
  When the translations, every `DILIH_` switch (but `DILIH_LOG`) and every file's length and time are as they
  were when a pass ended, the pass is left out whole and says `shaders: nothing changed, pass skipped`
  (`DILIH_SHADER_SKIP_UNCHANGED`, on; `=0` runs it): `passes-done.txt` in the shader cache folder, so deleting
  the cache runs the next pass. A pass that met a read or disk error is not written down.
  Files that hold shaders are read only where their shaders are (`DILIH_SHADER_INDEX`, on; `=0` reads them
  whole): `scan\shader-scan.txt` keeps each one's sources and byte spans while its length and time stay; spans
  that do not give the same sources back and the file is read whole. Files still to read are read on 4 threads
  (`DILIH_SHADER_READERS`, 1 to 16; `=1` one at a time, as before), at most 2 GB of them held at once.
- CPU-load presets and Pause: the launcher's loading window has "CPU: all / most / half / low" (100, 75, 50, 25 %
  of the step's threads) and Pause / Resume, written to the file `DILIH_PRELOAD_GATE` names; `dilih shaders`
  and `dilih warm` ask it before new work (work under way finishes; a paused warm process says `paused` every
  second so it is not taken for hung). Without the switch: all threads, as before.
- LOD fades (`DILIH_SAMPLE_MASK=1`, off by default): the title fades between levels of detail by drawing the old
  and the new object under complementary console sample masks (`OMSetSampleMaskX`, list method 0x470, ignored
  before). With the switch a draw under a mask that leaves pixels out takes a second pipeline whose pixel shader
  is translated to discard those pixels (by their place in each 2x2 quad, from a user-data dword the host sets),
  once it is made; meanwhile, and without the switch, the plain one draws every pixel. The masked translation is
  cached under its own key; a pipeline an earlier run drew masked has its masked variant started at creation
  (`DILIH_MASKED_EARLY`, on with the switch; `=0`: at its first masked draw, ~440 ms there).
- RAM speed (`DILIH_RAM_CHECK`, on; `=0` off): desktop DDR4/DDR5 running 200 MT/s or more under the speed its
  sticks are made for (part number, or the speed they report; SMBIOS) is said in the log at the start, on the F3
  panel and in the launcher: turn on XMP or EXPO in the BIOS. Laptops and mixed kits are left alone.
- Archives (`DILIH_ARCHIVE_CHECK`, on; `=0` off): before the start the launcher (`dilih checks <game folder>`)
  and the run's log name the game's `.rpf` archives missing beside the executable (with a look-alike such as
  `appdata0 (1).rpf`) and those that do not start as RPF9 archives (only their first four bytes are read).
  Only told; never stops a start.
- Update check: at its start the launcher asks GitHub's public API for the newest release of
  RicerBoy/DropItLikeItsHot and, when one was published after this build's commit and does not name it, says
  so with the releases page. Nothing is downloaded. Off: `update_check=0` in `launcher.ini`, or
  `DILIH_UPDATE_CHECK=0` in the environment or the further switches.
- Smart App Control: a start Windows refuses (error 4551 or 1260 at the launcher's start of `dilih.exe`, 4551
  at the load of the game's code copy) says so plainly. A `%LOCALAPPDATA%\dilih` that cannot be written (access
  denied) moves `dilih.exe`'s caches and saves to `%USERPROFILE%\AppData\LocalLow\dilih` and says so;
  `DILIH_CACHE_DIR` / `DILIH_DATA_DIR` still win.

## Streaming

What the title streams in while playing (textures, the memory they lie in, pipelines, audio) and what the layer does
about the moments in between. The switches that are on were in runs AO26 and AO27 (480 and 250 s, no crash; a house
wall, railings and a ladder that were black in earlier runs were right in both; the main character's forearms and a wall
panel still black in both); `DILIH_FILLED_ARRAYS`, `DILIH_PART_RECHECK` and `DILIH_BAKE_TRACE` have not been through a
game run. Each names what turns it off.

- A texture is shown from the first level that holds its bytes (`DILIH_FILLED_LEVELS`, on; `=0` as before). The title
  writes a streamed texture's view before the pages of its new, larger level are mapped, and maps pages before their
  bytes are written; such a level was uploaded as zeros and the texture read black until its bytes came, and for good
  where a one-shot bake (a character's skin, a prop's decorations) sampled it meanwhile. Now the views of such a host
  copy start at the first level that has bytes (lower detail, not black) and are made again from the title's own level
  once an upload has found it. With `DILIH_FILLED_WATCH` (on; `=0`: left to the queue) a few bytes of the level each
  such texture lacks are read every eight frames and ahead of every bake; when they change, the texture's slots are
  uploaded at once, whether a draw read them through a table lately or not.
- `DILIH_FILLED_ARRAYS=1` (off, to be tried): the same for two-dimensional textures of several slices (arrays), which
  the lines above leave out. Their slices follow each other in memory, each with its whole chain of levels; a level
  counts as there when the pages of every slice's part of it are mapped and no slice has zeros there that has bytes in
  its smallest levels. Runs AO26 and AO27 each had a few 512 x 512 arrays of three slices with only the levels from 2
  or from 1 on mapped for the whole run. Without the switch such a texture is uploaded with zeros in the levels that
  are away and is not uploaded again while no more of it is mapped, whatever was written into the pages that were.
  Lines of `dilih_gpu::filled` say each array held back, each one given back, and each view that named a level
  without bytes and was moved to the first that has them.
- The texture slots are walked, about a thousand a pass; one that has not shown the title's view of a texture that is
  there for 30 frames and a second, with nothing on its way, is made due again (`DILIH_SLOT_AUDIT`, on; `=0` off; not
  with `DILIH_VRAM_GOVERNOR`, which lets slots go on purpose). A line says the first one and every power of two of
  them, with the texture's size and format: a run with none had no slot stuck that way.
- Before a bake's pass the title's view heap is read again (`DILIH_BAKE_SYNC`, on; `=0` as before; at most once in two
  milliseconds): the slots written since the last round of the heaps' records are queued, and the pass uploads their
  textures before the bake samples them. A line says how many slots such a round found: the first eight rounds, then
  those that found any.
- A first upload on the copy queue (`DILIH_UPLOAD_AHEAD`) never lands after a copy by which the card writes the same
  texture (`DILIH_AHEAD_BEFORE_WRITE`, on; `=0` as before): the list that records the copy waits for the upload at its
  submission, and an upload whose texture the card has written by then is left out. Run the other way round, a baked
  texture was left as title memory has it: empty.
- Such an upload that lands after a list took its staging buffer over (a list that samples the texture records its
  own upload, waits for the one on its way a second at most at its submission, and checks the buffer at each
  submission from then on) leaves that list's marks alone
  (`DILIH_AHEAD_KEEP_REFRESH`, on; `=0` as before): it used to mark the staging buffer uploaded and clean, so a
  change the list's check had just read was never uploaded, and the texture kept older texels until the title wrote
  it again. On by default because it only stops that wrong drop: the list's own steps mark the buffer, as for any
  list's upload (after Darner's cc3a00d).
- A slot whose texture got no host copy at the pass's look because there was no memory for one at that moment
  (`DILIH_TEXTURE_RETRY`) is looked at again (`DILIH_NO_COPY_RETRY`, on; `=0` as before: it stayed null where shaders
  pick it by index).
- `DILIH_THIN_UPLOAD_EXACT=1` or `=2` (off, to be tried; with thin lists and `DILIH_THIN_UPLOAD_ORDER`): an upload of
  the texture pass is copied ahead by the next submission and again by the pass's own list, up to a frame later, from
  bytes read at the first copy; what uploaded the same texture in between (a bake's flush, a draw that reads it
  through a table) was undone by the second. With `1` the own list reads the memory again at its submission, as it did
  before the gate. With `2` it also leaves its copy out when the bytes are the ones the gate copied and nothing else
  landed in the host copy since (not a host copy's first upload out of a block of the pool). The "thin upload order"
  line counts, whatever the switch: the own copies that came after a newer upload of their texture and how many of
  those carried older bytes; of the own copies looked at (one in 16 with the switch off) those whose memory held other
  bytes than the gate had copied (read too early); and what a claim found that could leave a texture wrong from its
  first copy on (a texture mapped in part, a buffer the reading did not fill, a host copy no longer the texture's, an
  upload left out for a twin's copy or for want of a title list), beside the late rounds it had already.
- A log line tells of an upload whose reading found nothing but zeros (or nothing) of a texture while its staging
  buffer was never filled (the first eight, then every power of two): its copy still runs and the texture counts as
  uploaded, with whatever that piece of the staging pool held before. Nothing is done about it yet; with
  `DILIH_PART_RECHECK=1` a texture mapped in part is found again once its memory holds other bytes. Two more lines
  of the kind: an upload of the texture pass whose list was reset without having been submitted (its copy never ran,
  its slot is out of the queue of due slots), and a slot whose flip to its texture went with such a list.
- `DILIH_ROOT_REACH` (on by default, live; `=0` off; or a reach in KiB, a multiple of 64 up to 4096; `rootreach.rs`;
  from Darner's `DARNER_WINDOW_REACH_KB`): a root shader resource view gives no length, so its window of title memory
  ended with its 4 MiB cell, and a mesh's vertex block bound that way that begins near the cell's end read zeros for
  its later streams (triangles to the origin, no normals or texture coordinates: untextured or missing car bodies;
  Darner: a van's 1.1 MB block began 128 KiB below the line). A view with less than 2 MiB left in its cell now asks
  with 2 MiB, so its window runs into the next cell; views inside title buffers ask as before. Line: `root views near
  their 4 MiB cell's end given ... reach`. The cost: more memory copied per frame, memory past the line in two windows.
- `DILIH_ELSEWHERE_LOOKS=1` (off, live; `draw/elsewhere.rs`): a texture picked by index whose pages the title shows
  at another address too is looked at 1, 1, 2, 4, 8, 16, 40, 120 and 400 frames after its upload instead of 4, 12,
  40, 120 and 400. The title fills such textures through the other address with nothing to tell of it: 249 of the 252
  "changed after its upload with nothing to tell of it" lines of drives AO218, AO233 and AO238 were of such textures,
  found 4 to 576 frames late, and a car's body stayed unseen meanwhile (AO218, 298.4 s). Line: `textures shown
  elsewhere looked at densely`; the found ones' `frames_after_upload` should fall to 1 or 2.
- `DILIH_RECHECK_ON=1` (off, to be tried; or a number of frames from 60 on): a texture picked by index is looked at
  five times after its upload (4, 12, 40, 120 and 400 frames apart) for a title that fills its memory after writing
  its view, and then never again; with the switch it is looked at every 600 frames from then on, and a look reads all
  of a texture whose pages the title shows at other addresses too (up to 8 MiB), where it read 48 KiB of it. In run
  AO27 88 of the 98 findings of those looks came at the last one.
- `DILIH_TEX_RECHECK=1` (off, to be tried; `crates/dilih-gpu/src/texrecheck.rs`; from OP-lite `VICTORY_TEX_RECHECK`):
  every texture picked by index that was uploaded whole is kept in a list, and a worker thread hashes all of its bytes
  (not the 48 KiB sample) 4, 12, 40, 120 and 400 frames after its upload or its last change, then every
  `DILIH_TEX_RECHECK_TAIL` frames (400) while the slot shows it; one found changed is due in the next texture pass,
  whose own check and byte budget upload it. At most `DILIH_TEX_RECHECK_MB` (64) MB hashed a frame; a texture that
  changed at three looks in a row is not made due until a look finds it as it was. For textures the title fills
  through another view of their pages after the five sampled looks, or between the sample's windows (black or far-LOD
  surfaces for the rest of the run). Line every 5 s (`texture rechecks, last 5 s`, also with the switch off when the
  sampled looks found untold changes): tracked, hashed, found changed, made due, uploaded again, false alarms, noisy.
  The cost: one thread reading up to 64 MB a frame of title memory.
- `DILIH_STALE_TEXTURES=start` (the rule until run AO52; `head` is the default since): a view the title writes makes an
  older view of other memory stale
  (its slot null, out of the queue until written again) when it starts within 4 KiB of it, before or after. Textures
  shorter than that, packed back to back, took one another off the card (run AO47: about 110 textures of 1 to 3.5 KiB
  read by index had no host texture minutes after load). By default a view is stale only if the new one starts
  where it starts or inside its first 4 KiB or its length, whichever is less, or the other way round. Whatever the
  rule, a line every five seconds counts the slots made stale and those not written again, by what they showed.
- `DILIH_PART_RECHECK=1` (off, to be tried): a texture mapped in part is looked at again every few seconds and left as
  it is while no more of it is mapped than at its last upload; with the switch that look also asks whether its host
  copy was filled from the bytes its memory holds now, and uploads it again where it was not (the title maps pages
  before it writes them). A line of `dilih_gpu::requeue` says the first sixteen and every power of two.
- `DILIH_TABLED_REMAP=1` (off, to be measured): memory mapped or written under a slot a draw read through a table in
  the last 240 frames makes the slot due eight frames on, as a write of it does, and the pass uploads a texture itself
  whose staging buffer no list has used for four frames. Without it such a slot is left to its draw, which may have
  stopped.
- `DILIH_UNMAP_RUNS=1` (off, to be measured): when one `XMemMapPhysicalPagesScatter` call of the title clears pages
  that follow each other, they are unmapped as one range instead of one call per page. A view here can hold many
  pages, and taking one page out of it unmaps the whole view and maps the rest again, with all the notes of both; page
  by page that is done once per page, on the title's frame thread. Each page ends as before (cleared, or showing what
  it showed); a page asked for, or one in the private graphics heap, never joins a run. Applies to the deferred
  unmappings of `DILIH_MAP_DEFER` too. A line every 5 s, with the switch on or off (log target
  `dilih_hle::modules::xmem::unmapruns`, not in the default filter: add `dilih_hle::modules::xmem=info`), counts the
  scatter calls and their time, their unmappings, the runs the switch joins (or would join), and of every unmapping
  the views it cut and their pages mapped again: with the switch off, many pages mapped again means it has work to do.
- `DILIH_XMEM_OWN_SEARCH` (on by default; `=0`: the system's search, as before; Darner's): the title's reservations at
  an address of the layer's choice are placed at the first room a walk of the window finds (`VirtualQueryEx`), and
  that address is given to the system. The system's own search for the title's 3.9 GB placeholder once ran 27 s in
  the kernel holding the address-space lock, and the whole PC froze. Said once at the start (log target
  `dilih_hle::modules::xmem::ownsearch`).
- `DILIH_DLSS_WINDOW_HOLD=1` (off, to be tested; Darner's, on in its play mode): while DLSS loads (`slSetD3DDevice`),
  every free run of [4, 128) GiB is reserved for a moment, so NGX's and CUDA's 36 GB and 20 GB reservations go
  elsewhere; the title's reservations wait for that moment. Without it the window's largest free run fell from 53 to
  4 GB in Darner, and smaller PCs had 2.2-2.5 GB requests refused. Two lines (`dilih_gpu::titlewindow`): held, and
  given back with the window's largest free run.
- `DILIH_AMD_LOSS_GUARD` (AMD cards only; `split` when unset, `relay0`, `off`; Darner's): `split` turns the relay off
  (stage 0, about half the frame rate) on an AMD card without GPU upload heaps (Resizable BAR off) and keeps it with
  them; `relay0` turns it off on every AMD card; `off` leaves `DILIH_RELAY` as set. Darner's players' AMD runs lost the
  card 4.8 times an hour at stage 2 with Resizable BAR and 16 without. It wins over the launcher's `DILIH_RELAY=2`;
  NVIDIA cards are untouched. One line at the start (`dilih_gpu::amdguard`).
- `DILIH_AMD_GLASS_PREPASS=1` (AMD cards only): keeps the breakable glass's alpha prepass (pixel cad3ecfdcdcf2a7d),
  otherwise left out on AMD: AMD's compiler faulted building it in Darner's AMD crash reports.
- `dilih nv-profile` (NVIDIA; never automatic; the launcher's Shader heap button asks first): the driver's shader heap
  for dilih.exe at 2 GiB (`--mb 1024`) in a driver profile "DILIH (shader heap)" (setting 0x001ABC0F). With ray
  tracing the card was lost (0x887A0005) once the 512 MiB heap filled. Needs an administrator prompt; `--status`
  shows what applies, `--remove` deletes the profile.
- `DILIH_MAP_JOIN=1` (off, to be measured): the notes a change of title memory's mapping makes to the GPU side
  (guards, views, descriptor ranges, RT structures; each takes the guards' lock that the submit thread holds while it
  makes memory read-only) are made once per run of pages the change touches instead of once per page, still before
  the pages go and before the change is let go; and the GPU view's page-mapping copies (`CopyPageMappingsBatchX`:
  ranges of one constant page repeated, unmapped runs, runs of pool pages) whose destinations follow each other go as
  one change of up to 64 pages instead of a change per range and page. Every page ends as before; a group whose
  source pages are not all mapped, or whose sources lie among its destinations, goes range by range as before. A line
  every 5 s, with the switch on or off (log target `dilih_hle::modules::xmem::notejoin`; add
  `dilih_hle::modules::xmem=info`), gives the title's mapping calls by kind (count, pages, ms, the longest), the
  copies' ranges and the groups they went in, and the notes asked for and made with their ms.
- `DILIH_HW_RT_FREED_GATHERED` (on by default since 2026-12-03, tested in AO113/AO114; `=0` turns it off; a live
  switch, `DILIH_LIVE_FILE`; native RT only): the ranges a page-mapping copy of the GPU view unmaps leave the native RT
  tables once, at the copy's end before it returns to the title, instead of once per range: the RT manager's six locks
  taken once and its queue, LRU lists and index buffer tables walked once for all of them. With or without
  `DILIH_MAP_JOIN` (which joins the notes per run of views; each run still reaches the tables as one range). The tables
  lose the same entries; only when moves, to the copy's end. A line every 5 s while native RT is on, with the switch on
  or off (log target `dilih_gpu::hwrt::gather`): ranges told one at a time and their ms, copies gathered with their
  ranges, pages, walk ms and the structures they removed (after Darner's 7a9d3fd).
- `DILIH_LANES_PRESSED` (on by default since 2026-12-03, tested in AO113/AO114; `=0` turns it off): the lanes of
  buffers made ahead (`DILIH_ALLOC_AHEAD`) keep serving while memory is short. Without it the PC's lanes are emptied
  whenever commit left is under 1.5 GiB and the card's lane is filled only under 80 % of the card's budget; in the pan
  benches both held for the whole pan, and every buffer was made by the thread that asked (0.8 ms each, a fifth of the
  slow frames' lost time). With it the PC's lanes keep a quarter of their caps (17 MB at most) down to 512 MB of commit
  left (emptied below that, or after an allocation was refused), the card's lane fills while 512 MB of the budget stay
  free, and the standby thread runs at normal priority. A buffer handed out is new and made as the asker would have
  made it. A line every 5 s, with the switch on or off (`dilih_gpu::host::standby::lanepress`), gives per lane the asks
  served ready and made by the asker (ms, the longest), what was made ahead and its cost, the ms the askers were
  spared, and how often pressure held a fill back.
- `DILIH_HW_RT_FREED_GATHERED=1` (on by default since 2026-12-03, see above; settled by DILIH_HW_RT_GATHER_SETTLE; a live switch, `DILIH_LIVE_FILE`; native RT only): the ranges
  a page-mapping copy of the GPU view unmaps leave the native RT tables once, at the copy's end before it returns to
  the title, instead of once per range: the RT manager's six locks taken once and its queue, LRU lists and index
  buffer tables walked once for all of them. With or without `DILIH_MAP_JOIN` (which joins the notes per run of
  views; each run still reaches the tables as one range). The tables lose the same entries; only when moves, to the
  copy's end. A line every 5 s while native RT is on, with the switch on or off (log target
  `dilih_gpu::hwrt::gather`): ranges told one at a time and their ms, copies gathered with their ranges, pages, walk
  ms and the structures they removed (after Darner's 7a9d3fd). The kept ranges are shared by all threads: a
  structure build or copy, or a top level looked up for a dispatch, while some wait walks them first, so a build our
  translating threads run during the copy (`DILIH_THIN=1`) is not taken away again at its end, nor finds the old
  mapping's structures; the line counts those early walks. `DILIH_HW_RT_GATHER_SETTLE=0` (on by default; only with
  the gather): the copy's end alone, as first ported.
- `DILIH_LANES_PRESSED=1` (off, to be measured): the lanes of buffers made ahead (`DILIH_ALLOC_AHEAD`) keep serving
  while memory is short. Without it the PC's lanes are emptied whenever commit left is under 1.5 GiB and the card's
  lane is filled only under 80 % of the card's budget; in the pan benches both held for the whole pan, and every
  buffer was made by the thread that asked (0.8 ms each, a fifth of the slow frames' lost time). With it the PC's
  lanes keep a quarter of their caps (17 MB at most) down to 512 MB of commit left (emptied below that, or after an
  allocation was refused), the card's lane fills while 512 MB of the budget stay free, and the standby thread runs at
  normal priority. A buffer handed out is new and made as the asker would have made it. A line every 5 s, with the
  switch on or off (`dilih_gpu::host::standby::lanepress`), gives per lane the asks served ready and made by the asker
  (ms, the longest), what was made ahead and its cost, the ms the askers were spared, and how often pressure held a
  fill back.
- `DILIH_WS_FLOOR` (off unless set, to be measured; a live switch, `DILIH_LIVE_FILE`): a hard minimum working set
  (`SetProcessWorkingSetSizeEx`, `QUOTA_LIMITS_HARDWS_MIN_ENABLE`), so that while the PC is short of RAM Windows
  trims other processes and the file cache's standby pages before ours. In the pan benches free RAM falls under 1 GB
  and Windows trims our working set (AO116: 18.0 to 13.0 GB while our commit grew); the trimmed pages fault back,
  thousands a frame, some from the page file. `=1` (or `follow`): the floor follows the working set up in 256 MB
  steps, never down while on, up to `DILIH_WS_FLOOR_MOST_PCT` % of the PC's RAM (50 unless set, 10 to 80);
  `=<MB>` (256 or more): that floor, held to the same most; `0`: the process's own limits again (the soft maximum
  stays). Nothing is read in or locked; pages above the floor and memory we let go leave as before. A floor Windows
  refuses is asked 1 GB lower (down to 1 GB), and not raised again for 30 s. A line every 5 s while the switch or a
  live file is set (log target `dilih_gpu::wsfloor`): the floor, the working set and the MB it fell between frames,
  the whole PC's transition (pages back from the standby or modified lists), demand-zero and hard faults and pages
  written out, our faults, free RAM, and since the start per second with a floor and without, with the faults and MB
  the floor kept (the difference of the rates, an estimate for stretches of the same scene). The frame log's
  `faults:` field now also gives the whole PC's transition and demand-zero faults of each frame.
- `DILIH_MAP_SPLIT` (on unless `0`): a line every 5 s (log target `dilih_gpu::mapsplit`) that splits the time inside
  the title's memory mapping calls by step: the wait for the runtime's views lock, the wait for readers in place,
  `UnmapViewOfFile2`, placeholder cuts, `MapViewOfFile3`, commits, and our notes of the change, those split again
  (the wait for the guards' lock, opening guards, the views' record and the wait for it, descriptor ranges, in place
  let go, read-back tickets, ray tracing's tables, copies and windows let go); how much of the calls' time their
  threads ran (the rest they waited); calls over 5, 50 and 100 ms; the longest call with its kind, address, pages and
  own split; the calls made off the title's threads (`DILIH_MAP_DEFER`); how long the pool discard held the views
  lock; our hard faults against every process's; the PC's commit left, the least in the window, and each growth of
  the page files with its time. Under a microsecond a call; the line is made on a thread of its own.
- `DILIH_SECTION_PAGES=<pages of 64 KiB>` (256 = 16 MB sections by default since AO237: map 76-103 -> 2.5 us a call, unmap 135-167 -> 11 us; `=0` one section per allocation; read at the start, as sections are made
  when the title allocates; from the CGBJ fork via OP-lite and HotScarlett, whose launcher sets 256): the title's
  physical pages in sections of that many pages (256: 16 MB) instead of one section an allocation (its pool: one
  section of 6.1 GB). Windows keeps each section's list of views and walks it under the section's lock when it moves
  a page (trimming, large pages); every mapping call adds or takes a view there. Their kernel trace: a map call 53 ->
  3 us, an unmap 99 -> 11 us. Bytes and addresses stay the same: a run over a section's end is a view a section,
  DirectStorage writes over a cut go run by run, the pool's linear view is told by its mapping call of 1 GB or more
  (the pool discard and `DILIH_GPU_ONLY`), and renderer port 1 (`DILIH_PORT_CONSTANTS=1`) leaves a split 32-bit heap
  where it is. A line at the start (`DILIH_SECTION_PAGES: ...`, and per split allocation its sections); the mapping
  calls' line (`DILIH_MAP_SPLIT`) ends with each `MapViewOfFile3` and `UnmapViewOfFile2` call's mean in us and the
  sections made.
- `DILIH_COMMIT_AHEAD` (off unless set, to be measured; a live switch): the page file grown ahead of need. In AO146
  every mapping-call freeze over 200 ms lay in a 5 s window where the PC's commit was nearly gone (183 MB left) and
  Windows grew the page files by about 1 GB. `=1`: ten times a second, while less than 2,048 MB of commit is left, a
  thread of ours asks for a committed section (mapped nowhere: no RAM) a little larger than what is left, so that
  Windows grows the page file while only that thread waits, and closes it; and it keeps a cushion of 1,024 MB of such
  sections, given back 256 MB at a time when less than 1,024 MB is left. `=<low>` or `=<low>,<cushion>` in MB. A
  refused request is not made again for 30 s. The page files end up to low + cushion MB larger. Line every 5 s once
  on (`dilih_gpu::commitahead`): commit left, requests, refused, growth that did not stay, MB grown, cushion.
- `DILIH_MAP_DEFER=1` is now a live switch (`DILIH_LIVE_FILE`), for an A/B of unmappings applied on the `dilih-map`
  thread against in the call.
- `DILIH_MAP_ONCE=1` (off unless set; a live switch; after readmet3xt-lab/foxhound 9d16e4d, itself after
  VIctory-NVIDIA 59605c93): a page-mapping copy of many ranges done one page after the other (`DILIH_MAP_THREADS=1`,
  soft copies, `DILIH_MAP_RUNS`) took the page table and the change of mapping (which waits for every read of title
  memory in place) once a range, and every note for the texture pass took that list's lock, which DirectStorage's
  workers take for every request. With `1` the call takes the page table and the change once and its notes go into
  the list at its end under one take, before the change is let go; side by side (the default threads) each group of
  64 pages gathers its notes the same way. Aimed at the frame log's "remapping: N calls X ms" (10-37 ms in long frames
  while the camera turns); its "calls" count falls with it. Cost: readers in place wait for the whole call. Line every
  10 s (`dilih_hle::modules::xmem::maponce`): `page-mapping copies the once-per-call way ...` with the calls and
  ranges done once, the lock takes saved, the groups gathered, and the texture-pass notes' ranges against takes.
- `DILIH_MAP_DISCARD_YIELD` (off unless set, to be measured; a live switch): the pool discard (`DILIH_POOL_DISCARD`)
  holds the runtime's views lock, which every mapping call of the title's takes, for up to 1,024 pages (64 MB) of
  resets at a time. `=1`: 16 pages a hold, and before each hold it waits up to 4 ms until no mapping call of the
  title's is under way; `=N`: N pages a hold. The same pages are discarded under the same checks.
- `DILIH_LETGO_BOUNDS` (on since AO172: let-go time 2,645 -> 49 ms, frames over 100 ms 97 -> 74 with pans; `=0` off; a live switch; `verify`): once any title memory is in
  place (one region of renderer port 1 is enough), every note of a mapping change took the windows' and the buffers'
  tables for writing and walked 256 buffers to let go what is in place there, twice a page, and each take made every
  thread forget what it had found in those tables. AO170: 776,189 such walks, 2.9 s, none of which found anything; one
  copy of 1,812 pages while panning spent 56.7 of its 66.7 ms there, waiting for the submitting thread. With `1` a
  change outside the lowest and highest address anything was ever placed at takes no lock; inside them as before.
  `verify` walks as before and counts copies let go outside the bounds (must be 0). Line every 10 s (log target
  `dilih_gpu::inplace`); the mapping calls' line (`DILIH_MAP_SPLIT`) shows it as "in place let go".
- Storage requests (DirectStorage) are read, inflated (zlib) and unpacked (BCPack) by a pool of workers. While the
  camera pans (run AO97) that is about 3,450 requests a second (32 KB read, 67 KB written each on average) and 63 ms of
  processor time a frame on the workers. Each worker keeps its buffers (source, inflated stream, BCPack's records)
  from request to request instead of allocating them for each. The number of workers scales with the PC:
  - `DILIH_DSTORAGE_WORKERS=<n>`, `physical` or `all` (unset: half the logical processors, 2 to 8; 8 on an 8-core,
    16-thread PC, where it was 16 before): how many workers run; `all` is one per logical processor, as before.
  - `DILIH_BCPACK_AVX2` (on unless `0`; read once): BCPack's lanes on AVX2 (from foxhound, Texbirds' 2262afb),
    byte for byte what the scalar lanes give (tests on every layout, valid and damaged streams), 1.6x the lanes and
    1.4x the whole unpack on synthetic streams (`bcpack_avx2_speedup`, `bcpack_throughput`); `0` the scalar
    lanes; `verify` runs both, keeps the scalar result and counts streams that differ (`bcpack_avx2_mismatches` on
    the `dstorage: last 5.0 s` line, must stay 0). A CPU without AVX2 takes the scalar lanes.

  The switches below are off unless set and have not been through a game run:
  - `DILIH_DSTORAGE_PRIORITY=below` (or `lowest`): workers inflate and unpack below normal priority, so the title's
    threads and ours (the submitting thread is above normal) go first. Only the arithmetic runs lowered, into a buffer
    of the worker's own; reads, writes and locks stay at normal priority.
  - `DILIH_DSTORAGE_LATE_DECODERS=<n>`: while the title's frame has run past `DILIH_DSTORAGE_LATE_MS` (34 unless set),
    at most n requests inflate or unpack at once; the others wait, each at most `DILIH_DSTORAGE_LATE_HOLD_MS` (50
    unless set).
  - `DILIH_DSTORAGE_CACHE_MB=<n>`: the last n MB of decompressed results are kept by file, offset and sizes, and a
    request for the same source again is copied from there. Worth it only if the streaming line below counts many
    sources decompressed again.
  - `DILIH_DSTORAGE_DISK_CACHE_GB=<n>` (0 or unset: off; 4 is a fair size): decoded results kept on disk across
    runs, at most n GB, in `<DILIH_CACHE_DIR or %LOCALAPPDATA%\dilih\cache>\dstorage` (`data.bin`, `index.bin`). Key:
    the source file's path, size and time written, offset, sizes and compression, so an updated game finds nothing
    old. A lookup never waits (index busy: a miss) and never reads the destination; a miss decodes as before; results
    are written by one thread below normal priority from a bounded queue (full: dropped), never while the drive has
    under 20 GB free. The oldest go once the cap is reached; the index is saved every 30 s (renamed over) and checked
    on start, and every hit's hash is checked, so a crash costs results, never wrong bytes. Line every 5 s
    (`dilih_hle::modules::dstorage::disk`): hits and MB, misses, MB written, decoding ms saved, lookup p99, drops.
  - `DILIH_DSTORAGE_HIT_DIRECT=1` (off unless set; read once; with the disk cache): a hit whose destination is an
    address is read straight into it (opened, then noted written, as raw reads are; the hash checked on the bytes
    there) instead of into the worker's buffer and copied. Physical-page destinations take the copy as before. A bad
    entry is a miss whose read wrote only within its length, which decoding then writes whole.
  - `DILIH_DSTORAGE_STAGES=1` (off unless set; read once; a measurement): the `dstorage: last 5.0 s` line gets
    `stages=` with worker-seconds per second of each stage, against `busy_workers` (wall time): `cpu` (the workers'
    processor time, `GetThreadTimes`), `lock` (the scheduler's lock after a request), `hit_read`/`hit_hash`/`miss`
    (disk cache), `put` (into the disk cache, its copy included), `keep` (memory cache), `read_raw` (uncompressed read
    into the destination, inside `fill`), `read_src` (compressed source into the buffer), `fill` (all writing of the
    destination's bytes), its bookkeeping `open` (`kernel_writing`), `noted` (`kernel_will_write` /
    `title_memory_written`), `pool` (`cardonly::pool_writing`), `pages` (page list and window), `written`
    (`xmem::pages_written`); then `faults_in_fill` (the process's page faults during fills, summed, so high when
    workers fill side by side) and the process's `faults` per second.

  Any of the last four makes a request decompress into a buffer of the worker's and then copy it (one copy more); on
  a bad stream that leaves the destination unwritten where before it held what was written. The streaming line says,
  for the requests of each second: mean and longest time from the title's submit to done (what pop-in waits for), the
  mean time to a worker's start, the time held back for late frames, the workers' time inflating and unpacking, the
  requests whose source was decompressed in the last 30 to 60 s already, and those served from the cache.
  - `DILIH_DSTORAGE_ZERO_COPY` (on; `=0` turns it off. AO140 on the deck: 23.0 fps against 21.8, frames over 100 ms
    42 against 40, picture clean): a raw (uncompressed) request whose source is
    title memory and whose destination is physical pages that are not one run is written from the source where it
    lies, not first copied into a buffer: one copy instead of two. Compressed sources in memory are already inflated
    and unpacked where they lie, switch or not. The buffer was no snapshot: the title keeps a source unchanged until
    its request completes, and a retry read it again anyway. The bytes are read with the same plain loads as before,
    so a guard on the source page meets them as it did. A source that is itself a view of the destination's pages
    still goes through the buffer. The streaming line counts `read in place N (M MB not copied)`.
- `DILIH_BURY_PACE=<ms>` (on by default since 2026-12-03 at 2 ms, tested in AO113/AO114; `=0` turns it off): what the
  title let go of while a submission could still use it (texture copies, copies of title memory, resources slots
  showed, ray-tracing buffers) is dropped by a thread of ours ("dilih-bury") once that submission and the usual lag
  have finished, in slices of `<ms>` with a 1 ms pause between them, instead of all at once by the thread that saw the
  submission finish (the submitting thread or the one landing flights). In the pan bench that drop was 7 % of the time
  lost in frames over 100 ms, and one frame of 311 ms in run AO107 spent 302 ms in it. Objects are still dropped whole
  and only after the card is done with them; they are only dropped later. With the switch the drop also finds due
  objects behind one pushed out of order (the idea of Darner's PR #81, rewritten), looking no farther than the deepest
  out-of-order push of the last two seconds (16 submissions at most). A line every 5 s (`dilih_gpu::host::burypace`),
  on or off: objects dropped and their time, the most in one frame, the longest drop (or slice) and with the switch the
  longest single drop by type, how many wait and the longest wait, and the pushes out of order.
- `DILIH_SWEEP_SLICES=<ms>` (on by default since 2026-12-03 at 2 ms, tested in AO113/AO114; `=0` turns it off): the
  once-a-second sweep runs a step a frame (seven steps, the same calls in the same order) instead of all at once on the
  submitting thread. Under memory pressure the sweep lets every spare scratch chunk go (about 125, 80 MB, 15 to 27 ms a
  sweep in run AO107): they are taken out of the pool at once as before and dropped a few a frame, each slice dropping
  them for at most `<ms>` (between rounds a slice drops one at least). With `DILIH_DROP_ASIDE=1` they go to that thread
  instead. A line every 10 s (`dilih_gpu::host::sweepslice`): rounds, slices, their mean and longest time and its step,
  chunks dropped and still carried. Without the switch the sweep's own line (`dilih_gpu::host::sparetrim`) times it by
  part, as before.
- `DILIH_ROOM_SLICE_MS=<ms>` (off, to be measured; 0.1 to 100, read once): a look of the room rule (the sweep's step
  "idle texture copies", `resource::let_go_idle`, which lets host copies of title textures go while the card is full)
  stops once it has run `<ms>`, and the rest of its pass goes on at the next look, or between the sweep's rounds in a
  slice a frame (`DILIH_SWEEP_SLICES`): the same copies in the same order as one whole pass, by the room aim and idle
  time it began with; only spread out. In the pan bench AO285 that look took 40 to 100 ms at its longest in every
  10 s once the card was full. With the switch the sweep line adds the passes cut short and the room rule's longest
  look. A cut pass lets go of the room it aims for later than before: the card may stay full a little longer.
- `DILIH_TRIM_WHILE_CARRIED=0` (on, as before; `=0` to be measured): the sweep lets no spare scratch chunks go under
  memory pressure while chunks it let go last time are still carried, not yet dropped (`DILIH_SWEEP_SLICES`). Run
  AO291 stopped the trim-and-take-back loop with `DILIH_TRIM_IDLE=1 DILIH_DROP_ASIDE=1`; this is the guard in the
  sweep itself. Nothing changes while the carry is empty, nor with `DILIH_DROP_ASIDE=1` (the chunks are not carried).
- `DILIH_TAKE_BLOCKS=1` (off, to be measured; from Darner): a copy of a title buffer in the card's memory sends up only
  the 4 KiB blocks whose bytes the title changed. A refresh reads what the write watch found written, compares it
  4 KiB at a time with the copy's CPU side (what the card holds) and copies and sends only the blocks that differ;
  without the switch every byte found written goes up, but for pages only a landing of shader writes touched
  (`DILIH_LAND_ECHO`). Not for copies whose shader writes stay on the card (`DILIH_WC_NO_BACK`, `DILIH_COHERENT_SET`),
  nor with `DILIH_UPCOPY_CHECK=1`. `=verify` does the same and, for a sample of the takes, has the up-copy check's pass
  look at the blocks left out on the card ahead of the sends: words there that are not the CPU side's are bytes a
  whole send would have changed. A line every 5 s (`dilih_gpu::host`): takes, copies, MB compared, sent and left,
  the time in them, and with `=verify` the words that differ (must be 0 or near it). Why no changed byte is left out:
  `crates/dilih-gpu/src/shadow/blocks.rs`.
- One line a second, `dilih_gpu::streamlog` (`DILIH_STREAM_LINE`, on; `=0` off): megabytes read from disk and written
  by the storage workers, the title's own file reads, mapping calls with their time and the megabytes mapped and
  unmapped, textures uploaded, left as the same and let go, stand-ins shown, the queue (slots, new and due with the
  oldest one's age in frames and seconds, due again, waiting for memory, in part), passes stopped for want of memory to
  commit or cut to a smaller budget and what is left, what the switches above repaired, pipelines made and loaded
  while playing, and the audio rings.
- Ahead of every bake a line names up to twelve of the slots that were not all there, with the texture's size, format,
  levels and layers, the view's kind and levels where it is not a plain one, and how much of its memory was mapped
  (`DILIH_BAKE_SOURCES`, on; `=0` off). These are the heap's due slots, not only the bake's sources.
- `DILIH_BAKE_TRACE=1` (off; `=2` with the terrain's page writes): which textures a bake draw may pick, and what is
  held of each. For every bake, once the fence behind its list is set: one line with when its pass read, when the
  title submitted its list, asked for the fence and when the fence was set; one line for each source that is not whole
  (the slot, the texture and its view, bytes mapped, a letter a level for bytes, zeros or pages away, what the host
  slot shows, whether the host copy holds what the memory holds now, when its memory was last mapped and unmapped
  against the read, and whether the draw names it); one naming the whole ones. Every five seconds the draws of one
  frame are looked at the same way and the sources not whole are said with the programs of the draws that name them.
  The slots a draw picks by a number are a guess: every word of its small buffers, constants and material record that
  is the number of a slot with a texture view. Costs a lock at every mapping call and, at the frame looked at, a read
  of up to 128 MB of texture memory: not for a run that measures frame rate.

- `DILIH_THIN_RUSH=1` (off, to be tried; live): when the thread that takes the title's submissions out of the line
  stands at a wait (a memory value, a fence) while another queue's submission, which may meet it, still has lists
  being translated, those lists go to the very front of the translating threads' line, ahead of the other submitted
  ones (which come later in the title's order and may stand behind the same wait). AO245: that thread stood 10.3 ms a
  frame at memory values, all of it with another queue's lists still being translated (lists 18 ms behind their
  submission, the 6 translating threads 82-86 % busy). Line: `recordings rushed to the very front ...
  (DILIH_THIN_RUSH=..)`; the time stood is on `our thread stood, per frame ... at a memory value`.
- `DILIH_ASYNC_PRELUDES=1` (off, to be tried; live): each list's prelude (the barriers that move its textures to
  the states the list starts in, the twins' copies, the uploads copied ahead) is planned by the submitting thread
  in the lists' order, as before, and recorded into its list by a thread of its own (`dilih-prelude`; two or more
  waiting side by side on helpers) while the submitting thread goes on with the next lists' steps, the fills, the
  last refreshes, the snapshots and the take of copies in the card's memory; it waits for them before the lists are
  put together. Line with the frame-rate line: `preludes per frame (DILIH_ASYNC_PRELUDES=..)`: preludes, ms planned
  on the submitting thread, ms recorded on the worker and on the submitting thread, ms the submitting thread waited
  for the worker. Expect 1.5-2 ms of the submitting thread's frame off (AO207: preludes 2.25 ms, 1.41 in the driver).
  Not with `DILIH_REFRESH_OVERLAP=1`. After Darner's `DARNER_ASYNC_PRELUDES` (c655878).
- `DILIH_SUBMIT_SPLIT=2` (off, to be tried; live; needs what `=1` needs, which is no longer
  `DILIH_RELAY_COPY`: with it off the relay's fetches go to the drawing queue behind what the sender has put there): the split of preparing and sending
- `DILIH_CARD_STEPS_ASIDE=1` (off, to be tried; live; with `DILIH_CARD_STEPS`): the copies and barriers of the
  list of steps done on the card (2,000-3,000 commands a submission in a camera turn) are recorded by a thread of
  ours (`dilih-card-steps`) while the submitting thread goes on with the lists' steps, the fills, the last
  refreshes, the snapshots and the take of copies in the card's memory. The submitting thread plans the steps and
  hands the helper its own references to the command list and the buffers; it does not touch that command list
  until it has waited for the helper, then closes the list itself, before the lists are put together. A panic on
  the helper stops the run with its reason, never a wait without end. Line with the steps-on-the-card line:
  `steps on the card recorded aside per frame (DILIH_CARD_STEPS_ASIDE=..)`: lists, copies recorded on the helper,
  ms on the helper, ms the submitting thread waited for it. foxhound measured steps on the card 5.2 -> 3.3 ms and
  the submitting thread 4.5 ms shorter at the median, 10.5 ms at the 99th percentile (8 cores). After foxhound's
  `VICTORY_CARD_STEPS_ASIDE` (PR #404 by leixner, e922ac0).
- `DILIH_STEP_GATHER=1` (off, to be tried; read once; with `DILIH_CARD_STEPS`): a level of the steps done on the
  card reads its places into the buffer between by one dispatch for each host copy read (a thread copies a piece
  of at most 256 bytes, listed in upload memory of the list) instead of one `CopyBufferRegion` each: the fills read
  a few hundred bytes each, nearly all out of the 174 MB heap's host copy, thousands of tiny copies the card runs
  one after another. Same bytes; a level with a read that is not whole dwords at a dword's place, or more pieces
  than 256 KiB of entries hold, is copied command by command as before. Works with `DILIH_CARD_STEPS_ASIDE`. Line
  with the steps-on-the-card line: `reads of the steps on the card gathered per frame (DILIH_STEP_GATHER=1)`:
  dispatches, pieces, levels copied command by command. Expect less card time in front of each submission while the
  camera turns; not measured (OP-lite had it off). `crates/dilih-gpu/src/host/stepgather.rs`; from OP-lite's
  `VICTORY_STEP_GATHER` (after ProjectLeonida/mandy's `LEONIDA_STEP_GATHER`).
- `DILIH_PLACED_FILLS=1` (off, to be tried; read once; with `DILIH_CARD_STEPS`): a fill of a constant buffer
  through a slot of its own, behind a copy at its place in a list (`DILIH_COPIES_IN_PLACE`) and reading only bytes
  that copy writes, has its slot pointed at those bytes in the copy's destination host copy on the card, instead of
  holding the submission until the flights that may write the copy's source or destination have landed (or the plan
  refusing for it). Taking such fills keeps the plan to the order, as `DILIH_PLACED_ORDER=1` does, and cuts a
  submission behind the copy's list where needed. Left to the old wait: fills into buffers, reads past the copy,
  bytes something behind the copy reads on the CPU, copies taking a source on the CPU flights may write, places not
  on 256 bytes. Covers what `DILIH_FILL_FROM_PLACED` does not (a copy out of a host copy shaders write). Line:
  `fills behind a copy at its place shown that copy's bytes on the card, per frame (DILIH_PLACED_FILLS=1)`; the
  steps-on-the-card line's `submissions refused and waited` should fall. OP-lite, RTX 3060: refusals 0.8-1.0 ->
  0.00 a frame, waiting for flights 72 -> 0.1 ms. `crates/dilih-gpu/src/host/placedfills.rs`; from OP-lite's
  `VICTORY_PLACED_FILLS`.
- `DILIH_SUBMIT_SPLIT=2` (off, to be tried; live; needs what `=1` needs): the split of preparing and sending
  (`-SubmitSplit`, `=1`) with four rules after Darner's mode 2, each for a way `=1` can show a wrong frame: the slots
  steps on the card fill are written by the preparing thread, never left to the sender (with `DILIH_OFF_LINE=1`); a
  submission with bytes to send and no send memory of its own is recorded and sent by the preparing thread; one
  that uses memory the card owns mapped on the queue (`DILIH_POOL_MIRROR`, `DILIH_WINDOWS_TILED`) is sent by the
  preparing thread; the sender's record of a take reads the copies' hashes as the take saw them. Line with the
  frame-rate line: `DILIH_SUBMIT_SPLIT=.. per frame`: submissions prepared, sends moved to the sender, kept on the
  preparing thread by reason, reads of hashes made after their take; with `=1` the same counts say how often a rule
  would have held (each a possible wrong frame). Darner: preparing 43.4 -> 27.3 ms a frame, frames over 50 ms 8.5/s
  -> 2.2/s; expect 5-7 ms of the submitting thread's frame off here. `src/host/split2.rs` says why each rule.
- `DILIH_REFRESH_OVERLAP=1` (off, to be tried; `=verify` first): the refreshes a submission does in front of its
  lists' steps (buffer copies and textures, on the kept `dilih-wide` threads) go on while the thread that prepares
  the submission goes over the steps, and are joined before the first step that needs the copies' bytes (a title
  buffer copy, a step of ours, a range given to shaders, the end of the steps). Before, that thread stood there
  until the last refresh was done and only then went over the steps. `=verify` reorders nothing and measures: a line
  every five seconds, `refresh overlap`, says how long the refreshes in front took, how long the steps were gone
  over before the first thing that needs the copies, and how much of that could have run beside them (the most `=1`
  can take off "in the lists' steps"). With `=1` the line says what was overlapped, what joined, how late the kept
  threads began, and a count that must stay 0 (a join at a place the code did not name). Needs the refreshes in
  front (`DILIH_JOIN_PARTS`, on in the launcher's fast configuration).
- `DILIH_WIDE_READY=<microseconds>` (off, to be tried; `1` is 300, at most 2000): the kept threads are woken when a
  submission is about to refresh in front, and stay awake that long for the work, so they begin a burst at once and
  not 50 us or more into it. Costs processor time while they wait; the `refresh overlap` line says how much.
- `DILIH_WIDE_SPIN=<microseconds>` (100 unless given, `=0` off; live; at most 2000. AO149: worst frame 197 -> 140 ms,
  frames over 100 ms 10 -> 8, the title's threads not slowed): a refresh helper
  that finishes a job stays awake (a pause loop that yields its processor every 20 us to a thread ready on it)
  while a call of the helpers began or ended less than that long ago, so the next call's work is taken without a
  wake-up; the thread that handed work out waits awake that long for the last job before it sleeps. Costs
  processor time; the line below says how much. `DILIH_WIDE_SPIN_HELPERS=<n>` (unset: 1; live) is how many
  helpers may stay awake so at once (one awake taker starts a call at once; each costs a processor). `DILIH_WIDE_INLINE_US=<microseconds>` (off; live; at most 2000):
  a call's numbers are done by the calling thread alone until that time has passed, and only what is left then is
  handed out, so short calls wake nobody. Both keep every job done exactly once and waited for (argued in
  `shadow/handoff.rs`). A line every five seconds, `refresh helpers' hand-off` (also in the submit bench's report,
  and while off): calls a frame, done alone, with no helper taking part, the caller's time in them (handing out,
  after its own share, its own wake-up after the last job), how soon the first helper began (woken or found
  awake), the waits awake and the helpers' time awake, the gaps between calls, an estimate of the ms saved;
  `DILIH_WIDE_MEASURE=1` adds the calls by their work on all threads.
- `DILIH_CLEAN_STAMP=verify` now says, in every build, what the look lacked each time it did not confirm a stamped
  answer (a range given to shaders, an asking over the range, a note of the copy's, a write noted since), and
  compares those copies' bytes with title memory: the last count and the bytes that differ must be 0 before
  `DILIH_CLEAN_STAMP=1` is tried. `DILIH_STEP_DIGEST=verify` asks once per copy whether shaders may be writing it,
  so a flight landing between its two looks no longer counts as a difference.
- `DILIH_TABLE_GROUPS`, `DILIH_MEMO_STAMP`, `DILIH_ALIAS_STAMP` (`=1`; off, to be tried, `=verify` first): less work
  where a recorded list finds its descriptor tables as it left them. Groups: the entries a program reads through one
  table, all made readable earlier in the list with nothing changed since, are passed over together after one lookup
  and a comparison of their 32 bytes each, not looked up one by one (needs `DILIH_TABLE_MEMO=1`, on in the launcher).
  Memo stamp: a remembered entry's host copy is looked up under its texture's lock only if any host copy, or any
  texture the host writes, changed since the last look, or the frame or tenth of a second did. Alias stamp: the same
  for the look at each slot known ready whether it shows an aliased texture (`DILIH_LIST_ALIAS_EXACT=1`, on in the
  launcher). `=verify` does all work as before, uses its result and counts where it differs from what the switch would
  have left as it was. With any of them set, a line at the frame lines, `tables taken as known per frame`, says the
  hits, the sampled nanoseconds of both ways and the milliseconds saved by them (all recording threads, not frame
  time); its three "must be 0" counts have to be 0 before `=1`.
- **List translation, less CPU** (`crates/dilih-gpu/src/listcpu.rs`; each `=1`, off, live, to be measured): the
  lookups every draw repeats on the four `dilih-list` threads, answered from what the thread found before while a
  cheap count says nothing changed, and locks and reference counts the threads took on the same lines. AO136 (deck,
  60 s sample): the list threads take 122.6 ms of CPU a frame, and the submitting thread stood 8.4 ms a frame at lists
  still being translated. A line at the frame lines, `list cpu switches per frame`, gives each one's answers from
  the thread's table against those asked the old way.
  - `DILIH_KEEP_LEAN`: a heap slot's hold of what it views is compared with the resource before it is cloned (the
    list's scratch and the graphics heap's copy were cloned and dropped again for nearly every constant buffer slot),
    and what a slot lets go is retired with a batch of the thread's own (32, or 50 ms), under one lock, numbered as
    before: nothing is dropped sooner; a thread holds at most 31 such resources a little longer.
  - `DILIH_PLACED_CACHE`: the resource of a placed texture (each placed view a draw reads asked a map under one lock
    of all threads, by fifteen words) from a table of the thread's own; the map's entries never change or go.
  - `DILIH_VIEW_CACHE`: the view a record names, without the table of views' shared lock, from the thread's table
    while no entry of its group (one of 4,096) was forgotten since (the title releasing a resource); placed views'
    shapes are never changed.
  - `DILIH_HOSTED_LEAN`: which host copy a texture has (the table memo's check, a list's state changes), from the
    thread's table while no host copy changed and the texture was used this moment already: no lock, no reference
    count; a state change of a copy the list holds already is found by its address. Whether a texture can have a
    colour twin is read from its description (depth with unordered access), not under its lock.
  - `DILIH_FOUND_LOOSE`: windows of title memory outside buffers are remembered by the thread as buffers' copies are
    (`DILIH_QUICK_FIND`), handed out under the same checks, so that a window let go is never handed out.
  - Live now as well, so the same run can try them: `DILIH_MEMO_STAMP`, `DILIH_TABLE_GROUPS`, `DILIH_ALIAS_STAMP`
    (above; verified 0 differences in AO77/AO78) and `DILIH_BIND_SAME` (`=1`, off, never run in the game: `=verify`
    first; a bind with the same pipeline, heaps, depth, root arguments and descriptor bytes as the last one, with
    nothing changed in the list since, records nothing; its line `same binds` gives hits and the counts that must be 0).
  - `DILIH_LIST_REUSE` (on since AO188, `=0` off, live; `listreuse.rs`, `draw/reuse.rs`, `host/renew.rs`): a list's reset empties
    the maps and vectors of its draw state and of its submission-time steps and keeps their memory, where it dropped
    them and every recording grew them again from nothing (the table memo, the fresh tables and their readers' lists,
    the root views, the refreshed ranges, the steps). AO187 (CPU sample, six `dilih-list` threads, 215 lists a frame):
    about 3.7 ms a frame of the translating threads' 115.8 in that growth, and more in the frees. An emptied
    container answers as a new one does (none is walked in its own order), so the host lists get the same calls; one
    grown past 4,096 entries is let go of as before. Its line: `list containers kept over resets`.
  - `DILIH_LIST_REUSE_MOST=<entries>` (live; unset, 0 or under 4,096: 4,096, as before; with `DILIH_LIST_REUSE`; never
    run in the game): the room past which a reset lets go of a container. AO207 (CPU sample, 34,700 calls a frame):
    the table memo's growth is still 2.1 ms a frame of the translating threads' 122.4, the fresh tables' 0.5, with
    only 2.8 containers a frame let go of: the few long recordings grow theirs from nothing every frame (AO199, 73,800
    calls: 10.5 a frame). `32768` keeps them; only memory is kept, so the host lists get the same calls. A table
    memo entry is 112 bytes (`32768`: up to 3.7 MB a long list, `65536`: 7.4); the line gives the MB the lists reset in a frame
    held, and the limit.
  - `DILIH_VIEW_REUSE` (`=1`, `=verify`; off, live; never run in the game: `=verify` first; `descriptor/host/view_reuse.rs`):
    a translating thread keeps the host view descriptors it made for its lists' views (buffer shader and unordered
    access views, texture shader views) in a heap of its own, 32,768 of them, and the next list that asks the driver
    for a view of the same host resource with the same description gets a copy (`CopyDescriptorsSimple`) where it
    called `CreateShaderResourceView` or `CreateUnorderedAccessView`. AO187: 11.6 ms a frame of the translating
    threads' 115.8 in views made for a list, 4.4 of it inside the driver's `CreateShaderResourceView` for buffers
    (19,000 or more a frame at about 220 ns). Every lookup before the driver's call is made as before (the host copy,
    a copy of the view's own bytes, levels, stand-in formats), so only the call is left out. A kept descriptor is
    found by all the driver was given (the call, the resource, each field of the description) and by its resource's
    owner, which the entry holds weakly: a released or replaced host copy is another owner and is never found.
    Constant buffer views, samplers, structures, raw twins and the title's own heap slots are made as before. Its
    line: `view descriptors reused over lists` (hits, misses, mismatches, what each part costs, ms saved or, at
    `verify`, that would be saved).
  - `DILIH_PLACED_OFFSET=1` (the start command sets it since AO194: CPU a translated call 2.87 -> 2.74 us, frames over 100 ms 3.5 -> 0.5, card +2.4 ms; off unset; read once at the start: it changes translations, so it is part of the shader
    cache's key; never run in the game; `descriptor/host/placed_offset.rs`, `dilih-shader`'s `emit::placed_offset`)
    with `DILIH_PLACED_OFFSET_VIEWS` (`1` unless set, `0`, `verify`; live; only with the first): the title places its
    per-draw buffers at addresses that move every frame, so each is another view record every frame and a list makes
    a host view for it (AO191: 12,396 of the 14,809 views new to their recording a frame are of placed memory; AO187:
    buffer views made for lists 8.1 ms a frame of the translating threads' 115.8, 4.4 of it the driver's
    `CreateShaderResourceView`). With the switch a translated program adds two words the host keeps per view-heap slot
    to every raw read and write it makes through a descriptor table's view: the byte the title's view begins at in
    the slot's view, and the title's view's bytes (a read past them gives zeros and a store is dropped, each dword by
    itself, as through a view of just those bytes; a buffer's size asked of the slot is the title's view's). The
    words lie behind the strides in the buffer of `t252, space 1` (two dwords a slot from dword 2,097,152 on, 16 MB
    more of upload memory a view heap); every program that reads a table's buffer then has that root view (two more
    root signature dwords a stage: a pipeline that takes past the 64 a root signature has gets no host pipeline, and
    the log says `root signature: ...`). A slot the host writes no words for holds zeros and reads as before. The
    host then gives a list's slot for a shader view of a placed buffer a copy of the one raw view of the buffer's
    whole host copy (made once a copy, kept with it; up to 3.5 GiB from the copy's start) and the two words, and asks
    the driver for nothing. Served: the views the host would make a raw view of on the copy the address finds (raw
    views, and structured ones that begin on 16 bytes and are whole dwords). Made as before, with words of zero:
    typed views, views off their copy's elements, unordered access views, views of resources, the title's own heap
    slots, and everything with `DILIH_PLACED_OFFSET_VIEWS=0`. `DILIH_PLACED_OFFSET_VIEWS=verify` also makes every
    view as before, and checks for each view it would serve that the host address the words give is the copy's own
    for the title's address (`differences since the start` must be 0): with the translation that of `=1`, a
    `0` or `verify` segment shows what the translation alone costs the card and that the picture is the same. Its
    line: `views of placed memory new to a list` (served, verified, each kind made as before, and `table buffer
    handles translated without the words`, which must be 0). Not covered: typed views (they would need a view a
    format), and finding the host copy for the address, which every new view still does (2.8 ms in AO187). An A/B is
    two runs (unset against `=1`), each after `dilih shaders` and `dilih warm --used --library` with the same value;
    the three values of `DILIH_PLACED_OFFSET_VIEWS` are segments of the second.
  - `DILIH_PLACED_LEAN=1` (off; read once at the start, part of the shader cache's key: it changes translations, so
    it needs its own `dilih shaders` and `dilih warm --used --library`; only with `DILIH_PLACED_OFFSET=1`; never run
    in the game; `dilih-shader`'s `emit/placed.rs`, `emit::placed_lean`): the same reads through the placed words
    with less work for the card (AO194 against AO195: the words cost the card 2.4 ms a frame, most of it in the mesh
    pipelines, whose runs went from 4.1 to 4.6 us). Three things, one switch: (1) a slot's two words are read once a
    program, in its first block, wherever the slot's index is known there (a descriptor at a fixed place of a table
    whose pointer is user data), not once in every block that reads the buffer; (2) a dword is kept by one compare
    of the address with a limit made once beside the words (`max(bytes, 4k + 3) - (4k + 3)` for dword k of a load:
    the same dwords for any length and address), where each read computed the bytes left first; (3) a handle of
    an unordered view reads no words: the host serves shader views only from whole copies (`unordered` in the line),
    so those words are always zero, and stores and atomics are one call again, as without `DILIH_PLACED_OFFSET`.
    The host side and the words are unchanged. With the switch unset the translation is byte for byte that of before.
  - `DILIH_FIND_SPAN` (on since AO198, `=0` off, live; `verify`; `shadow/span_memo.rs`): the host copy of a range of title memory is
    remembered by the thread that found it for every ask the lookup must answer the same way, not only for the
    same ask again (`DILIH_QUICK_FIND`, `DILIH_FOUND_LOOSE`): the views of the title's per-draw buffers are asks
    nobody made before, every frame, and each went through the buffers' lock and index and, outside buffer objects,
    the windows' lock and tree (2.8 ms a frame in AO187). A remembered answer holds for asks that begin between
    the start of the last title buffer at or below the first ask and the start of the next one above it (the same
    buffers lie at or below all of them), and that end inside the answer's buffer and past every buffer that comes
    after it there; outside buffers, for asks of the same kind in the window's cell that end at or after an ask no
    buffer held. It is void once a buffer or a window comes or goes (the maps' counts of changes, as the two memos
    above). Windows picked among several (tails, `find_any` on a finer grid) are not remembered. `verify` looks
    every such ask up as before as well and compares the copies (`differences since the start` must be 0). Its
    line: `host copies found by span` (answered from a buffer's span, from a window's, looked up, remembered).
  - `DILIH_STREAM_BOUND=1` (off, live; `verify`; `streambound.rs`; from foxhound 0aab0c5/9210cdf/ee4c714, after
    VIctory-SandBar e4142045): a root shader resource view (mesh programs' vertex streams) gives no length, so its
    window of title memory outside buffers was the rest of its 4 MiB cell (with `DILIH_WINDOW_TAILS`, the cell's
    tail). With the switch it reaches only to the next texture in use that starts in its cell (64 KiB at least);
    with no texture there, or inside a title buffer, it asks as before. Pays only with `DILIH_WINDOW_KB` below 4096
    (the launcher runs 1024). SandBar measured on a Series S 24.7-25.6 fps against 22.7-23.9, about 1 GB less card
    memory, the window refreshes 15.7 against 23-25 ms a frame. The risk: a stream that reaches past a texture's
    start reads zeros there (collapsed or exploded meshes); watch characters and vehicles. `verify` counts what `1`
    would bound and keeps the windows as before (nothing tells which bytes a mesh program reads, so it compares no
    reads). Its line: `stream bound (1|verify) per frame: root views of streams, bounded by a texture, reach cut MB;
    textures indexed`.
  - `DILIH_LIST_REPEAT_COUNT=1` (off, live; a count, it changes nothing that is translated; `listrepeat.rs`): how
    much of the title's list recording is the same as in the frames before, to judge whether a recording translated
    once could be used again. Each piece of a recording's words is hashed before it is translated, at four levels:
    word for word; but for places (the words that only say where something lies or what memory held: descriptor
    table handles, root view addresses, vertex and index buffer addresses, offsets into buffers, addresses and
    values of memory writes and waits); by its calls alone (which calls, how long, any arguments); and but for places
    with the same records in the descriptor tables made anew for its draws (the hash translation makes of a fresh
    table's records anyway, so it costs nothing more; tables read in place are not in it). The same for
    draw groups (a draw, dispatch or indirect execution with the calls since the one before), at the first two
    levels. Lines, per frame, with the other `list::thin` lines: `list recordings repeated, per frame` (recordings,
    words, calls, draw groups, what the counting cost), `list recordings repeated, word for word` / `but for places (`
    / `by their calls alone` / `but for places, with the same records in the tables made for them` (recordings like one of the last 1 / 2 / 8 frames and their share of recordings, words
    and calls; those with a twin in their own frame), `list draw groups repeated, ...` (the same for groups), and
    `list recordings repeated, the largest` (the five hashes with the most repeated words: kind, words, calls, how
    often, how often word for word and with the same tables). A frame is the title's present count when the recording was begun. Cost: one
    pass over the words (about 1.4 ms a frame of processor time on the translating threads in a synthetic frame of 60,000 calls; the first line
    says what it was), 8 MiB for the draw groups' table from the first use on. The same words do not make the same
    translation: tables read in place, the host copies behind addresses and memory values are read when a call is
    translated or when its list is submitted, and are not in the count.
  - `DILIH_TABLE_REPEAT_COUNT=1` (off, live; a count, it changes no table; `tablerepeat.rs`, `draw/tablecount.rs`):
    how much of a descriptor table made anew for a draw (`State::build_slots`, about 28 ms a frame) an earlier table
    held already, to judge whether its view slots could be copied in one batch and only its constant buffers made.
    For each such table, over the slots built: the slots by what their records say (constant buffers, views of
    resources, views of placed memory, whose record holds the address, empty); why it is rebuilt (only for its
    constant buffers, and whether one is not 256-byte placed or lies outside the graphics heap's mirror; past the
    host heap's slots; a view of halves); whether all its slots but the constant buffers hold the records an
    earlier table held in the same places (and the same but for the addresses of placed memory), looked up earlier
    in its own recording, in its own frame and in the last 1 / 2 / 8 frames, and at the same title handle; and the
    views new to their recording (the ones a view is made for) by kind, with whether their record was in a table of
    the frames before. Lines, per frame, with the other `list::thin` lines, all beginning `tables rebuilt,`: `per
    frame` (tables, slots by kind, what the counting cost), `why`, `the same views in the same slots (any constant
    buffers)`, `the same views but for the addresses of placed memory`, `the same views at the same title handle`,
    `views new to their recording`. Shares are cumulative from the nearest place on. Cost: two to three probes of a
    shared table a view slot and up to five a table (2.1 ms a frame on one thread for 18,000 tables of five slots in
    a synthetic frame; the first line says what it was), 8 MiB from the first use on. Tables a list finds again
    among its own, slots added later to such a table and tables used in place are not counted.
    A seventh line, `tables rebuilt, past the host heap's slots`, says of the tables rebuilt because their title
    slots lie past those the host's heap has in place: how many have a constant buffer that does not bind in the
    mirror either (rebuilt wherever they lie), how many a larger heap would use in place, and where they begin, in
    steps of 65,536 title slots.
  - `DILIH_TITLE_IN_PLACE=<slots>` (the start command sets 737856 since AO192: 0 tables refused, rebuilt tables 10,347 -> 8,893 a frame; 934464 ran out of dynamic slots in AO193; unset: as before; read once, when the first view heap is made, so an A/B is two
    runs; only on a host that caps shader-visible view heaps at 1,000,000 views, NVIDIA): so many of the title's view
    slots have their host slot in place, and the dynamic slots (for tables made anew) are what is left of the heap,
    at least 65,536; it takes the place of `DILIH_DYNAMIC_SLOTS` there. Why: the title's view heap has 1,245,184
    slots, the RTX 5080's driver takes exactly 1,000,000 in a shader-visible heap (probed:
    `in_place_tests::most_shader_visible_views`), and the launcher's `DILIH_DYNAMIC_SLOTS=524288` leaves 500,000 of
    the title's in place: every table of a title slot past them is made anew for each draw, 9,900 of 10,700 new
    tables a frame in AO191. `737856` leaves the 262,143 dynamic slots of the old default, `868928` 131,071, `934464`
    the least. Watch `tables rebuilt, why` (`reach past the host heap's slots` should fall), the mirror line's `tables
    with constants: .. rebuilt, .. in place`, and the warning `tables refused for want of dynamic slots` (printed in
    every run when it happens: those draws are dropped, so the value was too high for the scene).
  - What a call costs, in every run: the `list::thin` line `a translated list call cost X us of the wall clock, Y us
    of it on a processor` (the threads' own cycles around each piece), with the frame's ms inside translation, on a
    processor, and blocked or pushed off it. The figure a cut in translation should move.
  Synthetic bench: `cargo test --release -p dilih-gpu --lib list_cpu_switches -- --ignored --nocapture
  --test-threads=1` (with the launcher's `DILIH_TABLE_MEMO=1 DILIH_LIST_ALIAS_EXACT=1 DILIH_LIST_HOLD=1` set).
- `DILIH_RANGE_MEMO=1` (off, to be tried; `=verify` first; after Tidewalk's `TIDEWALK_RANGE_MEMO`): each host copy
  over 4 KiB remembers up to 64 ranges it took whole, a slot each picked by a hash of the range's ends, beside the two
  it remembered before (the last and the longest). A page a range holds only in part is never noted as taken, so a
  range asked for again after other ranges of the copy had taken those two places was read again from title memory at
  every refresh, written or not: the clean looks that found nothing were most of the submit thread's copies (11-12 ms
  and 32-33 MB a frame in AO97). A remembered range rests on the same proof as the two places: a page written since
  is taken as before. `=verify` uses none of the memo's answers; a refresh it would have spared pages of compares those
  pages with title memory first (every 4th, 256 KiB at most), and bytes that differ with no later title write are a
  disagreement, which must be 0 before `=1`. A line every five seconds, `range memo`, gives the looks it found clean,
  the bytes it spared, the ranges it holds and an estimate of the milliseconds saved (or, with `=verify`, what it
  compared, its disagreements and what it would save). 2 KiB of memory per copy while on.
- `DILIH_ASK_AHEAD=1` (off, live, to be measured): the next submission's write-watch asking is made on a thread of
  its own (`dilih-ask-ahead`) while this submission's lists' steps run, and that submission takes it up instead of
  asking on the submitting thread. The ranges are those of the next submissions in the line that are free to go
  (no unmet wait before them, lists translated). It is taken up only by a submission whose title lists were all among
  them and that waited for or settled no flights first; our writes into title memory meanwhile (landings, copies) are
  noted as written when it is taken up, and a step of ours that wrote title memory where is not known lets it go. What
  of the submission's ranges it does not hold is asked then, as before. In the pan (AO114) the asking was 7.5 ms of a
  usual frame and 11-16 of a long one on the submitting thread; `DILIH_ASK_FIRST` (which this replaces while on) moved
  it but waited for it at once. A title write made after the title gave the lists is seen by the next submission's
  asking, as a write during a submission's preparing is now. A line every 5 s, `asking ahead`, counts askings begun,
  taken up, let go and why, waits for one not done, and the time on its thread.
- `DILIH_COPY_FANOUT=<n>` (off unless set; live; `auto`: the PC's spare fast cores by `cpu_budget`, 3 on 8 cores):
  large copies out of title memory are cut in pieces of 256 KiB (whole 64 KiB pages) and done by `n` threads of their
  own (`dilih-fanout-N`, at most 8) beside the thread that asks, which works on its own pieces and returns when all
  are done. Covered: a copy's refresh of 512 KiB and more of stale runs (`Shadow::take_all`), and every read of title
  memory of that size whose source and destination lie apart (`copy_mapped`: the title's buffer copies run on the CPU,
  fills, whole refreshes of unwatched ranges). The refresh helpers (`dilih-wide-N`) could not do this for a refresh in
  slices (`DILIH_FRONT_SPLIT`, on): a thread waiting there takes any queued job, and could block on the copy lock it
  holds itself, so each slice of up to 4 MiB, and the whole refresh before shaders get a range, ran on one thread.
  Nothing is reordered: everything after a copy sees what the one-thread copy left. A line every 5 s, `copy fan-out`,
  gives the MB cut in pieces, pieces, the share the fan-out threads did, the submitting thread's wall in the calls
  against their work (the difference is what it saved), the fan-out threads' busy share, and (also while off) what was
  left on one thread at 512 KiB and more; `dilih replay-bench` prints the same over its counted frames.
  `DILIH_COPY_FANOUT_WHERE=1` (read once; a measurement) adds a line of where the submitting thread's copy time goes:
  its own refreshes (and the bytes they took by size), its reads outside refreshes (the title's buffer copies, fills),
  and its wall in the refresh helpers' calls against their work and their longest piece. In the submit bench (AO115's
  recording) that time is 0.9 ms of own refreshes, 0.2 ms of reads and 2.7 ms in 54 helper calls a frame, and only
  4.7 of 27 MB a frame lie in copies of 512 KiB and more: the fan-out took 0.1-0.15 ms a frame off the submitting
  thread there, about 1 ms in the frames copying 60 MB and more. `DILIH_WIDE_THREADS=<n>` (read once, 1-16; unset:
  the PC's size, 4 here) sizes the refresh helpers' pool; 6 or 8 gave nothing in the submit bench.
- **Checking title memory for changes, leaner (perf/check-lean, 2026-12-03; all off, all live; none run in the
  game yet).** Of AO146's "copies 10.6 ms 29.4 MB; copy-back 6.5 ms 1.73 MB" a frame about 3 ms is moving bytes;
  the rest is finding out what changed (research note `2026-12-03-check-lean.md`).
  - `DILIH_CHECK_SPLIT=1` (a measurement): one line every 5 s, `check split per frame`: the kernel's write-watch
    calls by thread (the submitting thread, the heap mirror's, the others) with their wall time, the part on a
    processor and the part standing (a lock, or off the processor), MB walked, 4 KiB pages reset, calls of 1 ms and
    more; waits for the watch's own locks; looks; refreshes' journal answers, page walks and bytes taken; and the
    copy-back: choosing pieces, waits for the card's fetches, the merge (wall, all threads, guards, lock), MB
    compared and MB put. Costs two clock reads at each place and two cycle-count reads per kernel call.
  - `DILIH_ASK_FIT_ROBUST` (on since AO163; `=0` off, `=verify` to check): the write-watch cost fit (`DILIH_ASK_COST`) believed every call's
    time, so a few calls a second standing behind the address space's lock made it say "139.8 us a call, 0.000 us a
    page walked" and open the gap between ranges asked together to its 32 MiB cap, in just the seconds the lock was
    busy: the submitting thread's asking went from 5 to 15-70 ms a frame there (AO146, 03:38:42-53, 03:40:08-17).
    The robust fit clips a call's time at 4 times what it expects plus 20 us, keeps about two seconds of calls, and
    keeps the gap of before when a refit cannot tell what a page's walk costs. `=verify` asks over the old gap and
    adds both fits to the `write-watch cost` line with how often the two gaps lay a factor of two apart (that count
    is the size of the fix, not an error: every range is asked about with any gap).
  - `DILIH_JOURNAL_FLAT` (on since AO163; `=0` off, `=verify` to check): the journal's "page: the asking that last found it written" is also
    kept in a flat table (8 bytes a 64 KiB page, in pieces of 1 GiB of title memory), and the looks (some 15,000 a
    frame) and the refreshes' answers read that and not the ordered map, whose descent was about 1.6 ms a frame of
    the submitting thread in the CPU sampler (AO73) and more on the helper threads. Same lock, same answers.
    `=verify` reads both, uses the map's and counts answers that differ (`journal flat table` line, every 5 s):
    **must be 0**.
  - `DILIH_TWIN_ASKED_ONLY` (on since AO163, `=0` off; needs `DILIH_TWIN_EARLY`, on by default): the graphics heap mirror's thread makes a
    pass only when a submission asks for one, not at every submission of the title's as well. AO146: 27-28.5
    passes a frame (7-8.5 ms of kernel walks over the mirror's 174 MB) for 19.4-20 asks, the passes in between
    covering no submission. The rule by which a submission's own pass is left out is unchanged, so there is nothing
    to verify byte by byte; on the `graphics heap mirror` line "passes before submissions" must not rise, "ahead:
    N passes" should fall to about the asks, and the line's end counts the wakes that made no pass.
- **Fewer looks, shorter waits (perf/fewer-looks, 2026-12-03; all off, all live; none run in the game yet).**
  AO162 measured 16,225 looks a frame in 13.5 ms of all threads' time and 9.5 ms of waits for the watch's locks
  (research note `2026-12-03-fewer-looks.md`).
  - `DILIH_CHECK_SPLIT=1` now writes a second line, `check split, who`: the looks by the place that made them (in
    front of a submission's steps or at a flush, by the submitting thread alone or handed to the refreshing
    threads, one copy before shaders get it) with the share that found nothing, the looks by kind of thread, how
    many looks were of a copy looked at before (the same range earlier in the frame; the same range as its last
    look in an earlier frame; clean both times), and the four lock waits by the kind of thread that stood (the
    submitting thread, the heap mirror's, refresh helpers, relay and landing, list threads, others of ours, the
    title's).
  - `DILIH_LOOK_GEN` (on since AO175; `=0` off, `=verify` to check): a copy keeps two stamps "this range was found clean when the watch's
    block number was n". A later look of a range inside one is answered clean, with no look, if no range shaders
    may write meets it, bits or the standing asking cover it, and no block of it has a number above n (every
    journal note, cleared bit and write beside a guard raises its block's number). No journal lock, no walk of the
    asking's ranges or the journal's notes. The one case where it parts from the look: the copy's two notes of
    ranges taken whole were since used for other ranges; the look then says "ask" for want of the note, the stamp
    kept it and says clean (the bytes are as current as when it was stamped). `=verify` makes every look, uses its
    answer and compares (`look stamps` line, every 5 s): "differed N (N since the start; MUST BE 0)"; "the look
    lacked a note the stamp kept" and "changed between the two" are counted apart and are not differences. With
    `=1` every 64th stamped answer of a thread is still compared, so a live run keeps that count. Like
    `DILIH_CLEAN_STAMP` (not live, one stamp behind a lock, AO59: no gain seen across runs) in what it rests on;
    do not run both.
  - `DILIH_ASK_HOLD_OWN` (on since AO175; `=0` off, `=verify` to check): a submission's write-watch asking held *all* memory against other
    threads' askings for as long as it lasted, so the heap mirror's passes, texture refreshes, landings and the
    refresh helpers stood behind it (AO162: 24 waits, 4.2 ms a frame). With the switch both parts hold only the
    pages they ask the kernel about (the first part as `DILIH_ASK_HOLD_RUNS`, which is not live; the second lists
    its ranges first and holds those). Every page asked about is still held from before its kernel call until its
    answer is in the journal, which is all the hold is for. `=verify` holds everything as before and counts the
    other threads' waits behind the asking by whether they were for pages it asked about (would still wait) or
    other memory (would go on) (`asking holds` line). With `=1` the line counts kernel calls made while another
    thread held pages of them: **must be 0**.
- The frame log's `usual frame` and `long frame` lines (with `DILIH_FRAME_LOG=1` and `DILIH_ASYNC_SUBMIT`) end with the
  present's wait for the one before it to be sent, split by what the submit line's thread stood at meanwhile (nothing in
  the line, lists being translated, a fence behind flights sent, another fence, a memory value, other) and the rest
  (its own work): `the present waited X ms ...` (`crates/dilih-gpu/src/queue/presentsplit.rs`; always kept, no switch).
- `DILIH_PREP_SPLIT=1` (off; a measurement, live): the frame log's `usual frame` and `long frame` lines (with
  `DILIH_FRAME_LOG=1`) end with the submitting thread's turn taken apart for that frame: the write-watch asking, the
  title's bytes put under flights' writes, the lists' steps, snapshots, copies in the card's memory, the wait for the
  heaps' records (together the frame-rate line's "preparing"), and ahead of them the submission lock, the card steps
  planned, the flights waited for, the heaps' records and the sweep, then the sending. Each piece in ms of the wall
  clock and of the thread on the processor (its cycle count), so a piece that grows by waiting (the address space's
  lock, page faults, other threads) is told from one that grows by work; also the kernel write-watch askings of the
  turn (count, ms, MB walked, pages found written) and preparing per submission. Costs one cycle-count read per piece
  (some 250 a frame); changes nothing else.

## What is different from earlier builds

Code:
- Copy-back limit (`DILIH_GPU_BACK_MAX_KB`): large buffers the title's shaders write stay on the card.
- Title writes handled beside the write guards (`DILIH_COPY_BESIDE`, `DILIH_STORE_BESIDE`): fewer write faults.
- The lighting stand-in, reflections stand-in (`DILIH_AMBIENT_SPECULAR`) and BC7 rotation fix.
- Window title with the shader state.
- More switches that are off unless set: `DILIH_TILED`, `DILIH_ASK_QUIET`, `DILIH_VIEW_KNOWN`,
  `DILIH_ARM_SPAN`, `DILIH_AMBIENT_ONCE`, `DILIH_AMBIENT_LEFTOVER`.
- The write-combined pool mirrored on the card and kept by region, one sweep and one upload per submission
  (`DILIH_POOL_MIRROR`, launcher `-PoolMirror`; off), and a check of the card's images against title memory
  (`DILIH_MIRROR_CHECK`, launcher `-MirrorCheck`; off).
- Less CPU on the title's threads (on by default, the same results; `0` turns each off for a comparison):
  with `DILIH_HEAP_HOOKS=1`, a block of the view heap found in no view of the title's is remembered as such
  until a view there is told (`DILIH_HEAP_WAY_MEMO`): before, each hooked store into it took the mapping lock
  and searched the views again (163,000 a frame in run AO73). The read-back buffers of textures copied back
  are used again (`DILIH_TEXBACK_POOL`, was off): one committed buffer made per copy before. Unmapping title
  memory lets go of the ray-tracing structures there by address range, not by looking at every one (no switch).
- NaN scrub (`DILIH_NAN_SCRUB`, on by default for two programs): the bent cones pass
  (`CS_ScreenSpaceBentConesCheckerboard_d66945e6`, code tag `3649a39b3480b6a4`) and the trail decals' pixel program
  (`PS_Trail_Static_Geo_1f38d2c5`) made NaNs where they normalise a zero vector (`0 * inf` in a multiply-add). In
  those programs a NaN result becomes 0 where it is made, and a multiply-add that gives NaN keeps its addend, so a
  `0 * inf` term adds nothing. Numbers are unchanged. A bent-cones store that is still NaN holds 0.5, the empty-pixel
  value, not 0 (a dark cone) (`DILIH_NAN_SCRUB_NEUTRAL`, on with the scrub). `DILIH_NAN_SCRUB=<code tag or name>,...`
  names other programs; `=0` turns it off. Only the named programs translate differently.
- Heap hooks with the graphics heap as private memory (`DILIH_HEAP_TWIN`, on by default), both off unless set:
  the view heap then lies in no view, so its hooked stores never find "a way to our view" and go to the title's
  address, which is right, but each asked again through the stubs' slow call (123,000 a frame in run AO81).
  `DILIH_HEAP_WAY_NONE=1` keeps "none" in the stubs' entry for a block in no view until a view is told there, so
  they store with no call; where the bytes go does not change. `=verify` asks every time and counts where the kept
  answer would have been wrong (the line `blocks in no view kept as none`: its two "must be 0" before `=1`).
  `DILIH_HEAP_HOOKS_MISSED=1` (a diagnostic; what is read is as before) counts, of the heap's records found changed,
  those that only the kernel's write watch saw written and no hook noted (the line `what the write watch saw that no
  hook noted`): the heap is not guarded then, so the watch is the only thing that sees a writer the hooks miss.

- Group barriers in loops on 32-lane cards (`DILIH_BARRIER_LOOPS`, #92; on, for one release cycle `0` gives the
  forms before): a console wave64 compute program runs as two host waves, and where a loop holds a group barrier
  (the title's, or one the translation adds to order shared memory between the halves) a half whose lanes all left
  the loop runs fewer barriers than the other and meets barriers of earlier rounds. Such forms are refused and the
  program takes the exact paired form (one host wave a console wave), else the folded one; a program neither takes
  keeps its form. The fog and cloud tile sort (`CS_SortRayTiles`, see `DILIH_RAY_TILE_SORT`) is one: on the card it
  loses no tile at any list length now. The translation logs one line per program it routes, `barrier loops
  (DILIH_BARRIER_LOOPS): <name> <hash>: <why>, <form>; <totals>`, and `dilih shaders` prints the totals. The
  paired form costs card time in the programs it takes (each thread does two lanes' work; branches are taken by the
  whole wave). A translator change: the shader cache is translated again.

Launcher defaults (`scripts\dilih.ps1`):
- `DILIH_REFRESH_ONCE=0`: with 1, stretched meshes and corrupted posters.
- The water's two tiled light programs are left out (`5dc3b25986622949`, `6f225b641c5b0708`): on NVIDIA cards
  they leave dark tiles and black foam on open water. The water is a little darker and bluer without them.
- `DILIH_COPY_BESIDE=1`, `DILIH_STORE_BESIDE=1`, `DILIH_GPU_BACK_MAX_KB=1024`, `DILIH_AMBIENT_SPECULAR=1`.

## Analysing runs

Four `cargo xtask` commands read a harness run folder (`xcl-harness\runs\<YYYYMMDD-HHMMSS-TAG>\`: `stderr.txt`,
`shots.log`, `meta.json`, `status.json`, `stdout.txt`). A run can be named by its folder or by a piece of its
name (`AO16`, `RO2-house`): the newest match under `DILIH_RUNS_DIR` (default `%USERPROFILE%\xcl-harness\runs`).
Nothing here runs the game.

```
cargo xtask perf-report AO16 [--from-secs 120] [--md|--json] [--all]
cargo xtask perf-diff RO2-house AO16 [--from-secs 120] [--md|--json] [--all] [--repo <path>]
cargo xtask perf-trend '*AO1*' '*RO*' [--json]
cargo xtask cpu-report AO16 [--exe <dilih.exe>] [--top 25] [--who <text> | --lines <text>]
```

- `perf-report`: medians, p10 and p90 over the warm part (from `--from-secs`, 120 s by default, measured from
  the log's first line) of fps and frame ms from the window captions and from the `dilih_gpu::host` frame line;
  every number of the frame line (preparing, copies, textures, GPU wait, copy-back, write faults, ...) and of
  the periodic lines on submit stages and threads (the submitting thread's turn, the async submit thread, list
  translation, the relay, the heap mirror, texture refreshes, the card's clock); the top 20 pipelines and
  pipeline families by card ms per frame with their share of the total (needs `DILIH_PSO_PROF=1`); ray tracing
  counters (last value and per second); video memory; the run's switches (meta.json env with `VICTORY_*` folded
  into `DILIH_*`, launcher, launcher arguments), what the launcher script at that commit sets (meta.json keeps
  only the count; `?` marks values that depend on an option or the PC) and the switch values the log prints;
  warnings by kind. Fields that stayed 0 are hidden unless `--all`.
- `perf-diff A B`: key metrics and the CPU's ms fields first, then the same numbers side by side, sorted by the
  size of the change in each section (counters compare their rate per second), switches only in A, only in B or
  different, and the commits: the binary's own commit (first line of `stdout.txt`) when this repository has it,
  else meta.json's; `git log --oneline A..B` and the files changed under `crates/`. Runs with different
  `DILIH_LOG` levels are pointed out: a field in one run only may just not have been logged in the other.
- `perf-trend`: one line per run (time, tag, commit, fps, CPU preparing, GPU busy) for a quick history; a run
  that ended before its warm part is marked SHORT RUN (its numbers are the loading screens'). Globs match the
  last path component; a bare `'*AO1*'` looks in the runs folder. Quote globs in shells that expand them.
- `cpu-report`: which functions the CPU time went to, per thread group. It needs a run made with
  `DILIH_CPU_SAMPLE` (see "CPU sampling" under Profiling).
  Per group it also lists our functions with everything they call (a function counts in each one above it on the
  stack, as far as the stack was kept). `--who <text>`: only the functions whose name holds the text, by their
  three callers. `--lines <text>`: only where in those functions the samples lie, by source line (the innermost
  line of ours).

Fields are found by shape, not by a fixed list: each periodic log line is cut at `; , ( ) : |` and each number
is named by its piece with that number as `_` (`copies _ ms # MB`; a bare `_ MB` gets the piece before it), so
new log fields show up without code changes and keep their names across runs. A run shorter than `--from-secs`
falls back to its second half (the report says so).

## Profiling

Four tools for finding where a frame's time goes. None of them changes the picture.

**Tracy** (CPU zones, frame marks, plots, GPU zones). Build with the feature, then start the game as usual:

```powershell
cargo build --release -p dilih --features tracy
```

Then start the [Tracy](https://github.com/wolfpld/tracy/releases) viewer (`tracy-profiler.exe`, release
**0.15.x**: the viewer and the client must be the same Tracy version) on the same PC and connect to
`127.0.0.1` (the game also shows up in the viewer's list of clients). Tracy gathers nothing until a viewer is
connected, so you can connect when the scene you want is on screen.

- Zones: every span of ours is a zone: the submitting thread's stages (`submit: …`), sending and landing
  (`sending: …`, `landing: …`, `relay: a landing`), list translation on the `dilih-list-N` threads, heap mirror
  passes, write-watch asks, texture refreshes, pipeline compiles on the `dilih-pipelines-N` threads, and the
  title's calls into us (`the title's Present`, `ExecuteCommandLists`, frame waits). Our threads carry their
  names; the title's threads that call us are named `title thread <id>` / `title render <id>` (the one that
  presents) unless they have a name already.
- A frame mark at each present, and plots of frame ms, preparing, copies, textures, GPU wait, copy-back,
  submissions and draws.
- GPU zones: set `DILIH_CARD_SPANS=1` as well. Each submission to the card is a zone on a "drawing queue"
  track, from the card's own timestamps (shown about 500 submissions late). Per-pass GPU zones are not done
  yet; use PIX markers for passes.
- `--features tracy-system` adds sampling, context switches and system tracing (run the game as administrator).
- Cost: without the feature nothing of Tracy is built in. With it and no viewer, a span costs a table lookup and
  a check for a viewer. With a viewer connected, every zone is
  recorded as well (some thousands a frame; the cost has not been measured).
- The client accepts local connections only and has no crash handler, because Tracy's crash handler would
  take the access faults the write guards rely on.

**PIX markers** (named passes in a PIX GPU capture), in any build:

1. In [PIX on Windows](https://devblogs.microsoft.com/pix/download/), use *Launch Win32* on `dilih.exe` with
   the arguments and environment the start command uses, and add the variable `DILIH_PIX_MARKERS=1`. (PIX can
   take a GPU capture of a process only if the process was started with PIX's capturer loaded, so attaching to
   a game that is already running does not work for GPU captures.)
2. When the scene is on screen, take a GPU capture.
3. In the capture's event list, each run of one pipeline family in our command lists is an event named after
   the title's programs, without their group and hash (`CS_ScreenProbes_TraceRays…`, `VS_… + PS_…`), and title
   copies, clears and waits are `title copy_buffer_region` and so on. Events are written as plain UTF-16
   strings; WinPixEventRuntime is not needed.

Cost: off, one flag read per pipeline run. On, one event pair per family run.

**Per-frame CSV** (`DILIH_FRAME_CSV=<path>`, any build, off by default): one row per frame (from one title
present to the next), written by a thread of its own and flushed once a second (the last second can be lost
when the game is closed).

```powershell
$env:DILIH_FRAME_CSV = "C:\temp\frames.csv"
```

| Columns | What they are |
|---|---|
| `frame`, `t_s`, `frame_ms` | Frame number, seconds since the first row, and the frame's length. |
| `present_ms`, `execute_ms` | The title's present and submit calls. |
| `submissions`, `preparing_ms`, `copies_ms`, `copies_mb`, `textures_ms`, `gpu_wait_ms`, `copy_back_ms`, `copy_back_mb` | Submissions sent; preparing them on the CPU; title memory copies; texture refreshes; waiting for the card; copying shader writes back. |
| `card_idle_ms`, `pipeline_wait_ms`, `frame_wait_ms`, `fence_wait_ms` | The card with nothing of ours queued; waits for pipelines being compiled; the title's frame-pacing sleeps; the title waiting on its fences. |
| `uploads`, `draws` | Texture uploads recorded and draws. |
| `<stage> ms` | Each submit, sending and landing stage, and a few single pieces of work (list translation, heap mirror passes, write-watch asks, texture refreshes, pipeline compiles, the title's calls). Each stage includes the stages inside it and is added up over threads. |
| `cpu_<group>_ms` | Processor time per frame (`GetThreadTimes`) for each thread group: `title_main`, `title_render` (the thread that presents), `title_other`, `submit`, `relay`, `list`, `compile`, `storage`, `ours`. Read once a second and filled only on the row that ends each second (Windows counts thread time in 15.6 ms ticks, which is too coarse for one frame). |

Next to it, `<path>.threads.csv` has every thread's processor time once a second (`t_s,thread_id,name,group,cpu_ms`).
Open both in a spreadsheet, or with pandas: `pd.read_csv("frames.csv")`. Cost: off, a span is one flag read.
On, a span reads the clock twice, and each present reads some 60 counters and hands one row to the writing thread.

**CPU sampling** (`DILIH_CPU_SAMPLE=<times a second>`, any build, off by default, no administrator rights): which
functions the CPU time of every thread goes to, over one window of a run. For one run:

| Switch | Meaning |
|---|---|
| `DILIH_CPU_SAMPLE=250` | Looks a second, 10 to 2000. |
| `DILIH_CPU_SAMPLE_FROM=120` | Seconds after the process started when the window begins (120 if unset). |
| `DILIH_CPU_SAMPLE_SECONDS=60` | Length of the window (60 if unset). |
| `DILIH_CPU_SAMPLE_OUT=<file>` | Where the file goes (see below if unset). |

With the harness: `--env DILIH_CPU_SAMPLE=250`. In the launcher: `CPU_SAMPLE=250` under Further switches.
(`scripts\dilih.ps1` clears `DILIH_*` variables set before it.) Let the run last at least 10 s past the window's end,
as the file is written only then. Then:

```
cargo xtask cpu-report <run folder, piece of its name, or the file>
```

- The file is `cpu-sample.txt` in the run's folder when the harness started the game. Otherwise it is
  `cpu-sample\cpu-sample-<unix time>.txt` in the data folder (`DILIH_DATA_DIR`, else `%LOCALAPPDATA%\dilih\data`).
  `DILIH_CPU_SAMPLE_OUT=<file>` sets another place. The log (level `warn`) says where it went and has a short summary: ms a frame
  by thread group and by module.
- The report gives, per thread group, ms a frame in our code, in what our code called (Windows, D3D12, the driver),
  in the title's code and in what that called. Below that it lists our functions by their own time, with what is
  inlined in them and who called them, and our functions by the time spent outside `dilih.exe` in their calls.
- Functions are named from the `dilih.pdb` beside the `dilih.exe` that was sampled. The report checks that it is the
  same build. Build again and the names are gone, so make the report before the next build or keep a copy of the
  two files and pass `--exe`. Functions with identical code may be one to the linker and show under one name.
- The title is one block: none of its addresses is recorded and none of its code is read.
- Only threads that are running at the moment of a look count, so waits cost nothing in the numbers. Each thread is
  stopped for some tens of microseconds per sample: compare frame rates of other runs, not of this one. Cost and
  accuracy in the game are not measured yet.
- It does not start together with `DILIH_RIP_SAMPLE`, `DILIH_PROFILE`, `DILIH_STACKS` or `DILIH_TIMELINE`. Why
  stopping threads cannot hang the game is written at the top of `crates/dilih-gpu/src/cpusample.rs`.

**Frames in flight** (with `DILIH_ASYNC_SUBMIT=1`, which the start command sets). The title's Present returns once
the present before it has been sent by our submitting thread, so the title records the next frame while we prepare
this one. That is one frame of overlap; the card runs each submission right behind its preparing.

| Switch | What it does |
|---|---|
| `DILIH_SUBMIT_FRAMES=N` | Presents that may wait in the line when the title's Present returns (1 if unset; 0: none). `2` lets the title run one more frame ahead, with one frame more input latency. Launcher: `-SubmitFrames 2`. |
| `DILIH_SUBMIT_DEPTH=N` | Submissions that may wait in the line before a submit call waits for room. Unset: 64 for each present `DILIH_SUBMIT_FRAMES` allows (64 at 1, 128 at 2), so `DILIH_SUBMIT_FRAMES` alone, also changed live, lets the title a frame further ahead. Set, it is that number whatever the frames. |
| `DILIH_THIN_URGENT` | (on since AO178: fps +0.6 in 5 of 6 rounds, median frame -3.5 ms; `=0` off; live) The recordings of a submitted list go ahead of the others in the translating threads' line: what our submitting thread stands at ("lists still being translated", 3.4 ms of the median second of the game in AO174, 5.4 in AO173) is translated before lists the title is still recording for later. Counter: the line "recordings a submission waits for, per frame". Not tried in a game yet. |
| `DILIH_THIN_DIRECT` | (on since AO236: median frame 45.2 -> 39.8 ms; `=0` off; live; after jaxe's THIN_DIRECT, which jaxe++ turned on: heavy scenes 61.5 -> 56.5 ms p50 on a 6-core with THIN_URGENT, which DILIH has already) With `DILIH_THIN`, a piece of a recording is translated holding its list's draw state over each run of state calls and draws, with the state's methods called directly, in place of a list method per call that takes the lock, reads the host list and, for render targets, makes a vector. Root constants of up to 8 words are kept in place, not in a vector. Our work at a place in a list, resets, closes, barriers, clears, copies, waits and indirect or mesh draws let go of the state first and go the per-call way. Lines: "list calls translated in runs holding the draw state" (runs and calls a run, root constants kept in place) and "a translated list call cost" (the figure it should move). Not measured yet. |
| `DILIH_THIN_MORE=N` | (2 since AO183: fps 17.1 -> 18.3, stand 11.2 -> 4.6 ms; 4 gave more long frames; `=0` none; 0 to 12; live) N more threads translate command lists beside those of `DILIH_THIN_THREADS` (4 from the start command). The title records a frame's lists in a burst, far faster than they are translated, so the frame cannot be shorter than its translation over the threads there are: at 1440p with DLSS Quality (AO178, AO179) the four threads were inside translation 216-221 ms of a 57-60 ms frame (about 90-95 % of the wall clock), every list was still in their line when it was submitted, and our submitting thread stood 12 ms a frame for them: 1.7 ms "at lists still being translated" and 10.4 "at a memory value", a wait of one queue met by lists of another that were not translated yet (`DILIH_THIN_URGENT` moved the time from the first to the second, 13.5 to 12.1 ms in all). Unlike `DILIH_THIN_THREADS`, which is read as the run starts, the number can change while the title runs, so one run compares 0, 2 and 4. Not measured yet; eight threads from the start once cost the submitting thread 6 ms, before it stood for them. Three lines tell: "the translating threads' line, per frame" (lists not translated when submitted, how long after, the threads' share of the wall clock inside translation), "of the ... ms a frame our thread stood at a wait" (how much of it with another queue's lists still being translated), and the overlap line's stand. |
| `DILIH_HEAP_WAIT_NEED` | (on since AO184: busy -2.25 ms, fps +0.6; `=0` off; live) Our submitting thread waits only for the heap buffer passes its lists left out. The once-a-frame pass over the heap's buffer views (`DILIH_HEAP_PASS_ASIDE`, 12 ms on a thread of its own) hands its refreshes to the next submission (`DILIH_THIN_HEAP_ORDER`), and a submission that finds a pass at work stands until its end, whichever frame the pass is of. Our thread prepares a frame while the title records the next, so the pass it finds is nearly always the next frame's, which none of its lists can have left out: in AO183 that was 0.8 waits and 6.5 to 8.9 ms of every frame, counted as "waiting for the submission lock" (7.3 to 9.5 ms) on the thread that sets the frame. With the switch a submission waits only for passes of a frame up to the latest one its lists left out (every pass for a list submitted again), then takes everything handed over as before; a pass still at work gives its refreshes to the first submission after its end. Not `DILIH_THIN_HEAP_FRAMES=1` (which also takes by frame and leaves refreshes to a pass's own list; start command: `=0`); it does nothing with that switch on. Counters: the `thin heap order` line ("submissions waited for passes N times, X us in all" should fall to near 0; "N of them went on past a pass of a later frame at work"; "late rounds" must stay 0) and "waiting for the submission lock" in the submitting thread's turn line. |
| `DILIH_WAIT_SENT=1` | (off) A queue's wait for a fence goes as soon as the signal stands behind flights already sent to our one queue: what goes next runs on the card after them anyway. Unset, our thread stands until the relay has landed those flights and set the fence, and the card may run dry meanwhile. Not tried in a game yet. |
| `DILIH_CARD_IDLE=1` | (off; a measurement) Every 5 s after the card clock's line (`the card's clock per frame`), `card idle per frame (DILIH_CARD_IDLE)`: the card's idle ms a frame split into behind our submitting thread (it was preparing or copying back), before the title had submitted (our line of submissions was empty; without `DILIH_ASYNC_SUBMIT` all that is not behind us), and with what the title submitted held in our line (a fence or memory wait, lists still being translated); then how long our line stood at a fence wait of the title's compute queue and of its graphics queue, and how many submissions went while the other queue had one free to go too against alone. Both of the title's queues run on our one card queue, so they never run at once on the card: the "free to go too" count is what a second card queue could overlap. |
| `DILIH_ASYNC_COMPUTE=verify` | (off; startup; a measurement, `=1` the same in this build: no compute card queue yet) With `DILIH_ASYNC_SUBMIT`, every 5 s `async compute (DILIH_ASYNC_COMPUTE, measuring on one card queue)`: per frame, the title's compute-queue submissions and how many had graphics work on the card or free to go beside them (or got some while on the card); the waits each side passed: fence waits for the other side's signal, landed or still on the card (a second card queue would wait on the card for those), for its own queue or the CPU, and memory values in memory or met by flights on the card; compute host submissions with direct lists of ours around the title's (preludes, the steps on the card, the compare of card copies: each a hand-over between two card queues); compute lists whose textures start or end in a graphics-only state (render target, depth, pixel shader resource, resolve: not allowed on a compute list). With `DILIH_PSO_PROF=1` also the card ms of the compute queue's lists (and of it with graphics beside) and of the graphics queues' lists, and the overlap a compute card queue could win at most. Nothing the card runs changes. |
| `DILIH_PROTECT_RUNS=1` | (off; read once; `crates/dilih-gpu/src/watch.rs`) The write watch makes the other views of guarded pages read-only (`cover`) and opens guarded blocks when the title maps or unmaps (`unguard`) one call per run of adjacent chosen blocks, not one per 64 KiB block; never across a block not chosen (safe with `DILIH_FAULT_UNLOCKED`, unlike `DILIH_ARM_SPAN`). A run refused, or not read-only or read-write at its start, goes block by block as before. AO288: ~400 such calls a frame on pans, 2.6 ms a frame in the kernel, each holding the process's address-space lock. Line with the frame lines: `protection changed by runs per frame (DILIH_PROTECT_RUNS)`: calls and blocks for each (blocks / calls = the average run) and runs refused |

- The frame log's "frames in the air at present" counts, at each title present, that present and those before it
  not sent yet, plus presents sent whose copy the card has not run. Before 2026-12-03 nothing fed it and it always
  read 0.
- The line "our thread stood, per frame" (every 5 s, beside "submissions prepared by a thread of ours") splits the
  time the submitting thread had nothing free to go: nothing in the line (it waits for the title), lists still
  being translated, a fence wait whose signal stands behind flights sent (what `DILIH_WAIT_SENT=1` would let go),
  another fence wait, a memory value. It ends with the fence waits that went before the fence was set (0 unless
  `DILIH_WAIT_SENT=1`).
- The line "overlap, per frame that drew" (beside it, always on) says who waits for whom. A frame is what lies
  between two returns of the title's Present: the wait in that Present, and what our thread stood and worked
  meanwhile. It gives the median frame (the wait's p90 and longest too), and leaves out frames with under 8
  submissions: the menu and the loads present every 16 ms with 3 submissions, our thread idles there, and a
  median over a whole run's "stood with nothing in it" then reads 16 ms where no frame of the game has it
  (AO174: 0.4 ms in the game). It ends with the reading:
  - "our thread sets the pace": the title waits at its Present and our thread does not wait for the title. The
    two overlap already; a longer line (`DILIH_SUBMIT_FRAMES=2`) takes the title's wait away and leaves the frame
    as long (AO83). What shortens the frame is our thread's work, or what it stands at.
  - "the title sets the pace": our thread waits for the title's next call.
  - "they take turns": each waits for the other about as long. Only then does `DILIH_SUBMIT_FRAMES=2` gain.

### Card time (off unless set)

Switches for the card's time per frame, from the profile of 2026-12-03 (`DILIH_PSO_PROF=1`; the translated
programs hold some 2.7 host instructions per console instruction, a fifth of them the legacy product's test for
a zero factor, a tenth the float compares' NaN tests). The two that change translations are part of the shader
cache's key: the first run with one set translates every shader again (run `dilih shaders` and `dilih warm
--used --library` with the same switch first, or expect "COMPILING SHADERS" for some minutes).

| Switch | What it does |
| --- | --- |
| `DILIH_ZERO_UNSEEN=1` | Changes translations. The console's `v_mul_legacy_f32` gives +0 where a factor is 0; the translation tests both factors for it at every such product (five instructions beside the product). With the switch, a product whose zero nothing can tell from the other zero (it only reaches compares, absolute values, conversions to integers, its own square, the coordinates of a sample of a texture that is no cube, arithmetic that ends in those, or another product's kept test) loses the test where both factors are finite, and asks one factor where only that one is. Finite is what `DILIH_LEGACY_FINITE` takes as finite (values read from constant buffers, textures and buffers, and sums and products of them); with `DILIH_LEGACY_FINITE=0` (the default since 2026-12-04) only what is proved, and the result is then the console's for every input. A product that reaches a store, an export, a divisor, a reciprocal root, a logarithm or its own bits keeps its test. Of the 9,745 legacy products in the 31 programs the deck's profile names, 1,729 become plain and 1,864 ask one factor (3.6 % of those modules' instructions). Unlike `DILIH_HOST_FLOAT=7`, no -0 reaches a place that tells it from +0. |
| `DILIH_NAN_JOINED=1` | Changes translations. Exact. With `DILIH_NAN_EXACT` (on by default) a float compare asks whether either operand is a NaN by the operands' bits; with the switch it asks once, of the larger of the two magnitudes (`umax`), and takes the sense it needs from that compare: two instructions fewer per compare of two values, one fewer against a constant, the same result for every input. |
| `DILIH_PSO_PROF_FILE=<path>` | With `DILIH_PSO_PROF=1`: every 5 s window's pipeline families, all of them (the log names the 15 pipelines and 8 families that took longest, about a quarter of the frame), appended to the file as tab-separated rows: a `window` row (seconds, frames, families), then `kind`, ms a frame, runs a frame, pipelines, the longest run in ms and the family's name. The file holds the title's program names: keep it on the PC. No effect on the picture or on the card. |
| `DILIH_EXCHANGE_ALTERNATE=1` | Changes translations. Exact. A console wave64 program run as two host waves of 32 gives the other half its masks, lane reads and branch decisions through LDS, two group barriers an exchange (`CS_ShadowRenderTiledCascadesCB`, 0.9 ms a frame in AO259: 53 exchanges, 106 barriers where the console's program has none). With the switch each console wave has two sets of exchange dwords, an exchange uses the one the last did not, and the barrier after an exchange is left out where the next exchange follows in the same block: n + 1 barriers for n exchanges in a row instead of 2n, the same values. Goes with `DILIH_EXCHANGE_PAIRS=1` (a first-lane read's two values in one exchange). |
| (`DILIH_PSO_PROF=1`) | The layer's DLSS evaluate is a run of its own, `the layer's DLSS evaluate (and frame generation's inputs)`. Before, its card time went to the title's run before it: likely most of the 2.4 ms a frame of `VS_TileGridDefaultPass + PS_CompositeIndirectDrawBlend` in AO259 (one draw, a 300-instruction pixel program). |

Offline, `dilih translate <files> --list` with `DILIH_SHADER_CENSUS=<file>` counts each translated module's
instructions by kind; with `DILIH_HOST_WAVE=32 DILIH_HOST_NVIDIA=1` it translates as a run on an NVIDIA card
does, and with `DILIH_ZERO_UNSEEN=1` it prints what the pass made of the legacy products it met.

Picture fixes ported from OP-lite (off unless set; to be tried):

| Switch | What it does |
| --- | --- |
| `DILIH_LOOPS_WAVE=1` | Changes translations (part of the shader cache's key: the first run with it translates every shader again). From foxhound 454ffea (`VICTORY_LOOPS_WAVE`, via OP-lite; `crates/dilih-shader/src/emit/loops_wave.rs`). The translation turns the console's wave loops into loops each lane leaves on its own and takes the code behind a loop as code the whole wave runs together; on NVIDIA the lanes that left a loop early run on as a wave of their own, so a ballot, first-lane read or exchange behind the loop sees part of the wave (foxhound: `CS_TransmissionVolumetrics_GenerateTiles`, tiles with local lights left out of the light list: dark rectangles on water; ours rewrites that one program already, `DILIH_WATER_TILE_APPEND`, on). With `1`, a console wave64 compute program on a host of 32-lane waves that comes out depending on the host's waves is translated once more with the branches that close or leave its loops taken by each host wave together (`waveAnyTrue`/`waveAllTrue`); that translation is used if it needs no wider waves, else the first. `2`: every compute program. A program that does not translate with it is translated without it. The paired form is not changed, and programs `DILIH_UNFOLD` names (e.g. `CS_ClusterLightsWorldSpace`) are left out so they keep going to it. `DILIH_WAVE_WHY=1` prints `WAVE-LOOPS ...` per program. |
| `DILIH_CUT_TABLES=1` | From AnyXboxX a4f706a (`VICTORY_CUT_TABLES`, via OP-lite; `crates/dilih-gpu/src/draw/cut_tables.rs`). A list cut at a wait for a memory value goes on in another host list, and the descriptor tables made before the cut were taken again after it: their constant views are in the earlier host list's upload memory, which is used again once that part has run, maybe before the later part's wait is met (stale constants: torn or flung geometry, wrong light). With the switch the later part makes those tables again. Line every 5 s once a list was cut: `lists cut at waits per frame: .. cuts, .. tables made before a cut taken again after it, .. let go at cuts (DILIH_CUT_TABLES=..)` (the second count is the draws at risk with it off; 0 with it on). Costs table builds after each cut. |

### Submit bench (record once, replay without the game)

To judge a change to the submitting thread's work with title memory (copies, refreshes, write-watch asks,
memos, take-blocks, the range memo) in a minute or two instead of a game run: record about 30 s of a game run
once, then replay it as often as wanted. Code: `crates/dilih-gpu/src/subrec*` and `host/bench.rs`.

**Recording.** Set `DILIH_SUBMIT_RECORD=1` for one game run (any build). From 120 s after the first present it
writes 30 s to `%LOCALAPPDATA%\dilih\submit-rec\rec-<unix time>\`, then stops; the game runs on.

| variable | meaning |
|---|---|
| `DILIH_SUBMIT_RECORD=1` or `=<folder>` | on; `1` is `%LOCALAPPDATA%\dilih\submit-rec`. Refused on drive D: and inside a repository |
| `DILIH_SUBMIT_RECORD_AT=<s>` | seconds after the first present (120); a file `go` in the folder starts it at once |
| `DILIH_SUBMIT_RECORD_SECONDS=<s>` | how long (30) |
| `DILIH_SUBMIT_RECORD_GB=<n>` | stops when the recording is this big (10) |
| `DILIH_SUBMIT_RECORD_KEEP_GB=<n>` | not started, or stopped, with less free on the drive (40) |

The log says `submit recorder: recording` and `submit recorder: done (...)`; `info.txt` holds the run's
switches, the sizes and `complete=1`. **The recording is game data** (title memory): never commit it, never copy
it off this PC; delete it when done.

What it writes: each submission's steps (refreshes of host copies, ranges shaders write, the title's buffer
copies, fills, our steps), written after the submission is prepared; every 4 KiB page the write watch says was
written and every block a guard took a write in, with its bytes (a page with the same bytes as last time is a
one-byte "touch"); what shaders wrote that the host put into title memory; the presents; and the run's
five-second line of the submitting thread (for the check below). Deflated in chunks on a thread of its own
(`dilih-submit-rec`). The recorder's own time on the hooked threads is counted and shown by the bench.

**Replaying.**

```powershell
dilih replay-bench "$env:LOCALAPPDATA\dilih\submit-rec" [--frames N] [--warm 30] [--env DILIH_X=1 ...] [--csv f.csv]
```

The folder or its newest recording. Title memory is made at the recorded addresses (moved if they are taken),
write-watched, as guarded views or plain, as the copies found it; copies are made in the PC's memory, with a
card side where the run had one. Each submission's recorded writes go in first (not counted), then the
submission is prepared by the host's own code (`host/bench.rs`, which follows `Host::submit` from the asking to
the snapshots), and nothing goes to the card. The first `--warm` frames are not counted. It prints, per frame,
mean / p50 / p99 / max of: the submitting thread's preparing, asking the write watch (and finding what to ask),
the lists' steps (refreshes, copies, flushes), snapshots, copy work on all threads and MB copied, write-watch
calls, pages answered and their kernel time, guard faults. The `DILIH_*` switches of the bench's process apply
(environment or `--env`), so an A/B is two runs; run it with the PC quiet (no game, no build).

**Does it match the run?** The report ends with "against the recorded run": the run's own five-second lines over
the counted frames beside the replay's figures for the same frames (asking, finding, the lists' steps less the
run's preludes, snapshots, copies, write-watch calls and pages, faults, submissions). Rows that differ much say
what the replay leaves out.

**Not replayed (stage 1):** texture refreshes, movie planes, copies done at their place in the lists or on the
card (counted and shown), copies in place or on tiled images (their refreshes cost nothing in the run either),
preludes and the lists' recording, the graphics heap's mirror and hooks, sending changed bytes up to the card
and the card's compares, the copy-back (shaders write nothing; declared ranges are let go after each
submission), the title's own threads and the relay. Steps of our own run as empty steps.

## Known limits

- About 1,100 pipelines are rebuilt at every start: loading them from
  disk can give wrong colour grading on NVIDIA cards. On a slow CPU this takes several minutes.
- With the default lighting estimate, deep shade and nights are darker than they should be. `-ProbeRays` is the
  fix for now.
- A first start with an empty shader cache has not been timed on this build.

## Credits and licence

DILIH is free software under the GNU General Public License, version 3 or later (`LICENSE`). The projects
whose code it uses, their authors and their licences are listed in `CREDITS.md`.
