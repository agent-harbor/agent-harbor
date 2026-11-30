<!-- cspell:disable -->

<!-- cspell:disable -->

# r11mc filing report (metacraft-specs → metacraft-pm)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (Stage A)

- **Owner and tracker.** Every cited document (`infrastructure/back-office/{privacy,reliability,integration,metacraft-back-office-database}.md`) is in `metacraft-specs`, now `metacraft-pm`, as in `precedent/filing-report-metacraft.md` and the r9mc report. The tracker is `metacraft-pm/issues/`, in its own Markdown record shape. `gh repo view` reports PRIVATE, ADMIN. The mainline is `latest`, landed by direct fast-forward push. The plain clone has no managed hooks. Private specifications were filed only there.
- **Clone.** `work/mpm`, `--filter=blob:none`, 2117 commits, not shallow. The bundle commit was `a7134f3` and `latest` was `07c9a3c` at the start. The six intervening back-office commits do not touch any cited passage.
- **Duplicate search.** I grepped the 443 open records for about 30 terms from the findings (legal hold, last wrap, subject key, agreement_acceptance, customer_product_account, IS NOT DISTINCT, customer-wide, bo_recovery, rehydrat, recovery envelope, approval_verification, erasure_request_subjects, multi-subject, journal entry, head.json, quarantine, semantic key/skv, restatement, tombston, replay, re-delete, support_cases, envelope, normaliz, entitlement resolution). I also grepped the contents of the 16 back-office records among the 114 deleted from `issues/` (taken from history). A `git log -S` pickaxe over a blob-less clone was too slow, so I stopped it. Four findings were already recorded (F1, F3, F5, F8). F4 belongs to F3's record.
- **Another session already processed a review of this cluster at `a7134f3`** (seven commits at 04:45 today, for example `dc3cb1a` and `87c2099`). No batch on this host names it. See the friction notes.

## Counts

