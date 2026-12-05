# Replacement shaders

HLSL of our own for title programs, used in place of the translator's code for that program
(`DILIH_SHADER_REPLACE`). The mechanism and these rules are larp's (GPL-3.0-or-later, by CNF: its
`shaders/replace/README.md` and `crates/larp-gpu/src/shader_replace.rs`), ported to DILIH's interface;
the files here that came from larp say so in their first lines and mark each change with `DILIH:`.

Each `<hash>.<stage>.hlsl` compiles to `shader-replace/<hash>.<stage>.dxil` beside `dilih.exe` (the
build does it: `apps/dilih/build.rs`, dxc from `DILIH_PC_DXC` or the newest Windows SDK, `-HV 2021 -O3
-Qstrip_reflect`, validated so the container carries its digest; a file that fails fails the build).
`.views` and `.interface` files beside a source are copied beside its container.

- `DILIH_SHADER_REPLACE=<folder>` names the folder; `=0` turns replacements off. Unset: `shader-replace`
  beside `dilih.exe` when it exists. No folder: nothing changes.
- `<hash>`: the program's 16 lower-case hex digits as the log prints them (`hash=` in "shader translated").
- `<stage>`: `compute`, `pixel`, `vertex` or `mesh` (profiles `cs_6_6`, `ps_6_6`, `vs_6_6`, `ms_6_6`; entry
  `main`).

## The one rule: you replace the code, not the interface

The translation of the program still runs, and the host builds its root signature, fills its user data
and binds its views from **the translation's** binding interface. A replacement may bind any part of that
interface and nothing else; one that binds more is refused at the program's first use and the
translation runs:

```
shader replacement refused: it binds raw SRV t253 space1, which the host does not declare for this program
(it declares: user data b0 space0 12 dwords [...]; root CBVs b space1 []; raw SRVs t space1 [252]; ...)
```

No root signature in the HLSL: a container with an `RTS0` part is refused. Each program replaced says
`shader replaced` once, with its file, size, digest and the interface.

**The binding check cannot see what a register means.** larp's interface and DILIH's use the same
registers for other things (larp's `t252` is its lists of view slots, DILIH's the strides and placed
words; larp's `t253` its view shifts, DILIH's `u253` the fault notes; larp's user-data kind `0x104` its
group base, DILIH's a root address). A larp file compiled as it is binds a register DILIH declares with
another meaning: never put one here without rebinding it as below.

## DILIH's interface (`crates/dilih-shader/src/emit/shader.rs`)

- **User data** `b0 space0`: root constants, `N` dwords (`cbuffer UserData : register(b0, space0) { uint4
  ud[N / 4]; }`). Dword `i` is the console's user-data dword `i`; the dwords the host computes
  (`RootType::Other`, `USER_*` in `shader.rs`) follow the program's own, in the order the translation
  asked for them: read the `shader replaced` / `refused` line for this program before using one.
- **A table's descriptors**: the table's dword holds its byte offset in the view heap; the descriptor at
  byte `b` of the table is `ResourceDescriptorHeap[(ud + b) >> 5]` (a sampler table's,
  `SamplerDescriptorHeap[(ud + b) >> 4]`). Clamp a slot to the null slot, `min(slot, 999999)`: replacements
  are written for a heap of 1,000,000 views (every NVIDIA card) and are refused on a host whose heap is
  another size.
- **What a slot holds** follows the console program's used-resource list: a constant view (`Cbv`) is a
  constant buffer view, read as `ConstantBuffer<...>` (rows of 16 bytes); a buffer view read by dwords is a
  raw view (`ByteAddressBuffer` / `RWByteAddressBuffer`); typed and texture views as the title made them.
- **Placed buffers** (`DILIH_PLACED_OFFSET=1`, the start command's): a raw shader-resource view of a
  table may be a view of the buffer's whole host copy; the title's view begins at the slot's placed word,
  dword `2^21 + 2 * slot` of the strides buffer `t252 space1` (`SLOT_TABLE_STRIDES`, `PLACED_WORDS_AT`),
  which every raw read through it adds to its byte offset (the next word is the view's bytes, which the
  translation bounds reads by). Without the switch the buffer ends before those words and the read gives 0.
- **Root views** `b/t/u<root parameter> space1`, raw SRVs and UAVs only.
- **Immediate samplers** `s<n> space0`, `n` as the translation numbers them.
- **Ray queries**: a lifted query's top level is `t<230 + k> space1` (`SLOT_HW_TLAS_FIRST`), only with native
  ray tracing (`DILIH_RT_NATIVE=1`; otherwise a replacement that traces is refused).

## Ray tracing: `<hash>.<stage>.views`

For a program whose translation does not lift its walk: one line per structure view the replacement
traces, `<k> <root parameter> <dword>` (`#` begins a comment): `t<230 + k>` is bound to the host top level
of the title's structure view whose descriptor begins at that dword of that descriptor table, as the
translation of a lifted query binds it (`RayQueries::tlas_srvs`). A view the translation declares itself
must be declared at the same place. larp's `positions` and `heap` words are refused (DILIH's host keeps no
pool of positions and shows no structures in heap slots); a declaration that does not parse takes its
container out with it.

## A program that does not translate: `<hash>.<stage>.interface`

Used only when the translator refuses the program. The interface is made from the console layout (user
data per `Constants` and `Table` parameter at `user_data + d`, root descriptors as root views by their used
kind, `t252` when a table holds views) and the file's lines:

```
user 7 wide-groups                             # USER_WIDE_GROUPS_X at user-data dword 7 (larp's `group-base` is refused)
strides                                        # t255, with the heap's buffer views made ready
sampler 0 00000000 00c00000 18500000 00000000  # s0 from the console's four words (hex); `compare` after them
```

## What is here

| File | Pass | From |
|---|---|---|
| `191ecaed66eea3b1.compute.hlsl` | `CS_ShadowRenderTiledCascades` | larp, rebound |
| `7c649c422f6208e4.pixel.hlsl` | `PS_Composite` (the final full-screen pass) | larp, rebound |

The other 83 of larp's replacements were not brought over (they are written to larp's interface, most
trace through larp's own structures); `DILIH_SHADER_REPLACE`'s commit lists each with why.
