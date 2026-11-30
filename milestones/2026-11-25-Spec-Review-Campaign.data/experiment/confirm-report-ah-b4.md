<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: spec-review batch ah-b4 (agent-harbor)

Date: 2026-11-29. Clusters: `workflow-graphs-and-triggers`, `workspaces-and-execution-profiles`. The ten `file_first` findings were checked. The 45 `deferred` findings were not touched.

## Where things went (Stage A)

- All cited documents are in `agent-harbor` (github.com/agent-harbor/agent-harbor, visibility **INTERNAL**, not public) under `specs/`. The reviewer read `d99fdcbdc6`, which is still `origin/dev`. Checks ran at `agents` = `79a928ab07`, 8315 commits ahead of `dev`. The cited files changed a lot between the two.
- Tracker: `agent-harbor/issues/` on `agents`, org records, following `precedent/filing-report-ah-platform.md`. `agent-harbor-pm` (PRIVATE) was searched too, because its README deviation register says the in-repo `issues/` is unsettled and asks for "search both places" (friction note 1).
- Clones were blobless with full history (`git rev-parse --is-shallow-repository` = false). The archive search read every version of every file ever under `issues/`: 2677 blobs on `agents`, 278 on agent-harbor-pm `latest` (friction note 6 explains why this was done with `git cat-file --batch` and not the pickaxe).
- Bound: the tracker held 10 `provisional` records before this batch. One is `awaiting decision`, so 9 wait for a test, which left 1 place. F05 took it, and F09 waits in `ledger-waiting.json`.

## Findings (Stages B to D)

Each check was done by a fresh sub-agent, at most two at a time. Each had its own working copy and was given only the finding's text and documents. Raw verdicts are in `checks.json` and `checks-raw/`.

| ID  | Finding (short)                                                         | Verdict                          | Kind / severity (checker)             | Outcome                                                                                               | Commit                   |
| --- | ----------------------------------------------------------------------- | -------------------------------- | ------------------------------------- | ----------------------------------------------------------------------------------------------------- | ------------------------ |
| F01 | Scheduled run lifetime ends at dispatch                                 | holds in part                    | gap / medium                          | filed **open**, then closed by the spec fix                                                           | `60a230d3c`, `77ac19dc9` |
| F02 | Materialization loses workspace identity                                | holds in part                    | contradiction / medium                | filed **open**                                                                                        | `60a230d3c`              |
| F03 | No lease or recovery for abandoned runs; inbound has no idempotency key | holds in part                    | gap / medium                          | **duplicate**: evidence added to `2026-11-08-a-scheduled-run-orphaned-...-blocks-forbid-for-ever.org` | `19fbf26a4`              |
| F04 | Config-source and membership revisions conflated                        | holds in part                    | gap / medium (filed as contradiction) | filed **open**                                                                                        | `60a230d3c`              |
| F05 | Check-then-insert concurrency admission                                 | holds                            | gap / medium                          | filed **provisional**                                                                                 | `60a230d3c`              |
| F06 | No bootstrap of a new hosted workspace's snapshot                       | holds                            | gap / medium                          | filed **open**                                                                                        | `60a230d3c`              |
| F07 | Jitter refire and the Forbid `continue`                                 | holds in part, **below the bar** | stale / low                           | not filed; on the corrections list below                                                              | none                     |
| F08 | Repository identity not reconciled                                      | holds in part                    | gap / medium                          | filed **open**                                                                                        | `60a230d3c`              |
| F09 | No revision or snapshot per occurrence; PATCH has no precondition       | holds in part                    | gap / medium                          | **held**: bound reached (`ledger-waiting.json`)                                                       | none                     |
| F10 | Repository grant not enforced for non-project selectors                 | holds                            | gap / medium                          | filed **open**                                                                                        | `60a230d3c`              |

Records filed (all under `agent-harbor/issues/` on `agents`):

