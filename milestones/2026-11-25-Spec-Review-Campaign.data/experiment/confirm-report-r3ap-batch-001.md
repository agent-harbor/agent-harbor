<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r3ap-batch-001 (agent-harbor/platform, 10 file-first findings)

> Manager-only document. It names internal repositories and paths.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (stage A)

- All 14 cited documents are in `agent-harbor/agent-harbor` (GitHub says INTERNAL, viewer ADMIN). The snapshot the reviewer read is `f75b7d7ab640`, an ancestor of `agents`. `git diff --stat f75b7d7ab640 bf9436fee2` over every cited document prints nothing, so the text at head is the same as in the snapshot.
- Tracker: agent-harbor `issues/` (org records) on `agents`, as the precedent `filing-report-ah-platform.md` did it. The agent-harbor-pm README calls the in-repo `issues/` an unsettled deviation and says "search both places", so I searched both. A private specification is not involved: every document and record is in the same internal repository.
- Clones are blob-less with full history (`git rev-parse --is-shallow-repository` prints `false`). Every historic issue blob was backfilled with `git backfill --sparse` in a sparse clone of `issues/`, so the `git log -i -S` searches covered every version of every record. The same was done in agent-harbor-pm (`latest` `2121109`).
- Bound: `agents` @ `bf9436fee2` already held **11 `provisional` records**, more than the bound of 10 (campaign.md §1 step 7 counts them). So no provisional record was filed. Findings that hold and need running software are in `ledger-waiting.json`.

## Counts

|                                                              | n                                                                                                                    |
| ------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------- |
| Findings checked                                             | 10 (two independent checkers, five claims each, own working copies at `bf9436fee2`)                                  |
| Held                                                         | 5: F2, F4, F7, F8, F9                                                                                                |
| Held in part                                                 | 3: F3, F5, F6                                                                                                        |
| Rejected                                                     | 2: F1 (does not hold, `already specified: reviewer miss`), F10 (`already fixed`, `already specified: reviewer miss`) |
| Duplicates                                                   | 0 (F10 matches a record that was resolved on 2026-10-09; see the verdicts)                                           |
| Filed as provisional                                         | 0 (bound reached)                                                                                                    |
| Filed and moved to open (comparison over documents and code) | 4: F4, F5, F7, F8                                                                                                    |
| Closed by a spec fix                                         | 1: F5 (its prompts are the whole implementation)                                                                     |
| Specs changed                                                | 1 commit (F5: two ah-lib workflow templates)                                                                         |
| Plans filed                                                  | 0 (the open records F4, F7 and F8 are the gap records)                                                               |
| Waiting in the ledger                                        | 3: F2, F3, F9                                                                                                        |
| Not filed, below the bar                                     | 1: F6 (correction list)                                                                                              |

**Precision.** Held as written / checked = 5/10 = **0.5**. Counting held in part = 8/10 = **0.8**. Of those 8, F6 is below the bar, so 7/10 clear it.

## Verdicts (full text, quotes and dispositions in `checks.json`)

1. **F1 (CRITICAL → low), does not hold: `already specified: reviewer miss`.** The audit is dated. `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org` M5 says: "The audit's original §4 traceback ... was written before M4 landed and is now stale". It also says the drive_wide test passes after M4. Containment of hostile code is already assigned to a kernel boundary. `specs/Sandboxing/Local-Sandboxing-on-Windows.md` "Mode A": "a sufficiently determined adversary could bypass user-mode hooks"; "Mode B — AppContainer mode": "recommended for **high-risk sessions** ... where the executed code is not fully trusted".
2. **F2 (HIGH → medium), holds.** `Review-Merge-Conflict.md` "What happens after you stop" stages exactly the conflicting paths. `crates/ah-cli/src/review/conflict.rs` verifies with `.current_dir(&request.worktree)`, that is the working tree and not the index, and then runs `git commit --no-verify`. Showing a commit without its helper needs a running test. **Ledger.**
3. **F3 (HIGH → low), holds in part.** Locks are `$STATE_DIR/locks/<guest>.lock` under a `--state-dir` the caller supplies. "Concurrent tests do not share a mutable guest" therefore depends on all callers sharing one state directory, which nothing states. Two parts do not hold as cited: the uniqueness check and the "integration outstanding" text are in the capability-inventory design, not the lease design. And no consumer shares a mutable resource today. **Ledger.**
4. **F4 (HIGH → medium), holds. Filed open.** The heartbeat prompt says "Choose exactly one action" of five, and none of them defers. `Answer-Implementer-Question.md` says "If there is no such work, do nothing and let the cache expire." `ManagerActionKind` has four kinds, and a reply without one fails to parse.
5. **F5 (HIGH → medium), holds in part. Filed open, then fixed in the spec.** `confirm.md` step 7 promotes the record and pushes. `confirmation-pass.md` §3 step 4 sends the confirmer back with no revert, and step 5 applies outcomes only "if the confirmer could not write". The part that does not hold as stated: §5 "When to stop" mitigates this in general terms.
6. **F6 (HIGH → low), holds in part, below the bar. Not filed.** The `.parity.org` files are inputs to the lint-parity test. In code, M0 sets its verification to `passing` together with the status. FM3 is `:status: planned` and scoped to campaign managers. What remains is that subsystem milestones are written `completed` while `refinement_rounds_recorded_<slug>` stays `pending` (correction list below).
7. **F7 (HIGH → medium), holds. Filed open.** CTL-AREQ3 says "the units of a suite that is running are kept". `Cargo-Target-Disk-Policy.md` §7 "What is not covered" says a unit first built outside the wrapper "is protected only by its age".
8. **F8 (HIGH → medium), holds. Filed open.** SDS9 names a partition `<platform>:<provider account id>` while each account may set its own `api-base`. `SyncAccount::partition` is `format!("{}:{}", platform, account_id)`. In the same repository, `ah-vcs-activity` already writes `gitlab:<host>:<id>`.
9. **F9 (HIGH), holds.** The three runbooks 200-ack deliveries into in-memory queues, and GitLab's says "the queue is in-memory and clears on server restart". `chat_webhook_deliveries` stores no payload, and the GitLab handler dedupes before it enqueues, so the runbook's "replay from logs" cannot work. Demonstrating the loss needs a restart test. **Ledger.** This is the most severe finding of the batch that is not filed. It should take the first place that frees.
10. **F10 (HIGH), `already fixed` / `already specified: reviewer miss`.** The research log describes a failure of 2026-10-08. agent-harbor `3506a00f3` fixed it, and agent-harbor-pm `ed83e2c` closed the record. `AgentHarborFS-WinFsp-Adapter.md` "Host Startup and Readiness": "**Readiness is identity, not presence.**" A dated log is history by nature, so no edit.

