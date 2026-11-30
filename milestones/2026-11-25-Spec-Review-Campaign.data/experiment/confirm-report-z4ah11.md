<!-- cspell:disable -->

# Report: batch z4ah11 (agent-harbor), 2026-11-29

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- All ten findings cite agent-harbor `specs/`. agent-harbor is INTERNAL (`gh repo view`: `visibility: INTERNAL`, `viewerPermission: ADMIN`), and its tracker is its own `issues/` on `agents`, as in the precedent and the r2bah batches. Nothing went to a public repository.
- Fresh clone with full history: `git clone --filter=blob:none -b agents` into `work/ah`. `is-shallow-repository` = false. Its tip `8b3c12e15` is the bundle's commit. Each checker worked in its own detached worktree at `8b3c12e15`, under the session scratchpad, away from `answers/`. Both worktrees are removed. Checkers got only the finding text and the repository.
- **Bound:** `issues/` holds 11 `provisional` records at `8b3c12e15`, more than the bound of 10. So no finding was filed `provisional`. Findings that a document comparison demonstrates were filed `open`; the rest went to `ledger-waiting.json`.
- **HOLD respected:** nothing was pushed. I ran `repro hooks ensure --vcs .` before committing and cloned `reprobuild-llm-agent-packages` beside the checkout. Both commits went through the installed hooks without error; I did not check which pre-commit checks actually ran.

## pending push to agents

Local branch `agents` in `~/spec-review-filing/z4ah11/work/ah`, based on `8b3c12e15`:

- `c6e2c002f` docs(issues): record two spec contradictions and add round-3 evidence to four records
- `21bd7b762` docs(specs): advance next_fire_at after a Forbid skip in the scheduler sketch

`origin/agents` has since moved to `de33faf61`. The six upstream files it changed do not include any file these commits touch or cite (`git diff --stat 8b3c12e15 origin/agents -- <cited files>` is empty), so a rebase onto it is clean. The push needs that rebase, then the `repro check` pre-push gate. Both commits are docs-only, and no `--no-verify` is needed or planned.

## Counts

|                                                           |                                                                                                                                    |
| --------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| Findings checked (independent checker each)               | 10                                                                                                                                 |
| Held as written                                           | 7 (WS1, WS2, WS3, WS4, WF1, WF4, WF5)                                                                                              |
| Held in part                                              | 3 (WS5, WF2, WF3)                                                                                                                  |
| Rejected                                                  | 0                                                                                                                                  |
| Duplicates of existing records                            | 5 (WS1, WS3, WF1, WF3 first half, WF4)                                                                                             |
| Precision (held in full or in part ÷ checked)             | 10/10 = 1.00. Held as written: 7/10 = 0.70. New and held (not duplicates): 5/10 = 0.50                                             |
| Severity                                                  | No CRITICAL finding kept its rating (WS1 and WS2 became medium). Of the HIGH findings only WF1 stayed high; the rest became medium |
| Filed as provisional                                      | 0 (bound reached)                                                                                                                  |
| Filed `open` (demonstrated by a comparison before filing) | 2: WF5 `open`; WS4 `open (awaiting decision)`                                                                                      |
| Moved to open                                             | 0 (none were filed provisional)                                                                                                    |
| Evidence appended to existing records                     | 4 (WS1, WS3, WF1, WF3); WF4's record already holds the finding in its 2026-11-29 addendum                                          |
| Specs changed                                             | 1 (`21bd7b762`, WF3 second half, verdict `already specified: spec lags code`)                                                      |
| Plans filed                                               | 0                                                                                                                                  |
| Waiting in the ledger                                     | 3 (WS2, WS5, WF2)                                                                                                                  |
| `already specified: reviewer miss`                        | 0                                                                                                                                  |
| `already specified: spec lags code`                       | 1 (WF3 pseudocode half)                                                                                                            |

## Per finding

