<!-- cspell:disable -->

<!-- cspell:disable -->

# z4mc6 filing report (metacraft-specs → metacraft-pm)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (Stage A)

- **Owner and tracker.** All four documents (`infrastructure/back-office/{metacraft-back-office-database,integration,privacy,reliability}.md`) are in `metacraft-specs`, which is now `metacraft-pm` (as in `precedent/filing-report-metacraft.md`). The tracker is `metacraft-pm/issues/`, in the Markdown record shape of earlier filings. `gh repo view` reports the repository as PRIVATE with ADMIN access. The mainline is `latest`, landed by direct fast-forward push, with no managed hooks in the clone. Private specs are filed only in this private repository.
- **Clone.** `--filter=blob:none`, not shallow, 2007 commits. `latest` was at `f7a8cbc` when the check began. `git diff --stat f297befa600f HEAD` over the four documents and the milestones file is empty, so the reviewed text was the text at head.
- **Duplicate search.** I searched the 410 open records and the 109 resolved records from the deletion ledger, whose blobs I fetched in one batch, for: share_shred, shred, epoch_wrapped, custody, pgBackRest, archive_mode, pg_ls_archive, logical dump, REVEAL_CAP, EXPORT_ROW, reveal, release-checks-required, branch protection, checkpoint, frontier, BOA-M3, quarantine, license_email, Vault Lock, self-hosted. I also searched for plans in `back-office-database.milestones.org` (BOD) and in metacraft-web `dev` `ecd53a0` `specs/Public/BackOffice-Production.milestones.org` (BOA). The search found duplicates for F5, F6 and F7, and plans covering F3, F4 and F12.

## Counts

|                       |                                                                                                       |
| --------------------- | ----------------------------------------------------------------------------------------------------- |
| Checked               | 10 (two independent checkers, each in its own clone, `work/c1` and `work/c2`)                         |
| Held                  | 2 (F2, F5)                                                                                            |
| Held in part          | 4 (F6, F7, F8, plus F1, which is below the bar)                                                       |
| Rejected              | 4 (F3, F4, F9, F12)                                                                                   |
| Duplicates            | 3 (F5, F6, F7) of two open records. Evidence was appended to both                                     |
| Filed as provisional  | 0. Both new records were confirmed before filing, by a comparison and a search, and were filed `open` |
| Moved to open         | 2 (F2, F8)                                                                                            |
| Specs changed         | 1 (F1, `privacy.md`)                                                                                  |
| Plans filed           | 0 (the F1 gap is already planned, see below)                                                          |
| Waiting in the ledger | 0 (`ledger-waiting.json` is empty)                                                                    |

Precision, held divided by checked: **2/10 = 0.20**. Counting held in part as well: **6/10 = 0.60**. Findings that cleared the bar and are new: 2/10 (F2, F8). Every finding that held came in as HIGH, and each was lowered to medium.

## Per finding (rank order)

