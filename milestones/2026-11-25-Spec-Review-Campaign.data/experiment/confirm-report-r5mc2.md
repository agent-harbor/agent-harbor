<!-- cspell:disable -->

# Report r5mc2 (project metacraft-specs = metacraft-pm)

Date 2026-11-29. Cluster: bod-privacy-reliability-integration. It had 10 `file_first` findings and 1 deferred finding, which stays in the ledger untouched.

All commits went to `metacraft-labs/metacraft-pm` (private, viewer ADMIN), branch `latest`. They were pushed by direct fast-forward after a rebase over one upstream commit (`6aac64a`, a milestones line that touches none of my files). `latest` is `dc08943` after the push, and `git ls-remote` matches.

- **Clones:** `work/pm` (mine), `work/c1` and `work/c2` (one for each checker). All three are `--filter=blob:none` and not shallow, with 2036 commits at head `0067d63`. The bundle commit `133e817` differs from the head in `infrastructure/back-office/` only by an 8-line change to `metacraft-back-office-database.md`. Every quote was read at `0067d63`.
- **Hooks and pushes:** there is no managed hook in the clone. No `--no-verify`, no trailer, and nothing in a public repository.
- **Pending push to agents:** nothing touches agent-harbor or platform, so there is nothing to list.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                            | n   | findings                                                               |
| ------------------------------------------------------------------------------------------ | --- | ---------------------------------------------------------------------- |
| Checked (two independent checkers, each in its own clone, given only the finding text)     | 10  | F1–F10                                                                 |
| Held                                                                                       | 5   | F1, F3, F7, F8, F9                                                     |
| Held in part                                                                               | 1   | F2 (below the bar)                                                     |
| Rejected                                                                                   | 4   | F4, F5, F6, F10                                                        |
| Duplicates (evidence added to the existing record)                                         | 2   | F3, F7                                                                 |
| Filed as provisional                                                                       | 0   | The tracker already holds 26 provisional records, over the bound of 10 |
| Filed and moved to `open` (each demonstrated by a search or comparison over the documents) | 3   | F1, F8, F9                                                             |
| Specs changed                                                                              | 1   | F8 (duplication)                                                       |
| Plans filed                                                                                | 0   | see the gap record below                                               |
| Waiting in the ledger                                                                      | 0   | `ledger-waiting.json` is `[]`                                          |

**Precision** (held divided by checked): 5/10 = **0.50**. Counting held in part, it is 6/10 = 0.60. Of the five held, two (F3, F7) are rediscoveries of open records, and F3's gap is stated in the spec itself. New defects: 3/10.

Classifications of the rejections: `already specified: reviewer miss` ×4 (F4, F5, F6, F10). There is no `already specified: spec lags code`.

## Per finding

| F                                                    | Severity (finder → checker) | Verdict                                    | Reason / outcome                                                                                                                                                                                                                                                                                                                                                                                                                                       | Commit                                                           |
| ---------------------------------------------------- | --------------------------- | ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------- |
| F1 rehydration has no principal                      | CRITICAL → medium           | **holds**                                  | reliability.md, _What recovery needs to rebuild_, step 2 re-inserts missing parents under their original ids, outside the ordinary commands. `bo_recovery` may not write or read those tables, and no role is named for rehydration. The `db/schema.sql` comment on `unresolved_payment_commitments` says the parents are _not_ rebuilt. Demonstrated by `grep -rn -i rehydrat` over the specs, schema and plan: no role, login or principal is named. | `f1b32a9` (record, `open (awaiting decision)`)                   |
| F2 search availability blocks erasure                | HIGH → low                  | holds in part, below the bar               | Steps 7–10 do wait behind the search delete. But suppression is step 5, before the search step, so the trigger's "does not suppress re-ingestion" is wrong. The instance is disposable and replaceable, and the one-month deadline absorbs a days-long outage. Nothing is built.                                                                                                                                                                       | —                                                                |
| F3 restored vault reports an erased destination live | HIGH → low                  | holds, **duplicate**                       | Duplicate of `2026-11-13-back-office-a-restored-vault-reports-an-erased-destination-live.md` (open). privacy.md already states the gap and cites that record. Decryption fails closed.                                                                                                                                                                                                                                                                 | `6c24073` (evidence added)                                       |
| F4 commercial-stream freshness controls              | HIGH → low                  | **does not hold**, reviewer miss           | `db/readiness-requirements.txt` requires `test_a_restored_consumer_rejects_an_obsolete_checkpoint`, `test_a_financial_command_records_its_freshness_decision` and the `producer-contract-deployed` attestation (absent) for the commercial-processing profile. Payouts and licence artifacts inherit that profile, and `release-gate --require-profile` is the only deployment gate.                                                                   | —                                                                |
| F5 issuance journal before reservation               | HIGH → low                  | **does not hold**, reviewer miss           | reliability.md, _What recovery needs to rebuild_: "each irreversible action writes, before it happens, a **recovery envelope**". The envelope carries the intent id, stream and sequence, and is kept in the object-locked store. The restore-point matrix covers the claim's own scenario.                                                                                                                                                            | —                                                                |
| F6 staff offboarding                                 | HIGH → low                  | **does not hold**, reviewer miss (planned) | Every open point is the spec's own open list and an unchecked BOD-M13 task ("Settle what the staff onboarding rows leave open"). D24 already requires both deprovisioning steps.                                                                                                                                                                                                                                                                       | —                                                                |
| F7 price-mapping writer                              | HIGH → low                  | holds, **duplicate**                       | Duplicate of `2026-10-27-back-office-product-price-mappings-have-two-specified-writers.md` (open). integration.md cites it. No role writes the table.                                                                                                                                                                                                                                                                                                  | `6c24073` (evidence added)                                       |
| F8 erasure does not reach quarantine                 | HIGH → medium               | **holds**                                  | The quarantine review key belongs to no subject. `awk 'NR>=3254 && NR<=3460' privacy.md \| grep -c -i quarantine` gives `0`. The verifier walks entries "for the subject". `QUARANTINE_MAX_AGE` has no value. The PII inventory row restated a different treatment (a duplication; fixed in the spec).                                                                                                                                                 | `7e8360d` (record, `open`), `a8f781c`, `dc08943`; spec `ba8f750` |
| F9 journal-head degraded mode                        | MEDIUM → medium             | **holds**                                  | reliability.md's degraded-mode row and its test say "readiness fails and no request is served". privacy.md's steady state keeps serving reads until `JOURNAL_HEAD_HARD_GRACE`, and has its own test. The milestones plan carries both tests. Demonstrated by grep: 0 grace-parameter lines in reliability.md, 6 in privacy.md.                                                                                                                         | `e6cc703`, `bfb4ce2` (record, `open (awaiting decision)`)        |
| F10 search projection grants                         | MEDIUM → low                | **does not hold**, reviewer miss           | privacy.md, "What this concedes, stated plainly": a reader of `bo_search` sees current subjects' names and emails. Every operator role may search those subjects, so the claimed out-of-entitlement read does not follow.                                                                                                                                                                                                                              | —                                                                |

