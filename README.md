# Scarlet-FPS

**Runs the title in Xbox Series S mode by default and works in Xbox Series X mode too. With a better GPU, use
Series X (`-Console series-x`) for the better picture.**

A build of the VIctory layer for running your own Xbox Series dump of the title on a Windows PC with an NVIDIA
card. Its aim is to be the most stable public build with the highest frame rate.

It combines three lines of work:

| Part | From | What it gives |
|---|---|---|
| FPS optimisations | this repository | Less CPU time in the copy path and on the submitting thread |
| The base | [Yaekai/victory-scarlett-3070](https://github.com/Yaekai/victory-scarlett-3070), a fork of [Op-lite/victory-scarlett](https://github.com/Op-lite/victory-scarlett) | The scarlett renderer, tuned for NVIDIA cards |
| Lighting and texture fixes | [trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) | Newer lighting stand-in, reflections stand-in, BC7 texture fix, the open-water fix |

**This repository contains no game files, code or assets.** You need your own copy of the title. It is not
affiliated with or endorsed by the title's developer or publisher.

## What we measured

Same PC (4 cores / 8 threads, RTX A4500 20 GB), Series S mode, standing at the first spawn, release builds:

| | 3070 fork | Scarlet-FPS |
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
   cargo build --release --bin victory
   ```
2. Start the game:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\scarlet-fps.ps1 -Game "C:\path\to\your-game.exe"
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
| `-MipDrop 0` | Full texture detail. The default (`1`) drops the top level of large textures to fit 8 GB cards; use `0` with 12 GB or more. |
| `-RayTracing` | The title's own ray tracing. Best light, much slower. |
| `-Prewarm` | Translates all shaders again before the start. Without it they are translated automatically whenever this build, the game folder or the switches changed (a stamp in `%LOCALAPPDATA%\dilih`), and the pipelines earlier runs asked for are compiled on every start. |
| `-NoPrewarm` | Skips the automatic shader translation and pipeline compile (the first scenes then compile while playing, with objects missing for a while). |
| `-AutoA 200` | Presses A through the start screens for that many seconds. |

Test harnesses: `VICTORY_PRESS_FILE=<file>` presses what is appended to the file, one line at a time, in release builds too: pad names (`A`, `DOWN,DOWN,A`, `LB`, `MENU`), `+LT` / `-LT` to hold and let go, `LSUP:5000` (a stick or trigger held for that many ms; `LS`/`RS` with `UP`/`DOWN`/`LEFT`/`RIGHT`, `LT`, `RT`).

The start command runs the newest of `target\fast\victory.exe` (`cargo build --profile fast -p victory`: slower
to build, fat LTO) and `target\release\victory.exe`.

Options for measuring and A/B tests (all off unless given; they change speed or the log, not the picture):

| Option | What it does |
|---|---|
| `-Diag` | Frame-time lines in the log: per frame, and per second for the submitting thread, list translation, draws and dstorage. |
| `-ViewKnown` | Skips the kernel check on views already known to be guarded (`VICTORY_VIEW_KNOWN`). |
| `-ArmSpan N` | Joins guard changes over clean gaps of up to N pages (`VICTORY_ARM_SPAN`). |
| `-ListIdle N` | Frees host command lists idle for N seconds (`VICTORY_LIST_POOL_IDLE_S`). |
| `-ThinThreads N` | Threads translating command lists (`VICTORY_THIN_THREADS`; the start command's default is 4). |
| `-SubmitFrames 2` | Lets one more frame queue to be sent (`VICTORY_SUBMIT_FRAMES`): one frame more latency. |
| `-WatchTitleAt` | Write-watches title memory reserved at a fixed address, so its copies refresh only written pages (`VICTORY_WATCH_TITLE_AT`). |
| `-Dxr` | Host ray tracing (DXR) groundwork: logs the tier, mirrors the title's structures, checks them with test rays (`VICTORY_DXR`). Costs some card time. |
| `-DxrReplace <hashes>` | With `-Dxr`: counts the dispatches of the trace programs with those hashes (comma-separated, from the `dxr: trace program` lines) on the ten-second `dxr:` line (`VICTORY_DXR_REPLACE`). Not swapped yet. |

## Launcher

A settings window that starts the game, ported from readmet3xt-lab/foxhound's launcher:

```powershell
cargo build --release -p victory
powershell -ExecutionPolicy Bypass -File .\scriptsuild-launcher.ps1   # -> target
elease\DILIH-Launcher.exe
```

It starts the title with this repository's launcher settings (`scripts\scarlet-fps.ps1 -PrintEnv`) plus its own
choices (resolution and console profile, DLSS, frame generation, texture detail, water, dark areas, frame rate,
profile), prepares the shaders and pipelines behind a loading screen before every start, and keeps its settings
in `%LOCALAPPDATA%\dilih`. See `launcher\README.txt`.

## DLSS and frame generation (off by default)

Ported from readmet3xt-lab/foxhound. Nothing changes unless one of these is set:

| Switch | What it does |
|---|---|
| `VICTORY_DLSS=1` | NVIDIA DLSS Super Resolution in place of the title's FidelityFX upscaling (the title is patched onto its FidelityFX path; DLSS records the upscale at the same place in its command list). |
| `VICTORY_DLSS_MODE` | `dlaa`, `quality`, `balanced`, `performance`, `ultraperformance`: the scene's size. |
| `VICTORY_FRAMEGEN=1` | DLSS Frame Generation (RTX 40 or later) through Streamline's swap chain. Needs `VICTORY_ASYNC_SUBMIT=1` (the start command sets it) or `VICTORY_THIN=1`. |
| `VICTORY_FSR_FRAMEGEN=1` | AMD FSR 3 frame generation (any card); needs AMD's FidelityFX DLLs in a `fidelityfx` folder beside `victory.exe`. |
| `VICTORY_NATIVE_1440P=1` | Series X with a native 2560x1440 output instead of 4K. |
| `VICTORY_STREAMLINE_DIR` | The folder with `sl.interposer.dll`. NVIDIA's Streamline SDK is not shipped (its licence): download `streamline-sdk-v2.14.16.zip` from <https://github.com/NVIDIA-RTX/Streamline/releases>. |

Anything missing (the folder, a signature, the feature on this card) leaves the title's own upscaling and the
plain present in place, with a warning in the log. Do not combine with outside tools that hook DLSS or the
swap chain (OptiScaler, a Streamline DLL in the game folder).

## What is different from the 3070 fork

Code:
- Copy-back limit (`VICTORY_GPU_BACK_MAX_KB`): large buffers the title's shaders write stay on the card.
- Title writes handled beside the write guards (`VICTORY_COPY_BESIDE`, `VICTORY_STORE_BESIDE`): fewer write faults.
- The lighting stand-in, reflections stand-in (`VICTORY_AMBIENT_SPECULAR`) and BC7 rotation fix from
  VIctory-NVIDIA.
- Window title with the shader state.
- More switches that are off unless set: `VICTORY_TILED`, `VICTORY_ASK_QUIET`, `VICTORY_VIEW_KNOWN`,
  `VICTORY_ARM_SPAN`, `VICTORY_AMBIENT_ONCE`, `VICTORY_AMBIENT_LEFTOVER`.

Launcher defaults (`scripts\scarlet-fps.ps1`):
- `VICTORY_REFRESH_ONCE=0`: with 1, stretched meshes and corrupted posters.
- The water's two tiled light programs are left out (`5dc3b25986622949`, `6f225b641c5b0708`): on NVIDIA cards
  they leave dark tiles and black foam on open water. The water is a little darker and bluer without them.
- `VICTORY_COPY_BESIDE=1`, `VICTORY_STORE_BESIDE=1`, `VICTORY_GPU_BACK_MAX_KB=1024`, `VICTORY_AMBIENT_SPECULAR=1`.

## Known limits

- About 1,100 pipelines are rebuilt at every start (as in the 3070 fork and VIctory-NVIDIA): loading them from
  disk can give wrong colour grading on NVIDIA cards. On a slow CPU this takes several minutes.
- With the default lighting estimate, deep shade and nights are darker than they should be. `-ProbeRays` is the
  fix for now.
- A first start with an empty shader cache has not been timed on this build.

## Credits and licence

Scarlet-FPS is built on the work of
[Marvisak/VIctory](https://github.com/Marvisak/VIctory),
[fxceless/victory-fork](https://github.com/fxceless/victory-fork),
[Op-lite/victory-scarlett](https://github.com/Op-lite/victory-scarlett),
[Yaekai/victory-scarlett-3070](https://github.com/Yaekai/victory-scarlett-3070) and
[trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA).

Licensed GPL-3.0-or-later, as they are.
