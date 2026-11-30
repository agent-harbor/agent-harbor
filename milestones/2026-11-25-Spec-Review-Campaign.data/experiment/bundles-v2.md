<!-- cspell:disable -->

# First-wave bundles v2 (master table v2, mainline refs)

Date: 2026-11-26. Generator: `tools/gen_bundles.py` 1.2 (`pack --table master-table-v2.json --snapshot-rev experiment/refs-mainline-v2.json`). Output: `<scratchpad>/m2/bundles-v2/<cluster>/` (tier A: `packed` + `files` + `zip`; tier B: `packed`). The operator's checkouts were read with `git ls-tree` / `git cat-file` only.

## Result

- Packed OK: 74 clusters (3 tier A, 71 tier B), 1107 listed files, 8,753,481 estimated tokens (bytes / 4, provenance headers included).
- Skipped: 0 of the 74 tier A/B clusters. None is blocked, none has an unresolved repository (the three unresolved repositories, `~/ah/dev/ah-vm-image-templates`, `~/blocksense/blocksense-specs`, `~/m/dev/codetracer-python-recorder`, are used only by tier C clusters), none lacks a ref.
- Missing-at-ref: 0 paths in all 74 clusters. Every listed path was found at the pinned commit; `listing_inconsistent` is false in every `report.json`.
- Verification (the generator's `verify_packed`): every packed file holds every listed path exactly once, in listed order, with no unlisted file heading. Provenance header present in all 74 packed files. Tier A zip verified OK.
- Over 150K tokens: 18. Under 30K tokens: 6.

What `needs_attention` meant: four clusters carry it (`platform-go-to-market`, `rb-foundations-and-invariants`, `reproos-product-docs`, `vm-harness-and-multi-os-automation`), each because 1 or 2 paths of the first listing have no match at the ref. The v2 table already dropped them from `files`, so they were packed without them; the dropped paths are `specs/Marketing/Competitors.md`, `.agents/product-marketing.md` (a symlink at the ref), `docs/anywhere-compatibility.md`, `docs/anywhere.md` and `VM-Harness-Design.md`. They are the table's `missing_at_ref`, not this run's.

## How v2 is read

- `--table master-table-v2.json`: schema `spec-review-master-table/2` selects v2 handling; a v2 table is only packed from refs (`--snapshot-rev` is required; there is no working-tree mode for it).
- Each repository is read at the COMMIT recorded in the cluster's `resolved_at`, not at the ref tip, so a later fetch cannot change a bundle. `report.json` records `ref_moved_to` when the ref has moved; it had not moved in any of the 74 clusters (the refs file and the table agree).
- Paths are used as the table gives them (already remapped, e.g. `spec/` prefix in the reprobuild specs). A listed path absent at the commit would be reported as `missing-at-ref` in the header, MANIFEST.md and `report.json` and set `listing_inconsistent`; never dropped silently (test `test_listing_inconsistency_is_reported_not_dropped`).
- Clusters are packed only when `status` is `ready`, no repository is unresolved and every checkout has a ref; otherwise the CLI prints `SKIPPED (<reason>)`. `needs_attention` alone does not skip. `--tier` takes a comma list (`A,B`).

## Size basis

The token column is what a reviewer receives: the packed file, bytes / 4, including the provenance header and the primer, excluding ledgers (decision D2). The table's `est_tokens` includes ledgers and excludes primer, and its `est_review_tokens` excludes both, so the three numbers differ; the limits (30K to 150K) are applied here to the packed number. Clusters over the limit only because of the primer are marked in the over-limit list.

## Totals by wave

| Wave                              | Clusters | Files |    Tokens | Over 150K | Under 30K |
| --------------------------------- | -------: | ----: | --------: | --------: | --------: |
| agent-harbor credentials/sessions |       18 |   205 | 2,493,393 |         5 |         0 |
| agent-harbor platform             |        8 |    61 |   642,245 |         0 |         2 |
| codetracer trace-format           |        3 |    46 |   517,911 |         2 |         0 |
| metacraft-specs back-office       |        9 |    66 | 1,294,838 |         3 |         1 |
| policies                          |        5 |    48 |   234,243 |         0 |         0 |
| reprobuild                        |       26 |   630 | 3,144,553 |         8 |         3 |
| runquota+io-mon                   |        5 |    51 |   426,298 |         0 |         0 |
| total                             |       74 |  1107 | 8,753,481 |        18 |         6 |

By tier: A 406,686 tokens (3 clusters), B 8,346,795 tokens (71 clusters).

## Commits per repository

| Repository                                     | Ref                     | Commit         | Commit date | Clusters |
| ---------------------------------------------- | ----------------------- | -------------- | ----------- | -------: |
| `~/ah/dev/agent-harbor`                        | `origin/dev`            | `d99fdcbdc64f` | 2026-10-27  |       26 |
| `~/ah/dev/agent-harbor/platform`               | `origin/dev`            | `f505866c80ff` | 2026-10-14  |       11 |
| `~/ah/dev/metacraft-dev-guidelines`            | `metacraft-labs/latest` | `070992675ff5` | 2026-11-25  |        5 |
| `~/ah/voice-campaign/reproos`                  | `origin/dev`            | `add7d4266830` | 2026-10-14  |        1 |
| `~/m/dev/codetracer-specs`                     | `origin/latest`         | `3b5b66a670d9` | 2026-11-26  |        3 |
| `~/m/dev/codetracer-trace-format-spec`         | `origin/latest`         | `eac36f16a6c9` | 2026-11-12  |        2 |
| `~/m/dev/io-mon`                               | `origin/dev`            | `f62185c67310` | 2026-11-15  |        1 |
| `~/m/dev/metacraft-specs`                      | `origin/latest`         | `49cf2624df1f` | 2026-11-26  |        9 |
| `~/m/dev/nim-shm-gset`                         | `origin/dev`            | `0b2896adc65d` | 2026-11-11  |        1 |
| `~/m/dev/nim-shm-lease`                        | `origin/dev`            | `22e3100cdb4f` | 2026-09-28  |        1 |
| `~/m/dev/nim-shm-queue`                        | `origin/dev`            | `8dff4ad246ff` | 2026-11-12  |        1 |
| `~/m/dev/nim-stackable-hooks`                  | `origin/dev`            | `d715806424e8` | 2026-11-01  |        1 |
| `~/m/dev/nixos-modules`                        | `origin/dev`            | `e9e8a3ff5f34` | 2026-11-25  |        1 |
| `~/m/dev/reprobuild`                           | `origin/dev`            | `fc789981f21a` | 2026-11-22  |        8 |
| `~/m/dev/reprobuild-specs`                     | `origin/latest`         | `c40c09c3b9e2` | 2026-11-26  |       26 |
| `~/m/dev/runquota`                             | `origin/dev`            | `3fc2f25820ab` | 2026-11-13  |        2 |
| `~/m/manager/stackable-hooks-macos-tools`      | `origin/dev`            | `f6f61bb633f2` | 2026-11-07  |        1 |
| `~/m/reprobuild-website-work/reproos-web-site` | `origin/dev`            | `f0e4e60c0d1c` | 2026-11-17  |        1 |

## Over 150K tokens

| Cluster                                        | Packed tokens | Table est_review | Primer and header share | Proposal in the table                                                        |
| ---------------------------------------------- | ------------: | ---------------: | ----------------------: | ---------------------------------------------------------------------------- |
| `bod-privacy-reliability-integration`          |       278,671 |          148,610 |                 130,061 | none (see below)                                                             |
| `bod-schema`                                   |       276,497 |          146,467 |                 130,030 | none (see below)                                                             |
| `ctfs-container-and-event-model`               |       271,313 |          249,022 |                  22,291 | split: part-1 6 files 106,863; part-2 8 files 108,004; part-3 7 files 34,147 |
| `credential-vault-core`                        |       249,416 |          229,651 |                  19,765 | split: part-1 1 files 2,780; part-2 1 files 141,153; part-3 7 files 85,716   |
| `rb-build-engine-and-incremental-invalidation` |       239,937 |          215,371 |                  24,566 | split: part-1 4 files 108,606; part-2 7 files 106,759                        |
| `account-selection-policy`                     |       238,167 |          222,940 |                  15,227 | split: part-1 1 files 74,169; part-2 1 files 141,153; part-3 1 files 7,618   |
| `rb-locking-and-lock-files`                    |       234,333 |          209,843 |                  24,490 | split: part-1 3 files 84,875; part-2 2 files 93,175; part-3 7 files 31,791   |
| `rb-home-profile-and-system-management`        |       219,746 |          194,410 |                  25,336 | split: part-1 11 files 106,385; part-2 43 files 88,003                       |
| `rb-dsl-package-model-and-stdlib`              |       213,615 |          188,939 |                  24,676 | split: part-1 9 files 86,992; part-2 8 files 101,941                         |
| `rb-language-conventions-and-cmake`            |       204,539 |          169,968 |                  34,571 | split: part-1 30 files 108,961; part-2 18 files 60,989                       |
| `rb-workspace-and-multirepo`                   |       199,111 |          174,576 |                  24,535 | split: part-1 7 files 100,824; part-2 7 files 73,747                         |
| `rb-cli-surface`                               |       175,339 |          150,207 |                  25,132 | split: part-1 33 files 109,762; part-2 22 files 40,428                       |
| `rb-store-and-local-caching`                   |       173,853 |          149,416 |                  24,437 | none (see below)                                                             |
| `long-horizon-and-task-orchestration`          |       166,465 |          150,924 |                  15,541 | split: part-1 11 files 95,193; part-2 6 files 55,726                         |
| `agent-supervision-anti-halting`               |       160,797 |          145,362 |                  15,435 | none (see below)                                                             |
| `bod-core-design`                              |       154,657 |          154,361 |                     296 | split: part-1 2 files 6,715; part-2 1 files 129,778; part-3 2 files 17,867   |
| `communication-channels`                       |       153,038 |          137,699 |                  15,339 | none (see below)                                                             |
| `ctfs-seek-reader-and-format-evolution`        |       150,315 |           66,398 |                  83,917 | none (see below)                                                             |

Notes on the over-limit list:

- `bod-privacy-reliability-integration` (278,671) and `bod-schema` (276,497) are over only because of the primer `metacraft-back-office-database.md` (129,778 tokens); their own files are 148,610 and 146,467. The table proposes no split. Either shrink the primer to an excerpt for these two (the table's `D` flag, derived excerpt) or accept two submissions; this needs a decision, not a generator change.
- `rb-store-and-local-caching` (tier A pilot) is 173,853 packed against 149,416 review tokens in the table; the primer adds about 24,000 tokens. The pilot list in the table (`pilots`) still records 66,500 estimated tokens from table v1, so the pilot no longer has the size it was chosen for; its shape (11 files, 4 ledgers excluded) should be re-decided before M3.
- `ctfs-seek-reader-and-format-evolution` (150,315) is 315 tokens over; `communication-channels` (153,038), `agent-supervision-anti-halting` (160,797) are within 3 to 7 percent of the limit. The table's `est_review_tokens` puts all three below 150K; trimming the primer fixes them.
- The table proposes splits for the rest (rb-\* clusters, `account-selection-policy`, `credential-vault-core`, `long-horizon-and-task-orchestration`, `ctfs-container-and-event-model`, `bod-core-design`); the parts are listed in `master-table-v2.json` under `split_proposal`, each with its own file list. Each part still needs the cluster's primer, so a part's packed size is its table figure plus the primer.

## Under 30K tokens

| Cluster                           | Packed tokens | Merge proposal in the table                            |
| --------------------------------- | ------------: | ------------------------------------------------------ |
| `rb-prior-art-comparisons`        |        13,625 | merge with `rb-foundations-and-invariants`             |
| `review-methodology-and-primers`  |        21,445 | merge with `platform-partner-program`                  |
| `reproos-product-docs`            |        23,367 | merge with `rb-prior-art-comparisons`                  |
| `platform-partner-program`        |        29,072 | merge with `platform-go-to-market`                     |
| `customer-identity-sso`           |        29,291 | merge with `cross-product-tenancy-and-shared-database` |
| `reprobuild-implementation-notes` |        29,399 | merge with `rb-prior-art-comparisons`                  |

Merge proposals exist for two further clusters that are within range: `rb-test-and-benchmark-designs` (50,075, with `rb-hcr-and-codetracer-integration`) and `reproos-attestation-and-remix` (62,439, with `reproos-image-installer-and-config`). `reprobuild-implementation-notes` (29,399) is 601 tokens under the floor.

## Skipped

None among tier A and B. Outside the scope of this run: `codetracer-recorders-ctfs-audits` (tier S, status `blocked`) was packed in the earlier mainline run and is not packed now; the 145 tier C clusters are not in the first wave.

## Differences from the earlier mainline bundles (`mainline-repack.md`)

- Earlier run: 75 clusters, 5,957,553 tokens. Now: 74 clusters, 8,753,481 tokens (clusters in both: 74, earlier total over those 74: 5,935,238).
- The 75th earlier cluster, `codetracer-recorders-ctfs-audits`, is now a blocked tier S cluster and is not packed.
- Missing paths: the earlier run left out 424 listed paths in 27 of these 74 clusters (437 in 28 clusters with the blocked one), 401 of them only because reprobuild-specs moved its files under `spec/`. v2 lists the paths at the ref, so none is missing now and those clusters grew: 24 clusters changed by more than 10 percent, the largest being the `rb-*` clusters (for example `rb-build-engine-and-incremental-invalidation` 2,349 to 239,937, `rb-locking-and-lock-files` 2,308 to 234,333, `rb-home-profile-and-system-management` 2,761 to 219,746, `runquota-shared-memory-transport` 0 to 98,335).
- Commits: identical for every repository (the refs did not move), so every size difference comes from the listing, not from newer content.
- Clusters over 150K: earlier 10 (as recorded in `mainline-repack.md`), now 18; eight of the 18 are `rb-*` clusters whose files were missing at the ref in the earlier run.
- Pinning: the earlier run read each ref's tip; v2 reads the commit in `resolved_at`.

## Per cluster

| Cluster                                          | Tier | Wave                              | Files |  Tokens | Table est_review | Range | Header |
| ------------------------------------------------ | ---- | --------------------------------- | ----: | ------: | ---------------: | ----- | ------ |
| `platform-admin-operations`                      | B    | agent-harbor platform             |     9 | 142,049 |          122,345 | ok    | yes    |
| `platform-billing-commercial`                    | B    | agent-harbor platform             |     7 |  80,811 |           61,183 | ok    | yes    |
| `platform-go-to-market`                          | B    | agent-harbor platform             |    12 |  48,290 |           34,537 | ok    | yes    |
| `platform-identity-access`                       | B    | agent-harbor platform             |    12 | 125,591 |          105,818 | ok    | yes    |
| `platform-partner-program`                       | B    | agent-harbor platform             |     2 |  29,072 |           15,583 | under | yes    |
| `platform-tenancy-isolation`                     | B    | agent-harbor platform             |     9 |  94,082 |           74,380 | ok    | yes    |
| `platform-third-party-web-integration`           | B    | agent-harbor platform             |     6 | 100,905 |           78,480 | ok    | yes    |
| `review-methodology-and-primers`                 | B    | agent-harbor platform             |     4 |  21,445 |           21,064 | under | yes    |
| `account-selection-policy`                       | B    | agent-harbor credentials/sessions |     5 | 238,167 |          222,940 | over  | yes    |
| `agent-fault-injection-and-credential-switching` | B    | agent-harbor credentials/sessions |     9 | 116,495 |          101,109 | ok    | yes    |
| `agent-supervision-anti-halting`                 | B    | agent-harbor credentials/sessions |    14 | 160,797 |          145,362 | over  | yes    |
| `chat-history-encrypted-store`                   | B    | agent-harbor credentials/sessions |     9 | 126,725 |          111,404 | ok    | yes    |
| `communication-channels`                         | B    | agent-harbor credentials/sessions |    10 | 153,038 |          137,699 | over  | yes    |
| `credential-sync-and-minting`                    | B    | agent-harbor credentials/sessions |    12 | 122,451 |          102,700 | ok    | yes    |
| `credential-vault-core`                          | B    | agent-harbor credentials/sessions |    12 | 249,416 |          229,651 | over  | yes    |
| `durability-ha`                                  | B    | agent-harbor credentials/sessions |    14 | 134,315 |          114,545 | ok    | yes    |
| `llm-request-capture-active-proxy`               | B    | agent-harbor credentials/sessions |    12 | 127,375 |          111,964 | ok    | yes    |
| `login-capture-and-browser-automation`           | B    | agent-harbor credentials/sessions |    12 | 129,313 |          113,900 | ok    | yes    |
| `long-horizon-and-task-orchestration`            | B    | agent-harbor credentials/sessions |    19 | 166,465 |          150,924 | over  | yes    |
| `remote-llm-proxy`                               | B    | agent-harbor credentials/sessions |    15 | 141,006 |          125,552 | ok    | yes    |
| `sensitive-data-protection`                      | B    | agent-harbor credentials/sessions |     9 | 110,634 |           95,304 | ok    | yes    |
| `session-core`                                   | B    | agent-harbor credentials/sessions |    15 | 124,870 |          109,456 | ok    | yes    |
| `session-import-search-archive`                  | B    | agent-harbor credentials/sessions |     8 |  87,095 |           71,819 | ok    | yes    |
| `usage-limits-and-telemetry`                     | B    | agent-harbor credentials/sessions |     7 | 133,680 |          118,411 | ok    | yes    |
| `workflow-graphs-and-triggers`                   | B    | agent-harbor credentials/sessions |     9 |  73,881 |           58,587 | ok    | yes    |
| `workspaces-and-execution-profiles`              | B    | agent-harbor credentials/sessions |    14 |  97,670 |           82,257 | ok    | yes    |
| `rb-build-engine-and-incremental-invalidation`   | B    | reprobuild                        |    16 | 239,937 |          215,371 | over  | yes    |
| `rb-cli-surface`                                 | B    | reprobuild                        |    60 | 175,339 |          150,207 | over  | yes    |
| `rb-commercialization-strategy`                  | B    | reprobuild                        |    22 | 110,168 |          103,080 | ok    | yes    |
| `rb-cra-marketing-legal`                         | B    | reprobuild                        |    22 |  61,950 |           55,204 | ok    | yes    |
| `rb-distributed-cache-and-peer-cache`            | B    | reprobuild                        |    22 |  98,762 |           73,950 | ok    | yes    |
| `rb-dsl-package-model-and-stdlib`                | B    | reprobuild                        |    22 | 213,615 |          188,939 | over  | yes    |
| `rb-foundations-and-invariants`                  | B    | reprobuild                        |    24 | 100,897 |          100,137 | ok    | yes    |
| `rb-from-source-recipes-and-bootstrap`           | B    | reprobuild                        |    42 | 119,913 |           94,571 | ok    | yes    |
| `rb-hcr-and-codetracer-integration`              | B    | reprobuild                        |    20 | 143,365 |          118,741 | ok    | yes    |
| `rb-home-profile-and-system-management`          | B    | reprobuild                        |    59 | 219,746 |          194,410 | over  | yes    |
| `rb-language-conventions-and-cmake`              | B    | reprobuild                        |    54 | 204,539 |          169,968 | over  | yes    |
| `rb-locking-and-lock-files`                      | B    | reprobuild                        |    17 | 234,333 |          209,843 | over  | yes    |
| `rb-platform-monitoring-backends`                | B    | reprobuild                        |    15 |  96,147 |           71,488 | ok    | yes    |
| `rb-prior-art-comparisons`                       | B    | reprobuild                        |    18 |  13,625 |           12,963 | under | yes    |
| `rb-provider-protocols-and-composition`          | B    | reprobuild                        |    21 | 102,533 |           77,857 | ok    | yes    |
| `rb-sandbox-and-io-monitor`                      | B    | reprobuild                        |    22 | 129,257 |          104,434 | ok    | yes    |
| `rb-store-and-local-caching`                     | A    | reprobuild                        |    12 | 173,853 |          149,416 | over  | yes    |
| `rb-test-and-benchmark-designs`                  | B    | reprobuild                        |    21 |  50,075 |           25,305 | ok    | yes    |
| `rb-test-edges-daemons-and-resources`            | B    | reprobuild                        |    14 | 120,792 |           96,321 | ok    | yes    |
| `rb-workspace-and-multirepo`                     | B    | reprobuild                        |    19 | 199,111 |          174,576 | over  | yes    |
| `reprobuild-implementation-notes`                | B    | reprobuild                        |    13 |  29,399 |           28,983 | under | yes    |
| `reprobuild-user-guide-and-agent-docs`           | B    | reprobuild                        |    43 |  62,344 |           61,025 | ok    | yes    |
| `reproos-attestation-and-remix`                  | B    | reprobuild                        |     8 |  62,439 |           27,134 | ok    | yes    |
| `reproos-image-installer-and-config`             | B    | reprobuild                        |    18 |  93,203 |           68,507 | ok    | yes    |
| `reproos-product-docs`                           | B    | reprobuild                        |    11 |  23,367 |           18,554 | under | yes    |
| `vm-harness-and-multi-os-automation`             | B    | reprobuild                        |    15 |  65,844 |           41,021 | ok    | yes    |
| `io-mon-and-stackable-hooks`                     | B    | runquota+io-mon                   |    19 |  87,255 |           80,389 | ok    | yes    |
| `nim-shm-shared-memory-libraries`                | B    | runquota+io-mon                   |     5 |  70,375 |           69,815 | ok    | yes    |
| `runquota-observation-store`                     | A    | runquota+io-mon                   |     8 |  92,272 |           44,519 | ok    | yes    |
| `runquota-protocol-and-admission`                | B    | runquota+io-mon                   |    13 |  78,061 |           66,523 | ok    | yes    |
| `runquota-shared-memory-transport`               | B    | runquota+io-mon                   |     6 |  98,335 |           50,764 | ok    | yes    |
| `ctfs-container-and-event-model`                 | B    | codetracer trace-format           |    23 | 271,313 |          249,022 | over  | yes    |
| `ctfs-seek-reader-and-format-evolution`          | B    | codetracer trace-format           |    10 | 150,315 |           66,398 | over  | yes    |
| `trace-filters-and-recorder-conventions`         | B    | codetracer trace-format           |    13 |  96,283 |           76,474 | ok    | yes    |
| `bod-core-design`                                | B    | metacraft-specs back-office       |     5 | 154,657 |          154,361 | over  | yes    |
| `bod-partner-finance`                            | A    | metacraft-specs back-office       |     9 | 140,561 |          140,166 | ok    | yes    |
| `bod-privacy-reliability-integration`            | B    | metacraft-specs back-office       |     4 | 278,671 |          148,610 | over  | yes    |
| `bod-schema`                                     | B    | metacraft-specs back-office       |     3 | 276,497 |          146,467 | over  | yes    |
| `cross-product-tenancy-and-shared-database`      | B    | metacraft-specs back-office       |     7 | 140,431 |           50,146 | ok    | yes    |
| `customer-identity-sso`                          | B    | metacraft-specs back-office       |     3 |  29,291 |           26,949 | under | yes    |
| `metacraft-api-gateway`                          | B    | metacraft-specs back-office       |     7 |  87,233 |           75,089 | ok    | yes    |
| `metacraft-api-spikes`                           | B    | metacraft-specs back-office       |    14 | 109,516 |           71,657 | ok    | yes    |
| `partner-program`                                | B    | metacraft-specs back-office       |    14 |  77,981 |           77,452 | ok    | yes    |
| `policies-ci-build-nix`                          | B    | policies                          |     8 |  48,589 |           42,122 | ok    | yes    |
| `policies-documentation-governance`              | B    | policies                          |    10 |  33,248 |           30,531 | ok    | yes    |
| `policies-git-branching-landing`                 | B    | policies                          |     8 |  52,284 |           45,801 | ok    | yes    |
| `policies-ops-security-secrets`                  | B    | policies                          |    12 |  52,873 |           46,281 | ok    | yes    |
| `policies-repo-code-quality-testing`             | B    | policies                          |    10 |  47,249 |           40,719 | ok    | yes    |
