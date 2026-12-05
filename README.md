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

## Tester package

`scripts\package-testers.ps1` makes the package for testers in CNF's release
layout (`bin\larp.exe` and its runtime, `configure.cmd`, `series-x.cmd`,
`series-s.cmd`, `options.ini`), with the launcher, `README.txt`
(`package\README.txt`: what is new compared to CNF's larp, how to start;
keep its "What is new" list current), `BUILD.txt` (commit, date, what is in
it), `LICENSE`, `CREDITS.md` and `licenses\`. It writes a folder and its
`.zip` outside the repository (default `%USERPROFILE%\larp-packages`) and
uploads nothing.

```powershell
$env:LARP_SHADERS_DIR = 'C:/Users/parke/larp-shaders'
.\scripts\package-testers.ps1 -Shaders include -Licenses <folder>
```

- `-Shaders include|exclude` is required: the compiled replacement shaders
  are made from larp's translations of the game's own shaders, so whether
  they go out is decided at each package. `exclude` leaves
  `bin\shader-replace` empty (larp stops at its start without the folder)
  and the translator's output runs for those programs.
- `-Runtime` (default `%USERPROFILE%\larp-play\bin`, read only) gives the
  Agility SDK runtime (`D3D12\D3D12Core.dll`, the version `agility.rs`
  names), `dlss\`, `fsr\` and the Visual C++ runtime DLLs.
- `-Licenses <folder>` gives their licence texts in `D3D12`, `dlss`, `fsr`
  and `vcruntime`; `-WithoutLicenses` is for a dry run only (`BUILD.txt`
  then says the package is not for handing out).
- `-Exe <larp.exe>` packages a built program instead of building one.

Position fetch stays off and its preview runtime (`D3D12-sm610`,
`shader-replace-610`) is never packaged; neither are `d3d12SDKLayers.dll`,
game files, saves, caches or logs. The script checks every file against an
allowlist before it zips.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
