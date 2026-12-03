<!-- cspell:disable -->

# Report r6mc (project metacraft-specs = metacraft-pm)

Date 2026-11-29. Clusters: bod-partner-finance and bod-privacy-reliability-integration. 10 `file_first` findings were checked. The 18 deferred findings stay in the ledger untouched.

All commits went to `metacraft-labs/metacraft-pm` (private, viewer ADMIN), branch `latest`. They were pushed by direct fast-forward after a rebase over three upstream commits that touch none of my files. `latest` is `e8f121c` after the push, and `git ls-remote` matches.

- **Clones:** `pm` (mine) and `work/c1`, `work/c2` (one per checker, removed afterwards). All are `--filter=blob:none` and not shallow (2057 commits). The head `720bc6c` differs from the bundle commit `864298a` only in `fleet-observability*`, so every quote was read at `720bc6c`.
- **Other reads:** a blobless `--no-checkout` clone of the private `metacraft-web` was used to read the BOA plan, then removed.
- **Hooks and pushes:** there is no managed hook in the clone. No `--no-verify`, no trailer, nothing in a public repository. Nothing touches agent-harbor or platform.
- **Checks on the changed files:** markdownlint-cli2 and typos (in `nix develop`) are clean. `just check-editing-residue` and `just check-empty-sections` pass.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                        | n         | findings                                                               |
| -------------------------------------------------------------------------------------- | --------- | ---------------------------------------------------------------------- |
| Checked (two independent checkers, each in its own clone, given only the finding text) | 10        | F1–F10                                                                 |
| Held                                                                                   | 4         | F2, F5, F6, F10                                                        |
| Held in part                                                                           | 5         | F1, F3, F4, F7, F8                                                     |
| Rejected                                                                               | 1         | F9 (`already specified: reviewer miss`)                                |
| Duplicates of existing records                                                         | 3         | F4, F8 (evidence added), F7 (FX-pinning half; nothing new to add)      |
| Filed as provisional                                                                   | 0         | the tracker already holds 30 unconfirmed records, over the bound of 10 |
| Filed and moved to `open` (demonstrated by a search or comparison over the documents)  | 2         | F6, F10, both `open (awaiting decision)`                               |
| Specs changed                                                                          | 1         | F3 (`already specified: spec lags code`, in part)                      |
| Plans filed                                                                            | 0         | F5 is already planned (BOA-M8)                                         |
| Waiting in the ledger                                                                  | 3 entries | F1, F2, F3's remainder (`ledger-waiting.json`)                         |

**Precision** (held divided by checked): 4/10 = **0.40**. Counting held in part, it is 9/10 = 0.90. Of the nine, three are rediscoveries of open or provisional records (F4, F8, half of F7), and one is planned work (F5). New defects filed: 2 (F6, F10). Every CRITICAL finding fell to medium on check.

Classifications: `already specified: reviewer miss` ×1 (F9) and `already specified: spec lags code` ×1 (F3, in part).

## Per finding