| #          | Finding (short)                                                                                                 | Verdict                                                                                                                                                                                         | Outcome                                                                                                                                                                                                  |
| ---------- | --------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| WS1 (CRIT) | A parent ID used only for event routing stops the child's own workspace preparation                             | holds (gap, medium)                                                                                                                                                                             | duplicate of `2026-11-14-a-task-launched-with-a-parent-session-skips-its-contracts-workspace-preparation.org` (needs product decision); the spec still says the case "is open"; evidence appended        |
| WS2 (CRIT) | The plan that requests a credential also decides where the broker sends it                                      | holds (design, medium). It needs the ability to change the recorded workspace source                                                                                                            | ledger                                                                                                                                                                                                   |
| WS3 (HIGH) | The repository grant has no physical enforcement when `projects` is absent                                      | holds (gap, medium)                                                                                                                                                                             | duplicate of `2026-11-29-admission-checks-the-repository-grant-only-when-a-launch-names-projects-...` (open); the `repositories = []` case was appended                                                  |
| WS4 (HIGH) | Parking a repo on a focus-only machine unlocks accounts that the repo's still-readable code forbids             | holds (contradiction, medium)                                                                                                                                                                   | **filed `open (awaiting decision)`**. Two passages of `Workspace-Repositories.md` contradict each other, and the fix changes RAR-AREQ1 or RAR-AREQ3; NSP-AREQ11 already decided the path-subset analogue |
| WS5 (HIGH) | Hosted account and history checks depend on how the launch is spelled                                           | holds in part (gap, medium). Correction: the hosted launcher does check at credential selection, but only over the view's repositories, not inherited history                                   | ledger                                                                                                                                                                                                   |
| WF1 (HIGH) | Scheduled-task authorization is not enforced                                                                    | holds (gap, high)                                                                                                                                                                               | duplicate of `2026-11-29-scheduled-task-endpoints-check-only-the-tenant-...` (open, awaiting decision); evidence appended. The "workspace filter ignored" point rests on stale text                      |
| WF2 (HIGH) | Source deduplication does not say which bindings own an event                                                   | holds in part (gap, medium). "Can run the wrong B" does not hold, because revisions are pinned at acceptance                                                                                    | ledger                                                                                                                                                                                                   |
| WF3 (HIGH) | The per-`fire_at` unique index does not implement Forbid/Replace; the Forbid skip `continue`s before advancing  | holds in part. First half: duplicate of the provisional `2026-11-29-concurrency-admission-...` record (evidence appended). Second half: true of the pseudocode only, since `runner.rs` advances | **spec fixed** `21bd7b762`                                                                                                                                                                               |
| WF4 (HIGH) | A claimed fire has no takeover protocol, and the delegated inbound message has no occurrence key                | holds (gap, medium)                                                                                                                                                                             | duplicate of `2026-11-08-a-scheduled-run-orphaned-...` (open), whose 2026-11-29 addendum already says this; nothing added                                                                                |
| WF5 (HIGH) | Trigger Bindings and Server-Initiated Workflows each assign the general level-triggered controller to the other | holds (contradiction, medium)                                                                                                                                                                   | **filed `open`**, demonstrated by grep                                                                                                                                                                   |

Every verdict, with the checkers' verbatim quotes, is in `checks.json`.

## Records (agent-harbor `agents`, commit `c6e2c002f`, not pushed)

- New: `issues/2026-11-29-trigger-bindings-sends-level-triggered-ownership-to-server-initiated-workflows-which-defers-the-controller-back-to-trigger-bindings.org` (WF5, `open`)
- New: `issues/2026-11-29-on-a-developer-machine-parking-a-repository-unlocks-accounts-its-policy-forbids-while-its-live-checkout-stays-readable.org` (WS4, `open (awaiting decision)`)
- A dated round-3 entry was appended to each of: `2026-11-14-a-task-launched-with-a-parent-session-...` (WS1), `2026-11-29-admission-checks-the-repository-grant-...` (WS3), `2026-11-29-scheduled-task-endpoints-check-only-the-tenant-...` (WF1), `2026-11-29-concurrency-admission-of-a-scheduled-task-...` (WF3)

`ah lint` (0.6.17-dev): both new records pass. The six files give 9 errors, all from before my edits: 8 in the legacy-format 2026-11-14 record, plus `provisional` being rejected by the installed `ah`. The count is the same before and after my edits.

Archive search: I ran the live `grep` over `issues/` for each finding's terms. I also matched the names of all 527 resolved records (`git log --diff-filter=D --name-only -- issues/`). I stopped the `git log -S` pickaxe because it was still running after 10 minutes in the blob-less clone (friction note 4). A resolved record whose name lacks the terms could have been missed.

## Spec changes and their gap records

