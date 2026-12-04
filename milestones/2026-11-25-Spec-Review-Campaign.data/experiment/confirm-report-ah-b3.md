<!-- cspell:disable -->

# Filing report: batch ah-b3 (agent-harbor; clusters session-import-search-archive, usage-limits-and-telemetry)

Date: 2026-11-29. Progress: STAGE A DONE, STAGE B DONE, STAGE C DONE (nothing filed, bound reached), STAGE D DONE (nothing to confirm), STAGE E DONE (nothing open, no spec changed), STAGE F DONE.

## A. Preflight

- **Owner and tracker.** All three documents (`specs/Fleet-Session-Archive.md`, `specs/Native-Session-Migration.md`, `specs/Spend-Circuit-Breakers.md`) belong to `agent-harbor` (`github.com/agent-harbor/agent-harbor`). Its tracker is its own `issues/` (1212 `.org` records), on branch `agents`, the same placement as the IR-01/IR-02 precedent.
- **Visibility.** `gh repo view`: `INTERNAL`, so not public. These specs are not under a public split, so there was no public/private separation problem.
- **Push access.** I have admin permission. Records go to `agents`: a docs-only commit, with `repro check` as the pre-push gate.
- **Clone.** `--filter=blob:none`, full history, not shallow. Sparse checkout of `agents` at `79a928ab0` (unchanged when I fetched again at the end).
- **Mainline.** `origin/dev` = `d99fdcbdc6` is the bundle snapshot and is 8315 commits behind `origin/agents`. The three specs changed by about 2000 lines in that gap. Every claim was judged at `origin/agents` `79a928ab0`, and compared with the snapshot (friction note).
- **Duplicate search.**
  - Live records: grep over `issues/` at `79a928ab0`.
  - Resolved records: `git log -i -S` over `issues/`, run read-only in the operator's full checkout `~/ah/agent-harbor` (`origin/agents` = `061ffb0a03`). The pickaxe in the partial clone fetched one blob at a time and had to be killed (friction note).
  - Plans: grep of both milestone plans.
  - No duplicates found. Related records are named in the drafts.

## B. Checks (two independent sub-agents, one per cluster, each in its own worktree, given only the finding text)

| ID    | Finding (short)                                                         | Verdict                    | Clears bar | Kind / severity (checker) |
| ----- | ----------------------------------------------------------------------- | -------------------------- | ---------- | ------------------------- |
| SES-1 | Re-import deletes `events.ahr` before replacement; "roll back together" | holds in part              | yes        | design / medium           |
| SES-2 | Stale snapshot re-registers and replaces newer history                  | holds in part              | no         | gap / low                 |
| SES-3 | WAL-less SQLite read can shrink the archive                             | holds in part              | no         | gap / low                 |
| SES-4 | Fingerprint misses AntiGravity conversation-database input              | holds in part              | no         | mistake / low             |
| SES-5 | "Recorded by AH" exclusion is not destination-aware                     | holds in part              | yes        | gap / medium              |
| USA-1 | Turn admission does not enforce a shared hard ceiling                   | holds in part              | yes        | gap / medium              |
| USA-2 | Billable failures and retries have no accounting lifecycle              | holds in part              | yes        | gap / medium              |
| USA-3 | Compound budget scopes lack an unambiguous counter key                  | already fixed or specified | no         | gap / low                 |
| USA-4 | Rolling windows and override expiry undefined                           | holds in part              | no         | stale / low               |
| USA-5 | Monotonic tightening covers amounts but not modes                       | holds in part              | no         | design / low              |

What each verdict changed:

- **SES-1.** The mechanism holds. The spec (§3 "Native-file check", line 503) and the code (`complete_reimport`, which removes the file at line 724 and commits at line 765) both remove the file inside a database transaction. The crash scenario is narrower than stated: the placeholder forces the next registration to re-import. The real exposure is the empty-archive window that every re-import opens.
- **SES-5.** Holds for four cases:
  - a session recorded while no server was configured;
  - a server added later;
  - an abandoned upload;
  - a failed archived-session continuation.

  Ordinary transient upload failures are retried by the daemon outbox.

- **USA-1.** The spec does not promise a never-exceeded ceiling. What holds is that the overshoot under concurrency is unstated and unbounded: the turn gate counts committed spend only.
- **USA-2.** Holds: an attempt with no usage report is free (`spend_gate::settle` returns early). The `request_id` collapse half does not hold, because the proxy mints a UUID per request.

Why the other six were not filed:

