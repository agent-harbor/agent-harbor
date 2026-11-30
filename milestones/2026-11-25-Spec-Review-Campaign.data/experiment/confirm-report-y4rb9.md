<!-- cspell:disable -->

# Report y4rb9: reprobuild-specs, cluster runquota-shared-memory-transport

> Manager-only. It names private paths in reprobuild-pm.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edit) · STAGE F DONE

## Where things went

- Every cited document is in `reprobuild-specs`, which is now `reprobuild-pm` (private, `metacraft-labs/reprobuild-pm`, mainline `latest`, direct fast-forward push). Its tracker is `reprobuild-pm/issues/`, the Markdown header-table format (as in `precedent/filing-report-reprobuild.md`). Nothing was written to a public repository.
- The bundle commit `01ef6fb7` is an ancestor of `latest`, and the six cited files did not change between them. Clone with full history (`--filter=blob:none`, `is-shallow-repository` = false). No managed hooks in the clone. Three pushes, each a plain fast-forward on the first attempt. Tip after the last push: `2245f78a`.
- Checkers read runquota `agents` `e7c5c27`, nim-shm-queue `agents` `4ef19fe` and nim-shm-lease `agents` `c0ba8f7`.
- The agent-harbor/platform HOLD did not apply: nothing was pushed to them. **Pending push to agents: none.**

## Counts

