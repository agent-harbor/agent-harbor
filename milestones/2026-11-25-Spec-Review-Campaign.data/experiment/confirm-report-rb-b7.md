<!-- cspell:disable -->

# rb-b7 report: reprobuild-specs, clusters `rb-test-edges-daemons-and-resources` and `rb-workspace-and-multirepo`

> Manager-only. Names private paths and the private tracker.

Date 2026-11-29. Tracker: `reprobuild-pm/issues/` (private, push access confirmed, mainline `latest`, direct push, no managed hooks in the fresh clone). Specs read at reprobuild-pm `3244c87a` (head of `latest`; the bundle was `c40c09c3`). Code read at reprobuild `agents` `8f04b1cc7` and `dev` `fc789981f`. Push tip after this batch: **`a0402d3c`**, and `git ls-remote` equals the local HEAD.

## Counts

|                                                             | n   | findings                               |
| ----------------------------------------------------------- | --- | -------------------------------------- |
| Checked (two independent checkers, one finding per message) | 10  | all of `file_first`                    |
| Holds                                                       | 6   | ws1, ws2, ws3, ws4, dm4, dm5           |
| Holds in part                                               | 3   | dm2 (below the bar), dm3, ws5          |
| Does not hold                                               | 0   |                                        |
| Already specified (tracked)                                 | 1   | dm1                                    |
| Duplicates (evidence added to the existing record)          | 2   | dm1, dm4                               |
| Filed as provisional                                        | 0   | the bound was already exceeded (below) |
| Filed `open` (demonstrated by comparison or probe)          | 4   | ws2, ws3, ws4, dm3                     |
| Specs changed                                               | 1   | `spec/CLI/sync.md` (ws4)               |
| Gap issues filed                                            | 1   | follow-up to ws4                       |
| Plans filed                                                 | 0   |                                        |
| Waiting in the ledger (`ledger-waiting.json`)               | 3   | ws1, dm5, ws5                          |
| Below-bar corrections                                       | 1   | dm2                                    |

