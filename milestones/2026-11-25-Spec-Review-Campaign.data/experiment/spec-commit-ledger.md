<!-- cspell:disable -->

# Spec-commit ledger: every audited spec commit with its gap record and verdict

Assembled from the eight audits (`gap-audit-1.md` to `gap-audit-8.md`, same directory). Each audit reads one batch of
confirmation reports; each row is one spec commit. Verdicts: OK (a named gap record or documented evidence that none is
needed), WEAK (mentioned without a path or milestone item), MISSING (nothing). Every WEAK row was later fixed by a
gap-record session (`confirm-report-gap-record-fix*.md`) except `9bbae6a5`, which is the owner's convention to settle.

## Totals by audit

| Audit | OK  | WEAK | MISSING |
| ----- | --- | ---- | ------- |
| 1     | 29  | 2    | 0       |
| 2     | 27  | 1    | 0       |
| 3     | 21  | 1    | 0       |
| 4     | 9   | 2    | 0       |
| 5     | 6   | 3    | 0       |
| 6     | 2   | 1    | 0       |
| 7     | 5   | 1    | 0       |
| 8     | 5   | 1    | 0       |
| all   | 104 | 12   | 0       |

## Audit 1

```text
| Report | Finding       | Spec file                                                                     | Spec commit | Gap record or evidence                                                                                                                                     | Verdict      |
| ah-b2  | #2 Glossary   | agent-harbor specs/Glossary.md                                                | a64344747   | Report: "the code already agreed" (no-gap); record 4f2e8b139 deleted in the same commit                                                                    | OK           |
| ah-b2  | #9 Google 401 | agent-harbor specs/Remote-LLM-Proxy-Google-Logins.md, ...Account-Selection.md | 00dd98f8e   | issues/2026-11-29-a-google-login-401-...-never-retry-it.org (fd62feafa), restated as divergence in 79a928ab0                                               | OK           |
| ah-b4  | F01           | agent-harbor specs/Scheduled-Tasks.md                                         | 77ac19dc9   | "F01's code already conforms (`Runner::dispatch_claimed_run`), so there was no gap to plan"                                                                | OK           |
| ahp-b1 | ADM-5         | platform Enterprise-Admin-Console runbook A5                                  | f2665ad     | milestone plan: test added to EAC-1 (5e62359)                                                                                                              | OK           |
| ahp-b1 | BIL-4         | Platform-Commercial.md section 6                                              | af7a21e     | milestone plan: commercial plan deliverable (71f0537)                                                                                                      | OK           |
| ahp-b1 | BIL-1         | Platform-Commercial.md section 6                                              | 3b43901     | new provisional gap record (9c1fe4b)                                                                                                                       | OK           |
| ahp-b2 | #9            | platform Marketing/Product-One-Pagers.md, .Closed.md, Website-IA.md           | 224da9c     | "Gap filed: none. Nothing is built or published from these pages"                                                                                          | OK           |
| ahp-b4 | F01           | platform Review-Methodology.md, Platform-Architecture-Map.md                  | a57c071     | record issues/2026-11-29-the-seam-bundle-is-built-only-from-reported-externals-....md; "gap recorded 686fcf0"                                              | OK           |
| ahp-b4 | F03           | platform Platform-Architecture-Map.md section 5                               | 68efb7c     | "gap recorded 686fcf0"; "Remaining gap: none in code"                                                                                                      | OK           |
| mdg-b1 | F2            | metacraft-dev-guidelines policies/branching-policy.md                         | cff5b37     | dated entry appended to metacraft-pm issues/2026-10-01-merge-only-promotions-lack-a-final-branch-synchronization-path.md (6108989)                         | OK           |
| ct-b1  | S1            | codetracer-pm Seek-Based-CTFS-Reader.md 5.6.2-5.6.3                           | f943fed8    | milestone: CTFS-Keyed-Families CKF-6a gains FollowFileSource::is_finalized (d99a52f1)                                                                      | OK           |
| ct-b1  | S2            | same, 5.6.2, 5.6.3, 5.6.6                                                     | 09befce6    | "CKF-6a already plans the S2 implementation (FollowFileSource rescan and attach)"                                                                          | OK           |
| mc-b1  | F0            | metacraft shared-database spec, new 7.4                                       | f80a608     | "F0 needs no implementation work: schema.sql already enforces it"                                                                                          | OK           |
| mdg-b2 | F01           | metacraft-dev-guidelines cross-repo-builds.md 3                               | 6fe47b9     | milestone: CI-Test-Coverage.milestones.org (named in the counts table)                                                                                     | OK           |
| mdg-b2 | F07           | ci-shared-dev-env.md 1                                                        | 3f9b8db     | "The implementation was already right, so only the policy was wrong"                                                                                       | OK           |
| mdg-b2 | F09           | ci-workflow-standards.md                                                      | c9fb7a5     | "no gap left", yet a non-conforming repo is named                                                                                                          | WEAK (above) |
| mc-b2  | api4          | metacraft-api-gateway.md                                                      | d9d131c     | record ...refusal-for-an-organisation-the-principal-is-not-a-member-of.md (88dbd6e), "implementation remains"; test planned in API-M4r                     | OK           |
| mc-b2  | pp5           | partner-program-resellers.md                                                  | bdde35c     | record ...reseller-dunning-is-worded-reseller-wide... (3c072b8), "billing and BOA-M14b remain"                                                             | OK           |
| rb-b2  | F4            | reprobuild-pm spec/CLI/watch.md, why.md, README.md                            | 6b09ff91    | rewritten record ...repro-watch-takes-its-watched-set-from-cache-evidence-that-measure-none-turns-off.md, provisional code half                            | OK           |
| rb-b2  | F7            | spec/store/copy.md                                                            | 0fde66bc    | existing record 2026-11-12-repro-store-copy-misses-references-embedded-in-binaries-... (evidence 9247137a)                                                 | OK           |
| rb-b4  | 4             | spec/Home-Profile-Resource-Lifecycle.md                                       | 294c2d1d    | "No gap issue or plan was filed, because the code already does what the corrected text says"                                                               | OK           |
| rb-b5  | P5            | spec/Project-Composition-And-Edge-References.md                               | ee045158    | P5 record ...build-reference-to-a-project-outside-uses..., gap section 24cd512a                                                                            | OK           |
| nsg-b1 | F9            | spec/RunQuota-Shared-Memory-Structures.md                                     | b30b9d81    | F9 record ...sm-4-promises-a-bounded-wait-... (403dc918, b0458ed0)                                                                                         | OK           |
| rb-b6  | #7            | store write protocol spec                                                     | 67dfea61    | "no issue filed"; code is on agents only, promotion to dev routine                                                                                         | OK           |
| rb-b6  | #8            | workspace-lock gate test design                                               | 1960e70a    | gap issue d151e664 (mainline-sync... workspace-lock-dependencies)                                                                                          | OK           |
| rb-b6  | #2            | dotfiles-replacement test design                                              | af7e8b63    | record 95bef998, open via 3244c87a (implemented gate has the same gap)                                                                                     | OK           |
| rb-b7  | ws4           | spec/CLI/sync.md                                                              | a5e7ebfe    | gap issue ...mainline-sync-ignores-a-failed-abort-... (a0402d3c)                                                                                           | OK           |
| rbx-b5 | 3             | Config-Architecture 6.2 item 3                                                | cdf5c5a5    | see above                                                                                                                                                  | WEAK         |
| rbx-b5 | 8             | disko spec, new 5.4                                                           | ba24dbfd    | issues/2026-11-29-the-installed-initramfs-is-the-live-medium-s-not-one-built-from-...md                                                                    | OK           |
| ros-b1 | F6            | spec/ReproOS-Installer-PRD.md 7.2, 7.3                                        | 83545b24    | record ...installer-wipes-the-disk-named-by-a-kernel-device-name... re-pointed (5d6290e3)                                                                  | OK           |
| rbx-b2 | S4+P1         | spec/Elevation-And-Privileged-Operations.md, Windows-System-Resources.md      | e2cdd346    | issues/2026-11-29-infra-apply-runs-every-action-edge-before-the-live-state-resources-it-depends-on.md (f00fc860, 6e281a9d): "The gap ... is the R1 record" | OK           |
```