- `2026-11-29-a-materialized-workspace-tree-has-no-place-for-its-enrolled-identity-so-discovery-inside-it-finds-per-repository-workspaces.org` (F02, open)
- `2026-11-29-membership-is-said-to-live-in-the-root-checkout-and-in-the-workspace-source-repository-and-a-dedicated-source-has-no-membership-revision.org` (F04, open)
- `2026-11-29-a-new-hosted-workspace-has-no-specified-operation-that-records-its-first-resolution-snapshot.org` (F06, open)
- `2026-11-29-the-db-repo-configuration-layer-is-keyed-by-an-undefined-repository-key-that-no-rule-maps-to-a-workspace-member-or-catalog-entry.org` (F08, open)
- `2026-11-29-admission-checks-the-repository-grant-only-when-a-launch-names-projects-so-an-inline-repository-source-or-a-starting-point-is-not-held-to-it.org` (F10, open)
- `2026-11-29-concurrency-admission-of-a-scheduled-task-is-check-then-insert-so-a-trigger-racing-a-fire-admits-two-runs-under-forbid.org` (F05, provisional)
- `2026-11-29-the-runstate-comments-end-a-scheduled-run-at-dispatch-while-run-history-ends-it-with-its-task.org` (F01, open; deleted by the fix `77ac19dc9`)
- amended: `2026-11-08-a-scheduled-run-orphaned-between-its-claim-and-its-dispatch-record-blocks-forbid-for-ever.org` (F03 addendum)

What the checks changed:

- **F01:** the reviewer's main scenario (an hourly Forbid task overlapping itself) no longer holds at `agents`. A § Run history paragraph added after the snapshot keeps a `task` fire's run `Running` until its task ends. Only the stale `RunState` comments and the unstated inbound lifetime were left. History shows this was the unfinished half of the resolved record `2026-10-11-a-scheduled-run-leaves-the-in-flight-states-at-dispatch` (closed by `73c18689b`).
- **F03:** the code's `dispatch_pending_runs` recovers an orphaned `Pending` row, so the reviewer's scenario does not occur. The stranded case is `Running` with no task, which the 2026-11-08 record already covers.
- **F02:** narrowed to discovery, configuration and indexing done inside the materialized tree. Routing uses the contract's logical identity.
- **F04:** the reviewer's premise that `projects.toml` stays in the root is not stated in the spec. The spec states membership's location two ways.
- **F05:** dropped "the new task writes to the same workspace". The spec does not establish a shared workspace.
- **F07:** the implementation already advances on a Forbid skip and does not refire a jittered occurrence. Only the published pseudocode is wrong, which is below the bar.
- **F08:** `Configuration.md` does define a lookup (root path, else remote URL). What is missing is the undefined "repository key", the member-to-row mapping, and the alias, rename and fork rules.
- **F09:** an admitted occurrence does have an immutable contract with a pinned profile revision, and schedules have no editable principal today.

How Stage D confirmed them: each open record carries the `grep` or `git grep` command and its literal output, re-run from the filing clone. F02 and F04 are contradictions between passages. F06, F08 and F10 are absences shown by a search: four of the six open records are gaps of this kind (friction note 8). F05 needs a running race test, which was not run on this host.

## Numbers

- Checked: 10.
- Holds: 3 (F05, F06, F10).
- Holds in part: 7 (F01, F02, F03, F04, F07, F08, F09).
- Does not hold: 0.
- Already fixed or specified: 0 in full. F01's main scenario was already specified at `agents`; its remainder held.
- Duplicates: 1 (F03).
- Below the bar: 1 (F07).
- Filed as provisional: 1 (F05).
- Moved to open: 6 (F01, F02, F04, F06, F08, F10). All six were filed straight to `open`, because the document comparison was run before filing. F01 was then closed by its spec fix.
- Specs changed: 1 (`specs/Scheduled-Tasks.md`, `77ac19dc9`).
- Plans filed: 0. F01's code already conforms (`Runner::dispatch_claimed_run`), so there was no gap to plan. The other open records describe their own gaps.
- Waiting in the ledger: 1 (F09).
- **Precision**, held over checked: 10/10 if "holds in part" counts as held; 3/10 counting only findings upheld as written. Nine of the ten cleared the bar after narrowing, and seven were narrowed.

## Spec change (Stage E)

