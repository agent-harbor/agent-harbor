<!-- cspell:disable -->

# Gap audit 5: round-6 confirmation reports

Input: confirm-report-r6{rb1,mdg,mc,ct,mc3,rb5}.md. **confirm-report-r6rbq.md does not exist** in the experiment directory (no r6 file with that name; only ct, mc, mc3, mdg, rb1, rb5 are present). It was not audited.

Rule: spec commit needs a named gap record, or evidence none is needed.

## Spec commits (one row each)

| Report | Finding | Spec file                                                                                   | Commit   | Gap record                                                                                                                                                                   | Verdict |
| ------ | ------- | ------------------------------------------------------------------------------------------- | -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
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

(Other commits in r6mc, r6ct, r6mdg, r6rb1, r6rb5 are issue records or evidence additions, not spec commits.)

## Non-OK rows

1. r6mc F3, 81f6abb. Owner: metacraft-pm (the code cited is db/schema.sql; repo of that file not stated separately).
   Quote: "The finding's untested and unscoped remainder is in `ledger-waiting.json` (`F3-remainder`), because the bound blocks filing it". Also: "privacy.md's entry schema still differs from `bo_privacy.journal_entry_fields()`. The spec lacks `journal_epoch` and `destroyed_shred_handles`... I did not reconcile this". The new text is evidenced as matching code, but the remaining obligations (entry carries no scope, no test over an epoch-wrapped key, schema/code drift) sit only in a run-local ledger file, not an issue record or milestone.
2. r6mdg 9, e3771d2. Owner: metacraft-pm (STP4 milestone); pins live in metacraft-github-actions.
   Quote: "STP4 compares version strings, and the last three pins all report 0.2.38, so a version check cannot tell them apart". The named plan item would not detect the drift the spec edit relies on. Also amendment 5 leaves the dated "checked 2026-11-28" status paragraph in the spec.
3. r6mdg 4, f4d481f. Owner: metacraft-github-actions (setup-dev-env) and metacraft-dev-guidelines (spec).
   Quote: "setup-dev-env has a `sibling-strategy` input with a `repro-lock` path that resolves siblings through `repro develop --all` instead of `clone-siblings`... This looks like the spec lagging the code." The new text says clone-siblings is the one cloning component, which the report itself suspects is untrue for that path; not checked, not filed.

## Per-report counts

| Report | Checked                       | Held               | Held in part       | Rejected              | already specified: reviewer miss | already specified: spec lags code |
| ------ | ----------------------------- | ------------------ | ------------------ | --------------------- | -------------------------------- | --------------------------------- |
| r6rb1  | 10                            | 0                  | 2 (f1, f3)         | 8 (all reviewer miss) | 8                                | 0                                 |
| r6mdg  | 10 (5 checked + 5 duplicates) | 1 (f6)             | 4 (f1, f2, f4, f9) | 0 stated              | 1 (part of f9)                   | 1 full (f4) plus part of f9       |
| r6mc   | 10                            | 4                  | 5                  | 1 (F9)                | 1                                | 1 (F3, in part)                   |
| r6rbq  | report absent                 | -                  | -                  | -                     | -                                | -                                 |
| r6ct   | 10                            | 5 (all duplicates) | 2                  | 3 (f1, f2, f10)       | 1 (f1)                           | 1 (f10)                           |
| r6mc3  | 10                            | 2                  | 3                  | 5                     | 4 (F1, F2, F3, F9)               | 0                                 |
| r6rb5  | 9                             | 2                  | 2                  | 5                     | 4 (F01, F02, F05, F08)           | 1 (F07)                           |

Notes: r6mdg counts f4 both as "holds in part" and as "spec lags code" (overlap, as the report states). r6rb1 lists f1/f3 as the only partial holds; the "5 duplicates" are not rejections.
