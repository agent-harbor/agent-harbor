<!-- cspell:disable -->

# Report, batch r9rbq2 (reprobuild-specs+runquota, cluster runquota-protocol-and-admission)

> Manager-only. It names private paths and a private tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement and preflight

- Specs: `reprobuild-pm` (the renamed `reprobuild-specs`). PRIVATE, mainline `latest`, direct push, ADMIN. Issues go in `reprobuild-pm/issues/` (its AGENTS.md: "Our own software, including every repository in the table above, goes in `issues/` here"). This matches `precedent/filing-report-reprobuild.md`.
- Code: `runquota`. PUBLIC. Read at `agents` (`3dd329a` / `6d739bd` during the checks). Nothing was written to it.
- Clones were made fresh with `--filter=blob:none`, so they have full history (`is-shallow` false). They are in `work/`.
- The cited documents did not change between the bundle commit `35b557d7` and the head `997b141a`.
- **Bound:** the tracker already holds 29 provisional records that name RunQuota in their header. That is over the bound of 10 before this batch starts (campaign.md §1.7 counts them). So no new provisional record was filed (friction note 1).
- **Checkers:** one fresh sub-agent per finding, at most two running at once. Each had its own worktree and saw only its own finding's text.

## Verdicts (`checks.json`)

| #   | Finding                                       | Verdict                                                    | Kind / severity after check | Outcome                                                                                                                                                                                                 |
| --- | --------------------------------------------- | ---------------------------------------------------------- | --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Daemon restart invalidates the ledger         | holds (corrected)                                          | gap / medium                | Duplicate of `issues/2026-11-12-restarting-the-daemon-under-live-builds-over-admits-and-reconnect-is-unspecified.md`. **Measured** and moved to `open (awaiting decision)`                              |
| 2   | Incus forwarder lifetime ≠ child lifetime     | holds (corrected)                                          | design / medium             | Already planned: RQE-M17 "Open (not covered)" in `milestones/2026-11-06-RunQuota-Everywhere.milestones.org`, and gap (2) in the spec. Not filed                                                         |
| 3   | Cross-user inspection authorization           | holds in part (`QuerySizing` bit 1)                        | contradiction / high        | Duplicate of `issues/2026-11-12-other-users-executions-are-readable-despite-must-not-be-able-to-read.md`. Evidence added                                                                                |
| 4   | Incomplete handshake kills the daemon         | already fixed                                              | stale / low                 | Fixed in runquota `fc6b698` (2026-08-26, on `agents` and `dev`), with a regression test. The checker ran 200 connect-and-close peers and the daemon stayed up. The stale "NOT FIXED" note was corrected |
| 5   | Pipelining serialization contract             | holds in part, below the bar                               | gap / low                   | The Ownership paragraph and the causal-ordering MUST already settle per-session order, and the daemon serves each connection serially. Corrections list                                                 |
| 6   | Jobserver IPC capabilities                    | does not hold                                              | —                           | The spec gives a "FIFO, mode 0600, in a fresh 0700 directory"; the token holder is the intended command tree; "RunQuota is not a security sandbox"                                                      |
| 7   | Shared-memory trust boundary not reviewable   | already specified: reviewer miss                           | —                           | `RunQuota-Shared-Memory-Transport.md` §"Trust and the privilege boundary" and the Structures and Decision specs exist; they were not in the bundle. No edit                                             |
| 8   | Frame-level limits and correlation            | holds in part, below the bar                               | gap / low                   | `header_len` is already explicit. Byte order and request-ID lifetime are unstated. Corrections list                                                                                                     |
| 9   | No global or per-owner daemon resource bounds | holds in part                                              | gap / medium                | No duplicate and no plan. Needs a run to demonstrate, and the bound is reached, so it is in **`ledger-waiting.json`**                                                                                   |
| 10  | Windows supervisor liveness                   | does not hold; residual: already specified, spec lags code | stale / low                 | The Windows row of the liveness table was updated                                                                                                                                                       |

## Counts

- Checked 10.
- Held 2 and held in part 4. Of those six, 4 clear the bar (1, 2, 3, 9).
- Rejected 4:
  - 6: specified.
  - 10: wrong premise.
  - 4: already fixed.
  - 7: reviewer miss.
- Duplicates 3: two existing records (1, 3) and one plan item (2).
- Filed as provisional: 0 (the bound was reached).
- Moved to `open`: 1 (the existing record of finding 1).
- Specs changed: 1.
- Plans filed: 0. One stale plan note and its measurement report were corrected.
- Waiting in the ledger: 1 (finding 9).
- **Precision:** 6/10 = 0.6 held or held in part; 4/10 = 0.4 above the bar. Of the four that clear the bar, three were already known to the tracker or a plan, so only one new defect came out of the batch (finding 9).

## Commits (reprobuild-pm `latest`, all pushed, each confirmed with `git ls-remote`)