## Audit 2

```text
| Report         | Finding         | Spec file (repo)                                                | Commit     | Gap record / evidence                                                                                     | Verdict |
| r2bah-b1       | F4              | specs/Agent-Messaging-and-Presence-Adapters.md (agent-harbor)   | e99bb07fa  | no-gap: grep for fetch_install in crates/adapters prints nothing                                          | OK      |
| r2bah-b1       | F8              | specs/Task-Orchestration-SDK.md (agent-harbor)                  | a23fd53cf  | no-gap for examples; open issue 2026-11-29-the-native-planning-strategy-closes-milestones-... .org        | OK      |
| r2bap-b1       | #0              | specs/Operator-Console-PRD.md (platform)                        | c9ec5c2    | Enterprise-Control-Plane.milestones.org M17 + new pending test; issue 79275f0                             | OK      |
| r2ct-b1        | n=3             | seek-based reader spec (codetracer-pm)                          | 275ca63d   | no-gap (code matches); n=3 record 2026-11-29-the-seek-based-reader-design-restates-... for remaining work | OK      |
| r2ct-b1        | n=9             | trace-files spec 9.2 (codetracer-pm)                            | 1c9f3fad   | "none needed, since the code already matches" (db-backend trace_reader.rs)                                | OK      |
| r2io-b1        | 1               | io-mon transport spec (io-mon)                                  | 4330441    | reprobuild-pm issues/2026-11-12-lf-7-a-torn-insert-...                                                    | OK      |
| r2io-b1        | 6               | io-mon transport spec (io-mon)                                  | ac6c565    | none needed, nim-shm-gset code evidence                                                                   | OK      |
| r2io-b1        | 7               | io-mon transport spec (io-mon)                                  | 643bc85    | none needed, code evidence + test named                                                                   | OK      |
| r2io-b1        | 6               | io-mon-lossless spec (reprobuild-pm)                            | c66d7692   | none needed, same code evidence                                                                           | OK      |
| r2mc-b1        | F8              | infrastructure/partner-program-launch-runbook.md (metacraft-pm) | afdb75a    | milestone BOA-M18 in metacraft-web BackOffice-Production.milestones.org                                   | OK      |
| r2mdg-b1       | ci-build-nix 5  | policies/ci-workflow-standards.md (metacraft-dev-guidelines)    | cc04ea6    | metacraft-pm issues/2026-11-29-the-s3-artifact-mirror-key-... "Gap from the policy to the implementation" | OK      |
| r2mdg-b1       | branching 5     | how-to-promote-agents-to-dev (metacraft-dev-guidelines)         | e8c9bf8    | none needed: no script implements the steps (grep)                                                        | OK      |
| r2rb-b1        | F9 side finding | spec/CLI/allow.md (reprobuild-pm)                               | e656692e   | none needed, directory_trust.nim matches                                                                  | OK      |
| r2rb-b1        | F9              | Tool-Comparisons/tool-direnv-vs-reprobuild.md (reprobuild-pm)   | b1225a1a   | see above                                                                                                 | WEAK    |
| r2rb-b13       | F9              | RunQuota-Shared-Memory-Structures.md (reprobuild-pm)            | 9a1a2a5c   | none needed, publisher.nim/readSlot match                                                                 | OK      |
| x2bah6         | F06/F08         | Fleet-Session-Archive.md (agent-harbor)                         | 21c5cad48d | issues/2026-11-29-a-sessions-events-conversation-and-recording-routes-... .org                            | OK      |
| x2bap7         | F1              | Enterprise-Control-Plane.md (platform)                          | edba34b    | issues/2026-11-29-two-billing-tables-reference-their-parent-row-by-id-alone-...                           | OK      |
| x2bap7         | F3              | Platform-Commercial.md (platform)                               | 1a728dc    | none needed, projection.rs:108                                                                            | OK      |
| x2bap7         | F7              | Platform-Commercial.md (platform)                               | 12c855f    | issues/2026-11-29-executor-accrual-advances-... + Platform-Commercial.milestones.org minute-grain gate    | OK      |
| x3ap17         | F06             | contracts/11-Schedule-B (platform)                              | c2eb0e3    | issues/2026-11-29-schedule-b-computes-... ; Platform-Commercial.milestones.org blocker                    | OK      |
| x3ap17         | F07             | specs/Tenant-Data-Moves.md (agent-harbor)                       | dfb3bd39fc | issues/2026-11-29-a-tenant-move-can-delete-source-data-... .org (no milestone plans it; record says so)   | OK      |
| x3ct12         | F7              | Native-Target-Recognition.md (codetracer-pm)                    | 3f98b102   | Native-Target-Recognition.milestones.org NTR-4                                                            | OK      |
| x3ct12         | F4              | Launcher-Recorder-Compatibility-Tests.md (codetracer-pm)        | 9cd774ca   | same NTR-4 item                                                                                           | OK      |
| x3ct12         | F4              | Cross-Repo-Test-Catalog.md (codetracer-pm)                      | 30d80962   | same NTR-4 item                                                                                           | OK      |
| x3ct12         | F6              | Architecture/UI-Bundle-And-Endpoints.md (codetracer-pm)         | fc38725a   | none needed, codetracer 3794d9ff9                                                                         | OK      |
| x3ct12         | F10             | runbooks/packaging/runquota.md (repo not stated)                | 090d6543   | none needed, reprobuild 65c0158bd                                                                         | OK      |
| r3ap-b23       | F3 pt 2         | WebUI-Task-Details-Page.md (agent-harbor)                       | 3357e41d4f | none needed, createAuthAwareFetch matches                                                                 | OK      |
| r3ap-batch-001 | F5              | ah-lib workflow templates (agent-harbor)                        | 1281895a2  | none needed, templates are the implementation (grep)                                                      | OK      |
| Report         | spec lags code   | reviewer miss               |
| r2bah-b1       | 0                | 1 (F7)                      |
| r2ct-b1        | 3 (1,2,5)        | 1 (6)                       |
| r2io-b1        | 1 (6)            | 1 (9)                       |
| r2mc-b1        | 1 (F8)           | 2 (F4,F7)                   |
| r2mdg-b1       | 0                | 1                           |
| r2rb-b1        | 1 (F9)           | 1 (F7)                      |
| r2rb-b13       | 1 (F9)           | 0                           |
| r2rbx-b1       | 0                | 1 (F09, "in Stage E terms") |
| x2bah6         | 0                | 2 (F02,F04)                 |
| x3ct12         | 4 (F4,F6,F7,F10) | 1 (F1)                      |
| x3mc           | 0                | 3 (F2,F6,F10)               |
| x3rb           | 0                | 7                           |
| x3ros          | 0                | 1 (#10)                     |
| r3ap-batch-001 | 0                | 2 (F1,F10)                  |
```

