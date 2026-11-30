<!-- cspell:disable -->

# Gap-record audit 2 (rounds 2 and 3 confirm reports)

Audited: 21 reports (r2*, x2*, x3*, r3*). 14 list spec commits (28 commits); 7 list none
(r2bah-b14, r2rbq-b1, r2rbx-b1, x3mc, x3rb, x3rbq, x3ros). Commits as the reports state them; nothing verified against git.
Result: 27 OK, 1 WEAK, 0 MISSING.

## Non-OK row

- r2rb-b1, F9, b1225a1a, reprobuild-pm `Tool-Comparisons/tool-direnv-vs-reprobuild.md`: report says
  "Gap record: none needed. It maps to already-specified commands ... The implementation of `repro shell hook` was not verified".
  No-gap evidence is stated, but one row is unverified. Owner: metacraft-labs/reprobuild-pm (code half: reprobuild).

## Table

| Report         | Finding         | Spec file (repo)                                                | Commit     | Gap record / evidence                                                                                     | Verdict |
| -------------- | --------------- | --------------------------------------------------------------- | ---------- | --------------------------------------------------------------------------------------------------------- | ------- |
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

## Verdict-subtype counts (reports not listed have 0 and 0)

| Report         | spec lags code   | reviewer miss               |
| -------------- | ---------------- | --------------------------- |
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

Totals: spec lags code 11; reviewer miss 23. Subtype also used loosely in r2bah-b14 (F10 "describes the ideal design", unlabelled).
