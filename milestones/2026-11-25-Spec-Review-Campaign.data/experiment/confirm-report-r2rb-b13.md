<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r2rb-b13 (reprobuild-specs = reprobuild-pm, cluster `runquota-shared-memory-transport`)

> Manager-only document. It names private paths. Do not paste it into any public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (stage A)

- Every cited document is in the private `metacraft-labs/reprobuild-pm` (formerly reprobuild-specs). `gh` reports it PRIVATE with viewer ADMIN. Its `AGENTS.md` names `runquota` and `nim-shm-*` as governed there, with issues in `issues/`. Mainline is `latest`, with direct push and no managed hooks in the fresh clone. Records are Markdown with a header table, per the repository's `Provisional-Issue-Lifecycle.md`. The tracker spells the demonstrated state `confirmed`. `ah lint` does not apply.
- I made a fresh `--filter=blob:none` clone with full history (11,071 commits). It was at `latest` `4e685514` at the start and `9a1a2a5c` after the push. Code was read, not run, at nim-shm-lease `dev` `22e3100` and `agents` `c0ba8f7`, and at runquota `dev` `3fc2f25` and `agents` `93476ef`. runquota is public; nothing was written to it.
- Duplicate search:
  - open `issues/` grepped for the cited documents and for keywords (reap, reclaim, pending, seqlock, retirement, epoch, wake, watchdog);
  - names of deleted records via `git log --diff-filter=D --name-only -- issues`;
  - `milestones/` grepped for seqlock and epoch.

## Counts

|                                    | n                                                                                                                                                                                                         |
| ---------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)    | 10 (two checkers, five findings each)                                                                                                                                                                     |
| Held                               | 6: F1, F3, F4, F5, F6, F8                                                                                                                                                                                 |
| Held in part                       | 4: F2 (retirement half only), F7, F9, F10                                                                                                                                                                 |
| Rejected                           | 0 outright. Below the bar: F2's epoch-exhaustion half (unreachable: 47-bit epoch, boot-anchored segment, rejected path) and F10 (its open points are already listed in Shm-Queue-Library §1a and tracked) |
| Already specified                  | F9: **spec lags code** (the code and MV3 implement the full C11 seqlock; the spec held only the sketch). F10: open points already recorded, counted with the duplicates                                   |
| Duplicates                         | 7: F1, F2, F3, F4, F6, F7, F10. F8 merged as evidence into the F7 record                                                                                                                                  |
| Filed as provisional               | 1 (F5)                                                                                                                                                                                                    |
| Moved to open/`confirmed`          | 0                                                                                                                                                                                                         |
| Evidence added to existing records | 3 (F2, F6, F8)                                                                                                                                                                                            |
| Specs changed                      | 1 commit (F9)                                                                                                                                                                                             |
| Plans filed                        | 0                                                                                                                                                                                                         |
| Waiting in the ledger              | 0                                                                                                                                                                                                         |
| Deferred, untouched                | 6                                                                                                                                                                                                         |

**Precision.**

- Held or held in part, over checked: 10/10 = **1.0**.
- Strictly held: 6/10 = **0.6**.
- Clearing the bar: 9/10 (F10 does not).
- **New** to the tracker or spec: **2/10** (F5, and F9 as a spec correction).

The low novelty has a cause. Batch rb-b8 reviewed this same cluster at `c40c09c3` and filed five records on 2026-11-29 between 04:14 and 04:27. This batch's bundle was cut at 06:35 the same morning. See the friction notes.

## Verdicts (full text in `checks.json`)

1. **F1 holds; duplicate** of `2026-11-29-the-shared-memory-reaper-frees-a-grant-when-its-requester-dies-while-the-child-it-launched-still-runs.md`. Nothing added: that record already carries the same quotes from rb-b8 and nsg-b1.
2. **F2 holds in part; duplicate** of `2026-11-12-restarting-the-daemon-under-live-builds-over-admits-and-reconnect-is-unspecified.md` (path 3, also re-raised by rbq-b1 today).
   - Added: Protocol §"Daemon Retirement" now states "The rule counts connections, not sessions or leases".
   - Added: `runquota daemon stop` claims it "cuts off no build in flight". That claim fails for a supervisor-lost lease whose child still runs.
   - The epoch half is below the bar.
3. **F3 holds; duplicate** of `2026-11-29-a-registrar-suspended-…`. Nothing new of substance.
4. **F4 holds; duplicate** of `2026-11-29-two-shm-reapers-…` (already open, measured).
5. **F5 holds; new.** Filed provisional as `2026-11-29-a-paused-combiner-can-decide-a-pending-request-the-reaper-has-already-cleared.md`. The filer re-checked it in code:
   - the decision CAS expects `[epoch, ldNone]`;
   - `reclaimPass` leaves that word untouched and frees the slot;
   - a round paused past the grace then commits a grant into a free slot, or into a new owner's request it never fit-tested.
