<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r10rbq (reprobuild-specs + runquota, cluster `runquota-protocol-and-admission`)

> Manager-only. It names private paths (reprobuild-pm). Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (Stage A)

- Every cited document is in `reprobuild-specs` = `reprobuild-pm` (renamed 2026-10-02; private; ADMIN). The tracker is `reprobuild-pm/issues/`: Markdown records with a header table, as in `precedent/filing-report-reprobuild.md` and batches r6rbq and r9rbq. Mainline `latest`, direct fast-forward push, no managed hooks.
- `runquota` (`metacraft-labs/runquota`, PUBLIC) was read at `agents` and nothing was written to it.
- Fresh `--filter=blob:none` clones (not shallow). Read at reprobuild-pm `latest` `b13504a0` (checkers) and `039dbde2` (my comparisons), and runquota `agents` `70ffa4f`. The bundle had reprobuild-pm `fe9a1e70` and runquota `c2fef08f`.
- Duplicate search: I grepped the open `issues/` by term (lease, retire, orphan, sub-lease, jobserver, `CandidateWithdrawn`, `OfferCandidates`, `--benchmark`, class socket, vsock/CID). I listed deleted issue names (`--no-renames --diff-filter=D`) and ran `git log --grep` over `issues/`. I also read the prior batches' `checks.json` and `ledger-waiting.json` (rbq-b1 … r9rbq).
- The bound was already exceeded before this batch: 36 `provisional` RunQuota records against a limit of 10. So no new provisional record could be filed. Both new records were demonstrated first and filed `open`.

## Counts

|                                                      | n                                                   |
| ---------------------------------------------------- | --------------------------------------------------- |
| Checked (2 independent checkers, own working copies) | 10                                                  |
| Held                                                 | 6 (F1, F2, F3, F4, F7, F8)                          |
| Held in part                                         | 2 (F5, F10)                                         |
| Rejected                                             | 2 (F6, F9: both `already specified: reviewer miss`) |
| Duplicates (evidence added to existing records)      | 6 findings → 7 records (F1, F2, F3, F4, F5×2, F7)   |
| Filed as provisional                                 | 0                                                   |
| Filed and moved to open (Stage D, by comparison)     | 2 (F8, F10; both `open (awaiting decision)`)        |
| Specs changed                                        | 2 commits                                           |
| Plans filed                                          | 0                                                   |
| Waiting in the ledger                                | 0                                                   |

**Precision** (held in full or in part, divided by checked) = 8/10 = 0.80. Held as written: 6/10. New defects not already on file: 2/10. This was at least the seventh review of this cluster, and 6 of the 8 findings that held are known records.

## Verdicts (quotes in `checks.json`)

