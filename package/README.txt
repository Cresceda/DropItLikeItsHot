larp-dilih: CNF's larp (release build) for GTA VI, Xbox Series files, with DropItLikeItsHot's changes.
BUILD.txt says which commit this is. You need your own copy of the game; nothing of it is in here.

New here? Read HOW-TO-PLAY.txt first.

What is new compared to CNF's larp (larp-dilih 1.2.2; full list in CHANGELOG.md)
- Ray-traced sun shadows Medium at least (the game's own value is Low).
- Fixes: a GPU hang ("gun shop" crash), black flickering textures and trees, cascade shadow staircases,
  AMD / Intel fixes with an FSR fallback, safer behaviour on GeForce GTX 10 cards.
- Memory: the NVIDIA driver's shader cache no longer fills RAM.
- Shaders prepared before play (launcher button + automatic step), a pipeline cache, no compile freezes.
- DirectStorage: decoded data kept in a bounded disk cache across runs.
- The larp launcher: vignette off by default, CAS / luma sharpen / vibrance (off by default), low-end
  auto-scaling, keyboard and mouse (controls.ini), audio stutter fix.
Same in-game menus as CNF's larp (F9, F10), same folders, same scripts.

Start, with the launcher
1. larp-launcher.exe   asks once for the game's exe (game_scarlett_master.exe in the game's folder).
2. Set resolution (1440p by default), frame rate, upscaler, frame generation, texture detail; Play.
   Upscaler, its quality, sharpening, frame generation, frame rate and texture detail are the same
   settings as the game's F10 menu: a change in either shows in the other. The rest is under Advanced.
   Its settings: %LOCALAPPDATA%\larp-launcher\launcher.ini; its logs: %LOCALAPPDATA%\larp-launcher\logs.

Start, the way CNF's larp does (no launcher)
1. configure.cmd   once: asks for the game's folder (the one with game_scarlett_master.exe).
2. series-x.cmd    starts the game; it sees an Xbox Series X.
   series-s.cmd    the same, as an Xbox Series S. Either keeps the intro video with -Intro.
options.ini        the frame-rate cap and the game's budget for streamed textures; read at each launch.
These write logs\play.log.

In the game: F9 shows the performance panel (frame rate and time, memory); F10 the settings menu:
the upscaler (DLSS or FSR) with its mode and sharpening, frame generation and Reflex, kept for the next launch.

What runs write stays in this folder: cache\ (translated shaders, made during the first runs, so the first
loads are slow), data\ (the game's saves and settings), logs\. To report a problem send the log (the
launcher's newest log, or logs\play.log), BUILD.txt, your card and driver version, and what you saw.

To update: unpack the new package into a new folder and move data\ (and cache\, game-dir.txt) over.

Needs Windows 10/11 x64 and a current graphics driver; DLSS needs an NVIDIA RTX card. Resizable BAR on in
the BIOS is recommended.

Files and licences
- bin\larp.exe, larp-launcher.exe: GPL-3.0-or-later (LICENSE; CREDITS.md names the projects it comes from).
  The source is not in the package: SOURCE-OFFER.txt says how to get it.
  larp.exe contains D3D12 Memory Allocator (AMD, MIT) and NVIDIA Image Scaling (NVIDIA, MIT): licenses\d3d12ma, nis.
- bin\shader-replace\: compiled replacement shaders (when this package has them; BUILD.txt says).
- bin\D3D12\: Microsoft DirectX 12 Agility SDK runtime (licenses\D3D12).
- bin\dlss\: NVIDIA DLSS (licenses\dlss). bin\fsr\: AMD FidelityFX (licenses\fsr).
- bin\msvcp140.dll, vcruntime140*.dll: Microsoft Visual C++ runtime (licenses\vcruntime).
The Microsoft, NVIDIA and AMD files are not covered by the GPL: by using them you accept their own licence
terms, in licenses\ (licenses\SOURCES.txt says where each comes from).