|                                | n                                                                                                                                      |
| ------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------- |
| Checked                        | 10                                                                                                                                     |
| Hold                           | 2 (#1, #4)                                                                                                                             |
| Hold in part                   | 3 (#2, #7, #9)                                                                                                                         |
| Rejected / already specified   | 5 (#3, #5, #6, #8: `already specified: reviewer miss`; #10: `already specified: spec lags code`)                                       |
| Duplicates of existing records | 4 (#1, #2, #3, #9); evidence added in `2245f78a`                                                                                       |
| Filed provisional              | 1 (#4)                                                                                                                                 |
| Moved to open                  | 1 (#7, by a comparison of the documents; it was filed directly as `open (awaiting decision)` because the comparison ran before filing) |
| Specs changed                  | 0                                                                                                                                      |
| Plans filed                    | 0                                                                                                                                      |
| Waiting in the ledger          | 0 (`ledger-waiting.json` is `[]`; the `deferred` list was empty)                                                                       |

**Precision.** Held, counting hold-in-part, over checked: 5/10 = 0.5. Held in full: 2/10 = 0.2. New and above the bar: 2/10 (#4, #7).

## Records (reprobuild-pm `latest`)

| #          | Record                                                                                                                                                                                                            | Status                                                                                                   | Commit     |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- | ---------- |
| 4          | `issues/2026-11-29-a-delayed-budget-cache-recompute-can-overwrite-a-newer-one-so-budgetexact-fails-at-quiescence.md`                                                                                              | provisional (GAP, Low)                                                                                   | `46f5c2d6` |
| 7          | `issues/2026-11-29-querypressure-answers-every-owners-groups-and-sessions-on-any-connection-against-the-per-user-read-boundary.md`                                                                                | open (awaiting decision) (CONTRADICTION, Low). The grep comparison and its output are under Confirmation | `36248420` |
| 1, 2, 3, 9 | Dated evidence added to `2026-11-29-a-grantor-or-ring-producer-…`, `2026-11-29-the-shared-memory-reaper-frees-a-grant-…`, `2026-11-16-shm-queue-ring-drain-stalls-…`, `2026-11-29-sm-4-promises-a-bounded-wait-…` | unchanged                                                                                                | `2245f78a` |

## Per finding (full verdicts and quotes in `checks.json`)

1. **Idle-token crash window.** Holds (Medium). Duplicate of the grantor/ring-producer record filed by batch rb-b8. New evidence: the hook `slpBeforeObsSignal` already sits at the window, and the kill-injection suite kills there but asserts only lease admission.
2. **Reaper vs a dead supervisor's live child.** Holds in part (Low, latent: shm admission is provisionally rejected). Duplicate. New evidence: Structures §"Reservation Reclamation" and Transport §5 describe socket closure as the liveness signal that releases a reservation, and Protocol §"Sessions" denies that.
3. **Ring wedge on reserve-without-publish.** Already specified (`Shm-Queue-Library.md` §1a, Structures §"Coverage boundaries"), and an existing record awaits an owner decision on it.
4. **Budget-cache stores out of order.** Holds (Low). New. `refreshBudgetCache` reads the sum and then does a plain store, so a delayed recompute overwrites a newer one. The TLA+ refresh is atomic and the model has no release. Filed provisional with a hook-driven test plan.
5. **Single consumer not enforced.** Already specified: "Single consumer is a contract, not an enforcement." No daemon consumes the ring.
6. **Multi-word arbitration.** Rejected. It is listed under "Structures Not Yet Built", `claimWords` rolls back multi-word claims, and runquota uses neither mechanism.
7. **Cross-user inspection.** Holds in part. `QueryPressure` (Protocol) answers every owner's groups and sessions on any connection. Observation-Store says a user "MUST NOT be able to read … another user's … reports" and that queries are "scoped to the calling uid by default". The daemon follows the Protocol. Rejected parts: the claimed acknowledgement of cross-user visibility is not in the text; the disclosure from the aggregate stats table is a recorded sharing decision; a privilege tier would contradict the spec's unprivileged widening.
8. **Release CAS outside the epoch fence is unverified.** Already specified, in three places in Structures.
9. **SM-4 bounded wait.** Holds in part. Duplicate of the SM-4 record, which is open (awaiting decision) and already covers what remains.
10. **Adoption evidence.** Already specified: `RunQuota-Shared-Memory-Decision.md` rejects adoption provisionally and keeps socket admission. What remains is stale status text, covered in the next section.

## Stage E: no spec commit, and why

- #7 is open, but which statement governs is the owner's decision. The record proposes answer 3: group figures are host telemetry, and session entries are scoped to their owner. An agent does not choose. DRY check: the rule for reading another user's data sits in Observation-Store §"Per-user records, host-wide capacity", and the Protocol states its own contrary rule for `QueryPressure`. Whichever answer is chosen, the fix should state the rule once (Observation-Store) and have the Protocol bullet point to it.
- #4 is provisional, so it gets no spec edit.
- **Proposed amendment (#10, not made).** In `spec/RunQuota-Shared-Memory-Transport.md`, the "Conditions for adoption" table, row 1, says "**No — never measured** … deferred to the integration boundary". The "Implementation Status" row "Socket baseline measurement | ☐ | Deferred…" says the same. Both contradict the same section's blockquote ("ANSWERED, AND THE ANSWER IS NO … 5.7 ms per build, 0.006%") and `Measurements/RunQuota-Socket-Baseline-M1.md`. Proposed: row 1 becomes "**No — measured, and not met** (0.006% of a 66-action build; the parallel-test-run half is measured only over a bounded window)", and the status row becomes ✓ with a link to the M1 baseline. I did not edit, for two reasons. The document's banner says it "is kept as written … annotated where the measurements have overtaken them; nothing else is revised", so the owner treats it as a frozen record. And the M1 document itself says its wall-time fraction for the parallel test run is not measured. The wording of the annotation is the owner's call. `Measurements/RunQuota-Shm-Preemption-Study.md` §"What M8 still needs" item 1 (M1 still to do) is stale in the same way.
- **Proposed amendment (#2, belongs to the reaper record's fix).** Correct the two sentences quoted in that record's 2026-11-29 entry when the record is resolved.
- Observation, not acted on: Structures keeps a "Structures Not Yet Built" section and per-section statements of what is unbuilt or unmodelled (#6, #8). These are status statements inside a spec. Under Spec-Driven-Development they belong in a milestones file. The reviewer was tripped by four of them (#3, #5, #6, #8).

## Only a live run or an operator can settle

- #4: the hook-driven test in nim-shm-lease (macOS arm64) under the record's "Confirmation".
- #7: the owner's answer under "Decision needed". After that, a daemon test with two real uids.
- #1, #2: the confirmation tests already planned in those records.
- #10 and #2: whether to annotate the frozen Transport text.

## Process notes

- Two checkers, ten checks, about 0.83M sub-agent tokens in total. Each checker got one finding per message, so each saw its earlier findings (friction note).
- The cluster had already been filed twice today, so most of this batch's cost went to re-finding known records (friction note).
- Friction notes: `friction-notes-y4rb9.md` (5 entries).

## Cleanup

The scratch clones (`w`, `c1`, `c2` in the session scratchpad) were removed once `git ls-remote` showed `latest` = `2245f78a`, the same as the local HEAD. In this directory only these files were written: `checks.json`, `ledger.md`, `ledger-waiting.json`, `friction-notes-y4rb9.md` and `report.md`.