- **USA-3:** already specified at head. `window_id` is in the primary key of `spend_window_rollups`, and the "Windows" paragraph was added after the snapshot.
- **SES-2:** below the bar. `run.lock` stops two importers of the same key, and the next run repairs the history from the native file.
- **SES-3:** below the bar. A `-wal` without its `-shm` is an abnormal state ("A writer always keeps its `-shm`"), and the next import repairs the history.
- **SES-4:** below the bar. The effect is a lost call pairing (fidelity), not lost content.
- **USA-4:** below the bar. The windows are defined as UTC calendar windows, and only the "rolling" wording is stale.
- **USA-5:** below the bar. The unpriced half is fixed at head, and the modes can be pinned.

All verdicts, quotes and measurements are in `checks.json`.

## C, D, E. Filing, confirmation, spec changes

- **Filed: 0.** The tracker already holds **10 `provisional`** records (9 waiting for a test, 1 awaiting decision) and 14 `filed`, so the bound of 10 unconfirmed issues was reached before this batch. All four findings that cleared the bar need running software to confirm. None is settled by a comparison over the documents, so none could be filed as `open`.
- **Waiting in the ledger: 4.** SES-1, SES-5, USA-1, USA-2 are in `ledger-waiting.json`. Each has a complete draft record in `drafts/` with quotes, reasoning, evidence, duplicate search and a `* Confirmation` plan.
- **Lint of the drafts.** `ah lint` 0.6.17-dev passes the drafts except for one rule: it rejects `:status: provisional`. The existing ah-b1 records fail the same way. This is a tool defect (friction note).
- **Moved to open: 0. Specs changed: 0. Plans filed: 0.** Stage E applies only to findings that are open after D.
- **Commits: none.** Nothing was pushed to any repository.

## Counts

| Measure                          | Count     |
| -------------------------------- | --------- |
| Checked                          | 10        |
| Held in full                     | 0         |
| Held in part                     | 9         |
| Rejected / already fixed at head | 1 (USA-3) |
| Cleared the bar                  | 4         |
| Duplicates                       | 0         |
| Filed provisional                | 0         |
| Moved to open                    | 0         |
| Specs changed                    | 0         |
| Plans filed                      | 0         |
| Waiting in ledger                | 4         |

Precision:

- Held, in full or in part, divided by checked: **9/10 = 0.9**.
- Worth an issue (cleared the bar) divided by checked: **4/10 = 0.4**.
- Every held finding needed correcting. The finder rated every one high, and no checker kept a high.

## Proposed amendments (below the bar, for the spec owner; not made, because E applies only to open findings)

1. `Fleet-Session-Archive.md` §3 "Native-file check": the sentence "the new generation and the empty recording commit or roll back together" is wrong about the file. This is part of SES-1, and the draft covers it.
2. `Spend-Circuit-Breakers.md`, Overview line 54 ("over rolling windows") and the config comment at line 176 ("Rolling window caps"): change to "calendar windows (UTC)", to match "Database Tables" → "Windows". Optionally say that `recorded_at_ms` is the settlement time. (USA-4)
3. `Fleet-Session-Archive.md` §3 "Native-file check": either list the AntiGravity conversation database among the covered inputs, or mark an AntiGravity transcript whose results consult it as not prefix-stable. (SES-4)
4. `Fleet-Session-Archive.md` §6 "Read-only on native stores": a `-wal` without its `-shm` defers the import instead of authorizing a shorter `reimport`. (SES-3)
5. `Spend-Circuit-Breakers.md` "Layered Precedence": say that pinning a USD cap does not pin `subscription_accounting` or `unpriced_model_policy`, so an org that relies on its USD cap pins those too. (USA-5)
6. `Fleet-Session-Archive.md` §3 "Recording generation": after a generation `409`, say whether the client re-reads the native file before it registers again. (SES-2)

## What only a live run or an operator decision can settle

- **The bound.** Confirm or close existing provisional records to free places, or decide that awaiting-decision and `filed` records do not count. Then the four drafts can be filed as they are (move them into `issues/`, commit `--only`, push to `agents`).
- **SES-1:** a fault-injection test between `remove_recording_events` and `tx.commit()` in `crates/ah-rest-server/tests/session_import_api.rs`.
- **SES-5:** an end-to-end test that records with no server configured, then imports to a new server.
- **USA-1:** a concurrent turn-admission test against a migrated ledger.
- **USA-2:** a proxy test with a stub upstream that drops the stream before the usage event.
- **The `ah lint` vocabulary.** The operator decides whether provisional records may be pushed while the installed linter rejects them.

## Housekeeping

- The checker worktrees were removed.
- The clone `work/ah` is kept, clean, at `79a928ab0` (119 MB), for filing later.
- Two stray background git processes of mine were killed by PID after I confirmed they were mine.
- No online review was run. Nothing was pushed.
