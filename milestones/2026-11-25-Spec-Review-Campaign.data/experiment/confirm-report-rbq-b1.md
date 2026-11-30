<!-- cspell:disable -->

# Report — rbq-b1 (reprobuild-specs+runquota)

> **Manager-only document. It names private paths and a private tracker. Do not paste it into any public tracker, commit message or document.**

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec change) · STAGE F DONE

## Where the records went (preflight)

- Every record is in **metacraft-labs/reprobuild-pm** (PRIVATE), `issues/`, branch `latest`, by direct fast-forward push. There were no hooks, nothing was bypassed, and no commit has a trailer. Push permission was confirmed through `gh api` (`push: true`). The clone has full history (`--filter=blob:none`, `is-shallow-repository` = false).
- `reprobuild-specs` is the old name of `reprobuild-pm` (`~/m/repos/reprobuild-pm.toml`, `previously`). `runquota` is PUBLIC and keeps an `issues/` folder, but the deviation register in `reprobuild-pm/README.md` calls it legacy: "file new issues here, not there". I searched it as part of the archive and wrote nothing to it.
- Nothing was written to any public repository. The private records cite runquota and reprobuild code, which is allowed in that direction.
- Record format: the tracker's own Markdown header table, following `reprobuild-pm/Provisional-Issue-Lifecycle.md` §3. Its state names are `provisional` → `confirmed`, not `open` (see friction notes).

## Numbers

|                               | Count                                                                            |
| ----------------------------- | -------------------------------------------------------------------------------- |
| `file_first` findings checked | 10 (one fresh checker each, at most two at a time, each in its own working copy) |
| Holds                         | 6 (O1, O2, O3, P2, P4, P5)                                                       |
| Holds in part                 | 3 (P1, P3, O5)                                                                   |
| Does not hold                 | 1 (O4)                                                                           |
| Duplicates                    | 1 (P1 → existing record, evidence added)                                         |
| New records filed             | 8: 7 `provisional` and 1 `confirmed`                                             |
| Moved to open (`confirmed`)   | 1 (O5, by comparison)                                                            |
| Specs changed                 | 0                                                                                |
| Plans filed                   | 0                                                                                |
| Waiting in the ledger         | 0 (this batch has 7 unconfirmed records against a bound of 10)                   |
| Precision (held ÷ checked)    | 6/10 = 0.6 counting only full holds; 9/10 = 0.9 if holds-in-part count           |

Every check lowered the severity from the review's HIGH to **Medium**. Each checker gave its own reason: capture is off by default, the crash windows are narrow, or resizing and sub-leases exist only on runquota `agents`.

## Findings

| Key | Finding                                                        | Verdict                      | Kind / sev             | Record (reprobuild-pm `issues/`)                                                                                               | Commit     | Status                                            |
| --- | -------------------------------------------------------------- | ---------------------------- | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------ | ---------- | ------------------------------------------------- |
| O1  | A run has no crash-safe end-of-run seal                        | holds                        | GAP / Medium           | `2026-11-29-a-run-has-no-durable-end-of-run-seal-so-after-a-daemon-crash-replay-accepts-an-incomplete-run-as-complete.md`      | `f6205c1e` | provisional                                       |
| P1  | Restart/retirement discard supervisor-lost reservations        | holds in part, **duplicate** | GAP / Medium           | added a dated section to `2026-11-12-restarting-the-daemon-under-live-builds-over-admits-and-reconnect-is-unspecified.md`      | `18422b51` | stays provisional (needs an owner decision)       |
| O2  | Retention leaves a run fragment that replays as complete       | holds                        | GAP / Medium           | `2026-11-29-retention-prunes-single-executions-so-a-complete-run-becomes-a-fragment-that-sizing-replays-as-complete.md`        | `85cda144` | provisional                                       |
| P2  | Supervisor dies between spawn and `LeaseRunning`               | holds                        | GAP / Medium           | `2026-11-29-a-supervisor-that-dies-between-spawning-its-child-and-leaserunning-releases-the-reservation-under-a-live-child.md` | `d275f1ac` | provisional                                       |
| O3  | Dropping an observation frame is undefined on the lease stream | holds                        | GAP / Medium           | `2026-11-29-an-observation-send-must-not-block-but-the-only-way-to-drop-a-partly-written-frame-closes-the-lease-connection.md` | `e664b34b` | provisional                                       |
| P3  | Orphan verdict probes the root pid, not the tree               | holds in part                | GAP / Medium           | `2026-11-29-a-supervisor-lost-lease-is-released-when-its-root-process-exits-while-the-rest-of-its-process-tree-runs.md`        | `82e9c5cf` | provisional                                       |
| O4  | DB and sizing work interfere with admission                    | **does not hold**            | (stale text, low)      | not filed                                                                                                                      | —          | correction proposed below                         |
| P4  | Granted sub-leases run unbacked after parent release           | holds                        | DESIGN / Medium        | `2026-11-29-granted-sub-leases-keep-running-with-nothing-reserved-once-their-parent-is-released.md`                            | `732e1884` | provisional                                       |
| O5  | Execution-keyed extensions cannot hold process-less outcomes   | holds in part                | CONTRADICTION / Medium | `2026-11-29-an-action-served-from-the-cache-runs-no-process-so-its-ext-repro-action-row-has-no-execution-to-key-on.md`         | `665e101a` | **confirmed**, needs an owner decision on the fix |
| P5  | A superseded resize target frees CPU still in use              | holds                        | DESIGN / Medium        | `2026-11-29-a-resize-target-narrowed-before-the-client-reports-frees-cpu-the-client-is-about-to-hand-out.md`                   | `e67ddbd3` | provisional                                       |

