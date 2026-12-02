<!-- cspell:disable -->

<!-- cspell:disable -->

# Report: batch r5mc3 (metacraft-specs, cluster bod-partner-finance)

> Manager-only. It names private paths in the private `metacraft-pm`. Nothing was written to any public repository.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (Stage A)

- Every cited document (`infrastructure/back-office/partner-finance.md`, `infrastructure/partner-program-ledger-and-settlement.md`, `infrastructure/partner-program-mechanics.md`, `legal/open-questions.md`) is in `metacraft-specs`, now named `metacraft-pm` (private; `gh` viewer permission ADMIN). Its issues go in its own `issues/`, in the tracker's Markdown shape (precedent `filing-report-metacraft.md`). The implementation (`infrastructure/back-office/db/`) is in the same repository.
- Fresh clone with `--filter=blob:none` and full history (2045 commits) at `latest` `dc08943`. The bundle's commit `133e817` is an ancestor. `git diff 133e817 dc08943` does not touch the cited documents.
- Duplicate search: `grep -ril` over `issues/` at the tip, and `git log -p -- issues` over the whole history (after a bulk fetch of the missing blobs), for 21 terms per finding (listed in the records).

## Counts

|                                                   |                                                                                                                   |
| ------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| Checked (file_first)                              | 10                                                                                                                |
| Held                                              | 8 (F1, F2, F3, F4, F6, F7, F8, F10)                                                                               |
| Held in part                                      | 1 (F9)                                                                                                            |
| Rejected                                          | 1 (F5: `already specified: reviewer miss`)                                                                        |
| Duplicates (evidence added to an existing record) | 2 (F2, F10)                                                                                                       |
| Filed as provisional                              | 4 (F3, F4, F6, F9)                                                                                                |
| Moved to open in Stage D                          | 3 (F1 and F8 `open (awaiting decision)`, F7 `open`)                                                               |
| Specs changed                                     | 1 commit (F9, part A)                                                                                             |
| Plans filed                                       | 0 (the spec commit's gap record is code that already matches; see below)                                          |
| Waiting in the ledger                             | 0 (`ledger-waiting.json` is empty; the 10 `deferred` findings stay unchecked)                                     |
| **Precision**                                     | held 9 (including 1 in part) / checked 10 = **0.9**; strictly held, 8/10 = 0.8. Of the 9, 2 were already recorded |

Rejection reason, F5: `uq_journal_one_original_accrual_per_effect` (`schema.sql` line 8285, unique on `(commercial_effect_id, transaction_type)` for direct and override accruals) refuses the claim's backfill, because A's original accrual exists. It is specified in `metacraft-back-office-database.md` (requirements table, "One economic effect earns one commission ... Built") and `integration.md` line 1322, and tested in `test_journal.sql` line 728. No spec edit, per the reviewer-miss rule.

## Records and commits (all in `metacraft-pm`, branch `latest`, pushed by fast-forward `dc08943..864298a`, one attempt; no hooks in the clone, nothing bypassed)

| F   | Verdict          | Status                   | File under `issues/`                                                                                                                      | Commit    |
| --- | ---------------- | ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------- | --------- |
| F1  | holds            | open (awaiting decision) | `2026-11-29-back-office-a-dual-approved-disposition-concludes-a-payout-failed-without-the-rails-evidence-the-business-rule-requires.md`   | `d38b345` |
| F2  | holds, duplicate | (existing, open)         | `2026-11-01-back-office-the-stripe-scope-cannot-see-a-wrong-sized-reversal.md`, evidence added                                            | `2514088` |
| F3  | holds            | provisional              | `2026-11-29-back-office-tax-withheld-at-accrual-is-withheld-again-or-refused-at-payout.md`                                                | `995b002` |
| F4  | holds            | provisional              | `2026-11-29-back-office-resolving-a-gl-difference-satisfies-a-later-acknowledgement-of-the-same-report-with-another-difference.md`        | `7e61122` |
| F5  | rejected         | —                        | —                                                                                                                                         | —         |
| F6  | holds            | provisional              | `2026-11-29-back-office-refunding-an-immature-commission-takes-its-amount-out-of-the-partners-mature-balance.md`                          | `e68b8ca` |
| F7  | holds            | open                     | `2026-11-29-back-office-the-reversal-formula-gives-a-negative-target-for-a-budget-capped-subsidised-commission.md`                        | `24cb196` |
| F8  | holds            | open (awaiting decision) | `2026-11-29-back-office-credit-notes-and-invoice-write-offs-reduce-commission-in-mechanics-and-have-no-commercial-effect-to-post-from.md` | `327698d` |
| F9  | holds in part    | provisional              | `2026-11-29-back-office-nothing-specifies-the-correction-when-the-original-partner-earned-zero-and-has-no-posting.md`                     | `d6c5aeb` |
| F10 | holds, duplicate | (existing, open)         | `2026-10-29-back-office-a-non-functional-currency-transaction-is-not-required-to-pin-its-rate.md`, evidence added                         | `9af2a40` |

Severity changes against the finder: F1 CRITICAL → high (the checker said medium because the back office is not in production; I kept high because the consequence is a duplicate payment on the lost-response path); F7 HIGH → low (subsidies are disabled and no code exists); the others HIGH → medium, following the checkers.

Stage D, the demonstrations (command and output are in each record's Evidence section):

- F1: three `grep -n` lines show the two contradicting statements and the trigger line that follows the permissive one.
- F7: a Python evaluation of partner-finance.md's formula on mechanics' own example gives `cumulative_reversal_target=-1500`, where the proportional rule gives 250.
- F8: `grep -rn -il 'credit note...' infrastructure/` matches only the mechanics document, and the closed `effect_kind IN (...)` has no credit note.
- F3, F4 and F6 are settled by reading a document beside a trigger body, but the failure they claim is code behaviour, so they stay provisional with pgTAP plans. Nothing was built or run.

## Spec change (Stage E)

| Commit    | File                                                                                    | Change                                                                                                                      | Gap record                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| --------- | --------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `864298a` | `infrastructure/back-office/partner-finance.md`, Test Requirements, Combined operations | "Re-attribution of a fully refunded accrual is refused, with an error" becomes "corrects the attribution and posts nothing" | None needed. The code already matches: `db/commands/journal.sql` `reverse_remaining_exposure` header ("A fully reversed original posts nothing ... the attribution correction stands without a journal half"), and `test_partner_journal.sql` `test_re_attribution_reverses_and_reposts` asserts `0 rows` for a correction with nothing remaining. A test of this exact sequence (full refund, then re-attribute) is also listed as a control in the F9 record's Confirmation. |

No status marker was touched. Checks: `just check-editing-residue` passes, and so does `just check-empty-sections`. `markdownlint-cli2` reports 5 errors and `typos` 2, all in pre-existing files and lines.

Duplication seen, left as proposed amendments because the right single rule is a decision:

- F1: the rule for when `failed` may be concluded is stated in both `partner-program-ledger-and-settlement.md` (Failure Handling) and `partner-finance.md` § 5, and the two differ. Once the owner chooses, keep it in § 5 and make Failure Handling a bare link.
- F8: mechanics lists the commission-reducing events twice (Commissionable Revenue, Reversals and Negative Carry), and the lists differ. Keep one list.
- F7: mechanics' proportional reversal rule and partner-finance.md's surviving-base formula are two rules for one quantity.
- F10: the strict FX rule (§ FX 3, test requirement at line 5887) stands beside the "Built, narrower" notes. Already planned under the existing open record.

Proposed amendments I did not make (not confident they are right, or the owner's to decide):

1. F1: separate the disposition of an unknown outcome from permission to dispatch again (record's Decision needed).
2. F7: record the cash and subsidy components at accrual, and unwind each in proportion.
3. F8: add credit-note and invoice-write-off effects, or drop them from mechanics (Decision needed).
4. F9: specify the four zero/positive correction cases, for the seller and the override separately.
5. F3, F4, F6: the proposals in each record's Expected section.

## Pending push to agents

None. No agent-harbor or platform repository was touched.

## What only a live run or an operator decision can settle

- Runs (pgTAP, back-office harness, not run here): F3 (dispatch of a line whose earnings were taxed at accrual), F4 (a second acknowledgement while the first's row is open, then a close), F6 (available balance after refunding an immature earning), F9 (whether `compute_commission_for_fact` posts B's commission after a zero-to-positive supersession, and the override), and F1's behavioural half (retry, then a late debit).
- Owner decisions: F1 (which failure rule governs), F8 (which events reduce commission; reopens BOD-M7's closed effect set).
- Manager: whether the unconfirmed bound counts the tracker's 15 existing `provisional` records (friction note). I applied this batch's `cap: 10`.

## Cleanup

Both checker worktrees were removed with `git worktree remove`. The clone stays at `~/spec-review-filing/r5mc3/work/metacraft-pm` (HEAD = `origin/latest` = `864298a`). Friction notes: `friction-notes-r5mc3.md` (6 entries).
