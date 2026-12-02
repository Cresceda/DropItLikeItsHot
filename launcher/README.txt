DILIH launcher
==============

A window for everything set before the title starts, then it starts the title. Ported from
readmet3xt-lab/foxhound's launcher (GPL-3.0). No game files are included: bring your own copy.

Build and start
---------------
1. cargo build --release -p victory
2. powershell -ExecutionPolicy Bypass -File .\scripts\build-launcher.ps1
3. Start target\release\DILIH-Launcher.exe (Windows may warn about an unknown publisher: it is not
   signed; "More info" > "Run anyway").
4. First start: choose the folder that holds your copy of the title. It is asked once; a desktop
   shortcut "DILIH" is made.

-Package on the build script makes target\dilih-windows-x64 (and a .zip) with the launcher,
victory.exe, scripts\scarlet-fps.ps1, this file and the licence.

What it does
------------
- Base switches: the repository launcher's own (scripts\scarlet-fps.ps1 -PrintEnv), so it starts the
  title with the same settings as that script and the test harness. The choices below go on top;
  "Further switches" (one NAME=value a line) override everything.
- Shaders prepared automatically: before the start, behind a loading screen, the title's shaders are
  translated whenever this build of victory.exe, the game folder or the switches changed (a few
  minutes, once), and the pipelines earlier runs asked for are compiled (seconds; minutes after an
  update of DILIH or of the graphics driver; "Skip" starts at once). Without this the first scenes
  run slowly with objects missing while their pipelines compile.
- Ray tracing: Auto by default (native DXR on a card with DirectX Raytracing 1.1 or later, else off),
  off (a lighting stand-in, the lightest), the title's own (its ray casting as written for the
  console: a software walk on the card, slow), or native DXR (the card's ray-tracing hardware, about 4-5x less
  card time for global light and reflections). With native DXR the rows below it choose per element (global
  light, reflections, sun shadows, irradiance shadows); each row's text says what it is and what it costs.
- Resolution: 1080p class (Series S profile), 1440p (Series X profile with a native 2560x1440 output),
  4K (Series X profile's stock output).
- DLSS (NVIDIA RTX): Off, DLAA, Quality, Balanced, Performance. Needs NVIDIA's Streamline SDK, which
  its licence does not let us ship: download streamline-sdk-v2.14.16.zip from
  https://github.com/NVIDIA-RTX/Streamline/releases, unpack it, and choose the folder in the launcher
  ("Streamline folder"; the one holding sl.interposer.dll, or a folder above it).
- Frame Generation: DLSS Frame Generation (RTX 40 or later, needs DLSS), AMD FSR 3 frame generation
  (needs AMD's FidelityFX DLLs in a "fidelityfx" folder beside victory.exe), or set up for the Lossless
  Scaling app you start yourself.
- Texture loading (Auto: full detail from 12 GB of card memory), Water, Dark areas, Frame rate (the
  title's own 30, 40 or 60), Profile (separate saves), Process priority, Layer build, Log.
- "Recommended settings" checks the card, monitor, RAM and processor and proposes values (rules from
  foxhound's one test PC, not measurements on yours).
- First start and new hardware: the recommendations are set by themselves, but only for settings nobody
  chose. A value a package's Apply-<card>-Settings.cmd wrote into launcher.ini, one picked in the lists, or
  one an older launcher kept stays (auto_values in launcher.ini lists what the launcher set itself). A file
  written while the launcher is open is kept too: the launcher puts only its own changes over it.
- Under the settings a notice says what may hurt on this PC: RTX On's known drops to a few fps (with an
  RTX Off button), RAM, page file or system drive short. It never blocks Play. To check it without
  changing the PC: DILIH_TEST_RAM_GB, DILIH_TEST_FREE_RAM_GB, DILIH_TEST_PAGEFILE_GB, DILIH_TEST_SYSTEM_FREE_GB.

Left out from foxhound's launcher because DILIH's layer does not read them: the Display mode, the
VRAM limit, keyboard and mouse Controls, and the Windows 10 Direct3D 12 runtime download. F1 while
playing opens the settings menu only with a layer that reports the key (not DILIH's yet).

Settings: %LOCALAPPDATA%\dilih\launcher.ini. Logs: %LOCALAPPDATA%\dilih\logs.
