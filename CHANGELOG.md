# larp-dilih changelog

## 1.3 (unreleased)

### From gamingwithhomie/larp v1.2.0
- **Shader translation fixes** (the first start recompiles the shader cache once): the shadow and raster
  tile classifiers read and write their tile tables as integers; local-light tiled shadows
  (`CS_ShadowRenderTiledMiscCB`) run as lane pairs on NVIDIA, which removed the 16 x 16 "staircase" blocks
  upstream (not yet tested here); integer image loads, permlane/bitwise typing, descriptor joins after a
  per-lane skip, heap-picked buffer atomics, RayQuery skips procedural primitives.
- **Faster shader translation**, same output.
- The swap chain is made again when the game's window is destroyed; the queue answers suspend/resume (no
  warning on exit); DualSense triggers are released on connect and disconnect; `LARP_HDR`, `LARP_TRAINER`
  and `LARP_PRELOAD` are read with spaces trimmed.
- Opt-in, off by default: `LARP_TEXTURE_AT_CACHE=1`, `LARP_COPY_MEMO=1`.

### HDR (`LARP_HDR=1`)
- With a custom resolution HDR10 never turned on (black start screen, then a washed-out picture): the HDR10
  scene plane is now the base and the HUD plane is laid over it (gamingwithhomie 0271a2a76 by Mathi5).
- HUD edges and shadows over HDR were too bright (premultiplied alpha); frame generation (DLSS-G, FSR, MVFG)
  took the HDR10 picture for SDR (ZerefDragnee1l 2e9e9fd87).
- The F10/F3 panels showed white at 10,000 nits; now at paper white. HDR is found on a second monitor or a
  monitor on the CPU's graphics; the swap chain carries HDR10 metadata at the display's peak (from Darner).

## 1.2 (2026-12-06)

### Fixed
- **Audio crackle and stutter after 30-40 minutes of play.** larp kept a table entry for almost every texture
  view the game made (the game leaves unused padding in its view descriptions, and larp counted each as a new
  "shape"). After half an hour the table filled RAM, Windows started paging, and frames and audio stalled.
  Now memory stays flat for a whole session (45-minute test: 22.3 GB the whole way, 8.6 GB of RAM still free,
  no stall burst; before: RAM down to 0.7 GB and hundreds of long frames between minutes 30 and 40).
  `LARP_PLACED_PADDING=0` restores the old behaviour.
- **NVIDIA's driver shader cache** is now trimmed for the whole session, not just the first 5 minutes, and
  handed back to Windows first when RAM runs low (`LARP_DRIVER_CACHE_PRESSURE_MB`, default 3072).
- **Audio clicks** where streamed sound crosses from one buffer to the next (`LARP_XMA_CARRY`, on).
- **Phone call voices** (gamingwithhomie 1250552dd): both voices present, at normal pitch.
- **Blocky 16 x 16 shadow tiles:** soft shadows now default to Low (the blocks come from the soft-shadow pass
  above Low). A soft-shadow value you choose yourself is kept.
- **Keyboard and mouse taken away by a drifting stick:** a stick now has to be pushed past half way.
- **GPU device-removed fixes** from other larp forks: a late read of a freed texture heap, queued uploads
  written into released space, a range allocator race that could hang the game, an AMD 64-bit compare, and
  oversized indirect dispatches.
- **Launcher:** the shader-heap step is asked once (cancelling the admin prompt no longer asks at every Play)
  and no longer freezes the window.
- Three harmless warnings that were in every player's log are now quiet.

### New
- **Native mouse look:** the mouse turns the camera directly (1:1, no stick acceleration or dead zone) when
  you play with keyboard and mouse. Cars: the camera stays where you put it and re-centres after 1.5 s.
  Launcher rows for mouse look, sensitivity, invert Y and the vehicle camera. `LARP_MOUSE_MODE=stick` brings
  back the old stick emulation.
- **Keyboard and mouse:** every mouse button can be bound, a melee alias, one-key Focus, keyboard key-cap
  button prompts (`LARP_PROMPTS=keys`), the default keys are a full keymap (tap / long / held / toggle), and the
  log names the controls.ini paths it searched when none is found.