## Audit 3

```text
| Report | Finding  | Spec file                                  | SHA       | Gap record                                                                                                                             | Verdict | Owner repo                                     |
| r4ah1  | F5       | specs/Durable-Execution-State-and-HA.md s4 | 8b2b950d8 | milestones/Durable-Execution-State-and-HA.milestones.org M16 (2 items + test added in same commit)                                     | OK      | agent-harbor                                   |
| r4ap1  | F03      | specs/Tenant-Data-Moves.md step 7          | 5912521ce | F03 record 10343e6d0 "remaining gap"; no milestone                                                                                     | OK      | agent-harbor                                   |
| r4ap1  | F09      | contracts/17-Schedule-H... s7              | 2551eb0   | F09 record f39cbe2 "remaining gap"                                                                                                     | OK      | platform                                       |
| r4ap1  | F06 side | contracts/06-BAA.md s3.3                   | 88aae34   | none needed: citation fix, "no code reads it"                                                                                          | OK      | platform                                       |
| r4ct1  | F8       | spec Trace-Artifacts.md s5.1               | 0ac2ccb2  | none needed: code matches (blocktracer c120e4ef static_export.nim, engine_transport.nim); ranged path = CTFS-Lazy-Seekable-Coverage M7 | OK      | codetracer-pm                                  |
| r4ct13 | F0       | CTFS-Binary-Format.md s2.15.6              | f5cd2658  | none needed: code matches (trace-format-nim 937ba4a)                                                                                   | OK      | codetracer-pm                                  |
| r4ct13 | F6       | CTFS-Binary-Format.md s2.4                 | 1bf6d956  | milestones/CTFS-Keyed-Families.milestones.org CKF-5 new item                                                                           | OK      | codetracer-pm                                  |
| r4mc   | F1       | back-office/partner-finance.md             | fb3bbce   | BOD-M15b (dispatch journal item) + reliability.md Tests                                                                                | WEAK    | metacraft-pm                                   |
| r4mdg  | F3       | ci-shared-dev-env policy s3                | 89a7e9d   | pm record 2026-11-29-the-shared-dev-env-example-matrix... "Gap from policy to implementation"                                          | OK      | metacraft-dev-guidelines (gap in metacraft-pm) |
| r4mdg  | F8       | repo-requirements policy                   | 24a2782   | none needed: text now matches CI Workflow Standards line 751                                                                           | OK      | metacraft-dev-guidelines                       |
| r4rb1  | F3       | RunQuota-Host-Configuration.md preamble    | 6fdec9a8  | none needed: code matches (runquota 41718e4 userEndpoint/hostWideEndpointDir)                                                          | OK      | reprobuild-pm                                  |
| r4rb5  | F10      | CLI/check.md, CLI/pull.md                  | 2d363a2c  | none needed for these two (code matches); other 4 pages: record 2026-11-29-six-cli-pages...                                            | OK      | reprobuild-pm                                  |
| y4ah8  | F5       | specs/Session-Lifecycle.md                 | 47e6a4a42 | F5 record (rewritten in 4f60eb59e); code gap named (types.rs liveness, session.rs)                                                     | OK      | agent-harbor                                   |
| y4ah8  | F4       | specs/Credentials-Management.md Placement  | 2dc64359b | F4 record (rewritten in 4f60eb59e); grep shows no admission owner in code                                                              | OK      | agent-harbor                                   |
| y4ap9  | F2       | Platform-Commercial.md s5                  | 522532c   | F2 record + milestone item "R4 - Split access dunning from resource dunning"                                                           | OK      | platform                                       |
| y4ap9  | F3       | Platform-Commercial.md openrouter          | 468ae52   | F3 record + milestone deliverable (corrected in d2b082b)                                                                               | OK      | platform                                       |
| y4ap9  | F4       | Platform-Analytics.md                      | c0c04c7   | none needed: code matches (token_metering.rs, ah-platform-analytics lib.rs, PM0/PM1 [X])                                               | OK      | platform                                       |
| y4ct13 | #4       | Noir-Studio.md s4.3                        | b9d5ca1b  | none needed: code matches (project_store.nim); liveness half = Noir-Studio NS2                                                         | OK      | codetracer-pm                                  |
| y4ct13 | #9       | Noir-Studio.md s8                          | 7d2750ca  | existing NS9a test item; no wallet code yet (NS7a)                                                                                     | OK      | codetracer-pm                                  |
| y4ct13 | #10      | Native-Target-Recognition (s5.2, s6.2)     | c6a1135e  | milestones/Native-Target-Recognition NTR-3 extended in same commit                                                                     | OK      | codetracer-pm                                  |
| y4mc5  | F1       | metacraft-staff-back-office.md s7          | f370e93   | none needed: code matches (metacraft-web 3ee6794); open part = record a09db9e, BOA-M8                                                  | OK      | metacraft-pm                                   |
| y4mc5  | F7       | metacraft-staff-back-office.md s5.5        | 3f07fa2   | BOD-M15b [X], BOD-M13 item, BOA-M8 deliverable                                                                                         | OK      | metacraft-pm                                   |
```