## Spec commits and their gap records

- **`ba8f750`** changes `infrastructure/back-office/privacy.md`, § PostgreSQL — `bo_billing`, `bo_integration`, `bo_audit`, row `import_quarantine.payload`. The row named the subject-key blob treatment and an expiry on resolved rows only. It now names the quarantine review key and points to § _The quarantine hole this closes_, so the rule has one statement (a duplication case). The document carries no status line, so none was set.
  - **Gap record:** the built table differs from the text: `bo_integration.import_quarantine.payload` is plain `jsonb` (`db/schema.sql` line 21370). That gap is already recorded in the open record `issues/2026-10-26-back-office-outbox-and-quarantine-payloads-are-kept-in-the-clear-with-no-bound.md`, which also says no milestone builds the quarantine review key. The erasure-side gap is the new record `7e8360d`.
  - **Checks:** markdownlint and typos are clean for privacy.md, `just check-editing-residue` and `just check-empty-sections` pass, and `just check-links` reports no error in privacy.md. Its 57 errors are elsewhere and existed before.

## Proposed amendments (not made)

1. **F9:** the reliability.md degraded-mode row and its test should point to privacy.md § _The Readiness Protocol_: a starting or restarted process fails readiness, and a verified process follows the steady-state grace. The e2e test `e2e_erasure_journal_unreachable_fails_readiness` should then be split into a startup case and a steady-state case. Not made, because each document calls its own rule deliberate, and choosing one is the owner's decision (the record's _Decision needed_).
2. **F1:** either name a rehydration role, with its grant and a login-level test, or drop step 2's parent re-insert and the matrix's "Envelope rebuilds decision, approvals, version and line". The owner's choice (record's _Decision needed_).
3. **F8:** add quarantine to the erasure sequence and the verifier report, and give `QUARANTINE_MAX_AGE` a value and an owner in the parameter table. This is a design addition, not made.
4. **F5 (below the bar):** the paragraph "Issuance is fenced the same way" names only the artifact store and delivery log as recovery sources. It could cite the recovery envelopes that the next section and the matrix rely on.
5. **F2 (below the bar):** privacy.md gives the search step's position a reason but not its blocking. One clause would say why the later steps wait.

## Duplicate search

- **Open records:** grep of `issues/` at `0067d63` for 25 terms, among them `bo_recovery`, rehydrat, "original id", "search instance", `subject_search`, `partner_erasures`, "restored vault", checkpoint, "consumer frontier", issuance, reservation, the four staff commands, `product_price_mappings`, quarantine, `JOURNAL_HEAD_GRACE`, "journal head", "Degraded Modes", "readiness fails" and `HARD_GRACE`.
- **Resolved records:** `git log -S` over `issues/` in the blobless clone ran past two minutes on its first term and was stopped (friction note). Instead I matched the names of all 110 records ever deleted from `issues/` against the topic words. Three hits were unrelated (a billing tier price, an issuance payload sidecar, entitlement role authorization).

## What only a live run or an operator decision can settle

- **F1, F9:** the owner's decisions (`## Decision needed` in each record).
- **F8:** a pgTAP test once the quarantine review key is built: quarantine a payload naming A, erase A, then assert that the payload is gone or reported as remaining.
- **F3:** the existing record's choice of fix (no milestone owns it).
- **Operator:** the tracker holds 26 provisional records against a bound of 10, so a future batch cannot file a provisional record until those are confirmed or closed.

## Files

- `checks.json`: every verdict, with kind, severity, reason, outcome and commits. The checkers' full JSON answers were returned to this session and are summarised there, not kept separately.
- `ledger-waiting.json`: `[]`.
- `friction-notes-r5mc2.md`: 7 notes.
- My clone is kept at `work/pm`. The checker clones `work/c1` and `work/c2` were removed.
