# larp

A modified version of [VIctory](https://github.com/Marvisak/VIctory), a
compatibility layer that runs an Xbox Series title natively on Windows from
files the user supplies.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's
developer or publisher.

## Credits

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors is the base of everything here. Licensed GPL-3.0-or-later; so
  is this fork.
- **[XCL](https://github.com/ivall/xcl)** by ivall and its contributors
  (GPL-2.0-only) was used as a reference for how the same title behaves under
  another layer. Fixes inspired by it were written anew in VIctory's code.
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

## Launcher

`scripts\build-launcher.ps1` builds `target\launcher\larp-launcher.exe` (the
.NET Framework compiler every Windows 10/11 has). Put it beside `larp.exe`, or
in the folder above a `bin` folder holding it. It asks for the game's exe once,
and starts `larp.exe run "<exe>" --console <console> --execute -- -skipToIIS`
with its settings as `LARP_*` variables: resolution, frame rate, upscaler and
its quality, sharpening, frame generation, texture detail, the cache, data
and Streamline folders and the mouse and keyboard bindings. A setting left at
"As set in the game" is not set, so the F10 menu's choice applies. It
moves the game's window onto the chosen display and makes it borderless
there (Alt+Enter). Settings: `%LOCALAPPDATA%\larp-launcher\launcher.ini`;
logs (larp's output): `%LOCALAPPDATA%\larp-launcher\logs`.

## Older cards (GeForce GTX 10)

At the start the log has one line of the card's features (`host card: the features the layer
asks about`) and a warning for each one it lacks. A GTX 1080 Ti (Pascal) lacks mesh shaders
(every mesh draw is dropped: most of the world is not drawn yet), ray tracing tier 1.1 (ray
tracing is off), barycentrics and a pixel program's stencil reference output (programs that
need them are not run), GPU upload heaps and DLSS (FSR upscales instead, also where DLSS was
asked for). Not tested on such a card. `LARP_PRETEND_GPU=pascal` hides those features of a
newer card, and holds its memory budget to 10,496 MB, to try the same paths on it.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
