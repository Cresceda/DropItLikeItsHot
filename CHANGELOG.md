# larp-dilih changelog

## 1.2.4 (not released yet)
- **Crash fix: lower resolutions no longer end the game at start** (a breakpoint, 0x80000003, at title+0x247af2d,
  seen in a player's crash log): the title's back-buffer pool breaks when smaller back buffers leave more than 2 MiB
  of it unused; that check is removed and the pool raised to 192 MiB (Bad3r, from larp-linux 9a1a24e).
- **Dynamic weather fix, on by default** (sov87, PR #209): weather progresses and seasons follow story progress
  again: timed weather transitions no longer leave a permanent forced-weather lock, seasonal weather is looked up
  in the active season's day patterns, the day-0 pattern wraparound and the title's empty weather-reset stub are
  fixed, saves whose season fell behind the story catch up, and weather frozen by a finished script is released in
  free roam (never during missions). `LARP_WEATHER_FIX=0` turns it off. Retail build 1.0.2.1 only.
- **The F10 menu and the F9 panel in larp-dilih's own look** ("DILIH Heat"): see-through graphite panels with cut
  corners, the ember accent and the drop mark, text in Chakra Petch, Inter and JetBrains Mono (SIL OFL 1.1, in
  `bin\fonts`), drawn at the output's size so it is sharp at 1080p, 1440p and 4K. The menu has pages by topic
  (Display, Upscaling, Ray tracing, Detail, Frame generation, Controller, Performance overlay, About) instead of
  Picture / Untested; settings whose effect is not tested carry an UNTESTED mark, those taken at the next start a
  RESTART mark. Left / right step a value (A sets it, B cancels), Y (Delete) puts it back to its default, LB / RB
  change the page; the prompts show PlayStation's symbols with a PlayStation pad. About opens the log folder.
  settings.ini's keys and sections are unchanged.
- **Performance panel: position, size, layout, background** (F10, Performance overlay; settings.ini `perf_position`,
  `perf_size`, `perf_layout`, `perf_background`; position and size also in the launcher's Advanced window): any
  corner or the middle of the top or bottom edge, 75% to 200%, full or compact (frame rate and time alone),
  see-through or solid. Taken at once.
- **Controller page:** button prompts (`button_prompts`), DualSense adaptive triggers (`ds_triggers`) and lightbar
  (`ds_lightbar`) in settings.ini and F10, taken at the next start; `LARP_PROMPTS`, `LARP_DS_TRIGGERS` and
  `LARP_DS_LIGHTBAR` still win.
- The panels are laid over the picture by a small blend draw, recorded only while one shows; with none shown a
  present still reads one flag and nothing else.
- **Fixed on NVIDIA: blocky shadows and dark skin after a restart.** NVIDIA's driver numbers static samplers in
  the order they are first made, and a pipeline loaded from the disk cache in a later run kept the old numbers,
  so it sampled through the wrong samplers. The title's 25 samplers are now made first, in one fixed order
  (larpcity/larp #1858 by Oztürk Yunus). The pipeline cache is made again once on the first start.
- **Swap chain made again when the title destroys its window** (a white screen from then on before;
  DelusionFix 1.5.0, by way of CNF's larp source of 2026-12-07).
- From CNF's larp source of 2026-12-07 (GPL-3.0-or-later), **all off by default**, for A/B tests:
  `LARP_SEND_AS_PREPARED=1` (the title's lists of one submission go to the card in groups, each as soon as it is
  prepared, only where the groups are independent; `report` only counts; `LARP_SEND_AS_PREPARED_PARTS=2..8`,
  default 3; by MackarelGhost's cnf-extras), `LARP_SCOPED_COPY_BARRIER=1` (the waits around buffer copies on the
  card no longer drain render target and depth work) and `LARP_BARRIER_DEDUP=1` (a title barrier call's
  repeated global barriers recorded once; both DelusionFix 1.5.2), `LARP_TILE_ALLOC_PATCH=1` (32-lane cards: a
  console program's two-step tile-list allocation done per lane, so the two halves of a 64-lane wave no longer
  take each other's tiles; turning it on translates the affected programs again).
From larpcity/larp's open pull requests (GPL-3.0-or-later), ported by hand, each off unless its switch is on where
it changes speed or behaviour:
- **Variable rate shading** (`LARP_VRS=1`, off by default; larpcity/larp #2120 by scratchyone): the title's own
  shading rates and rate image go to cards with D3D12 VRS Tier 2 (the rate image is cut down to 16 x 16 tiles on
  NVIDIA, keeping the finest rate of each block). Less pixel work where the title asks for it; the picture is then the
  console's coarser shading there.
- **Fewer barrier calls** (`LARP_BATCH_TRANSITIONS=1`, off by default; larpcity/larp #2112 by scratchyone): the
  title's legacy texture transitions of one call go to the card in one `Barrier` call (a new one only where a texture
  is named again). Same barriers, fewer calls; the picture is unchanged.
- **Faster warm start** (`LARP_WARM_ROOT_SKIP=1`, off by default; larpcity/larp #1925 by MoonYueya, after #481 by
  ZerefDragnee1l): at a start after the first, a pipeline whose blob is already on disk is passed over before its root
  signature is made, not after (some 85,000 root signatures fewer at a warm start). Nothing else changes.
- **Start-up fix: the Agility SDK check no longer trusts a damaged DLL's header** (larpcity/larp #2133 by
  amazedturnip): a section whose end wraps past 4 GB is read as no match instead of an overflow.
- **Shader cache fix: a temporary file left by a crashed run no longer fails a translation** (larpcity/larp #2161
  by amazedturnip): the write steps over a stale `.tmp-*` name to the next one.
- **Wave32 translation fixes** (`LARP_W32_DST_READS=1`, off by default; larpcity/larp #2096 by egemego): on NVIDIA's
  32-lane waves, a value an accumulate (`v_fmac`/`v_mac`), swap or dot product makes from its own per-lane
  destination is no longer taken as the same in every lane, and DPP row write masks test the console lane, so the
  upper half of a split 64-lane wave uses its own rows. Changes the picture only where the old translation was
  wrong; the shader cache is translated again with it on.
- **Exact sign moves and rounding in translated shaders** (`LARP_ISA_EXACT=1`, off by default; larpcity/larp #2095
  by egemego): `abs`/`neg` on plain moves and selects keep denormals and NaN bits, and round-to-nearest conversions
  no longer round 0.49999997 up to 1. Changes the picture only where those values occur; the shader cache is
  translated again with it on.
- **8 GB cards: smaller texture heaps and a resident alias pool** (both off by default; larpcity/larp #2073 by
  RussianSanta12, after #1017 by Doffi4): `LARP_TEX_BLOCK_MB=auto` cuts streamed textures from 32 MB heaps instead of
  64 MB on a card whose budget is 8 GB or less (or `LARP_TEX_BLOCK_MB=<8..256>`), so heaps empty and go back to the
  card sooner; `LARP_ALIAS_RESIDENCY=high` gives the targets' alias pool the system's high residency priority.
- **8 GB cards: an automatic streaming budget** (`LARP_STREAM_AUTO=1`, off by default; larpcity/larp #1122 by skid
  with #2136's floor by 4ledmt): with no `--stream-budget` (options.ini `stream_budget = default`), a card with
  under 10 GB of its own memory streams within a third of it (of the process's budget there if smaller), at least
  1536 MB, instead of the console's budget.
- **Ray tracing: damaged streamed meshes cannot reach the structure builder** (`LARP_RT_SANITIZE=1`, off by default;
  larpcity/larp #2004 by egemego): a triangle whose block or vertex index lies past its mesh's becomes empty, and a
  vertex at NaN, infinity or past 1e10 makes its triangle inactive, instead of what may hang the card (a TDR).
- **D3D12 rule fixes in recorded lists** (larpcity/larp #2010 by egemego, in part): a copy of a texture onto itself
  (two of the title's resources on one host texture) is skipped, a depth clear that clears nothing is not sent, and
  query result ranges are bounds-checked without overflow.
- **A WM_CLOSE from another program ends the game cleanly** (larpcity/larp #2035 by egemego): `taskkill` without
  `/F` or a tool that closes the main window now suspends and ends the title as the close button does, instead of
  destroying the window while the title keeps presenting to it.
- **DLSS: the render size without the grid's padding** (`LARP_DLSS_CROP_PADDING=1`, off by default; larpcity/larp
  #2111 by scratchyone): where rounding the render size up to 16 pixels left lines past the output's aspect (as
  1920x1088 for 4K Performance), DLSS is given only the lines the title draws. At 1440p Quality nothing changes.
- **Readback race fix** (larpcity/larp #1774 by AntoanBG3): a GPU readback landing while the layer checked a title
  buffer for CPU writes could be taken as a CPU write and sent back up over the newly landed data; the check is now
  a proper sequence lock (the comparison only counts if no landing or upload ran meanwhile).
- **Freeze fix: the game no longer hangs for good when the house repairs task completes** (`LARP_TINT_FIX=1`, off by
  default until tested in the game; larpcity/larp #553 by dot-mike): the title's lookup of an object in the frame's
  instance map gives up at an empty slot instead of probing for ever for an object it no longer holds; that object
  draws nothing for that frame. Only a truly empty slot ends the lookup (a deleted mark does not).
- From DelusionFix v1.6.0 (DelusionalWizard/DelusionFix, GPL-3.0; README, "DelusionFix 1.6.0 ports"), **off by
  default**, for A/B tests: `LARP_BYPASS_GAME_TAA=1` (the title's TAA, left at default, is turned off while DLSS or
  FSR answers in place of the title's own upscaler), `LARP_EVEN_PACING=1` (after a late frame the next one begins
  a whole frame interval after it, not at once to catch up; from VIda-LARP by Zelbrad), `LARP_KEPT_MAX_MB=<MB>|auto`
  (a cap on the streamed textures kept for reuse after the title let them go; `auto` is DelusionFix's default, a
  24th of the card's memory target within 128-512 MB; unset, they are only trimmed to the card's budget as before).
- **`LARP_KEPT_SWEEP=1` (off by default): stale buffer slots let go of their video memory.** A view-heap slot the
  title never writes again after releasing its buffer kept that buffer alive for the run; with the switch on, such
  constant and buffer slots are made null once a second and the card gets the memory back (larpcity/larp PR #905
  by Lakanya, as TrinityForever15's larp-rdna2 carries it with its type-safety fix). Measured before the port:
  video memory in use creeps 6-11 MB a minute over 40-minute runs, levelling in steps, in 1.2 to 1.2.3 alike.
  present still reads one flag and nothing else. `LARP_OVERLAY=0` draws no panel at all (no F10 menu, F9 panel or
  pipelines' progress), should a card refuse the draw.

- **Memory watch** (on by default, `LARP_MEM_WATCH=0` off): a thread looks at the card's memory, RAM, commit and the
  layer's pools once a minute; every 10 minutes an info line with the 30-minute slope and the three categories that
  grew most; a warning past `LARP_MEM_WATCH_WARN_MB_MIN` (20) MB/min over 30 minutes or a category +1 GB; at
  `LARP_MEM_TRIM_PCT` (90) of the card's budget the layer's budget is held at the use, so kept mip textures and empty
  texture heaps go; still over 95% after a trim, or the commit over 92%, a 15 s "Memory running low - save and restart
  soon" notice. A summary line at exit and in every crash report. Nothing is added to the frame.


## 1.2.3 (2026-12-07)
**Against 1.2.2 on the same bench** (Jason's house, continuous pans, 1440p DLSS Quality + Ray Reconstruction, RT on,
empty settings, RTX 5080; PERF-123-final vs PERF-REG-r122): **33.6 fps vs 28.8 (+17%)**, median frame 24.9 ms vs 30.1,
**frames over 50 ms 3.6 a minute vs 10.3 (-65%)**, p99 39.9 ms vs 47.4, worst 59 ms vs 71, card busy 22.9 ms vs 24.7.

- **Pink / white blobs guard:** no NaN or infinity reaches DLSS any more (jitter, motion-vector scale, pre-exposure,
  frame time); one bad value there spreads through the upscaler's history as pink or bright blobs (ZerefDragnee1l
  3c88d8940, 1fd05bbf0).
- **DualSense: adaptive triggers and the lightbar turn on by themselves** when a DualSense (or Edge) is connected
  at the start (the triggers carry the game's effects; the lightbar is the PlayStation version's magenta).
  `LARP_DS_TRIGGERS=0` / `LARP_DS_LIGHTBAR=off` turn them off; `LARP_DS_LIGHTBAR` takes any colour.
- **Audio crackle fixes** (player report: crackling with gunfire and a yelling crowd, and after a crash's slow motion
  until a restart): the XMA decoder no longer writes about 1 KiB past the title's small overlap buffers into the
  title's own audio memory at every seam between a voice's buffers (only a 16-byte marker now; larpcity 29ba7abf8);
  its writes to the context words the title also writes are atomic, so a title's "input valid" can no longer be
  undone; and Opus voices decode on the title's audio thread without a 46 KB allocation per packet or a new decoder
  per voice (the process heap's lock and fragmentation stalled the mixer). The "audio, last minute" line now also
  gives the time spent on the title's audio threads (Opus packets, reverb blocks).
- **Blocky (8 x 4 / 16 x 16) and jagged shadows fixed** (community patch; larpcity/larp's exact wave32 rules):
  the deferred lighting pass and the ray-traced lamp-shadow trace pass are translated exactly, and the lamp-shadow
  replacement shaders no longer race on their tile word. Soft shadows High and lamp shadows Low now draw clean.
- **New ray-tracing defaults** (faster, same picture): lamp shadows Low (the game's own), ray-tracing structures Low,
  soft shadows Low, sun shadows Medium. In our bench: 32.8 fps and 3.2 long frames a minute against 28.8 and 10.3
  for 1.2.2. Any of them can still be raised in F10 or the launcher.
- **Ray-traced sun shadows run at Medium at least**, whatever `settings.ini`, the F10 menu or the launcher ask
  (their Low gave blocky tiles). `LARP_RT_SUN_FLOOR` is gone.
- **Launcher: Ray Reconstruction is a row of its own** under the Upscaler (Off / On, with NVIDIA DLSS), with an
  **RR model** row (Default, D, E, F: NVIDIA's Ray Reconstruction models, `LARP_DLSS_RR_PRESET`). The render size
  is the Upscaler quality row's. A `dlss-rr` chosen before (launcher or F10) shows as DLSS with Ray Reconstruction on.
- **Skodar frame generator** (by Skodar, after Darner's Streamline driver): DLSS frame generation through NVIDIA
  Streamline, whose own swap chain shows and paces the frames, with Streamline's Reflex. Chosen with Frame generator:
  Skodar in the launcher (or `frame_generator = skodar`, `LARP_FRAME_GENERATOR=skodar`). The package now ships
  NVIDIA's Streamline 2.14.16 files (bin\streamline, signed by NVIDIA; licences in licenses\streamline).
  **Skodar is the Automatic frame generator on RTX 40/50 cards** (its picture is clean where the layer's own DLSS
  frame generation tore edges); other cards keep DLSS or FSR. `LARP_SKODAR_AUTO=0` keeps the layer's own.
  Skodar's second build: DLSS frame generation now gets the game's real camera (its matrices and how it moved) and the
  picture without the interface, and resets on the first frame with a camera: fewer torn edges while the camera moves.
From larpcity/larp (the main larp project, GPL-3.0-or-later), its fixes after gamingwithhomie's v1.2.0:
- **Shadows, reflections and lighting on 32-lane cards (NVIDIA):** nine of the game's compute programs (shadow
  masks incl. the ray-traced one, the deferred fallback and probe gather passes, the voxel resolve, the
  intensity-based light clustering) now translate exactly instead of half a wave at a time, which drew coarse
  squares in reflections and lighting; the irradiance cache's shading pass translates cleanly too
  (aptenstudio 3782be1c2). The shader cache is translated again once on the first start.
- Quad mask variants (dithered clouds and fades) stay made once made, so they no longer flicker drawn whole
  after the start (hederbrian d241fd198, #1640).
- Controllers: a trigger effect on one trigger leaves the other trigger's rumble alone (smacket 658645a97, #1617).
- `LARP_D3D12_DEBUG=0` / `LARP_D3D12_GBV=0` now mean off (before, any value turned them on) (Pavan Rikhi 1e2ebf448, #774).
- Performance: GPU write-watch and slot-free scans (eyyun 56e8ad001, 419f724ad), pager block reuse (vanya890
  c8cbcec70), 3D texture tiling (Zeref e108d2478), DirectStorage staging fairness and workers capped by installed
  RAM (Zeref a9a94f505), input statistics only gathered with debug logging (ExzoTikStyle ff772f36e, 297d8852c),
  opt-in worker wait polling (vanya890 bc426bfc8); `LARP_CARD_TIMES` times the FSR upscale and logs the copy
  queue (P2xe1 0b83a2186, 4e27c791e).
- **Blocky lighting and lamp shadows on 32-lane cards (NVIDIA):** the deferred lighting pass and the 64-lane
  ray-traced local shadows trace pass translate as whole console waves, which left flat 8 x 4-pixel blocks in the
  lit picture and in lamp shadows (RT local shadows above Low). `LARP_SHADER_SAVE_ONLY=<hash>,...` limits
  `LARP_SHADER_SAVE` to those shaders (community patch via nullpaste.org/rAgI_uV_eEkj). The shader cache is
  translated again for those two programs.
- **Small buffer copies from standing heaps, on by default** (cnf-extras `LARP_COPY_SLABS` + `LARP_ONE_MAKER`, with
  our slab fix: stock kept ahead of bursts, one thread makes each new copy): on the retest at the 1.2.3 defaults
  34.7 fps and 7.4 long frames a minute against 32.7 and 13.8 without (two runs each, memory level). `=0` turns
  either off.
- From the cnf-extras public package (GPL-3.0-or-later), **the rest off by default** (each `=1` to try, `report` to
  count only): `LARP_HEAP_AHEAD` (the 128 MiB heaps larp places small buffers in made ahead on a worker thread
  instead of mid-frame; smoother on the 1.2.3 retest, but its memory grew 100-120 MB a minute), `LARP_CARD_WAIT` (card waits timed in 1 s slices, a removed card ends the run with a report),
  `LARP_FEED_ON_STALL` (keeps the game's 30 s watchdog fed while one of larp's own waits is open),
  `LARP_VIEW_FINISH_GUARD` (a bound on a game lookup that can spin forever) and `LARP_RECSET_GUARD` (a guard
  on the game's 16-bit record-set overflow, from DILIH).
- **Fewer long frames: the title's render and recording threads run at its job threads' priority**, Windows' wake-up
  priority boost stays on and title threads flush denormal floats (GIMZZY's `LARP_RECORD_SIDE=1` priority part,
  `LARP_PRIORITY_BOOST=keep`, `LARP_DENORMALS=flush`, now on by default). Two 5-minute pans each: frames over 50 ms
  20.6 and 15.5 a minute before, 0.4 and 2.6 after; worst frame 222/131 ms before, 51/56 ms after. `=0` turns each off.
- **Also on by default now** (owner: "set all our winners as default"; one 5-minute pan each, `0`/`off` turns each
  off): `LARP_BUFFER_AHEAD` (cnf-extras; buffer copies made ahead of the draw: 6.0 long frames a minute and p99 41.2 ms
  against 13.8 and 43.1 without, memory level) and GIMZZY's `LARP_WC_KEEP` (the title's write-combined heap keeps a
  freed allocation's pages, up to 64 MB) with `LARP_MEMORY_SAVER` (idle copies in the PC's memory let go after 5 s
  instead of 10): 33.0 fps and 4.2 long frames a minute against 31.4 and 15.5-20.6.
- **CPU, memory and audio switches ported from GIMZZY's larp fork v3.0.0** (README, "Threads and memory"); besides
  the thread set above, each off unless set: `LARP_RECORD_SIDE_PARTS=reserve` (cores kept for the render side on
  hybrid CPUs), `LARP_BULK_CORES` (pipeline and storage workers on E-cores), `LARP_FIRST_DRAW`
  (pipelines created in play made at once), `LARP_HEAPL_KEEP` (the title's small-block heap keeps its pages),
  `LARP_AUDIO_DEVICE_MS`,
  `LARP_NVPROFILE=report|0`.
- **Ported from GIMZZY's larp fork v3.0.0 (dev switches, all off by default):** `LARP_RT_STRUCT_CACHE` (reuse
  ray-tracing structures the game loads again with the same inputs instead of rebuilding them on the card),
  `LARP_SLFG_CAMERA` / `_DILATED` / `_JITTERED` (frame generation motion flags), `LARP_INTERP_HIGH_HALF` (16-bit interpolation into the right
  register half: smoke and fire drawn as solid rectangles), `LARP_F16_NATIVE` (shorter, bit-identical 16-bit float
  narrowing in translated shaders), `LARP_CARD_RESERVE_MB`. See README, "GIMZZY ports".

## 1.2.2 (2026-12-06)
- **Fixed: the game hung for several seconds about once a minute (1.2, 1.2.1).** Two once-a-minute jobs added
  in 1.2 are now off by default: the "memory, last minute" log line (it walked the game's whole address space
  while holding locks; `LARP_MEMORY_LINE=1` turns it back on) and the driver shader cache re-trim under memory
  pressure (the driver then paged its cache back in; `LARP_DRIVER_CACHE_PRESSURE_MB=3072` restores it). The
  memory leak fix itself (1.2) is unchanged. The driver shader cache is again looked for during the first 5
  minutes only, as in 1.1 (each look walked the whole address space; in 1.2 it ran every minute all session).
- **Launcher:** Further switches take several switches on one line, separated by spaces (in 1.2 `LARP_A=0 LARP_B=0`
  on one line was read as one switch with the value `0 LARP_B=0`). One per line still works.
- **AMD Radeon:** compute programs that RDNA cards refused at 64-lane waves (and larp dropped) now translate,
  retrying without early-outs, then in the 32-lane form tested on NVIDIA; the replacement shaders are compiled
  pinned to 32-lane waves, the width they were tested at (PR #200 by c0ldpiston, with iceboerg00/larp-amd
  750aabb by larp-amd-fix). No change on NVIDIA, but the shader cache is translated again once on the first start.
- **Building from source:** `scripts\get-runtime.ps1` downloads the D3D12 Agility SDK, SDL3, FSR and (with `-Dlss`)
  DLSS into the build folder, each checked by Microsoft's/AMD's/NVIDIA's signature or a pinned SHA-256
  (PR #198 by c0ldpiston; SDL3 pin and `-NoFsr` / `-Dlss` added).
- `LARP_RT_SUN_FLOOR=0` (testing only) lets ray-traced sun shadows go below Medium; a 1.2.2 test run showed their
  Low brings back the blocky tiles, so the Medium floor stays.
- **Launcher: a Ray tracing row** (Auto, Ultra, High, Medium, Low) that sets the game's ray-traced shadow and
  structure settings together; Low lowers lamp shadows and structures and turns distant-light shadows off, the
  sun's shadows stay Medium. A mix set in F10 shows as Custom and is left alone.
- **Launcher: a choice in the Advanced window now stays** (MVFG went back to AMD FSR after closing it; HUD placement
  and scale too).

### HDR (`LARP_HDR=1`)
- With a custom resolution HDR10 never turned on (black start screen, then a washed-out picture): the HDR10
  scene plane is now the base and the HUD plane is laid over it (gamingwithhomie 0271a2a76 by Mathi5).
- HUD edges and shadows over HDR were too bright (premultiplied alpha); frame generation (DLSS-G, FSR, MVFG)
  took the HDR10 picture for SDR (ZerefDragnee1l 2e9e9fd87).
- The F10/F3 panels showed white at 10,000 nits; now at paper white. HDR is found on a second monitor or a
  monitor on the CPU's graphics; the swap chain carries HDR10 metadata at the display's peak (from Darner).
- `LARP_HDR=1 ` (a space after it, as cmd's `set LARP_HDR=1 && ...` leaves) turns HDR on (gamingwithhomie 39f2d1ae7, #982).

## 1.2.1 (2026-12-06)
- **Launcher: 3840x2160 in the resolution list.** In 1.2 the launcher had no 4K choice: a 4K value in its
  settings fell back to 2560x1440, and its resolution overrides the F10 menu, so 4K players got 1440p upscaled.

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
