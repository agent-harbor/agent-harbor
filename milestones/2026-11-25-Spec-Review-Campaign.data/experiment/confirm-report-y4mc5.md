<!-- cspell:disable -->

# Report: batch y4mc5 (metacraft-specs, cluster bod-core-design)

Date 2026-11-29. Eight `file_first` findings, `deferred` empty. All five cited documents are under `infrastructure/back-office/` in `metacraft-labs/metacraft-pm` (formerly metacraft-specs). They were unchanged between the snapshot `f297bef` and the head `33c4301` I read.

## Stage A: where things went

- The spec repository and the tracker are the same: `metacraft-pm` (private, ADMIN, `gh repo view`). Branch `latest`, plain fast-forward push. Records go in `issues/` in the tracker's own Markdown with a header table (precedent `filing-report-metacraft.md`, sibling r3nmx). These are `.md` records, so I did not run `ah lint`.
- Full clone (2003 commits, no blob filter). I also cloned `metacraft-web` with `--filter=blob:none`, read only, to check the console code and the BOA plan. No hook is installed in the clone (the `.pre-commit-config.yaml` is not installed and only checks added binaries). Nothing was bypassed, and no commit has a trailer.
- Nothing was pushed to agent-harbor or platform, so the HOLD did not apply. **Pending push to `agents`: none.**

## Stage B: verdicts (`checks.json`)

Two independent checkers worked in their own worktrees and saw only the finding text. I re-read every decisive quote myself.

| #   | Finding                                            | Verdict                                                                                                                                                                                                                                                                                                   | Outcome                                                         |
| --- | -------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| 1   | Console contradicts the Stripe single-writer rule  | **holds in part**. § 7's "Stripe APIs for deep-link validation, object refresh, and Connect/transfer operations" contradicts D6. Correction: transfers belong to the payout executor's rail credential, not billing, and that exposes a second contradiction, D6 vs the executor's `stripe_transfer` rail | filed open (awaiting decision); spec fixed for the console half |
| 2   | Standby replicas have no bounded erasure retention | **does not hold**. Standbys serve no queries, promotion "fails closed" unless the standby holds every acknowledged commit, and the replay gate holds any new primary (reliability.md § Two standbys; privacy.md § The Erasure Journal)                                                                    | not filed                                                       |
| 3   | Database cannot authenticate the human actor       | **already specified: reviewer miss**. schema.md: "It does not establish who supplied that identity"; the reliability.md threat model accepts the compromised-Core case                                                                                                                                    | not filed, no edit                                              |
| 4   | Logical-dump restore not covered                   | **does not hold**. The watermark-vs-journal-head readiness gate applies whatever the restore came from (privacy.md gate 2); `durability.py` exercises pg_dump/pg_restore                                                                                                                                  | not filed                                                       |
| 5   | Supplier backup retention has no upper bound       | **holds in part**. The supplier row does carry 35 days ("As above"). Narrowed to: the estate ("Every copy is listed") has no row for the Vault Lock snapshot copies that reliability.md requires in two accounts, and no document gives their retention                                                   | filed open (awaiting decision)                                  |
| 6   | Terms approval does not bind the whole package     | **duplicate** of two open 2026-11-24 records, which § 5.4 already marks **Open.**                                                                                                                                                                                                                         | evidence added to the existing record                           |
| 7   | Discrepancy adjudication is an unbuilt workflow    | **already specified: spec lags code**. partner-finance.md specifies the reconciliation decisions and the write-off, schema.sql builds them and test_settlement.sql tests them. The console's "does not exist yet" is stale                                                                                | spec fixed, no issue                                            |
| 8   | Implementation evidence missing                    | **does not hold**. It is about the review bundle: schema.sql, commands/, tests/, mutations.tsv, vault/ and the readiness files are all in the repository, and "no migrations/" is what db/README.md prescribes                                                                                            | not filed                                                       |

## Counts

