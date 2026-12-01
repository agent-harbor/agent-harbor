<!-- cspell:disable -->

# Report r5mc (project metacraft-specs = metacraft-pm)

Date 2026-11-29. Cluster: bod-core-design (one cluster, 10 `file_first` findings, 2 deferred left in the ledger untouched).

All commits went to `metacraft-labs/metacraft-pm` (private, viewer ADMIN), branch `latest`, by a direct fast-forward push. My three commits were first rebased over 4 upstream issue commits, none of which touches my files. `latest` is `61d6052` after the push, and `git ls-remote` matches.

- Clone: `work/pm`, `--filter=blob:none`, not shallow (2026 commits at start, head `ce5eb2d`). The bundle commit `133e817` is the head's parent, and `infrastructure/back-office/` is unchanged between them.
- No hook in the clone, no `--no-verify`, no trailer, nothing in a public repository.
- Nothing touches agent-harbor or platform, so nothing is **pending push to agents**.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                                  | n   | findings                                                                                                                |
| ------------------------------------------------------------------------------------------------ | --- | ----------------------------------------------------------------------------------------------------------------------- |
| Checked (two independent checkers in their own clones at `ce5eb2d`, given the finding text only) | 10  | F1–F10                                                                                                                  |
| Held                                                                                             | 0   | —                                                                                                                       |
| Held in part                                                                                     | 5   | F3, F4, F5, F8, F9                                                                                                      |
| Rejected (does not hold)                                                                         | 5   | F1, F2, F6, F7, F10                                                                                                     |
| Duplicates of existing records (evidence added)                                                  | 2   | F5, F8                                                                                                                  |
| Filed as provisional                                                                             | 0   | No new finding clears the bar. The bound is also exceeded: 25 `provisional` / `provisional (awaiting decision)` records |
| Moved to open                                                                                    | 0   | —                                                                                                                       |
| Specs changed                                                                                    | 1   | F2 (`already specified: spec lags code`)                                                                                |
| Plans filed                                                                                      | 0   | the code already matches the changed text                                                                               |
| Waiting in the ledger                                                                            | 0   | `ledger-waiting.json` is `[]`. The held-in-part findings are duplicates or fall below the bar                           |

**Precision** (held / checked): 0/10 = **0.00**. Counting held in part: 5/10 = 0.50. Of those five, two are rediscoveries of records filed earlier on 2026-11-29 from the same cluster, and three are below the bar (wording or design suggestions, low severity). Classifications: `already specified: reviewer miss` ×3 (F1, F6, F7); `already specified: spec lags code` ×1 (F2).

## Per finding

| F                                                   | Severity (finder → checker) | Verdict                           | Reason / outcome                                                                                                                                                                                                                                                                                                                                                                                                                                    | Commit         |
| --------------------------------------------------- | --------------------------- | --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------- |
| F1 staff identity not bound to DB actor             | HIGH → low                  | **does not hold**, reviewer miss  | D24 says so itself ("the entry's actor is still the caller's to state, and the receipt is what proves consent"). The claim's example, a forged payout approval, is defeated: an approval counts only with a verified WebAuthn receipt (`partner-finance.md` § 3a, with tests in `db/tests/test_settlement.sql`). What remains is the process-compromise risk D23 accepts.                                                                           | —              |
| F2 audit entry correlation                          | HIGH → low                  | **does not hold**, spec lags code | The checks are immediate `BEFORE INSERT … FOR EACH ROW` triggers (8 of them for the entitlement grant check, none deferred) that read `bo_audit.transaction_entry()` at insert time. Each command appends its entry first, so each row is checked against its own entry. The claim rested on a D24 sentence ("reads the later command's entry for both") that the `schema.sql` comment above `assert_act_is_its_entrys` contradicts. D24 corrected. | spec `b98c949` |
| F3 class-B forward closure in flight                | HIGH → low                  | holds in part, below the bar      | § 4.1's proof covers only `B < C`. "which no past decision can be" is false for readers during the closing transaction. The class-B "reproducible" cell lacks the qualifier the `system_period` paragraph has. The Temporal Model already disclaims arbitrary belief replay and makes frozen ids authoritative. A wording correction; proposed amendment 1.                                                                                         | —              |
| F4 clone prohibition not enforced                   | HIGH → low                  | holds in part, below the bar      | The ban is stated twice: the estate row, and `reliability.md`'s profile table ("prohibited until the erasure-journal pipeline is built"). A restore already refuses to go current before journal replay (`db/harness/restore.sh`). Missing: a readiness check that encodes the ban. That matters only once production exists, and BOD-M0b is open. The `db/README.md` citation is wrong.                                                            | —              |
| F5 supplier retention unbounded                     | HIGH → medium               | holds in part, **duplicate**      | Duplicate of `2026-11-29-back-office-the-backup-estate-omits-the-vault-lock-snapshot-copies-and-no-document-bounds-their-retention.md` (open, awaiting decision). "As above" does bound the supplier row (35 days); the real gap is the unlisted Vault Lock copies. New evidence added to that record: the estate lists a 35-day WAL archive, and `reliability.md:216` says a WAL archive is "**Not available.**" on RDS.                           | `61d6052`      |
| F6 search projection generation fence               | HIGH → —                    | **does not hold**, reviewer miss  | `privacy.md` § The Search Projection already specifies every step of the proposed fix. `db/harness/search-fence.sh` tests the delayed projection across an erasure and an instance replacement.                                                                                                                                                                                                                                                     | —              |
| F7 temporal model limitation                        | MEDIUM → low                | **does not hold**, reviewer miss  | § Temporal Model already separates decision replay by frozen ids from arbitrary predicate replay ("a snapshot or revision mechanism this design does not have"), with the same 10:00/10:10 example.                                                                                                                                                                                                                                                 | —              |
| F8 eleven vs twelve objectives, SLA overlap         | MEDIUM → low                | holds in part, **duplicate**      | "All eleven" (line 2953) is `2026-10-27-back-office-objective-parameters-are-neither-tabled-nor-seeded.md` (open). The SLA overlap is an outstanding BOD-M11b task (milestones line 8805) and `2026-10-31-…-settlement-deadlines-are-calendar-days.md`. Re-observation added.                                                                                                                                                                       | `fad50d2`      |
| F9 agreement acceptance relies on app-checked token | MEDIUM → low                | holds in part, below the bar      | The facts are accurate, but `partner-finance.md` (line 5215) accepts the risk explicitly: "A compromised finance process can still record an acceptance no partner gave". A stored receipt is a design suggestion that no decision rejects or adopts.                                                                                                                                                                                               | —              |
| F10 compromised Core fabricates inputs              | MEDIUM → —                  | **does not hold**                 | The claim's example, a non-Stripe internal fact, has no place in the model: every `commercial_facts` row cites a signed billing-stream entry and a Stripe account key. Manual adjustments post only with approvals verified by the separate approvals process. D23 records detection-over-prevention as a decision.                                                                                                                                 | —              |

