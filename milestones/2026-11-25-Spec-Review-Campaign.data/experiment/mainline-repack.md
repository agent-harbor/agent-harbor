<!-- cspell:disable -->

# Mainline re-pack of the first-wave bundles

Date: 2026-11-26. Decision D3 (open): the operator's checkouts are NOT updated, switched or modified. The first-wave bundles were packed from working checkouts that are on feature branches, detached, dirty or far behind (`bundle-inventory.md`). This run packs the same 75 clusters (3 tier A, 72 tier B) from the MAINLINE REF of each repository instead, with the new `--snapshot-rev` mode of `tools/gen_bundles.py`: each listed file is read with `git ls-tree` / `git cat-file` (read-only), materialised in a temporary tree, packed by `ah bundle` from that tree, and a provenance header is prepended to every packed file and to MANIFEST.md.

## Result

- Clusters re-packed: 75 (tier A: all three shapes `packed` + `files` + `zip`; tier B: `packed`). Output: `<scratchpad>/m2/bundles-mainline/<cluster>/`.
- Estimated tokens (bytes / 4, headers included): old 7,696,538, new 5,957,553 (-22.6 percent). Provenance header: 520 to 3144 bytes per packed file.
- Clusters whose bundle changed materially (more than 10 percent tokens, or any missing file): 29 of 75.
- Listed paths missing at the mainline ref: 437 (summed over clusters, in 28 clusters); 401 of them exist at `spec/<path>` at the same ref (the reprobuild-specs layout change, below). Every missing path is recorded in each cluster's `report.json` and in the header and MANIFEST.md as `missing-at-ref`; none was dropped silently.
- Clusters over 150K tokens: old 10, new 10; entered: ['bod-core-design']; left: ['rb-dsl-package-model-and-stdlib'].
- Packed verification (every listed path exactly once, in order): all bundles that had at least one file at the ref verify OK. Bundles (one per checkout) with NO listed file at the ref were not packed (listed below).

Bundles not packed: 16, `runquota-observation-store--reprobuild-specs`, `runquota-protocol-and-admission--reprobuild-specs`, `runquota-shared-memory-transport`, `codetracer-recorders-ctfs-audits--codetracer-cairo-recorder`, `codetracer-recorders-ctfs-audits--codetracer-cardano-recorder`, `codetracer-recorders-ctfs-audits--codetracer-circom-recorder`, `codetracer-recorders-ctfs-audits--codetracer-evm-recorder`, `codetracer-recorders-ctfs-audits--codetracer-flow-recorder`, `codetracer-recorders-ctfs-audits--codetracer-fuel-recorder`, `codetracer-recorders-ctfs-audits--codetracer-leo-recorder`, `codetracer-recorders-ctfs-audits--codetracer-miden-recorder`, `codetracer-recorders-ctfs-audits--codetracer-move-recorder`, `codetracer-recorders-ctfs-audits--codetracer-polkavm-recorder`, `codetracer-recorders-ctfs-audits--codetracer-shell-recorders`, `codetracer-recorders-ctfs-audits--codetracer-solana-recorder`, `codetracer-recorders-ctfs-audits--codetracer-ton-recorder`. All have the reason `no listed file exists at the ref`; no packed bundle failed verification.

## Mainline per repository

A repository's mainline comes from its fragment under `~/m/dev/repos/*.toml` or `~/ah/dev/repos/*.toml` (`mainline = ...` or `profile = ...`) and the profiles in `~/ah/dev/repro-workspace.toml`: product repositories `dev`, spec repositories `latest`, infra `live` (no infra repo is in the first wave). `codetracer-specs`, `metacraft-specs` and `reprobuild-specs` have no fragment under their old names; they were renamed `codetracer-pm`, `metacraft-pm` and `reprobuild-pm` (fragment `[extensions] previously = ...`), all `mainline = "latest"`, and `origin/HEAD` of each checkout points at `origin/latest`. The checkout of `metacraft-dev-guidelines` under `~/ah/dev` names its remote `metacraft-labs`, not `origin`. Repositories with no fragment under the lookups above (the 18 codetracer recorders, `nim-*`) have `mainline = "dev"` in their fragments.