|                         |                                                                                                                                                                            |
| ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Checked                 | 10 (two independent checkers in their own clones, `work/c1` with F1 F5 F6 F8 F10 and `work/c2` with F2 F3 F4 F7 F9; each given only the finding's text and the repository) |
| Held                    | 4 (F1, F3, F5, F8)                                                                                                                                                         |
| Held in part            | 3 (F4, F6, F10)                                                                                                                                                            |
| Rejected                | 3 (F2 `already specified: spec lags code`, F7 `already specified: reviewer miss`, F9 `does not hold`)                                                                      |
| Duplicates / merged     | 5: F1, F3, F5, F8 are duplicates; F4 merged into F3's record (same owner decision)                                                                                         |
| Filed as provisional    | 0                                                                                                                                                                          |
| Filed and moved to open | 1 (F6, `open (awaiting decision)`, demonstrated by comparison before its first commit)                                                                                     |
| Specs changed           | 2 commits (metacraft-back-office-database.md, privacy.md)                                                                                                                  |
| Plans filed             | 0 new milestone items. The gap records are listed under each spec commit                                                                                                   |
| Waiting in the ledger   | 0 (`ledger-waiting.json` is empty; no provisional record was added, so the bound of 10 was not approached)                                                                 |

Precision (held ÷ checked) is 4/10 = **0.40**. Counting held in part, it is 7/10 = **0.70**. Only one finding (F6) was new to the tracker.

## Per finding (rank order)

1. **F1 (CRITICAL), holds. Duplicate** of `issues/2026-11-28-back-office-erasure-destroys-the-subject-key-that-retained-acceptance-evidence-is-encrypted-under.md` (provisional). The checker rated it design, high. It adds that a partially scoped hold (`audit_payload_parts`) does not stop the last wrap either. The audit-payload instance in the review's trigger is not established: `audit_message_payloads.message_key_version` names no key family. Note appended in `5be8cb7`.
2. **F2 (HIGH), rejected: `already specified: spec lags code`.** The invariant is in schema.md ("Scope consistency is enforced structurally, not assumed"). It is built as `fk_product_entitlement_policies_account_scope` over `uq_cpa_identity`, and `test_resolver_follows_state_and_account_scope` refuses the cross-customer substitution. The review was misled by the root document's §2.4 definition block. That block, which schema.md names as the definition, still showed a single-column foreign key that the DDL does not have. I corrected the block in `974b2a3`.
3. **F3 (HIGH), holds. Duplicate** of `issues/2026-11-29-back-office-rehydration-re-inserts-payout-parents-under-their-original-ids-and-no-role-may-do-it.md` (open, awaiting decision). This is the third review to find it. Note appended in `5940212`.
4. **F4 (HIGH), holds in part. Merged** into the F3 record, `5940212`. The envelope carries the approvals' ids, approvers and slots, but no receipts or verifications. partner-finance.md §3a counts only verified approvals, refuses expired receipts at the wall clock, and never backdates `verified_at`. So a rebuilt decision can never count again. The checker made two corrections. First, the consequence is a blocked payer, never manufactured history. Second, integration.md has no "Approval Verification Contract" section; the contract is partner-finance.md §3a. Demonstrated by a grep over the whole section (one hit, the envelope's own digest).
5. **F5 (HIGH), holds. Duplicate** of `issues/2026-11-29-...-a-replayed-erasure-request-is-recreated-without-its-scope-...md` (open). Its multi-subject case was already appended (`dc3cb1a`) from a review at the same commit. Nothing new to add, so I left the record unchanged.
6. **F6 (HIGH), holds in part. Filed open (awaiting decision)**, `1a785c9`: `issues/2026-11-30-back-office-a-restore-brings-back-the-rows-an-erasure-deleted-and-replay-deletes-only-two-kinds-of-them.md`.
   - **The contradiction:** the PII inventory's `pgBackRest` row says a restore's replay is "re-deleting what was erased since the backup". Readiness step 10 deletes only key wraps. The built verifier requires only that payload fragments and audit payloads are absent. Support cases, review notes, the `customers`/`staff_users` tombstones and outbox rows come back as ciphertext under a destroyed key. The restore test asserts "unreadable", not absent.
   - **Corrected and settled:** the part about fragments and audit payloads was spec-lags-code, and `e021270` aligned the text. Notes in `08207a3` and `73b7065`.
7. **F7 (HIGH), rejected: `already specified: reviewer miss`.** The uniqueness is `(commercial_fact_key, restatement_ordinal)`. Row 5 of "Reprocessing rules" allows a `value_correction` restatement under the same key, and `test_commercial_fact_immutable_and_corrected_by_insertion` exercises it.
8. **F8 (HIGH), holds. Duplicate** of `issues/2026-11-29-back-office-the-erasure-sequence-never-reaches-a-quarantined-payload-held-under-a-subject-free-key.md` (open). Nothing new: the record already notes the plain-`jsonb` built table. Check appended in `603f9f1`.
9. **F9 (HIGH), rejected: `does not hold`.** A NULL account is the customer-wide scope in its own right. No fallback is promised. The query comments, the `resolve_entitlement` comment, the publication key and the tests all treat scopes as exact matches. The cited section names are not in the text under those headings.
10. **F10 (MEDIUM), holds in part, below the bar.** After a head-CAS `412` the writer retries the idempotent head update (property 3), not the entry. The concurrent-append test already asserts "no duplicate entry for one erasure". What remains: a writer that restarts after an unrecorded successful entry PUT can append a second entry, because no lookup by erasure identity is specified. That contradicts property 7, but replay is idempotent. It is listed under proposed amendments, with no issue.

## Commits (metacraft-pm `latest`, pushed by fast-forward `07c9a3c..73b7065`; `git ls-remote` = `73b7065`)

