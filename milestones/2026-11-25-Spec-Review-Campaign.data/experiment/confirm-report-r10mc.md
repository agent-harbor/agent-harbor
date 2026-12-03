<!-- cspell:disable -->

# Report r10mc (project metacraft-specs = metacraft-pm)

Date 2026-11-30. Cluster: bod-privacy-reliability-integration. All ten `file_first` findings were checked. The eight deferred findings stay in the ledger untouched.

Everything went to `metacraft-labs/metacraft-pm`, branch `latest`. The repository is private, and the viewer has ADMIN. Every push was a direct fast-forward; one push needed a rebase over a single upstream commit (`4cd2b35`, from another session, touching another file). `latest` is `8ca16a3` after the last push, and `git ls-remote` agrees.

- **Clones:** my own `metacraft-pm`, plus `work/cA` and `work/cB`, one per checker. All are blobless clones (`--filter=blob:none`), not shallow. The head was `e895bd0`. Since the bundle commit `a7134f3`, `privacy.md` and `reliability.md` are unchanged, and the `integration.md` and `metacraft-back-office-database.md` diffs do not touch any cited passage.
- **Checks on every changed file**, run in `nix develop`: markdownlint-cli2 and typos are clean, and `just check-editing-residue` and `just check-empty-sections` pass. `just check-links` reports 56 errors, none of them in `privacy.md` or the new link; they come from files I did not change.
- **Hooks:** none are installed in the clone. No `--no-verify`, no trailer, nothing public, nothing in agent-harbor or platform. No heavy build ran, so no `flock` was needed.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                        | n         | findings                                                              |
| -------------------------------------------------------------------------------------- | --------- | --------------------------------------------------------------------- |
| Checked (two independent checkers, each in its own clone, given only the finding text) | 10        | F0–F9                                                                 |
| Held                                                                                   | 8         | F0, F1, F2, F3, F4, F5, F6, F9                                        |
| Held in part                                                                           | 2         | F7, F8                                                                |
| Rejected                                                                               | 0         | —                                                                     |
| Duplicates of existing records                                                         | 5         | F1, F2, F3 (evidence added); F5, F6 (nothing new)                     |
| Duplicate of an earlier ledger entry                                                   | 1         | F0 (r6mc ledger F2)                                                   |
| Filed as provisional                                                                   | 0         | the tracker holds 29 `provisional` records, against a bound of 10     |
| Filed, and `open` because a search or comparison over the documents demonstrates them  | 4         | F4, F7, F8 (awaiting decision), F9 (the account half)                 |
| Specs changed                                                                          | 1         | F9 (`privacy.md`)                                                     |
| Plans filed                                                                            | 0         | the gap is in the F9 record; the other findings need decisions        |
| Waiting in the ledger                                                                  | 2 entries | F0, and F9's contact-versus-organization half (`ledger-waiting.json`) |

**Precision** (held divided by checked): 8/10 = **0.80**. Counting held in part, it is 10/10 = 1.0. But 6 of the 10 were rediscoveries of what earlier passes over this cluster had already filed or ledgered. New defects recorded: 4. Severity on check: both CRITICAL findings (F0, F1) fell to medium. F9 was filed as low (the checker said medium), because a real collision of Stripe ids across accounts is improbable.

## Per finding