Rejection reasons, in short:

- F1, F6, F7: the spec already says it.
- F2: the claim inherited a wrong D24 sentence, which is now fixed.
- F10: the fabricated fact it names cannot be represented.

## Spec commits and their gap records

- `b98c949` `infrastructure/back-office/metacraft-back-office-database.md`, § D24, bullet "The person authorized is the person the audit entry names". The two-command sentence now states what the triggers do: each command reads its own entry, and a writer that skips its audit entry after an earlier command reads the earlier one. **Gap record:** none is needed, because the code already matches the new text:
  - The comment above `bo_entitlement.assert_act_is_its_entrys` in `db/schema.sql` says the same thing.
  - All 8 triggers calling `assert_console_act_cites_grant` are plain `BEFORE INSERT` row triggers. A grep for `CONSTRAINT TRIGGER|DEFERRABLE` next to them finds 0.
  - `bo_audit.transaction_entry` reads the chain head of the caller's own transaction.

  This is a duplication case: the rule was stated in D24 and in the `schema.sql` comment, and the two had drifted apart. Not run against PostgreSQL (none on this host).

## Duplicate search

- Open records: grep of `issues/` at `ce5eb2d` for actor/caller, `transaction_entry`, clone, search instance/projection, eleven, `UNKNOWN_OUTCOME_RESOLUTION_SLA`, `OBJ_ACCRUAL_LAG`, consent/ID token, `bo_ingest`, `transaction_timestamp`/forward closure, and "cluster bod-core-design".
- Resolved records: `git log --diff-filter=D -S` over `issues/` for `transaction_entry`, "clone pipeline", "search instance", `bo_ingest`, "ID token", "forward closure". The only hits were two deleted records about other D24 acts: `…a-control-decision-names-an-initiator-its-raise-entry-does-not.md` and `…author-terms-document-is-refused-under-bo-web-core.md`. Neither matches.

## Proposed amendments (not made)

1. **F3:** in § 4.1, limit the theorem to queries whose belief instant precedes the closing transaction's start, and drop or qualify "which no past decision can be". In the class-A/B promise table, give the class-B "reproducible" cell the same "to within the writing transaction's duration" qualifier as the `system_period` paragraph, or point to that paragraph as the one statement of the limit. I did not edit a proof whose kit wording I had not fully read.
2. **F4:** add a readiness requirement that refuses a clone while the pipeline is unbuilt. This belongs in BOD-M0b or the milestone that builds the pipeline, at the owner's discretion. It is low severity because no clone path exists yet.
3. **F5 record:** whichever way the decision goes, the estate table should list the managed profile's copies, not the self-hosted rows (`pg_basebackup`, WAL archive, volume snapshots). This is written into the existing record.

## What only a live run or an operator decision can settle

- **F2:** a pgTAP run of two grant-checked commands for one person in one transaction, plus the skip-the-audit-arm case. There is no PostgreSQL on this host.
- **F5:** the owner's retention decision on the Vault Lock copies (`## Decision needed` in the existing record).
- **F9, F10:** whether to raise application-level consent and the detection-only Core trust to prevention. These are design decisions, already recorded as accepted risks.
- **Operator:** how the bound is counted (25 unconfirmed records now), and whether a cluster that was filed earlier the same day should be reviewed again.

## Files

- `checks.json`: every verdict, with each checker's full answer and quotes.
- `ledger-waiting.json`: empty.
- `friction-notes-r5mc.md`: 4 notes.
- Checker answers are kept at `work/answers-c1.json` and `work/answers-c2.json`; the checkers' clones were removed.
- My clone is kept at `work/pm`.
