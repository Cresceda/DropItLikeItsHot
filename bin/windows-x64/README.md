# MACCA CL — Windows x64

Keep `MACCA CL.exe` and `macca-cl.exe` together. Open **MACCA CL.exe**, choose
your GTA 6 executable with **Sfoglia...**, then press **Avvia con MACCA CL**.

This is an experimental compatibility layer. World rendering and playable
gameplay are not established. No game files are included.

Saves, cache, launcher preferences and logs live in `%LOCALAPPDATA%\MACCA-CL`.
The launcher always uses the balanced hardware profile. Diagnostics remain
available through the CLI.

Windows 10/11 x64, an AVX2 CPU and a Direct3D 12 GPU are required. The tested
development machine uses an i7-9700K and RTX 3060; this is not a minimum-spec
or performance guarantee. Install the Windows SDK for shader validation tools.

Source and build instructions: https://github.com/FulGerNet/macca-cl

GPL-3.0-or-later; see LICENSE and NOTICE.md. Both executables are built from
the source in this repository. SHA256SUMS.txt records their hashes.