| F                                            | Severity (finder → checker)  | Verdict                          | Reason / outcome                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Commit                                       |
| -------------------------------------------- | ---------------------------- | -------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------- |
| F1 GL acknowledgement is not account-grained | CRITICAL → medium, design    | holds in part                    | The acknowledgement, the `journal_vs_gl` divergence and the hard-close guard each work on one amount per currency, while certification works per `(account, currency)`. `ck_gl_import_acknowledgements_difference` makes an offsetting misclassification recordable only as `accepted`. Narrowed: the acknowledgement is bound to the report's per-line digest, and no GL export exists yet. Needs a test. **Ledger.**                                                  | —                                            |
| F2 unsigned journal tail replayed and signed | CRITICAL → medium, design    | **holds**                        | A torn append is adopted and replayed destructively. The idle checkpoint signs it after checking linkage only. `replay_journal_entry` recreates the request as `verified` from the entry. The reach is a journal-writer credential without the signing key. It is a security weakness and needs an attack-shaped test. **Ledger.**                                                                                                                                      | —                                            |
| F3 epoch-wrapped replay                      | CRITICAL → medium, stale     | holds in part, spec lags code    | privacy.md's replay (readiness steps 10–11, gate 3) and the entry schema described handle-only destruction and an entry naming only a request id. The code already recreates the request, deletes every wrap of the subject's `epoch_wrapped` keys, and refuses to advance while any key is readable. The "gets stuck" claim does not hold. **Spec fixed.** The remainder (the entry carries no scope; no test replays over an epoch-wrapped key) is in the **ledger**. | spec `81f6abb`                               |
| F4 accrual-triggered withholding             | HIGH → medium, gap           | holds in part, **duplicate**     | Duplicate of `2026-11-29-back-office-tax-withheld-at-accrual-is-withheld-again-or-refused-at-payout.md` (provisional). New evidence added: worked examples A and D show only the payout path, and the review's "Tax Requirements" citation does not exist.                                                                                                                                                                                                              | `42a3f6c`                                    |
| F5 minimum disbursement                      | HIGH → medium, gap           | **holds**, planned               | The rule is planned in metacraft-web `specs/Public/BackOffice-Production.milestones.org`, BOA-M8, deliverable "Minimum disbursement" (12-month deferral, closure, forced payout), with two pending tests. So it is not an issue. The residual is the clock start (proposed amendment 2).                                                                                                                                                                                | —                                            |
| F6 one boundary for many streams             | HIGH → medium, contradiction | **holds**                        | The sequence, inbox, cursors and checkpoints are per stream. The transition record and the registry carry one high-water mark per `(source, epoch)`, and rule 5 says "one cursor per epoch, not one per stream". Demonstrated by grep over integration.md and schema.sql.                                                                                                                                                                                               | record `c9f5068`, `open (awaiting decision)` |
| F7 FX rounding stage                         | HIGH → low, contradiction    | holds in part                    | The provisional `FX_ROUNDING_STAGE = per_transaction` is a stage the built translation refuses. That is below the bar: it fails loudly, and the value is Finance's provisional one. The missing-pin half duplicates `2026-10-29-back-office-a-non-functional-currency-transaction-is-not-required-to-pin-its-rate.md` (open), which already names the test-requirement disagreement.                                                                                    | —                                            |
| F8 `bo_recovery` cannot rehydrate            | HIGH → medium, gap           | holds in part, **duplicate**     | Duplicate of `2026-11-29-back-office-rehydration-re-inserts-payout-parents-under-their-original-ids-and-no-role-may-do-it.md` (open, awaiting decision). Correction added: the payer can be unblocked by `effect_recorded` / `no_external_effect`. Also added: the review's request to run the restore matrix as the production login.                                                                                                                                  | `d1ca882`                                    |
| F9 approval authority not built              | HIGH → low                   | **does not hold**, reviewer miss | partner-finance.md §3a: "**Not built, and blocking the payouts profile:** the authorisation authority and the verification service themselves ... which the `approval-authority-deployed` attestation requires." `db/readiness-attestations.txt`: `approval-authority-deployed \| payouts \| absent`. An approval row alone approves nothing, so the system fails closed.                                                                                               | —                                            |
| F10 a restore brings back revoked grants     | HIGH → medium, gap           | **holds**                        | D24: "the database authorizes", and revocation is a database write. The recovery manifest has no row for grants, and no text links a restore to them (search in the record). Narrowed to staff grants: privacy.md says restriction requests "need their own designs".                                                                                                                                                                                                   | record `e8f121c`, `open (awaiting decision)` |

Rejection reason, in short: F9's prerequisite already exists as a blocking attestation on the payouts profile, and unverified approvals count for nothing.

## Spec commits and their gap records

