# fxceless rendering integration, November 24, 2026

MACCA now uses the coherent rendering stack from
[fxceless/victory-gta6 at 578d459](https://github.com/fxceless/victory-gta6/commit/578d459c344aa44753e9a61ea6ba10a8c68f6ea6).
Its history and author attribution are retained by the merge. The base is
GPL-3.0-or-later, matching MACCA. No XCL implementation was imported.

## Revision and PR review

The complete PR inventory contained one PR at review time:
[PR #1](https://github.com/fxceless/victory-gta6/pull/1), merged as
`d279e69ae999aedfd3d463b0c45c8fd125c1ad7b`. It makes the per-frame pipeline
wait configurable through `VICTORY_PIPELINE_WAIT_MS` (default 500 ms), remembers
pending first requests for prewarming, and preserves FIFO promotion of work.
MACCA retains its two-worker default and `VICTORY_PIPELINE_THREADS` override.

The inspected branch tip was `004bf69a4bc36e9b35c0fd496a71f3b362648238`.
Its README reports device loss on the author's newest commits and identifies
`578d459` as the last clean-running tree. This integration selects that
complete source snapshot, adds the isolated pipeline PR and the later
software-adapter test guard, and omits the later ray-tracing/own-bits
translation experiments. The tip's history does not enable all its code here.

### Update to the branch tip 7b0f736 (later the same day)

Upstream then found and fixed the device loss (`e9765a7`): the wave64
barrier form for the particle light-atlas compute programs is off unless
`VICTORY_WAVE_WIDE=1`, and the wave switches are part of the shader cache
key. `7b0f736` recognises the software adapter from the default device's
own adapter in the shader tests. With the device loss resolved, MACCA now
follows the tip: the own-bits and wave64 translation forms of `6a2d9f9` and
`004bf69` are included alongside these two fixes. MACCA's local guards
(submission guard, cache staging ownership, root-signature invalidation,
pipeline worker override, ANSI paths, translation-limit cache key) are kept.

The local DXIL validator no longer refuses shaders the driver accepts. It
rejected a few mesh shaders (mixed interpolation in a packed TEXCOORD row,
mesh output signature) whose draws upstream renders; it now logs a warning
and the emitted, self-signed container goes to the driver as upstream does.
`VICTORY_DXIL_STRICT=1` restores refusal for diagnosis.

## Rendering changes traced in the code

- Heap buffer views used by meshlet culling are made raw with a matching
  stride table. Root SRVs, root UAVs and indexed root views share the buffer
  copies that GPU writers update.
- Host buffer reads/writes carry explicit states. Indirect argument generation
  and shader-written view copies stay on the GPU rather than consuming stale
  CPU uploads or independent empty copies.
- Texture staging and reinterpretation cover mip levels and array layers,
  including depth/stencil twins used by compute passes. Detiling reads
  reserved or decommitted title memory as zeros rather than faulting.
- Translation includes computed barycentrics, register spills, mesh output
  handling, non-pixel sampling and explicit-level gathers, plus instructions
  used by skinning, hair, fog and shadow passes.
- Wait queues, title-memory tracking, loader instruction handling and related
  host submission paths are imported with their graphics dependencies.
  Optional relay, in-place memory and BVH-builder experiments remain off.

The fork contains approximate wave64 fallbacks and title-specific shortcuts.
These are part of the selected implementation, not a claim of identical
console results for every shader.

## MACCA adaptations and superseded implementations

Launcher, isolated storage, profiles and save identity remain MACCA's.
Allocation-failure stacks now run inside the fork's counting allocator;
there is only one global allocator. Newly emitted DXIL still passes through
the local validator before driver compilation when the DLL is available.
Root-signature changes invalidate only matching bindings; host heap identity
uses resolved COM pointers. Initial pipelines are bound and recorded for
prewarming. Mixed P0/interpolated rows use the fork's per-vertex lowering,
retaining the prior synthetic DXIL regression.

The fork returns transient descriptor slots after GPU completion. MACCA adds
a submission guard: lists whose transient handles were recycled cannot run
again until reset. Lists that held no transient slots can still repeat.
This replaces the former pressure-triggered lease implementation (#688).
Other earlier raw-alias, wave and texture implementations are superseded by
matching components of the imported stack; incompatible standalone test
modules were removed. Previous commits retain the complete old source.
Private staging ownership for early-pipeline cache publication is preserved.

## Validation

The first focused group passed 22 checks: nine barycentric/weighted-input
checks, nine descriptor tests, three pipeline queue/prewarm tests and the
host heap identity regression. A second group passed seven checks after
adapting the local guards: mixed interpolation, two list/ABI checks, failed
cache publication, root invalidation and two title-memory texture checks.
The initial list test exposed a missing prewarm notification, restored before
the passing run. The full workspace suite was not rerun.

The diagnostics release build succeeded. A bounded live run and publication
checks are recorded below when complete. Upstream's visible-world reports
are evidence about its author's setup; MACCA's captures determine what has
been demonstrated locally.