- `77ac19dc9` `docs(scheduled-tasks): state one run lifetime per target kind`. It touches only `specs/Scheduled-Tasks.md` and deletes the F01 record. It changes:
  - the `RunState` comments for `Running` and `Succeeded`;
  - architecture step d;
  - one new paragraph in § Run history: a `delegated_agent_inbound` run ends `Succeeded` at acceptance, and the delegated session's later work is outside the concurrency policy. This is what `Runner::dispatch_claimed_run` implements, and what the resolved 2026-10-11 record proposed.

  The front-matter `status: Draft` was left alone. Nothing says `Approved`.

## Proposed amendments (not made: I am not confident the design is right; each is in its record's `* Expected`)

1. F02, `Workspace-Repositories.md` § Project materializer protocol: the preparer installs an identity marker (`.ah-workspace` with the enrolled `id` and the repository/commit map), and the result check permits it by name. The alternative is to carry the identity outside the tree.
2. F04, § Configuration source and precedence: a membership source, with its own repository and revision, separate from the configuration source. Enrollment accepts both, and preview, preparation and the sweep key snapshots by the membership revision. Or else: membership always lives in the configuration source.
3. F06, § Project materializer protocol and Execution-Profiles § Admission: a named server operation, with its principal and scoped fetch credentials, that records a hosted workspace's first snapshot, stored where all replicas read it. A project launch without a snapshot is refused with a named diagnostic.
4. F08, Configuration.md § Database Configuration Source: define the "repository key" as one durable repository identity, map each member's `repository_id` to it in the contract, and state the alias, rename and fork rules.
5. F10, Execution-Profiles.md § Admission step 2: normalize every source selector into one repository set and hold that set to the grant whatever the selector. Or state that named-starting-point views may hold a kept repository outside the grant, and in which access mode.

Below the bar, a correction to `specs/Scheduled-Tasks.md` (F07): the published `Scheduler runtime` loop should advance `next_fire_at` on a Forbid skip, and § Jitter should state that the next fire is the first base fire whose jittered instant is strictly after the cursor.

## Landing and gates

- Pushes to `agents`: `60a230d3c` and `19fbf26a4` (records), then `77ac19dc9` (spec). Each was a plain fast-forward after a rebase onto the moving tip. Docs-only.
- No hook was bypassed and `--no-verify` was not used. The fresh clone had no managed hook, and `repro check --mode pre-push` printed "not a workspace; nothing to enforce ... pre-push gate is a no-op". **No pre-push gate actually ran on these three commits** (friction note 7).
- `ah lint` (0.6.17-dev) passes on all six open and amended records. It rejects only `:status: provisional` on F05, which it does not know yet; the campaign's ah-b1 records fail the same way (friction note 5). `prettier`, `markdownlint-cli2`, `lychee` and `cspell` are not installed here, so none was run on the spec change.
- No commit carries a trailer.

## What only a live run or an operator decision can settle

- **F05:** the race test in its `* Confirmation` (trigger against fire, and two Runners, on real SQLite and Postgres).
- **F10:** the attack-shaped admission test (an inline `repository-source` for, or a starting point holding, an ungranted repository is admitted today). Its code half was read by the checker, not run.
- **F06:** whether code already has an unspecified server-side resolve. The checker read no code.
- **F09** (waiting): PATCH between occurrence insert and dispatch, and a retry after an edit (expected 409).
- **Operator decisions:**
  - F01's inbound lifetime, now written as the code behaves. The alternative, following the delegated session, would be a code change.
  - Whether absence-by-search findings should be `open` or `provisional (awaiting decision)` (friction note 8).
  - Agent-harbor's tracker placement (pm deviation register).
  - Whether campaign spec pushes must come from a workspace checkout so that `repro check` enforces something.

## Housekeeping

- Working clones are left in `work/`: `ah` (sparse filing clone), `ah-issues` (issues-history clone), `pm`. Checker copies are in the scratchpad (`chk1.nbIf`, `chk2.z4gD`). About 390 MB in all, none of them an operator checkout.
- My own long-running search shell was stopped by PID after its cwd confirmed it was mine. Other sessions' `git log` processes were left alone.
- No online review was run. No sub-agent was given the answers.