- `21bd7b762` `specs/Scheduled-Tasks.md` § "Scheduler runtime": the `Forbid` branch of the loop sketch no longer `continue`s past `store.advance_next_fire`. **Gap record: none needed.** The code already matches the new text: `crates/ah-scheduled-tasks-runtime/src/runner.rs` `process_due_row` calls `record_fire(&row, fire_at, RunState::Skipped, true)` after a Forbid skip, under the comment "Advance the schedule ... so the row's next_fire_at moves past `fire_at`". The text carries no status marker, so no `Proposed`/`Approved` question arises.

No spec edit for WS4 and WF5:

- WS4 needs the developer's decision, because it touches RAR-AREQ1/RAR-AREQ3. Its record has a `* Decision needed` section with a proposed answer.
- WF5: which document owns the controller is settled (Trigger Bindings, according to Server-Initiated Workflows and both plans). The campaign record itself is new design, and I am not confident enough to write it. See the proposed amendment below.

## Proposed amendments (not made)

- **WF5, `specs/Trigger-Bindings.md` § "Dispatch semantics" (DRY / ownership):** replace "Level-triggered bindings reuse [Server-Initiated Workflows]: fenced ownership, ..." with Trigger Bindings' own definition of the level-triggered campaign record:
  - unique per (tenant, binding, scope);
  - the observation revision that started it;
  - the owner's lease epoch;
  - the transitions for start, resume, clear (`on-clear`) and rearm;
  - the marker of an authorised stop.

  It would point to Server-Initiated Workflows only for the promotion and persistent-agent rules. `Server-Initiated-Workflows.md` § "Deferred: Generic Level-Triggered Controllers" and its status line would then point to that section and stop calling the controller deferred. Gap record: the WF5 issue.

- **WF1, `specs/Scheduled-Tasks.md` § "Planned Changes: Extension-Owned Schedules" item 2 (spec lags code):** "Today the implementation stores only `org_id` and ignores the `workspace_id` filter" is false at `8b3c12e15`. `list_scheduled_tasks` filters on `workspace_uid`, and `crates/ah-local-db/src/scheduled_tasks.rs` stores `workspace_uid`, `repository_id` and `owner_extension`. The whole item, and possibly items 1 and 3, may have graduated. That needs one owner pass over the section rather than a one-sentence edit, so I left it.
- **WF3, `specs/Scheduled-Tasks.md` § "Lifecycle controls" / "Scheduler runtime":** after the decision on the concurrency record, state per-schedule serialized admission once and point to it from `trigger` and the Runner sketch.
- **WF2, `specs/Trigger-Bindings.md` § "Event envelope and mapping":** say whether acceptance and deduplication are per source event or per (event, binding), and how a partial acceptance recovers. This is below the bar for an edit by me while it waits in the ledger.

## What only a live run or an operator decision can settle

- **Decisions:**
  - WS4: whether parking a repository on a focus-only machine removes it from the account intersection. This changes RAR-AREQ1 or RAR-AREQ3, so it is the developer's call.
  - WS1: the existing record's open question, now raised by three reviews.
  - WF1: which roles gate scheduled-task operations (existing record).
  - The bound: 11 provisional records were already over it before this batch, and no number is set for records awaiting a decision.
- **Live runs**, with tests described in `ledger-waiting.json` and the records:
  - WS2: a released credential sent to an unauthorized origin. Exploit-shaped, keep it private.
  - WS5: a hosted continuation carrying private-repo history into a public-only closure.
  - WF2: a crash between two bindings' acceptance.
  - WF3: the trigger-versus-fire race (existing record).
  - WF4: crashes before and after downstream acceptance (existing record).
- **The push:** it waits on the manager's word that the landing queue has drained.

## Other observations

- No `ah ask`, no browser review, no build and no test run.
- Six friction notes are in `friction-notes-z4ah11.md`:
  1. Half the batch re-found existing records.
  2. The bound was exceeded at the start, for the fourth batch in a row.
  3. "Two sub-agents, one finding each" cannot both hold for ten findings.
  4. The pickaxe is impractical in a blob-less clone.
  5. `ah lint` still rejects `provisional`.
  6. The post-commit hook writes no lock record in a fresh clone.
- Kept in `work/`: the clone `work/ah`, which holds the two unpushed commits, and `work/reprobuild-llm-agent-packages`, which the pre-push gate needs. Delete both after the push.
