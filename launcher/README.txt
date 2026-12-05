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
4. First start, three steps: the folder that holds your copy of the title; what this PC can do (card,
   ray-tracing hardware, NVIDIA's DLSS files, RAM, monitor); a starting point. A desktop shortcut "DILIH"
   is made.

-Package on the build script makes target\dilih-windows-x64 (and a .zip) with the launcher,
dilih.exe, scripts\dilih.ps1, this file and the licence.
scripts\package-testers.ps1 makes a tester package (target\testers\DILIH-testers-<branch>-<commit>.zip):
the same plus README.md, CREDITS.md, TESTERS.md, BUILD.txt and a package.ini, which the launcher applies
once per package at its start (ray tracing on, Log full, no DILIH_LOW_VRAM left in Extra switches).

The window
----------
- Home: "This start uses" (the starting point's name, then picture and window, console version, ray
  tracing, DLSS, textures and frame generation as the start will run them: DLSS without NVIDIA's files says
  "off"), this PC's card and the game folder; under it "Problem:" lines in orange (what is wrong with these
  settings on this PC: ray tracing on a small card, with a "Turn ray tracing off" button, RAM, page file or
  system drive short, frame generation without what it needs) and "Note:" lines (worth knowing). Orange is
  only ever a problem; Play and the marks of a change are blue. Nothing blocks Play.
- Change settings: the three starting points. Recommended (ray tracing on, Series X version), Lighter (the
  same on the Series S version: cards under 12 GB), Ray tracing off (no ray-tracing hardware, or under
  10 GB). Each: a 1440p picture, borderless, DLSS Quality with Ray Reconstruction on an RTX card, frame
  generation off, the textures left alone. This PC's is marked.
- Advanced: every list, in cards (Picture, Smoothness, Mouse and profile, Folders, For testing), each marked
  "default" or "changed" against this PC's default, the help card beside them, "This PC's defaults..."
  (asks first) and "Extra switches" (one NAME=value a line; they override the lists).
- DILIH-Launcher.exe --selftest <file> (no window; scripts\build-launcher.ps1 runs it): the starting points,
  the lists' defaults and the home page's words against those rules; exit code 1 and the file's lines when
  one is broken. --shots <folder>: pictures of the windows, with DILIH_LAUNCHER_DIR naming another settings
  folder so the player's launcher.ini is not touched.

What it does
------------
- Base switches: the repository launcher's own (scripts\dilih.ps1 -PrintEnv), so it starts the
  title with the same settings as that script and the test harness. The choices below go on top;
  "Extra switches" (one NAME=value a line) override everything.
- Shaders prepared automatically: before the start, behind a loading screen, the title's shaders are
  translated whenever this build of dilih.exe, the game folder or the switches changed (a few
  minutes, once), and every pipeline the title created is compiled, those earlier runs drew with
  first and the slow ones first (seconds; up to an hour or more after an update of DILIH or of the
  graphics driver: the window shows an estimate of the time and disk first; "Skip" starts at once,
  and the next start goes on from where it stopped). DILIH_WARM_USED_ONLY=1 in Extra switches:
  only those earlier runs drew with. "CPU: all / most / half / low" and "Pause" in that window
  leave the processor to other programs. Without this the first scenes run slowly with objects
  missing while their pipelines compile.
- Before a start (Checks.cs), in the notice under the settings: desktop RAM running under the speed
  its sticks are made for (turn on XMP or EXPO in the BIOS), the game's archives missing or damaged
  (only names and the first bytes of each .rpf are read; DILIH_ARCHIVE_CHECK=0 off), and a newer
  DILIH release on GitHub (nothing is downloaded; update_check=0 in launcher.ini or
  DILIH_UPDATE_CHECK=0 turns it off). A start that Windows' Smart App Control refuses, or a
  %LOCALAPPDATA%\dilih that cannot be written, is said plainly.
- Ray tracing: on by default where the card has the hardware and 10 GB or more: native ray tracing (DILIH_RT_NATIVE=1, once called "RT v2"), the
  card's ray-tracing hardware tracing the title's rays against structures built from its real geometry.
  (Legacy DXR is no longer a choice: a "legacy" saved by an earlier launcher or package is ray tracing on.)
  On a card without DirectX Raytracing 1.1 ray tracing on is the title's own ray casting (a software walk on the
  card, slow). ray tracing off: a lighting stand-in, the lightest.
- Console version (Advanced, Picture): Xbox Series X at 1440p, the default (a native 2560x1440 output);
  Xbox Series S at 1440p (the Series S profile's lighter settings, the same 2560x1440 output:
  DILIH_NATIVE_1440P=1 on both; the default under 12 GB of card memory); Xbox Series S at its own 1080p
  output (the lightest); and the title's own output size on Series X (not recommended; never a default,
  never set by a starting point or by "This PC's defaults").
- DLSS (NVIDIA RTX): Off, DLAA, Quality (the default), Balanced, Performance, with Ray Reconstruction on
  by default where ray tracing is on and its two files are there. Needs NVIDIA's Streamline SDK, which
  its licence does not let us ship: download streamline-sdk-v2.14.16.zip from
  https://github.com/NVIDIA-RTX/Streamline/releases, unpack it, and choose the folder in the launcher
  ("Set up" at the first start, or "NVIDIA DLSS files" under Advanced, Folders; the one holding
  sl.interposer.dll, or a folder above it).