| F                                             | Severity (finder → record)       | Verdict              | Reason / outcome                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Commit                                                           |
| --------------------------------------------- | -------------------------------- | -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------- |
| F0 unsigned journal tail                      | CRITICAL → medium, design        | holds                | Only `head.json` is signed. Readers adopt a correctly chained tail beyond it and replay it, which recreates the request and deletes wraps, and the checkpoint signs it. The spec's torn-append test requires this. The reach is a bucket-write credential without the signing key. It is a security weakness and needs an attack-shaped test. **Ledger** (same as r6mc F2).                                                                                                      | —                                                                |
| F1 restored vault, live epoch key             | CRITICAL → medium, contradiction | holds, **duplicate** | Duplicate of `2026-11-13-…restored-vault-reports-an-erased-destination-live.md` (open). New: the Erasure subsection puts the launch vault on `epoch_wrapped`, where a restored wrap still unwraps. The drill ("unreadable either way") and the harness model per-record key deletion. That undercuts the record's "fails closed" reasoning.                                                                                                                                      | `9796bf1`                                                        |
| F2 partial erasure destroys retained evidence | HIGH → medium, contradiction     | holds, **duplicate** | Duplicate of `2026-11-28-…acceptance-evidence-is-encrypted-under.md` (provisional). New: the retention section keeps payout destinations, while `bo_vault.erase_partner` destroys the `destination` family with no scope.                                                                                                                                                                                                                                                        | `87c2099`                                                        |
| F3 replay cannot reconstruct scope            | HIGH → medium, gap               | holds, **duplicate** | Duplicate of `2026-11-29-…recreated-without-its-scope….md` (open). New: the multi-subject case, since each entry names one subject.                                                                                                                                                                                                                                                                                                                                              | `dc3cb1a`                                                        |
| F4 PITR forgets exposure                      | HIGH → medium, gap               | holds                | The exposure set and the epoch registry exist only in the restorable database, the journal carries no epoch, and the restore manifest checks only the epochs the database knows. A restore to before a rotation can report a key `destroyed` while a retained later backup still unwraps it. Demonstrated by search.                                                                                                                                                             | record `0de80b0`, `open`                                         |
| F5 restored staff grant                       | HIGH → medium, gap               | holds, **duplicate** | Duplicate of `2026-11-29-…staff-grants-revoked-after-the-restore-point.md` (open, awaiting decision). It already covers the fresh-session case. Nothing to add.                                                                                                                                                                                                                                                                                                                  | —                                                                |
| F6 one predecessor cutoff                     | HIGH → medium, contradiction     | holds, **duplicate** | Duplicate of `2026-11-29-…several-account-streams.md` (open, awaiting decision). It already proposes an empty stream at position 0. Nothing to add.                                                                                                                                                                                                                                                                                                                              | —                                                                |
| F7 replay outcomes                            | HIGH → medium, design            | holds in part        | Each outcome is one `int8range`, so a `partial` answer with a middle sub-range leaves a two-piece remainder. Completion is containment over ranges the writer supplies. The finder's trigger was wrong: it is representable when the producer re-emits the full range. The request for delivered/already-held disjointness does not hold, because a re-delivery of a held event is a fulfilment by design. The table is not built and belongs to no milestone (existing record). | record `858892d`, `open`                                         |
| F8 alias HMAC kept in the journal             | HIGH → medium, contradiction     | holds in part        | Retirement "REMOVES the identifier" and calls keeping it the defect. The never-truncated journal, its mirror and the built replay (`suppressed_identifiers[].hmac`) keep the HMAC, under a key that is never destroyed. Corrected: _What This Does Not Achieve_ concedes indefinite retention, so this is a contradiction between sections, not an unnoticed retention.                                                                                                          | record `9c5e73f`, `open (awaiting decision)`                     |
| F9 identity lost in destructive operations    | HIGH → low, contradiction        | holds                | D15 keys Stripe identity by account and mode, while the journal's `suppressed_identifiers`, `bo_privacy.suppressed_references` and `bo_core.assert_customer_not_suppressed` use the bare id. Filed with the spec fixed. The second half (does a contact's erasure authorize deleting an organization's customer?) is a separate decision: **ledger**.                                                                                                                            | record `577baba` (narrowed `5dece23`, `8ca16a3`), spec `0340774` |

There were no rejections. The parts that did not hold are inside F7 (the disjointness request and the original trigger) and F8 (the claim that the retention went unacknowledged).

## Spec commits and their gap records

