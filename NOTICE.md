# Attribution and provenance

MACCA CL is a fork of [Marvisak/VIctory](https://github.com/Marvisak/VIctory),
based on commit `ffe310eb2098e52169f4c44db5ffdabf43a72622`.
The original Git history, copyright notices and GPL-3.0-or-later LICENSE are
preserved. Internal `victory-*` crate names retain their upstream identity.

Project Americas contributes bounded memory/snapshot handling, pipeline
worker prioritisation, texture scratch reuse, shader structure fixes,
allocation tracing and the MACCA storage/profile policy. MACCA also includes
the separately attributed Victory patches listed in docs/UPSTREAM.md; their
original author headers are retained in docs/patches/.

No XCL source is copied or linked into these executables. The MACCA pipeline
cache staging correction was implemented independently on the Victory code.

The project logo was supplied by the repository owner for MACCA CL branding.
No ownership of third-party game trademarks is asserted. Game data is not
included. The BCPack constant table exception and its separate provenance
remain documented in docs/asset-policy.md.

The bundled binaries correspond to the supplied runtime and launcher source.
Their SHA-256 hashes are in bin/windows-x64/SHA256SUMS.txt.
Packaging and launcher preparation: Codex, GPT-6 (exact model variant not
exposed by the session instructions).

Rendering and supporting runtime code also incorporates fxceless/victory-gta6
at 578d459, with PR #1 by ZazaJr24. Original authors and history are retained;
see docs/FXCELESS-INTEGRATION.md for scope and MACCA adaptations.
