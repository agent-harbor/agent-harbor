<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r9rbq (reprobuild-specs + runquota, cluster `runquota-observation-store`)

> Manager-only. It names private paths (reprobuild-pm). Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no edits) · STAGE F DONE

## Placement (Stage A)

- Spec text: `reprobuild-pm` (private, the former `reprobuild-specs`), `spec/RunQuota-*.md`. Code and docs: `runquota` (PUBLIC, `agents` branch).
- Tracker: `reprobuild-pm/issues/`. The README deviation register's `runquota/issues/` row says "Legacy — file new issues here, not there", and `AGENTS.md` lists `runquota` among governed repositories. Every finding quotes the private spec, so nothing went to public runquota. I searched `runquota/issues/` too (26 files, none relevant).
- Fresh clones with `--filter=blob:none` (full history). I searched live `issues/`, deleted issue names (`git log --no-renames --diff-filter=D --name-only -- issues/`), commit messages, and `milestones/RunQuota-Observation-Store.milestones.org`.
- Read at reprobuild-pm `latest` `8e87d21a` and runquota `agents` `27c21e6`. The bundle commits were `35b557d7` and `2f2b8cee`.

## Counts

|                                                                                        | n                                            |
| -------------------------------------------------------------------------------------- | -------------------------------------------- |
| Checked (10 independent checkers, one finding each, two at a time, own working copies) | 10                                           |
| Held as written                                                                        | 0                                            |
| Held in part                                                                           | 9                                            |
| Rejected                                                                               | 1 (F9)                                       |
| Duplicates (evidence added to an existing record)                                      | 6 (F1, F2, F4, F6, F7, F8)                   |
| Filed new                                                                              | 3 (F3 `provisional`; F5 and F10 `confirmed`) |
| Moved to open/confirmed in Stage D                                                     | 2 (F5, F10)                                  |
| Specs changed                                                                          | 0                                            |
| Plans filed                                                                            | 0                                            |
| Waiting in the ledger (`ledger-waiting.json`)                                          | 0                                            |

**Precision** (held, in full or in part, divided by checked) = 9/10 = 0.9. Held as written: 0/10. Every upheld finding was corrected, and 9 of 10 had their severity lowered (Critical or High to Medium; F9 to Low). The cluster has been reviewed at least six times before (batches rbq-b1, r2rbq-b1, x3rbq, r4rbq, r5rbq, r6rbq), so 6 of the 9 that held are known defects.

## Verdicts (full text and quotes in `checks.json`)

| #   | Finding                                                | Verdict                                                      | Outcome                                                                                                                                                                                                             |
| --- | ------------------------------------------------------ | ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| F1  | Cross-tenant access, no authorization gate             | holds in part (CONTRADICTION, High)                          | dup: `2026-11-12-other-users-executions-are-readable-despite-must-not-be-able-to-read.md`                                                                                                                           |
| F2  | Client SQL migrations cross the privilege boundary     | holds in part (DESIGN, Medium)                               | dup: `2026-11-29-an-extension-declarations-migration-ladder-runs-any-client-sql-…md`                                                                                                                                |
| F3  | POSIX uids are not global identities                   | holds in part (DESIGN, Medium)                               | **new, provisional**                                                                                                                                                                                                |
| F4  | Daemon completeness knowingly false                    | holds in part (divergence, Medium); spec already requires it | dup: `2026-11-29-a-daemon-backed-run-is-stored-complete-with-zero-drops-…md`                                                                                                                                        |
| F5  | Redacted plus raw stores break order-independent merge | holds in part (CONTRADICTION, Medium)                        | **new, confirmed**                                                                                                                                                                                                  |
| F6  | Shared learned estimates allow poisoning               | holds in part (CONTRADICTION, Medium)                        | dup: `2026-11-12-the-host-wide-estimate-path-lets-one-user-inflate-…md`                                                                                                                                             |
| F7  | Export default contradicts confidentiality policy      | holds in part (divergence, Medium); 2 of 3 sub-claims fail   | dup: `2026-11-29-a-default-export-leaves-extension-text-intact-…md`                                                                                                                                                 |
| F8  | Run completion lifecycle undefined                     | holds in part (GAP, Medium)                                  | dup: `2026-11-29-a-run-has-no-durable-end-of-run-seal-…md`                                                                                                                                                          |
| F9  | Execution ids have no allocation protocol              | **does not hold**                                            | rejected: the code mints 128-bit random ids per event (`ids.nim` `opaqueIdBytes = 16`; `runquota_daemon.nim:4269,4454`), so clones and restarts cannot collide. What remains is a document correction below the bar |
| F10 | Sizing adds quantiles                                  | holds in part (MISTAKE, Medium)                              | **new, confirmed**                                                                                                                                                                                                  |

