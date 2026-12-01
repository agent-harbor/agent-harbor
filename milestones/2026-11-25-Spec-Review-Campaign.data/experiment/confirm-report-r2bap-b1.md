<!-- cspell:disable -->

# Report: spec-review batch r2bap-b1 (agent-harbor\_\_platform, round 2)

Session confirm-r2bap-b1@spec-review, 2026-11-29. Clusters: platform-admin-operations, platform-go-to-market, platform-partner-program (no `file_first` finding came from platform-billing-commercial).

## Counts

| Measure                                   | Count                                                                                                                                                      |
| ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Findings checked                          | 10 (all of `file_first`; 8 by two independent checkers, #2 and #8 by re-reading the quotes of their existing checked records)                              |
| Held as written                           | 6 (#0, #3, #5, #6, #7, #9)                                                                                                                                 |
| Held in part                              | 2 (#1: the "nothing defines the outcome" and "purchased inference" parts fail; #4: Website-IA §1 and its Pricing row already carry Agent Harbor inference) |
| Rejected                                  | 0                                                                                                                                                          |
| Duplicates                                | 3 (#1, #2, #8, of records filed 2026-11-28); evidence appended to each in `de5f467`                                                                        |
| Already planned (not filed)               | 1 (#3: agent-harbor `milestones/Hosted-Tenant-Isolation.milestones.org` M10, blocked on an owner decision)                                                 |
| Filed as provisional                      | 0                                                                                                                                                          |
| Filed `open` (demonstrated by comparison) | 5 (#0, #4, #6, #7, #9; #7 is `open (awaiting decision)`)                                                                                                   |
| Specs changed                             | 1 commit (`c9ec5c2`, #0)                                                                                                                                   |
| Plans filed                               | 1 amendment of an existing plan (ECP milestones M17, in `c9ec5c2`)                                                                                         |
| Waiting in the ledger                     | 1 (#5, `ledger-waiting.json`: the platform tracker already held 10 provisional records)                                                                    |

Precision: held, in full or in part, ÷ checked = 10/10 = **1.0**. New and filed ÷ checked = 5/10 = **0.5**: three findings were round-1 duplicates and one was already planned.

## Preflight

- Owner and tracker: every cited document is a platform spec except agent-harbor `specs/Glossary.md` and `specs/Superseded-Models.md`, which are cited as context only. All records therefore went to `agent-harbor/platform` `issues/`, Markdown table records, branch `agents`, following precedent. Visibility is INTERNAL and permission ADMIN. agent-harbor-pm (PRIVATE) was searched as its deviation register asks and has nothing related. Nothing was written to a public repository.
- Clones: blobless with full history (`is-shallow-repository` false) in `work/`: platform `agents` 3245e5b, agent-harbor `agents` 91f6affd14, pm `latest` 2121109. The cited specs are identical between the review snapshot (9c49f36 / f75b7d7ab6) and these tips.
- Bound: platform `issues/` held 10 `provisional` records before this batch, so the bound was already full.

## Records (platform `agents`, pushed; tip 79275f0)

| #       | Record (`issues/`)                                                                                                                                      | Status                                     | Commit                   |
| ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------ | ------------------------ |
| 0       | `2026-11-29-the-operator-console-erasure-saga-purges-and-certifies-without-confirming-executors-terminated-or-billing-closed.md`                        | open (spec amended, awaiting owner review) | 45a507b, updated 79275f0 |
| 6       | `2026-11-29-cell-migration-publishes-the-destination-before-the-source-has-settled-the-writes-it-accepted-before-the-fence.md`                          | open                                       | 267ff89                  |
| 9       | `2026-11-29-origins-must-check-the-current-cell-assignment-version-on-every-request-but-the-directory-gives-them-only-an-eventually-consistent-copy.md` | open                                       | 160c885                  |
| 4       | `2026-11-29-pagers-b-and-c-sell-only-bring-your-own-subscriptions-while-every-paid-page-must-also-offer-inference-from-agent-harbor.md`                 | open                                       | 2460067                  |
| 7       | `2026-11-29-pagers-c-f-and-g-place-per-action-attribution-in-three-different-tiers.md`                                                                  | open (awaiting decision)                   | 23dae6b                  |
| 1, 2, 8 | dated evidence entries in the three 2026-11-28 records                                                                                                  | unchanged                                  | de5f467                  |

Each record carries its comparison command and the literal output. I ran each command at 3245e5b before filing, and pasted the real output after a first draft of #6's turned out wrong. Both pushes were fast-forwards. `repro check --mode pre-push` printed "not a workspace; nothing to enforce", so **no gate ran**. All commits are docs-only and no hook was installed. `--no-verify` was not used. Prettier 3.6.2, with the parent's config, ran on every changed file. cspell did not run (friction note). `ah lint` does not apply, because platform records are Markdown. No commit carries a trailer.

## Spec change and its gap record

- `c9ec5c2` (#0), `specs/Operator-Console-PRD.md` Flow L steps 11 and 13 and the closing paragraph. Flow L now drives the erasure job through the organization deletion saga of `Platform-Commercial.md`, which owns the order of the steps and the executor-termination and billing-close barriers. The per-subject erasure of ECP §5.2 runs at the purge step, and the certificate is issued at `purged`. This removes the restated step list, which was the duplicated rule (DRY). The document stays `Status: Draft`.
  - **Gap record:** `specs/Enterprise-Control-Plane.milestones.org` M17, deliverable "Lifecycle & Offboarding", its Notes, and a new pending test, `e2e_boa_erasure_certificate_waits_for_executor_termination_and_billing_close`. These are in the same commit and recorded in the issue (79275f0). The saga itself already matches the text: `crates/ah-platform-api/src/org_deletion.rs` holds `terminating_executors` until every executor is confirmed terminated.

## Proposed amendments (not applied: each needs a design or wording choice I am not sure of)

- #6, `Platform-Deployment-Topology.md` cell migration: settle every pre-fence write (commit it in the destination or abort it with a resumable marker) as a barrier before `destination_active`, and keep `source_draining` for read streams and the reconnect signal. Also state what a fenced mutation gets while the destination is not yet authoritative. The alternative is a forwarded write log with a barrier before `source_retired`.
- #9, same document: say how an origin obtains a version at least as new as the last publish. The options are a version-fenced serving lease that the migration revokes before publishing, or an authoritative read on each request, and in either case fail closed when the origin cannot establish it. The choice trades cutover latency against the request path.
- #4, both pager files, Pagers B and C, plus the Home and Team rows of Website-IA §2: add the second purchase mode (inference from Agent Harbor), drawn from `Platform-Commercial.md` § Revenue Streams. The pagers are blind-test artifacts, so whether a new round is needed is the marketing owner's call.
- #7 needs the owner's decision on which tier includes per-action attribution. The record has `## Decision needed` with three answers.

## Not filed

- #3, holds, already planned. The runbook §C2 says in plain words that these holds have no release. The owner spec (agent-harbor `Hosted-Tenant-Isolation.md` § Open decisions) and milestone M10 (blocked) already carry the question. No new evidence was added to the plan.
- #5, holds, low, waiting: no specified lifecycle for partner-sold orders (provisioning, idempotent retry, cancellation, customer versus partner delinquency). Its full text is in `ledger-waiting.json`. It needs a provisional record, and the bound is full.

## What only a live run or an operator decision can settle

- Owner review of `c9ec5c2`. An agent does not approve a spec, and the #0 record stays open until the owner accepts or reverts the amendment.
- #7: the attribution tiering (owner decision).
- #6 and #9: the migration and serving designs. Their behavioural tests belong in `Platform-Deployment-Topology.milestones.org` M1, which is unbuilt.
- #4: the copy and the blind-test question.
- #2 and #8 were already awaiting decisions, and stay so.
- Whether a gate would pass these commits from a workspace checkout. None ran here.

## Files

`checks.json` (10 verdicts), `ledger.md`, `ledger-waiting.json` (1), `friction-notes-r2bap-b1.md` (5 entries). The clones stay in `work/`. The checker worktrees were removed.

STAGE F DONE