| #   | Finding                                            | Verdict                                        | Outcome                                                                                                                                                                                                                                       |
| --- | -------------------------------------------------- | ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| F1  | Replacement daemon grants capacity still in use    | holds (GAP, Medium; review said Critical)      | dup: `2026-11-12-restarting-the-daemon-under-live-builds-over-admits-and-reconnect-is-unspecified.md` (path 3)                                                                                                                                |
| F2  | "No child reported" treated as "no child exists"   | holds (GAP, Low)                               | dup: `2026-11-29-a-supervisor-that-dies-between-spawning-its-child-and-leaserunning-…md`                                                                                                                                                      |
| F3  | Watched pid is not proof of the tree's lifetime    | holds (GAP, Medium)                            | dup: `2026-11-29-a-supervisor-lost-lease-is-released-when-its-root-process-exits-…md`                                                                                                                                                         |
| F4  | Granted sub-lease runs with no reservation         | holds (DESIGN, Medium)                         | dup: `2026-11-29-granted-sub-leases-keep-running-…md`. Its parent-eligibility sub-claim was stale text, corrected in the spec (below)                                                                                                         |
| F5  | Request flag crosses the user-data boundary        | holds in part (CONTRADICTION, High)            | dup: `2026-11-12-other-users-executions-are-readable-…md` (QuerySizing bit 1) and `2026-11-29-querypressure-answers-every-owners-…md`. Redaction `none` is not the harm in itself                                                             |
| F6  | VM usage reports vs non-revocable host grants      | **rejected**: already specified, reviewer miss | Build-Engine § "VMs and containers" states the lending, bounds it (CPU only, at most the VMs' vCPUs) and justifies it as RQE-AREQ13. Protocol § Security And Trust (RQE-M18) discloses CID squatting. Batch r4rbq C2 reached the same verdict |
| F7  | Nested `runquota run` deadlocks an idle host       | holds (GAP, Medium)                            | dup: `2026-11-12-nested-runquota-clients-have-no-lease-inheritance-…md`, owner question 3                                                                                                                                                     |
| F8  | `--benchmark` succeeds without any lease           | holds (CONTRADICTION, Medium)                  | **new, open (awaiting decision)**                                                                                                                                                                                                             |
| F9  | Class-socket authorization lost on group join      | **rejected**: already specified, reviewer miss | Build-Engine § "One daemon socket per reservation class" (operator decision 2026-11-23) refuses the join. Covered by `t_class_claims.nim` and `tests/integration/t_class_sockets.nim`                                                         |
| F10 | Pipelined withdrawal has no winner against a grant | holds in part (GAP, Low)                       | **new, open (awaiting decision)**. The race is not live because nothing implements withdrawal. The defect is six listed message names with no wire form                                                                                       |

## Commits (reprobuild-pm `latest`, pushed; remote tip `f1a9d999` = local HEAD, one push, no hook, nothing bypassed)

| Commit     | What                                                                                                                                                                                                      |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `7c4baf8f` | Dated "found again" entries in the 7 duplicate records (F1, F2, F3, F4, F5×2, F7)                                                                                                                         |
| `b0488f7a` | F8 `issues/2026-11-30-runquota-acquire-benchmark-runs-its-command-unleased-when-no-session-can-be-had-against-the-promise-of-an-isolated-grant.md`                                                        |
| `3dfa68bd` | F10 `issues/2026-11-30-six-rqsp-lease-message-names-including-candidatewithdrawn-have-no-wire-form-so-a-pipelined-withdrawal-has-no-defined-outcome.md`                                                   |
| `95e18373` | spec: `RunQuota-Protocol-And-Client-Libraries.md` § "Nested bridges". The overview no longer restates the parent condition ("refuses it if the parent is not running"); it points to _Wire and admission_ |
| `f1a9d999` | spec: `Test-Designs/RunQuota-Basic-Acquire.md` § "Failure Semantics". "daemon unavailable produces a clear error" is replaced by a pointer to Protocol § "An endpoint that refuses the client"            |

Lint: `markdownlint-cli2` reports no errors in the 11 touched files (the whole-repo run fails on older files), and `typos` returns rc 0. `ah lint` does not apply, because the records are Markdown in the tracker's own format.

**Stage D evidence** (the commands and output are in each record's "Confirmation"):

- **F8**: a grep comparison. It finds the CLI and Validation Criteria promise ("waits for an isolated grant before starting the command"), the fallback rule listing `acquire -- CMD` as unleased, and `absent` with no warning. "benchmark" occurs 0 times in the fallback section. The `acquire` code returns through `runStandaloneAcquire` before `if benchmark:`. Side measurement: the installed `runquota 0.1.3` runs `acquire --benchmark` with an absent socket at once, silently, exit 0. That binary predates the fallback rule, and the record says so.
- **F10**: the names in § "Lease Messages" compared with runquota's message registry. 6 of 16 names (`RequestLeaseBatch`, `LeaseBatchResult`, `CandidateDecisionBatch`, `CandidateAccepted`, `CandidateRejected`, `CandidateWithdrawn`) have no registry entry, and the spec gives no kind number. `git grep -i withdraw` finds no implementation.

## Stage E: spec commits and their gap records

- `95e18373` (F4 sub-claim, spec lags code). **Gap record: none needed; the code already matches.** runquota `agents` `70ffa4f` `parentHolds`: `parent.state in {leaseStateGranted, leaseStateStarting, leaseStateRunning}`, which is the _Wire and admission_ rule. The rule now lives in one place (DRY). The F4 duplicate entry mentions it. No test: document edit.
- `f1a9d999` (stale test design found while checking F8). **Gap record: none needed; the code already matches.** `runquota_cli_support.nim` `acquire`: `NO DAEMON IS NOT AN ERROR (OS-4, §"Standalone mode")`, then `unleasedFallback` / `RUNQUOTA_STRICT`. The test design now points to the Protocol instead of stating a second rule. No test: document edit.
- F8 and F10: no spec edit. The ideal design is an owner choice, and each record lists the options and a proposal. No test: the expected behaviour awaits that decision, and for F10 nothing implements withdrawal yet. Both records describe the test the fix owes.

**Proposed amendments (not made):**

1. F7: Protocol § "Nested bridges" _Wire and admission_, "giving width back from a bridge to such a client needs resizing (RQE-M9)". This names no remedy, because Resizing never narrows below the grant. It should follow the answer to question 3 of the nested-clients record. Gap record: that record.
2. F1: `Test-Designs/RunQuota-Crash-Recovery.md` § "Expected Behavior" says both "daemon restart reconstructs durable state or marks it explicitly corrupt" and that live-lease handling "is undecided". This resolves with the restart record's decision. Gap record: that record.
3. F3: Protocol § "Sessions" says "proves that the process tree was terminated", while § "Supervisor-Lost Orphan Policy" judges one pid. The scope should be stated once, after the root-process record is decided. Gap record: that record.
4. F10: if the owner picks answer 2, § "Lease Messages" lists only the registered messages under their wire names (`LeaseDecisionBatch`), and "withdrawals" is dropped there and in Build-Engine § "Candidate Offers".

## What only a live run or an operator decision can settle

- Owner decisions: F8 (whether `--benchmark` is exempt from the unleased fallback; proposed: yes, it refuses), F10 (keep and define withdrawal, or drop it; proposed: drop). The decisions already pending in the restart, nested-clients, other-users and QueryPressure records still govern F1, F7 and F5.
- Live runs: F8 against a build of runquota `agents` (I ran only the installed 0.1.3). F2 and F3 need the provisional records' adversarial tests (a crash between spawn and `LeaseRunning`; a root exiting while a forked worker runs). I did not run or build any of these here.

## Cleanup

The checker working copies were deleted (`chkA`, `chkB`), as was the probe directory `/tmp/rqb.Vn3AbL`, one deletion per call. No daemon was started. The pm and runquota clones remain in the session scratchpad. Nothing was written to runquota.