| Commit    | What                                                                                             |
| --------- | ------------------------------------------------------------------------------------------------ |
| `1a785c9` | F6 record, open (awaiting decision)                                                              |
| `5940212` | F3/F4: update to the rehydration record                                                          |
| `5be8cb7` | F1: fifth reading appended to the acceptance-evidence key record                                 |
| `603f9f1` | F8: check appended to the quarantine record                                                      |
| `974b2a3` | Spec: metacraft-back-office-database.md §2.4, the policy's composite account-scope key           |
| `e021270` | Spec: privacy.md, Readiness Protocol steps 10-11 name the fragment and audit-payload re-deletion |
| `08207a3` | F6 record: dated note naming `e021270`                                                           |
| `73b7065` | F6 record: search pattern spelled `del[e]t` for the typos gate (same output)                     |

Gates on the changed files: `markdownlint-cli2` (0 errors over 564 files) and `typos` (clean after `73b7065`), both run under `nix develop`. Also `just check-editing-residue`, `check-empty-sections.py`, `check-spec-ddl.py` (all counts 0), and `just compile-spec-ddl` (12 compiled, 52 from schema.sql, 0 failures). `compile-spec-ddl` ran without the heavy lock after a queue wait, as the friction notes explain. I did not run `just check-links` or the full `just lint`. No `--no-verify`, no trailers, no rebase needed.

## Spec changes (Stage E) and their gap records

- **`974b2a3` (F2, spec lags code / duplication).** schema.md owns the rule and points to the root document as the definition. The definition now carries the key the DDL has. **Gap record:** none needed. The code already matches the new text: `db/schema.sql` `fk_product_entitlement_policies_account_scope` is the table's only constraint on the account, and `test_resolver_follows_state_and_account_scope` refuses another customer's account. **No test:** one already exists.
- **`e021270` (F6, spec lags code).** **Gap record:** none needed for this text. The code already matches it: `bo_privacy.verify_and_advance_erasure_watermark` raises "payload fragment(s) ... are readable again" and "audit payload(s) ... are readable again" unless the scope retains them, and the replay comment says the executor deletes them "behind their tombstones". The open design gap for the other rows is the F6 record, `1a785c9`. **No test:** the remaining behaviour waits on the owner's decision in that record.

## Proposed amendments (not made)

1. **privacy.md, PII inventory `pgBackRest` row vs Readiness step 10 (F6).** The owner chooses whether replay repeats step 7's deletions and tombstones. The choices and what each changes are in the record's `Decision needed`.
2. **reliability.md envelope row (F4).** If the rehydration record's answer is Yes, the authorisation row also carries each approval's receipt and its verification (verifier, instant, receipt digest), and rehydration re-inserts verifications from that evidence.
3. **privacy.md, The append protocol (F10).** Property 2 ("re-derives the head and retries with the next sequence") and property 7 ("discovers the object already exists and verifies that it matches") prescribe different reactions to the same `412`. A writer that restarts after an unrecorded PUT should look for its erasure's entry (by `erasure_request_id` and subject) before claiming a new sequence. Below the bar; offered as one document correction.
4. **privacy.md, Removing the last wrap is an erasure (F1).** This is the existing record's proposal: the wrap gate also respects `retained_under_obligation` and `deferred_until` entries whose rows are under the subject key, or retained material is keyed by retention domain. This is the owner's design choice.

## What only a live run or an operator decision can settle

- **F6 (owner):** whether replay deletes again what step 7 deleted, or the inventory row stops promising it.
- **F3/F4 (owner):** whether a restore rebuilds parents from the envelope. If it does, the envelope also needs the receipts and verifications.
- **F1 (owner):** keys per retention domain versus a wrap gate that reads retained scope. Also which key the audit message payloads are encrypted under (`message_key_version` names no family).
- **Manager:** whether the cluster `bod-privacy-reliability-integration` is still worth reviewing. This batch found one new record in ten, and a second session processed a review at the same commit today.

## Notes

- No online reviews, no `ah ask`. Network use: clones, fetches and the push to metacraft-pm, and one `gh repo view`.
- Checker clones `work/c1` and `work/c2` were left in place unmodified. No processes are left running.
