# ACP Protocol Extensions for Agent Harbor

This document captures the custom ACP surface we expose so IDEs can drive Harbor-specific features (filesystem snapshots, time-travel branching, multi-agent orchestration, timeline playback, and pipeline introspection). The extensions follow ACP’s extensibility rules: method names are namespaced (`_ah/*`, leading underscore per spec), capabilities are advertised during `initialize`, and all requests/notifications use JSON-RPC 2.0 semantics.

References:

- `specs/FS-Snapshots/FS-Snapshots-Overview.md`
- `specs/ah-agent-record.md`
- `docs/archive/milestone-status/ACP.server.md`

---

## Capability Advertisement

During `initialize`, Harbor advertises its standard ACP capabilities and uses the `_meta` namespace (per ACP spec) to declare extension bundles. All Harbor-specific extensions live under `_meta.agent.harbor`.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "agentCapabilities": {
      "loadSession": true,
      "_meta": {
        "agent.harbor": {
          "snapshots": {
            "version": 1,
            "supportsTimelineSeek": true,
            "supportsBranching": true,
            "supportsFollowPlayback": true
          },
          "pipelineIntrospection": {
            "version": 1,
            "supportsStepStreaming": true
          },
          "workspace": {
            "version": 1,
            "supportsDiffs": true
          }
        }
      }
    }
  }
}
```

Clients that do not recognize `agent.harbor` simply ignore the `_meta` section. Clients that do recognize it can call the `_ah/*` methods below (including the pipeline APIs when `pipelineIntrospection.supportsStepStreaming` is `true`).

---

## Data Structures

All APIs share the same snapshot/branch metadata:

```json
{
  "snapshot": {
    "id": "snap-01HV…",
    "label": "tests-green",
    "provider": "zfs|btrfs|agentharborfs|git",
    "workingCopy": "cow-overlay|worktree|in-place",
    "execPath": "/workspace",
    "createdAt": "2025-02-01T12:34:56.123Z",
    "branchable": true,
    "cleanupToken": "opaque",
    "anchor": {
      "executionId": "exec-01HV…", // Recorder execution id (aligns with `ah show-sandbox-execution`)
      "byteOffset": 198000, // REC_SNAPSHOT anchor
      "timelineTs": 123.45 // Seconds since session start
    }
  }
}

{
  "pipelineStep": {
    "pipelineId": "pipe-01HV…",
    "stepId": "pipe-01HV…:2",
    "index": 2,
    "command": "grep ERROR",
    "argv": ["grep", "ERROR"],
    "pid": 12345,
    "stdoutBytes": 4096,
    "stderrBytes": 0,
    "inputBytes": 8192,
    "startedAt": "2025-02-01T12:35:01.000Z",
    "endedAt": "2025-02-01T12:35:04.500Z",
    "executionId": "exec-01HV…",
    "byteRanges": {
      "stdout": { "start": 210000, "len": 4096 },
      "stderr": null
    }
  }
}
```

Branches extend the above with `branchId`, `name`, `status`, `snapshotId`, `mountPath`, `parentSessionId`, and `createdBy`.

---

> **Pipeline stages on a tool result.** The `tool_call_update` that completes a shell tool call carries the per-stage exit codes and byte counts as `_meta["agent.harbor"].pipelineStages`, the same JSON array as the REST `tool_result` event's `pipeline_stages` (snake_case elements, not the camelCase `pipelineStep` above), and the REST server's ACP bridge forwards it unchanged ([Command-Execution-Tracing.md CET-REQ4](Command-Execution-Tracing.md#cet-req4), proposed 2026-11-24).
>
> **Note:** REST counterparts for pipeline introspection (`GET /api/v1/sessions/{sessionId}/executions/{executionId}/pipelines…`) are documented in `specs/REST-Service/API.md`. This section focuses on the ACP extensions that mirror those capabilities.

## Custom Methods (Client → Harbor)

### `_ah/workspace/info`

Returns metadata about the Harbor-managed workspace (provider, working copy mode, exec path, disk usage).

```json
{
  "jsonrpc": "2.0",
  "id": 50,
  "method": "_ah/workspace/info",
  "params": {
    "sessionId": "sess-01HV…"
  }
}
```

Response:

```json
{
  "jsonrpc": "2.0",
  "id": 50,
  "result": {
    "provider": "zfs",
    "workingCopy": "cow-overlay",
    "execPath": "/workspace",
    "usageBytes": 2147483648,
    "snapshotCount": 12,
    "lastSnapshotId": "snap-01HV…"
  }
}
```

### `_ah/workspace/list`

Browse the workspace tree (mirrors `GET /workspace/files`).

```json
{
  "jsonrpc": "2.0",
  "id": 51,
  "method": "_ah/workspace/list",
  "params": {
    "sessionId": "sess-01HV…",
    "path": "src",
    "recursive": false,
    "modifiedOnly": true
  }
}
```

Response matches the REST structure: `{ "path": "src", "type": "directory", "children": [ … ] }`.

### `_ah/workspace/file`

Fetch file metadata/content (without using `fs/read_text_file`). Mirrors `GET /files/{filePath}` and `GET /files/{filePath}/content`.

```json
{
  "jsonrpc": "2.0",
  "id": 52,
  "method": "_ah/workspace/file",
  "params": {
    "sessionId": "sess-01HV…",
    "path": "src/auth.rs",
    "includeContent": true
  }
}
```

Response includes metadata (`status`, `lines_added`, `lines_removed`, `last_modified`, etc.) and optional full content.

### `_ah/workspace/diff`

Fetch file diff(s) (mirrors `GET /diff` endpoints).

```json
{
  "jsonrpc": "2.0",
  "id": 53,
  "method": "_ah/workspace/diff",
  "params": {
    "sessionId": "sess-01HV…",
    "files": ["src/auth.rs"],
    "context": 3,
    "format": "unified"
  }
}
```

Response matches the REST diff payload (per-file diffs, line counts, etc.). Large diffs may be truncated as documented in the REST spec; clients can request the full diff via the REST endpoint referenced in the payload.

### `_ah/session/new`

Harbor-specific analogue of ACP `session/new` that lets the client describe multiple model/agent pairs and spawn several sessions in one call.

```json
{
  "jsonrpc": "2.0",
  "id": 9,
  "method": "_ah/session/new",
  "params": {
    "projectId": "webapp",
    "prompt": "Refactor logging and add unit tests",
    "repo": {
      "mode": "git",
      "url": "git@github.com:acme/webapp.git",
      "branch": "feature/logging"
    },
    "workspace": {
      "snapshotPreference": ["zfs", "btrfs", "agentharborfs", "git"],
      "workingCopy": "cow-overlay"
    },
    "agents": [
      {
        "model": {
          "id": "claude-3-5-sonnet-20241022",
          "provider": "anthropic",
          "settings": { "maxTokens": 8000 }
        },
        "count": 2,
        "delivery": { "mode": "pr", "targetBranch": "main" },
        "agentStartOptions": {
          "configPath": "/etc/ah/claude.toml",
          "sandboxFlags": ["network=isolated"]
        }
      },
      {
        "model": {
          "id": "openhands",
          "provider": "openhands",
          "settings": { "temperature": 0.1 }
        },
        "count": 1
      }
    ],
    "labels": { "priority": "p1" }
  }
}
```

- Each entry in `agents[]` describes a model + provider-specific settings plus optional Harbor start options.
- `count` spawns multiple identical sessions for that configuration (Harbor assigns separate session IDs). If omitted, defaults to 1.
- `agentStartOptions` let the client pass through the same flags it would normally provide to `ah agent start` (config path, sandbox profile, working copy overrides, etc.).

Response (may include a Harbor-only workspace hint under `_meta._ah`):

```json
{
  "jsonrpc": "2.0",
  "id": 9,
  "result": {
    "sessions": [
      {
        "sessionId": "sess-claude-01HV…",
        "model": { "id": "claude-3-5-sonnet-20241022" },
        "agentConfig": { "delivery": { "mode": "pr" } },
        "_meta": { "_ah": { "workspaceDir": "/var/lib/agent-harbor/workspaces/sess-claude-01HV…" } }
      },
      {
        "sessionId": "sess-claude-01HW…",
        "model": { "id": "claude-3-5-sonnet-20241022" },
        "agentConfig": { "delivery": { "mode": "pr" } },
        "_meta": { "_ah": { "workspaceDir": "/var/lib/agent-harbor/workspaces/sess-claude-01HW…" } }
      },
      {
        "sessionId": "sess-openhands-01HX…",
        "model": { "id": "openhands" },
        "_meta": {
          "_ah": { "workspaceDir": "/var/lib/agent-harbor/workspaces/sess-openhands-01HX…" }
        }
      }
    ]
  }
}
```

`_meta._ah.workspaceDir` is a best-effort hint for co-located tools; it may be omitted when policy forbids exposing mount paths or when the workspace path is unavailable. Clients should not assume the path is accessible over their filesystem unless they run on the same host.

For compatibility, the client can still call the standard ACP `session/new` if it only needs a single session; `_ah/session/new` is optional and gated by the `agentHarborSnapshots` capability block (a client that doesn’t know about it won’t call it). Harbor mirrors the underlying behavior to REST (`POST /api/v1/tasks`), so the IDE sees the same lifecycle as other Agent Harbor entry points.

☐ Proposed (pending the operator's review): the `ah acp` bridge to a server hands on no sandbox settings. A `session/new` whose `_meta.sandbox` sets anything beside `profile` (`blacklist-paths`, `overlay-paths`, `mode`, `allow-network`, …) is refused with an error that names each setting, and nothing is started; `profile` follows [REST-Service/API.md](REST-Service/API.md), `sandbox`.

### `_ah/snapshot_create`

Create a manual snapshot of the current workspace.

```json
{
  "jsonrpc": "2.0",
  "id": 10,
  "method": "harbor/snapshot_create",
  "params": {
    "sessionId": "sess-01HV…",
    "label": "before-upgrade",
    "anchor": {
      "executionId": "exec-01HV…"
    }
  }
}
```

Response: `{ "snapshot": { … } }`. Harbor flushes recorder buffers, invokes `snapshot_now()` on the active provider, and returns the metadata.

### `_ah/snapshot_list`

Read-only listing with pagination/filtering (`branchable`, `provider`, `createdAfter`, etc.).

### `_ah/branch_create`

Create a writable workspace or a new Harbor session from an existing snapshot or timeline moment.

```json
{
  "jsonrpc": "2.0",
  "id": 11,
  "method": "harbor/branch_create",
  "params": {
    "sessionId": "sess-01HV…",
    "from": {
      "snapshotId": "snap-01HV…" // OR { "timelineTs": 321.0 }
    },
    "branch": {
      "name": "fix-logging",
      "prompt": "Retry with better logging",
      "agents": [
        {
          "type": "claude-code",
          "version": "latest",
          "count": 2,
          "settings": { "maxTokens": 6000 }
        }
      ],
      "delivery": {
        "mode": "pr",
        "targetBranch": "main"
      },
      "agentStartOptions": {
        "configPath": "/etc/ah/claude.toml",
        "workingCopy": "cow-overlay",
        "sandboxFlags": ["network=isolated"]
      }
    },
    "prompt": "Continue from snapshot but disable flaky test suite."
  }
}
```

Behavior:

- Harbor clones/mounts the snapshot (`branch_from_snapshot()`), writes the provided prompt/task metadata, and launches a **new session** via `ah agent start` with the supplied agent list/settings. This maps Harbor’s “multi-agent per prompt” model to ACP by creating multiple ACP sessions (one per agent configuration) and returning their IDs.
- Response includes `branch` metadata **and** an array of `newSessions` so the client can attach to each ACP session independently.
- If a client wants to re-use the existing session instead of creating a sibling, it sets `branch.sessionReuse = true`; Harbor then swaps the current session workspace to the new branch and emits `harbor/snapshot_created` + `harbor/branch_updated` notifications (see below).

### `harbor/branch_list`, `harbor/branch_delete`

Enumerate / remove branches. Deletion is rejected if the branch is running, has dependent sessions, or the cleanup token cannot be honored.

### `harbor/session_seek` (optional)

Mount a read-only filesystem view for exploration:

```json
{
  "jsonrpc": "2.0",
  "id": 12,
  "method": "harbor/session_seek",
  "params": {
    "sessionId": "sess-01HV…",
    "snapshotId": "snap-01HV…",
    "mountReadonly": true
  }
}
```

Response: `{"mountPath": "/tmp/ah-snap-…", "executionId": "exec-01HV…", "timelineTs": 456.7 }`.

---

### `_ah/tool_pipeline_list`

Returns the pipelines (and steps) detected for a specific execution.

```json
{
  "jsonrpc": "2.0",
  "id": 40,
  "method": "_ah/tool_pipeline_list",
  "params": {
    "sessionId": "sess-01HV…",
    "executionId": "exec-01HV…"
  }
}
```

Response:

```json
{
  "jsonrpc": "2.0",
  "id": 40,
  "result": {
    "pipelines": [
      {
        "pipelineId": "pipe-01HV…",
        "startedAt": "2025-02-01T12:35:00Z",
        "endedAt": "2025-02-01T12:35:05Z",
        "bytes": { "stdout": 8192, "stderr": 0 },
        "steps": [
          {
            "stepId": "pipe-01HV…:1",
            "command": "npm run build",
            "stdoutBytes": 4096,
            "stderrBytes": 0
          },
          {
            "stepId": "pipe-01HV…:2",
            "command": "grep ERROR",
            "stdoutBytes": 4096,
            "stderrBytes": 0
          }
        ]
      }
    ]
  }
}
```

### `_ah/tool_pipeline_stream`

Streams stdout/stderr for a specific pipeline step. Works like the REST streaming endpoint but returns a stream handle.

```json
{
  "jsonrpc": "2.0",
  "id": 41,
  "method": "_ah/tool_pipeline_stream",
  "params": {
    "sessionId": "sess-01HV…",
    "executionId": "exec-01HV…",
    "pipelineId": "pipe-01HV…",
    "stepId": "pipe-01HV…:2",
    "stream": "stdout",
    "follow": true
  }
}
```

Response:

```json
{
  "jsonrpc": "2.0",
  "id": 41,
  "result": {
    "streamId": "stream-01HV…"
  }
}
```

The client consumes the `streamId` using ACP’s streaming transport (SSE/WebSocket). Payloads are base64-encoded byte chunks with timestamps and step metadata so IDEs can render the same modal pipeline explorer that SessionViewer exposes.

---

## Notifications (Harbor → Client)

These ride on the regular `session/update` SSE/WebSocket stream with `update.type = "custom"` and `customType = "harbor/*"`:

| Notification                   | Payload                                                                        | Purpose                                                                                                                                  |
| ------------------------------ | ------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `harbor/snapshot_created`      | `{ "sessionId", "snapshot": {…}, "reason": "auto \| manual \| branch_point" }` | Fired whenever Harbor captures a snapshot (auto or manual). Enables IDE indicators for branch points.                                    |
| `harbor/branch_created`        | `{ "branch": {…}, "newSessions": ["sess-…", …] }`                              | Notifies UI that a branch + new sessions exist.                                                                                          |
| `harbor/branch_updated`        | `{ "branch": {…} }`                                                            | Status changes (running, paused, merged).                                                                                                |
| `harbor/branch_deleted`        | `{ "branchId" }`                                                               | Cleanup confirmation.                                                                                                                    |
| `harbor/timeline_checkpoint`   | `{ "sessionId", "executionId", "byteOffset", "label", "kind" }`                | Mirrors recorder `REC_SNAPSHOT` / `REC_MARK` events so clients can draw timeline handles even before a full FS snapshot is materialized. |
| `harbor/pipeline_detected`     | `{ "sessionId", "executionId", "pipelineId", "steps": ["pipe-…:1", …] }`       | Notifies clients that a new pipeline (and its steps) has been recorded so they can populate UI menus immediately.                        |
| `harbor/pipeline_step_updated` | `{ "sessionId", "executionId", "pipelineId", "step": {…} }`                    | Sends incremental updates (bytes, status, timestamps) for a step so IDEs can update progress bars and completion state.                  |

Clients use these notifications to render moment timelines, time-travel scrubbers, and branch trees without polling. Navigating to a moment shows the agent's screen as it was at that moment, ready to fork from there ([`ah-agent-record.md` §6.0.1](ah-agent-record.md#601-navigating-to-a-moment)).

### Harness Notifications (Coding/Delegating/Manager Harnesses)

These notifications are emitted by the TypeScript harness types when they operate as ACP servers:

| Notification                             | Payload                                                                          | Purpose                                                                         |
| ---------------------------------------- | -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| `harbor/sub_agent_spawned`               | `{ "subAgentId", "parentSessionId", "task", "agentType" }`                       | A delegating harness spawned a new sub-agent session.                           |
| `harbor/sub_agent_progress`              | `{ "subAgentId", "status", "turnsCompleted", "lastMessage", "reportsReceived" }` | Periodic progress update from a running sub-agent.                              |
| `harbor/sub_agent_completed`             | `{ "subAgentId", "ok", "result": {…}, "reports": {…}, "durationMs" }`            | Sub-agent finished. Includes the DoneResult and any collected reports.          |
| `harbor/sub_agent_failed`                | `{ "subAgentId", "error", "durationMs" }`                                        | Sub-agent failed with error.                                                    |
| `harbor/sub_agent_report_received`       | `{ "subAgentId", "reportName", "data": {…} }`                                    | A sub-agent called a custom report function defined by the parent.              |
| `harbor/delegation_started`              | `{ "description", "totalSubAgents" }`                                            | Delegating harness began a delegation phase.                                    |
| `harbor/delegation_step`                 | `{ "description", "activeSubAgents", "totalSubAgents" }`                         | Intermediate step in delegation (e.g., awaiting results, spawning more agents). |
| `harbor/delegation_completed`            | `{ "description", "totalSubAgents", "result": {…} }`                             | Delegation phase completed.                                                     |
| `harbor/orchestration_task_created`      | `{ "taskId", "prompt", "description" }`                                          | Manager harness created a new task via REST API.                                |
| `harbor/orchestration_session_created`   | `{ "targetSessionId", "role", "agentType", "description" }`                      | Manager harness created a new agent session.                                    |
| `harbor/orchestration_prompt_sent`       | `{ "targetSessionId", "promptLength", "description" }`                           | Manager harness sent a follow-up prompt to a session.                           |
| `harbor/orchestration_session_cancelled` | `{ "targetSessionId", "reason", "description" }`                                 | Manager harness cancelled a running session.                                    |
| `harbor/orchestration_snapshot_created`  | `{ "snapshotId", "label", "description" }`                                       | Manager harness created a filesystem snapshot.                                  |
| `harbor/orchestration_branch_created`    | `{ "branchId", "fromSnapshot", "targetSessionId", "description" }`               | Manager harness forked a session from a snapshot.                               |
| `harbor/orchestration_milestone_updated` | `{ "milestoneId", "status", "description" }`                                     | Manager harness updated a milestone in the status file.                         |
| `harbor/orchestration_review_requested`  | `{ "targetSessionId", "reviewType", "description" }`                             | Manager harness requested a code review for a session's work.                   |
| `harbor/orchestration_memory_updated`    | `{ "fileName", "description" }`                                                  | Manager harness wrote to agent memory files.                                    |
| `harbor/orchestration_specs_searched`    | `{ "query", "resultCount", "description" }`                                      | Manager harness queried the semantic index for relevant specs.                  |

These events are translated to typed `SessionEvent::SubAgent`, `SessionEvent::Delegation`, and `SessionEvent::Orchestration` variants by the ACP bridge, then flow through the standard SSE pipeline to the WebUI. The WebUI renders them as activity cards with distinct icons and colors.

<a id="manager-conversation-replies"></a>

### Manager conversation replies

_Approved 2026-12-11 by ZK (FM27 Manager conversations)._ The main conversation
([ACP.md → The Manager's conversations as ACP sessions](ACP.md#the-managers-conversations-as-acp-sessions))
advertises the available command `/reply`, whose `input` hint is the
conversation's title or id. A `session/prompt` to the main conversation that starts
with `/reply <conversation>` is an operator turn in that conversation. So is a
prompt that carries `_meta["agent.harbor"].conversationId`. The turn router
routes it ([Manager-Agent.md → The turn router](Manager-Agent.md#the-turn-router)),
and the reply streams in the conversation's child, not in the main conversation. A
`conversationId` of another tenant, or one that names no conversation, is
answered as an unknown session is (`resource_not_found`).

---

## Provider sessions (`_meta["agent.harbor"].cloud`)

The adapters of [ACP.md § Provider sessions as ACP agents](ACP.md#provider-sessions-as-acp-agents) take their per-session parameters from the standard methods' `_meta`, so a client that knows nothing of them can still create a session (every key has a default from the adapter's command line):

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "session/new",
  "params": {
    "cwd": "/home/me/src/demo",
    "mcpServers": [],
    "_meta": {
      "agent.harbor": {
        "cloud": {
          "account": "auto",
          "repos": ["https://github.com/example-org/demo-repo"],
          "revision": "main",
          "batchId": "batch-2026-12-10-a",
          "taskKey": "issue-42",
          "issue": "issues/42.org"
        }
      }
    }
  }
}
```

- `ah acp agent claude-web` reads `cloud` in `session/new` (`account`, `repos`, `revision`, `batchId`, `taskKey`, `issue`) and in `session/load` (`account`), as [Claude-Code-Web.md § Session parameters](3rd-Party-Agents/Claude-Code-Web.md#session-parameters) specifies.
- `ah acp agent chat` reads `chat` in `session/new` (`conversationId`, `thinkingLevel`, `incognito`), as [Claude-Code-Web.md § Design: WebUI chat providers as ACP agents (CLD-M14)](3rd-Party-Agents/Claude-Code-Web.md#design-webui-chat-providers-as-acp-agents-cld-m14) specifies.
- The adapter answers `initialize` with `agentCapabilities._meta["agent.harbor"].providerSession = {"version": 1, "provider": "<name>"}`.
- State and usage-limit changes are `session_info_update`s whose `_meta["agent.harbor"].cloud` (or `.chat`) carries them, and a turn's `PromptResponse._meta` carries the state it ended in.
- `_ah/cloud/archive` (`{"sessionId"}`) archives a Claude Code web session.

---

## Multi-Agent Launch Semantics

Harbor can run multiple agents from the same prompt (e.g., two Claude Code workers plus one OpenHands). ACP already supports multiple concurrent sessions, so we map each Harbor agent instance to its **own** ACP session:

1. Client calls `harbor/branch_create` (or `POST /tasks` via the REST mirror) with `agents = […]`.
2. Harbor launches N agent processes (one per entry) and returns `newSessions: ["sess-A", "sess-B", …]`.
3. The IDE opens ACP connections for each session. Each session streams its own `session/update`, timeline, logs, etc.

This approach keeps each ACP session aligned with the protocol’s expectations (one agent per session) while still allowing Harbor to coordinate multiple agents behind the scenes. Clients that want to aggregate view state can group the returned session IDs in their UI.

---

## Policy & Security Hooks

- Every method enforces Harbor RBAC (e.g., only `operator` roles can create branches). Violations return Problem+JSON with `type = …/errors/forbidden`.
- Requests accept an optional `projectId` hint to support scoped views (mirrors REST). The organization is never a request hint: `session/new` and `session/list` act in the authenticated identity's organization (the JWT `org_id` claim), a client-supplied `tenantId` is ignored, and a multi-tenant deployment refuses a connection that authenticated no organization. In a hosted deployment `session/new` places the session on one of that organization's executors, exactly like `POST /api/v1/sessions` ([Hosted-Tenant-Isolation.md §ACP tenant binding](Hosted-Tenant-Isolation.md#acp-tenant-binding)).
- Every method that names a session (`session/load`, `session/prompt`, `session/cancel` as a request or a notification, `session/pause`, `session/resume`, `_ah/terminal/write`, `_ah/terminal/follow`, `_ah/terminal/detach`) is bound to the authenticated caller before it reads, subscribes to, writes or controls anything. In a multi-tenant deployment the caller is resolved as the REST tenant middleware resolves a Bearer request (live organization membership re-verified on every method in a hosted deployment), and the session must pass the ownership rule of the REST session routes: the caller's organization, and for a team-owned session the caller's selected team. A session of another organization or of a team the caller has not selected gets exactly the answer a session that does not exist gets (`resource_not_found`), so the answer says nothing about whether the id exists. A caller no longer a member of its token's organization is refused. A `_ah/*` method this document specifies that takes a session, branch, snapshot or workspace identifier must apply the same binding before it is implemented ([Hosted-Tenant-Isolation.md §ACP tenant binding](Hosted-Tenant-Isolation.md#acp-tenant-binding)).
- `harbor/snapshot_create` supports a `locked: true` flag for compliance use-cases where a snapshot must be immutable (Harbor then refuses branch/delete until the flag is cleared through a separate workflow).

---

## Future Extensions

- `harbor/snapshot_diff` for server-side diff rendering of two snapshots/branches.
- `harbor/branch_rebase` to reapply a branch on top of a newer snapshot (uses `FsSnapshotProvider` cleanup tokens).
- `harbor/agent_followers` to stream recorder metadata for all tool executions without starting playback immediately (useful for IDE dashboards).

These would follow the same namespacing and capability advertisement pattern established above.
