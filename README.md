# larp-dilih

**Current version: 1.2.2** (2026-12-06). larp-dilih is CNF's larp with the DropItLikeItsHot (DILIH)
work and community fixes ported in; `ISSUES.md` lists known issues.

A compatibility layer that runs an Xbox Series title natively on Windows from
files the user supplies. CREDITS.md names the projects it builds on.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's
developer or publisher.

## Credits

- **[XCL](https://github.com/ivall/xcl)** by ivall and its contributors
  (GPL-2.0-only) was used as a reference for how the same title behaves under
  another layer. Fixes inspired by it were written anew.
- **[Darner](https://git.gtahub.st/TrustNo1/Darner)** by TrustNo1 and its
  contributors (GPL-3.0) is the source of the mouse and keyboard support:
  the bindings, the 1:1 look hook and the map and menu hooks were ported
  from its v2026.12.04.01 release.

## Building

Requirements: Windows 10/11 x64, Rust (pinned in `rust-toolchain.toml`), a
C++17 compiler, and `dxc` (the one `DXC` names, else the newest of the Windows
Kits, else `dxc` on the path).

```powershell
cargo build --release -p larp
target\release\larp.exe run <game dir>\<the title's exe> --execute
```

`scripts\get-runtime.ps1` downloads the runtime `larp.exe` loads beside itself
into `target\release`: the Agility SDK's `D3D12\` (the version `agility.rs`
names; without it the system's runtime has no buffer views by byte offset)
and `SDL3.dll` (DualShock 4 and DualSense pads), which it finds there, and
FSR into `fsr\` and DLSS into `dlss\`, which it reads from the folders
`LARP_FSR_PATH` and `LARP_DLSS_PATH` name. FSR's and DLSS's files are pinned by SHA-256.

The replacement shaders' sources are not in the repository; the build compiles
them into `target\shader-replace` from the folder `LARP_SHADERS_DIR` names
(the one holding `replace\`):

```powershell
$env:LARP_SHADERS_DIR = '<folder holding replace\>'
cargo build --release -p larp
```

## Launcher

`scripts\build-launcher.ps1` builds `target\launcher\larp-launcher.exe` (the
.NET Framework compiler every Windows 10/11 has). Put it beside `larp.exe`, or
in the folder above a `bin` folder holding it. It asks for the game's exe once,
and starts `larp.exe run "<exe>" --console <console> --execute -- -skipToIIS`
The main window has Play and what players change (resolution, display mode,
HDR, upscaler and its quality, frame generation, frame rate cap, console,
first person, the picture options and the game's screen effects); Advanced has
the rest (HUD placement and scale, the performance panel's position and size, intro, movies, button prompts, NVIDIA CVV,
frame generator, DLSS sharpener, priority, precompile, log, further switches,
the cache, data and Streamline folders, the mouse and keyboard bindings, the
precompile, shader heap and low-end buttons). A row is a list (its open list
tags the default and says a line about each value), segments or a slider; a
right click puts it back to its default. The settings the F10 menu also has
(upscaler, its quality, sharpening, exposure, frame generation and generator,
frame rate cap, texture detail, first person, HUD placement and scale, the performance panel's position and size)
and the Ray tracing row (Auto, Ultra, High, Medium, Low: the sun's and local
shadows, the structures' quality and the moving and distant-light shadows
together; sun and lamp shadows stay Medium at least; a mix made in F10 shows as
Custom and is left alone) are written to the game's `settings.ini` and read from it, so the launcher and
the F10 menu show and change the same values; the others are given as `LARP_*`
variables. It moves the game's window onto the chosen display and makes it
borderless there (Alt+Enter). `larp-launcher.exe --print-env > file` writes
what Play would start (arguments, variables, settings.ini values) and starts
nothing; `scripts\test-launcher.ps1` tests the rows against larp's source.
Settings: `%LOCALAPPDATA%\larp-launcher\launcher.ini`;
logs (larp's output): `%LOCALAPPDATA%\larp-launcher\logs`.

## The F10 menu and the F9 panel

F10 opens the settings menu over the game; F9 shows the performance panel. Both are drawn in larp-dilih's own
look (graphite, cut corners, ember accent) with Chakra Petch, Inter and JetBrains Mono, which `bin\fonts` holds
(`scripts\get-runtime.ps1` puts them beside a checkout's `larp.exe`; `LARP_FONTS_DIR` names another folder;
without them Windows' Segoe UI and Consolas stand in). Text is rasterised at the output's size.
`LARP_OVERLAY=0` draws no panel at all: no menu (F10 does nothing), no F9 panel, no pipelines' progress.

- Pages: Display, Upscaling, Ray tracing, Detail (the game's own detail settings), Frame generation, Controller,
  Performance overlay, About. A row's RESTART mark: taken at the next start; UNTESTED: the game reads it, its
  effect here is not known; ENV: a `LARP_*` variable fixes it.
- Pad: up / down move, left / right step the value (A sets it, B cancels), Y back to default, LB / RB pages, B
  closes. Keyboard: arrows, Enter, Escape, Delete or Backspace, Page Up / Page Down or Tab. The game gets no input
  while the menu is open.
- Performance overlay: `perf_position` (top left, top centre, top right, bottom left, bottom centre, bottom right),
  `perf_size` (75% to 200%), `perf_layout` (full, compact: frame rate and time alone), `perf_background`
  (see-through, solid); taken at once.
- Controller: `button_prompts` (auto, xbox, playstation, keys), `ds_triggers` (on, off), `ds_lightbar` (magenta,
  red, amber, white, off); taken at the next start; their `LARP_*` variables win.
- About: the version (`LARP_VERSION`, which the launcher gives) and a row that opens the log folder
  (`LARP_LOG_DIR`, which the launcher gives, else the settings file's folder).

## Keyboard and mouse without bindings.ini

From gamingwithhomie/larp (6ad6d8778). When no `bindings.ini` is set
(`LARP_MNK_BINDINGS`, the launcher's bindings), `LARP_CONTROLS=auto` (the
default) lets the keyboard press the pad until a pad presses something, and a
click in the window captures the mouse. Focus loss, Alt+Tab, F10, F2 or a
pad's press lets it go (a click captures it again; a key or a mouse button
after a pad's press gives control back to keyboard and mouse).
`LARP_CONTROLS=mnk` always uses keyboard and mouse; `pad` turns it off.

The mouse turns the camera 1:1, as in a PC game: its raw counts go straight
into the title's look (`crates/larp-hle/src/mouselook.rs`, Darner's look hook,
retail b99f876b only), on foot, aiming (a scope's zoom slows it as the title
does) and in vehicles. No dead zone, no acceleration, no smoothing. On the
title's menus, the map, the weapon wheel, while Alt is held (lock picking and
other mini-games that read the stick) and wherever the title is not running
its look, the mouse is the right stick as before.

| Setting (`controls.ini`) | Variable | Values |
|---|---|---|
| `mouse_mode` | `LARP_MOUSE_MODE` | `direct` (default): 1:1 camera; `stick`: the mouse is the right stick everywhere (before 1.2) |
| `sensitivity` | `LARP_MOUSE_SENS` | a multiplier, 1.0 default: 0.0015 radians (0.086 degrees) a mouse count directly; the stick's speed with `stick` |
| `invert_y` | `LARP_MOUSE_INVERT_Y` | `1`: mouse up looks down |
| `vehicle_auto_center` | `LARP_VEHICLE_AUTO_CENTER` | `auto` (default): the vehicle camera stays where the mouse turned it until the mouse is still 1.5 s, then centres behind the vehicle; `off`: it stays; `on`: the title's own (as with a pad) |

`controls.ini` wins over the variables (the launcher's Mouse rows are
variables). With `bindings.ini` the 1:1 look is `NativeAim` there, as before.

The default keys are the owner's keymap (another larp build's F11 key mapper,
preset 6; its on-foot, general and menu keys):

| Keys | Action | Pad |
|---|---|---|
| W A S D | move_up/down/left/right | left stick |
| mouse | | camera 1:1 (right stick on menus, the map, the weapon wheel, Alt held) |
| Mouse1 / Mouse2 | shoot / aim | RT / LT |
| Shift | sprint | A |
| Space | jump | X |
| X | pad_x | X |
| Ctrl, C | crouch | L3 |
| Z (long) | rest | L3 held (assumed) |
| F | enter_vehicle (and interact) | Y |
| R / V | reload / melee | B |
| Backspace | cancel | B |
| Enter | confirm | A |
| Q | cover | RB |
| E, Mouse5 | pad_rb | RB |
| Tab, Mouse4 | weapon_wheel | LB held |
| Mouse3 | look_behind | R3 |
| T | focus | L3 + R3 |
| Esc | menu (pause) | Menu |
| M | map | View |
| Y | phone (hold: waink) | D-pad Up |
| B | partner_menu | D-pad Down (assumed) |
| J (tap), . / (tap) | detonate, radio | D-pad Left (assumed) |
| L (tap) | headlights | D-pad Right (assumed) |
| H | horn | L3 (assumed) |
| arrows, WheelUp/WheelDown | dpad_* | D-pad (wheel Up/Down) |

"Assumed": the usual Rockstar pad layout, not yet seen in this game. There is
one layout: larp cannot tell on foot from driving (no vehicle hook here), so in
a car W/S stay the left stick and Mouse1 / Mouse2 are gas / brake.

`controls.ini` (`LARP_CONTROLS_INI`, else the folder above `larp.exe`'s, else
`larp.exe`'s own) changes them, `action = keys | how` a line: keys with commas
(`crouch = Ctrl, C`): a letter, a digit, `F1`-`F24`, `Num0`-`Num9`, `Space Shift
Ctrl Alt Tab Enter Esc Backspace CapsLock Up Down Left Right Insert Delete Home
End PgUp PgDn`, punctuation (`,` `-` `.` `/` `=` `[` `\` `]` `'`; by name `Semicolon`,
`Grave`), `Mouse1`-`Mouse5`,
`WheelUp`, `WheelDown`; nothing unbinds. How: `held` (default), `tap` (a short
press), `long` (held at least `long_press_ms`, 600) or `toggle`. Actions: the
table's, `radio_menu` (LB held, assumed), `interact` (D-pad Right), `rs_up`
`rs_down` `rs_left` `rs_right` (right stick), and `pad_a pad_b pad_x pad_y pad_lb
pad_rb pad_ls pad_rs pad_view pad_menu pad_lt pad_rt` for any pad input; the
keymap's names work too (`pause`, `run`, `enter_exit`, `move_forward`, `select`,
`back`, `aim_key`, `shoot_key`, `look_up`...). A key bound in the file leaves
the defaults it had (`melee = Mouse4`: Mouse4 no longer opens the weapon wheel);
a trigger bound to keys only keeps its mouse button. Changed from before: no
1-4 D-pad keys, no I/J/K/L right stick, `view` and `map` press View, `melee`
presses B (it was another name for jump), `focus` is T (was CapsLock), the wheel
is D-pad Up/Down (was Left/Right). `sensitivity`, `invert_y`, `mouse_mode`,
`vehicle_auto_center` (above), `wheel_invert` (also `LARP_WHEEL_SCROLL_INVERT`).
Not expressible: combinations (`Shift+E`), per-context layouts.

