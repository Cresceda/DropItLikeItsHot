# larp-dilih: known issues

Current version: **1.2.2**. Changes: `CHANGELOG.md`.

What players have reported with Larp-dilih, what we know about each, and what to do. Newest first.
To report a problem, send the newest log (`%LOCALAPPDATA%\larp-launcher\logs\`, or `logs\play.log`),
`BUILD.txt`, your graphics card and driver version, and what you saw.

## Open

### Blocky 16 x 16 tiles on lit floors, walls and people (base larp bug)
- **Seen:** every larp build so far, before and after our changes; on sunlit interiors and on characters;
  it grows over a play session. Reports say it is worse above 1080p.
- **Known:** it is not caused by the ray-traced sun shadow setting (seen at Low, Medium and High).
  The cause is not found yet; the community repository has no fix either.
- **Fix: Soft shadows on Low** (F10, or `shadow_soft_shadows = low` in `data\7952987A\settings.ini`). A
  player found it; the tiles come from the soft-shadow pass above Low. From the next version larp sets Low
  when the setting is left at default (the game's own value is High); a value you pick is kept.
- Other things players tried: RT local shadows on Low, Texture detail at full, Series S mode.
- **Being tested:** larp now runs the translated `CS_ShadowRenderTiledCascades` (191ecaed66eea3b1), as DILIH did,
  in place of its hand-written replacement, where the block edges first show. If it holds, soft shadows and RT local
  shadows can go above Low again, which also gives hair its shadow back (bleached hair in sun on Low).
  `LARP_NVIDIA_SHADOW_REPLACE=1` brings the replacement back.
- If the blocks only show while shaders are still compiling and clear after a minute, that is the
  shader warm-up, not this bug.

### GPU crash ("device removed", 0x887A0005) on an RTX 3090
- **Seen:** 1.0, RTX 3090 24 GB, driver 621.47, 1440p, every option at default, about 12 minutes in.
- **Known:** the log ends with `host GPU device removed`; seven compute programs and several mesh programs
  were in flight. That PC did not have larp's NVIDIA profile (larger shader heap) set.
- **Do:** update to 1.1 (the launcher now sets the profile at the first Play, one admin prompt), or run
  `configure.cmd` once as administrator. If it happens again, send the log: larp turns on GPU breadcrumbs
  for the next start after a crash, which names the command that failed.

### Game closes with exit code -2147483645 (0x80000003, a breakpoint)
- **Known:** something in the process hit a debug break with no debugger attached. Most often this is
  NVIDIA Streamline / DLSS frame generation; one log showed many Streamline "out of order frame" warnings.
- **Do:** turn frame generation off and see if it stops; send the log and `data\7952987A\crashes.log`.

### "memory allocation of N bytes failed"
- **Seen:** on a non-dilih larp build at the menu (RTX 4060 Ti, 32 GB, 64 GB page file).
- **Known:** Windows refused memory because the commit limit (RAM + page file) was full during the shader
  warm-up. The same player's 1.0 run had no such crash.
- **Do:** use Larp-dilih (shaders are prepared before play); check that the page file is really as large as
  set (Task Manager, Memory, "Committed"); keep free space on its drive; clear
  `%LOCALAPPDATA%\NVIDIA\DXCache` if it is very large.

### Memory warnings in Xbox Series S mode
- **Seen:** `ERROR larp_gpu::regions: title memory read inside a buffer the GPU owns` in a Series S run
  (RTX 5060). Never seen in Series X runs.
- **Do:** if you see wrong pictures in Series S mode, try Series X (launcher, Console row) and tell us.

### Long freeze on the very first world load
- **Known:** the first start of a new install compiles the shaders it has never seen (one 4060 Ti run had a
  21.7 s frame entering the world). Later starts load them from the cache.
- **Do:** let the launcher's "Precompile shaders" run before Play; start the game a second time.

### Phone call audio
- **Known:** phone call voices were missing. gamingwithhomie's fix (xapu Opus / PCM conversion, XMA2 overlap
  carry, 1250552dd) is ported, with larp-dilih's crackle fix kept.
- **Status:** fixed in the next build; not yet heard in game.

### Missing features other larp builds have
- Settings such as `first_person`, `hud_scale`, `hud_placement`, `language` from other builds are ignored
  (a warning in the log, nothing breaks).
- The Rockstar intro video is skipped (`-skipToIIS`).

### Older cards
- GeForce GTX 10 cards have no mesh shaders, so most of the world does not draw. A fallback is planned.

### Antivirus
- A few heuristic scanners (3 of 68 on VirusTotal for the launcher) flag the launcher because it is new,
  unsigned and starts another program. The source is public; build it yourself if you prefer.

## Fixed

### 1.2
- **Audio crackle and stalls after 30-40 minutes:** memory no longer grows over a session (texture-view
  shapes keyed on the game's unused padding filled a table until RAM ran out). 45-minute test: memory flat.
- NVIDIA driver shader cache trimmed all session; audio clicks at buffer edges; phone call voices; a drifting
  stick no longer takes keyboard and mouse away; GPU device-removed fixes from other forks; launcher
  shader-heap step asked once.

### 1.1
- **Mouse and keyboard stopped working** for the rest of a session once any controller registered input
  (a plugged-in pad, a drifting stick, Steam Input or DS4Windows virtual pads). Now the last device used
  wins: a key or mouse button gives control back to keyboard and mouse; a pad takes it with a real press.
- **PlayStation controllers not seen.** `SDL3.dll` is now in the package; DualShock 4 and DualSense work.
- **NVIDIA shader heap not set for launcher users.** The first Play sets it (one admin prompt).

### 1.0
- Gun shop GPU hang, black flickering textures and trees, cascade shadow staircases, NVIDIA's shader cache
  filling RAM, shader compile freezes, vignette (off by default), launcher Upscaler row labels one off
  (picking "AMD FSR" chose Ray Reconstruction).

## Notes

- Frame generation 3x / 4x is an RTX 50 feature; other RTX cards get 2x (the log says so once).
- DLSS frame generation is larp's own through NGX (no Streamline folder needed); NVIDIA Streamline only with
  `LARP_FG_BACKEND=streamline`.
- Ray tracing position fetch is a developer option (needs a preview runtime and Windows Developer Mode);
  it is not in the release package.