1. **F1, holds in part, below the bar. Already specified: spec lags code.** Erasure steps 9–10 described only the two-share scheme. The launch scheme `epoch_wrapped` is specified in § Epoch-wrapped subject keys, § Removing the last wrap is an erasure and the `key_shares` table. BOD-M12 builds it on the database side, and BOA-M11 plans the executor. I corrected the text directly (Stage E).
2. **F2, holds.** Filed and confirmed `open`. The manifest says "Every mechanism below is marked against it", yet the recovery objectives, continuous archiving, archive monitoring and the WAL-archive degraded mode prescribe pgBackRest and a customer WAL archive with no profile marking. Dropped from the claim: the request for production evidence of Multi-AZ commit acknowledgement, which BOD-M0b already plans.
3. **F3, rejected: reviewer miss.** integration.md already makes the producer contract a prerequisite ("may not be frozen until ...") and a readiness gate. metacraft-web BOA-M3 plans the producer, and BOA-M4 requires the `producer-contract-deployed` attestation.
4. **F4, rejected: reviewer miss.** integration.md lists the unbuilt checkpoint items and holds `commercial-processing` "not ready until they are". BOD-M15b ("Commercial freshness, what is still open") and BOA-M4 track them.
5. **F5, holds. Duplicate** of `issues/2026-10-27-back-office-codetracer-licence-holder-email-sits-on-a-write-once-row.md`, which is open. privacy.md cites that record itself. I appended evidence: no milestone deliverable takes the fix, and the lookup HMAC survives key destruction.
6. **F6, holds in part. Duplicate** of `issues/2026-10-26-back-office-outbox-and-quarantine-payloads-are-kept-in-the-clear-with-no-bound.md`, which is open. The target design is already in privacy.md, so the defect is that the build diverges from it. The input is narrower than the reviewer's scenario: `ck_import_quarantine_import_kind` admits only `commercial_fact`.
7. **F7, holds in part. Duplicate** of the same record. The two documents do not contradict each other, because the class-C expiry is opt-in. What is missing is the bound, its clock start, the `+expires` declaration and the scope of the maintenance job. The foreign keys that reference `outbox_events` constrain any delete.
8. **F8, holds in part.** Filed and confirmed `open`. `REVEAL_CAP_PER_HOUR`, `EXPORT_ROW_LIMIT` and `EXPORT_ROW_ALERT` occur only in privacy.md, not in the `system_parameters` table that the drift check holds to the seeds. The spec does not say where the counter is kept or how it fails, and no milestone builds the caps. Dropped from the claim: "audit before return", which privacy.md already requires, and concrete values in the spec, which go against the document's rule for parameters.
9. **F12, rejected: reviewer miss.** reliability.md reports "required checks: **No**" and makes `release-checks-required` block every operational profile. BOD-M15b ("Readiness-gate enforcement") and BOA-M18 track the work. The live branch settings match the spec: checker c2 ran `gh api .../branches/latest/protection`, which returned "Branch not protected".
10. **F9, rejected: reviewer miss.** `backup-retention-assessment.md` gives the weekly logical dump a lifetime of "35 days", which matches the epoch estimate. privacy.md already says that any retained copy extends the epoch's wait ("extended, never shortened"). Related: `e85ef0a`, landed by another session while this batch ran, records that the backup estate omits the Vault Lock snapshot copies. That is the part checker c1 left unexamined.

## Commits (metacraft-pm `latest`, pushed; `git ls-remote` = `133e817`)

| Commit    | What                                                                                                                                                                                                       |
| --------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `1e78483` | F2 record, open: `issues/2026-11-29-back-office-reliability-durability-sections-prescribe-self-hosted-mechanisms-the-managed-launch-profile-lacks.md` (comparison script and its output in § Confirmation) |
| `27aef75` | F8 record, open: `issues/2026-11-29-back-office-the-reveal-and-export-caps-are-parameters-the-parameter-table-does-not-hold.md` (search command and its output in § Confirmation)                          |
| `1ef137b` | F6/F7: dated evidence appended to `issues/2026-10-26-back-office-outbox-and-quarantine-payloads-are-kept-in-the-clear-with-no-bound.md`                                                                    |
| `fe8f5db` | F5: dated evidence appended to `issues/2026-10-27-back-office-codetracer-licence-holder-email-sits-on-a-write-once-row.md`                                                                                 |
| `133e817` | F1 spec change: `infrastructure/back-office/privacy.md` § Erasure Execution Sequence, steps 9–10                                                                                                           |

