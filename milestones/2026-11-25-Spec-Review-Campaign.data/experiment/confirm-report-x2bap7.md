<!-- cspell:disable -->

# Report: batch x2bap7 (agent-harbor/platform), 2026-11-29

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- Every `file_first` document is in `agent-harbor/platform` (`specs/Platform-Commercial.md`, plus `Enterprise-Control-Plane.md` for one edit). F10 also cites agent-harbor `specs/Glossary.md`. Platform is INTERNAL (`gh repo view`: visibility INTERNAL, permission ADMIN), and agent-harbor is INTERNAL too. The tracker is platform's own `issues/` on `agents` (Markdown records), as in `precedent/filing-report-ah-platform.md`. Nothing went to a public repository.
- Fresh clone with full history (`git clone --filter=blob:none -b agents`, `is-shallow-repository` = false, 785 commits) in `work/platform`. The two checkers had their own worktrees (`work/chk1`, `work/chk2`, detached at `dcc1fbe`). Both are removed.
- `specs/Platform-Commercial.md` is identical at the bundle commit `9c49f36` and at the head `dcc1fbe`.
- One push, by fast-forward: `dcc1fbe..bd222db` on `agents`. `git ls-remote` shows `bd222dbc64`. The pre-push hook ran without `--no-verify`, but **nothing ran**: `repro check --mode=pre-push` reports "not a workspace; nothing to enforce". All six commits touch docs only (friction note 4).

## Counts

|                                               |                                                                                                                           |
| --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| Findings in `file_first`                      | 10                                                                                                                        |
| Duplicates                                    | 2: F2 and F4 (existing provisional records). F8 was also a duplicate in part                                              |
| Checked by an independent checker             | 8 (F1, F3, F5–F10)                                                                                                        |
| Held as written                               | 6 (F1, F5, F7, F8, F9, F10)                                                                                               |
| Held in part                                  | 2 (F3, F6)                                                                                                                |
| Rejected                                      | 0                                                                                                                         |
| Precision (held in full or in part ÷ checked) | 8/8 = 1.00. Held as written: 6/8 = 0.75                                                                                   |
| Severity                                      | Checkers rated every finding lower than the review did (1 CRITICAL and 7 HIGH became 1 high and 7 medium; F5 stayed high) |
| Filed as provisional                          | 0 (bound already reached: 7 `provisional` and 3 `provisional (awaiting decision)` = 10)                                   |
| Filed `open`, demonstrated by comparison      | 5 (F1, F3, F5, F7, F9). F5 is `open (awaiting decision)`                                                                  |
| Specs changed                                 | 3 commits (F1, F3, F7)                                                                                                    |
| Plans filed                                   | 0 new milestone files. The gap records are the open issue records (see below)                                             |
| Waiting in the ledger (`ledger-waiting.json`) | 4: F6, F8b (the retry-payload half), F10, F3b (the remainder of F3)                                                       |

## Per finding

| #   | Finding (short)                                                          | Verdict                                                                                                                                                                                                                                                                                                                        | Outcome                                                                                                                                                                                           |
| --- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| F1  | Intent and dimension rows reference their parent by id alone             | holds (contradiction with § 6 "Schema-level tenant integrity", medium)                                                                                                                                                                                                                                                         | filed open `606acf1` → spec `edba34b` → record `bd222db`                                                                                                                                          |
| F2  | Ledger/Stripe agreement does not prove the period is complete            | duplicate of `issues/2026-11-28-invoice-finalization-holds-cannot-see-usage-facts-billing-has-not-received.md`                                                                                                                                                                                                                 | evidence `a25efaf`                                                                                                                                                                                |
| F3  | Producer sequences per subscription, consumer per organization           | holds in part. The checker's correction: the S2-at-version-1 leg is a spec-only contradiction, because `enqueue_projection` already counts per organization. The replacement-subscription ordering and the missing row to lock on first checkout are read only                                                                 | filed open `606acf1` (the contradiction) → spec `1a728dc` → record `bd222db`; the remainder is in the ledger as F3b                                                                               |
| F4  | Expired reservation releases money already spent                         | duplicate of `issues/2026-11-28-an-expired-variable-cost-reservation-returns-its-budget-while-upstream-may-still-spend-it.md`                                                                                                                                                                                                  | evidence `a25efaf`                                                                                                                                                                                |
| F5  | A failed billing close does not block the cutover                        | holds (contradiction, high; the saga is implemented and `close_billing` never calls Stripe or ah-billing)                                                                                                                                                                                                                      | filed `open (awaiting decision)` `606acf1`; no spec edit                                                                                                                                          |
| F6  | PITR can erase the lifetime delivery receipt                             | holds in part. The checker's corrections: the receipt wording is in § 5 "Usage Reporting", and § 7a does disable destructive workers until operator approval. What holds: nothing names the financial workers or the billing DB in that barrier, and aggregate reconciliation cannot attribute which fact landed (gap, medium) | ledger                                                                                                                                                                                            |
| F7  | Whole-minute rounding per slice; "same transaction" across two databases | holds (medium)                                                                                                                                                                                                                                                                                                                 | filed open `606acf1` → spec `12c855f` → record `bd222db`                                                                                                                                          |
| F8  | Send-time seat counts lose history; a retry can change its payload       | holds (design, medium)                                                                                                                                                                                                                                                                                                         | the lost-history half is added as evidence (`a25efaf`) to `issues/2026-11-28-seat-additions-and-removals-have-no-specified-proration-charge-or-credit.md`; the retry half is in the ledger as F8b |
| F9  | Three billable BYOS meters have no Stripe path                           | holds (medium; the code forwards BYOS rows with no catalog binding)                                                                                                                                                                                                                                                            | filed open `606acf1`; no spec edit                                                                                                                                                                |
| F10 | A granting user is not a unique payer                                    | holds (gap, medium; `BillingSubjectDirectory` maps one user to one subject)                                                                                                                                                                                                                                                    | ledger                                                                                                                                                                                            |