## Audit 4

```text
| Report | Finding | Spec file                                                                       | Commit   | Gap record                                                                                                                                                                  | Verdict |
| r5ct   | ctfs-3  | codetracer-pm spec/Trace-Files/Seek-Based-CTFS-Reader.md (§9.12, §6.2)          | 072fc210 | none named                                                                                                                                                                  | WEAK    |
| r5mdg  | 10      | metacraft-dev-guidelines policies/ci-workflow-standards.md                      | 3844838  | none named; checked by running recipe                                                                                                                                       | OK      |
| r5mdg  | 7       | policies/ci-shared-dev-env.md                                                   | 1b82547  | code already matches (setup-dev-env/action.yml @648b34c); test-with-dev-env.yml planned in metacraft-pm issue 2026-11-29-the-shared-dev-env-example-matrix-...md Gap item 2 | OK      |
| r5mdg  | 2       | policies/ci-workflow-standards.md                                               | 0bad157  | metacraft-pm issues/2026-11-29-the-standard-ci-template-captures-no-log-file-...md, section "Gap from the policy to the implementation" (0067d63)                           | OK      |
| r5mc   | F2      | metacraft-pm infrastructure/back-office/metacraft-back-office-database.md (D24) | b98c949  | none needed; db/schema.sql triggers already match (8 BEFORE INSERT row triggers, none deferred)                                                                             | OK      |
| r5rb   | f3      | reprobuild-pm Remix-Protocol (lock dependencies derived at write)               | 2cdccf65 | milestones/ReproOS-Remix-Protocol-And-Registry.milestones.org M6                                                                                                            | WEAK    |
| r5rb   | f8      | reprobuild-pm CLI/clean.md                                                      | d134d800 | none needed; output_cleanup.nim already removes opaque outputs                                                                                                              | OK      |
| r5rb   | f4      | reprobuild-pm Named-Lock-Files §1.2                                             | 461ac781 | none needed; NLF-M3 landed (PR #85), tests exist                                                                                                                            | OK      |
| r5rbq  | C2      | RunQuota-Protocol §Encoding                                                     | 8e3cffb9 | none needed; runquota fc6b698 plus test on dev and agents                                                                                                                   | OK      |
| r5rbq  | O5 side | RunQuota-Observation-Store `executions`                                         | 683e96c1 | none needed on agents; dev still stores none, reaches dev through RQE-M10/RQE-M16 promotion (item not named precisely)                                                      | OK      |
| r5rbq  | O1      | RunQuota-Observation-Store (Capture completeness, Implementation Status)        | 2a58800d | reprobuild-pm issues/2026-11-29-a-daemon-backed-run-is-stored-complete-with-zero-drops-whatever-the-daemon-lost.md (07cacf20, open)                                         | OK      |
| Report | already specified: reviewer miss | already specified: spec lags code        | held | held in part | rejected |
| r5ct   | not stated (0)                   | not stated (0)                           | 7    | 2            | 1        |
| r5mdg  | 0 (stated)                       | 0 (stated)                               | 5    | 4            | 1        |
| r5rbq  | 0 whole verdicts (parts: C2, O4) | 0 whole verdicts (side finding of O5: 1) | 2    | 8            | 0        |
| r5mc   | 3 (F1, F6, F7)                   | 1 (F2)                                   | 0    | 5            | 5        |
| r5rb   | 3 (f2, f7, f9)                   | 1 (f4)                                   | 2    | 3            | 1 (f0)   |
```