There was one rebase over twelve upstream commits before the first push and one before the second, with no conflicts. None of the upstream commits touched the four cited documents. Gates: `typos`, `markdownlint-cli2` (run under the repository's own configuration), `just check-editing-residue` and `just check-empty-sections` are clean on every changed file. The five markdownlint errors that remain are pre-existing and in other records. I did not run `just check-links` or the full `just check`. No `--no-verify`, no trailers.

**pending push to agents:** none. This batch touches neither agent-harbor nor platform.

## Spec changes (Stage E) and their gap records

- **`133e817`, F1** (spec lags code). Step 9 now makes each key inaccessible by its `custody_scheme`. Under `epoch_wrapped` that means deleting the wraps and recording the key inaccessible in one transaction. Under `two_share` the shred share still goes first, and under `single_custodian` the share is destroyed in step 10. Step 10 says that under `epoch_wrapped` nothing is destroyed per request: the epochs are destroyed on their own schedule. Duplication: the per-scheme rules stay owned by the `key_shares` table and § Epoch-wrapped subject keys, and the steps point to them. **Gap record:** an existing plan. metacraft-web `dev` `ecd53a0`, `specs/Public/BackOffice-Production.milestones.org`, BOA-M11, deliverable "Key destruction for epoch-wrapped custody" ("on erasure: take the subject's erasure lock, record the request on each key, delete the key's wraps, and record it inaccessible, in one transaction"; "schedule an epoch key's deletion once the schema allows it"). The database half is built (BOD-M12: "the launch profile epoch_wrapped and the two-share profile both").
- **F2 and F8 are open, and their specs are not edited.** I am not confident enough to make these edits. The issue records are the gap records.

## Proposed amendments (not made)

1. **reliability.md (F2).** Mark each durability section and degraded-mode row with its profile. Add the managed counterparts: the site-loss recovery point as the snapshot interval and RDS PITR retention, with RDS and AWS Backup telemetry for latest restorable time, snapshot-copy status and age, and Multi-AZ state, and give each its alert and degraded-mode row. Mark the self-hosted text self-hosted. The site-loss RPO is also stated in two places that disagree (§ Two recovery objectives and § Recovery cases on the managed profile). Keep it in the manifest and point to it from there. The same applies to BOD-M15's unmarked deliverables and the database spec's § Acceptance Criteria ("a measured archive objective for site loss").
2. **metacraft-back-office-database.md § The parameters (F8).** Add rows for `REVEAL_CAP_PER_HOUR`, `EXPORT_ROW_LIMIT` and `EXPORT_ROW_ALERT` (owner: security). This has to land with their seeds in `db/schema.sql`, because `check-drift.sh` compares the table with the seeds in both directions, and a table-only edit turns the gate red. In privacy.md § The bounds, name the component that keeps the per-actor count and its fail-closed rule.
3. **Status text in the back-office specs.** Remove the text that records today's state rather than the design. Examples: integration.md "**Not built**: ..." and "a contract this repository is ready to consume and no producer yet emits"; reliability.md's entry-conditions "Holds?" column; privacy.md "today nothing deletes them", "**Erasure treatment not specified** ... (`issues/...`)" and "**Not built here:** ...". Each of these already has an owning milestone item or issue. This text drew F3, F4 and F12 (see the friction notes).

## What only a live run or an operator decision can settle

- **F2 (AWS run, BOD-M0b):** which RDS and AWS Backup signals exist, at what resolution, to replace the archive signals, and what the managed site-loss RPO is.
- **F8 (owner):** who owns the reveal and export caps, their provisional values, and which component enforces them.
- **F5 (owner):** a sidecar for the licence-holder email, or a justified exception. This is the existing record's open question.
- **Manager:** whether the bound counts the tracker or the batch. The tracker already had 30 records containing "provisional". This batch added none, because both new records are open.

## Notes

- I ran no online reviews and no `ah ask`. Network use: clones and fetches of metacraft-pm, and read-only `gh api` reads of metacraft-web `dev` (BOA milestones). The checkers made reads of the same kind. Checker c2 also read the branch-protection and ruleset settings of metacraft-pm `latest`.
- Each checker had five findings in one context. That was forced by the cap of two checkers (see the friction notes).
- Precedent: x3mc filed open records directly when they were measured. I did the same here: each was demonstrated by comparison before its first commit, so no provisional version was ever committed.
