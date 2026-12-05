# Credits

This branch (`larp-base`) is **larp** by CNF, imported on 2026-12-05 from the
source archive the owner provided (`src.zip`); updated the same day from a newer archive (SHA-256 `936c4c11afc04b820ba17ac63f12114678adad36cccf2d78339cf5ce776a193b`).
larp is GPL-3.0-or-later (`LICENSE`) and derives from VIctory (fxceless/victory-gta6, GPL-3.0).
Changes made at import: the `xtask` policy check and hook, `LARP_SHADERS_DIR` in `apps/larp/build.rs`, this file. Later changes are the commits on top.

Not in the repository: `shaders/replace/*.hlsl|.views|.interface|.hlsli` are larp's translations
of the title's own shader programs, which `docs/asset-policy.md` keeps out. The build reads
them from `LARP_SHADERS_DIR` (on the owner's PC: `C:/Users/parke/larp-shaders`).

Third-party code shipped by larp:
- D3D12 Memory Allocator (AMD, MIT): `crates/larp-gpu/d3d12ma/` (`LICENSE.txt`, `NOTICES.txt`).
- NVIDIA Image Scaling (NVIDIA, MIT): `crates/larp-gpu/src/nis/NIS_Scaler.h`.
- `xtask/` (asset-policy check, git hook) is ours, from DropItLikeItsHot.
- `package/configure.cmd`, `series-x.cmd`, `series-s.cmd`, `bin/configure.ps1`, `bin/launch.ps1` are CNF's, verbatim
  from larp's release package (the tester package, `scripts/package-testers.ps1`, ships them as larp's does).
- `launcher/` and `scripts/build-launcher.ps1` (the larp launcher) are ours, from DropItLikeItsHot's DILIH launcher
  (`launcher/Launcher.cs`, `scripts/build-launcher.ps1`): its theme, controls, options rows and `launcher.ini` taken
  over, its settings remade for larp's `LARP_*` variables.
- Ray-tracing position fetch (`LARP_RT_POSITION_FETCH`: `crates/larp-gpu/src/posfetch.rs`,
  `xtask posfetch610`) is ported from DropItLikeItsHot's prototype (branch `feat/rt-position-fetch`,
  commit 42d3b0ad9, `dilih-gpu` `hwrt/posfetch.rs`). The preview runtime and compiler it uses (Agility SDK
  1.722.0-preview, DXC 1.10.2605.37-preview, Microsoft) are fetched locally, not committed.
