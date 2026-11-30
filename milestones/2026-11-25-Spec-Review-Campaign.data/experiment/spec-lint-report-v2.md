<!-- cspell:disable -->

# Spec lint report v2: the deterministic checks on mainline snapshots

> **Status of everything below: CANDIDATE findings of a deterministic check, measured on mainline commits.** Nothing in this report has been filed as an issue, anywhere: no issue folder was touched, no issue was fetched or searched online, `ah ask` was not run, nothing was committed. A program matched a pattern and the author of the checker read a seeded sample (34 findings). The proposed issue records in the last section are drafts for the manager.
>
> **What the draft guide would do next (not done here).** `ah-lib/guides/Provisional-Issues.md` calls a finding that a program demonstrates by itself (a missing file is missing, a ragged row is ragged) "measured", not "provisional". It would have each proposed record filed open in the `issues/` folder of the governing repository, after the filer syncs that repository and the repository the defect is in, searches open and resolved issues (this report searched the open ones only, see "Deduplication"), and grounds the expectation in a spec. The checker is its own regression test: once a link is repaired its finding disappears from the next run. The manager decides which records to file.

Files of this change (under `milestones/2026-11-25-Spec-Review-Campaign.data/`): `tools/spec_lint.py` and `tools/test_spec_lint.py` (edited), `experiment/spec-lint-report-v2.md` (this file), `experiment/spec-lint-findings-v2.json` (all findings with status and commit, the comparison with the first run, the hand-check rows, the deduplication result and the proposed records). The first run (`spec-lint-report.md`, 775 candidate findings) is unchanged.

## Why a second run

The first run read the operator's working trees, some of which sit on feature branches thousands of commits behind, so a "broken link" there may already be repaired at the mainline. This run reads **commits**, the `resolved_at` commit of each cluster in `master-table-v2.json` (the mainline refs of `refs-mainline-v2.json`), and nothing from any working tree.

## What was run

- Input: `master-table-v2.json`, tier A and B: 74 clusters (3 A, 71 B), all 74 with a `resolved_at`. **Clusters skipped as unresolved: none.** 985 files linted; 4 skipped because they are not `.md`/`.org` (1 `.tla`, 3 `.json`).
- Four clusters are `needs_attention` because some listed files have no match at the ref; they have a `resolved_at`, so they were linted for the files that exist at the ref and the missing ones were not linted:

  | Cluster                              | Missing at the ref                                   | Reason (from the table)                                     |
  | ------------------------------------ | ---------------------------------------------------- | ----------------------------------------------------------- |
  | `platform-go-to-market`              | `specs/Marketing/Competitors.md`                     | only in the operator's checkout, never in the ref's history |
  | `rb-foundations-and-invariants`      | `.agents/product-marketing.md`                       | a symlink at the ref (mode 120000), not a regular file      |
  | `reproos-product-docs`               | `docs/anywhere-compatibility.md`, `docs/anywhere.md` | only in the operator's checkout, never in the ref's history |
  | `vm-harness-and-multi-os-automation` | `VM-Harness-Design.md`                               | deleted at the ref                                          |