## Audit 5

```text
| Report | Finding | Spec file                                                                                   | Commit   | Gap record                                                                                                                                                                   | Verdict |
| r6rb1  | f3      | reprobuild-pm Remix-Protocol I-2                                                            | f6602c8a | issues/2026-11-29-remix-pre-commit-validation-runs-the-candidate-generation-which-i-2-does-not-allow-and-no-boundary-confines.md, section "Spec resolution and what remains" | OK      |
| r6mc   | F3      | metacraft-pm infrastructure/back-office/privacy.md (Erasure Journal, Readiness steps 10-11) | 81f6abb  | none named; evidence code matches (db/schema.sql replay_journal_entry, verify_and_advance_erasure_watermark)                                                                 | WEAK    |
| r6ct   | 4       | codetracer-pm CTFS-Binary-Format.md 2.15.1                                                  | 5c35d735 | issue 2bbc6c00 (2026-11-29-the-per-seal-log-comparison-reads-one-log-...md) plus milestones/CTFS-Keyed-Families.milestones.org CKF-5                                         | OK      |
| r6ct   | 10      | codetracer-pm Legacy-CTFS-Format-Cleanup.md                                                 | a1159adf | none needed; code matches (native-recorder origin/dev beb55a53c, agents 5dd000ebf; RS-M1b complete; RS-M0 plans the rest)                                                    | OK      |
| r6mdg  | 9       | metacraft-dev-guidelines ci-shared-dev-env 3.3                                              | e3771d2  | none needed for text; STP4 in metacraft-pm milestones/Single-Tool-Pins.milestones.org                                                                                        | WEAK    |
| r6mdg  | 4       | metacraft-dev-guidelines ci-shared-dev-env 3.2                                              | f4d481f  | none needed; code matches (setup-dev-env/action.yml l.98-106, 695-706); missing test-with-dev-env.yml owed by an existing pm issue                                           | WEAK    |
| r6mdg  | 2       | metacraft-dev-guidelines ci-workflow-standards "No CI on agents"                            | 88c2abd  | reprobuild-pm milestones/Push-Gateway-Wiring-And-Policy.milestones.org PG-8, PG-11, PG-17                                                                                    | OK      |
| r6mc3  | -       | no spec commits ("Specs changed 0")                                                         | -        | -                                                                                                                                                                            | n/a     |
| r6rb5  | F07     | reprobuild-pm RunQuota-Host-Configuration.md option table                                   | 1bd1e155 | none needed; runquota agents 6fcfed3 nix/host-config.nix l.236-298                                                                                                           | OK      |
| r6rb5  | F05     | reprobuild-pm RunQuota-Memory-Caps.md Design/macOS                                          | 0608bfd7 | none needed; runquota memory_cap.nim defaultMemoryCapMode                                                                                                                    | OK      |
| Report | Checked                       | Held               | Held in part       | Rejected              | already specified: reviewer miss | already specified: spec lags code |
| r6rb1  | 10                            | 0                  | 2 (f1, f3)         | 8 (all reviewer miss) | 8                                | 0                                 |
| r6mdg  | 10 (5 checked + 5 duplicates) | 1 (f6)             | 4 (f1, f2, f4, f9) | 0 stated              | 1 (part of f9)                   | 1 full (f4) plus part of f9       |
| r6mc   | 10                            | 4                  | 5                  | 1 (F9)                | 1                                | 1 (F3, in part)                   |
| r6rbq  | report absent                 | -                  | -                  | -                     | -                                | -                                 |
| r6ct   | 10                            | 5 (all duplicates) | 2                  | 3 (f1, f2, f10)       | 1 (f1)                           | 1 (f10)                           |
| r6mc3  | 10                            | 2                  | 3                  | 5                     | 4 (F1, F2, F3, F9)               | 0                                 |
| r6rb5  | 9                             | 2                  | 2                  | 5                     | 4 (F01, F02, F05, F08)           | 1 (F07)                           |
```