| Repository (checkout)                          | Checkout state used by the old bundles   | Ref used now            | Commit      | Commit date | Clusters |
| ---------------------------------------------- | ---------------------------------------- | ----------------------- | ----------- | ----------- | -------: |
| `~/ah/dev/agent-harbor`                        | dev@d99fdcb                              | `origin/dev`            | `d99fdcbdc` | 2026-10-27  |       26 |
| `~/ah/dev/agent-harbor/platform`               | (detached)@291e140                       | `origin/dev`            | `f505866c8` | 2026-10-14  |       11 |
| `~/ah/dev/metacraft-dev-guidelines`            | latest@74c76f6                           | `metacraft-labs/latest` | `070992675` | 2026-11-25  |        5 |
| `~/ah/voice-campaign/reproos`                  | voice-campaign@07c8057                   | `origin/dev`            | `add7d4266` | 2026-10-14  |        1 |
| `~/m/dev/codetracer-cairo-recorder`            | dev@c7f25d2                              | `origin/dev`            | `66154afb5` | 2026-11-17  |        1 |
| `~/m/dev/codetracer-cardano-recorder`          | dev@cc0947e                              | `origin/dev`            | `e2176f4fe` | 2026-11-15  |        1 |
| `~/m/dev/codetracer-circom-recorder`           | dev@31f96cf                              | `origin/dev`            | `b0de5a7c1` | 2026-11-17  |        1 |
| `~/m/dev/codetracer-evm-recorder`              | dev@a88a570                              | `origin/dev`            | `7297e4c5b` | 2026-11-21  |        1 |
| `~/m/dev/codetracer-flow-recorder`             | dev@bf554bb                              | `origin/dev`            | `55ec2c9f6` | 2026-11-19  |        1 |
| `~/m/dev/codetracer-fuel-recorder`             | dev@b2e43d5                              | `origin/dev`            | `0169aa496` | 2026-11-17  |        1 |
| `~/m/dev/codetracer-js-recorder`               | dev@7b9c3c8                              | `origin/dev`            | `3992836fe` | 2026-11-07  |        1 |
| `~/m/dev/codetracer-leo-recorder`              | dev@3808311                              | `origin/dev`            | `681ebc3fd` | 2026-11-17  |        1 |
| `~/m/dev/codetracer-miden-recorder`            | dev@ef0f582                              | `origin/dev`            | `39b7efa50` | 2026-11-17  |        1 |
| `~/m/dev/codetracer-move-recorder`             | dev@fd75fd0                              | `origin/dev`            | `c9f91c3ed` | 2026-11-25  |        1 |
| `~/m/dev/codetracer-php-recorder`              | main@c688d17                             | `origin/dev`            | `4045ff484` | 2026-11-07  |        1 |
| `~/m/dev/codetracer-polkavm-recorder`          | dev@14bae5f                              | `origin/dev`            | `a31fb8252` | 2026-11-17  |        1 |
| `~/m/dev/codetracer-ruby-recorder`             | dev@f2afcfd                              | `origin/dev`            | `72c310b0d` | 2026-11-11  |        1 |
| `~/m/dev/codetracer-shell-recorders`           | dev@8779f82, 1 dirty                     | `origin/dev`            | `c72f5f6a8` | 2026-11-24  |        1 |
| `~/m/dev/codetracer-solana-recorder`           | dev@e9a2f6d                              | `origin/dev`            | `fb5f6192c` | 2026-11-11  |        1 |
| `~/m/dev/codetracer-specs`                     | latest@70da77a                           | `origin/latest`         | `3b5b66a67` | 2026-11-26  |        3 |
| `~/m/dev/codetracer-ton-recorder`              | dev@7010828                              | `origin/dev`            | `dd2c5db56` | 2026-11-13  |        1 |
| `~/m/dev/codetracer-trace-format-spec`         | latest@504233b                           | `origin/latest`         | `eac36f16a` | 2026-11-12  |        3 |
| `~/m/dev/codetracer-wasm-recorder`             | dev@78e7b49                              | `origin/dev`            | `1a36403e0` | 2026-11-07  |        1 |
| `~/m/dev/codetracer-wasmi-recorder`            | dev@a447fc4                              | `origin/dev`            | `8dcb37585` | 2026-10-02  |        1 |
| `~/m/dev/io-mon`                               | dev@f62185c                              | `origin/dev`            | `f62185c67` | 2026-11-15  |        1 |
| `~/m/dev/metacraft-specs`                      | research/cloud-credits@8eacf0a           | `origin/latest`         | `49cf2624d` | 2026-11-26  |        9 |
| `~/m/dev/nim-shm-gset`                         | dev@0b2896a                              | `origin/dev`            | `0b2896adc` | 2026-11-11  |        1 |
| `~/m/dev/nim-shm-lease`                        | dev@22e3100                              | `origin/dev`            | `22e3100cd` | 2026-09-28  |        1 |
| `~/m/dev/nim-shm-queue`                        | dev@8dff4ad                              | `origin/dev`            | `8dff4ad24` | 2026-11-12  |        1 |
| `~/m/dev/nim-stackable-hooks`                  | dev@d715806                              | `origin/dev`            | `d71580642` | 2026-11-01  |        1 |
| `~/m/dev/nixos-modules`                        | (detached)@48f8b6b                       | `origin/dev`            | `e9e8a3ff5` | 2026-11-25  |        1 |
| `~/m/dev/reprobuild`                           | feat/cargo-dsl-package-bin-flags@53cb93a | `origin/dev`            | `fc789981f` | 2026-11-22  |        8 |
| `~/m/dev/reprobuild-specs`                     | docs/reprobuild-m4-deploy-status@5412e62 | `origin/latest`         | `c40c09c3b` | 2026-11-26  |       26 |
| `~/m/dev/runquota`                             | dev@bff6bea                              | `origin/dev`            | `3fc2f2582` | 2026-11-13  |        2 |
| `~/m/manager/stackable-hooks-macos-tools`      | manager@f6f61bb                          | `origin/dev`            | `f6f61bb63` | 2026-11-07  |        1 |
| `~/m/reprobuild-website-work/reproos-web-site` | agents@dbea53c                           | `origin/dev`            | `f0e4e60c0` | 2026-11-17  |        1 |