Each verdict is in `checks.json`, and the checkers' raw answers with verbatim quotes are in `checks/chk1.json` and `checks/chk2.json`.

## Records and spec changes (platform `agents`, pushed)

| Commit    | What                                                                                                                                                                                                           |
| --------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `606acf1` | five new records (F1, F3, F5, F7, F9), each with its comparison command and output                                                                                                                             |
| `a25efaf` | dated round-2 evidence on the F2, F4 and seat-proration (F8) records                                                                                                                                           |
| `edba34b` | spec F1: `subscriptions UNIQUE (org_id, id)`; `usage_ledger UNIQUE (tenant_id, ledger_id)` (ECP § 5.2); composite FKs on `subscription_change_intents` and `usage_ledger_dimensions`                           |
| `1a728dc` | spec F3: § 5 "Webhook Events": the sequence is "assigned per organization"                                                                                                                                     |
| `12c855f` | spec F7: the § 6 segment comment writes accruals through `usage_fact_outbox` (R3), and rounding applies to the segment's cumulative runtime, with a straddling minute billed in the period in which it started |
| `bd222db` | the F1, F3 and F7 records name their spec commits and remaining gaps (status `open (spec amended at …, not yet reviewed by the owner; …)`)                                                                     |

**Gap record per spec commit:**

- `edba34b`: the record `issues/2026-11-29-two-billing-tables-reference-their-parent-row-by-id-alone-…` § "2026-11-29: specification amended, remaining gap". `crates/ah-billing/migrations/postgres/20260922000001_genesis.up.sql:161` still has the single-column FK, and a new migration is owed.
- `1a728dc`: no code change is needed. The code already matches: `crates/ah-billing/src/projection.rs:108`, "Next version = current max + 1 (monotonic per org)", over `billing_projection_outbox WHERE org_id = $1`.
- `12c855f`: the record `issues/2026-11-29-executor-accrual-advances-…` § "remaining gap", plus the existing plan, `Platform-Commercial.milestones.org` "Minute-grain billing gate (RELEASE BLOCKER …)" (tests pending). The segments table is the existing `issues/2026-11-28-the-executor-accrual-sweep-has-no-billing-segments-…`.

No status says `Approved`. `Platform-Commercial.md` carries no status, and ECP says "Status: Draft". No edit adds history wording. DRY: the F1 edit makes the "MUST equal usage_ledger.tenant_id" comment a constraint, not a second statement of it. The F7 rounding unit sits in the accrual comment, and the "Billing increments" bullet keeps the rounding rule itself.

## Proposed amendments (not made)

- **F5** (`Decision needed` in its record): answer 1. A billing close that cannot complete holds the saga before purge, while access revocation and executor termination stay immediate. Remove "Other operator-action failures (a billing close that cannot complete) still do not block the cutover." Then `org_deletion.rs` holds the job at the billing step and cancels through ah-billing. This is not edited because the owner must choose between it and erasure on schedule.
- **F9**: add the three billable BYOS meters to § 5 "Stripe Objects Mapping" and to the reporter's list. State in the BYOS section that a BYOS managed executor's host minutes are billed as `byos_managed_executor_minutes` and not also as `executor_minutes`. This is not edited because I am unsure the double-count rule is the owner's intent.
- **F6, F10, F8b, F3b**: these are design changes the review proposed: name billing workers in `quarantine_restore`; bind the payer organization at consent; persist the outbound true-up body; use one per-organization lock and an effective-subscription rule. Each waits for its record.

## What only a live run or an operator decision can settle

- **Decision:** F5 (does a failed billing close hold purge?).
- **Bound:** the 10 provisional records already in `issues/`. Nothing in the ledger can be filed until some are confirmed or closed.
- **Live runs:** the behaviour tests in each record's § Confirmation: composite-FK rejection (F1); deletion with a failing billing client (F5); slicing invariance and redelivery (F7); a BYOS session through the reporter (F9). The ledger items also need live runs: a billing-DB restore (F6), a retried true-up (F8b), a multi-organization grant (F10) and replacement subscriptions (F3b).

## Other observations

- I re-read every quote in the records at `dcc1fbe`, and every command in a record was run there and its output pasted. I corrected one output (the case-insensitive `byos` grep) before committing.
- Friction notes are in `friction-notes-x2bap7.md`:
  1. truncated titles in `candidates.json`;
  2. the bound was already full;
  3. there is no `specs/Spec-Writing.md` in platform;
  4. the pre-push gate is a no-op;
  5. the guide does not say where the split-off half of a finding goes when the bound is full;
  6. the checkers saw the fix text.
- No `ah ask`, no browser review, no build or test run. The tools I fetched were `nix run nixpkgs#prettier`, used with agent-harbor's `.prettierrc.json`, and one `gh api` read of agent-harbor `specs/Glossary.md` at `0949f7841e` for the checker.