## Ultrawide and other monitor shapes

From the community repository gamingwithhomie/larp (see CREDITS.md). Nothing
here changes a 16:9 output on a 16:9 monitor.

- A 16:9 output on a monitor of another shape (a borderless window over a 21:9,
  32:9 or 16:10 monitor) is drawn with black bars instead of stretched, and the
  F10 menu and corner panels keep their shape. `LARP_STRETCH=1` stretches as before.
- `LARP_RESOLUTION` (launcher: Resolution) also takes `2560x1080`, `3440x1440`,
  `5120x1440` or any `WxH` wider than 16:9 (720 to 4320 lines, at most 16384
  wide; `LARP_NATIVE_OUTPUT` / `LARP_NATIVE_SIZE` win over it). On the retail
  build (1.0.2.1) such a size becomes the game's own display mode: the world
  is rendered at that shape, the HUD and menus stay a centered 16:9. Use it with
  the window borderless on a monitor of that size (launcher: Window). Another
  build stops at start with "unsupported build for native ultrawide output".
- `hud_placement` (`centered` | `screen edges`, `LARP_HUD_PLACEMENT`) and
  `hud_scale` (`50%` to `150%`, `LARP_HUD_SCALE`), live in the F10 menu and in
  the launcher: with such an output, the radar goes to the screen's left edge
  and/or is made smaller or larger. Upstream's experimental virtual HUD
  (`LARP_EXPERIMENTAL_VIRTUAL_HUD`, the whole HUD on a wider stage) is not ported.
