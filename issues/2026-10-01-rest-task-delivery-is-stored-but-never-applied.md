# `POST /api/v1/tasks` accepts `delivery` (`pr` / `branch` / `patch`, `targetBranch`), stores it, and never acts on it

| | |
|---|---|
| Status | open |
| Recorded | 2026-10-01 |
| Observed in | agent-harbor @ 2338c1ca (`agents`) |
| Area | `crates/ah-rest-server/src/handlers/tasks.rs` (task creation); `crates/ah-local-db` (`TaskLaunchParamsRecord.delivery`); `crates/ah-core/src/agent_executor.rs` (`get_agent_command_with_options`); `crates/ah-core/src/task_manager.rs` (`TaskLaunchParamsBuilder::delivery_method`) |

## Observed

The REST contract parses `delivery` into `DeliveryConfig { mode: DeliveryMode
(Pr | Branch | Patch), target_branch }` (`ah-rest-api-contract`,
`types.rs`). Task creation in `handlers/tasks.rs` serializes the value into
`TaskLaunchParamsRecord.delivery` and inserts it into `task_launch_params`.

Nothing reads it back for execution. Across `crates/`, the only use of a
stored record's `delivery` is the `INSERT` bind in `ah-local-db/src/models.rs`.
The `SELECT`s load the column into the record, but no caller then reads
`.delivery`.

On the execution side, the command builder says outright that the setting is
not wired. `AgentExecutor::get_agent_command_with_options` reads:

```rust
// TODO: Add support for the following options when CLI flags are implemented:
// ...
// - delivery_method: --delivery-method (PR/branch/patch delivery)
// - target_branch: --target-branch (target branch for delivery)
```

`TaskLaunchParamsBuilder::delivery_method` carries the note
`/// TODO: Map to --delivery-method CLI flag when implemented`. The REST
create path does not call it either.

A REST client that asks for `"delivery": { "mode": "pr", "targetBranch":
"main" }` therefore gets `201`, and then the session runs with whatever the
executor does by default. No PR is opened, no branch is targeted, and nothing
is refused or reported.

The CLI behaves differently. `ah task --delivery` resolves the mode and acts
on it (`task.rs`, `resolve_delivery` / `handle_push_with_delivery`). Integration
tests for that path are recorded as done in `milestones/R15.status.md`
("Integration tests for delivery modes (branch/pr/patch) …").

## Expected

`specs/REST-Service/API.md`:

- Data Model: a session's `vcs` holds "repo info and delivery policy
  (PR/branch/patch)".
- The `POST /api/v1/tasks` request example carries
  `"delivery": { "mode": "pr", "targetBranch": "main" }` as part of the
  request.

The spec gives no "accepted but ignored" status for this field. It does give
one to another endpoint: `PUT /api/v1/sessions/{id}` is marked **Status:
Reserved**. An accepted field that changes nothing should either take effect
or be refused by name.

Not specified. Proposed: whether a `delivery` the executor cannot honour
should be refused at creation (`400`/`409`) or accepted with a warning. The
spec does not say.

## Evidence

Reproduced for `branch` by a review run at `2338c1ca`. A local
`ah server start` was given `AH_API_KEY` and an isolated state directory, and
a task was created via `POST /api/v1/tasks` with `Authorization: ApiKey`,
`"delivery": {"mode": "branch"}` and the scripted `mock-agent`. The task was
accepted (`201`) and completed, and its scripted file edit landed in the
workspace. No branch and no commit were created, and no `delivery` event
appeared in `/sessions/{id}/events/history`. The `pr` mode was not run. The
analysis below is from the code.

```sh
grep -rn 'record\.delivery\|\.delivery\.as_deref\|\.delivery\.clone()' --include=*.rs crates | grep -v /tests/
# -> only crates/ah-local-db/src/models.rs (the INSERT bind)
grep -n 'delivery_method' crates/ah-core/src/agent_executor.rs crates/ah-core/src/task_manager.rs
```

To reproduce: start `ah server` with a git repository, then
`POST /api/v1/tasks` with `"delivery": {"mode": "pr", "targetBranch": "main"}`.
If the reading above is right, then when the session completes no PR exists
and no delivery event appears: the SSE `delivery` event (`API.md`, `{ "type": "delivery", "mode": "pr", "url": …
}`) is never emitted.

## Suggested direction

Two options, with different costs:

- Wire the stored `delivery` through to the executor. Either add the CLI
  flags the TODO names, or have the server run the CLI's existing delivery
  step after the session finishes. This delivers what the spec shows. It
  needs push credentials on the executor.
- Until that exists, refuse a `delivery` other than the executor's default
  with a named error, and say so in `API.md`. This is honest and cheap, but it
  removes a field the WebUI's task form already sends
  (`milestones/WebUI.status.md`, "delivery mode configuration").

## Related

- `issues/2026-09-30-rest-dormant-session-resume-rejects-git-provider.md`
  shares the word "delivery" but is about follow-up message delivery, not VCS
  delivery.
- Archive search: `git log --all -i -S'delivery-method' -- issues/` found
  nothing.
