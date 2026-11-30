<!-- cspell:disable -->

# Report, batch r6mc3 (metacraft-specs → metacraft-pm, cluster bod-core-design)

Date 2026-11-29. Tracker `metacraft-labs/metacraft-pm` `issues/` (private, admin), branch `latest`, read at `e8f121c` (the bundle's `864298a` is an ancestor, and only `privacy.md` changed between them). Pushed `e8f121c..141d07f` by fast-forward on the first attempt. The plain clone has no hooks, so nothing was bypassed. No trailers.

## Counts

|                       |                                                                                                                                                                    |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Checked               | 10 (one fresh checker per finding, two at a time, each on its own clone outside the batch directory)                                                               |
| Held                  | 2 (F5, F10)                                                                                                                                                        |
| Held in part          | 3 (F4, F6, F8; each below the bar except as noted)                                                                                                                 |
| Rejected              | 5 (F1, F2, F3, F9 `already specified: reviewer miss`; F7 does not hold)                                                                                            |
| Duplicates            | 2 (F6 of the 2026-11-24 change-package records, whose evidence was already added in `d85e34e`; F10 in part of the 2026-11-29 backup-estate record, evidence added) |
| Filed as provisional  | 0 (the tracker already holds 30 provisional records, so the bound of 10 had no free place)                                                                         |
| Moved to open         | 1 (F5, filed `open (awaiting decision)` and demonstrated by a repository search)                                                                                   |
| Specs changed         | 0                                                                                                                                                                  |
| Plans filed           | 0                                                                                                                                                                  |
| Waiting in the ledger | 0                                                                                                                                                                  |
| Precision             | held 2/10 = 0.20; held or held in part 5/10 = 0.50                                                                                                                 |

## Records and commits

| Finding | Verdict                    | Record (`issues/`)                                                                                                                        | Commit    |
| ------- | -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | --------- |
| F5      | holds (HIGH → medium, gap) | `2026-11-29-back-office-a-commercial-fact-marked-ordering-ambiguous-is-accrued-and-paid-like-any-other.md`, open (awaiting decision)      | `f0d1c23` |
| F10     | holds; duplicate in part   | `2026-11-29-back-office-the-backup-estate-omits-the-vault-lock-snapshot-copies-and-no-document-bounds-their-retention.md`, evidence added | `141d07f` |

The F5 record's evidence is `git grep -n -e ordering_ambiguous -e ambiguity_group_key e8f121c -- .`. Its 15 lines hit only ingestion text, the fact table and its read functions, and none of the accrual, close or payout documents or commands. I re-ran it and checked each quoted line against the live output.

## Rejections and partial holds (reasons; quotes in `checks.json`)

- **F1, erasure journal protocol:** already specified: reviewer miss. `privacy.md` "The append protocol" has the conditional create (`If-None-Match: *`), the head CAS and torn-append repair. Erasure step 4 journals the intent before any deletion, so the claimed crash order cannot happen. The store-side tests are already deferred to staging by a dated decision in `back-office-database.milestones.org`.
- **F2, signed ingestion at the money boundary:** already specified: reviewer miss. The commercial-processing profile, which payouts inherit, is gated as not ready (`integration.md` l.676; `db/readiness-requirements.txt` l.165). Every fact already references an inbox row whose envelope `assert_inbox_envelope` checks. The rest is BOA-M4's plan.
- **F3, independent verifier:** already specified: reviewer miss. D23 already gives the verifier its own read-only credentials, a write-once sink in another account and an external watchdog. Its proof is assigned to BOA-M4b and BOA-M18, the launch gate.
- **F4, as-of replay:** holds in part, below the bar. The spec already states the limit ("frozen input identities are authoritative"; "a snapshot or revision mechanism this design does not have"). What holds is that other text over-promises; see the amendments below.
- **F6, terms review package:** a duplicate. The staff spec marks it `Open.`, and two open records already hold it, translations included.
- **F7, reconciliation confirmation evidence:** does not hold. The behaviour is deliberate, built and tested. Period close relies on run-level evidence (`reconciliation_run_id`), and no document requires per-object proof.
- **F8, objective timestamps:** holds in part, below the bar. Objective 5 starts at the quorum's `payout_approvals` row, while the register says a decision is approved "when its quorum's receipts are verified, never when approval rows were written". The entitlement half does not hold, because Objective 12 measures usable access. The objectives section is an unbuilt proposal, already tracked by `2026-10-27-back-office-objective-parameters-are-neither-tabled-nor-seeded.md`.
- **F9, clone pipeline:** already specified: reviewer miss. `reliability.md` l.222 makes the clone "Optional, and prohibited until the erasure-journal pipeline is built".

## Proposed amendments (not made; for the document owner)

1. **F5 (awaits the owner's decision, so no spec edit):** once the owner chooses, state one disposition rule for ambiguity groups in `metacraft-back-office-database.md` § Ordering item 4, and have `partner-finance.md`'s eligibility rule point to it rather than restate it. The record's option A (hold, as D20 and objectives 7 and 8 do) is the reviewer's proposal. The gap record for that later spec commit is the F5 record itself.
2. **F4:** drop the overstatement of predicate replay. That means the label `audit: "what did we act on?"` (DB spec l.1333), `schema.md` l.2168 ("reproduces what was paid") and l.2267 ("the selection is replayable"), and `db/commands/journal.sql` l.61. Either say that segment and cohort are reconstructed to within the writing transaction's duration, or freeze their ids on the journal row. The second is a design choice for the owner.
3. **F8:** Objective 5's "Measures" should start at the batch decision's `decision_approved_at` (its verified quorum).
4. **Editorial:** DB spec l.730–731 repeats a word across lines ("...changed.\*\* The" / "The digest rule").
5. **F2 side note:** register row l.5712 says the BOA-M4 end-to-end tests are ones "which the commercial-processing profile requires", but `db/readiness-requirements.txt` lists none of them. One of the two should change.
6. **F9 side note:** no milestone plans the optional clone pipeline. This is for the plan owner if clones are ever wanted.

## What only a live run or an operator decision can settle

- F5: the owner's choice of disposition (the record's Decision needed), then the pgTAP test the record sets out (accrue, seal and build on an ambiguous group).
- F10 and its record: the owner's (and counsel's) choice of retention for the locked copies, and whether the disclosed date must be verified against observed deletion.
- Whether the decision bound admits F5's record. No bound was given, and the tracker already holds 32 records awaiting a decision.

Files: `checks.json`, `ledger.md`, `ledger-waiting.json` (empty), `friction-notes-r6mc3.md` (7 entries). The checker clones are at `~/spec-review-filing/r6mc3-checkers/{a,b}` and were not modified.

STAGE E DONE (no spec edits). STAGE F DONE.