- `LARP_DISPLAY_MODE=borderless` starts the window borderless over its monitor,
  as Alt+Enter does (for scripts; the launcher's Window row does the same).
  `fullscreen` is taken as borderless (exclusive full screen shows nothing with
  this swap chain).

## First person, intro and movies

- `first_person` (F10 menu, F7, `LARP_FIRST_PERSON=on`; game build 1.0.2.1,
  by Christopher Helmbold): the title's own first-person camera, on foot and
  driving. Off by default; F7 switches it and saves it, so a stuck first-person
  view after an update is F7 (or `first_person = off` in `settings.ini`).
  `LARP_FIRST_PERSON_KEY` moves it to another key (`F1`..`F12`, a letter or a
  digit) or `off`. The Kerosene mod menu also opens on F7 under larp builds: with
  it loaded, set e.g. `LARP_FIRST_PERSON_KEY=F8` (launcher: the extra box), or F7
  switches the view and opens the menu at once.
- The launcher's Intro row: Skip (default, `-skipToIIS`) or Play. Without the
  launcher, `LARP_SKIP_INTRO=1` skips only the intro movie (by niiniiniintje,
  from VIctory-xmem), and `LARP_SKIP_BINK=1` the movies that play once (logos,
  intros), `=all` every movie (menu backgrounds then stay dark).

## HDR, exposure, button prompts, mod-menu hold

From gamingwithhomie/larp dfb445b01 (HDR10 and exposure were already here; the
launcher now has rows for them).

- `LARP_HDR=1` (launcher: HDR): with Windows' HDR on for the display, the game
  renders HDR and larp presents HDR10 at the display's brightness
  (`LARP_HDR_MAX_NITS`, `LARP_HDR_PAPER_WHITE` 80 to 500 nits for the HUD, 150).
  With an interface plane of its own (a custom resolution) the game gives the HUD
  plane first and the HDR10 scene second: the scene is the base and the HUD is
  laid over it in PQ (before, HDR10 never turned on: black start screen, washed
  out picture). The display asked is the first one in HDR on any card; the swap
  chain carries HDR10 metadata at the display's peak; the F10/F3 panels show at
  paper white; DLSS-G, FSR FG and MVFG treat the HDR10 picture as PQ.
- `exposure` (F10 menu, live; `LARP_EXPOSURE` -2.0 to +2.0 EV).
- `LARP_PROMPTS=auto|playstation|xbox|keys` (launcher: Button prompts): `auto`
  shows PlayStation symbols with a DualSense/DS4, else Xbox; `keys` shows keyboard
  key caps of what `controls.ini` binds (mouse buttons as LMB, RMB, MMB, M4, M5).
- `LARP_TRAINER=1`: shares a page with a Z-ROX mod menu so the pad's D-pad, A, B,
  LB and RB move the menu, not the game, while it is open (needs a mod loader).

## NVIDIA CPU-visible VRAM

`LARP_CVV=1` (launcher: NVIDIA CVV; by feng): where Windows offers no GPU upload
heaps (RTX 20; Windows 10 or before 24H2 on RTX 30/40/50), larp maps card memory
for the processor through NVAPI's CPU-visible video memory, on a discrete NVIDIA
card whose BAR1 is over 256 MB (Resizable BAR). Off by default; then `nvapi64.dll`
is not loaded and nothing changes.

## No vignette

Off by default. `LARP_NO_VIGNETTE=1` (or Vignette: Off in the launcher) leaves out the
title's vignette, the darkening toward the screen's edges: in the twelve builds of its
final composite pixel program (`PS_Composite` and its variants) the test of the
vignette's strength is made to skip the tint, the path the title takes with a strength
of 0 (`crates/larp-shader/src/emit/by_hash/no_vignette.rs`), and the guard of its radial
edge colour (the constants from 0x220, also in `PS_LateComposite`) always skips it
(`crates/larp-shader/src/emit/postfx.rs`, Darner's `DARNER_NO_VIGNETTE`). Nothing else in
the picture changes. Only those programs are translated anew; with the switch off no
translation or cache key changes.

## Screen gradient, screen overlay, lens flare, depth of field

All off by default (the launcher's Screen gradient, Screen overlay, Lens flare and Depth of
field rows, On = the game's look). Each patches the title's programs before translation, only where a
program has exactly the shape looked for (`crates/larp-shader/src/emit/postfx.rs`, ported
from Darner PR #483). Only the programs a switch changes are translated anew, once; with the
switches off no translation or cache key changes.

| Switch | What it removes |
| --- | --- |
| `LARP_NO_SCREEN_GRADIENT=1` | The dark screen edges: the composite multiplies the scene by colour gradients down and across the screen (the timecycle's `postfx_grad_*`, darkest at night); its six multiplies become multiplies by 1, in the composite and in the local-exposure grid's copy (`CS_ComputeLuminanceBilateralGrid`); the six displacement-map builds of the composite, which the ported finder does not match, by hash (`by_hash/no_screen_gradient_dm.rs`) |
| `LARP_NO_SCREEN_OVERLAY=1` | The full-screen texture the composite blends over the picture (constants from 0x480): the blend is always skipped, as with a weight of 0 |
| `LARP_NO_LENS_FLARE=1` | Lens flares: `PS_CalculateGhosts` (the ghosts and halos of bright light) loads its two element counts as 0, and the 16 star-streak passes (`PS_GlareBlurPass_0..7`, `PS_MaskedGlareBlurPass_0..7`) load their direction masks as 0: the game's own path with no elements, black. Ours, by hash (`by_hash/no_lens_flare.rs`), not Darner's |
| `LARP_NO_DOF=1` | Depth of field: each circle-of-confusion clamp (`v_med3_f32 coc, x, -23 or 0, 23`) becomes `coc = 0`, so everything is in focus |

Darner's two executable patches (no aim/speed vignette, no lens flare) are not ported: they
come from ZiZc3's VI-Patch, which carries no licence. `LARP_NO_LENS_FLARE` is our own, made
in the shaders instead; there is no aim/speed vignette switch.

## Sharpening and picture options

All off by default; with them off the picture is as before.

- `LARP_SHARPEN_MODE=nis|cas` (launcher: DLSS sharpener): which pass sharpens DLSS's picture
  at the `LARP_SHARPENING` strength. `nis` (default) is NVIDIA Image Scaling's sharpen-only
  pass; `cas` is AMD FidelityFX CAS's (`crates/larp-gpu/src/cas/`, MIT). Under FFX_HDR CAS
  sharpens a tone mapped proxy of each channel, `x / (1 + x)`, and undoes it after
  (`crates/larp-gpu/src/sharpen.rs`). FSR keeps its own RCAS.
- `LARP_LUMASHARPEN=<0..3>` (launcher: Luma sharpen), `LARP_LUMASHARPEN_CLAMP=<limit>`
  (default 0.035): an unsharp mask on luma (3x3 binomial blur), the change clamped to the
  limit and added to each channel alike.
- `LARP_VIBRANCE=<-1..1>` (launcher: Vibrance), `LARP_VIBRANCE_BALANCE=r,g,b` (default
  1,1,1): saturation raised more in dull colours than in vivid ones, the luma kept; greys
  stay grey; below 0 it takes colour away.

Luma sharpen and vibrance run in one pass of ours right after the title's final composite
(`PS_Composite` and its variants, the programs `LARP_NO_VIGNETTE` changes), on the tone
mapped picture and before the HUD is drawn (`crates/larp-gpu/src/postfx.rs`).

## Frame generation, DLAA, MFG Unlocker and mods

- **DLSS frame generation** (`LARP_FRAME_GENERATION=2x|3x|4x`, `LARP_FRAME_GENERATOR=dlss`) is larp's own through
  NGX by default: `nvngx_dlssg.dll` in the dlss folder, no Streamline folder needed; larp shows and paces the
  frames. RTX 40 gives 2x, RTX 50 up to 4x; a count the card does not give is held to what it gives, said once in the
  log. `LARP_FG_BACKEND=streamline` uses NVIDIA Streamline instead (its files in `LARP_STREAMLINE_DIR` or a
  `streamline` folder beside larp.exe).
- **The interface out of generated frames**: where the game draws its HUD into the presented picture, the picture
  just before that draw is copied and given to DLSS-G (`DLSSG.HUDLess`) and FSR (`hudless`), so the HUD is not
  interpolated; `LARP_FG_HUDLESS=0` turns the copy off.
- **MVFG** (`LARP_FRAME_GENERATOR=mvfg`, or 3; settings `frame_generator=mvfg`): larp's own frame generation from the
  game's motion vectors and depth, on any card, 2x to 4x; never the default.
- **DittoSR** (`LARP_UPSCALER=dittosr` or 4, `LARP_FRAME_GENERATOR=ditto` or 4): a second FidelityFX runtime, the
  player's `amd_fidelityfx_dx12.dll` of DittoSR in `dittosr\` beside larp.exe or `LARP_DITTOSR_PATH` (not shipped).
  Its frame generation (one frame, `frame_gen=1` in its `dittosr.ini`) is given the picture without the interface,
  and the interface is put back over its frames unmoved (MVFG's interface pass).
- **DLAA**: `LARP_UPSCALER_SCALE=1.0` (settings `upscaler_mode=dlaa`, the launcher's "DLAA (100%)"): DLSS at the
  output's size, preset K unless `LARP_DLSS_PRESET` names one.
- **MFG Unlocker** (`LARP_MFG_UNLOCKER=1`, or `LARP_MFG_UNLOCKER_DLL=<path>`; the launcher's MFG Unlocker row):
  loads the MFG Unlocker mod's `winmm.dll` (beside larp.exe, in `mfg\`, `%LOCALAPPDATA%\larp\mfg\`; or
  `bin\mfg\MFGUnlocker.dll`, GIMZZY's layout) before the D3D12
  device and NGX are made, for DLSS frame generation on cards NVIDIA does not offer it on. It is a third party's and
  not shipped with larp: the player supplies it. `LARP_MFG_UNLOCKER=0` leaves a `winmm.dll` beside larp.exe unloaded.
  The log line "DLSS: NGX's frame generation capability" says what NGX reports, and whether the unlocker was loaded.
- **Mods**: every `.dll`/`.asi` in `mods\` (beside larp.exe, the folder above, `%LOCALAPPDATA%\larp\mods`) is loaded at
  the start; `LARP_NO_MODS=1` turns that off. `LARP_HOST_NAME=<file name>` shows larp's main module under that name
  while the mods load, for mods that only start in a host program they know.
  Kerosene's larp zip (its `bin` and `mods` folders copied into larp's folder) works as it is: a folder with
  `ViceHook.dll` gets the hook alone (it loads the `.asi` plugins beside it). Kerosene's menu key is F7.

## DLSS Ray Reconstruction

Off by default. `LARP_UPSCALER=dlss-rr` (or Upscaler: dlss-rr in the F10
menu, or the launcher) makes DLSS Ray Reconstruction do the upscaling in
place of DLSS Super Resolution, through the driver's NGX like DLSS itself.
It needs `nvngx_dlssd.dll` in the DLSS model folder (`LARP_DLSS_PATH`; the
launcher's `dlss` folder) and the title's camera hook. Its guides come from
the title's G-buffer (diffuse albedo, normals with roughness, specular
albedo), decoded by a small compute pass of ours. Where they or the camera
are missing (menus, loading, the first frames) DLSS Super Resolution stands
in; the F10 menu's upscaler line says why. `LARP_DLSS_RR_PRESET`: `default`
(the default), `d`, `e` or `f`.

Ray reconstruction is given what the title hands its upscaler: the lit scene
after the title's own denoisers. Leaving those out is a separate opt-in, by
the shader hashes `LARP_SKIP_PIPELINES` takes (comma-separated; each skips
always, not only under ray reconstruction, and a skipped pass leaves its
output as it was, so a group may freeze or smear its effect):

| Group | Pass | Hash |
|---|---|---|
| reflections | `CS_SpatialFilterAlpha` | `0b922bb75dab88ed` |
| reflections | `CS_VarianceFilterAlpha` | `5964b734c70b91eb` |
| reflections | `CS_TemporalResolve2_Opaque` | `71883e40620a567a` |
| reflections | `CS_TemporalResolve1_Alpha` | `34992f2b65a789a5` |
| reflections | `CS_TemporalResolve2_Water` | `9a33a94e28209a2f` |
| shadows | `CS_DenoiseShadowMaskLDSPacked` | `0ea6fac38d096770` |
| diffuse | `CS_Primary_SpatialFilter` | `27eda70a9b51b1b7` |
| diffuse | `CS_IrradianceCache_SpatialFilter` | `24da8a76ee9d2bda` |
| diffuse | `CS_ScreenProbes_TemporalResolve` | `34fb51b8a0312e82` |
| diffuse | `CS_ScreenProbes_RadianceSpatialFilter` | `8cb27ccf2d50c606` |
| diffuse | `CS_ScreenProbes_ResponsivenessSpatialFilter` | `51b2cf55e244b3f5` |
| history | `CS_Disocclusion` | `488b12f581b37bfc` |
| history | `CS_UpdateHistory` | `6fad2980c2774c90` |

The hashes are DropItLikeItsHot's (its `rrdenoise` list), seen on its runs.

## Audio at low frame rates

The XMA decoder keeps the title's audio rings full when every core is busy
(DropItLikeItsHot's fix for the crackling at 15-30 fps, ported).
On by default; each switch's `0` turns it off:
`LARP_AUDIO_PRIORITY` (the decoding thread runs time critical in the
"Pro Audio" class), `LARP_AUDIO_BUFFER_MS` (60: PCM decoded ahead of each
ring, refilled at once when the title reads; up to 500), `LARP_XMA_HOLD_MS`
(50: a stream whose input ran dry waits this long for a refill before it
restarts cold; up to 1000) and `LARP_XMA_REFILL` (a voice whose input ran
out plays on when the title refills it), and `LARP_XMA_CARRY` (an XMA
frame that runs past the end of its input buffer is read on into the next
one instead of dropped: a 10 ms click at buffer edges). `LARP_XMA_KEEP_DRY=1`
(off) holds a voice that ran dry in the middle of a frame until it is
refilled. The log's "audio switches" line says what is in effect; "XMA
inputs since the start" counts frames read across and dry spells.
Once a minute the log's "audio, last minute" line says how many XMA voices
are enabled and how many are stuck (input used up, drained, still enabled),
how full the rings are, how many reads found a ring empty, and how long the
decoder's passes take, to show what grows in a long session.
`LARP_XMA_PAD_END=1` (off) keeps an ended voice that the title leaves
enabled going in silence, so the title can finish it.

Two audio options, off by default: `LARP_AUDIO_GAIN=<0.25..4>` (1:
unchanged) scales every voice the layer decodes, peaks above 3/4 of full
scale bent softly instead of clipped (the title mixes the voices itself, so
many loud voices boosted together can still reach full scale), and
`LARP_AUDIO_REVERB=0` takes the title's reverb out (its convolution reverb
puts out silence; the dry sound is unchanged).

## Textures and culling (DILIH ports)

Two of DropItLikeItsHot's picture fixes, for black textures and objects
flickering in and out. On by default; each switch's `0` turns it off:
`LARP_FILLED_LEVELS` (a placed texture whose read found pages of its finer
levels not there, which read as zeros and show black, is shown from the
first level whose bytes were all there; its slots are made again when that
level changes, and its memory is looked at every 8 frames and read again
once more levels are there) and `LARP_CULL_FIRST` (the title's culling chain
on the card, its depth pyramid, count resets and culls, known by program
name, always waits for its pipelines, also where the title's watchdog is not
fed, and `LARP_SKIP_PIPELINES` never skips it: a cull dropped leaves the
indirect draws with another frame's counts). The log says each switch's
state; "a read found levels without bytes" lines (at powers of two) count
what `LARP_FILLED_LEVELS` did. LOD cross-fades already go through larp's
quad sample mask variants (the title's method 0x470), with no switch.

## BCPack on AVX2 (DILIH port)

DirectStorage's BCPack textures are unpacked with the lanes on AVX2 where
the CPU has it (found at run time; the build still runs on CPUs without
AVX2, which take the scalar lanes). The output is the scalar lanes' byte for
byte (tests on every layout, valid and damaged streams). The log's
"dstorage: BCPack lanes AVX2" (or "scalar") line says which run;
`LARP_BCPACK_SCALAR=1` (read once) forces the scalar lanes, for an A/B. The
"unpack" ms on the "dstorage time per request" line is what it speeds up.

## Ray-tracing build flags

Off by default (dev, for measuring). `LARP_RT_FAST_TRACE` builds the host's
acceleration structures with `PREFER_FAST_TRACE` in place of the title's
`PREFER_FAST_BUILD`; `ALLOW_UPDATE`, `ALLOW_COMPACTION` and `MINIMIZE_MEMORY`
stay as the title asked, and the prebuild sizes the title is told take the same flags.

| `LARP_RT_FAST_TRACE` | Builds that get `PREFER_FAST_TRACE` |
|---|---|
| `0` (default) | none: the title's flags |
| `1` | top levels, and bottom levels built without `ALLOW_UPDATE` (never refitted) |
| `2` | every build, updates included |

The mode is logged once; the RT report line of a diagnostics build
(`--features diagnostics`, `LARP_LOG=info,larp_gpu::rt=debug`)
counts the builds it changed a frame.

## Shadow limits
## GIMZZY ports (dev switches, 1.2.3)

From GIMZZY's larp fork v3.0.0 (GPL-3.0-or-later). All off by default; each is read once and logged when set.

| Switch | What it does |
|---|---|
| `LARP_RT_STRUCT_CACHE=report\|verify\|1` | Bottom-level ray-tracing structures the title rehydrates (loads prebuilt) are keyed by their inputs (build flags, geometry descriptions, transforms, sampled vertex and index bytes; addresses left out). `1`: a rehydrate whose inputs were built before maps the kept structure instead of building it again on the card. `report`: counts what `1` would reuse; `verify`: also hashes the buffers in full and counts keys that matched different inputs (must be 0). A line per frame line. `LARP_RT_STRUCT_CACHE_MB` (default 64) bounds what is kept, `LARP_RT_STRUCT_CACHE_SECS` (default 30) ages entries out; with no room left the whole cache is let go first. |
| `LARP_SLFG_CAMERA`, `LARP_SLFG_DILATED`, `LARP_SLFG_JITTERED` (`0`/`1`) | DLSS frame generation's "camera motion included", "motion vectors dilated" and "motion vectors jittered" set by hand, for both backends (NGX and Streamline); unset: 1, 0 and the upscaler's own jitter flag, as before. For trying ghosting, smearing or dark flicker in generated frames without a rebuild. |
| `LARP_CARD_WAIT=report\|1` | The release build's endless waits for the card are timed (a line a minute when any were over 100 ms). `1`: waited in 1 s slices; a removed device ends the wait, and past `LARP_CARD_WAIT_BOUND_S` (default 30, 0 = none) the run ends with an error instead of hanging. |
| `LARP_INTERP_HIGH_HALF=report\|1` | 16-bit pixel interpolation (`v_interp_p2_f16`) written into the register half its op_sel names, with its clamp and output modifier (Darner's fix, VIctory e29391f: a packed f16 interpolant's high half was never written, so smoke, fire and vortices could draw as solid rectangles). `report`: counts only, a line every 20 s. Part of the shader cache key: the first run with it set translates every shader again. |
| `LARP_F16_NATIVE=1` | 16-bit float results narrowed by a shorter instruction sequence that gives the same bits as today's emulation for every input (tests prove it over every half and a sample of floats). Fewer shader instructions; no picture change. Part of the shader cache key. |
| `LARP_CARD_RESERVE_MB=<1-4096>` | The texture heaps' free-space reserve near the card memory target in MB, in place of a sixteenth of the budget. |

## Ray-traced sun shadows floor

No setting may break the shadows (owner, 2026-12-06), whatever `settings.ini`, the F10 menu or the launcher ask:
ray-traced sun shadows run at Medium at least (the title's own value is Low, which gives blocky tiles). Since 1.2.3's
shadow fixes, soft shadows High and lamp shadows Low draw clean and are not limited. Left at "default", soft shadows
and the ray-tracing structures run at Low (the title's own: High) and lamp shadows at the title's own Low: the
fastest setup that still looked right in the tests (N12-sb-lo).

## Memory and the submit path (1.2)

- `LARP_PLACED_PADDING=0`: keep the unused padding words of the title's placed texture views (before 1.2).
  By default they are cleared, so views that differ only there share one shape; otherwise the 4M shape
  numbers ran out after 15-30 minutes and every later view became a table entry (memory grew, frames and
  audio stalled).
- `LARP_DRIVER_CACHE_TRIM=0`: leave NVIDIA's driver shader cache views in the working set (by default they
  are taken out at start and at each minute for the whole session). `LARP_DRIVER_CACHE_PRESSURE_MB=<MB>`
  (default `0`, off since 1.2.2; 1.2 used 3072): under that much available RAM the views are taken out again
  at each look.
- `LARP_KEPT_SWEEP=1` (off; 1.2.4): once a second, view-heap slots the title never wrote again after it released
  their buffer let go of it, so the card gets that memory back (larpcity/larp PR #905 by Lakanya, via
  TrinityForever15's larp-rdna2). Only constant and buffer slots; it cost about 3.5 fps on an RX 6650 XT there.
- `LARP_LIST_KEEP_KB=<KiB>` (default 64): what each host list's containers keep across a reset (256 before 1.2).
- `LARP_MEMORY_LINE=1`: the "memory, last minute" line (off by default since 1.2.2; on in 1.2) (process memory by kind, the layer's own heap and its
  blocks of 16 MB and more, the views' table and shapes).
- `LARP_SUBMIT_TIMES=1`: per-frame lines of where the title's submit thread spends its time (measuring only).
- `LARP_COPY_SCATTER=1|2` (off): the fed heap's small copies are sent as compute dispatches instead of
  thousands of `CopyBufferRegion` calls (`1` turns the copy queue into a compute queue, `2` adds its own compute
  queue); `LARP_COPY_SCATTER_MAX=<bytes>` keeps larger pieces on the copy engine. Measured: about half the
  copy CPU on the submit thread (3 -> 1.5 ms a frame), but the card waits about 1 ms longer, so frames are
  not faster yet.
- `LARP_SUBMIT_SPLIT=<N>` (off): the title's lists of one submission go to the card N at a time (measured:
  0.3-0.6 ms less card idle, a few more long frames).
- `LARP_SEND_AS_PREPARED=1|report` (off): as `LARP_SUBMIT_SPLIT`, but cut only where the earlier groups are
  closed against the later ones (no later step writes what an earlier list reads, or reads what it writes), in
  up to `LARP_SEND_AS_PREPARED_PARTS` groups (2-8, default 3) by weight; `report` plans and times the cuts
  without changing anything. A line every 5 s; its `must be zero` counters must stay 0. Takes the place of
  `LARP_SUBMIT_SPLIT` when on.
- `LARP_SCOPED_COPY_BARRIER=1` (off): the waits before and after buffer copies on the card name the buffer
  stages (shading, copy, index input, indirect arguments, UAV clears, ray tracing) instead of everything, so
  render target and depth work is not drained. Texture copies keep the full wait.
- `LARP_BARRIER_DEDUP=1` (off): repeated global barriers of one title barrier call recorded once.
- `LARP_DENORMALS=flush` (off): title threads and the XMA decoder run with denormal floats flushed to zero
  (MXCSR FTZ and DAZ), as on the console.

## Memory watch (1.2.4)

A failsafe for slow leaks, on by default. A thread wakes once a minute and reads the card's memory against the
system's budget (DXGI), the process's private bytes and working set, the PC's commit, and the layer's own counts by
pool. Nothing is added to the frame: the trim goes through the budget the layer already reads once a frame, and the
notice is an overlay panel behind the flag the present already reads.

- Every 10 minutes a "memory watch:" info line: the card's use and budget, RAM, the slope over the last 30 minutes in
  MB/min and the three categories that grew most. At exit, and in every crash report (`crashes.log`), one summary line.
- A warning when the card's use or the private bytes grow faster than the limit over a whole 30-minute window after
  the first 10 minutes, or when one category grows by more than 1 GB in 30 minutes.
- At or over the trim percentage of the card's budget, the layer holds its budget at the use until it is 5 points under:
  kept mip textures are dropped, empty texture heaps past two go back to the driver, no new heap or card copy is made
  past it. At most one trim per 30 s, logged.
- Still over 95% at the look after a trim, or the commit over 92% of its limit: "Memory running low - save and restart
  soon" at the top of the screen for 15 s, at most once per 10 minutes, logged.

| Switch | What it does |
|---|---|
| `LARP_MEM_WATCH=0` | Turns the memory watch off (lines, warnings, trim, notice). |
| `LARP_MEM_WATCH_WARN_MB_MIN=<MB>` | The warning's slope, MB a minute over 30 minutes (default 20: about 3x what 1.2.3 grows in an hour's bench on a 16 GB card). |
| `LARP_MEM_TRIM_PCT=<0-100>` | The trim's percentage of the card's budget (default 90); `0`: never trim. |

## Threads and memory (GIMZZY ports, 1.2.3)

From GIMZZY's larp fork v3.0.0 (GPL-3.0-or-later). The thread set (`LARP_RECORD_SIDE` with its `priority` part,
`LARP_PRIORITY_BOOST=keep`, `LARP_DENORMALS=flush`) is on by default since 1.2.3: in two 5-minute pans each
(PERF-GC-threads, -threads2 against PERF-GC-base, -base2) frames over 50 ms fell from 20.6 and 15.5 a minute to 0.4
and 2.6, the worst frame from 222 and 131 ms to 51 and 56 ms, at the same picture. `=0` turns each off. The rest is
off unless set.

- `LARP_RECORD_SIDE=report|verify|1` (default `1`, `0` off): the title's render, recording and submit threads sorted from its job pools
  (`report`/`verify` only count and say). `1` with `LARP_RECORD_SIDE_PARTS=priority,reserve` (default `priority` only):
  `priority` holds the render and recording threads at the job pools' priority (highest); `reserve` binds them to
  the top `LARP_RECORD_SIDE_RESERVE` (10-12, default 10) fast processors and the pools to the rest
  (`LARP_RECORD_SIDE_POOLS=wide`: pools 0 and 1 on the slow cores too). `reserve` needs a hybrid CPU (or one with
  cores under different caches) and `LARP_CORES=fast`; on a CPU whose cores are all alike it binds nothing.
  `LARP_RECORD_SIDE_CYCLE=<s>` (testing) cycles the arms; `LARP_RECORD_SIDE_BOOST=cycle` adds a wake-boost arm.
- `LARP_PRIORITY_BOOST=keep|report|0` (default `keep`): the title turns Windows' wake-up priority boost off for the
  whole process at its start; `keep` leaves it on.
- `LARP_DENORMALS=flush|keep` (default `flush`): title threads start with denormal floats flushed to zero (FTZ/DAZ), as the console runs
  them. GIMZZY found the title's audio otherwise decays into denormals and the mixer's CPU time grows over a long
  session until the sound crackles (after 20-30 minutes).
- `LARP_BULK_CORES=1|after_warm|report`: on a hybrid CPU, the pipeline makers, the blob writer and the
  DirectStorage workers run on the E-cores (`after_warm`: once the menu's pipeline warm is over). Nothing on CPUs
  without E-cores.
- `LARP_FIRST_DRAW=verify` (or `1`): a pipeline the game creates in play is made at once and kept, so its first
  draw finds it made instead of being skipped while it is made. Measured with a warm cache (PERF-GC-firstdraw): no
  draws were skipped either way, and the kept pipelines cost about 3.7 GB more process memory. For cold caches only.
- `LARP_WC_KEEP=1`: the title's write-combined heap keeps a freed allocation's pages committed (up to
  `LARP_WC_KEEP_MB`, 64) so the next allocation there needs no `VirtualAlloc`.
- `LARP_HEAPL_KEEP=1`: the title's small-block heap ("heap L") keeps its empty 64 KiB pages mapped instead of
  unmapping them every frame (about 1,800 maps and unmaps a second); the title's release runs only at
  `LARP_HEAPL_KEEP_REGIONS` (256) listed regions or `LARP_HEAPL_KEEP_MB` (64) of empty pages. Measured on
  larp-dilih (PERF-GC-memory): no effect yet. The title's free list of heap-L pages was empty at every frame, so the
  title's own fallback (a map that finds no free page runs the release) did the release instead of the once-a-frame
  call. Leave it off.
- `LARP_MEMORY_SAVER=on|auto`: idle copies in the PC's memory are let go after 5 s instead of 10 (`auto`: with
  32 GB of RAM or less).
- `LARP_AUDIO_DEVICE_MS=<ms>` (at most 200): a shared-mode WASAPI stream the game asks with a shorter buffer is
  asked this long (fewer crackles when a frame runs late; adds up to that much latency). In a test run the hook went
  in but the game's stream was never seen asking a shorter shared-mode buffer, so nothing changed.
- `LARP_NVPROFILE=report|0`: the NVIDIA driver profile step at start only reads and says what it would write
  (`report`), or is skipped (`0`). Unset or `1`: as before.

## DelusionFix 1.6.0 ports (1.2.4)

From DelusionFix v1.6.0 by DelusionalWizard (GPL-3.0), which carries them from CNF's larp source of 2026-12-07.
All off by default; each is read once.

| Switch | What it does |
|---|---|
| `LARP_BYPASS_GAME_TAA=1` | The title's TAA setting, left at "default", is written as off while DLSS or FSR answers in place of the title's own upscaler. A TAA value chosen in `settings.ini`, F10 or the launcher stays. For an A/B of the card's time; check the picture (edges, shimmer) too. |
| `LARP_EVEN_PACING=1` | The title's blocking wait for a frame to begin ends one frame interval (the title's own, e.g. 33.3 ms at a 30 fps cap) after the last frame began, instead of at once after a late frame (which caught up in a burst of short frames). A sleep that overshoots by under 2 ms keeps the cadence; a missed start begins a new one. Only matters where the frame rate reaches the title's cap. From VIda-LARP (Zelbrad), via larp-frontier. |
| `LARP_KEPT_MAX_MB=<MB>\|auto` | A cap on the bytes of the streamed mip textures the layer keeps after the title let them go (found again, they are not decoded again), checked once a frame with the trim to the card's budget; the oldest go first. `auto`: a 24th of the card's memory target, within 128-512 MB (DelusionFix's default; 512 MB on a 16 GB card). Unset: no cap, only the budget's trim (as before). `LARP_KEPT_MIPS_MB` (CNF's name) is read when it is unset. |

## Profiling (DILIH port)

`LARP_CPU_SAMPLE=250` (looks a second; off by default) samples every thread
of the process for `LARP_CPU_SAMPLE_SECONDS` (60) from second
`LARP_CPU_SAMPLE_FROM` (120) on, and writes `cpu-sample\cpu-sample-<time>.txt`
in `LARP_CACHE_DIR` (or `LARP_CPU_SAMPLE_OUT=<file>`); the log's
"LARP_CPU_SAMPLE: written to" line names it. `cargo xtask cpu-report <file or
run folder>` makes it a report: functions of every thread together, then by
thread group (larp's threads by name, the title's by where they began), and
the time by larp subsystem (`larp_gpu::host` and so on). larp's functions
are named from its `.pdb` (`--exe` for a copy of the build); the title's code
is listed by image and offset only, and nothing of it is read. The doc of
`crates/larp-gpu/src/cpusample.rs` has the details and the file's format.

## Pipelines the host card refuses

A driver can refuse a translated program's pipeline (`E_INVALIDARG`) that
another card's takes: the log's "host pipeline: refused" line. Seen on a
player's NVIDIA laptop GPU for three 1024-thread compute programs
(`CS_CalcRasterClassificationListCounts` `eae3498e6553afa8`,
`CS_CalcRTClassificationListCounts` `67353810417f6c19`,
`CS_WriteRTClassificationResults` `4e9b58cc637d9272`), which an RTX 5080
takes; minutes later the laptop's device hung.

- At the start the log's "host GPU" line names the card, its driver
  version (NVIDIA's as its tools show it) and whether it has the device
  features the translations use; a card without one of them also gets an
  error line naming it.
- A refused compute pipeline is made once more from the program's
  conservative translation: the same code without its `WaveSize` pin where
  every wave of the card has that size anyway (NVIDIA: 32). The log says it
  loudly, with the program's name, whether that one is taken or not.
- A dispatch of a program still without a pipeline is dropped. From the
  first such drop on, every indirect draw and dispatch has its records
  bounded on the card before they are read (a pass of ours per execution),
  so arguments or counts that program would have written cannot run the card
  until the display driver resets.
- `LARP_D3D12_DRED` (device-removed data: breadcrumbs and page faults in the
  removal report, at some cost): `1` on, `0` off; unset, it is on for the one
  start after a run whose device was removed without it (the mark is
  `dred-next-start` in the pipeline cache folder).
- `LARP_REFUSE_PIPELINES=<hash>[:all],...` (a test switch): the listed
  compute programs' pipelines are taken as refused, without asking the
  driver; `:all` refuses the conservative retry too.
- `larp translate --conservative` translates as the retry does
  (`LARP_HOST_MIN_WAVE=32 LARP_HOST_MAX_WAVE=32` for an NVIDIA card).

## Shadow tile balance cap

`LARP_TILE_ALLOC_PATCH=1` (off; 32-lane cards): a console compute program's two tile-list allocations
(`buffer_atomic_add` at offsets 0 and 32 of one buffer) are rewritten so each lane takes its own slot, as
the 64-lane console wave did in one step.

`LARP_TILE_BALANCE_CAP=1` stops `CS_ShadowTileBalanceRTCost`'s loops after
1,024 rounds instead of 4,096 (Darner's default; cafe measured 0.88 ms less a
frame on an RTX 2080 Ti). Off by default: with it, run LA2 showed the sun
shadow in 16 x 16 tile staircases that grew over the run (shorts, railings).

## Older cards (GeForce GTX 10)

At the start the log's `host GPU` line has the card's features and a warning follows for each
one it lacks. A GTX 1080 Ti (Pascal) lacks mesh shaders
(every mesh draw is dropped: most of the world is not drawn yet), ray tracing tier 1.1 (ray
tracing is off), barycentrics and a pixel program's stencil reference output (programs that
need them are not run), GPU upload heaps and DLSS (FSR upscales instead, also where DLSS was
asked for). Not tested on such a card. `LARP_PRETEND_GPU=pascal` hides those features of a
newer card, and holds its memory budget to 10,496 MB, to try the same paths on it.

## Tester package

`scripts\package-testers.ps1` makes the package for testers in CNF's release
layout (`bin\larp.exe` and its runtime, `configure.cmd`, `series-x.cmd`,
`series-s.cmd`, `options.ini`), with the launcher, `README.txt`
(`package\README.txt`: what is new compared to CNF's larp, how to start;
keep its "What is new" list current), `BUILD.txt` (commit, date, what is in
it), `SOURCE-OFFER.txt` (GPL-3.0 section 6(b): the package holds no source),
`LICENSE`, `CREDITS.md` and `licenses\` (`package\licenses`: the runtime's
official licence texts; `SOURCES.txt` names where each came from). It writes
a folder and its `.zip` outside the repository (default
`%USERPROFILE%\larp-packages`) and uploads nothing.

```powershell
$env:LARP_SHADERS_DIR = 'C:/path/to/larp-shaders'
.\scripts\package-testers.ps1 -Branch larp-dilih [-Commit <rev>]
```

- The build is a clean checkout of that commit in `-BuildDir` (default
  `C:\build\larp-dilih`, outside the user profile), removed at the end
  (`-KeepBuild` leaves it). The script stops if `larp.exe` or the launcher
  holds a path of this PC's user. The package's own files come from the
  script's checkout, so any commit can be packaged.
- `-Shaders include` (default, the owner's decision of 2026-12-05) packs the
  compiled replacement shaders built from `LARP_SHADERS_DIR`; `exclude`
  leaves `bin\shader-replace` empty (larp stops at its start without the
  folder) and the translator's output runs for those programs.
- `-Runtime` (default `%USERPROFILE%\larp-play\bin`, read only) gives the
  Agility SDK runtime (`D3D12\`, the version `agility.rs` names), `dlss\`
  and `fsr\`; `-VcRedist` the Visual C++ runtime (default: the installed
  Visual Studio's newest x64 redistributable). When either changes version,
  fetch the matching licence into `package\licenses` and update `SOURCES.txt`.
- `SOURCE-OFFER.txt` names no person (the owner's decision): it asks for
  the source in the channel or server the package came from. `-Contact`
  replaces that sentence.

Position fetch stays off and its preview runtime (`D3D12-sm610`,
`shader-replace-610`) is never packaged; neither are game files, saves,
caches or logs. The script checks every file against an allowlist before it
zips.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
