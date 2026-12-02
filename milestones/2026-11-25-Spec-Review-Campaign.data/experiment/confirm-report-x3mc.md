<!-- cspell:disable -->

<!-- cspell:disable -->

# x3mc filing report (metacraft-specs → metacraft-pm)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (Stage A)

- Owner and tracker: all three documents are in `metacraft-specs`, which was renamed to `metacraft-pm` (as in `precedent/filing-report-metacraft.md`). The tracker is `metacraft-pm/issues/`, a private repository where I have ADMIN. Mainline is `latest`, landed by direct fast-forward push. There are no managed hooks in the clone.
- Clone: `--filter=blob:none`, 1981 commits. `latest` was at `a7b092e`. `git diff --stat 016d0ef8c26e a7b092e` over the three cited files is empty, so the reviewed text is the text at head.
- Duplicate search: I checked the open `issues/` (393 records) and the 108 resolved records extracted from history. I grepped for: pgaudit, Object Lock, Vault Lock, hard cap, Budgets, m0b, KMS, DisableKey, default retention, recovery point, root user. I also checked the BOD-M0b milestone for a planned key attack, policy attack or cap. None was found for F3, F4 or F9. F7 and F8 duplicate open records in `codetracer-pm` (see below).

## Counts

|                       |                                                                |
| --------------------- | -------------------------------------------------------------- |
| Checked               | 10 (two independent checkers, own clones `work/c1`, `work/c2`) |
| Held                  | 1 (F3)                                                         |
| Held in part          | 4 (F1, F4, F5, F9). F1 and F5 are below the bar                |
| Rejected              | 3 (F2, F6, F10), all `already specified: reviewer miss`        |
| Duplicates            | 2 (F7, F8), of open codetracer-pm records                      |
| Filed as provisional  | 3 (F3, F9, F4)                                                 |
| Moved to open         | 1 (F4 → `open (awaiting decision)`, by comparison)             |
| Specs changed         | 0                                                              |
| Plans filed           | 0                                                              |
| Waiting in the ledger | 0 (see the bound question below)                               |

Precision: held / checked = **1/10 = 0.10**. Counting held in part as well: 5/10 = 0.50. Findings that cleared the bar and were filed: 3/10 = 0.30. Severity was lowered for every finding that held: HIGH became medium (F3, F9) or low (F4).

## Per finding