## Fetches run

Before fetching, `git ls-remote <remote> refs/heads/<mainline>` (read-only) was compared with the local remote-tracking ref of every repository; a fetch was run only where they differed. Fetches update remote-tracking refs only (no branch, index or working tree touched). All seven succeeded. The other 29 repositories (36 in all) had a remote-tracking ref equal to the remote tip when checked, so no fetch was run; their refs are exactly current as of 2026-11-26 (the commit dates above show the last mainline activity).

| Command (run in the checkout)                                          | Ref before | Ref after |
| ---------------------------------------------------------------------- | ---------- | --------- |
| `~/ah/dev/metacraft-dev-guidelines`: `git fetch metacraft-labs latest` | `74c76f6`  | `0709926` |
| `~/m/dev/codetracer-move-recorder`: `git fetch origin dev`             | `dcc2574`  | `c9f91c3` |
| `~/m/dev/codetracer-shell-recorders`: `git fetch origin dev`           | `f1b01c0`  | `c72f5f6` |
| `~/m/dev/codetracer-specs`: `git fetch origin latest`                  | `2c87b49`  | `3b5b66a` |
| `~/m/dev/codetracer-wasmi-recorder`: `git fetch origin dev`            | `a447fc4`  | `8dcb375` |
| `~/m/dev/metacraft-specs`: `git fetch origin latest`                   | `8d6d83f`  | `49cf262` |
| `~/m/dev/reprobuild-specs`: `git fetch origin latest`                  | `1fa1131`  | `c40c09c` |

Diverged local branches: the local `dev` of `~/m/dev/codetracer-cairo-recorder` is 197 commits ahead of and 289 behind `origin/dev` (history differs), which is why the 13 recorder `AUDIT-CTFS-2026-05.md` files exist in the old bundle and not at `origin/dev`. `~/m/dev/nixos-modules` and `~/m/dev/runquota` local `dev` are 102 and 67 commits behind the origin ref packed now.

## Per cluster: old and new tokens

Old = the existing working-tree bundle in `scratchpad/m2/bundles-wave1/`; new = the snapshot bundle (header included). Differing = listed paths present in both whose packed section text differs (compared per packed file section (the text under each path heading), trimmed); missing = listed paths absent at the ref; `spec/` = of those missing, present at `spec/<path>`. M = material.