| Commit     | What                                                                                                                                                                                               | Gap record                                                                                                                                                                                                                                                                          |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `d2569bcd` | `issues/2026-11-12-restarting-the-daemon-...md`: new evidence, the measured run with its control and output, status changed to `open (awaiting decision)`                                          | It is the record                                                                                                                                                                                                                                                                    |
| `91eb68c3` | `issues/2026-11-12-other-users-executions-are-readable-...md`: duplicate evidence entry                                                                                                            | It is the record                                                                                                                                                                                                                                                                    |
| `54825296` | `milestones/RunQuota-Observation-Store.milestones.org` M1 `:deferred:` (9) and `Measurements/RunQuota-Socket-Baseline-M1.md` now point to fix `fc6b698` (stale text, not a spec)                   | Not needed: fixed in `fc6b698`, and its test `tests/integration/t_connection_failure_does_not_stop_the_daemon.nim` is on `agents`                                                                                                                                                   |
| `a69df6c9` | **Spec**: `spec/RunQuota-Protocol-And-Client-Libraries.md` §"M2 Supervisor Liveness", Windows row: named-pipe closure is the liveness signal, and the pid comes from `GetNamedPipeClientProcessId` | Not needed, the code already matches. runquota `agents`: `libs/runquota_ipc/src/runquota_ipc.nim:2648` (`GetNamedPipeClientProcessId`), `:2836` (`ERROR_BROKEN_PIPE` ends the read), `libs/runquota_daemon/src/runquota_daemon.nim:6398` `cleanupConnection` → `cleanupLostSession` |

`ah lint` reports 2 errors in the milestones file. Both were already there and are unrelated: a missing `* Milestones` section, and the `last-updated` date format on line 12. Nothing in runquota was touched, so no `repro check` ran.

## Stage D: the measurement for finding 1

The checker ran a SIGKILL and restart under a live lease. I first tried it without moving the stale socket aside. That run was invalid: daemon 2 died with `Address already in use [OSError]`, and B ran with no reachable daemon. I then reproduced it properly, with the stale socket moved aside (`mv`) and a control:

- The control B0 was refused under daemon 1 (exit 1, "candidate does not fit").
- Under daemon 2, B was leased 8 CPUs (`"state":"running"`) while A's child, leased for the same 8 CPUs, was still alive.

The binaries were the 0.1.3 build from the Nix profile. The code path is unchanged at `agents`: `nextLeaseId: 1'u64`, nothing is persisted, and there is no `AdoptLease`. The full output is in the record's Confirmation section.

## Failing tests

- Finding 1: no test. Which behaviour to assert is the owner's choice among the record's five options, and a test written now would make that choice for the owner.
- Finding 10: no test. It was a document edit, and the code already matches.
- Finding 9: no test. It is not filed yet; its confirmation plan is in `ledger-waiting.json`.

## Proposed amendments (not made: they need the owner, or the task allows spec edits only for `open` findings)

1. Finding 2, Protocol §"Supervisor-Lost Orphan Policy". This sentence is contradicted by gap (2) in the same section: "the peer is the device's forwarder on the host, which lives as long as the device and so as long as the container the child cannot outlive".
   - The section also records history in the spec ("measured 2026-11-17", "recorded open").
   - The ideal design (a container-lifetime identity that does not depend on the forwarder) is undecided.
   - The gap stays planned in RQE-M17.
2. Finding 8, Protocol §"Encoding". State that the header is 24 bytes and that its integers are little-endian. I verified both in `runquota_codec` `writeU16/32/64` and `runquota_protocol.nim:293-329`. A direct edit would be safe, but it is held back by Stage E's scope.
3. Findings 5 and 8, §"Pipelining And Flow Control". Add three rules:
   - the daemon processes one connection's frames in receive order;
   - a `request_id` is unique among a connection's outstanding requests and is never reused (the client already only increments it);
   - a candidate id may not be reused after `CandidateWithdrawn`.
4. Finding 6, §"CLI" jobserver. Say what a nested bridge does when both inherited variables name an object that no longer exists.

## What only a live run or an operator decision can settle

- Finding 1: the restart-recovery design (options 1–5 in the record). The owner decides.
- Finding 3: whether `QuerySizing` bit 1 needs authorization (options A, B, C in the record). The owner decides.
- Finding 2: the container-lifetime identity for the incus proxy (RQE-M17). This needs a design decision, then an incus run.
- Finding 9: it waits for a place under the bound. Its demonstration needs a raw RQSP client that floods `OfferCandidates` on one connection.
- The bound itself: whether "10 unconfirmed for this project" counts the 29 records already in the tracker. If it does not, finding 9 should be filed now as provisional.

## Files

`checks.json`, `ledger.md`, `ledger-waiting.json`, `friction-notes-r9rbq2.md` and this report are in `~/spec-review-filing/r9rbq2`.

The clones are in `work/` (`pm` on `latest` at `a69df6c9`, clean). The checker worktrees are removed, and only their `chk/c*/TASK.md` files remain.
