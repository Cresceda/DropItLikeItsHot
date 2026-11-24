# Upstream provenance

MACCA CL preserves the Git history of Marvisak/VIctory through
`ffe310eb2098e52169f4c44db5ffdabf43a72622` (GPL-3.0-or-later).

The original README is kept in [UPSTREAM-README.md](UPSTREAM-README.md).
Project Americas local fixes and MACCA policy are applied on top of this base.

## Selected Victory pull requests

| PR | Original author(s) | Integration | Archived patch SHA-256 |
|---|---|---|---|
| [#635](https://github.com/Marvisak/VIctory/pull/635) | claude-GTA6 | adapted-tested | `668217f9e134290646b02f2b907749f6eb7df560a9e207ea36078deaf7f59c53` |
| [#616](https://github.com/Marvisak/VIctory/pull/616) | Arshad Mohammed | integrated-tested | `9453e906816192e55e1fbc5d8c35267382df8f330bd034cc493e21f37174e261` |
| [#422](https://github.com/Marvisak/VIctory/pull/422) | Luiz Neves | integrated-tested | `59fd43124c82586ca6507664c1c0243d1a6555f235f79191334946c2b5ba3453` |
| [#447](https://github.com/Marvisak/VIctory/pull/447) | Duff | integrated-tested | `bfdc8b3bc8d3a3bb944b8432d498d721c4579f7afebe7abbde9843eef7101729` |
| [#655](https://github.com/Marvisak/VIctory/pull/655) | Halfect | integrated-tested | `96c9e88f5a303c576c77b0f545b671cf2182d83725514a3888364880e144c663` |
| [#251](https://github.com/Marvisak/VIctory/pull/251) | Travis Curtsinger | adapted-tested | `248e0f738b8862054588b9824ca75468fc50a74e9b81bd432b5c2a2277c2141c` |
| [#633](https://github.com/Marvisak/VIctory/pull/633) | JFIREonFIRE | integrated-tested | `a8afb540d7dcc8ca90150177994599a2b3e8f2067a56d498e6b405bdd1de0411` |
| [#651](https://github.com/Marvisak/VIctory/pull/651) | Peter Bonanni | adapted-tested | `fd0e4c5334c3286e2f800c8dc2924b1631550dd52c6bfbea77bfaeefa577bed5` |
| [#352](https://github.com/Marvisak/VIctory/pull/352) | Rhuan Chaves | integrated-tested | `7209b02b27e1407dc51a3879247b1206db1c63f59e4352ca5a6ef41b76d55a02` |
| [#605](https://github.com/Marvisak/VIctory/pull/605) | upipibi | integrated-tested | `8d88e4817e68d96deba8b7bd5f85cfab60fb3d2f5a772b1fd2919101a3cdf300` |
| [#606](https://github.com/Marvisak/VIctory/pull/606) | upipibi | adapted-tested | `505e4ce9fc9611171c4eab1f6a0efe23537c1a2d7304570d82d985116f4961c2` |
| [#517](https://github.com/Marvisak/VIctory/pull/517) | Dathinel | adapted-tested | `6fa673a217b1c723e0122e6f148bbd39227a5ab317cb2ef97050d32d09fd3a49` |

The original patches retain author headers and commit IDs. Some are adapted
to preserve local buffer bounds, variable heap capacity, combined shader
tests and the renamed CLI. Integration does not claim complete title support.

## Review scope

The November 24 local inventory covered 1,576 PRs updated since November 17:
612 Victory and 964 XCL. 204 diffs were archived locally and 17 Victory PRs
were individually reviewed across two updates; twelve were integrated.
HTTP 429 prevented full recent-PR code review. Inventory is not a correctness verdict.

XCL is not part of this repository or its binaries. Earlier local experiments updated a separate runtime to 930e8b4;
that runtime is outside the MACCA deliverable and is no longer being updated here. The MACCA cache staging fix was written independently
against the Victory implementation; no XCL source was copied or linked.

## Local changes

The fork retains allocation tracing, bounded snapshot/shader memory, texture
scratch reuse and pipeline worker prioritisation. The launcher and MACCA
policy add isolated storage and single-runtime startup. Original licences
and source notices are retained; see ../NOTICE.md.

## Rendering follow-up, November 24

Original patch headers and commit IDs are preserved in docs/patches.
The following are adapted on top of the existing fork:

| PR | Authors from original headers | Scope | Patch SHA-256 |
|---|---|---|---|
| [#89](https://github.com/Marvisak/VIctory/pull/89) | Henrique Bueno | packed targets, all transfer paths | 281f1e386bab086d0f55020c8054d5019af156a7dfa9bfaadbb9de48caaef96c |
| [#136](https://github.com/Marvisak/VIctory/pull/136) | Dom | image-lowering hunks only | e17d91d1f31afa0119bc7a2518e43943214275a97ab1ed096b531bfa8baa93c2 |
| [#180](https://github.com/Marvisak/VIctory/pull/180) | permadiego | twin descriptor loads and compute gradients; retain metadata fallback | 33fdc4fc83ea91dd33eed5218319b289d122fa5a371045a06612ebf6a9094859 |
| [#294](https://github.com/Marvisak/VIctory/pull/294) | wrothgaril | full root SRV refresh only; root UAV support is not included | 014d7d6ae44aefb41d0c2cfea23d61627fe408db500229030b807b2024c3daa3 |
| [#431](https://github.com/Marvisak/VIctory/pull/431) | AntoninMichelq, Claude | lazy textures and submission retirement; add Send and lock checks | 9f5d04b668dac7a447df15476369099186edf62f9a189da9b8f6e235949ebb0c |
| [#439](https://github.com/Marvisak/VIctory/pull/439) | r4., Peter Bonanni, ifBars, swarm, Noname0202 | wave stack including #223, #233 and #320; retain structured resource tracking | d2a2386e94303a9ea494d28028070721aa027254cbaaea8569bf323ce5704f3e |
| [#539](https://github.com/Marvisak/VIctory/pull/539) | Saitken91 | 64-bit image atomics and handle/flag corrections | 29217a8106247dd67fdb6063115803f7fa06d3962a8ba5acbd9c39d0a724672a |
| [#585](https://github.com/Marvisak/VIctory/pull/585) | FibbS6 | mask operands and metadata-backed descriptor dimensions; adapt select retry | 6aa20fec4bdf5da0694e544e957ce3672c29807ad30e3004f846d380f089b36e |
| [#650](https://github.com/Marvisak/VIctory/pull/650) | wrothgaril | bounded root buffer accesses; retain full SRV extent | 08205bc350af0bb84f2e65a91faba47cfce59ae81fa98bb67ffe0a2924eee09b |
| [#704](https://github.com/Marvisak/VIctory/pull/704) | Nikita Romanovich, r4., Swarm | runtime strides and raw aliases including #193; retain per-lane handles and capped heap layout | 257f8cdd3c462fdaa0065780db1970182518ac80fbc0354903367cdafcf231b5 |

See [RENDERING-FIXES.md](RENDERING-FIXES.md) for local adaptations, tests and limitations.

## Second rendering update

| PR | Original authors | Adapted scope | Archived patch SHA-256 |
|---|---|---|---|
| [#1433](https://github.com/Marvisak/VIctory/pull/1433) | "r4.", Noname0202, Shashanksaraswat123939, timorjay | multi-wave console flow and counted barriers, delta over #439 | `c184b300d049346c6aaab20e45d537ef4a527a136ea64344d12fc17390441b03` |
| [#1407](https://github.com/Marvisak/VIctory/pull/1407) | marquezini | numeric lane masks and joins outside EXEC; preserve console flow tracking | `45460e33e9168450e0513a99fc0c216f071cb58803ee2729adb33264a9007127` |
| [#1448](https://github.com/Marvisak/VIctory/pull/1448) | Luiz Otavio Mello de Campos | invalidate graphics/compute bindings on root signature changes | `9b9e7385bcf3d05a614aa8089417cb03e79994222203eeb65c7e961f310255f5` |
| [#1422](https://github.com/Marvisak/VIctory/pull/1422) | ESAT | ignore optimized clear values on non-targets; do not cache failed lazy host textures | `8eea4aac7b797a487b0dde1916f0709c017c5b800d0543fde48c14335bd8a107` |
| [#1493](https://github.com/Marvisak/VIctory/pull/1493) | piyonchu | separate plain and comparison immediate samplers; R32F comparison fixture | `cfac24bdc072aeb9fe5df4f88e276785bb92bde964112161edda7f9fa0a56764` |
| [#1480](https://github.com/Marvisak/VIctory/pull/1480) | Tex | whole-word a16 address prefixes; reconciled with existing #136 image fixes | `a61afb9c46e4f1e4b92f0c8fdfa616afe98798cb255fbd782af2b796b77f406a` |
| [#1409](https://github.com/Marvisak/VIctory/pull/1409) | icdmkg2 | heap-loaded scalar buffer descriptors read raw; device-removal reason and shader hashes; retain quad gradients | `0545387cb84aa68c431f9b7e5fa00b642dca7774fded83bed05c5fedb64f4652` |
| [#437](https://github.com/Marvisak/VIctory/pull/437) | bodnjenie14 | byte-offset raw scalar loads only, retaining root bounds and heap-origin detection | `baf32d02b1cd0638b4b93141db829c668137dabc996c4f56021d2b0e5b6ca58d` |
| [#645](https://github.com/Marvisak/VIctory/pull/645) | nathanbzrr | multi-term and phi-joined addresses, dominance-safe offsets; retain per-lane resource tracking | `5f989cb9e1e8d55a14e23f17fb16a6d8abce7584746ba03247189f4e36785783` |

XCL was reviewed through [c160d86](https://github.com/xcl-dev/xcl/commit/c160d86ef2efe3a07e4dfb473e4fa72eafb413c0),
including [#1426](https://github.com/xcl-dev/xcl/pull/1426), direct RDNA2-to-DXIL.
MACCA already emits DXIL directly. No XCL source is copied or linked: XCL is
GPL-2.0-only, whereas this repository is GPL-3.0-or-later. The runtime guard
validating newly translated DXIL before host compilation is an independent
adaptation of the driver-failure lesson from that review. The existing
executable fingerprint already prevents reusing translations across builds.
XCL's separate translator, SSA optimization and CFG reconstruction are not
included. #1405 was reviewed but not integrated; its buffer-state/aligned-copy
stack needs further reconciliation with MACCA's runtime raw aliases.

## Pipeline scheduling follow-up

Adapted [VIctory #308](https://github.com/Marvisak/VIctory/pull/308), by Claude,
including its original headers in `docs/patches/victory-308.patch`
(SHA-256 `4bcef0098847a340122dac6514032a217d9616b71ccf9d92dca71b5789867ff8`). This follows
lane writes and scalar steps in whole-wave sections, while preserving the
multi-wave and per-lane lowering integrated above.

MACCA's queue now keeps FIFO order within first-use work. A repeated draw can
promote speculative work once, but cannot repeatedly move an already urgent
pipeline in front of older urgent work. A first request is remembered for early
compilation even if that frame's wait budget expires before it completes.


## Scene shader and descriptor follow-up

The original patches below retain their author and commit headers. #1451
provides mixed flat/interpolated input rows and copied/zero barycentrics;
#442 adds direct barycentric reads, adapted to share #1451's input registry
and MACCA's target-aware emitter. #632 adds byte/half LDS access. #1446 binds
the initial list pipeline; #1444 compares resolved host heap identities.
#688 reclaims completed lists' descriptor leases under pressure, retaining
the resubmission guard and lease name compatibility. #1420 contributes only
its final commit over the previously integrated #1407: uniform-loop mask
joins. #1423 adds lazy bitwise non-active masks, retaining MACCA's existing
console-flow and outside-lane branches. #1412 contributes structure analysis
and its regression test; its duplicate VALU test harness is not imported.
#383 contributes only scalar-load descriptor-data classification and raw SRV
sizing; its LDS/image stack is not imported over the selected #632/#136 code.
Test helpers retain the existing thread-count and host-wave capability paths.

| PR | Archived patch SHA-256 |
|---|---|
| [#1451](https://github.com/Marvisak/VIctory/pull/1451) | `bee06c58c5e9fb86ae4fbe785c28dd83f23b46814118e94a85e410a2847260be` |
| [#442](https://github.com/Marvisak/VIctory/pull/442) | `991bf04a907b3f2ba38dc493e10a95fac108704bc68ab3983c579263deeaf58d` |
| [#632](https://github.com/Marvisak/VIctory/pull/632) | `bdede5e4b2e5ad34f0ec32f26c8c9d0f16124d4a7fd6db1a101c44c402ef9f93` |
| [#1446](https://github.com/Marvisak/VIctory/pull/1446) | `493b1b300079d4c0245f25fd461109f64682fc38f988002c7e4934ec120918f5` |
| [#1444](https://github.com/Marvisak/VIctory/pull/1444) | `49f0b3f87a9ba0f1b8381bd0c7da36fc65e5b5b4cf6a142d75c0732d2099fa40` |
| [#688](https://github.com/Marvisak/VIctory/pull/688) | `713f0ab36feaf2fc826f51775fd9e06b755351be80580d886573ec749ffe7fe1` |
| [#1420](https://github.com/Marvisak/VIctory/pull/1420) | `1fc5ed5942095699450f94ce3e0ed271cf9a8058bdc6f2687596619266d4d7a7` |
| [#1423](https://github.com/Marvisak/VIctory/pull/1423) | `894493262c40c86a169013dd8209e19f59bb963ce7116f29be101753903877a8` |
| [#1412](https://github.com/Marvisak/VIctory/pull/1412) | `7a8cf2ec8aaea88c77f7d0eff4747527d862d294555ec7114b4eeea004ef69dd` |
| [#383](https://github.com/Marvisak/VIctory/pull/383) | `20859225a4292a141d0cae410d35f21c2e2b3945ddeff5e88609edcfde186915` |

## fxceless rendering stack

The selected source base and PR review are documented in [FXCELESS-INTEGRATION.md](FXCELESS-INTEGRATION.md). The full rendering stack supersedes the earlier overlapping raw-alias and wave implementations; MACCA guards and policy are retained as described there.