| Cluster                                        | Tier | Old tokens |          New tokens |  Change | Listed | Differing | Missing | `spec/` | M   |
| ---------------------------------------------- | ---- | ---------: | ------------------: | ------: | -----: | --------: | ------: | ------: | --- |
| account-selection-policy                       | B    |    237,983 | 238,165 (over 150K) |   +0.1% |      5 |         0 |       0 |       0 |     |
| agent-fault-injection-and-credential-switching | B    |    116,228 |             116,492 |   +0.2% |      9 |         0 |       0 |       0 |     |
| agent-supervision-anti-halting                 | B    |    160,503 | 160,795 (over 150K) |   +0.2% |     14 |         0 |       0 |       0 |     |
| bod-core-design                                | B    |    145,052 | 154,655 (over 150K) |   +6.6% |      5 |         2 |       0 |       0 |     |
| bod-partner-finance                            | A    |    138,141 |             140,558 |   +1.7% |      9 |         2 |       0 |       0 |     |
| bod-privacy-reliability-integration            | B    |    270,163 | 278,668 (over 150K) |   +3.1% |      4 |         2 |       0 |       0 |     |
| bod-schema                                     | B    |    267,364 | 276,494 (over 150K) |   +3.4% |      3 |         3 |       0 |       0 |     |
| chat-history-encrypted-store                   | B    |    126,488 |             126,722 |   +0.2% |      9 |         0 |       0 |       0 |     |
| codetracer-recorders-ctfs-audits               | B    |    104,219 |              22,324 |  -78.6% |     19 |         1 |      13 |       0 | M   |
| communication-channels                         | B    |    152,792 | 153,035 (over 150K) |   +0.2% |     10 |         0 |       0 |       0 |     |
| credential-sync-and-minting                    | B    |    122,114 |             122,446 |   +0.3% |     12 |         1 |       0 |       0 |     |
| credential-vault-core                          | B    |    249,074 | 249,411 (over 150K) |   +0.1% |     12 |         1 |       0 |       0 |     |
| cross-product-tenancy-and-shared-database      | B    |    140,198 |             140,428 |   +0.2% |      7 |         0 |       0 |       0 |     |
| ctfs-container-and-event-model                 | B    |    270,759 | 271,308 (over 150K) |   +0.2% |     23 |         0 |       0 |       0 |     |
| ctfs-seek-reader-and-format-evolution          | B    |    150,037 | 150,312 (over 150K) |   +0.2% |     10 |         0 |       0 |       0 |     |
| customer-identity-sso                          | B    |     29,122 |              29,289 |   +0.6% |      3 |         0 |       0 |       0 |     |
| durability-ha                                  | B    |    133,963 |             134,310 |   +0.3% |     14 |         1 |       0 |       0 |     |
| io-mon-and-stackable-hooks                     | B    |     86,653 |              87,247 |   +0.7% |     19 |         0 |       0 |       0 |     |
| llm-request-capture-active-proxy               | B    |    127,094 |             127,372 |   +0.2% |     12 |         0 |       0 |       0 |     |
| login-capture-and-browser-automation           | B    |    129,036 |             129,311 |   +0.2% |     12 |         0 |       0 |       0 |     |
| long-horizon-and-task-orchestration            | B    |    166,111 | 166,462 (over 150K) |   +0.2% |     19 |         0 |       0 |       0 |     |
| metacraft-api-gateway                          | B    |     87,004 |              87,230 |   +0.3% |      7 |         0 |       0 |       0 |     |
| metacraft-api-spikes                           | B    |    109,169 |             109,513 |   +0.3% |     14 |         0 |       0 |       0 |     |
| nim-shm-shared-memory-libraries                | B    |     69,957 |              70,367 |   +0.6% |      5 |         0 |       0 |       0 |     |
| partner-program                                | B    |     77,649 |              77,979 |   +0.4% |     14 |         0 |       0 |       0 |     |
| platform-admin-operations                      | B    |    142,117 |             142,044 |   -0.1% |      9 |         2 |       0 |       0 |     |
| platform-billing-commercial                    | B    |     80,540 |              80,806 |   +0.3% |      7 |         1 |       0 |       0 |     |
| platform-go-to-market                          | B    |     78,727 |              48,297 |  -38.7% |     13 |         4 |       1 |       0 | M   |
| platform-identity-access                       | B    |    127,304 |             125,586 |   -1.3% |     12 |         2 |       0 |       0 |     |
| platform-partner-program                       | B    |     28,800 |              29,067 |   +0.9% |      2 |         0 |       0 |       0 |     |
| platform-tenancy-isolation                     | B    |     95,837 |              94,076 |   -1.8% |      9 |         2 |       0 |       0 |     |
| platform-third-party-web-integration           | B    |    102,785 |             100,899 |   -1.8% |      6 |         3 |       0 |       0 |     |
| policies-ci-build-nix                          | B    |     47,718 |              48,586 |   +1.8% |      8 |         1 |       0 |       0 |     |
| policies-documentation-governance              | B    |     32,878 |              33,245 |   +1.1% |     10 |         2 |       0 |       0 |     |
| policies-git-branching-landing                 | B    |     49,581 |              52,281 |   +5.4% |      8 |         2 |       0 |       0 |     |
| policies-ops-security-secrets                  | B    |     52,459 |              52,871 |   +0.8% |     12 |         1 |       0 |       0 |     |
| policies-repo-code-quality-testing             | B    |     46,991 |              47,247 |   +0.5% |     10 |         0 |       0 |       0 |     |
| rb-build-engine-and-incremental-invalidation   | B    |     99,327 |               2,349 |  -97.6% |     16 |         1 |      15 |      15 | M   |
| rb-cli-surface                                 | B    |     84,992 |               2,644 |  -96.9% |     60 |         1 |      59 |      59 | M   |
| rb-commercialization-strategy                  | B    |    110,219 |             104,101 |   -5.6% |     22 |        20 |       1 |       1 | M   |
| rb-cra-marketing-legal                         | B    |     61,195 |              55,886 |   -8.7% |     22 |         9 |       1 |       1 | M   |
| rb-distributed-cache-and-peer-cache            | B    |     73,423 |              26,085 |  -64.5% |     22 |         1 |      13 |      11 | M   |
| rb-dsl-package-model-and-stdlib                | B    |    152,324 |               9,078 |  -94.0% |     22 |         2 |      18 |      17 | M   |
| rb-foundations-and-invariants                  | B    |     78,982 |              14,454 |  -81.7% |     25 |         4 |      15 |      13 | M   |
| rb-from-source-recipes-and-bootstrap           | B    |    107,228 |              65,582 |  -38.8% |     42 |        10 |       8 |       7 | M   |
| rb-hcr-and-codetracer-integration              | B    |     96,129 |               2,378 |  -97.5% |     20 |         1 |      19 |      19 | M   |
| rb-home-profile-and-system-management          | B    |    117,005 |               2,761 |  -97.6% |     60 |         1 |      59 |      58 | M   |
| rb-language-conventions-and-cmake              | B    |    140,317 |               2,801 |  -98.0% |     54 |         1 |      53 |      53 | M   |
| rb-locking-and-lock-files                      | B    |    129,593 |               2,308 |  -98.2% |     17 |         1 |      16 |      16 | M   |
| rb-platform-monitoring-backends                | B    |     81,320 |              51,451 |  -36.7% |     15 |         1 |       7 |       6 | M   |
| rb-prior-art-comparisons                       | B    |     12,849 |              13,622 |   +6.0% |     18 |         2 |       0 |       0 |     |
| rb-provider-protocols-and-composition          | B    |     87,024 |               9,185 |  -89.4% |     22 |         3 |      15 |      14 | M   |
| rb-sandbox-and-io-monitor                      | B    |     93,916 |              22,802 |  -75.7% |     22 |         4 |      14 |      13 | M   |
| rb-store-and-local-caching                     | A    |     62,958 |               2,280 |  -96.4% |     12 |         1 |      11 |      11 | M   |
| rb-test-and-benchmark-designs                  | B    |     34,855 |               2,450 |  -93.0% |     21 |         1 |      20 |      20 | M   |
| rb-test-edges-daemons-and-resources            | B    |     61,661 |               2,299 |  -96.3% |     14 |         1 |      13 |      13 | M   |
| rb-workspace-and-multirepo                     | B    |    103,516 |               2,332 |  -97.7% |     19 |         1 |      18 |      18 | M   |
| remote-llm-proxy                               | B    |    140,698 |             141,003 |   +0.2% |     15 |         0 |       0 |       0 |     |
| reprobuild-implementation-notes                | B    |     19,967 |              29,397 |  +47.2% |     13 |         5 |       0 |       0 | M   |
| reprobuild-user-guide-and-agent-docs           | B    |     57,722 |              62,341 |   +8.0% |     43 |        24 |       0 |       0 |     |
| reproos-attestation-and-remix                  | B    |     46,585 |               8,830 |  -81.0% |      8 |         2 |       6 |       6 | M   |
| reproos-image-installer-and-config             | B    |     84,893 |              16,409 |  -80.7% |     19 |         1 |      11 |       9 | M   |
| reproos-product-docs                           | B    |     29,129 |              23,383 |  -19.7% |     13 |         0 |       2 |       0 | M   |
| review-methodology-and-primers                 | B    |     21,208 |              21,440 |   +1.1% |      4 |         1 |       0 |       0 |     |
| runquota-observation-store                     | A    |     49,981 |              21,224 |  -57.5% |      8 |         1 |       3 |       3 | M   |
| runquota-protocol-and-admission                | B    |     47,546 |               7,796 |  -83.6% |     13 |         0 |      11 |       9 | M   |
| runquota-shared-memory-transport               | B    |     64,051 |                   0 | -100.0% |      7 |         0 |       7 |       5 | M   |
| sensitive-data-protection                      | B    |    110,394 |             110,632 |   +0.2% |      9 |         0 |       0 |       0 |     |
| session-core                                   | B    |    124,578 |             124,867 |   +0.2% |     15 |         0 |       0 |       0 |     |
| session-import-search-archive                  | B    |     86,882 |              87,092 |   +0.2% |      8 |         0 |       0 |       0 |     |
| trace-filters-and-recorder-conventions         | B    |     95,830 |              96,277 |   +0.5% |     13 |         0 |       0 |       0 |     |
| usage-limits-and-telemetry                     | B    |    133,473 |             133,677 |   +0.2% |      7 |         0 |       0 |       0 |     |
| vm-harness-and-multi-os-automation             | B    |     71,113 |              28,893 |  -59.4% |     16 |         2 |       8 |       4 | M   |
| workflow-graphs-and-triggers                   | B    |     73,661 |              73,879 |   +0.3% |      9 |         0 |       0 |       0 |     |
| workspaces-and-execution-profiles              | B    |     97,384 |              97,667 |   +0.3% |     14 |         0 |       0 |       0 |     |

