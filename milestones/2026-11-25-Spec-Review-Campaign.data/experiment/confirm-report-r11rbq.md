<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r11rbq (reprobuild-specs + runquota, cluster `runquota-protocol-and-admission`)

> Manager-only. It names private paths (reprobuild-pm). Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (Stage A)

- Every cited document is in `reprobuild-specs`, which is now `reprobuild-pm` (private; push access confirmed with `gh api`: `permissions.push=true`, `private=true`). The tracker is `reprobuild-pm/issues/`. Records there are Markdown with a header table, per `precedent/filing-report-reprobuild.md` and batches r6rbq–r10rbq. Mainline is `latest`: direct fast-forward push, no managed hooks.
- `runquota` (public) was read at `agents` `70ffa4f`. Nothing was written to it.
- I made fresh `--filter=blob:none` clones with full history, not shallow: one for me and one per checker. Everything was read at reprobuild-pm `latest` `a8ca4fd1`. The bundle was reprobuild-pm `fe9a1e70` / runquota `c2fef08f`, **the same snapshot batch r10rbq reviewed**.
- Duplicate search:
  - grep of the open `issues/` by term (sub-lease, `RUNQUOTA_PARENT_LEASE`, jobserver plus nested/deadlock, fail-closed/`RUNQUOTA_STRICT`/unleased, vsock/CID, class socket, tenant);
  - the resolved record `2026-11-24-a-client-refused-by-the-host-socket-…` (status resolved; it carries the operator decision);
  - the prior batches' `checks.json` (r4rbq, r5rbq, r10rbq).
- Bound: 37 RunQuota records are `provisional` against a limit of 10, so no new provisional record could have been filed. None was needed.

## Counts

|                                                                         | n                                                                                         |
| ----------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| Checked (2 independent checkers, own working copies, finding text only) | 10                                                                                        |
| Held                                                                    | 6 (F1, F2, F3, F4, F7, F10)                                                               |
| Held in part                                                            | 2 (F5, F9)                                                                                |
| Rejected                                                                | 2 (F6, F8: both `already specified: reviewer miss`)                                       |
| Duplicates (evidence added to existing records)                         | 7 findings → 7 records (F1, F2, F3, F4, F7 ×2 records, F9 → restart record, F10)          |
| Filed as provisional                                                    | 0                                                                                         |
| Moved to open                                                           | 0 (no new record. F5 was demonstrated by comparison and corrected directly as stale text) |
| Specs changed                                                           | 1 commit (F5)                                                                             |
| Plans filed                                                             | 0                                                                                         |
| Waiting in the ledger                                                   | 0                                                                                         |

**Precision:**

- Held in full or in part, divided by checked: 8/10 = 0.80.
- Held as written: 6/10.
- New defects not already on file: 1/10 (F5's stale lines; F9's held limb was already recorded).

## Verdicts (quotes in `checks.json`)

| #   | Finding                                          | Verdict                                   | Outcome                                                                                                                                                                                                                                                                                                                                          |
| --- | ------------------------------------------------ | ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| F1  | Replacement daemon grants capacity still in use  | holds (GAP, Medium; review said Critical) | dup: restart record. Adds Host-Configuration item 3, "safe while builds run"                                                                                                                                                                                                                                                                     |
| F2  | Missing child pid treated as proof of no child   | holds (GAP, Medium)                       | dup: spawn-to-`LeaseRunning` record. Adds: `runquota_exec` has the same window; `cleanupRegistered` is stored and never read                                                                                                                                                                                                                     |
| F3  | Leader/supervisor/forwarder death ≠ empty tree   | holds (GAP, Medium)                       | dup: root-process orphan record                                                                                                                                                                                                                                                                                                                  |
| F4  | Live sub-lease loses its backing                 | holds (DESIGN, Medium)                    | dup: granted-sub-leases record                                                                                                                                                                                                                                                                                                                   |
| F5  | Release gate vs default launcher                 | holds in part (STALE, Medium)             | spec fix `4e9d11bb`. Not held: Basic-Acquire already defers to the rule; the bypass and Nix-hook scope was decided by the operator. The managed/required "profiles" would change the 2026-11-23 operator decision, so they are a question for the developer, not a defect                                                                        |
| F6  | Guest utilization as CPU entitlement             | **rejected**: reviewer miss               | Bounded CPU-only lending is the stated design (Build-Engine § "VMs and containers"; Protocol RQE-M18). CID squatting is disclosed, and `applyVmReport` refuses a replaced link. Same verdict as r4rbq and r10rbq                                                                                                                                 |
| F7  | Request flag crosses the owner boundary on reads | holds (CONTRADICTION, Medium)             | dup: other-users record and QueryPressure record                                                                                                                                                                                                                                                                                                 |
| F8  | Class authorization lost on group join           | **rejected**: reviewer miss               | Build-Engine § "One daemon socket per reservation class" (operator decision 2026-11-23) refuses the join; `class_claims.nim` `classClaim` implements it. Same verdict as r10rbq                                                                                                                                                                  |
| F9  | Sequential parent lease id is not a capability   | holds in part (GAP, Low)                  | Restart limb only (`nextLeaseId: 1'u64`). It is already recorded in the restart record's stale-`RUNQUOTA_PARENT_LEASE` paragraph, and this entry names it. Not held: the same-uid tenant limb (the variable "is a capability only for the uid that holds the parent", by design); the "running parent" wording (reconciled by r10rbq `95e18373`) |
| F10 | Nesting deadlocks a fully occupied host          | holds (GAP, Medium)                       | dup: nested-clients record, question 3                                                                                                                                                                                                                                                                                                           |

