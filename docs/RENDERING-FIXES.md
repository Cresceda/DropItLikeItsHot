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

## Second update and live-run status

The user confirmed closing the last run manually: it was not evidence of a new
crash. That run reached the world and submitted GPU work, but no captured world
frame demonstrated visible 3D. Loading screens and subtitles are not 3D proof.

The next update adds multi-wave console flow, lane-mask numeric joins,
root-signature binding invalidation, raw scalar descriptor reads, multi-term
and phi-joined address tracking, immediate comparison sampler separation and
optimized-clear handling. Newly translated DXIL is validated before it reaches
the driver if the Windows validator is available; invalid modules are refused
with their diagnostics. No separate XCL runtime is bundled or updated.

The first follow-up CI, [run 45459776626](https://github.com/FulGerNet/macca-cl/actions/runs/45459776626),
passed. This supersedes the failing 45413159784 run linked in the report.

Validation for the second update: release build succeeded; shader library
198 passed, zero failed, one ignored. Focused GPU checks: two root-signature
tests and one optimized-clear/cache test passed. The comparison sampler test
uses R32F, which supports comparison filtering; the upstream RGBA32F fixture
was not a valid comparison-filter target. Root SRV fixtures supply the size
user data required by MACCA's bounded-access implementation.

The second CI, [run 45463150798](https://github.com/FulGerNet/macca-cl/actions/runs/45463150798),
passed. Its live run entered the world, remained running until manually stopped
for the next update, and still displayed black. It is not a successful 3D result.
The log continued to show over a thousand queued pipelines, plus unsupported
scalar descriptor reads, a mesh lane-mask read, direct barycentric reads and a
byte/half LDS store. Misaligned buffer views also remain unsupported.

The follow-up fixes first-use queue fairness and records requested pipelines
before waiting, so setup passes that miss their first frame can be preloaded
on a later run. #308 extends whole-wave simulation. Focused checks passed:
three whole-wave section tests, five wave simulation tests, four pipeline queue
tests, including repeated-request fairness. The release build succeeded.


## Scene shader and descriptor update

The last pre-update world log (`render4`) executed 1,752 draws/frame but
dropped 3,314 direct and 2,846 indirect operations, with 1,379 pipelines
being made. It still refused pixel `98bd9f9ae5f9c7e3` (direct barycentrics),
compute `e535cfd7baac93b8` (byte/half LDS stores), and scalar descriptor reads.
These identify concrete gaps before the scene can be claimed visible.

This update removes direct barycentric and byte/half LDS refusal paths,
supports mixed flat/interpolated rows, and extends descriptor-data reads and
uniform-loop lane masks. Initial command-list pipelines now bind immediately.
Resolved host descriptor heap identities prevent stale bindings after title
pointer reuse. Completed command lists can return dynamic descriptor slots
under pressure; running lists retain their slots, and a reclaimed list cannot
execute again until reset. Original upstream patches and adaptation scopes
are listed in UPSTREAM.md.

Focused verification: 35 passed, zero failed. This comprises seven barycentric
checks, one mixed-interpolation DXIL check, eight LDS checks, initial-pipeline
and heap-identity regressions, ten lane-mask checks, two heap-reclamation
checks, one lazy mask check, three descriptor lease checks and one raw scalar
descriptor check. The draw test checked 292 triangle pixels for each of the
perspective and linear cases on both RTX 3060 and WARP. Byte/half LDS tests
ran on hardware. WARP explicitly skipped unsupported 32-lane mask cases.
The broader workspace suite was not rerun for this update.

Online reports were checked against primary evidence in
[NVIDIA issue #71](https://github.com/Marvisak/VIctory/issues/71) and
[AMD/Linux issue #752](https://github.com/Marvisak/VIctory/issues/752).
They describe mesh work reaching the GPU while the scene can remain dark;
neither alone proves the models render in this fork. The reports motivated
the descriptor pressure and compute-path fixes. #1405's shader-written view
copy/state stack remains deferred: it overlaps the fork's raw aliases,
resource retirement and host uploads and needs a separate integration.
Mesh lane-mask reads and other unsupported descriptor/address patterns can
still drop world draws. No new full-title capture is claimed by these tests.

## fxceless follow-up

The selected stable fxceless rendering implementation now replaces the earlier GPU/shader stack. See [FXCELESS-INTEGRATION.md](FXCELESS-INTEGRATION.md) for the exact base, PR review, retained guards and current validation. Historical counts above refer to previous implementations.
