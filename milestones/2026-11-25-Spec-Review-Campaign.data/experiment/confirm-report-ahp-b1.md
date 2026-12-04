<!-- cspell:disable -->

# Confirmation report: batch ahp-b1 (agent-harbor/platform)

Date 2026-11-28. Tracker: `agent-harbor/platform`, `issues/` on branch `agents`. The repository is INTERNAL; I checked that myself with `gh repo view`, and I have push access. The cited documents are all platform specs, and nothing private went to a public repository. I worked from a full-history clone (`--filter=blob:none`) at `agents` = `ccef306`. The reviewer had read `f505866` (`dev`). In every cited passage the text is the same at both commits (only line numbers moved). Pushes were plain fast-forwards: `ccef306..316c4b5` (records) and `316c4b5..9c1fe4b` (spec, plan and gap changes).

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

| Measure                                            | Count                                                                                                                                      |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| Findings checked                                   | 10 (all of `file_first`; `deferred` untouched)                                                                                             |
| Held                                               | 9 (ADM-1, ADM-2, ADM-3, ADM-4, ADM-5, BIL-2, BIL-3, BIL-4, BIL-5)                                                                          |
| Held in part                                       | 1 (BIL-1)                                                                                                                                  |
| Rejected                                           | 0                                                                                                                                          |
| Duplicates                                         | 0 (open and resolved records searched: `grep -il` + `git log --all -G` over `issues/`, 18 terms)                                           |
| Held but not filed (already in a plan)             | 1 (ADM-4)                                                                                                                                  |
| Filed as provisional                               | 6 from the batch (ADM-1, ADM-2, ADM-3, BIL-2, BIL-3, BIL-5, the last as `provisional (awaiting decision)`), plus 1 gap record from stage E |
| Filed open (confirmed by comparison before filing) | 3 (ADM-5, BIL-1, BIL-4)                                                                                                                    |
| Moved provisional → open                           | 0 (see friction notes: the three comparisons ran before filing)                                                                            |
| Specs changed                                      | 3 commits (one per open finding); each closes its record                                                                                   |
| Plans changed / gaps filed                         | 2 plan verifications added, 1 gap issue filed                                                                                              |
| Waiting in the ledger                              | 0 (`ledger-waiting.json` is empty: 7 provisional now in the tracker, under the bound of 10)                                                |

**Precision:** 9 held out of 10 checked = **0.90**, or 1.00 if the partly held finding counts. Every finding was HIGH in the review. Every independent checker lowered it to `medium`, mostly because the specified feature is not built yet: migration, the R3 outbox, the seat true-up and reservation callers. The review's severities are therefore inflated, although the findings themselves held.

## Per finding

| ID    | Check verdict (kind)                | Disposition                                                                                                                                                                              | Record commit |
| ----- | ----------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------- |
| ADM-1 | holds (gap)                         | provisional: cold migration has no write fence or watermark after export                                                                                                                 | `8dd2965`     |
| BIL-1 | holds in part (stale)               | open by comparison. The spec text holds; "bills zero" does not hold for the code, because `run_accrual_sweep` already accrues against a watermark. Closed by spec change `3b43901`       | `a604079`     |
| ADM-2 | holds (gap)                         | provisional: live re-home has no exclusive lease handoff                                                                                                                                 | `4384887`     |
| BIL-2 | holds (gap)                         | provisional: invoice holds cannot see undelivered or reference-held usage                                                                                                                | `45844a6`     |
| ADM-3 | holds (gap)                         | provisional: imported orgs admit ordinary logins while `sso_enforced` is held off (contrary to ECP E1)                                                                                   | `f035afe`     |
| BIL-3 | holds (design)                      | provisional: an expired reservation returns budget still being spent. The checker also found that the code drops a late commit (`AlreadyFinalized`)                                      | `6e5bfdf`     |
| ADM-4 | holds (gap)                         | **not filed**: already planned as agent-harbor `milestones/Hosted-Tenant-Isolation.milestones.org` M10 (`blocked`, owner decision; quoted in `checks.json`). The runbook itself links it | none          |
| BIL-4 | holds, corrected to a contradiction | open by comparison: § 6 keys the true-up as "org + billable count" and § 5 Idempotency keys it as `{…}:{intentId}`; nothing orders true-ups. Closed by spec change `af7a21e`             | `087124f`     |
| ADM-5 | holds (contradiction)               | open by comparison: A5 says triggering a reset logs out every device, but A2 and the handlers revoke only on completion. Closed by spec change `f2665ad`                                 | `017e7c1`     |
| BIL-5 | holds (gap)                         | provisional (awaiting decision): mid-term seat proration, charge and credit; three options and a proposal under `## Decision needed`                                                     | `b7fd9dc`     |

