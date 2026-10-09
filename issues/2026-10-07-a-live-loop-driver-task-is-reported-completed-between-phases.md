# A loop-driver task is reported `completed` between two phases, while its work is still outstanding

|             |                                                                      |
| ----------- | -------------------------------------------------------------------- |
| Status      | fixed (2026-10-07)                                                   |
| Recorded    | 2026-10-07                                                           |
| Observed in | agent-harbor `9bdb88b1c` (`agents-to-dev-2026-10-02`)                |
| Area        | task lifecycle, editor sidebars, task status projection, loop driver |

## Observed

Both editor plugins reported an `engine: agent-harbor` task as `completed`
while its loop driver was still executing it, and specifically while its
supervisor was blocked on an unanswered feedback request:

```
tests/ide-e2e/vim/tests/scenario_feedback_delayed.rs:102
tests/ide-e2e/emacs/tests/scenario_feedback_delayed.rs:76
assertion `left != right` failed: task should not be completed while feedback is pending
  left: Some("completed")
 right: Some("completed")
```

The driver's own record, written by the same run, says the task is mid-flight:

```json
{
  "loopId": "loop-1791372924337-984d0aa6",
  "phase": "supervision",
  "iteration": 0,
  "activeSessionId": "e8a314b3-5431-43cb-87e7-42af5a97c41a",
  "endedAt": null
}
```

and the milestone's `agent-outputs` directory holds the coordinator and
reviewer documents but **no `m1_supervisor_decision.json`** — the supervisor has
decided nothing. The driver is behaving correctly throughout: a missing
decision artifact is defined to mean _more work_
(`parseSupervisorOutput` → `CONTINUE_DEVELOPMENT`,
`packages/loop-driver/src/strategies/planning.ts`), never completion.

**One wrong rule, implemented four times.** A loop driver runs one phase
session at a time, so between two phases every session it has started is
`completed` and the next one does not exist yet. Four independent places read
that shape as "the task is finished":

1. **`agent-harbor-sidebar--task-status`** (`ide-plugins/emacs/`) promoted a task
   to `completed` when every session it knew about was `completed`, overriding a
   daemon that correctly answered `running`.
2. **The same clause in `task_status`** (`ide-plugins/nvim/lua/agent-harbor/panel.lua`).
3. **`--latest-event-status-for-task` / `latest_event_status_for_task`** in both
   plugins folds the status _events_ of every session bound to the task, so the
   newest one in that window is the phase that just ended — and both plugins
   returned it as the task's status. This was the proximate cause of the
   observed failures; the daemon never reported `completed` in the instrumented
   reproductions. It also contradicted the plugins' own documented intent: the
   docstring beside it already states that "the task's overall status is the
   OUTER task's status, owned by the manager session that hosts the task".
4. **`reconcile_task_status_with_session_statuses`**
   (`crates/ah-rest-server/src/handlers/tasks.rs`) and
   **`final_task_status_from_session_records`**'s caller
   (`crates/ah-rest-server/src/executor.rs`) could reach the same conclusion
   server-side, the latter by writing `completed` into `tasks.status`. Neither
   was observed firing for this task, but both encode the same unsound rule and
   the executor one is persistent — and the comment above
   `final_task_status_from_session_records` records that this shape has already
   produced one incident (an `ah spec refine` campaign whose SDK credential was
   revoked between two rounds).

Two things made this worse than a momentary wrong answer:

- A task that is already terminal keeps the status it reached
  (`specs/REST-Service/API.md`), so the momentary answer is what clients
  remember.
- It is load-dependent and intermittent: a client has to sample inside the
  window. It reproduced in `ide-e2e-vim` under a host load of ~135, in an
  independent `ide-e2e-emacs` run, and in roughly one run in two to three of the
  single delayed-feedback binary under load, while passing otherwise.

## Expected

The loop driver owns the lifecycle of the task it is driving, and the daemon
owns what it reports. While the driver's phase is present and not terminal, the
task is not finished, whatever its sessions happen to read; and an editor must
not promote a task the daemon calls unfinished.

The abnormal projections stay: a running loop whose sessions have all
**stopped**, **failed** or been **cancelled** has lost them and is not going to
continue, which is what
`task_status_projects_failed_when_running_loop_loses_all_sessions` pins, and a
failure status still reaches the editor immediately.

## Fix

- Both plugins stop deriving completion from sessions. The all-sessions-completed
  promotion is removed, and a session status _event_ may no longer promote a task
  to `completed` — it still reports progress, and failures still win, because
  they are handled earlier.
- `reconcile_task_status_with_session_statuses` takes the loop phase and declines
  to project `Completed` from an all-`completed` session set while that phase is
  present and non-terminal.
- `reconcile_parent_task_after_session_terminal` refuses to write a final
  `tasks.status` while the driver's record says it is live, so the premature
  answer cannot become persistent.

One predicate carries the rule for both server layers,
`LoopStateMetadata::is_live`, pinned by
`loop_state_is_live_only_while_the_driver_still_owns_the_task`, with
`task_status_stays_running_when_a_live_loop_is_between_phases` and
`task_without_a_loop_phase_still_completes_from_its_sessions` covering the
projection.

## Reproduction

Run either delayed-feedback editor suite repeatedly while the host is
saturated, so a phase boundary lands inside the editor's poll window:

```sh
# saturate the box, then repeat — it is intermittent
just test-rust-package-focused ide-e2e-vim   --test scenario_feedback_delayed
just test-rust-package-focused ide-e2e-emacs --test scenario_feedback_delayed
```

Both assert `task should not be completed while feedback is pending`, which is
the oracle. A single green run proves nothing.

## Note on verifying a daemon-side fix here

`resolve_or_build_workspace_binary` (`tests/ide-e2e/harness/src/harness/binaries.rs`)
builds the `ah` binary only when it is **missing**, so the editor e2e suites
silently reuse a stale daemon. Several apparently-green runs of this oracle were
measuring a daemon built before the change under test. Rebuild it explicitly
(`cargo build -p ah-cli --bin ah`) before trusting an ide-e2e result about
daemon behaviour.