## Audit 6

```text
| Report | Checked | Held           | Held in part                     | Rejected                                                             |
| r7ct   | 10      | 2 (s3-3, s5-4) | 5 (s5-1, s5-2, s5-3, s5-5, s3-1) | 3 (s3-4 does not hold; s3-2 spec lags code; s3-5 reviewer miss)      |
| r7rb   | 10      | 0              | 2 (F02, F04)                     | 8 (F01, F03, F06, F08, F09, F10 reviewer miss; F05, F07 do not hold) |
| Report | Finding       | Spec file                                             | Commit    | Gap record                                                                                                                                                 | Verdict | Test note    |
| r7ct   | s3-3          | MCR-Snapshot-Lockstep-Soundness.md sec 3.1/3.2        | cb35255f  | none named; evidence "code already matches" (memo says "Nothing here is built yet"; only lockstep code, ct_cli lockstep_diff_cmd.nim, is replay-vs-replay) | WEAK    | says nothing |
| r7ct   | s3-2          | MCR-Bootstrap-Determinism.md sec 1A.8.3/1A.8.4, sec 9 | 21319116  | none needed; evidence "code already matches" (bootstrap_stub_windows/stub.asm line 1058 on agents, 1012 on dev)                                            | OK      | says nothing |
| r7rb   | F02 side part | ReproOS-Add-On-Mode.md sec 10.5                       | 412169a2f | none needed; evidence "code already matches" (own_profile.repointEngine etc. from ec92b5b8d3 on agents)                                                    | OK      | says nothing |
```

