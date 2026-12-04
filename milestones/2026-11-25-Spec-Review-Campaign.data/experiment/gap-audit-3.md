<!-- cspell:disable -->

# Gap audit 3 (round 4 and re-batches), 2026-11-29

Scope: confirm-report-r4*(9), y4* (5), z4ap10. confirm-report-y3rb15.md does not exist in the experiment directory; not audited.
Rule: spec commits need a named gap record, or evidence none is needed. Only spec commits get rows (record/plan commits are not spec commits).

## Table (one row per spec commit)

| Report | Finding  | Spec file                                  | SHA       | Gap record                                                                                                                             | Verdict | Owner repo                                     |
| ------ | -------- | ------------------------------------------ | --------- | -------------------------------------------------------------------------------------------------------------------------------------- | ------- | ---------------------------------------------- |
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

No spec commits (no rows): r4rbx, y4rb9, z4ap10.

## Non-OK rows

- r4mc fb3bbce WEAK (metacraft-pm): gap names an existing milestone item, but the report says "The rail adapter is not in this repository and was not read." Code half of the "never re-send past unknown" rule is unchecked. Also: "Plans filed 0 ... the F1 gap is already planned (BOD-M15b)".
- No MISSING rows. Notes (not verdicts): y4ah8 says "All five commits" pending but lists four (e19cdd613, 47e6a4a42, 2dc64359b, 4f60eb59e); fifth not stated. r4ap1 5912521ce has no milestone: "no milestone plans the implementation" (issue record counts under the rule). Several reports propose, not make, removal of status riders from specs (r4rb5, r4rb9, y4mc5, y4ah8 Session-Lifecycle history sentence).

## Verdict-subtype counts (reviewer miss / spec lags code)

- r4ah1 1 / 0
- r4ap1 0 / 0
- r4ct1 1 (F4, "mostly") / 1 (F2)
- r4ct13 0 / 1 (F0)
- r4mc 0 / 1 (F7)
- r4mdg 1 (part of F7) / 0
- r4rb1 6 / 1
- r4rb5 3 / 0
- r4rbx 2 / 0 (partial: F2 soundness claim reviewer miss; F5 "spec lags code, in part")
- y4ah8 4 / 0
- y4ap9 0 / 1 (F4)
- y4ct13 0 / 0 outright (two halves, #4 and #9, "spec lags code/plan")
- y4mc5 1 / 1
- y4rb9 4 / 1
- z4ap10 6 / 0

## Pending push to agents (local only, HOLD)

- r4ah1 (agent-harbor, branch r4ah1): f33efb822, 7cc4241a8, 54fcef230, 367a673e6, 59244064d, b416646e1, 8b2b950d8
- r4ap1 agent-harbor: 5912521ce, 10343e6d0, 2a6658390, 3170c71f2
- r4ap1 platform: 2551eb0, 88aae34, a418add, 1f4ce71, d47a954, f39cbe2
- y4ah8 (agent-harbor): e19cdd613, 47e6a4a42, 2dc64359b, 4f60eb59e (report says five)
- y4ap9 (platform): c53f461, a2d155c, 522532c, 468ae52, d2b082b, c0c04c7, c60da20
- None: r4ct1, r4ct13, r4mc, r4mdg, r4rb1, r4rb5, r4rbx, y4ct13, y4mc5, y4rb9, z4ap10
