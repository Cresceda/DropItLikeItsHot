# Rendering investigation, 2026-11-24

The title can advance its dialogue and subtitles while the scene remains black.
The earlier local run ran out of Windows commit: DirectStorage returned
`0x800705aa`, host buffer allocation returned `0x8007000e`, then Rust aborted
on a 3,132,620-byte allocation. The following changes address separate causes;
they are not a claim that complete world rendering or gameplay works.

## Graphics changes

- Create host textures on first use, and retire replaced resources after the
  running submission finishes. Retirement requires `Send` and checks completion
  while holding the retirement lock.
- Translate gradient-clamped sampling and explicit-level gathers, and correctly
  form gradients for implicit samples in compute shaders. Preserve the local
  constant-offset sampling and host upload paths.
- Translate for the host's wave range. On NVIDIA, eligible console wave64
  compute programs run as two 32-lane waves, including the one-wave LDS and
  console control-flow cases covered by the upstream regression tests.
- Use a runtime stride table and matching raw aliases for buffers whose
  structure stride is selected at runtime. Raw heap handles retain non-uniform
  indexing. Preserve checked buffer view bounds and variable descriptor capacity.
- On capped heaps, reserve 4,096 raw aliases rather than 65,536. Together with
  65,536 transient table slots, this keeps title descriptor 917,140 visible on
  the 1,000,000-slot NVIDIA heap. Larger heaps retain the upstream alias capacity.
- Refresh the full addressable root SRV extent rather than the first MiB;
  keep CBVs limited to 64 KiB and shader accesses bounded to the supplied size.
- Widen unsupported packed 16-bit render targets consistently across resources,
  views, pipeline formats and upload/readback conversion.
- Translate 64-bit image atomics with their required shader feature flags.

## CI fix

The first published CI job failed four `ds_swizzle` tests at pipeline creation.
The Windows runner exposes the Microsoft software renderer, which does not
provide the required 32-lane wave operations. The tests now query that capability
before running; a pipeline failure on supported hardware still fails the test.
Hardware enumeration also excludes the Microsoft Basic Render Driver. CI uses
`--nocapture` so unsupported paths are reported explicitly.

## Diagnostic run

`--profile hardware-diagnostic` keeps scripted input and capture settings, uses
the hardware GPU and enables device removal reporting. The normal balanced
profile continues to clear those debugging settings. For example:

```powershell
$env:VICTORY_CAPTURE = 'D:\Diagnostics\frames' # create this directory first
$env:VICTORY_CAPTURE_FRAMES = '4000,4050,4100,4150'
.\bin\windows-x64\macca-cl.exe --profile hardware-diagnostic run 'D:\Games\title.exe' --execute
```

## Validation before publication

- Release build with diagnostics succeeded.
- Shader suite: 173 passed, two failed and one ignored on the initial integration.
  Both failures came from forcing numeric selects into console flow even when
  their result was unused. After fixing that interaction, the focused `select`
  run passed all ten tests, including both regressions.
- GPU library suite: 78 passed, zero failed, one ignored. This includes runtime
  stride/raw-view execution, packed-format conversion and root SRV extent tests.
- Unsupported WARP wave tests and optional console-compiler comparisons are
  explicit skips, not GPU coverage.

Live-run observations and final CI results are recorded separately when available.
The remaining unsupported shader forms and title/GPU failures still need live
validation. No title files, captures or title-derived caches are shipped here.