## Audit 7

```text
| report | finding | spec file                                                         | commit   | gap record                                                                                                                                                                                                                | verdict | test note                                                                                              |
| r9ct   | F4      | codetracer-pm spec/.../Seek-Based-CTFS-Reader.md                  | 80bc6de4 | Code already matches (codetracer db-backend reads values.dat). Remaining doc work (chunk size 1024) is in the existing issue 2026-11-29-the-seek-based-reader-design-restates-the-record-layouts-...md, addendum 93ab2577 | OK      | `no test`: each fix is a document edit                                                                 |
| r9ct   | F6      | codetracer-pm MCR-Linux-Instruction0.md                           | 16fd3466 | None needed: code matches on codetracer-native-recorder agents (66eb59c8a, 5b06d52a5, 67ca248be), with gates test_scan_unproven_syscalls_decided_linux and test_li0_5_declared_data_in_gaps_linux. Not yet on dev         | OK      | names tests (gates exist)                                                                              |
| r9ct   | F8      | codetracer-pm MCR-Replay-Result-Feeding.md                        | 2c00ccf8 | Existing plan milestones/MCR-Cross-Mode-Replay.milestones.org XMR-CM2 and XMR-CM4 (planned)                                                                                                                               | OK      | `no test`: contradiction between specs, document edit                                                  |
| r9mc   | G4 (F4) | metacraft-pm privacy.md, Erasure Journal gate 3                   | 21a8e1a  | None needed: bo_privacy.replay_journal_entry (db/schema.sql line 10831) already implements step 10. Open design gap is the G4 record 72b69c4                                                                              | OK      | `no test`: upstream_erasure_actions does not exist, nothing to pin. Record carries a test plan         |
| r9mc   | G7 (F7) | metacraft-pm handoff-manifest.md REQ-SEARCH-D22                   | 22b9932  | G7 record issues/2026-11-30-back-office-the-separate-search-projection-instance-...md (a98f91b, open)                                                                                                                     | OK      | `no test`: fix is a plan entry and a document correction; the instance needs deployment infrastructure |
| r9rb   | F01     | reprobuild-pm ReproOS-Cloud-Image-Threat-Model.md section 3 row 4 | a8f8da16 | "None needed" (text now matches code). The underlying gap is only KG-10 inside the spec                                                                                                                                   | WEAK    | `no test`: document edit                                                                               |
| report | checked | held              | held in part                | rejected                              | reviewer miss                   | spec lags code                                          |
| r9ct   | 10      | 3 (F1, F3, F7)    | 6 (F2, F4, F5, F8, F9, F10) | 0 whole findings                      | 0                               | 1 (F6)                                                  |
| r9ct4  | 9       | 0                 | 3 (#2, #3, #7)              | 6 (#1 does not hold, 5 reviewer miss) | 5 (#4, #5, #6, #8, #9)          | 0                                                       |
| r9mdg  | 10      | 2 (1, 8)          | 7 (2, 3, 5, 6, 7, 9, 10)    | 1 (4)                                 | 0                               | 0                                                       |
| r9rbq  | 10      | 0                 | 9                           | 1 (F9)                                | 0                               | 0                                                       |
| r9mc   | 10      | 0                 | 3 (F3, F4, F7)              | 7                                     | 7 (F1, F2, F5, F6, F8, F9, F10) | 0                                                       |
| r9rb   | 10      | 3 (F03, F06, F07) | 3 (F01, F04, F09)           | 4                                     | 4 (F02, F05, F08, F10)          | 0 (F04 KG-11 bullet lags code, but F04 is held in part) |
```