All commits are ancestors of `origin/latest` (tip `d6539117` when checked). Lint of the nine touched files in the tracker's dev shell: `markdownlint-cli2` reports no error in them (59 errors already exist in other files), `typos` exits 0, and every relative link resolves.

### What was corrected or rejected, and why

- **P1, held in part / duplicate.** The supervisor-lost and retirement loss is path 3 of the open record `2026-11-12-restarting-the-daemon-…`. The Crash-Recovery test design itself links that record ("is undecided. See `issues/2026-11-12-restarting-…`"). The one new part is the bare decimal `RUNQUOTA_PARENT_LEASE`. Lease ids restart at 1 in each daemon run (`nextLeaseId: 1'u64`), so a nested client can attach to an unrelated lease of the same owner after a restart. The reader found that this misattributes width and does not over-admit the host. I added it to that record and did not file it separately.
- **P3, held in part.** The Incus forwarder half is already recorded in the spec itself (§"Supervisor-Lost Orphan Policy", RQE-M17 gap (2)). The checker also corrected the order of events in the trigger: the supervisor dies first, then the root. The host-side mismatch between root pid and process tree is new. A related bridge-level case was already observed in `2026-11-27-runquota-jobserver-breaks-job-control-…` (case 2).
- **O4, does not hold.** The DeclareExtension half is fixed on runquota `agents` (`9f0e290`, verified with `git branch -r --contains`: `origin/agents`), and the regression test is `tests/integration/t_extension_declaration_beside_a_prune.nim`. Only the spec's status sentence is stale: "its fix and regression tests are written but not yet on runquota `agents`". The QuerySizing half is a deliberate, bounded design, recorded in "Bounded answers": "The bound is about half a second of daemon time in a release build."
- **O5, held in part.** The claim that one runner process cannot store many test results does not hold. runquota's `extensionShapeGate` accepts a composite key `(host_id, execution_id, test_id)`; the checker ran its SQL in SQLite and got `(1, 1)`. The part that holds concerns outcomes that run no process. The checker believed M17 was not built. It is built on reprobuild `agents`, which writes **no row for a cache hit** (`docs/stats.md`: "There is no row for a cache hit."). The spec still promises `cache outcome (hit, …)`. I ran that comparison and recorded it as the confirmation.

## Stage D: what was confirmed, and what was not

- **O5 → confirmed** by comparison (command and output are in the record): `git grep` of the spec at `9158fa83` (lines 163, 966, 998) against reprobuild `5bd94ea016` (`docs/stats.md:51`, `repro_build_engine.nim:21175`).
- The other seven are behavioural claims (crash windows, a full socket buffer, pruning, resize races). No comparison settles them, so they stay `provisional`. Each carries a confirmation plan with assertions and a control. I built and ran nothing.

## Stage E: no spec was changed

O5 is the only finding open after stage D, and its fix is an owner decision with two defensible designs. I was not confident enough to choose, so I edited no spec. The confirmed record itself is the gap issue and lists the decision. **Proposed amendment** (for the owner):

- `spec/RunQuota-Observation-Store.md` §"Domain Extensions". Either (A) add a logical-record extension kind keyed by run and logical id, with an optional execution reference, so that `ext_repro_action` records hits and substitutions, or (B) define `ext_repro_action` as one row per launched execution, drop `hit` from its outcome list, and name the store that hit counts come from (`Build-Analytics-And-Optimization.md` `cache_rollups`). Either way, state whether an extension key may be wider than `(host_id, execution_id)`; the code already allows it.

**Proposed corrections, below the bar** (one list per document):

- `spec/RunQuota-Observation-Store.md` §"Implementation Status", row "Retention, backup, cross-host merge": the sentence "its fix and regression tests are written but not yet on runquota `agents`" is stale. The fix landed as runquota `9f0e290`, which is on `origin/agents`.

## What only a live run or an operator decision can settle

- **Live runs** (one per provisional record; the plans are in each record's "Confirmation"):
  - O1: crash after a drop, then `QuerySizing`.
  - O2: retention cut through a run, then `classifyRun`.
  - O3: a full socket while observations are sent, and lease traffic on the same connection.
  - P2: SIGKILL between spawn and `LeaseRunning`.
  - P3: root exits after its supervisor is killed while a descendant lives.
  - P4: parent released under a granted sub-lease.
  - P5: a widening that is narrowed before the client reports.
  - All are runquota integration tests. P4 and P5 need runquota `agents`.
- **Operator decisions:**
  1. O5: where a cache hit is recorded (A or B above).
  2. P1: the existing record's restart-recovery decision, which now also has to say how a lease reference from an earlier daemon run is refused.
  3. P4: the owner may accept unbacked sub-leases as a documented limit (wont-fix) instead of keeping the parent charged.
  4. Whether the stale O4 status sentence is fixed directly.

## Cost

- 10 checker sub-agents (general-purpose, fresh each), between 10 and 19 tool calls and 44k–63k tokens each, about 1–3 minutes each. Never more than two ran at once.
- No online reviews and no `ah ask`. Nothing was built.

## Files in this directory

- `checks.json`: every verdict, with its quotes.
- `ledger.md`: the ledger.
- `ledger-waiting.json`: empty.
- `friction-notes-rbq-b1.md`: 9 notes.
- `work/`: full-history clones of reprobuild-pm and runquota. The checker worktrees are removed; the clones are kept for the confirmation pass.
- `work/prompts/`: the exact checker briefs.
