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

XCL is not part of this repository or its binaries. Its separate local runtime
was updated to 930e8b4. The MACCA cache staging fix was written independently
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