Precision: 6/10 = **0.6** counting only "holds"; **0.9** counting "holds in part" as well (dm2's remainder is below the bar). No finding was rejected outright. Corrections the checkers made:

- dm2: the spec states the behaviour as a deliberate cost, and a record resolved on 2026-11-18 settles it.
- dm3: the MemoryMax half is an owner decision (RunQuota-Memory-Caps Q8 (a), closed wont-fix in `abf30695`).
- ws5: retry is specified for `-b`.
- Severities: every HIGH was lowered to Medium, and dm2 to Low. The CRITICAL dm1 became Medium and was already tracked.

**The bound.** `issues/` held 190 records with a `provisional` status, 13 of them from earlier reprobuild-specs batches of this campaign. Under the bound of 10 unconfirmed issues for the project, I filed **no** provisional record. Findings that a document comparison or a cheap Git probe demonstrates were filed `open`. Findings that need running reprobuild wait in `ledger-waiting.json`. See the friction note: the manager should confirm this reading of the bound.

## Every record and spec change (reprobuild-pm `latest`)

| Commit     | Change                                                                                                                                                                                                                                                                                                                                                  | Finding   |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------- |
| `b7576c01` | new `issues/2026-11-29-deleting-or-force-syncing-a-checkout-deletes-a-surviving-checkout-nested-inside-it.md`, open, GAP Medium                                                                                                                                                                                                                         | ws2       |
| `37a3571d` | new `issues/2026-11-29-sync-predicts-a-rebase-with-one-merge-of-the-tips-so-a-clean-prediction-can-leave-a-half-applied-rebase.md`, open, MISTAKE Medium (closed by `a5e7ebfe`)                                                                                                                                                                         | ws4       |
| `721eaea6` | new `issues/2026-11-29-workspace-remove-always-deletes-its-target-even-where-the-removal-is-gc-rule-keeps-a-checkout-something-still-reaches.md`, open (awaiting decision), CONTRADICTION Medium                                                                                                                                                        | ws3       |
| `81940102` | new `issues/2026-11-29-linux-teardown-kills-the-actions-cgroup-but-daemon-hosted-actions-have-none-and-run-in-the-callers-cgroup.md`, open (awaiting decision), CONTRADICTION Medium                                                                                                                                                                    | dm3       |
| `2c69b4b9` | evidence added to `issues/2026-11-12-macos-no-escape-teardown-cannot-be-built-with-the-specified-mechanism.md`                                                                                                                                                                                                                                          | dm4 (dup) |
| `9a7e4f74` | evidence added to `issues/2026-11-16-the-system-daemon-has-no-specified-service-account-or-endpoint-access.md`                                                                                                                                                                                                                                          | dm1 (dup) |
| `a5e7ebfe` | **spec**: `spec/CLI/sync.md` §"Per-repo atomicity" names two mechanisms: a `merge-tree` prediction, exact for a merge and approximate for a rebase, and an abort when an integration fails after a clean prediction. The dry-run bullet and the `conflict` tags change to match. The commit deletes the ws4 record (fixed: the defect was in this text) | ws4       |
| `a0402d3c` | new gap `issues/2026-11-29-mainline-sync-ignores-a-failed-abort-and-no-test-drives-a-rebase-that-conflicts-after-a-clean-prediction.md`, open, DIVERGENCE Low: reprobuild discards the `--abort` exit status, and no test drives the optimistic path                                                                                                    | ws4 gap   |

What demonstrated each `open` record:

- ws4: a Git 2.54.0 probe (`merge-tree` exit 0, `rebase` exit 1, `f.txt` unmerged), reproduced by its checker.
- ws2: a Git probe. The parent's `status --porcelain` is empty while the nested checkout has `?? wip.txt`, and `git reset --hard && git clean -ffdx` deletes the nested checkout.
- ws3, dm3: whitespace-folded `grep -F` comparisons of the contradicting sentences at `3244c87a`. The commands and their output are in each record.

Nothing was written to any public repository. reprobuild was cloned only to read it.

## Proposed amendments (not made: not confident, or the owner's choice)

- **ws2, containment rule.** Add a rule to `spec/CLI/workspace.md` (`disable`, `remove`) and `spec/CLI/sync.md` (`--force-sync`, clone-target recovery): before any recursive deletion, compute the checkouts and worktrees nested inside the tree, and refuse while any of them survives. `--force-sync` excludes those paths from `git clean` (`-e`). Whether to refuse or to keep the parent is a design choice, so I left it in the record.
- **ws3.** Which rule governs the target of `workspace remove` is for the owner: keep while reached, always delete, or refuse. The options are in the record.
- **dm3.** The owner chooses the Linux kill domain for a daemon-hosted action: a per-request cgroup under the caller's, the decided per-action leaf, or the caller's cgroup. Also, `Daemon-Process-Priority.md` lines 240–252 should be reconciled with the narrowed Q8 decision in `RunQuota-Memory-Caps.md` line 539.
- **dm2 (below the bar, corrections list).** `spec/Ephemeral-State-Leases.md` §4.6 and `spec/Named-Runnable-Edges.md` §3.2 should say either that a supervised run-edge's state is not reapable before Daemon-Process-Priority's supervisor-death teardown has been proven, or which process is a run-edge's supervisor. They should also qualify "Nothing ties the command's life to `repro`'s" against DPP's supervisor-crash requirement.

## Only a live run or the operator can settle

- **ws1** (clone recovery deletes a non-git directory it does not own; DESIGN Medium; the code on `dev` matches the spec), **dm5** (a consumer's re-materialisation under a shared in-use hold replaces another consumer's resource; GAP Medium) and **ws5** (a `switch` that fails partway, exit 1, has no specified state, rollback or metadata rule; GAP Medium) need reprobuild integration tests. Each has a confirmation plan in `ledger-waiting.json`. They are filed when the provisional backlog drops below the bound.
- **ws2, ws3, dm3, the ws4 gap.** The `repro` commands themselves were not run, so the code may already guard ws2 or ws3. The records say so.
- **Operator decisions.**
  - ws3 and dm3 (above).
  - The open decisions on the dm1 and dm4 records.
  - Whether the bound counts the whole tracker. Read that way, it blocks every provisional filing for this project.
  - Whether "open (awaiting decision)" records count against a separate question bound. The brief sets no number. This batch adds two (ws3, dm3).

## Searches made

- Open records: grep over `issues/` for each finding's key terms.
- Resolved records: the names of all 1,839 deleted records in history.
  - Relevant: `2026-11-12-sync-deletes-a-declared-checkout-that-is-a-linked-worktree…` (`b7ced2d6`, the origin of ws1's rule) and `2026-11-12-lease-liveness-and-record-updates-are-not-concurrency-safe…` (`e4841806`).
  - The `git log -S` content search did not finish in the blobless clone, so I stopped it (friction note). The full-text archive search is therefore incomplete.

## Files in this directory

`checks.json` (all ten verdicts with quotes), `ledger-waiting.json`, `ledger.md`, `friction-notes-rb-b7.md` (8 entries), `report.md`.