- **`0340774`** `spec(back-office): match an erased Stripe id with its account and mode`, `infrastructure/back-office/privacy.md`.
  - The journal entry's `suppressed_identifiers` is now `array of (kind, value, stripe_account_key, livemode)`.
  - _Ingestion Suppression_ matches a Stripe identifier together with its account and mode. It links to the owning rule in metacraft-back-office-database.md § Stripe Account Scope Is Part Of Identity rather than restating it, which removes the duplication.
  - The document carries no status line.
  - **Gap record:** `issues/2026-11-30-back-office-an-erasure-suppresses-a-stripe-id-without-the-account-and-mode-that-make-it-an-identity.md`, § Update (2026-11-30): the schema, the fence and `replay_journal_entry` still match the bare id. Its § Confirmation is the test of the change.
  - **No test:** the fix adds columns to `bo_privacy.suppressed_references` that the test must populate. A test written before the fix fails in setup, not for the stated reason, and pgTAP here has no expected-failure marker (friction note 4).
  - The published commit `5dece23` names the spec commit by its pre-rebase hash `5ffdf74`. `8ca16a3` corrects the record's text; the commit subject cannot be changed without rewriting published history.

No other spec was edited. Tests for the other open records:

- F4: no test. It needs the restore harness and two backups across a rotation, which is beyond this host's remit.
- F7: no test. The table is not built.
- F8: no test. It waits on a decision.

## Proposed amendments (not made)

1. **F7**, integration.md § `bo_billing.commercial_event_replays`:
   - make each disposition an `int8multirange`;
   - make completion equality, not containment;
   - tie delivered and already-held to the delivery and inbox rows;
   - freeze a signed finite high-water mark for a full resync.

   The design choice is the owner's. The table comment also says "The two ranges below" over three ranges.

2. **F1**: say which custody construction the launch vault uses. If it is `epoch_wrapped`, the vault refuses to unwrap until it has reconciled against the erasure journal, and the drill runs under a still-live epoch key. If it is per-record keys, the Erasure subsection should say so.
3. **F4**: make epochs and exposures recoverable from outside the rollback domain, have readiness reconcile the custodian's epoch keys, and report `inaccessible` when exposure history cannot be shown complete (the record's _Expected_).
4. **F8**: the record's _Decision needed_ (A: bounded, B: indefinite). Under A, the open entry-schema record's proposed `suppressed_identifiers` shape must not keep the HMAC permanently.

## Duplicate search

- **Open records:** grep of `issues/` at `e895bd0` for: torn, checkpoint, signed head, exposure, epoch, int8range, already held, full resync, lookup HMAC, alias, retire, `suppressed_identifiers`, `stripe_account_key`, object ID, billing owner. Hits were read; the duplicates are listed above.
- **History:** `git log -i -S` over `issues/` for 19 terms (full history; `is-shallow-repository` is `false`), and the names of all 112 records ever deleted. No resolved record matches.
- **Earlier campaign ledgers:** `~/spec-review-filing/*/ledger-waiting.json`. F0 matches r6mc F2.
- **Plans:** `infrastructure/back-office-database.milestones.org`. Nothing plans F4, F7, F8 or F9.

## What only a live run or an operator decision can settle

- **Decisions:**
  - F8: which retention rule governs.
  - F1: the launch vault's custody construction.
  - F9's ledger half: what a contact's erasure may do to an organization customer.
  - F5 and F6 already have their `Decision needed` sections.
- **Live runs:**
  - F0: an attack-shaped forged-tail test, kept as a patch in the private tracker.
  - F4: a two-backup, two-epoch restore drill.
  - F2/F3: their records' pgTAP plans.
  - F7: the plan in its record, once the table is built.
- **Operator:** metacraft-pm holds 29 provisional records against a bound of 10, and this cluster has now been reviewed at least four times. Six of ten findings were rediscoveries (friction note 1).

## Files

`checks.json` (ten verdicts with quotes, defeaters and corrections), `ledger-waiting.json` (2 entries), `friction-notes-r10mc.md` (5 notes), this report. The checkers' clones `work/cA` and `work/cB` are removed after this report; my clone `metacraft-pm` is kept.