- Checked 8. Held as written 0. Held in part 2 (1, 5). Stale text held 1 (7, "spec lags code"). Duplicates 1 (6). Rejected 4: 2, 4 and 8 do not hold; 3 is a reviewer miss. Reasons are above.
- Precision, counting findings that held and cleared the bar (1, 5, 7) over findings checked: 3/8 = 0.375. Counting the duplicate too: 4/8 = 0.50. Held exactly as written: 0/8.
- Filed as provisional 0. Filed and moved to open 2: both were shown by a comparison of the documents and filed straight as `open (awaiting decision)`, with the commands and output in Evidence. Specs changed 2. New plans filed 0 (every spec commit has an existing gap record, listed below). Waiting in the ledger 0 (`ledger-waiting.json` is `[]`). Back-office provisional records stay at 5. The tracker as a whole holds 26 (see friction on the bound's scope).

## Commits (metacraft-pm `latest`, all pushed; `origin/latest` = `8d7cad1`)

| Commit               | What                                                                                                                                                |
| -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `a09db9e`            | record `issues/2026-11-29-back-office-the-console-and-the-payout-executor-each-reach-stripe-past-d6s-single-credential-holder.md` (finding 1)       |
| `e85ef0a`            | record `issues/2026-11-29-back-office-the-backup-estate-omits-the-vault-lock-snapshot-copies-and-no-document-bounds-their-retention.md` (finding 5) |
| `d85e34e`            | evidence added to `issues/2026-11-24-back-office-a-terms-notice-exception-is-not-approved-and-the-change-package-has-no-store.md` (finding 6)       |
| `f370e93`            | spec: `metacraft-staff-back-office.md` § 7, the console calls no Stripe API (finding 1)                                                             |
| `3f07fa2`            | spec: `metacraft-staff-back-office.md` § 5.5, the discrepancy queue takes reconciliation decisions (finding 7)                                      |
| `5b09313`, `8d7cad1` | record 1 marks its console half resolved by `f370e93` (the second commit fixes the hash after the rebase)                                           |

### Gap record for each spec commit

- `f370e93` (§ 7): the code already matches. In metacraft-web `agents` `3ee6794`, `process_harness.nim` gives `STRIPE_SECRET_KEY` only to metacraft-billing and CodeTracer CI, and `startBackOffice` gets none. The only Stripe key in the back-office sources is the reconciliation verifier's, D6's exception. The open part, who makes a `stripe_transfer` call, is record `a09db9e` (awaiting decision), and the executor itself is planned in BOA-M8.
- `3f07fa2` (§ 5.5): the database half is built (`bo_finance.payout_reconciliation_decisions`, `db/tests/test_settlement.sql`; BOD-M15b "[X] Build the reconciliation decision history over the findings"). The rest is already planned: the command is BOD-M13's reconciliation module (`back-office-database.milestones.org`, BOD-M13 outstanding item "Settle what a reconciliation decision's entry is about…"), and the console is metacraft-web `specs/Public/BackOffice-Production.milestones.org` BOA-M8 deliverable "remittance reconciliation with every finding dispositioned" (on `dev` `ecd53a0` and `agents` `3ee6794`).

## Proposed amendments (not made)

- backup-retention-assessment.md, Standby row: "a delete replicates within seconds" overlooks the optional one-hour delayed standby. This is a correction below the bar (from the check of finding 2).
- The same document has history and status text in its normative table ("Two entries below were wrong because…", "**Not yet built**"). It should be rewritten to the ideal design, with the clone pipeline's status moved to its milestone. I left this out because it is not this batch's finding.

## Only an operator or a live run can settle

1. Record `a09db9e`: whether the executor holds a transfer-scoped Stripe key, which D6 would then name as an exception (A, proposed), or whether `stripe_transfer` goes through metacraft-billing (B).
2. Record `e85ef0a`: the retention of the Vault Lock copies, decided with counsel (COUNSEL-08). Then BOD-M0b verifies it on the production account.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE
