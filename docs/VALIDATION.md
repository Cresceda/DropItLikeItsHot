# Validation

## Runtime snapshot — 2026-11-24

Windows x64, Rust 1.98.1/MSVC, Intel i7-9700K, NVIDIA GeForce RTX 3060,
driver 32.0.15.9597. Diagnostics enabled.

```
cargo test --offline --locked --workspace --features victory/diagnostics -- --test-threads=4 --nocapture
381 passed; 0 failed; 6 ignored
```

Optional console/PC compiler tests and unsupported WARP pipeline paths skip.
These paths and ignored benchmarks/reference-file tests are not coverage.
The new cache publication tests fail with the original shared staging file
implementation and pass with the correction. An intermediate run failed the
existing exact frame-tick timing assertion during concurrent release
compilation; a complete repeat passed without changing the test.

`doctor`, PE inspection and non-executing import binding completed with exit
code 0. The executable and four title DLLs bound with zero missing imports.
No game files, paths or game-derived outputs are distributed with this report.

## Publication preparation

The dedicated launcher is compiled from launcher/Launcher.cs using the x64
.NET Framework C# compiler. scripts/test-launcher.cmd checks argument quoting
(including spaces and accented characters), fixed runtime selection, invalid
paths, missing runtime, game working directory, output redirection and the
single-path/two-button layout. No game is started by this test.

The two bundled executables have SHA-256 hashes verified by
scripts/verify-bundle.ps1. The project logo is the original owner-supplied PNG.
The static asset-policy check allows only these named binary exceptions and
the inherited BCPack table exception; other game/binary data stays excluded.

## Limits

No --execute, gameplay completion, world-rendering or FPS validation was
performed for this fork. A successful binding is not a gameplay result.
Cross-vendor hardware coverage and full PR review remain incomplete.

AI assistance: Codex, GPT-6; exact model variant not exposed in the session.