6. **F6 holds; duplicate** of `2026-11-29-a-live-combiner-stolen-from-…`. Added: a publisher paused _before_ it reads `observed` CASes the newer value back to its own epoch. This corrects that record's narrowing that "the newer value survives".
7. **F7 holds in part; duplicate** of `2026-11-29-a-grantor-or-ring-producer-…`. The record already carries the same correction (the library's bounded `combineUntilAnswered`). Nothing added.
8. **F8 holds; merged** into the F7 record as evidence. A dead role holder is never stolen from when every engine parks without a deadline, which is a different failure with the same decision (option 1, a mandatory bounded park, which must lead back into `tryCombine`).
9. **F9 holds in part → already specified: spec lags code.** The bullet "Even-odd counter, release-store to publish, reader retries" is the sketch that MV3 itself calls "not an implementation". `runquota_stats_table` implements the C11 seqlock with both fence pairs. Corrected in the spec.
10. **F10 holds in part, below the bar; duplicate** of the 2026-11-16 shm-queue ring record, whose "Needs owner decision" points 1 and 2 are exactly this finding. Shm-Queue-Library §1a cites them.

## Commits (all reprobuild-pm `latest`, pushed; `git ls-remote` = `9a1a2a5c`)

| Commit     | What                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `9f2c2a2c` | New record F5 (provisional)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `57a83cd7` | F2 evidence in the 2026-11-12 daemon-restart record                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `bb7e9a3b` | F6 evidence in the stale-combiner record                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `a61e7a39` | F8 evidence in the lost-wake record                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `9a1a2a5c` | spec `spec/RunQuota-Shared-Memory-Structures.md` §"Structures Not Yet Built" > "The published aggregate table": the seqlock is now stated as the C11 protocol (atomic 64-bit accesses, the writer's two release fences, the reader's acquire load and acquire fence, and the two pairs). **Gap record: none needed; the code already matches.** runquota `agents` `93476ef` `libs/runquota_stats_table/src/runquota_stats_table/publisher.nim`: `storeU64Relaxed(… OffSeq, s + 1)`, `releaseFence()`, relaxed key/payload stores, `releaseFence()`, `storeU64Relaxed(… OffSeq, s + 2)`. `runquota_stats_table.nim` `readSlot`: `loadU64Acquire` s1, relaxed loads, `acquireFence()`, `loadU64Relaxed` s2. Same on `dev` `3fc2f25`. |

All are path-limited commits with no attribution trailers. The spec commit carries no history and no mention of the review, and changes no status line.

## Confirmation (stage D)

Nothing moved to `confirmed`. F5 needs running software: a schedule-hook test in nim-shm-lease, with the plan in its record. F9 needed no issue: stale text that the code settles is corrected directly, per the guide.

## Proposed amendment not made

- **Transport §"Testing Requirements", "What is owed"** (from F10's check). It states the shm-queue repair (an anchor written between the ticket CAS and the blob copy) without the caveats that Shm-Queue-Library §1a and the 2026-11-16 record list. A reader of Transport alone would build the flawed repair. The DRY fix would make Transport point to §1a for the open points. I did not edit it: F10 was below the bar, and the repair's shape awaits the owner decision in that record.

## Only a live run or an operator can settle

- F5: the adversarial test (nim-shm-lease, `-d:shmLeaseScheduleHooks`, macOS arm64 and Linux).
- Pending owner decisions in the duplicate records:
  - the restart and reconnect recovery model (F2);
  - bounded park versus recoverable notification (F7/F8);
  - the shm-queue anchor tag and the pre-anchor window (F10).
- Whether any of the shm admission defects matter depends on the owner reopening shared-memory admission, which is provisionally rejected (`spec/RunQuota-Shared-Memory-Decision.md`).

## Notes

- I ran no online reviews, built nothing, and wrote nothing to a public repository. The checker clones were removed. My scratch clones (reprobuild-pm, runquota, nim-shm-lease) remain under the session scratchpad.
- No Markdown linter (markdownlint-cli2, typos, prettier) is installed on this host, so the changed files were not linted.
- Friction notes: 4 entries in `friction-notes-r2rb-b13.md`:
  - the cluster was re-reviewed hours after a previous filing;
  - the bound has no counting rule;
  - the repository has no `Spec-Writing.md`;
  - whether a finding that a pending decision already resolves gets a new record or an addendum.