## Commits (reprobuild-pm `latest`, one push, remote tip `4e9d11bb` = local HEAD, no hook, nothing bypassed)

| Commit     | What                                                                                                                                                                                                                                                                                                                                                                         |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `130e504c` | Dated r11rbq entries in 7 records: `2026-11-12-restarting-the-daemon-…`, `2026-11-29-a-supervisor-that-dies-between-spawning-…`, `2026-11-29-a-supervisor-lost-lease-is-released-when-its-root-process-exits-…`, `2026-11-29-granted-sub-leases-…`, `2026-11-12-other-users-executions-are-readable-…`, `2026-11-29-querypressure-…`, `2026-11-12-nested-runquota-clients-…` |
| `4e9d11bb` | spec: Protocol § "Validation Criteria" and `Test-Designs/RunQuota-Crash-Recovery.md` § "Expected Behavior". The two "clients fail closed" lines are replaced by pointers to Protocol § "An endpoint that refuses the client: the warning and `RUNQUOTA_STRICT`"                                                                                                              |

Lint:

- `typos` on the 9 touched files: rc 0.
- `markdownlint-cli2`: 0 errors in the touched files. The whole-repo run has older errors elsewhere; see the friction note.
- `ah lint` does not apply, because the records are Markdown in the tracker's own format.

## Stage D evidence (F5)

```
$ grep -rn 'fail closed' spec/RunQuota-Protocol-And-Client-Libraries.md spec/Test-Designs/RunQuota-*.md   # at a8ca4fd1
spec/RunQuota-Protocol-And-Client-Libraries.md:2828:- daemon crash stops new grants and clients fail closed
spec/Test-Designs/RunQuota-Crash-Recovery.md:36:- clients fail closed while disconnected
```

The fallback rule says the opposite. Protocol:2552ff, decided by the operator on 2026-11-23: "A launcher that cannot get a session runs its command **unleased** …". Checker A found by `git blame` that both "fail closed" lines date from `bd1c18478` (2026-05-16). This is stale text that a dated decision settles. Under `Provisional-Issues.md` it is corrected directly, with no record.

## Stage E: spec commit and its gap record

- `4e9d11bb` (F5; duplication, and spec lagging a newer spec).
  - **Gap record: none needed; the code already matches.** runquota `agents` `70ffa4f`: `runquota_client.unleasedFallback` is used by `acquire` (`runquota_cli_support.nim:1097`), `run` (`run_command.nim:453`) and both jobserver arms (`jobserver_command.nim:1504`, `:1785`), and is tested by `tests/integration/t_refused_endpoint_warns_or_refuses.nim`.
  - The rule now lives in one place. No test: document edit.

**Proposed amendments (not made):**

1. **F8 side note (spec lags code).** Protocol § "Endpoint discovery" ("RQE-M19a; ☐ planned") and § "Security And Trust" ("☐ planned, not implemented … The paragraph above holds until RQE-M19a lands") still describe class sockets as unbuilt. The Linux leg has landed: `ClassSocketsServed* = defined(linux)`, and the Classes amendment of 2026-11-26 covers it. Both passages should describe the design and leave the macOS and Windows legs to a milestone. I did not edit them, because it means restructuring the amendment-style text and I am not sure what each leg's state is.
   - Gap record: the milestone owning the macOS/Windows legs. I did not locate it.
2. **F10 (repeats r10rbq).** Protocol § "Nested bridges", "needs resizing (RQE-M9)", names no remedy, because Resizing never narrows below the grant. It waits on question 3 of the nested-clients record, which is its gap record.
3. **F1 (repeats r10rbq).** Host-Configuration item 3 ("safe while builds run") and Crash-Recovery's first bullet both change with the restart record's decision, which is their gap record.

## What only a live run or an operator decision can settle

- **Operator decisions**, already pending in their records, still govern F1, F7 and F10: the restart, other-users, QueryPressure and nested-clients records.
- **F5's "profiles" proposal** is a new question for the developer. Should a managed host get a required profile that no bypass or environment variable can weaken? That would change the 2026-11-23 decision, so I did not file it.
- **Live runs:**
  - F2: a crash between spawn and `LeaseRunning`, then a competing grant.
  - F3: the root exits while a grandchild runs.
  - F9: a restart that reuses a lease id.
  - None was built or run here.

## Cleanup

- Checker clones and my clones remain in this session's scratchpad (`…/scratchpad/{pm,rq,chkA,chkB}`). Nothing outside it was written except this directory's files.
- No daemon was started. Nothing was written to runquota.