## Clusters that changed materially

29 clusters. Causes:

1. reprobuild-specs layout (25 clusters): at `origin/latest` the specification documents sit under `spec/` (for example `spec/Glossary.md`, `spec/RunQuota-Observation-Store.md`); the master table lists them at the repository root, as in the checkout the table was built from (branch `docs/reprobuild-m4-deploy-status`). Those paths are `missing-at-ref` and the bundles shrink to what remains (for example `rb-locking-and-lock-files` -98 percent, `runquota-shared-memory-transport` is empty and was not packed). The table needs a path remap (prefix `spec/`) before these clusters can be packed from the mainline; this run did not alter the table.
2. Files present in an operator's checkout but not on the mainline ref: 13 recorder `AUDIT-CTFS-2026-05.md` files (`codetracer-recorders-ctfs-audits`, local `dev` diverged from `origin/dev`), `platform:specs/Marketing/Competitors.md` (`platform-go-to-market`, checkout detached at 291e140), `reproos:docs/anywhere.md` and `docs/anywhere-compatibility.md` (`reproos-product-docs`, checkout on `voice-campaign`), `nixos-modules:docs/vm-harness-serve.md` (`vm-harness-and-multi-os-automation`), and the remaining reprobuild-specs paths that exist neither at the root nor under `spec/` at the ref (the missing-file column below).
3. Content growth without missing files: `reprobuild-implementation-notes` +47 percent, `reprobuild-user-guide-and-agent-docs` +8 percent (no missing file); the old checkout was behind mainline.

