# AH CLI: Snapshots, Branches, and Feedback

[← Back to CLI Overview](README.md)

---

## 4) Snapshots, Branches, Feedback, and Manager Channels

### ah snapshot

```text
ah snapshot list [--workspace-path <PATH> | --session <SESSION_ID> | --branch <BRANCH_ID>] [--remote-server <URL>]
ah snapshot create [--workspace-path <PATH> | --session <SESSION_ID> | --branch <BRANCH_ID>] [--name <TEXT>] [--remote-server <URL>]
ah snapshot show <SNAPSHOT_ID> [--remote-server <URL>]
ah snapshot delete <SNAPSHOT_ID> [--remote-server <URL>]
ah snapshot diff <SNAPSHOT_ID> <AGAINST_SNAPSHOT_ID> [--remote-server <URL>]
```

### ah branch

`ah branch` is the **provider-agnostic** entry point for creating, inspecting,
and reclaiming isolated branches/workspaces. `create` provisions an isolated
working copy (using **any** snapshot provider — ZFS, Btrfs, Git worktrees,
AgentHarborFS, …) and reports where the agent should run plus how to reclaim it
later; `list`/`show`/`diff`/`file`/`delete` inspect and manage existing
branches. It works locally (against the local state DB and the selected
snapshot provider) and, when `--remote-server` is given, against a server's
`/api/v1/branches` endpoints. Every subcommand accepts `--json` for
machine-readable output.

