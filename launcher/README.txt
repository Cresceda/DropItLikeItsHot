DILIH launcher
==============

A window for everything set before the title starts, then it starts the title. No game files are
included: bring your own copy.

Build and start
---------------
1. cargo build --release -p dilih
2. powershell -ExecutionPolicy Bypass -File .\scripts\build-launcher.ps1
3. Start target\release\DILIH-Launcher.exe (Windows may warn about an unknown publisher: it is not
   signed; "More info" > "Run anyway").
4. First start: choose the folder that holds your copy of the title. It is asked once; a desktop
   shortcut "DILIH" is made.

-Package on the build script makes target\dilih-windows-x64 (and a .zip) with the launcher,
dilih.exe, scripts\dilih.ps1, this file and the licence.
scripts\package-testers.ps1 makes a tester package (target\testers\DILIH-testers-<branch>-<commit>.zip):
the same plus README.md, CREDITS.md, TESTERS.md, BUILD.txt and a package.ini, which the launcher applies
once per package at its start (RTX On, Log full, no DILIH_LOW_VRAM left in Further switches).

What it does
------------
- Base switches: the repository launcher's own (scripts\dilih.ps1 -PrintEnv), so it starts the
  title with the same settings as that script and the test harness. The choices below go on top;
  "Further switches" (one NAME=value a line) override everything.
- Shaders prepared automatically: before the start, behind a loading screen, the title's shaders are
  translated whenever this build of dilih.exe, the game folder or the switches changed (a few
  minutes, once), and every pipeline the title created is compiled, those earlier runs drew with
  first and the slow ones first (seconds; up to an hour or more after an update of DILIH or of the
  graphics driver: the window shows an estimate of the time and disk first; "Skip" starts at once,
  and the next start goes on from where it stopped). DILIH_WARM_USED_ONLY=1 in Further switches:
  only those earlier runs drew with. "CPU: all / most / half / low" and "Pause" in that window
  leave the processor to other programs. Without this the first scenes run slowly with objects
  missing while their pipelines compile.
- Before a start (Checks.cs), in the notice under the settings: desktop RAM running under the speed
  its sticks are made for (turn on XMP or EXPO in the BIOS), the game's archives missing or damaged
  (only names and the first bytes of each .rpf are read; DILIH_ARCHIVE_CHECK=0 off), and a newer
  DILIH release on GitHub (nothing is downloaded; update_check=0 in launcher.ini or
  DILIH_UPDATE_CHECK=0 turns it off). A start that Windows' Smart App Control refuses, or a
  %LOCALAPPDATA%\dilih that cannot be written, is said plainly.
- Ray tracing: RTX On by default: native ray tracing (DILIH_RT_NATIVE=1, once called "RT v2"), the
  card's ray-tracing hardware tracing the title's rays against structures built from its real geometry.
  (Legacy DXR is no longer a choice: a "legacy" saved by an earlier launcher or package is RTX On.)
  On a card without DirectX Raytracing 1.1 RTX On is the title's own ray casting (a software walk on the
  card, slow). RTX Off: a lighting stand-in, the lightest.