- Frame generation (Advanced, Smoothness; off by default: it makes motion look smoother, it does not make
  the game run faster): DLSS Frame Generation (RTX 40 or later, needs DLSS), AMD FSR 3 frame generation
  (needs AMD's FidelityFX DLLs in a "fidelityfx" folder beside dilih.exe), or set up for the Lossless
  Scaling app you start yourself.
- Texture loading (Auto: full detail from 12 GB of card memory, one level down under it, and the home page
  says which), Water, Light without RT, Frame rate (the title's own 30, 40 or 60), Profile (separate saves),
  Process priority, Build, Log.
- Picture and mouse (cards of the Advanced page): taste settings past the console's picture, none set by
  the recommendations. Window: borderless by default
  (DILIH_DISPLAY=borderless: no caption or borders, over the whole screen, so a picture of the monitor's
  size is shown pixel for pixel, not scaled and composed by Windows every frame); "Windowed (with a caption)" is the
  other choice. The rest are off until chosen: Sharpening
  (DILIH_SHARPEN=cas:<strength>; on the Series X profile in front of the title's interface), Texture
  filtering (DILIH_ANISO: 8x, 16x, or 16x with tiling textures too), Texture sharpness (DILIH_LOD_BIAS),
  Shade (DILIH_AMBIENT_OCCLUSION, only with ray tracing off) and Reflections (DILIH_RT_REFLECT_FILTER, only with
  ray tracing on; experimental). Each takes effect at the next start; README.md, "Picture options", says what
  each does and costs. Under them the mouse's camera (mouse look is always on): Mouse sensitivity, steps
  1 to 10 (DILIH_MOUSE_LOOK = 0.03, 0.04, 0.05, 0.06, 0.075, 0.09, 0.11, 0.13, 0.16, 0.2; 5, 0.075, is the
  default), and Invert mouse Y (DILIH_MOUSE_INVERT_Y=1). F1 > CONTROLS in the game changes both at once.
- "This PC's defaults..." (Advanced) checks the card, monitor, RAM and processor and proposes values: this
  PC's starting point and the rest of the lists (rules from a few test PCs, not measurements on yours).
- First start and new hardware: the recommendations are set by themselves, but only for settings nobody
  chose. A value a package's Apply-<card>-Settings.cmd wrote into launcher.ini, one picked in the lists, or
  one an older launcher kept stays (auto_values in launcher.ini lists what the launcher set itself). A file
  written while the launcher is open is kept too: the launcher puts only its own changes over it.
- The home page's "Problem:" and "Note:" lines say what may hurt on this PC: ray tracing's known drops to a
  few fps (with a "Turn ray tracing off" button), RAM, page file or system drive short. They never block Play. To check it without
  changing the PC: DILIH_TEST_RAM_GB, DILIH_TEST_FREE_RAM_GB, DILIH_TEST_PAGEFILE_GB, DILIH_TEST_SYSTEM_FREE_GB.
- Small and old cards: on a card of 6 GB or less (under 7 GB) the notice and the recommendations say that
  ray tracing has no room (ray tracing off stays the default there, and a tester package's "ray tracing on" is not put in
  place), and that the layer's low-VRAM profile runs in its minimal tier. On a default graphics card
  without mesh shaders (GTX 10 series, GTX 16 series on old drivers, RX 5000, Vega) they say that the
  world is drawn through the layer's mesh fallback (MESH_FALLBACK=0 in "Extra switches" turns it off;
  =1 tries it on any card).
- Cards without ray-tracing hardware or DLSS: ray tracing off is the default where the card has no DirectX
  Raytracing 1.1 or only the driver's emulation of it (a GeForce GTX); ray tracing on there is the title's own
  ray casting. DLSS is offered on NVIDIA RTX cards only. PRETEND_GPU=pascal in "Extra switches" takes
  this PC's card for a GeForce GTX 1080 Ti (the launcher's defaults and the layer's ways for such a card).

Left out because DILIH's layer does not read them: the Display mode, the
VRAM limit, keyboard and mouse Controls, and the Windows 10 Direct3D 12 runtime download.

In the game: F1 (or View and Menu held a second on a pad) opens DILIH's own menu over the picture:
STATUS (what is on, how it runs now, a problem if there is one, this PC), PICTURE (ray tracing, DLSS, Ray
Reconstruction, sharpening, texture filtering and sharpness, motion blur, window), SMOOTHNESS (the stats on
the screen, frame generation, detail distance, the card memory profile), CONTROLS (mouse sensitivity,
inverted mouse Y) and TOOLS (logs and cache folders, a report bundle zipped onto the Desktop for bug
reports). F3 steps the stats on the screen through compact, full and hidden. Each change is written into
launcher.ini, so this window shows it when the game has ended; sharpening, the stats and the mouse change
at once, the rest at the next start (README.md, "F1 menu").

Settings: %LOCALAPPDATA%\dilih\launcher.ini. Logs: %LOCALAPPDATA%\dilih\logs.