Formatting commit for all nine records: `316c4b5` (prettier and markdownlint; no change to content).

## Spec and plan changes (stage E), all on `agents`

- `f2665ad` docs(runbook): A5 now contains a compromise with force sign-out (an org `owner`/`org_admin` runs it from Enterprise-Admin-Console § 6.4; support does not, because `ah_maintenance` is SELECT-only). It then verifies containment from metadata, and only afterwards recovers the credential (reset for password accounts, IdP for SSO-only accounts). It deletes the ADM-5 record.
- `5e62359` docs(ecp-plan): adds `test_eac_force_signout_revokes_sessions_and_refresh_families` to EAC-1. Force sign-out was already a deliverable there but nothing verified it; this is the gap from today's state, where no force-signout exists in `crates/`.
- `af7a21e` docs(commercial): the § 6 seat true-up now uses the § 5 intent key (the membership change as the intent), is serialized per subscription item, and sends the count read at send time. It deletes the BIL-4 record.
- `71f0537` docs(commercial-plan): adds `test_seat_true_up_keyed_by_membership_change_and_never_regresses` to the single seat-charge model deliverable, which already plans the unbuilt reporter.
- `3b43901` docs(commercial): § 6 billing segments now accrue while open, against a per-segment `accrued_through_at` watermark, and never across an invoice-period boundary. It deletes the BIL-1 record.
- `9c1fe4b` docs(issues): new provisional gap record (`low`, divergence) for the remaining difference: the sweep has no segments table and splits accruals at top-of-hour, not at the invoice period.

No edited text carries history or mentions the review. Neither edited spec carries a status line that I changed. The Enterprise-Admin-Console status `Draft` is untouched.

## Proposed amendments I did not make (not confident, or the finding is not yet confirmed)

- BIL-1: the review also proposed applying per-minute rounding cumulatively from the start of the run, not per accrual batch. That claim was not part of what the checker upheld, and the code bills seconds, so I did not write it into § 6.
- ADM-5: a support-run, user-wide revocation for accounts with no org admin able to act. Today's text sends that case to escalation (D). Whether support should get an audited write path (JIT plus two-person approval) is an operator decision.
- ADM-1, ADM-2, ADM-3, BIL-2, BIL-3: each record's "Expected" or "Suggested direction" is the proposed spec amendment. They stay proposals until the findings are confirmed.

## What only a live run or an operator decision can settle

- **Operator decisions:** BIL-5 (seat proration policy); ADM-4 (agent-harbor M10: who may release a blocked org deletion, and on what evidence); ADM-3's proposed quarantined admission (it changes the M2 functional test's expectation).
- **Live runs, once code exists:** ADM-1, ADM-2 and ADM-3 need the migration orchestrator and importer (M2/M4/M6, all pending) and the Incus two-site harness. BIL-2 needs the R3 outbox/inbox and the hold evaluator, neither built.
- **Can be confirmed now:** BIL-3. `crates/ah-platform-api/src/variable_cost_reservations.rs` exists, so a PostgreSQL integration test can drive reserve → expire → reserve → late commit today. It was not run here: no heavy build was in scope, and confirming is a separate session's job.
- The stage-E gap record (`9c1fe4b`) depends on whether subscription billing anchors fall on the hour. That was not checked.

## Gates and deviations

- `repro check --mode pre-push` printed "not a workspace; nothing to enforce … pre-push gate is a no-op". **I did not count it as passed.** I ran the repository's own Markdown hooks by hand as substitutes, using the parent checkout's configs: prettier 3.8.3 and markdownlint-cli2 0.21.0, 0 errors on every changed `.md`. `ah lint` passed on the two `.milestones.org` files, with one warning at `Platform-Commercial.milestones.org:1955` that predates this batch. cspell was not run. `specs/Platform-Commercial.md` already fails `prettier --check` at `ccef306`, so I left its formatting alone. No hook exists in the clone; nothing was bypassed and `--no-verify` was not used.
- Sub-agent cap: I read it as at most two running at once, not two agents in total. I ran ten fresh checkers, one finding each, in two working copies (`checkers/A`, `checkers/B`). None saw the answers or another finding. One BIL-4 checker started a pickaxe search across all branches; it timed out and was stopped by the agent, and no process was left behind (checked with `ps`).
- I read agent-harbor `origin/agents` (`061ffb0a03`) read-only in the operator checkout, with `git show`, for M10 and `Spec-Writing.md`. Nothing was fetched or written there.
- The clones `repos/platform` (23 MB), `checkers/A` and `checkers/B` (34 and 42 MB) are left in place for the manager. `/home` is 99% full (47 GB free).
- Ledger files: `checks.json` (every verdict, its quotes and the disposition), `ledger-waiting.json` (empty), `friction-notes-ahp-b1.md` (6 entries).