- Resolution: 1440p, the default (Series X profile with a native 2560x1440 output), 1080p class (Series S
  profile; recommended under 10 GB of card memory), 1440p on the Series S profile (for now at the
  profile's own 1080p output: native 1440p there stops the title about 2 s in; a fix is under way), and
  the title's own output on the Series X profile (not recommended; never set by the recommendations).
- DLSS (NVIDIA RTX): Off, DLAA, Quality, Balanced, Performance. Needs NVIDIA's Streamline SDK, which
  its licence does not let us ship: download streamline-sdk-v2.14.16.zip from
  https://github.com/NVIDIA-RTX/Streamline/releases, unpack it, and choose the folder in the launcher
  ("Streamline folder"; the one holding sl.interposer.dll, or a folder above it).
- Frame Generation: DLSS Frame Generation (RTX 40 or later, needs DLSS), AMD FSR 3 frame generation
  (needs AMD's FidelityFX DLLs in a "fidelityfx" folder beside dilih.exe), or set up for the Lossless
  Scaling app you start yourself.
- Texture loading (Auto: full detail from 12 GB of card memory), Water, Dark areas, Frame rate (the
  title's own 30, 40 or 60), Profile (separate saves), Process priority, Layer build, Log.
- Picture and mouse (the button in the head of the settings): taste settings past the console's picture, in
  a window of their own, none set by the recommendations. Window: Fullscreen borderless by default
  (DILIH_DISPLAY=borderless: no caption or borders, over the whole screen, so a picture of the monitor's
  size is shown pixel for pixel, not scaled and composed by Windows every frame); "With a caption" is the
  other choice. The rest are off until chosen: Sharpening
  (DILIH_SHARPEN=cas:<strength>; on the Series X profile in front of the title's interface), Texture
  filtering (DILIH_ANISO: 8x, 16x, or 16x with tiling textures too), Texture detail (DILIH_LOD_BIAS),
  Shade (DILIH_AMBIENT_OCCLUSION, only with RTX Off) and Reflections (DILIH_RT_REFLECT_FILTER, only with
  RTX On; experimental). Each takes effect at the next start; README.md, "Picture options", says what
  each does and costs. Under them the mouse's camera (mouse look is always on): Mouse sensitivity, steps
  1 to 10 (DILIH_MOUSE_LOOK = 0.03, 0.04, 0.05, 0.06, 0.075, 0.09, 0.11, 0.13, 0.16, 0.2; 5, 0.075, is the
  default), and Invert mouse Y (DILIH_MOUSE_INVERT_Y=1). F1 > CONTROLS in the game changes both at once.
- "Recommended settings" checks the card, monitor, RAM and processor and proposes values (rules from
  one test PC, not measurements on yours).
- First start and new hardware: the recommendations are set by themselves, but only for settings nobody
  chose. A value a package's Apply-<card>-Settings.cmd wrote into launcher.ini, one picked in the lists, or
  one an older launcher kept stays (auto_values in launcher.ini lists what the launcher set itself). A file
  written while the launcher is open is kept too: the launcher puts only its own changes over it.
- Under the settings a notice says what may hurt on this PC: RTX On's known drops to a few fps (with an
  RTX Off button), RAM, page file or system drive short. It never blocks Play. To check it without
  changing the PC: DILIH_TEST_RAM_GB, DILIH_TEST_FREE_RAM_GB, DILIH_TEST_PAGEFILE_GB, DILIH_TEST_SYSTEM_FREE_GB.
- Small and old cards: on a card of 6 GB or less (under 7 GB) the notice and the recommendations say that
  ray tracing has no room (RTX Off stays the default there, and a tester package's "RTX On" is not put in
  place), and that the layer's low-VRAM profile runs in its minimal tier. On a default graphics card
  without mesh shaders (GTX 10 series, GTX 16 series on old drivers, RX 5000, Vega) they say that the
  world is drawn through the layer's mesh fallback (MESH_FALLBACK=0 in "Further switches" turns it off;
  =1 tries it on any card).
- Cards without ray-tracing hardware or DLSS: RTX Off is the default where the card has no DirectX
  Raytracing 1.1 or only the driver's emulation of it (a GeForce GTX); RTX On there is the title's own
  ray casting. DLSS is offered on NVIDIA RTX cards only. PRETEND_GPU=pascal in "Further switches" takes
  this PC's card for a GeForce GTX 1080 Ti (the launcher's defaults and the layer's ways for such a card).

Left out because DILIH's layer does not read them: the Display mode, the
VRAM limit, keyboard and mouse Controls, and the Windows 10 Direct3D 12 runtime download.

In the game: F1 (or View and Menu held a second on a pad) opens DILIH's own settings menu over the
picture: ray tracing, DLSS, ray reconstruction, frame generation, sharpening, detail distance, an FPS
overlay, the low-VRAM profile, motion blur, mouse sensitivity and inverted mouse Y (CONTROLS), an INFO
page and TOOLS (logs and cache folders, a report bundle zipped onto the Desktop for bug reports). Each
change is written into launcher.ini, so this window shows it when the game has ended; sharpening, the
overlay and the mouse change at once, the rest at the next start (README.md, "F1 menu").

Settings: %LOCALAPPDATA%\dilih\launcher.ini. Logs: %LOCALAPPDATA%\dilih\logs.