- **Frame generation 3x / 4x on RTX 50 cards**, through NVIDIA's own driver path (no Streamline needed);
  Streamline is opt-in (`LARP_FG_BACKEND=streamline`). The HUD is no longer doubled by frame generation.
  Also: MVFG (motion-vector frame generation for any card), DittoSR, and DLAA (100% render scale).
- **MFG Unlocker and mods loader** (gamingwithhomie): loads an MFG Unlocker or mods you put in the folder;
  works with GIMZZY's layout and Kerosene's larp zip. Launcher row.
- **Ultrawide:** native 2560x1080, 3440x1440, 5120x1440 or your monitor's size; black bars for 16:9 on wide
  screens; HUD placement and scale (live in F10); the F10 menu keeps its shape.
- **First-person view** (F7, F10 menu, launcher row).
- **Intro:** play or skip the Rockstar intro (launcher row), or skip every movie (`LARP_SKIP_BINK`).
- **Picture switches** (all off by default, launcher rows): screen gradient, screen overlay, depth of field
  (from Darner PR #483) and lens flare.
- **Audio:** volume boost or cut (`LARP_AUDIO_GAIN`, 0.25-4) and reverb off (`LARP_AUDIO_REVERB=0`).
- **Faster texture streaming on CPUs with AVX2:** compressed-texture decoding about 1.6x faster
  (`LARP_BCPACK_SCALAR=1` uses the old path).
- **NVIDIA CPU-visible VRAM** (`LARP_CVV=1`, opt-in, launcher row) for cards with a large BAR.
- **Launcher rebuilt:** Play and the everyday settings on one page, the rest under Advanced; settings it
  shares with F10 (upscaler, quality, sharpening, frame generation, frame rate, texture detail, first person,
  HUD) are the same values in both; HDR, exposure, button prompts rows; an **Open logs folder** button.
- Borderless window at start (`LARP_DISPLAY_MODE=borderless`); Z-ROX controller hold for mod menus
  (`LARP_TRAINER=1`); the pipeline bar says when it is loading cached pipelines rather than compiling.
- A once-a-minute **memory** line and **audio** line in the log, so long-session problems can be traced.
- **CPU-side experiments, off by default:** `LARP_COPY_SCATTER=2` sends thousands of small per-frame copies as a
  few GPU passes (halves that CPU work, about 3 -> 1.5 ms a frame, but frames are not faster yet: the card
  waits about 1 ms longer); `LARP_SUBMIT_SPLIT`; `LARP_SUBMIT_TIMES=1` for measuring. See README.

### Changed
- The tiled cascade-shadow pass runs larp's own translation instead of a hand-written replacement shader
  on every card (costs about 0.3 ms; `LARP_NVIDIA_SHADOW_REPLACE=1` brings the replacement back).

### Known issues
- Soft shadows above Low still show blocky tiles that grow over a session (see ISSUES.md).
- Jason's hair can look bleached in some light; not reproduced in testing yet.
- Speed is about the same as 1.1 (about 31 fps on the test bench: 1440p, DLSS Quality + Ray Reconstruction,
  ray tracing on, RTX 5080).
- GeForce GTX 10 cards still lack a mesh-shader fallback (most of the world does not draw); next release.

Thanks to the larp community authors credited in CREDITS.md: gamingwithhomie, iws322112, yyc160, susu, feng,
Kassadd, compl3xity1337, j, SheppardX / Christopher Helmbold, niiniiniintje, greedtv92, Zettrox, theforgotten669,
fuzeofficial, and the DropItLikeItsHot (DILIH) and Darner authors.

## 1.1 (2026-12-06)
- Mouse and keyboard came back after a controller was used (last device wins).
- PlayStation controllers (SDL3.dll in the package).
- The launcher sets the NVIDIA shader heap at the first Play (one admin prompt).

## 1.0 (2026-12-06)
- First larp-dilih release: CNF's larp with DILIH's work and community fixes.