1. **F1, holds in part, below the bar.** The test does tell versions apart from keys. `m0b.py` says an overwrite "is not a loss" and re-reads the original by VersionId. What remains is small: no versionless DELETE (delete marker) is tried, and no text says that readers read by version. This is a proposed correction, not filed.
2. **F2, rejected (reviewer miss).** The owner's decision of 2026-11-19 accepts the master-session limit. The test measures it as `FINDING:` lines and the milestone says so. Only the test's name is broader than its guarantee.
3. **F3, holds → filed provisional.** Session B attacks the vault and recovery-point APIs, never the KMS key a locked copy needs, and its restore runs before any attack.
4. **F4, holds in part → filed, confirmed, `open (awaiting decision)`.** My own comparison strengthened the checker's narrowed version: the creation-only deny binds only the CI apply role, applies run as `OrganizationAccountAccessRole`, and `metacraft-recovery-prod` has no budget. In dollars the exposure is small. The owner approved the spend on a "hard cap" premise.
5. **F5, holds in part, below the bar (stale).** The 18.6 pin is deferred, which the plan discloses. Step 5 was in fact done (infra #2425), but the plan does not say so. The budget is applied in the at-rest apply before Session 0 (infra README), which the plan's "only resource that exists before Session 0" misdescribes. This is a proposed correction, not filed.
6. **F6, rejected (reviewer miss).** The test requires `passed == total` on the AWS target, so a partial run cannot pass, and § 8 records superuser-only suites as a BOD-M1c finding. There is a converse tension: § 5.3's "all eleven ... can be marked passing" may be unreachable.
7. **F7, duplicate.** The finding map routes it to codetracer-pm `2026-11-26-codetracer-ci-ci-checks-never-runs-on-dev-and-pr-93-...` and `2026-11-26-codetracer-ci-new-arch-legs-never-finish-...`, both open and indexed under CIC-4. The claim also misattributes the 24-hour soak placeholder. No evidence was added because those records already carry it.
8. **F8, duplicate** of codetracer-pm `2026-11-26-codetracer-ci-new-arch-skips-usagebilling-integration-silently-when-tigerbeetle-is-not-listening.md`, which is open. The CIC ground rules already forbid treating a missing prerequisite as a skip. Nothing was added.
9. **F9, holds in part → filed provisional.** The checker found it is wider than the root user: any principal that may change the bucket policy can delete the deny and then the default. infra's `DenyDefaultRetentionChange` lists one action. On both targets the test only prints a FINDING for the removed default.
10. **F10, rejected (reviewer miss).** § 6 says "an IAM deny on changing either". infra's source deny includes `logs:PutSubscriptionFilter`. The destination and Firehose live in the recovery account. § 3.2's shorter list is only wording.

## Commits (metacraft-pm `latest`, pushed; `git ls-remote` = `2abc2d5a`)

| Commit    | What                                                                                                                                      |
| --------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `7dd1f3c` | F3 record, provisional: `issues/2026-11-29-back-office-the-vault-lock-test-never-attacks-the-kms-keys-a-locked-copy-needs-to-restore.md`  |
| `2c581b7` | F9 record, provisional: `issues/2026-11-29-back-office-the-object-lock-default-retention-deny-goes-with-the-bucket-policy.md`             |
| `878d531` | F4 record, provisional: `issues/2026-11-29-back-office-the-m0b-hard-cap-only-stops-the-ci-apply-role-creating-databases-and-instances.md` |
| `2048cbd` | F4 confirmed by comparison. The commands and their output are in `## Confirmation`, and the status is now `open (awaiting decision)`      |
| `2abc2d5` | F4: the confirmation now names the rebased commit (`878d531`) instead of the pre-rebase hash                                              |

There was one rebase over an upstream commit (`45c3e42`) before the first push, with no conflicts. Gates: `typos` and `markdownlint-cli2` are clean on the three records (the 5 markdownlint errors are pre-existing and in other files), and `check-editing-residue` and `check-empty-sections` pass. `just check-links` fails with 55 errors, none of them in these files. I did not run the full `just check`. No `--no-verify`, no trailers.

## Spec changes (Stage E): none

- F4 is the only `open` finding, and its fix is the owner's choice between the word and the mechanism (record § Decision needed). An agent does not make that choice, so I left the plan unchanged. **Gap record:** the F4 issue itself.
- **Duplication noted for F4:** the cap is described in four places in the plan (header, § 4.2, § 5.1 step 6, § 7 item 1) and again in infra's `budget.tf` and README. Once the owner decides, the mechanism should be stated once in § 5.1 step 6, and the other places should point to it.

## Proposed corrections to `m0b-rehearsal-and-aws-plan.md` (below the bar; not made)

1. **Status:** "Phase 1 done" should name the exception: § 5.1 step 1 (the 18.6 pin) is deferred to the harness flake bump. Step 5's credentialed plans ran in infra #2425; record that in Phase 1 results.
2. **§ 5.1 step 6:** "This is the only resource that exists before Session 0" contradicts infra's at-rest apply, which also creates keys, the locked vault, the Object Lock buckets and IAM roles.
3. **The "Departures from §3" heading** covers a § 5.1 departure (the 18.6 pin).
4. **§ 3.2's pgaudit row** lists fewer denied actions than § 6 and the infra module (`PutSubscriptionFilter`, log-export changes). Name the rule once, in § 6, and point to it.
5. **§ 5.3** "all eleven ... can be marked passing" does not allow for the suites that § 8 expects to need a true superuser, which the test counts as failures.
6. **The object-store tests** do not say that readers of the audit and backup objects read by version ID, or that a delete marker or a later version counts as tampering.
7. **The test name** `test_pgaudit_sink_cannot_be_disabled_by_the_database_administrator` is broader than what it guarantees after the owner's decision.

## What only a live run or an operator decision can settle

- **F3 (AWS run, Session B):** which key a cross-account RDS copy depends on, and whether each account administrator can disable that key, change its policy or schedule its deletion.
- **F9 (AWS run, Session A step 6):** whether `DeleteBucketPolicy` by the administrator or root, followed by removing the default, leaves new audit-sink objects unretained.
- **F4 (owner decision):** a monitored ceiling (change the word), or a cap that binds every applying principal and both accounts and stops running instances (change the mechanism).
- **Manager decision on the bound:** before this batch the tracker already held 21 provisional records. I counted only this batch's filings against the ten, as rbx-b5 and nmx-b1 did. If "in total" counts the tracker, `7dd1f3c` and `2c581b7` should move to the ledger (friction notes).
- **Manager:** F7 and F8 show that audit reports and finding maps should not be in spec-review clusters.

## Notes

- I ran no online reviews and no `ah ask`. Network use was the clone and fetch of metacraft-pm and read-only `gh api` calls on metacraft-labs/infra (`live`, `b31d8865`) and codetracer-pm. The checkers made the same kind of reads.
- The checker clones `work/c1` and `work/c2` were deleted after the checks. `work/pm` is kept and clean at `2abc2d5`. Since then, other sessions have pushed two more commits, so `latest` is now at `bb17ee4`, and `2abc2d5` is one of its ancestors. The helper lists `work/deleted*.txt` hold only the names of resolved records.