## Audit 8

```text
| Report | Finding                                     | Spec file                                                                                   | Commit   | Gap record                                                                                                                                            | Verdict | Test note                                                                                 |
| r10ct  | #9                                          | codetracer-pm MCR-OS-Simulation-Regimes.md s1A.4                                            | 7126ac97 | none needed: code already matches (recorder agents a3a863e9 routeReplayMode); missing arms planned as XMR-CM2 in MCR-Cross-Mode-Replay.milestones.org | OK      | no test: document edit; existing test_replay_mode_dispatch_xmr_cm1.nim covers it          |
| r10rb  | f2                                          | runquota Linux classification list + protocol capReached definition (exact file not stated) | d2965793 | none needed: code matches (runquota agents f31d608 memoryCapVerdict)                                                                                  | OK      | none needed: tested at t_memory_cap_linux.nim:409                                         |
| r10rb  | f5                                          | cloud-image-tm, KG-11 (exact file not stated)                                               | 9bbae6a5 | milestones/ReproOS-Cloud-Images.milestones.org M1 + M2 tasks, commit b8adf766                                                                         | WEAK    | no test: security weakness, reproos is public (exploit); plan items state the test        |
| r10rb  | f6                                          | cloud-image-tm, KG-10 owner line (exact file not stated)                                    | 58a518e1 | existing plan item: M1 deliverable 5 (d921de9c)                                                                                                       | OK      | pending test named: test_cloud_metadata_with_an_invalid_identity_signature_enrolls_no_key |
| r10rbq | F4 sub-claim                                | RunQuota-Protocol-And-Client-Libraries.md "Nested bridges"                                  | 95e18373 | none needed: code matches (runquota agents 70ffa4f parentHolds)                                                                                       | OK      | no test: document edit                                                                    |
| r10rbq | F8 (found while checking; not a finding id) | Test-Designs/RunQuota-Basic-Acquire.md "Failure Semantics"                                  | f1a9d999 | none needed: code matches (runquota_cli_support.nim acquire, OS-4)                                                                                    | OK      | no test: document edit                                                                    |
```