> **Supersedes `ah agent workspace prepare`.** `ah branch create` subsumes every
> use case of the former `ah agent workspace prepare` (provider selection,
> working-copy mode, `--cwd`, `--task-id`, `--json`, and the `exec_path` +
> `cleanup_token` output contract). `ah agent workspace prepare` has been
> **removed** — see [its migration note](server.md#ah-agent-workspace-prepare).

```text
ah branch create [--from-snapshot <SNAPSHOT_ID>] [--name <NAME>]
                 [--fs-snapshots <auto|git|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-fskit|disable>]
                 [--working-copy <auto|cow-overlay|worktree|in-place>]
                 [--cwd <PATH>] [--task-id <ID>] [--exec <CMD>...]
                 [--session <SESSION_ID>] [--remote-server <URL>] [--json]
ah branch list   [--workspace-path <PATH>] [--session <SESSION_ID>] [--remote-server <URL>] [--json]
ah branch show   <BRANCH_ID> [--remote-server <URL>] [--json]
ah branch delete <BRANCH_ID> [--remote-server <URL>] [--json]
ah branch diff   <BRANCH_ID> [--remote-server <URL>] [--json]
ah branch file   <BRANCH_ID> <PATH> [--remote-server <URL>] [--json]
```

**`ah branch create`** provisions an isolated branch/workspace and, by default,
prints where it is and how to reclaim it (it does **not** spawn a shell — it is
the script-first primitive; use `--exec`, or `ah agent branch`, to run
something inside it):

- **Provider & working-copy selection** — `--fs-snapshots` picks the snapshot
  provider via the standard
  [FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md)
  algorithm; `--working-copy` picks the isolation mode (`cow-overlay`,
  `worktree`, `in-place`, or `auto`). Both default to `auto` and fall back to
  the `fs-snapshots` / `working-copy` config keys.
- **Source** — `--cwd` selects the repository/directory to branch from
  (default: current directory); `--from-snapshot` branches from a specific
  snapshot instead of the live working copy.
- **Task branch** — `--task-id <ID>` creates/checks-out a git branch named
  `<ID>` inside the prepared workspace (per-task isolation + PR tracking),
  exactly as the former `ah agent workspace prepare --task-id` did.
- **Run inside** — `--exec <CMD>...` runs a command inside the freshly created
  branch (cwd = `exec_path`) instead of just reporting the path.
- **Lifecycle hooks** — the repo's `[branch] pre-create` command runs on the
  host (in the source workspace) **before** allocation, and `[branch]
post-create` runs **inside** the new branch **after** allocation to bootstrap
  it. Because these can come from untrusted repo scope they are trust-tiered
  and consent-gated — see
  [Configuration → `[branch]`](../Configuration.md#branch-section).
- **Resource obligation** — a durable cleanup obligation is recorded in the
  resource-intent ledger **before** the resource is allocated (R1), so an
  interrupted create never leaks; `ah branch delete` discharges it only after
  the resource is confirmed gone (R2). See
  [Task-Resource-Management.md](../Task-Resource-Management.md).

**Output.** With `--json`, `create` emits the machine-readable contract task
managers consume — identical to the former `ah agent workspace prepare --json`
plus `branch_id`:

```json
{
  "branch_id": "br_9f3a…",
  "exec_path": "/path/to/workspace",
  "working_copy": "cow_overlay",
  "provider": "zfs",
  "cleanup_token": "zfs:ah_12345_67890",
  "task_branch": "my-task-123"
}
```

- `exec_path` — the directory agent processes (agent, lazygit, editors) `cwd`
  into.
- `cleanup_token` — provider-prefixed teardown handle. It is a convenience
  mirror of the durable ledger obligation, **not** the sole record: a crashed
  caller's branch is still reclaimed by the reaper even if the token is lost.

**Stacking with `ah agent sandbox` and `ah <agent>`.** `ah branch` composes with
process isolation and agent launchers just as `ah agent branch` does — a branch
(filesystem isolation) + a sandbox (process isolation) + the agent:

- _Interactively / stacked_: `ah branch create --exec bash` (or entering the
  branch) exports `AH_BRANCH_ID`; a nested `ah agent sandbox -- …` or
  `ah <agent>` auto-detects it and runs inside the same branch — no explicit
  `--branch` needed.
- _Programmatically_: a task manager reads `exec_path` from `--json`, sets it as
  the working directory, and launches `ah <agent>` / `ah agent sandbox` there.

This stacking (and the branch's isolation + cleanup obligations) is exercised by
the Task-Resource-Management **M14** branch isolation + cleanup integration
tests.

`list`/`show`/`diff`/`file`/`delete` inspect and manage existing branches;
`file` previews bytes from the branch head snapshot and includes a `text` field
in JSON output when the content is valid UTF-8.

**`list` / `show` / `delete` route local-vs-remote exactly as `create` does.**
With a REST target (`--remote-server`, `--api-base-url`, `AH_REMOTE_SERVER`,
`AH_REST_BASE_URL`, or a configured `remote-server`) they address that server's
`/api/v1/branches` endpoints. With no REST target named at all they address the
**local resource-intent ledger**, which is where `ah branch create`'s local
provisioning records its obligations:

- **`list`** prints each branch the ledger owns with its age, idle time and
  abandonment flag — the listing
  [Task-Resource-Management.md](../Task-Resource-Management.md) §6 requires of
  `ah branch list` — plus one line per resource the branch still owns (provider,
  obligation state, substrate identity). That is the same vocabulary
  `ah branch resources` prints, from the same rows and through the same code, so
  the two surfaces cannot disagree about which branches a host owns. `--json`
  emits `{ "branches": [{ "branch_id", "age_secs", "idle_secs", "abandoned",
"resources": [...] }], "count" }`. `--workspace-path` and `--session` filter a
  _server's_ branch index and are refused locally rather than silently ignored.
- **`show`** resolves one id against the same ledger and reports the same facts
  for that branch. An id the ledger does not hold is an error naming
  `ah branch list`, not an empty success.
- **`delete`** discharges the branch's cleanup obligation through the **same**
  reclaim `ah branch rm` runs (the durable ZFS closure, then every other local
  provider, children before parents). It takes no confirmation prompt, because
  the id is already explicit. An unknown id fails naming `ah branch list`; a
  reclaim that fails — including a ZFS clone that still holds its own snapshots
  (`filesystem has children`) — fails with the branch and the blocking resource
  named, never as a silent non-zero exit.

### ah feedback

```text
ah feedback list --task <TASK_ID> [--status <STATUS>] [--type <TYPE>] [--session <SESSION_ID>] [--remote-server <URL>]
ah feedback show <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback respond <FEEDBACK_ID> --task <TASK_ID> (--text <TEXT> | --response-json <JSON> | --response-file <FILE>) [--comment <TEXT>] [--remote-server <URL>]
ah feedback withdraw <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback content list <FEEDBACK_ID> --task <TASK_ID> [--remote-server <URL>]
ah feedback content get <FEEDBACK_ID> <PATH> --task <TASK_ID> [--remote-server <URL>]
ah feedback content put <FEEDBACK_ID> <PATH> --task <TASK_ID> --file <FILE> [--content-type <TYPE>] [--remote-server <URL>]
ah feedback content delete <FEEDBACK_ID> <PATH> --task <TASK_ID> [--remote-server <URL>]
```

These commands use the M17 feedback request, response, and content endpoints.

### CLI/REST parity table

This table is parsed by `verify_cli_rest_parity`. Commands marked `planned`
must include a note and are not treated as implemented mappings.

<!-- CLI_REST_PARITY:BEGIN -->

| Status      | Endpoint                                                | Command                                                                     | Notes                                                                                      |
| ----------- | ------------------------------------------------------- | --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| planned     | POST /api/v1/tasks                                      | ah task create --remote-server <URL>                                        | Direct CLI remote task creation is not wired in M18                                        |
| implemented | GET /api/v1/tasks/{id}                                  | ah task get <TASK_ID>                                                       | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/sessions                         | ah task sessions <TASK_ID>                                                  | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/pause                           | ah task pause <TASK_ID>                                                     | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/resume                          | ah task resume <TASK_ID>                                                    | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/stop                            | ah task stop <TASK_ID>                                                      | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}                               | ah task cancel <TASK_ID>                                                    | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/diff                             | ah task diff <TASK_ID>                                                      | Deprecated task-level diff                                                                 |
| implemented | GET /api/v1/sessions                                    | ah session list                                                             | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}                               | ah session show <SESSION_ID>                                                | Alias ah session get                                                                       |
| implemented | GET /api/v1/sessions/{id}/logs                          | ah session logs <SESSION_ID>                                                | Alias ah session tail                                                                      |
| implemented | POST /api/v1/sessions/{id}/prompt                       | ah session prompt <SESSION_ID> --message <TEXT>                             | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/pause                        | ah session pause <SESSION_ID>                                               | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/resume                       | ah session resume <SESSION_ID>                                              | Message injection is separate                                                              |
| implemented | POST /api/v1/sessions/{id}/stop                         | ah session stop <SESSION_ID>                                                | -                                                                                          |
| implemented | DELETE /api/v1/sessions/{id}                            | ah session cancel <SESSION_ID>                                              | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files                         | ah session files <SESSION_ID>                                               | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files/content/{path}          | ah session file <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff                          | ah session diff <SESSION_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff/{path}                   | ah session diff <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/timeline                      | ah session timeline <SESSION_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/fs-snapshots                  | ah session snapshots <SESSION_ID>                                           | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/fs-snapshots                 | ah session snapshot <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/moments                      | ah session moment <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/seek                         | ah session seek <SESSION_ID>                                                | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/branch                       | ah session branch <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/session-branch               | ah session branch-from-session <SESSION_ID>                                 | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/branches                      | ah session branches <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/summarize                    | ah session summarize <SESSION_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/recording                     | ah session recording <SESSION_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/snapshots                                   | ah snapshot list                                                            | -                                                                                          |
| implemented | POST /api/v1/snapshots                                  | ah snapshot create                                                          | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}                              | ah snapshot show <SNAPSHOT_ID>                                              | -                                                                                          |
| implemented | DELETE /api/v1/snapshots/{id}                           | ah snapshot delete <SNAPSHOT_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}/diff                         | ah snapshot diff <SNAPSHOT_ID> <AGAINST>                                    | against is a query parameter                                                               |
| implemented | GET /api/v1/branches                                    | ah branch list                                                              | -                                                                                          |
| implemented | POST /api/v1/branches                                   | ah branch create --from-snapshot <SNAPSHOT_ID>                              | -                                                                                          |
| implemented | GET /api/v1/branches/{id}                               | ah branch show <BRANCH_ID>                                                  | -                                                                                          |
| implemented | DELETE /api/v1/branches/{id}                            | ah branch delete <BRANCH_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/diff                          | ah branch diff <BRANCH_ID>                                                  | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/files/{path}                  | ah branch file <BRANCH_ID> <PATH>                                           | -                                                                                          |
| planned     | PUT /api/v1/branches/{id}/files/{path}                  | ah branch file put <BRANCH_ID> <PATH>                                       | REST endpoint is implemented; CLI write command is not wired in M18                        |
| planned     | DELETE /api/v1/branches/{id}/files/{path}               | ah branch file delete <BRANCH_ID> <PATH>                                    | REST endpoint is implemented; CLI delete command is not wired in M18                       |
| planned     | POST /api/v1/branches/{id}/directories/{path}           | ah branch mkdir <BRANCH_ID> <PATH>                                          | REST endpoint is implemented; CLI mkdir command is not wired in M18                        |
| planned     | POST /api/v1/branches/{id}/moves                        | ah branch mv <BRANCH_ID> <FROM> <TO>                                        | REST endpoint is implemented; CLI move command is not wired in M18                         |
| implemented | GET /api/v1/agentharborfs/blobs/{algorithm}/{hash}      | none                                                                        | CAS blob fetch; `algorithm=b3` supported                                                   |
| implemented | GET /api/v1/agentharborfs/branches/{id}/manifest        | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/manifest       | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/branches/{id}/ahr             | none                                                                        | Exports branch head as snapshot-carrying AHR; supports `includeSnapshot`                   |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/ahr            | none                                                                        | Exports snapshot as snapshot-carrying AHR; supports `includeSnapshot`                      |
| implemented | GET /api/v1/agentharborfs/branches/{id}/status          | none                                                                        | Local/import materialization, fetch progress, and import evidence                          |
| implemented | POST /api/v1/agentharborfs/imports                      | none                                                                        | Loopback `agent-harbor://fs/branch/{bid}?host=...` import; returns mount path              |
| implemented | POST /api/v1/agentharborfs/imports/ahr                  | ah agent record import <FILE.ahr>                                           | Imports AHR snapshot payload and returns mount path                                        |
| implemented | DELETE /api/v1/agentharborfs/imports/{id}               | none                                                                        | Removes local import mount and releases CAS pins                                           |
| implemented | POST /api/v1/agentharborfs/branches/{id}/prefetch       | none                                                                        | Warms imported branch blobs with prefix/glob/limit filters                                 |
| implemented | GET /api/v1/tasks/{id}/feedback                         | ah feedback list --task <TASK_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}                   | ah feedback show <FEEDBACK_ID> --task <TASK_ID>                             | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/feedback/{fid}/respond          | ah feedback respond <FEEDBACK_ID> --task <TASK_ID>                          | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}                | ah feedback withdraw <FEEDBACK_ID> --task <TASK_ID>                         | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content           | ah feedback content list <FEEDBACK_ID> --task <TASK_ID>                     | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content/{path}    | ah feedback content get <FEEDBACK_ID> <PATH> --task <TASK_ID>               | -                                                                                          |
| implemented | PUT /api/v1/tasks/{id}/feedback/{fid}/content/{path}    | ah feedback content put <FEEDBACK_ID> <PATH> --task <TASK_ID> --file <FILE> | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}/content/{path} | ah feedback content delete <FEEDBACK_ID> <PATH> --task <TASK_ID>            | -                                                                                          |
| implemented | GET /api/v1/manager/status                              | ah manager status                                                           | -                                                                                          |
| implemented | GET /api/v1/manager/channels                            | ah manager channels list                                                    | -                                                                                          |
| implemented | POST /api/v1/manager/channels                           | ah manager channels create --type <TYPE>                                    | -                                                                                          |
| implemented | GET /api/v1/manager/channels/{id}                       | ah manager channels show <CHANNEL_ID>                                       | -                                                                                          |
| implemented | PATCH /api/v1/manager/channels/{id}                     | ah manager channels update <CHANNEL_ID>                                     | -                                                                                          |
| implemented | DELETE /api/v1/manager/channels/{id}                    | ah manager channels delete <CHANNEL_ID>                                     | -                                                                                          |
| implemented | POST /api/v1/manager/channels/{id}/test                 | ah manager channels test <CHANNEL_ID>                                       | -                                                                                          |
| planned     | POST /api/v1/chat/start-tokens                          | ah manager join <NETWORK>                                                   | Mints private-chat start-token; body carries network; see External-Conversation-Routing.md |
| planned     | GET /api/v1/chat/bindings                               | ah manager bindings list [--network <NETWORK>]                              | Lists current user's private-chat bindings across networks                                 |
| planned     | DELETE /api/v1/chat/bindings/{id}                       | ah manager bindings revoke <BINDING_ID>                                     | Revokes a private-chat binding                                                             |
| planned     | POST /api/v1/chat/room-tokens                           | ah manager rooms invite <NETWORK> --workspace <WS>                          | Mints group-binding token; body carries network + workspace                                |
| planned     | GET /api/v1/chat/rooms                                  | ah manager rooms list                                                       | Group-chat bindings index across networks                                                  |
| planned     | GET /api/v1/chat/rooms/{id}                             | ah manager rooms show <ROOM_BINDING_ID>                                     | Group-chat binding detail                                                                  |
| planned     | DELETE /api/v1/chat/rooms/{id}                          | ah manager rooms revoke <ROOM_BINDING_ID>                                   | Group-chat binding revoke                                                                  |
| planned     | POST /api/v1/chat/{network}/webhook/{secret}            | none                                                                        | Network → AH inbound delivery; secret resolves to a `manager_channels` row                 |
| implemented | GET /api/v1/manager/voice-descriptors                   | none                                                                        | REST metadata for future manager voice MCP/UI wiring                                       |
| implemented | GET /api/v1/sdk                                         | none                                                                        | TaskOrchestrationSDK capability discovery                                                  |
| implemented | POST /api/v1/tasks/{id}/sub-sessions                    | none                                                                        | TaskOrchestrationSDK task-scoped sub-session spawn                                         |
| implemented | GET /api/v1/tasks/{id}/loop-state                       | none                                                                        | TaskOrchestrationSDK loop-state read with ETag                                             |
| implemented | PUT /api/v1/tasks/{id}/loop-state                       | none                                                                        | TaskOrchestrationSDK loop-state write with If-Match                                        |
| implemented | POST /api/v1/tasks/{id}/milestones/append               | none                                                                        | TaskOrchestrationSDK milestone append                                                      |
| implemented | GET /api/v1/tasks/{id}/memory/{filename}                | none                                                                        | TaskOrchestrationSDK manager memory read                                                   |
| implemented | PUT /api/v1/tasks/{id}/memory/{filename}                | none                                                                        | TaskOrchestrationSDK manager memory replace                                                |
| implemented | POST /api/v1/tasks/{id}/memory/{filename}/append        | none                                                                        | TaskOrchestrationSDK manager memory append                                                 |
| implemented | POST /api/v1/tasks/{id}/memory/search                   | none                                                                        | TaskOrchestrationSDK manager memory search                                                 |
| implemented | POST /api/v1/manager/notifications                      | none                                                                        | TaskOrchestrationSDK outbound notification                                                 |
| planned     | none                                                    | ah session resume <SESSION_ID> --message <TEXT>                             | REST resume has no message body; use ah session prompt after resume                        |
| implemented | WS /api/v1/sessions/{id}/terminal                       | ah session attach <SESSION_ID>                                              | Cross-machine terminal attach; server mediates over the executor enrollment channel        |
| planned     | none                                                    | ah session run <SESSION_ID> <PROCESS>                                       | Local namespace process launch has no REST endpoint or CLI implementation in M18           |
| planned     | none                                                    | ah session diff --format split/html                                         | Current CLI prints server unified diffs only                                               |
| planned     | POST /api/v1/scheduled-tasks                            | ah task --schedule <SPEC>                                                   | Creates a ScheduledTask record; see Scheduled-Tasks.md                                     |
| planned     | GET /api/v1/scheduled-tasks                             | ah scheduled-task list                                                      | Tenant-scoped list                                                                         |
| planned     | GET /api/v1/scheduled-tasks/{id}                        | ah scheduled-task show <ID>                                                 | Includes next 5 fires                                                                      |
| planned     | PATCH /api/v1/scheduled-tasks/{id}                      | none                                                                        | Manager-agent tool only (no direct CLI update; use pause/resume/trigger)                   |
| planned     | DELETE /api/v1/scheduled-tasks/{id}                     | ah scheduled-task delete <ID>                                               | Soft delete (status=Disabled)                                                              |
| planned     | POST /api/v1/scheduled-tasks/{id}/pause                 | ah scheduled-task pause <ID>                                                | Sets paused=true; no further fires until resumed                                           |
| planned     | POST /api/v1/scheduled-tasks/{id}/resume                | ah scheduled-task resume <ID>                                               | Does NOT catch up pause-window fires                                                       |
| planned     | POST /api/v1/scheduled-tasks/{id}/trigger               | ah scheduled-task trigger <ID>                                              | Subject to concurrency_policy                                                              |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs                   | ah scheduled-task runs <ID>                                                 | Persistent run history                                                                     |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs/{run_id}          | none                                                                        | Run detail (covered by `runs` list)                                                        |
| planned     | POST /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel  | ah scheduled-task cancel-run <ID> <RUN_ID>                                  | Cancels in-flight run                                                                      |
| planned     | POST /api/v1/scheduled-tasks/validate-schedule          | none                                                                        | WebUI / TUI preview hook; CLI translates natural-language hints via this endpoint          |
| planned     | GET /api/v1/scheduled-tasks/{id}/next-fires             | none                                                                        | Surfaced inline by `ah scheduled-task show`                                                |

<!-- CLI_REST_PARITY:END -->

---

[← Back to CLI Overview](README.md)