| Cluster                                      |     Old |     New |  Change | Missing files (first 6)                                                                                                                                                                                                                                                                                                                                                           |
| -------------------------------------------- | ------: | ------: | ------: | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| runquota-shared-memory-transport             |  64,051 |       0 | -100.0% | `reprobuild-specs:RunQuota-Protocol-And-Client-Libraries.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:RunQuota-Shared-Memory-Structures.md`, `reprobuild-specs:RunQuota-Shared-Memory-Transport.md`, `reprobuild-specs:RunQuota-Shm-Other-Host-Tasks.md`, `reprobuild-specs:RunQuota-Shm-Preemption-Study.md` and 1 more                                                |
| rb-locking-and-lock-files                    | 129,593 |   2,308 |  -98.2% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:CLI/hooks.md`, `reprobuild-specs:CLI/lock/README.md` and 10 more                                                                                                                           |
| rb-language-conventions-and-cmake            | 140,317 |   2,801 |  -98.0% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Three-Mode-Convention-System.md`, `reprobuild-specs:CMake-Reprobuild-Generator.md` and 47 more                                                                                             |
| rb-workspace-and-multirepo                   | 103,516 |   2,332 |  -97.7% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:CI-Dev-Env-Actions-And-Workspace-Alignment.md`, `reprobuild-specs:CLI/branch.md` and 12 more                                                                                               |
| rb-build-engine-and-incremental-invalidation |  99,327 |   2,349 |  -97.6% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Build-Analytics-And-Optimization.md`, `reprobuild-specs:Build-Engine-And-Scheduler.md` and 9 more                                                                                          |
| rb-home-profile-and-system-management        | 117,005 |   2,761 |  -97.6% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:CLI/down.md`, `reprobuild-specs:CLI/home.md` and 53 more                                                                                                                                   |
| rb-hcr-and-codetracer-integration            |  96,129 |   2,378 |  -97.5% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:CI-Sharding.md`, `reprobuild-specs:CLI/hcr.md` and 13 more                                                                                                                                 |
| rb-cli-surface                               |  84,992 |   2,644 |  -96.9% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:CLI-Parameter-Patterns-Analysis.md`, `reprobuild-specs:CLI/README.md` and 53 more                                                                                                          |
| rb-store-and-local-caching                   |  62,958 |   2,280 |  -96.4% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Action-Cache-Per-Edge-Store.md`, `reprobuild-specs:Caching-Architecture.md` and 5 more                                                                                                     |
| rb-test-edges-daemons-and-resources          |  61,661 |   2,299 |  -96.3% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Daemon-Process-Priority.md`, `reprobuild-specs:Development-Environments-And-Control-API.md` and 7 more                                                                                     |
| rb-dsl-package-model-and-stdlib              | 152,324 |   9,078 |  -94.0% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Build-Graph-Collections.md`, `reprobuild-specs:Compiles-Are-Normal-Edges.md` and 12 more                                                                                                   |
| rb-test-and-benchmark-designs                |  34,855 |   2,450 |  -93.0% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Benchmark-Designs/README.md`, `reprobuild-specs:Benchmark-Designs/Reprobuild-Build-Engine-Throughput.md` and 14 more                                                                       |
| rb-provider-protocols-and-composition        |  87,024 |   9,185 |  -89.4% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Cross-Project-Composition-Status-And-Plan.md`, `reprobuild-specs:Low-Level-Provider-Protocol.md` and 9 more                                                                                |
| runquota-protocol-and-admission              |  47,546 |   7,796 |  -83.6% | `reprobuild-specs:RunQuota-Protocol-And-Client-Libraries.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Benchmark-Designs/RunQuota-Admission-Throughput.md`, `reprobuild-specs:Benchmark-Designs/RunQuota-IPC-Latency.md`, `reprobuild-specs:Benchmark-Designs/RunQuota-Process-Execution-Throughput.md`, `reprobuild-specs:RunQuota-Kubernetes-Comparison.md` and 5 more |
| rb-foundations-and-invariants                |  78,982 |  14,454 |  -81.7% | `reprobuild-specs:.agents/product-marketing.md`, `reprobuild-specs:Algorithms-And-Complexity.md`, `reprobuild-specs:Configuration-Storage-Principles.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Domain-Types.md`, `reprobuild-specs:Failure-Semantics.md` and 9 more                                                                                           |
| reproos-attestation-and-remix                |  46,585 |   8,830 |  -81.0% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:ReproOS.md`, `reprobuild-specs:ReproOS-Remote-Attestation.md`                                                                                                                              |
| reproos-image-installer-and-config           |  84,893 |  16,409 |  -80.7% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:ReproOS-Campaign-Baseline.md`, `reprobuild-specs:ReproOS-Configuration-Architecture.md` and 5 more                                                                                         |
| codetracer-recorders-ctfs-audits             | 104,219 |  22,324 |  -78.6% | `codetracer-cairo-recorder:AUDIT-CTFS-2026-05.md`, `codetracer-cardano-recorder:AUDIT-CTFS-2026-05.md`, `codetracer-circom-recorder:AUDIT-CTFS-2026-05.md`, `codetracer-evm-recorder:AUDIT-CTFS-2026-05.md`, `codetracer-flow-recorder:AUDIT-CTFS-2026-05.md`, `codetracer-fuel-recorder:AUDIT-CTFS-2026-05.md` and 7 more                                                        |
| rb-sandbox-and-io-monitor                    |  93,916 |  22,802 |  -75.7% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Elevation-And-Privileged-Operations.md`, `reprobuild-specs:In-Process-Monitor-Hosting.md` and 8 more                                                                                       |
| rb-distributed-cache-and-peer-cache          |  73,423 |  26,085 |  -64.5% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Binary-Caches.md`, `reprobuild-specs:Distributed-Execution.md` and 7 more                                                                                                                  |
| vm-harness-and-multi-os-automation           |  71,113 |  28,893 |  -59.4% | `nixos-modules:docs/vm-harness-serve.md`, `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:Destructive-Gate-Test-Environments.md` and 2 more                                                                                                |
| runquota-observation-store                   |  49,981 |  21,224 |  -57.5% | `reprobuild-specs:RunQuota-Protocol-And-Client-Libraries.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:RunQuota-Observation-Store.md`                                                                                                                                                                                                                                    |
| rb-from-source-recipes-and-bootstrap         | 107,228 |  65,582 |  -38.8% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:From-Source-Build-Recipes.md`, `reprobuild-specs:GRIP-Project-Recipe-Frontend.md` and 2 more                                                                                               |
| platform-go-to-market                        |  78,727 |  48,297 |  -38.7% | `platform:specs/Marketing/Competitors.md`                                                                                                                                                                                                                                                                                                                                         |
| rb-platform-monitoring-backends              |  81,320 |  51,451 |  -36.7% | `reprobuild-specs:Reprobuild-Overview.md`, `reprobuild-specs:Glossary.md`, `reprobuild-specs:Core-Invariants.md`, `reprobuild-specs:Status-Taxonomy-And-Roadmap.md`, `reprobuild-specs:MacOS-EndpointSecurity-Backend.md`, `reprobuild-specs:MacOS-Interpose-Limitations-Under-Chained-Fixups.md` and 1 more                                                                      |
| reproos-product-docs                         |  29,129 |  23,383 |  -19.7% | `reproos:docs/anywhere-compatibility.md`, `reproos:docs/anywhere.md`                                                                                                                                                                                                                                                                                                              |
| rb-cra-marketing-legal                       |  61,195 |  55,886 |   -8.7% | `reprobuild-specs:Reprobuild-Overview.md`                                                                                                                                                                                                                                                                                                                                         |
| rb-commercialization-strategy                | 110,219 | 104,101 |   -5.6% | `reprobuild-specs:Reprobuild-Overview.md`                                                                                                                                                                                                                                                                                                                                         |
| reprobuild-implementation-notes              |  19,967 |  29,397 |  +47.2% | none                                                                                                                                                                                                                                                                                                                                                                              |

## Tier A: files shape

Old `scratchpad/m2/bundles/<cluster>/files/` (nested directories) compared with the new flat files by flat name (`/` to `__`), raw bytes.

| Cluster                    | Identical | Differing | Only in old | Only in new |
| -------------------------- | --------: | --------: | ----------: | ----------: |
| rb-store-and-local-caching |         0 |         1 |          11 |           0 |
| runquota-observation-store |         4 |         1 |           3 |           0 |
| bod-partner-finance        |         7 |         2 |           0 |           0 |

## Reproduce

```sh
python3 -I tools/gen_bundles.py pack --tier A --snapshot-rev refs.json --out-dir OUT
python3 -I tools/gen_bundles.py pack --tier B --shapes packed --snapshot-rev refs.json --out-dir OUT
```

`refs.json` maps each checkout (table spelling) to its ref, for example `"~/m/dev/runquota": "origin/dev"`.
