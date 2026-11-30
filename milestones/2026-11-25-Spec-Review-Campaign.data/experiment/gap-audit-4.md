<!-- cspell:disable -->

# Gap audit 4: round-5 confirmation reports (r5ct, r5mdg, r5rbq, r5mc, r5rb)

Only commits that change a spec are listed. Issue-only commits are not spec commits and are omitted.

| Report | Finding | Spec file                                                                       | Commit   | Gap record                                                                                                                                                                  | Verdict |
| ------ | ------- | ------------------------------------------------------------------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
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

## Non-OK rows

1. r5ct ctfs-3, 072fc210, WEAK. Owner: codetracer-pm (container rule also owned by public codetracer-trace-format-spec).
   Quote: "Gap record for `072fc210`: none is needed. The commit corrects a complexity figure in a design whose status is 'Design - No implementation yet'. It creates no obligation ... The bound on writer memory that remains is a separate design question, entry 4 of `ledger-waiting.json`."
   Why: the leftover unbounded-writer-memory gap lives only in a session ledger file, not in an issue record or milestone.
2. r5rb f3, 2cdccf65, WEAK. Owner: reprobuild-pm (spec), reprobuild (code, install lock).
   Quote: "already planned. ...M6, deliverables 'Resolve exact Remix release ... into a committed install lock' and 'Build and test in isolation before presenting...'. The landed `InstallLockW` has no dependencies field".
   Why: the cited deliverables are generic; none states the new obligation (re-derive the dependency set at the built state and refuse a difference). The record was also closed by the spec commit.

Not stated in any report: r5mc non-spec gap for F3/F4 amendments (not committed, so not rows).

## Per-report counts

| Report | already specified: reviewer miss | already specified: spec lags code        | held | held in part | rejected |
| ------ | -------------------------------- | ---------------------------------------- | ---- | ------------ | -------- |
| r5ct   | not stated (0)                   | not stated (0)                           | 7    | 2            | 1        |
| r5mdg  | 0 (stated)                       | 0 (stated)                               | 5    | 4            | 1        |
| r5rbq  | 0 whole verdicts (parts: C2, O4) | 0 whole verdicts (side finding of O5: 1) | 2    | 8            | 0        |
| r5mc   | 3 (F1, F6, F7)                   | 1 (F2)                                   | 0    | 5            | 5        |
| r5rb   | 3 (f2, f7, f9)                   | 1 (f4)                                   | 2    | 3            | 1 (f0)   |

Note: r5mc and r5rb count "does not hold" including the reviewer-miss and spec-lags items (r5rb's 10 = 2+3+1+4).