## Commits (agent-harbor `agents`, pushed; `git ls-remote` = `1281895a2`)

| Commit      | What                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `aafb6ec6e` | Four `open` records (each carries its comparison command and its output; `ah lint` 0.6.17-dev passes on each): `issues/2026-11-29-the-heartbeat-prompt-has-no-outcome-that-leaves-a-parked-session-waiting-while-the-answer-question-prompt-requires-one.org` (F4); `issues/2026-11-29-a-confirmer-publishes-open-before-the-pass-accepts-its-evidence-and-the-pass-closes-a-correct-behaviour-only-when-the-confirmer-could-not-write.org` (F5); `issues/2026-11-29-a-running-suites-unit-first-built-outside-the-wrapper-can-be-pruned-before-its-test-binary-starts-which-ctl-areq3-forbids.org` (F7); `issues/2026-11-29-a-history-partition-is-named-without-the-forge-server-so-accounts-on-two-github-enterprise-or-gitlab-servers-with-one-user-id-share-it.org` (F8) |
| `1281895a2` | Spec fix for F5: `ah-lib/workflows/issue-hunting/confirmation-pass.md` §3 steps 4–5 and `campaign.md` §4. The supervising session sets a promotion it did not accept back to `provisional`, and it applies every outcome whatever the confirmer could write. The commit deletes the F5 record ("Closes ..."). **Gap record: none needed.** These templates are the implementation: `grep -rln 'confirmation-pass\|issue-hunting/confirm' crates packages scripts specs` finds only `specs/ah-lib/ah-lib-file-inventory.md`. The edit carries no history, no status and no mention of the review.                                                                                                                                                                              |

Push: `repro hooks ensure --vcs .` installed the managed hooks. The gate ran for real and printed `repro check: OK`. `--no-verify` was not used. Two earlier attempts were refused: the `reprobuild-llm-agent-packages` sibling checkout was missing, and then my uncommitted spec edit made the tree dirty. Both are in the friction notes.

## Proposed amendments (not made; not confident enough, or the owner's call)

- **F4**, `Heartbeat-Decision.md`: add a sixth outcome, "Leave it waiting", plus a lifecycle field in the injected context. It is not made because `ManagerAction::parse` would reject a reply that names no action: the prompt and `ManagerActionKind` must change together. The gap record is the F4 issue.
- **F8**, `specs/Sensitive-Data-Sources.md` SDS9 and the guide: qualify a partition by the server's authority off the platform's public host (`github:<host>:<id>`), as `ah-vcs-activity` does. It is not made because it renames partitions and grants for anyone on Enterprise. That migration is a design decision. The gap record is the F8 issue.
- **F7**: the policy's "What is not covered" paragraph correctly describes current behaviour, while CTL-AREQ3 is the target. If the owner chose to narrow CTL-AREQ3 instead of fixing the pruner, that would change an authoritative requirement, so it is the developer's decision. The gap record is the F7 issue.
- **F1**, `docs/contributors/sandbox-path-class-audit-2026-07.md` §4: below the bar. The dated audit could point to the M5 verification note that supersedes its trace. It is not made because audits are dated records.
- **F6**, `crates/ah-cli/src/spec.rs` (the subsystem-milestone template) and `specs/Milestones-Files.md`: below the bar. A refinement ledger writes `completed` with a `pending` verification, while Milestones-Files.md says "Readiness is derived from passing verification tests".
- **Duplication (F5)**: the acceptance rules are stated in both `campaign.md` §4 and `confirmation-pass.md` §3. I edited both alike. A shared fragment would remove the duplication, but each template is dispatched as a whole prompt.

## What only a live run or an operator decision can settle

- F2, F3 and F9 need adversarial tests: a resolver edit outside the conflict set; two state directories leasing one resource; a server restart with deliveries queued. They wait in `ledger-waiting.json` until the tracker's provisional count is under 10.
- F4: what the daemon does with a heartbeat reply that names no action. F8: whether two servers' issues merge in `adapter_store.rs` (inferred from reading only).
- Operator: whether the bound counts other batches' provisional records (I read campaign.md §1.7 as yes); which tracker agent-harbor uses (the agent-harbor-pm deviation register says the owner must decide); whether closing F5 by its own spec fix within the batch is wanted.

## Housekeeping

Checker worktrees removed. My clones remain under `~/spec-review-filing/r3ap-batch-001/work/` (agent-harbor about 300 MB, agent-harbor-pm, a sparse history clone, reprobuild-llm-agent-packages) for the manager to delete. No background processes are left.