## Records and commits (reprobuild-pm `latest`, pushed, remote tip `e710d04e` = local HEAD)

| Commit     | What                                                                                                                             |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `fdebbf69` | Dated "found again" entries in the six duplicate records (F1, F2, F4, F6, F7, F8)                                                |
| `b86f1172` | F3 `issues/2026-11-30-merge-collapses-equal-posix-uids-from-two-hosts-into-one-owner.md` (provisional)                           |
| `a4109758` | F5 `issues/2026-11-30-merging-a-store-with-its-own-redacted-export-keeps-whichever-row-arrived-first.md` (confirmed)             |
| `e710d04e` | F10 `issues/2026-11-30-sizing-total-bytes-adds-two-quantiles-so-it-can-report-0-when-the-combined-p99-is-100-gib.md` (confirmed) |

Checks run on the changed files: `markdownlint-cli2` gave no errors in them (the whole-repo run fails on older files), and `typos` returned rc 0. `ah lint` does not apply because the records are Markdown, in the tracker's own format. The push was a plain fast-forward with no hook, one attempt, and nothing bypassed.

**Stage D evidence.** F5: a grep comparison of OS-7, the union rule and the `users` lattice against `docs/database.md` "Never redacted: primary keys…" and `merge.nim`'s `insert or ignore`; output is in the record. F10: runquota's own `nearestRank` (copied verbatim from `scripts/sizing-replay.mjs` lines 82-87) on a 100-run input gives `total_bytes` = 0 GiB, while the p99 of per-run combined memory is 100 GiB (Node 24.14.1); command and output are in the record. The tracker's vocabulary calls the demonstrated state `confirmed`, not `open` (see the friction notes). F3 stays provisional: confirming it needs a two-store merge test whose expected result depends on an owner decision.

## Stage E: specs changed: none

I made no spec edits. For both confirmed findings, the ideal design is a choice between options, so I was not confident enough to write it. The records list the options. Proposed amendments for the owner:

- **F5** (`RunQuota-Observation-Store.md` §"Merge And The Company-Wide Knowledge Base"): state the rule for a key held on both sides with unequal content. Either refuse it, naming the key as the `users` collision does, or extend the `users` "readable over redaction token" lattice to every redactable column. Gap record: the F5 issue.
- **F10** (§"Sizing data and replay" step 10 and `Build-Engine-And-Scheduler.md` RQE-M19): define `total_bytes` per run (replayed peak plus that run's window foreign RSS, then the quantile over runs), or drop it and size from the maxima. Gap record: the F10 issue.
- **F9** (rejected, document correction only): §`runs` and §`executions` could state that `run_id` and `execution_id` are opaque and minted per event as 128 random bits, which the code already does. Gap record: none needed; the code matches (`ids.nim`).
- **Duplication** (already noted in the F1 record by r4rbq): the per-user read rule is stated in four places (§"Per-user records", §"Scoping on a shared host", §"Sizing data and replay", Protocol §`QuerySizing`). Consolidating them waits on that record's owner decision A/B/C.
- Failing tests: none added. No test can be written yet: the expected values for F5 and F10 depend on the owner decisions. F3's test is a security-shaped merge test, which also needs the decision.

## Pending push to reprobuild agents

None. This batch wrote nothing to the `reprobuild` repository. The fleet-wide hold (00:11 to 00:56 m4 time) did not affect the reprobuild-pm `latest` push.

## What only a live run or an operator decision can settle

- Owner decisions: F3 (what qualifies a POSIX principal across hosts), F5 (the merge rule for raw against redacted rows), F10 (the definition of `total_bytes`). The existing decisions in the F1, F2 and F6 records are still open.
- Live runs: F3's two-host merge test and F5's both-orders merge test, both in runquota once the decisions land. I did not check whether `gosti vm-class-size` is implemented (it is the consumer F10 affects).

## Cleanup

I deleted the checker working copies and the scratch directory. The pm and rq clones remain in the session scratchpad.