- **`81f6abb`** `infrastructure/back-office/privacy.md`. It touches § The Erasure Journal — The Object That Survives Restore (entry schema gains `request (intake_reference, received_at, legal_basis)`; gate 3 adds the wrap deletion) and § The Readiness Protocol, steps 10 and 11 (recreate the request and move it to `destroying`; delete every wrap of the subject's `epoch_wrapped` keys; verify every key `inaccessible`). The document carries no status line, so none was set.
  - **Gap record:** none is needed for the new text, because the code already matches it. In `db/schema.sql`, `bo_privacy.replay_journal_entry` refuses an entry without `request`, inserts the request (`'verified'`), its `erasure_request_subjects` row, sets `status = 'destroying'`, and runs `DELETE FROM bo_privacy.subject_key_wraps` with `access_state = 'inaccessible'` for each `epoch_wrapped` key. `bo_privacy.verify_and_advance_erasure_watermark` raises "% key(s) of subject % can still be read". `bo_privacy.journal_entry_fields()` lists `'request'`. The finding's untested and unscoped remainder is in `ledger-waiting.json` (`F3-remainder`), because the bound blocks filing it (friction note 3).

No other spec was edited.

## Proposed amendments (not made)

1. **F7:** in partner-finance.md § Parameters Pending External Input (additions), give `FX_ROUNDING_STAGE` a provisional value the build supports (`per_posting`). Or say that `per_transaction` waits on its arithmetic being stated. The value is Finance's, so I did not change it.
2. **F5:** in partner-program-economics.md § Minimum Disbursement, state when the 12 months start: for example, from the date the currency's available balance first stood below the minimum since its last payment, not reset by later accruals. Also state that immature or reserved amounts do not count.
3. **F3-adjacent (spec lags code):** privacy.md's entry schema still differs from `bo_privacy.journal_entry_fields()`. The spec lacks `journal_epoch` and `destroyed_shred_handles`. The code's list lacks `subject_lookup_hmac` and `index_key_version`. The code's `suppressed_identifiers` also carries an `hmac`. I did not reconcile this because it is beyond F3 and I have not read which side is the target.
4. **Seen in passing:** integration.md § The epoch transition protocol, step 7, carries history ("(An earlier version named a `bo_control.approval_requests` table that does not exist.)"). It should be deleted.
5. **F6, F10:** once the owner decides (each record's `## Decision needed`), the spec edits are described in the records' _Expected_ sections.

## Duplicate search

- **Open records:** grep of `issues/` at `720bc6c` for 30 terms, including `acknowledg`, `gl_import`, `accrual`, `withhold`, minimum payout and disbursement, `FX_ROUNDING`, `per_transaction`, rate snapshot, `bo_recovery`, `rehydrat`, `WebAuthn`, receipt, point-in-time, `PITR`, staff grant, `revok`, journal head, signed head, idle checkpoint, `epoch_wrapped`, last wrap, producer, predecessor, epoch transition, `commercial_event_producers`, `high_water`, orphaned, `staff_role_assignments`, deprovision.
- **Resolved records:** the names of all 110 records ever deleted from `issues/` were matched against the topics. Only unrelated hits (rail deduplication, GL mapping temporal class, grant SQLSTATE).
- **Plans:** `back-office-database.milestones.org`, `partner-program-production.milestones.org`, `milestones/`, and metacraft-web's BOA plan, which is where F5 was found planned.

## What only a live run or an operator decision can settle

- **F6, F10:** the owner's decisions (`## Decision needed` in each record).
- **F1:** a pgTAP test of an offsetting per-account misclassification under a zero aggregate difference.
- **F2:** an attack-shaped test: a forged tail entry written with the writer credential only. It stays a patch in the private tracker.
- **F3 remainder:** a replay over an `epoch_wrapped` subject with a partially retaining request and a second subject under the same epoch.
- **Operator:** metacraft-pm holds 30 unconfirmed records against a bound of 10. Both clusters were re-reviewed the same day as r4mc and r5mc2, and the duplicates show it.

## Files

- `checks.json`: every verdict, with kind, severity, outcome and commits.
- `ledger-waiting.json`: 3 entries (F1, F2, F3-remainder), each with quotes and a confirmation plan.
- `friction-notes-r6mc.md`: 5 notes.
- My clone is kept at `pm`. The checker clones were removed.