- The first run had 75 tier A/B clusters; `codetracer-recorders-ctfs-audits` is now tier S, blocked ("loses 13 of 18 files at the ref": the audit files are not in the recorders' `origin/dev`). Its 23 candidate findings of the first run therefore cannot recur and are counted below as "file not in the new run", not as repaired.
- Git is asked only `ls-tree -r -z --full-tree <commit>` (existence), `show <commit>:<path>` (bytes), `log -1 --format=%cs <commit> -- <path>` (front-matter date) and `log -1 --format=%H origin/agents` (see promotion lag), plus `cat-file --batch` for the deduplication. The tool refuses any other subcommand (a test runs `checkout`, `reset`, `stash`, `fetch`, `commit` and `add` against it and checks the repository is unchanged). No fetch, checkout, reset or stash was run in any repository; no write to any operator checkout.
- Command (about 35 s): `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --json experiment/spec-lint-findings-v2.json`. Tests: `python3 -I tools/test_spec_lint.py`, 86 tests (the 57 of the first run plus 29 for the snapshot mode, the comparison and the deduplication), all passing; the new ones build throw-away git repositories (justified in the test file header: hermetic, and only a real repository can show that the commit and not the working tree is read).

### Commits read

| Checkout                                       | Ref                     | Commit       | Commit date |
| ---------------------------------------------- | ----------------------- | ------------ | ----------- |
| `~/ah/dev/agent-harbor`                        | `origin/dev`            | `d99fdcbdc6` | 2026-10-27  |
| `~/ah/dev/agent-harbor/platform`               | `origin/dev`            | `f505866c80` | 2026-10-14  |
| `~/ah/dev/metacraft-dev-guidelines`            | `metacraft-labs/latest` | `070992675f` | 2026-11-25  |
| `~/ah/voice-campaign/reproos`                  | `origin/dev`            | `add7d42668` | 2026-10-14  |
| `~/m/dev/codetracer-specs`                     | `origin/latest`         | `3b5b66a670` | 2026-11-26  |
| `~/m/dev/codetracer-trace-format-spec`         | `origin/latest`         | `eac36f16a6` | 2026-11-12  |
| `~/m/dev/io-mon`                               | `origin/dev`            | `f62185c673` | 2026-11-15  |
| `~/m/dev/metacraft-specs`                      | `origin/latest`         | `49cf2624df` | 2026-11-26  |
| `~/m/dev/nim-shm-gset`                         | `origin/dev`            | `0b2896adc6` | 2026-11-11  |
| `~/m/dev/nim-shm-lease`                        | `origin/dev`            | `22e3100cdb` | 2026-09-28  |
| `~/m/dev/nim-shm-queue`                        | `origin/dev`            | `8dff4ad246` | 2026-11-12  |
| `~/m/dev/nim-stackable-hooks`                  | `origin/dev`            | `d715806424` | 2026-11-01  |
| `~/m/dev/nixos-modules`                        | `origin/dev`            | `e9e8a3ff5f` | 2026-11-25  |
| `~/m/dev/reprobuild`                           | `origin/dev`            | `fc789981f2` | 2026-11-22  |
| `~/m/dev/reprobuild-specs`                     | `origin/latest`         | `c40c09c3b9` | 2026-11-26  |
| `~/m/dev/runquota`                             | `origin/dev`            | `3fc2f25820` | 2026-11-13  |
| `~/m/manager/stackable-hooks-macos-tools`      | `origin/dev`            | `f6f61bb633` | 2026-11-07  |
| `~/m/reprobuild-website-work/reproos-web-site` | `origin/dev`            | `f0e4e60c0d` | 2026-11-17  |

Sibling repositories that a link leaves for were resolved in their own snapshots; the table has 52 repositories in all, the 18 above hold the linted files.

### How the snapshot mode resolves things (design decisions, all tested)

- A link, anchor or path inside the repository is checked against the tree and the blobs of the same commit. A target that exists at the commit but not in the working tree is fine; one that exists only in the working tree is a finding. Existence is exact-case. Symlinks of the tree are followed (a link through a symlinked directory is judged by its target); a path inside a submodule whose repository has no snapshot is not judged.
- A link that leaves the repository (`../sibling/x.md`) is resolved in the snapshot of the sibling: the deepest known root containing the path (so `agent-harbor/platform` is its own repository), else the root whose directory name is the sibling's, else the same name under the pm renaming of `metacraft-dev-guidelines/policies/project-management-repositories.md` (`codetracer-pm` is looked up as `codetracer-specs`, and so on). Only when no snapshot exists is the finding marked `undecidable`.
- **Promotion lag.** Product repositories land work on `agents` and promote it to `dev` later, while the spec repositories are direct-push. A spec at its mainline that links to a test file which exists on `origin/agents` of the product repository but not on its `origin/dev` is a landing-order effect, not a broken link. With `--unstable agents` such a finding gets the status `promotion-lag` (36 here: 34 links from `reprobuild-specs` to tests of `reprobuild`, 1 to a test of `io-mon`, 1 from `agent-harbor` to a platform spec). The tips of `origin/agents` were read from the local clones without fetching, so they may be older than the remote.
- Statuses: `candidate` (`link-file`, `link-file-external`, `link-anchor`, `dup-heading-target`, `table`, `org-drawer`), `counts-only` (`path-ref`, `section-ref`), `informational` (`fence`, `front-matter-date`), and the two statuses of a `link-file-external` that is not a candidate, `promotion-lag` and `undecidable`. `fence` and `front-matter-date` are not in the brief's list of candidates, so they are reported but not offered.

## Totals per check, before and after

"First run" is the 775 findings of `spec-lint-report.md` (working trees, 75 clusters). "Snapshot run" is this run.

| Check                | Status now    | First run |                                         Snapshot run | Candidates now | Distinct files (candidates) | Hand-checked in this run |
| -------------------- | ------------- | --------: | ---------------------------------------------------: | -------------: | --------------------------: | ------------------------ |
| `link-file`          | candidate     |        33 |                                                   31 |             31 |                          15 | 7 of 31                  |
| `link-file-external` | candidate     |        96 | 109 (37 candidate, 36 promotion-lag, 36 undecidable) |             37 |                          19 | 7 of 37                  |
| `link-anchor`        | candidate     |        25 |                                                   23 |             23 |                          19 | 7 of 23                  |
| `dup-heading-target` | candidate     |         3 |                                                    2 |              2 |                           1 | 2 of 2                   |
| `table`              | candidate     |        21 |                                                   16 |             16 |                           4 | 5 of 16                  |
| `org-drawer`         | candidate     |        37 |                                                   41 |             41 |                           6 | 6 of 41                  |
| `fence`              | informational |         0 |                                                    0 |              - |                           - | -                        |
| `front-matter-date`  | informational |        29 |                                                   29 |              - |                           - | -                        |
| `path-ref`           | counts only   |       452 |                                                  728 |              - |                           - | -                        |
| `section-ref`        | counts only   |        79 |                                                   95 |              - |                           - | -                        |
| **all**              |               |   **775** |                                             **1074** |        **150** |                             | **34**                   |

First-run candidates (the usable checks plus `link-file-external`): 33 + 96 + 25 + 3 + 21 + 37 = 215. Snapshot-run candidates: 150, of which 6 are already recorded and 1 is explained by an open issue (see "Deduplication"), leaving 143 in 16 proposed records.

`path-ref` (452 to 728) and `section-ref` (79 to 95) rose and are **counts only** from now on (the first run found 2 of 20 and 1 of 20 true). I did not investigate the rise; the comparison below shows that 279 of the 728 `path-ref` findings sit on lines that are new or changed at the mainline and 79 are on lines that existed before but now resolve differently (the snapshot resolves workspace-relative paths only through the sibling snapshots, which may explain part of it), so it mixes content change with the changed resolution (I did not separate the two). `fence` still finds nothing. `front-matter-date` is 29 again (informational, not re-sampled). Markers (counts): `TBD` 100, `TODO` 38.

## Comparison with the first run

Findings are matched one to one by check, file (after the table's rename map) and the link target, anchor or quoted line, not by line number. Of the 775 findings of the first run, **614 are still present** at the mainline (all checks), **161 disappeared** and **460 are new**. For the six candidate checks: 78 of the first run's 215 disappeared and 85 are new.

### Disappeared at the mainline

| Check                | Count | Cause class                                    |
| -------------------- | ----: | ---------------------------------------------- |
| `dup-heading-target` |     1 | resolved differently (same line still present) |
| `link-anchor`        |     2 | line changed or removed                        |
| `link-file`          |     4 | file-not-in-new-run                            |
| `link-file-external` |    18 | file-not-in-new-run                            |
| `link-file-external` |    37 | line changed or removed                        |
| `link-file-external` |    11 | resolved differently (same line still present) |
| `table`              |     5 | file-not-in-new-run                            |

Reading of the causes:

- **39 are already repaired upstream** (`line changed or removed`: the file is linted again and the line that produced the finding no longer exists in that form). Most are links in `reprobuild-specs` that were rewritten when the files moved into `spec/` and the sibling repositories were renamed (`codetracer-specs` to `codetracer-pm`, `metacraft-specs` to `metacraft-dev-guidelines`).
- 12 are `resolved differently`: the line is unchanged. For 11 links (10 in `metacraft-dev-guidelines`, 1 in `metacraft-specs`) the target is now found in the snapshot of the sibling (6 of them through the pm renaming, `../../reprobuild-pm/...` is read from `reprobuild-specs`), which the working-tree run could not see because no sibling sat at that path. For 1 `dup-heading-target` the line is unchanged but `spec/CLI/watch.md` has one `## Target Selection` heading now (the same finding as example 10). These are mostly an effect of the better resolution, not of an upstream edit.
- 27 are `file-not-in-new-run`, which is **not** a repair: 23 are the findings of the audit files of the blocked cluster, 4 are `link-file` findings of `.agents/product-marketing.md`, a symlink at the ref (not a regular file there).

Ten examples of findings that disappeared because the text was repaired at the mainline, each read in the commit named above (`git show <commit>:<file>`):

|   # | First run (working tree)                                                                                                                                     | At the mainline                                                                                                                                           |
| --: | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
|   1 | `link-file-external` `reprobuild-specs/CI-Sharding.md:19` `../codetracer-specs/Planned-Features/Nim-Parallel-Test-Framework.md`                              | `spec/CI-Sharding.md:20` now `../../codetracer-pm/spec/Planned-Features/Nim-Parallel-Test-Framework.md`; the target is in the `codetracer-specs` snapshot |
|   2 | `link-file-external` `CLI/test.md:64` same target                                                                                                            | `spec/CLI/test.md:173` now `../../../codetracer-pm/spec/Planned-Features/...`                                                                             |
|   3 | `link-file-external` `Incremental-Invalidation.md:450` same target                                                                                           | `spec/Incremental-Invalidation.md:884` now `../../codetracer-pm/spec/Planned-Features/...`                                                                |
|   4 | `link-file-external` `Reprobuild-Repository-Layout.md:96` `../metacraft-specs/policies/repo-requirements.md`                                                 | `spec/Reprobuild-Repository-Layout.md:95` now `../../metacraft-dev-guidelines/policies/repo-requirements.md`                                              |
|   5 | `link-file-external` `RunQuota-Repository-Layout.md:33` same                                                                                                 | `spec/RunQuota-Repository-Layout.md:33` same new target                                                                                                   |
|   6 | `link-file-external` `Test-Certificates.md:38` `../test-certificates-spec/README.md`                                                                         | `spec/Test-Certificates.md:112` now `../../test-certificates-spec/README.md`                                                                              |
|   7 | `link-file-external` `Test-Designs/Reprobuild-HCR-In-CodeTracer.md:16` `../../codetracer-specs/Planned-Features/Hot-Code-Reloading-High-Level-Interfaces.md` | `spec/Test-Designs/Reprobuild-HCR-In-CodeTracer.md:16` now `../../../codetracer-pm/spec/Planned-Features/...`                                             |
|   8 | `link-anchor` `CI-Sharding.md:49` `Package-Model.md#test-edges` (no such heading)                                                                            | `spec/CI-Sharding.md` no longer links `Package-Model.md#test-edges` (its remaining "test edges" mentions at lines 48 and 62 are plain text)               |
|   9 | `link-anchor` `Ecosystem-Competitor-Compendium.md:9` TOC entry `#1-bazelbuck2buildxltup-rbe-caching`                                                         | TOC entry is now `#1-bazelbuck2buildxltup-rbe--caching` (the double hyphen GitHub produces for the dropped `&`)                                           |
|  10 | `dup-heading-target` `HCR/CLI-Integration.md:91` `CLI/watch.md#target-selection`, two `## Target Selection` headings                                         | `spec/CLI/watch.md` has a single `## Target Selection` (line 63); `spec/HCR/CLI-Integration.md:134` links it                                              |

### New at the mainline

| Check                | Count | Cause class                                     |
| -------------------- | ----: | ----------------------------------------------- |
| `link-file`          |     2 | line new or changed                             |
| `link-file-external` |    47 | line new or changed                             |
| `link-file-external` |    32 | resolved differently (same line existed before) |
| `org-drawer`         |     4 | resolved differently (same line existed before) |

Of the 85 new findings of candidate checks, 28 are candidates now (22 `link-file-external`, 2 `link-file`, 4 `org-drawer`), 36 are promotion lag and 21 are undecidable.

- 21 of the 22 new `link-file-external` candidates are links from `reprobuild` docs to `reprobuild-specs` files that the first run found at their old location (the working tree of `~/m/dev/reprobuild-specs` has `Binary-Caches.md` and the other specs at the repository root and no `spec/` directory) and that the mainline moved to `spec/` or `milestones/` without updating the links in `reprobuild` (proposed record IR-13).
- The 2 new `link-file` are the two links to issue files that were deleted when the issues were closed (IR-14); the 4 new `org-drawer` are four more drawers of `Cache-Scope.milestones.org` under indented headings (that file has 13 now).
- Caveat on the comparison: the first run used the checker as calibrated then; for the unchanged checks the code is the same, but the sibling resolution is new, so the `resolved differently` classes mix repairs and better resolution. The 10 examples above are repairs; the class counts are an upper bound for "repaired".

## Hand-check of the remaining candidates

Method: for each candidate check, `python3 -I tools/spec_lint.py sample --json experiment/spec-lint-findings-v2.json --n N --seed 20261201 --checks CHECK` (a seeded round robin over the clusters of that check; `sample` now takes only candidates, not undecidable, promotion-lag, counts-only or informational findings). **One seed, 20261201, for every check; N = 7 `link-file`, 7 `link-file-external`, 7 `link-anchor`, 2 `dup-heading-target` (all that exist), 5 `table`, 6 `org-drawer`: 34 findings in all.** For each the reported line was read in the commit (`git show <commit>:<file>`), the target was looked up with `git ls-tree` in the snapshot of the repository that should hold it (and by file name in all snapshots), headings were read, table rows were counted, drawer ranges were scanned for `:END:`, and deleted issues were looked up with `git log --diff-filter=D`. Verdicts: TP (the mechanical claim is true: the text and the tree disagree).

|   # | Check                | File:line (repository)                                                                           | Verdict              | Evidence                                                                                                                                                                                                                                                                                |
| --: | -------------------- | ------------------------------------------------------------------------------------------------ | -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | ------------------------------------------------------------------------------- | ------------------------------------------------------------ |
|   1 | `link-file`          | reprobuild `recipes/cache/THREE-LAYER-TAXONOMY.md:381`                                           | TP                   | `./Binary-Caches.md` is not in `recipes/cache/`; the document is `spec/Binary-Caches.md` of reprobuild-specs                                                                                                                                                                            |
|   2 | `link-file`          | platform `specs/Third-Party-Web-Integration.milestones.org:170`                                  | TP                   | `../crates/ah-vault/...client_root.rs` resolves inside platform; the file exists only as `crates/ah-vault/src/unlock/client_root.rs` of agent-harbor                                                                                                                                    |
|   3 | `link-file`          | reprobuild-specs `spec/CLI/push-hook-publication-protocol.md:691`                                | TP                   | issue file absent at the commit; `git log --diff-filter=D` shows it deleted in e7a4a029 (2026-11-24, "close"). Closed issues are deleted by policy, so such a link rots by design                                                                                                       |
|   4 | `link-file`          | platform `specs/Marketing/Blind-Test-Round1C-Closed-Variant.md:114`                              | TP                   | `../../specs/Public/Inbound-Agent-Policies.md` is absent in platform; the file is `specs/Inbound-Agent-Policies.md` of agent-harbor                                                                                                                                                     |
|   5 | `link-file`          | agent-harbor `specs/Long-Horizon-Task-Execution.md:1562`                                         | TP                   | `../ACP.extensions.md` names the repository root; the file is `specs/ACP.extensions.md`                                                                                                                                                                                                 |
|   6 | `link-file`          | reprobuild-specs `spec/Hermetic-Builds-And-Path-Independence.md:1453`                            | TP                   | issue file deleted in 9ec527e1 (2026-11-22, "close"); same cause as the second row                                                                                                                                                                                                      |
|   7 | `link-file`          | metacraft-specs `infrastructure/back-office/reliability.md:1016`                                 | TP                   | `../../metacraft-dev-guidelines/...` resolves to a directory inside metacraft-specs; the file is `policies/continuous-benchmarking.md` of the sibling repository (needs one more `../`)                                                                                                 |
|   8 | `link-file-external` | reprobuild `recipes/cache/THREE-LAYER-TAXONOMY.md:156`                                           | TP                   | `../../../reprobuild-specs/Peer-Cache.md`: at c40c09c3 the file is `spec/Peer-Cache.md`                                                                                                                                                                                                 |
|   9 | `link-file-external` | reprobuild `docs/user-guide/migrating-from-env-ps1.md:190`                                       | TP                   | target is `milestones/Builtin-Catalog-And-Home-Profile-Provisioning.milestones.org` at c40c09c3                                                                                                                                                                                         |
|  10 | `link-file-external` | reprobuild-specs `spec/Monitor-Hook-Shim.md:1900`                                                | TP, explained        | `io-mon/tests/windows/test_io_mon_windows_wow64_root_without_shim32.nim` is in neither `origin/dev` nor `origin/agents` of io-mon; open issue `2026-10-03-windows-32-bit-root-child-without-32-bit-shim-fails-the-command.md` says the code half is not landed (patch beside the issue) |
|  11 | `link-file-external` | metacraft-dev-guidelines `policies/how-to-create-new-repositories.md:159`                        | TP                   | `../../reprobuild-specs/Workspace-Manifests.md`: the file is `spec/Workspace-Manifests.md`                                                                                                                                                                                              |
|  12 | `link-file-external` | platform `specs/Platform-Analytics.milestones.org:14`                                            | TP                   | `../../specs/Public/Session-Analytics.milestones.org`: agent-harbor has it as `milestones/Session-Analytics.milestones.org`                                                                                                                                                             |
|  13 | `link-file-external` | reprobuild `tools/macos-phase5-shims/README.md:7`                                                | TP                   | target is `milestones/Multi-OS-VM-Automation-Campaign.milestones.org` at c40c09c3                                                                                                                                                                                                       |
|  14 | `link-file-external` | platform `specs/Enterprise-Control-Plane.md:2516`                                                | TP                   | `../../specs/Public/Multi-Tenant-Access-Point.plan.org`: agent-harbor has it as `milestones/Multi-Tenant-Access-Point.plan.org`                                                                                                                                                         |
|  15 | `link-anchor`        | agent-harbor `specs/Session-Lifecycle.md:174`                                                    | TP                   | `Credentials-Management.md` has three `### Authoritative Requirements (...)` headings (lines 1133, 1444, 4861), each with its ids in the slug; no heading slugs to the bare anchor                                                                                                      |
|  16 | `link-anchor`        | agent-harbor `specs/Workspace-Repositories.md:655`                                               | TP                   | heading line 4834 is `## Repository-Scoped Provider and Account Routing & Restrictions ✓`; GitHub keeps the hyphen left by the dropped mark, so the slug ends in `--restrictions-`                                                                                                      |
|  17 | `link-anchor`        | agent-harbor `specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md:1292`           | TP                   | same heading as the previous row                                                                                                                                                                                                                                                        |
|  18 | `link-anchor`        | agent-harbor `specs/CLI/task.md:787`                                                             | TP                   | heading line 166 of the Emacs PRD is `## External-Editor Task Prompt Mode [status:implemented]`; its slug ends `-statusimplemented`                                                                                                                                                     |
|  19 | `link-anchor`        | platform `specs/Platform-Partner-Program.handoff.md:35`                                          | TP                   | heading is `### F4 — Telemetry / usage-reporting integration spec (detail spec)`; its slug is not `f4-detail-spec`                                                                                                                                                                      |
|  20 | `link-anchor`        | reprobuild `docs/user-guide/languages/c-cpp.md:22`                                               | TP                   | heading is `## Mode 1 — layout-as-manifest *(supported for Nim, Rust, ...)*`; the anchor is only a prefix of its slug                                                                                                                                                                   |
|  21 | `link-anchor`        | agent-harbor `specs/Manager-Agent.md:148`                                                        | TP                   | same heading as the second row of this check                                                                                                                                                                                                                                            |
|  22 | `dup-heading-target` | metacraft-dev-guidelines `policies/ci-workflow-standards.md:1618`                                | TP                   | `### Forbidden patterns` at lines 1856 and 1985; the link resolves to the first                                                                                                                                                                                                         |
|  23 | `dup-heading-target` | metacraft-dev-guidelines `policies/ci-workflow-standards.md:1656`                                | TP                   | same two headings                                                                                                                                                                                                                                                                       |
|  24 | `table`              | reprobuild-specs `Tool-Comparisons/tool-devenv-vs-reprobuild.md:24`                              | TP (GFM)             | `` `devenv container build                                                                                                                                                                                                                                                              | copy        | run` `` has unescaped pipes in a code span; GFM splits there: 6 cells, header 4 |
|  25 | `table`              | reprobuild-specs `recipes/bootstrap/systemd/DEPENDENCY-CLOSURE.md:201`                           | TP (GFM)             | `` `withHomed                                                                                                                                                                                                                                                                           |             | withCryptsetup` ``: 8 cells, header 6                                           |
|  26 | `table`              | metacraft-specs `infrastructure/back-office/metacraft-back-office-database.md:5382`              | TP                   | header (line 5195) `Invariant                                                                                                                                                                                                                                                           | Enforced by | Proven by                                                                       | Status`; the row has three cells, the Status cell is missing |
|  27 | `table`              | metacraft-specs `infrastructure/partner-program-portal.md:245`                                   | TP                   | header (line 240) has 4 columns, the row has 5 cells                                                                                                                                                                                                                                    |
|  28 | `table`              | reprobuild-specs `recipes/bootstrap/systemd/DEPENDENCY-CLOSURE.md:200`                           | TP (GFM)             | same cause as row 2 of this check                                                                                                                                                                                                                                                       |
|  29 | `org-drawer`         | codetracer-specs `milestones/Column-Aware-Tracing-And-Deminification.milestones.org:158`         | TP, already recorded | no `:END:` between line 158 and the next heading at 176; `2026-10-16-unterminated-property-drawers-in-three-milestone-plans.md` lists lines 82 158 217 284                                                                                                                              |
|  30 | `org-drawer`         | reprobuild-specs `milestones/Daemon-Process-Priority.milestones.org:108`                         | TP (mechanical)      | drawer follows `** Daemon-side parse + validation`, which is indented by three spaces, so Org does not read it as a heading. Style or portability                                                                                                                                       |
|  31 | `org-drawer`         | reprobuild-specs `milestones/Typed-Extension-Interfaces-And-Provider-Libraries.milestones.org:2` | TP, already recorded | no `:END:` between line 2 and the next heading at line 6; named in `2026-10-16-unterminated-and-orphan-property-drawer-markers-in-six-plans.md`                                                                                                                                         |
|  32 | `org-drawer`         | reprobuild-specs `milestones/Cache-Scope.milestones.org:543`                                     | TP (mechanical)      | drawer under an indented `** P3.3` heading (three spaces)                                                                                                                                                                                                                               |
|  33 | `org-drawer`         | codetracer-specs `milestones/Column-Aware-Tracing-And-Deminification.milestones.org:82`          | TP, already recorded | no `:END:` between line 82 and the next heading at 100; same issue                                                                                                                                                                                                                      |
|  34 | `org-drawer`         | reprobuild-specs `milestones/Daemon-Process-Priority.milestones.org:80`                          | TP (mechanical)      | drawer under an indented heading                                                                                                                                                                                                                                                        |

Result: **34 of 34 mechanically true, 0 false positives, 0 unclear**; one lower bound for the true share per check is useless at these sizes, but pooled 34 of 34 gives a one-sided 95% lower bound of 91.6% (0.05^(1/34)). By check: `link-file` 7/7, `link-file-external` 7/7 (one of them, row 10, is explained by an open issue), `link-anchor` 7/7, `dup-heading-target` 2/2, `table` 5/5, `org-drawer` 6/6. Two readings hold back from "all real defects": three `table` rows depend on GFM splitting cells at an unescaped `|` inside a code span (true per the GFM spec, other renderers differ), and three `org-drawer` rows are drawers under indented headings, which Org ignores but which may be a deliberate style (the other three are unclosed drawers, 3 of 3 already recorded). Compared with the first run (5/5 `link-file`, 2/5 `link-file-external`, 4/5 `link-anchor`): the external check is now decidable because the sibling snapshot answers, and the one false-positive class of the anchors (HTML-like text in a code span) was fixed before.

Not sampled: `link-file-external` with status `undecidable` (36, siblings with no snapshot: `metacraft-billing` 10, `codetracer-trace-format` 7, `gosti-pm` 6, `codetracer-rr-backend` 4, `gosti` 3, `metacraft-github-actions` 2, and four single ones) and `promotion-lag` (36): neither is offered.

## Deduplication against recorded issues

Trackers (read-only, local copies, no fetch; the freshest local remote-tracking ref of each, which the policy of `recording-issues.md` says is the place and which `project-management-repositories.md` §5 names `{prefix}-pm/issues/`). The pm repositories are the renamed `*-specs` repositories, so the `*-specs` clones were used because their `origin/latest` is newer (2026-11-26) than the `~/m/manager/*-pm` clones (2026-11-24):

| Tracker           | Local repository and ref                                             | Commit       | Date       | Files under `issues/` | Governs findings of                                                                            |
| ----------------- | -------------------------------------------------------------------- | ------------ | ---------- | --------------------: | ---------------------------------------------------------------------------------------------- |
| `ah-issues`       | `~/ah/dev/agent-harbor` `origin/agents` (the in-repo `issues/*.org`) | `1f6ce30800` | 2026-11-26 |                  1184 | `~/ah/dev/agent-harbor`, `~/ah/dev/agent-harbor/platform`, `~/ah/dev/metacraft-dev-guidelines` |
| `ct-pm`           | `~/m/dev/codetracer-specs` `origin/latest`                           | `3b5b66a670` | 2026-11-26 |                  1307 | `~/m/dev/codetracer-specs`                                                                     |
| `mc-pm`           | `~/m/dev/metacraft-specs` `origin/latest`                            | `49cf2624df` | 2026-11-26 |                   350 | `~/ah/dev/metacraft-dev-guidelines`, `~/m/dev/metacraft-specs`                                 |
| `platform-issues` | `~/ah/dev/agent-harbor/platform` `origin/agents`                     | `ff3ae0f135` | 2026-11-25 |                     8 | `~/ah/dev/agent-harbor/platform`                                                               |
| `rb-pm`           | `~/m/dev/reprobuild-specs` `origin/latest`                           | `c40c09c3b9` | 2026-11-26 |                  1001 | `~/m/dev/reprobuild`, `~/m/dev/reprobuild-specs`                                               |

Method: `python3 -I tools/spec_lint.py dedup --json experiment/spec-lint-findings-v2.json --out ... --tracker NAME=REPO@REF ... --map ROOT=NAME ...` (the exact arguments are in the findings JSON under `dedup`). For each of the 150 candidates, an issue file is a **strict** match when it names the source file and the missing target's file name (for an anchor the anchor; for a table a word of cells/columns/delimiter; for a drawer the word drawer or `:END:`), and a **loose** match when it names the source file only. Only open issues were searched: resolved issues are deleted from `issues/` by policy (`git log --diff-filter=D` and the pickaxe were not run over the history of the trackers).

Result: 18 findings have a strict match, 79 only a loose one, 53 none. I read the issues behind every strict match:

- **Already recorded (same defect, same lines): 6 findings.** `codetracer-pm/issues/2026-10-16-unterminated-property-drawers-in-three-milestone-plans.md` lists `Column-Aware-Tracing-And-Deminification.milestones.org` lines 82 158 217 284, exactly the 4 findings; `reprobuild-pm/issues/2026-10-16-unterminated-and-orphan-property-drawer-markers-in-six-plans.md` names `Named-Runnable-Edges.milestones.org` and `Typed-Extension-Interfaces-And-Provider-Libraries.milestones.org` at line 2, the 2 findings. Both issues are still open and the defects are still there at the mainline commits.
- **Explained by an open issue: 1 finding.** `spec/Monitor-Hook-Shim.md:1900` links the io-mon test `test_io_mon_windows_wow64_root_without_shim32.nim`, which is the "code half" that `reprobuild-pm/issues/2026-10-03-windows-32-bit-root-child-without-32-bit-shim-fails-the-command.md` says has not landed (patch beside the issue). The link dangles until it lands; not proposed.
- **Strict matches that are not the same defect: 11 findings.** The 10 back-office table rows (`metacraft-back-office-database.md:5381-5390`) are named by `mc-pm` issues about that document (status columns without value sets, write-once rows, ...), none about rows with a missing cell; `milestones/Project-Provider-Runtime-Protocol.milestones.org:584` is named by an issue that mentions the file and an "RP2 drawer" in another context. Not duplicates.
- The 79 loose-only and the unmatched findings: no open issue names the file and the broken target. Two open `agent-harbor` issues are the same kind of record and the only precedents found by file name: `2026-11-04-fleet-campaign-plan-links-to-a-missing-milestones-execution-spec.org` (one milestone file, not among the findings) and `2026-10-14-spec-link-check-recurses-through-the-public-symlink.org` (the repository has a link check, `just lint-specs`/`lychee`, which that issue says reports 12946 errors through the `specs/Public` symlink; I did not run it).
- The sidecar of `metacraft-dev-guidelines` does not name a governing pm repository (it says "Governs agent-harbor"); `metacraft-pm/issues/` is used for it as the policy's step 2/3 says, and both `mc-pm` and `ah-issues` were searched for it. The `agent-harbor-pm` repository named by `~/m/dev/repos/agent-harbor-pm.toml` is not cloned here, so agent-harbor and platform findings were deduplicated against the in-repo `issues/` only.

## Proposed issue records

Sixteen records for the 143 findings that are neither recorded nor explained, one per owning repository and defect class. **None is filed.** Each record lists its evidence as `file:line` at the stated commit, the tracker the policy points to, and the exact command that reproduces it (all 19 commands below were run and print exactly the listed findings; `--cluster` only narrows the run to the clusters that hold them, so the command takes seconds, not 35 s). The findings of one record come from the same cause or the same kind of cause; the filer still has to ground each expectation in a spec ("Expected" section of the policy) and to sync the repository the defect is in. For link records the stable fix is to update the link or to move the file, for the deleted-issue records to cite the issue by id and commit instead of by relative link; that proposal is mine, not a spec.

The reproduction commands run from `milestones/2026-11-25-Spec-Review-Campaign.data/`.

### IR-01 `agent-harbor`: 12 links into `Credentials-Management.md` and the editor PRDs use heading anchors that GitHub does not generate

- Check `link-anchor`, 12 findings in 8 files, read at `d99fdcbdc6`. Clusters: `agent-fault-injection-and-credential-switching`, `agent-supervision-anti-halting`, `durability-ha`, `llm-request-capture-active-proxy`, `long-horizon-and-task-orchestration`, `session-core`, `workspaces-and-execution-profiles`.
- File in: agent-harbor `issues/` (in-repo, `issues/<date>-<slug>.org`).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-anchor --status candidate --repo ~/ah/dev/agent-harbor --cluster agent-fault-injection-and-credential-switching --cluster agent-supervision-anti-halting --cluster durability-ha --cluster llm-request-capture-active-proxy --cluster long-horizon-and-task-orchestration --cluster session-core --cluster workspaces-and-execution-profiles`
- Evidence:
  - `specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`: 1292 `#repository-scoped-provider-and-account-routing--restrictions`
  - `specs/3rd-Party-Agents/Prompt-Caching.md`: 304 `#session-to-account-affinity-and-persistence`; 317 `#authoritative-requirements`; 360 `#session-to-account-affinity-and-persistence`
  - `specs/CLI/task.md`: 787 `#external-editor-task-prompt-mode`; 788 `#external-editor-task-prompt-mode`
  - `specs/Execution-Profiles.md`: 457 `#repository-scoped-provider-and-account-routing--restrictions`
  - `specs/Manager-Agent.md`: 148 `#repository-scoped-provider-and-account-routing--restrictions`
  - `specs/Session-Leadership-Migration.md`: 140 `#authoritative-requirements`
  - `specs/Session-Lifecycle.md`: 173 `#authoritative-requirements`; 174 `#authoritative-requirements`
  - `specs/Workspace-Repositories.md`: 655 `#repository-scoped-provider-and-account-routing--restrictions`

### IR-02 `agent-harbor`: 3 relative links in agent-harbor specs point at files that do not exist at the stated path

- Check `link-file`, 3 findings in 2 files, read at `d99fdcbdc6`. Clusters: `long-horizon-and-task-orchestration`, `workspaces-and-execution-profiles`.
- File in: agent-harbor `issues/` (in-repo, `issues/<date>-<slug>.org`).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file --status candidate --repo ~/ah/dev/agent-harbor --cluster long-horizon-and-task-orchestration --cluster workspaces-and-execution-profiles`
- Evidence:
  - `specs/Long-Horizon-Task-Execution.md`: 1562 `../ACP.extensions.md`
  - `specs/Workspace-Templates.md`: 111 `FS-Snapshots/Architecture.md`; 113 `Code-Review-Agents/Architecture.md`

### IR-03 `metacraft-dev-guidelines`: 2 links in `ci-workflow-standards.md` resolve to the first of two `### Forbidden patterns` headings

- Check `dup-heading-target`, 2 findings in 1 file, read at `070992675f`. Clusters: `policies-ci-build-nix`.
- File in: `metacraft-pm/issues/` (the sidecar names no governing pm repository: policy "Finding the governing pm repository", step 2/3).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check dup-heading-target --status candidate --repo ~/ah/dev/metacraft-dev-guidelines --cluster policies-ci-build-nix`
- Evidence:
  - `policies/ci-workflow-standards.md`: lines 1618, 1656 (anchor `#forbidden-patterns`)

### IR-04 `metacraft-dev-guidelines`: 1 link in `how-to-promote-agents-to-dev.md` points at an infra issue file that was deleted when the issue was closed

- Check `link-file-external`, 1 findings in 1 file, read at `070992675f`. Clusters: `policies-git-branching-landing`.
- File in: `metacraft-pm/issues/` (the sidecar names no governing pm repository: policy "Finding the governing pm repository", step 2/3).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file-external --status candidate --repo ~/ah/dev/metacraft-dev-guidelines --cluster policies-git-branching-landing | grep '/issues/'`
- Evidence:
  - `policies/how-to-promote-agents-to-dev.md`: 191 `../../infra/issues/2026-09-29-rulesets-allow-history-rewriting-merge-methods.md`

### IR-05 `metacraft-dev-guidelines`: 9 links in the policies point at `reprobuild-specs` files that now live under `spec/` or `milestones/`

- Check `link-file-external`, 9 findings in 3 files, read at `070992675f`. Clusters: `policies-git-branching-landing`, `policies-repo-code-quality-testing`.
- File in: `metacraft-pm/issues/` (the sidecar names no governing pm repository: policy "Finding the governing pm repository", step 2/3).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file-external --status candidate --repo ~/ah/dev/metacraft-dev-guidelines --cluster policies-git-branching-landing --cluster policies-repo-code-quality-testing | grep -v '/issues/'`
- Evidence:
  - `policies/branching-policy.md`: 1139 `../../reprobuild-specs/Test-Certificates.md`; 1141 `../../reprobuild-specs/CLI/gateway.md`; 1143 `../../reprobuild-specs/Push-Gateway-Wiring-And-Policy.md`; 1145 `../../reprobuild-specs/Pre-Commit-Check-Sets.md`
  - `policies/how-to-create-new-repositories.md`: 159 `../../reprobuild-specs/Workspace-Manifests.md`
  - `policies/how-to-promote-agents-to-dev.md`: 42 `../../reprobuild-specs/Test-Certificates.md`; 573 `../../reprobuild-specs/Test-Certificates.md`; 574 `../../reprobuild-specs/Push-Gateway-Wiring-And-Policy.md`; 575 `../../reprobuild-specs/Sovereign-CI-Fleet-And-GOSTI-Substrate.milestones.org`

### IR-06 `metacraft-specs`: 2 relative links in metacraft-specs point at files that are not at the stated path

- Check `link-file`, 2 findings in 2 files, read at `49cf2624df`. Clusters: `bod-privacy-reliability-integration`, `partner-program`.
- File in: `metacraft-pm/issues/` (the repository now named metacraft-pm).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file --status candidate --repo ~/m/dev/metacraft-specs --cluster bod-privacy-reliability-integration --cluster partner-program`
- Evidence:
  - `infrastructure/Reseller-Program.status.org`: 13 `../policies/documentation-conventions.md`
  - `infrastructure/back-office/reliability.md`: 1016 `../../metacraft-dev-guidelines/policies/continuous-benchmarking.md`

### IR-07 `metacraft-specs`: 12 table rows in two metacraft-specs documents have a different number of cells than their header

- Check `table`, 12 findings in 2 files, read at `49cf2624df`. Clusters: `bod-core-design`, `partner-program`.
- File in: `metacraft-pm/issues/` (the repository now named metacraft-pm).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check table --status candidate --repo ~/m/dev/metacraft-specs --cluster bod-core-design --cluster partner-program`
- Evidence:
  - `infrastructure/back-office/metacraft-back-office-database.md`: lines 5381, 5382, 5383, 5384, 5385, 5386, 5387, 5388, 5389, 5390
  - `infrastructure/partner-program-portal.md`: lines 244, 245

### IR-08 `platform`: 1 link in `Platform-Partner-Program.handoff.md` uses an anchor no heading of the target produces

- Check `link-anchor`, 1 findings in 1 file, read at `f505866c80`. Clusters: `platform-partner-program`.
- File in: platform `issues/`.
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-anchor --status candidate --repo ~/ah/dev/agent-harbor/platform --cluster platform-partner-program`
- Evidence:
  - `specs/Platform-Partner-Program.handoff.md`: 35 `#f4-detail-spec`

### IR-09 `platform`: 12 relative links in platform specs point at files that exist only in agent-harbor/specs (or not at all)

- Check `link-file`, 12 findings in 5 files, read at `f505866c80`. Clusters: `platform-billing-commercial`, `platform-go-to-market`, `platform-third-party-web-integration`.
- File in: platform `issues/`.
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file --status candidate --repo ~/ah/dev/agent-harbor/platform --cluster platform-billing-commercial --cluster platform-go-to-market --cluster platform-third-party-web-integration`
- Evidence:
  - `specs/Marketing/Blind-Test-Round1C-Closed-Variant.md`: 114 `../../specs/Public/Inbound-Agent-Policies.md`
  - `specs/Marketing/Website-IA.md`: 6 `../../specs/Public/Design-System/Website-Design-Brief.md`
  - `specs/Platform-Commercial.md`: 13 `WebUI-PRD.md`; 14 `Design-System/Design-System.md`; 15 `Design-System/Platform-Design-Brief.md`
  - `specs/Platform-Commercial.milestones.org`: 14 `Multi-Tenant-Access-Point.plan.org`; 14 `WebUI-PRD.md`; 14 `Executor-Enrollment.md`; 14 `Proposed-Database-Schema.md`; 44 `Durable-Execution-State-and-HA.milestones.org`; 587 `Superseded-Models.md`
  - `specs/Third-Party-Web-Integration.milestones.org`: 170 `../crates/ah-vault/src/unlock/client_root.rs`

### IR-10 `platform`: 5 links in platform specs point at agent-harbor `specs/Public/*` files that moved to `milestones/`

- Check `link-file-external`, 5 findings in 4 files, read at `f505866c80`. Clusters: `platform-billing-commercial`, `platform-identity-access`, `platform-third-party-web-integration`.
- File in: platform `issues/`.
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file-external --status candidate --repo ~/ah/dev/agent-harbor/platform --cluster platform-billing-commercial --cluster platform-identity-access --cluster platform-third-party-web-integration`
- Evidence:
  - `specs/Enterprise-Control-Plane.md`: 2516 `../../specs/Public/Multi-Tenant-Access-Point.plan.org`
  - `specs/Enterprise-Control-Plane.milestones.org`: 14 `../../specs/Public/Multi-Tenant-Access-Point.plan.org`
  - `specs/Platform-Analytics.milestones.org`: 14 `../../specs/Public/Session-Analytics.milestones.org`
  - `specs/Third-Party-Web-Integration.md`: 2425 `../../specs/Public/LLM-API-Proxy-MITM.status.md`; 3537 `../../specs/Public/LLM-API-Proxy-MITM.status.md`

### IR-11 `reprobuild`: 10 links to `three-modes.md#mode-1--layout-as-manifest`: the heading carries an italic suffix, so the anchor does not exist

- Check `link-anchor`, 10 findings in 10 files, read at `fc789981f2`. Clusters: `reprobuild-user-guide-and-agent-docs`.
- File in: `reprobuild-pm/issues/`.
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-anchor --status candidate --repo ~/m/dev/reprobuild --cluster reprobuild-user-guide-and-agent-docs`
- Evidence:
  - `docs/user-guide/README.md`: 59 `#mode-1--layout-as-manifest`
  - `docs/user-guide/getting-started.md`: 268 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/c-cpp.md`: 22 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/d.md`: 18 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/fortran.md`: 17 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/go.md`: 15 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/javascript-typescript.md`: 17 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/nim.md`: 17 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/python.md`: 18 `#mode-1--layout-as-manifest`
  - `docs/user-guide/languages/zig.md`: 18 `#mode-1--layout-as-manifest`

### IR-12 `reprobuild`: 12 relative links in reprobuild docs point at spec files as if they sat in this repository

- Check `link-file`, 12 findings in 4 files, read at `fc789981f2`. Clusters: `rb-distributed-cache-and-peer-cache`, `reprobuild-implementation-notes`, `reprobuild-user-guide-and-agent-docs`, `vm-harness-and-multi-os-automation`.
- File in: `reprobuild-pm/issues/`.
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file --status candidate --repo ~/m/dev/reprobuild --cluster rb-distributed-cache-and-peer-cache --cluster reprobuild-implementation-notes --cluster reprobuild-user-guide-and-agent-docs --cluster vm-harness-and-multi-os-automation`
- Evidence:
  - `docs/agents/Replaces/How-Repro-Replaces-Direnv.md`: 7 `../CLI/shell.md`; 7 `../CLI/exec.md`; 8 `../CLI/hooks.md`; 42 `../CLI/exec.md`; 132 `../Configuration-Storage-Principles.md`; 157 `../Workspace-Management.milestones.org`; 162 `../Workspace-And-Develop-Mode.md`; 164 `../CLI/shell.md`
  - `docs/foreign-package-runtime.md`: 7 `../Linux-Third-Party-Distro-Packages.md`; 9 `../Linux-Third-Party-Sandbox-MVP.milestones.org`
  - `recipes/cache/THREE-LAYER-TAXONOMY.md`: 381 `./Binary-Caches.md`
  - `tools/multi-distro-harness/README.md`: 4 `../../reprobuild-specs/Linux-Distro-Recipe-Validation.milestones.org`

### IR-13 `reprobuild`: 21 links from reprobuild docs to `reprobuild-specs` files that moved to `spec/` or `milestones/`

- Check `link-file-external`, 21 findings in 11 files, read at `fc789981f2`. Clusters: `rb-distributed-cache-and-peer-cache`, `rb-platform-monitoring-backends`, `reprobuild-user-guide-and-agent-docs`, `reproos-image-installer-and-config`, `vm-harness-and-multi-os-automation`.
- File in: `reprobuild-pm/issues/`.
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file-external --status candidate --repo ~/m/dev/reprobuild --cluster rb-distributed-cache-and-peer-cache --cluster rb-platform-monitoring-backends --cluster reprobuild-user-guide-and-agent-docs --cluster reproos-image-installer-and-config --cluster vm-harness-and-multi-os-automation`
- Evidence:
  - `docs/reproos-mvp.md`: 4 `../../reprobuild-specs/ReproOS-Generations-And-Foreign-Packages.milestones.org`; 339 `../../reprobuild-specs/ReproOS-MVP.milestones.org`
  - `docs/user-guide/home-profile-walkthrough.md`: 211 `../../../reprobuild-specs/Builtin-Catalog-And-Home-Profile-Provisioning.milestones.org`; 213 `../../../reprobuild-specs/Home-Profile-Intent-Layer.md`
  - `docs/user-guide/migrating-from-env-ps1.md`: 190 `../../../reprobuild-specs/Builtin-Catalog-And-Home-Profile-Provisioning.milestones.org`
  - `examples/profile-modules/README.md`: 10 `../../../reprobuild-specs/Profile-Compilation-Model.md`
  - `recipes/cache/BINARY-CACHE-IMPL-GAP-2026-06-14.md`: 10 `../../../reprobuild-specs/ReproOS-Generations-And-Foreign-Packages.milestones.org`; 11 `../../../reprobuild-specs/Binary-Caches.md`; 12 `../../../reprobuild-specs/Peer-Cache.md`; 13 `../../../reprobuild-specs/Caching-Architecture.md`
  - `recipes/cache/CACHE-KEY-SCHEMA.md`: 9 `../../../reprobuild-specs/ReproOS-Generations-And-Foreign-Packages.milestones.org`; 10 `../../../reprobuild-specs/Binary-Caches.md`
  - `recipes/cache/README.md`: 9 `../../../reprobuild-specs/Binary-Caches.md`
  - `recipes/cache/THREE-LAYER-TAXONOMY.md`: 8 `../../../reprobuild-specs/ReproOS-Generations-And-Foreign-Packages.milestones.org`; 61 `../../../reprobuild-specs/Caching-Architecture.md`; 134 `../../../reprobuild-specs/Binary-Caches.md`; 156 `../../../reprobuild-specs/Peer-Cache.md`
  - `recipes/reproos-image/README.md`: 3 `../../../reprobuild-specs/ReproOS-Image-Recipe.md`
  - `tools/macos-phase5-shims/README.md`: 7 `../../../reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org`
  - `tools/multi-distro-harness/README.md`: 979 `../../../reprobuild-specs/Linux-Third-Party-Sandbox-MVP.milestones.org`; 1110 `../../../reprobuild-specs/Linux-Distro-Recipe-Validation.milestones.org`

### IR-14 `reprobuild-specs`: 2 spec links to issue files that were deleted when the issues were closed

- Check `link-file`, 2 findings in 2 files, read at `c40c09c3b9`. Clusters: `rb-build-engine-and-incremental-invalidation`, `rb-locking-and-lock-files`.
- File in: `reprobuild-pm/issues/` (the repository now named reprobuild-pm).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file --status candidate --repo ~/m/dev/reprobuild-specs --cluster rb-build-engine-and-incremental-invalidation --cluster rb-locking-and-lock-files`
- Evidence:
  - `spec/CLI/push-hook-publication-protocol.md`: 691 `../../issues/2026-11-15-a-push-publishes-the-lock-record-of-its-tip-only-and-the-drafts-of-the-pushed-commits-below-it-stay-unpublished-forever.md`
  - `spec/Hermetic-Builds-And-Path-Independence.md`: 1453 `../issues/2026-11-20-dsl-sites-recorded-absolute-make-their-provider-location-bound.md`

### IR-15 `reprobuild-specs`: 35 `:PROPERTIES:` drawers sit under indented or wrapped headings, which Org does not read as headings

- Check `org-drawer`, 35 findings in 3 files, read at `c40c09c3b9`. Clusters: `rb-provider-protocols-and-composition`, `rb-store-and-local-caching`, `rb-test-edges-daemons-and-resources`.
- File in: `reprobuild-pm/issues/` (the repository now named reprobuild-pm).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check org-drawer --status candidate --repo ~/m/dev/reprobuild-specs --cluster rb-provider-protocols-and-composition --cluster rb-store-and-local-caching --cluster rb-test-edges-daemons-and-resources | grep 'does not directly follow'`
- Evidence:
  - `milestones/Cache-Scope.milestones.org`: lines 88, 109, 120, 165, 233, 332, 356, 378, 466, 501, 532, 543, 571
  - `milestones/Daemon-Process-Priority.milestones.org`: lines 68, 80, 97, 108, 130, 142, 156, 174, 184, 203, 214, 232, 245, 264, 273, 282, 310, 324, 336, 350, 371
  - `milestones/Project-Provider-Runtime-Protocol.milestones.org`: lines 584

### IR-16 `reprobuild-specs`: 4 table rows split into extra cells because a code span contains an unescaped `|`

- Check `table`, 4 findings in 2 files, read at `c40c09c3b9`. Clusters: `rb-from-source-recipes-and-bootstrap`, `rb-prior-art-comparisons`.
- File in: `reprobuild-pm/issues/` (the repository now named reprobuild-pm).
- Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check table --status candidate --repo ~/m/dev/reprobuild-specs --cluster rb-from-source-recipes-and-bootstrap --cluster rb-prior-art-comparisons`
- Evidence:
  - `Tool-Comparisons/tool-devenv-vs-reprobuild.md`: lines 24
  - `recipes/bootstrap/systemd/DEPENDENCY-CLOSURE.md`: lines 183, 200, 201

### Findings that need no new record

- `codetracer-specs` `org-drawer` unclosed: 4 findings, **already recorded** in `ct-pm:issues/2026-10-16-unterminated-property-drawers-in-three-milestone-plans.md`. Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check org-drawer --status candidate --repo ~/m/dev/codetracer-specs --cluster trace-filters-and-recorder-conventions`
- `reprobuild-specs` `link-file-external` code-half-not-landed: 1 finding, **explained by an open issue** in `rb-pm:issues/2026-10-03-windows-32-bit-root-child-without-32-bit-shim-fails-the-command.md`. Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check link-file-external --status candidate --repo ~/m/dev/reprobuild-specs --cluster rb-sandbox-and-io-monitor`
- `reprobuild-specs` `org-drawer` unclosed: 2 findings, **already recorded** in `rb-pm:issues/2026-10-16-unterminated-and-orphan-property-drawer-markers-in-six-plans.md`. Reproduce: `python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --check org-drawer --status candidate --repo ~/m/dev/reprobuild-specs --cluster rb-provider-protocols-and-composition --cluster rb-test-edges-daemons-and-resources | grep 'not closed'`

### Records by repository

| Repository (tracker)       | Records             | Findings |
| -------------------------- | ------------------- | -------: |
| `agent-harbor`             | IR-01, IR-02        |       15 |
| `metacraft-dev-guidelines` | IR-03, IR-04, IR-05 |       12 |
| `metacraft-specs`          | IR-06, IR-07        |       14 |
| `platform`                 | IR-08, IR-09, IR-10 |       18 |
| `reprobuild`               | IR-11, IR-12, IR-13 |       43 |
| `reprobuild-specs`         | IR-14, IR-15, IR-16 |       41 |
| **all**                    | 16 records          |  **143** |

## Limits

- 34 verdicts for 150 candidates; the per-check samples are 2 to 7, so the precision figures are indications. The verdicts were made by the author of the checker; nobody else read them.
- "True" means the text and the commit disagree. It does not say the defect matters, that the fix is a link change rather than a move of the file, or that no private copy of the missing file exists on another branch of the sibling (only `origin/agents` was consulted, and only in clones as fresh as their last fetch).
- Recall was not measured. Links in reference style with an undefined reference, spans crossing lines, Org links other than `[[file:...]]` and HTML `<a href>` are not checked; absolute `/path` links and URLs never are.
- The mainline of a spec repository is its `latest`, of a product repository its `dev`; the snapshots are as old as the refs of `refs-mainline-v2.json` (the oldest read here is `agent-harbor/platform` at 2026-10-14, `agent-harbor` at 2026-10-27, while `origin/agents` of agent-harbor is from 2026-11-26): findings in those repositories may already be repaired on `agents`. The deduplication used `origin/agents` for the issue folders, which is why some of them could be newer than the snapshot.
- `section-ref`, `path-ref` and `front-matter-date` were not re-sampled; only their counts are reported.

## Reproducing

```sh
cd milestones/2026-11-25-Spec-Review-Campaign.data
python3 -I tools/test_spec_lint.py
python3 -I tools/spec_lint.py run --snapshot --unstable agents --master master-table-v2.json --json /tmp/findings-v2.json
python3 -I tools/spec_lint.py compare --old experiment/spec-lint-findings.json --old-master master-table.json \
  --new /tmp/findings-v2.json --new-master master-table-v2.json --json /tmp/compare.json
python3 -I tools/spec_lint.py sample --json /tmp/findings-v2.json --n 7 --seed 20261201 --checks link-file
```

The snapshot commits are immutable, so a re-run gives the same findings and ids as long as the commits named in `refs-mainline-v2.json` stay in the local clones and the local `origin/agents` refs are not fetched (they only decide `promotion-lag`). The `compare` step reads the first run's working-tree files, which moved, to decide a cause class only.
