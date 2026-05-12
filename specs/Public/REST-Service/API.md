## Agent Harbor REST Service — Purpose and Specification

### Purpose

- **Central orchestration**: Provide a network API to create and manage isolated agent coding sessions on demand, aligned with the filesystem snapshot model described in [FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md).
- **On‑prem/private cloud ready**: Designed for enterprises running self‑managed clusters or single hosts.
- **UI consumers**: Back the WebUI and TUI dashboards; enable custom internal portals and automations.
- **Uniform abstraction**: Normalize differences between agents (Claude Code, OpenHands, Copilot, etc.), runtimes (devcontainer/local), and snapshot providers (ZFS/Btrfs/Overlay/copy).

### Non‑Goals

- Replace VCS or CI systems.
- Store long‑term artifacts or act as a package registry.
- Provide full IDE functionality; instead, expose launch hooks and connection info.

### Architecture Overview

- **API Server (stateless)**: Exposes REST + SSE/WebSocket endpoints to localhost only by default. Optionally persists state in a database. Also known as the server (same code path as `ah server`).
- **WebUI Integration**: When launched via `ah webui`, the SSR server acts as a proxy for all `/api/v1/*` requests, forwarding them to the server. This enables the SSR server to implement user access policies and security controls. The daemon runs either as an in-process component (local mode) or as a subprocess/sidecar.
- **Executors**: One or many worker processes/hosts that provision workspaces and run agents.
- **Workspace provisioning**: Uses ZFS/Btrfs snapshots when available; falls back to OverlayFS or copy; can orchestrate devcontainers.
- **Transport**: JSON over HTTPS; events over SSE (preferred) and WebSocket (optional).
- **Identity & Access**: API Keys, OIDC/JWT, optional mTLS; project‑scoped RBAC.
- **Observability**: Structured logs, metrics, traces; per‑session logs streaming.

### Core Concepts

- **Task**: A user-entered prompt/request to perform some coding work.
- **Session**: The running instance of one or more agent-software instances working on a particular task; owns a per‑session workspace and has its own lifecycle and logs.
- **Workspace**: Isolated filesystem mount realized by snapshot provider or copy, optionally inside a devcontainer.
- **Runtime**: The execution environment for the agent (devcontainer/local), plus resource limits.
- **Agent**: The tool performing the coding task (e.g., Claude Code, OpenHands), with configuration for version, count, and settings.

### Lifecycle States

`queued → provisioning → running → pausing → paused → resuming → stopping → stopped → completed | failed | cancelled`

### Security and Tenancy

- **AuthN**: API Keys, OIDC (Auth0/Keycloak), or JWT bearer tokens.
- **AuthZ (RBAC)**: Roles `admin`, `operator`, `viewer`; resources scoped by `tenantId` and optional `projectId`.
- **Network policy**: Egress restrictions and allowlists per session.
- **Secrets**: Per‑tenant secret stores mounted as env vars/files, never logged.

### API Conventions

- **Base URL**: `/api/v1`
- **Content type**: `application/json; charset=utf-8`
- **Idempotency**: Supported via `Idempotency-Key` header on POSTs.
- **Pagination**: `page`, `perPage` query params; responses include `nextPage` and `total`.
- **Filtering**: Standard filters via query params (e.g., `status`, `agent`, `projectId`).
- **Errors**: Problem+JSON style:

```json
{
  "type": "https://docs.example.com/errors/validation",
  "title": "Invalid request",
  "status": 400,
  "detail": "repo.url must be provided when repo.mode=git",
  "errors": { "repo.url": ["is required"] }
}
```

### Data Model (high‑level)

- **Session**
  - `id` (string, ULID/UUID)
  - `tenantId`, `projectId` (optional)
  - `task`: prompt, attachments, labels
  - `agents`: array of agent configurations (type, version, count, settings)
  - `runtime`: type, devcontainer config reference, resource limits
  - `workspace`: snapshot provider, mount path, host, devcontainer details
  - `vcs`: repo info and delivery policy (PR/branch/patch)
  - `status`, `startedAt`, `endedAt`
  - `links`: SSE stream, logs, IDE/TUI launch helpers

### Endpoints

#### Platform Capabilities

- `GET /api/v1/platform/capabilities`

Returns the deployment's runtime configuration so clients can show or hide features at startup. Always returns `200 OK`.

Response:

```json
{
  "mode": "local",
  "auth": false,
  "billing": false,
  "teams": false,
  "managedExecutors": false
}
```

Field semantics:

- `mode`: one of `"local"` (single user, no platform features), `"self_hosted"` (single-user platform features enabled, e.g., billing dashboards for the operator), or `"hosted"` (multi-tenant platform with full teams/billing).
- `auth`: `true` if the server enforces authentication.
- `billing`: `true` if billing-related endpoints (`/api/v1/billing/*`, customer portal, etc.) are wired and a billing portal URL is configured.
- `teams`: `true` if multi-tenant org/team management is enabled.
- `managedExecutors`: `true` if the server offers managed remote executors that clients can provision.

WebUI clients call this on startup to gate platform-only UI (executor provisioning, org settings, billing pages) so a local-mode server doesn't show dead controls.

#### Create Task / Session

- `POST /api/v1/tasks`

Request (multi-modal prompt, ACP-compatible):

```json
{
  "tenantId": "acme",
  "projectId": "storefront",
  "prompt": [
    { "type": "text", "text": "Fix flaky checkout tests and show failing output." },
    { "type": "image", "uri": "https://assets.acme.dev/checkout-screenshot.png" }
  ],
  "repo": {
    "mode": "git",
    "url": "git@github.com:acme/storefront.git",
    "branch": "feature/agent-task",
    "commit": null
  },
  "runtime": {
    "type": "devcontainer",
    "devcontainerPath": ".devcontainer/devcontainer.json",
    "resources": { "cpu": 4, "memoryMiB": 8192 }
  },
  "workspace": {
    "snapshotPreference": ["zfs", "btrfs", "overlay", "copy"],
    "executionHostId": "executor-a"
  },
  "agents": [
    {
      "agent": { "software": "claude", "version": "latest" },
      "model": "sonnet",
      "count": 1,
      "settings": { "maxTokens": 8000 }
    }
  ],
  "sandbox": {
    "mode": "static",
    "allow-network": true,
    "containers": false,
    "blacklist-paths": ["~/.ssh", "~/.gnupg"],
    "limits": {
      "pids-max": 2048,
      "memory-max": "4G"
    }
  },
  "output": {
    "format": "text",
    "flavor": "native",
    "nonInteractive": false
  },
  "delivery": {
    "mode": "pr",
    "targetBranch": "main"
  },
  "fleet": {
    "mode": "multi-os",
    "shape": {
      "linux": { "min": 1, "max": 2 },
      "macos": { "min": 1, "max": 1 },
      "windows": { "min": 0, "max": 1 }
    },
    "requiredHosts": ["linux-build-01"],
    "optionalHosts": ["windows-11-01"],
    "leader": {
      "os": "linux",
      "host": "linux-build-01"
    }
  },
  "labels": { "priority": "p2" },
  "webhooks": [{ "event": "session.completed", "url": "https://hooks.acme.dev/agents" }]
}
```

Notes:

- `prompt` mirrors ACP `session/prompt` content blocks: `text`, `image` (by URI or base64), `audio`, and `resource` are allowed. A legacy string `prompt` is still accepted for backward compatibility and is treated as a single `{ "type": "text" }` block.

- `output` is a required field that configures agent output behavior:
  - `format`: Controls output serialization format and TUI style
    - `"text"` (default): Full animated TUI with live updates, progress bars, etc.
    - `"basic-text"`: Simple line-by-line text output without cursor movement or animations
    - `"json"`: Single JSON object emitted at completion
    - `"stream-json"`: Newline-delimited JSON events streamed in real-time
  - `flavor`: Controls output schema
    - `"native"` (default): Use the agent's native output format/schema
    - `"ah"`: Normalize output to Agent Harbor's unified schema
  - `nonInteractive`: Controls whether the agent exits after the first turn
    - `false` (default): Agent remains running for follow-up prompts
    - `true`: Agent Harbor exits when the agent turn ends (equivalent to `--print` mode in claude-code, `exec` in codex, etc.)

- `agents` (required): Array of agent configurations for task execution. Each agent entry includes:
  - `agent`: Agent software specification
    - `software`: Agent software type - `"claude"`, `"codex"`, `"copilot"`, `"gemini"`, `"opencode"`, `"qwen"`, `"cursor-cli"`, `"goose"`, `"acp"`, or cloud variants (`"cloud-codex"`, `"cloud-copilot"`, `"cloud-cursor"`, `"cloud-jules"`)
    - `version`: Version string (e.g., `"latest"`, `"1.0.0"`)
  - `model`: Model identifier string (e.g., `"sonnet"`, `"gpt-5"`, `"claude-3.5-sonnet"`)
  - `count`: Number of instances to spawn (default: 1)
  - `settings`: Agent-specific key-value settings
  - `displayName` (optional): Display name for UI purposes
  - `acpStdioLaunchCommand` (optional): Custom ACP agent command for `acp` agent type. This allows spawning custom ACP-compatible agents via stdio.
    - `binary`: Path to the executable (e.g., `"mock-agent"`)
    - `args`: Array of arguments (e.g., `["--scenario", "/path/to/scenario.yaml"]`)
    - Alternative: String form accepted (e.g., `"mock-agent --scenario /path/to/scenario.yaml"`)

  **Example with custom ACP agent:**

  ```json
  "agents": [
    {
      "agent": { "software": "acp", "version": "latest" },
      "model": "mock-agent",
      "count": 1,
      "acpStdioLaunchCommand": {
        "binary": "mock-agent",
        "args": ["--scenario", "/path/to/scenario.yaml"]
      }
    }
  ]
  ```

  This is equivalent to the CLI flag `--acp-agent-cmd "mock-agent --scenario /path/to/scenario.yaml"`.

- `llmProvider` (optional): Configures the LLM backend for agent execution. When specified, the REST server may automatically enable the LLM API Proxy for API style translation or statistics gathering:

  ```json
  "llmProvider": {
    "apiStyle": "openai",
    "baseUrl": "https://api.openai.com/v1",
    "apiKey": "sk-...",
    "model": "gpt-4"
  }
  ```

  - `apiStyle`: Provider's API format (`"openai"` or `"anthropic"`). Used to determine if translation is needed.
  - `baseUrl`: Base URL for the LLM provider API (e.g., `"https://api.openai.com/v1"` for OpenAI, `"https://api.anthropic.com"` for Anthropic)
  - `apiKey`: API key for authentication with the provider
  - `model` (optional): Model identifier to use (e.g., `"gpt-4"`, `"claude-3-opus-20240229"`)

  **Automatic Proxy Enablement:** When `llmProvider` is configured and the provider's `apiStyle` differs from the agent's native style, the LLM API Proxy is automatically enabled for format translation:
  - OpenCode, Codex, Goose: Native OpenAI format → proxy enabled if `apiStyle: "anthropic"`
  - Claude Code: Native Anthropic format → proxy enabled if `apiStyle: "openai"`

  **Agent Environment Configuration:** When `llmProvider` is specified, the server automatically configures each agent type with the appropriate environment variables:

  | Agent           | Environment Variables                                            |
  | --------------- | ---------------------------------------------------------------- |
  | **OpenCode**    | `OPENAI_BASE_URL` (with `/v1` suffix), `OPENAI_API_KEY`          |
  | **Codex**       | `OPENAI_BASE_URL` (with `/v1` suffix), `CODEX_API_KEY`           |
  | **Claude Code** | `ANTHROPIC_BASE_URL` (without `/v1` suffix), `ANTHROPIC_API_KEY` |
  | **Goose**       | `OPENAI_HOST` (without `/v1` suffix), `OPENAI_API_KEY`           |

  The server normalizes the `baseUrl` appropriately for each agent:
  - For OpenAI-native agents (OpenCode, Codex): Ensures URL ends with `/v1`
  - For Anthropic-native agents (Claude Code): Uses URL without version suffix
  - For Goose: Uses host-only URL format as required by Goose's configuration

- `statistics` (optional): Configures token counting and request logging. When enabled, requires the LLM API Proxy:

  ```json
  "statistics": {
    "gatherTokenStats": true,
    "logLlmRequests": false
  }
  ```

  - `gatherTokenStats`: Enable token counting and cost estimation. Results are included in task completion events.
  - `logLlmRequests`: Enable full request/response logging for debugging. Generates large log volumes.

  **Note:** Both statistics features require the LLM API Proxy to intercept traffic, so enabling either will automatically spawn the proxy even if no API style translation is needed.

- `sandbox` (optional): Configures the security sandbox environment for agent execution. See [Local-Sandboxing-on-Linux](../Sandboxing/Local-Sandboxing-on-Linux.md) for full details.
  - `mode`: Sandbox operating mode
    - `"dynamic"` (default): Interactive path approval - first access to non-allowed paths prompts for approval
    - `"static"`: Read-only with blacklists, no interactive gating
  - `allow-network`: Enable internet egress via slirp4netns
    - `false` (default): Loopback-only networking
    - `true`: Outbound internet access enabled
  - `containers`: Allow rootless containers inside the sandbox
    - `false` (default): Containers disabled
    - `true`: Enables `/dev/fuse`, delegated cgroup subtree, and pre-allowed storage directories
  - `vm`: Allow VMs inside the sandbox
    - `false` (default): VMs disabled
    - `true`: Allows running VMs with QEMU user-mode networking
  - `allow-kvm`: Expose `/dev/kvm` for VM hardware acceleration (only effective when `vm` is enabled)
  - `debug`: Enable debugging/ptrace inside the sandbox
    - `true` (default): Debuggers can attach to sandbox processes
    - `false`: ptrace disabled
  - `rw-paths`: Array of paths to bind-mount read-write (e.g., `["/home/user/project"]`)
  - `overlay-paths`: Array of paths to mount as overlayfs for apparent writes without modifying host
  - `blacklist-paths`: Array of paths blocked/hidden from the sandbox (e.g., `["~/.ssh", "~/.gnupg"]`)
  - `tmpfs-size`: Size limit for isolated `/tmp` tmpfs mount (e.g., `"256m"`, `"1G"`)
  - `limits`: Resource limits via cgroups v2
    - `pids-max`: Maximum number of processes (default: 1024)
    - `memory-max`: Hard memory limit (default: `"2G"`)
    - `memory-high`: Memory high watermark for reclaim (default: `"1G"`)
    - `cpu-max`: CPU quota/period (e.g., `"80000 100000"` = 80% of one core)
    - `io-max`: I/O throttle settings

- `fleet` is an optional field that configures multi-OS fleet execution (see [Multi-OS Testing](../Multi-OS-Testing.md)):
  - `mode`: Fleet execution mode
    - `"single"` (default): Execute on a single executor
    - `"multi-os"`: Execute with a leader and one or more followers across multiple OSes
  - `shape`: OS requirements with min/max counts. The server selects available executors matching these constraints.
    - Each OS key (`linux`, `macos`, `windows`) can specify:
      - `min`: Minimum required executors (hard requirement, task fails if unmet)
      - `max`: Maximum executors to use (soft limit)
    - Example: `{ "linux": { "min": 1, "max": 2 }, "macos": { "min": 1 } }` requires at least 1 Linux and 1 macOS
  - `requiredHosts`: Specific hosts that MUST participate (hard requirement, task fails if unavailable)
  - `optionalHosts`: Specific hosts to include if available (soft requirement)
  - `leader`: Leader selection configuration
    - `os`: Preferred OS for leader (Linux recommended for CoW snapshot support)
    - `host`: Specific host to use as leader (takes precedence over `os`)
  - When both `requiredHosts` and `shape` are specified, the shape is filled with available hosts after required hosts are assigned
  - If the fleet requirements cannot be satisfied, the server returns `409 Conflict` with details on unmet requirements

- `taskExecutor` (optional): Configures the task execution engine:

  ```json
  "taskExecutor": {
    "engine": "agent-harbor",
    "nodejsInterpreter": "auto"
  }
  ```

  - `engine`: Execution mode
    - `"native"` (default for REST API): Execute directly — the server creates sessions and spawns agents immediately.
    - `"agent-harbor"`: Launch the TypeScript Loop Driver for orchestrated multi-phase execution. The loop driver manages the full session lifecycle: startup agent → strategy selection → implementation → review → supervisor approval. Sessions are created by the loop driver via the REST API, so `session_ids` in the response will be empty.
  - `nodejsInterpreter` (optional): Node.js interpreter for the loop driver
    - `"auto"` (default): Try Electron first, fall back to system `node`
    - `"electron"`: Use bundled Electron binary
    - Path string: Use specific Node.js binary

Response `201 Created`:

```json
{
  "task_id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "session_ids": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
  "status": "queued",
  "links": {
    "self": "/api/v1/sessions/01HVZ6K9T1...",
    "events": "/api/v1/sessions/01HVZ6K9T1.../events",
    "logs": "/api/v1/sessions/01HVZ6K9T1.../logs"
  }
}
```

Note: `task_id` is a stable identifier for the task as a whole. A single task may spawn multiple sessions (e.g., multi-agent or multi-OS). Use `task_id` to query task-level endpoints such as feedback, milestones, and progress.

Note: When multiple agent configurations are specified or when agent configurations have `count > 1`, multiple sessions are created and `session_ids` will contain multiple IDs.

When `fleet.mode: "multi-os"` is specified, the response includes fleet assignment:

```json
{
  "task_id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "session_ids": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
  "status": "queued",
  "fleet": {
    "leader": {
      "name": "linux-build-01",
      "os": "linux",
      "assignment": "required"
    },
    "followers": [
      { "name": "macos-arm64-01", "os": "macos", "assignment": "shape" },
      { "name": "windows-11-01", "os": "windows", "assignment": "optional" }
    ]
  },
  "links": {
    "self": "/api/v1/sessions/01HVZ6K9T1...",
    "events": "/api/v1/sessions/01HVZ6K9T1.../events",
    "logs": "/api/v1/sessions/01HVZ6K9T1.../logs"
  }
}
```

Fleet assignment types:

- `required`: Host was specified in `requiredHosts`
- `shape`: Host was assigned to satisfy `shape` requirements
- `optional`: Host was specified in `optionalHosts`

Response `409 Conflict` when fleet requirements cannot be satisfied:

```json
{
  "type": "https://docs.agent-harbor.com/errors/fleet-requirements-unmet",
  "title": "Fleet requirements cannot be satisfied",
  "status": 409,
  "detail": "Required minimum of 1 macOS host but none available",
  "requirements": {
    "unmet": [{ "os": "macos", "required": 1, "available": 0 }],
    "unavailableHosts": [
      { "name": "macos-arm64-01", "reason": "busy", "currentSession": "01HVZ..." }
    ],
    "availableHosts": [
      { "name": "linux-build-01", "os": "linux", "status": "available" },
      { "name": "linux-build-02", "os": "linux", "status": "available" }
    ]
  }
}
```

Notes:

- `repo.mode` may also be `upload` (use pre‑signed upload flow) or `none` (operate on previously provisioned workspace template).
- `runtime.type` may be `local` (no container) or `disabled` (explicitly allowed by policy).

##### Task Execution Workflow

The server implements a sophisticated task execution workflow designed for performance and incremental builds:

1. **Snapshot Cache Management**: The server maintains a global LRU cache of filesystem snapshots for each repository and recent commit. Snapshots are created after a full build and test cycle completes successfully.

2. **Workspace Provisioning Logic**:
   - When a task starts, the server first checks if a snapshot exists for the task's starting commit
   - If a snapshot exists, it's mounted as the workspace for the agent
   - If no snapshot exists, the server acquires a global mutex to prevent concurrent provisioning, checks out the starting commit, and runs `ah agent start` directly (which will create the initial snapshot)
   - Once the agent process starts, the mutex is released since the agent handles snapshot creation

3. **Configuration Policy**:
   - The server supports sandbox configuration per-request via the `sandbox` field, allowing clients to specify security isolation requirements
   - Server-level defaults can be configured via `--config <path>`, which is forwarded to both `ah agent start` and `ah agent record`
   - Request-level `sandbox` settings are merged with server defaults, with request settings taking precedence
   - Server administrators can enforce minimum security requirements through server configuration that cannot be weakened by client requests

4. **Agent Command Integration**:
   - Tasks are executed using `ah agent record --session-id <id> -- <agent_command>`
   - The agent command is constructed as `ah agent start --agent <type> --cwd <workspace_path> --from-snapshot <snapshot_id> --non-interactive --prompt <task_prompt>`
   - When a cached snapshot is available, `--from-snapshot <snapshot_id>` enables fast workspace restoration
   - Configuration parameters are forwarded: `--config <server_config>` is added to both the record and start commands
   - Process output is captured by the recorder and stored in the database

5. **Snapshot Cache Strategy**:
   - Cache is global across all repositories managed by the server
   - Each repository can have an optional lower quota than the global limit
   - LRU eviction ensures the cache stays within disk capacity limits
   - Snapshots are keyed by repository URL and commit hash

#### Get Task

- `GET /api/v1/tasks/{id}`

Returns full task details including loop driver metadata when available.

Response `200 OK`:

```json
{
  "id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "prompt": "Fix the login bug",
  "loop_type": "ONE_OFF",
  "loop_state": null,
  "iteration": 0,
  "status": "running",
  "workspace_path": "/home/user/project",
  "session_count": 2,
  "created_at": "2026-04-25T10:00:00Z",
  "updated_at": "2026-04-25T10:05:00Z",
  "links": {
    "self": "/api/v1/tasks/01HVZ6K9T1...",
    "sessions": "/api/v1/tasks/01HVZ6K9T1.../sessions",
    "events": "/api/v1/tasks/01HVZ6K9T1.../events"
  },
  "phase": "implementation",
  "executive_summary": "Working on milestone M2: implementing auth flow",
  "elapsed_ms": 300000
}
```

Optional fields (present only when available):

- `phase`: Current execution phase from the loop driver's `loop-state.json` file. Values: `startup`, `implementation`, `coordination`, `review`, `supervision`, `planning`, `completed`, `failed`, `paused`. Absent for one-off tasks or before the loop driver starts.
- `executive_summary`: Human-readable summary of task progress from the loop driver. Absent when not written by the loop driver.
- `elapsed_ms`: Milliseconds elapsed since `created_at`. Server-computed.

Response `404 Not Found` when the task does not exist.

#### Get Task Sessions (DAG)

- `GET /api/v1/tasks/{id}/sessions`

Returns the directed-acyclic graph of sessions that belong to a task — every Manager, Implementation, Coordinator, Reviewer, Supervisor, Research, and Planning session ever spawned for this task, with their parent edges and compaction continuations. Used by the WebUI's [Session Navigator dropdown](../WebUI-PRD.md#task-details-page) and the [Live Agents Row](../WebUI-PRD.md#active-agents-row--manager-popup).

Response `200 OK`:

```json
{
  "taskId": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "sessions": [
    {
      "id": "01HVZ6K9T1...",
      "role": "manager",
      "iteration": null,
      "status": "running",
      "startedAt": "2026-04-25T10:00:00Z",
      "endedAt": null,
      "parentSessionIds": [],
      "continuesFrom": null,
      "prompt": "Implement OAuth2 authentication"
    },
    {
      "id": "01HVZ6K9T2...",
      "role": "implementation",
      "iteration": 1,
      "status": "completed",
      "startedAt": "2026-04-25T10:05:00Z",
      "endedAt": "2026-04-25T10:45:00Z",
      "parentSessionIds": ["01HVZ6K9T1..."],
      "continuesFrom": null,
      "prompt": null
    }
  ],
  "total": 2
}
```

Field semantics:

- `role`: one of `manager`, `startup`, `implementation`, `coordinator`, `reviewer`, `supervisor`, `research`, `planning`, or `null` for sessions whose role is not assigned by the loop driver.
- `iteration`: loop iteration number this session belongs to (1-based). `null` for sessions created outside the iteration loop.
- `status`: `SessionStatus` enum — `queued`, `provisioning`, `running`, `pausing`, `paused`, `resuming`, `stopping`, `stopped`, `completed`, `failed`, `cancelled`.
- `parentSessionIds`: array of parent session ids in the DAG. Empty for roots; multiple entries for merge nodes (e.g., a supervisor merging implementation + parallel reviewers).
- `continuesFrom`: id of the session this one continues from after a context-window compaction. Distinct from `parentSessionIds` — continuations are the _same logical session_ in a fresh context window, not a fork.
- `prompt`: original launch prompt for this session if available. `null` for sessions whose prompt was derived from another session's output.

Response `404 Not Found` when the task does not exist.

#### List Sessions

- `GET /api/v1/sessions?status=running&projectId=storefront&page=1&perPage=20`

Response `200 OK` includes array of sessions and pagination metadata. Each session represents one agent-software/model pair working on a task.

**Session Object Structure:**

Each session object includes:

- `id`, `status`, `prompt`, `repo`, `runtime`, `agent`, `delivery`, `createdAt`, `updatedAt`
- `parentSessionIds`: (optional) Array of parent session IDs for DAG topology. Empty/absent for root sessions, single entry for branches, multiple entries for merge nodes (e.g., supervisor merging impl + reviews).
- `continuesFrom`: (optional) Session ID this session continues from due to context window compaction. Distinct from `parentSessionIds` — continuations are the same logical session, not a fork.
- `recent_events`: Array of the last 3 events for active sessions (for SSR pre-population)
  - Only included for active sessions (`running`, `queued`, `provisioning`, `paused`)
  - Empty array `[]` for completed/failed/cancelled sessions
  - Format matches SSE event structure (see Event Types below)

Example session with recent events:

```json
{
  "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "status": "running",
  "prompt": "Fix authentication bug",
  "repo": { ... },
  "runtime": { ... },
  "agent": { ... },
  "recent_events": [
    { "type": "thought", "thought": "Analyzing authentication flow", "ts": "2025-09-30T17:10:00Z" },
    { "type": "tool_use", "tool_name": "read_file", "tool_args": {"target_file": "src/auth.ts"}, "tool_execution_id": "tool_exec_01H...", "status": "started", "ts": "2025-09-30T17:10:02Z" },
    { "type": "tool_result", "tool_name": "read_file", "tool_output": "File read successfully", "tool_execution_id": "tool_exec_01H...", "status": "completed", "ts": "2025-09-30T17:10:05Z" },
    { "type": "file_edit", "file_path": "src/auth.ts", "lines_added": 5, "lines_removed": 2, "ts": "2025-09-30T17:10:10Z" }
  ],
  ...
}
```

**Purpose:** The `recent_events` field enables SSR to pre-populate active task cards with the last 3 events, ensuring cards never show "Waiting for agent activity" and maintain fixed height from initial page load.

#### Stream Session PTY

- `GET /api/v1/sessions/{id}/pty`

Streams PTY backlog followed by live terminal output for a session. Events are Server-Sent Events with `event: pty` and JSON payloads:

- `type: "terminal"`, `encoding: "base64"`, `data`: base64-encoded bytes, `timestamp` (ms)
- `type: "terminal_resize"`, `cols`, `rows`, `timestamp`

Auth: same as other session endpoints (API key/JWT/tenant scoped). Intended for follower terminals and dashboards that do not use ACP.

#### Get Session

- `GET /api/v1/sessions/{id}` → session details including current status, workspace summary, recent events, and change statistics.

  **Response includes change statistics for completed sessions:**

  ```json
  {
    "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "status": "completed",
    "prompt": "Fix authentication bug",
    "repo": { ... },
    "agent": { ... },
    "createdAt": "2025-01-01T11:00:00Z",
    "completedAt": "2025-01-01T12:15:00Z",
    "changes": {
      "files_changed": 3,
      "lines_added": 42,
      "lines_removed": 18
    },
    "recent_events": [ ... ]
  }
  ```

  **Purpose:** The `changes` field provides aggregated file change statistics for TUI completed/merged task cards to display VS Code-style summaries like "3 files changed (+42 -18)". Only included for completed sessions.

#### Stop / Cancel

- `POST /api/v1/sessions/{id}/stop` → graceful stop (agent asked to wrap up).
- `DELETE /api/v1/sessions/{id}` → force terminate and cleanup.

#### Pause / Resume

- `POST /api/v1/sessions/{id}/pause`
- `POST /api/v1/sessions/{id}/resume`

#### Update Session (reserved)

- `PUT /api/v1/sessions/{id}`

> **Status: Reserved.** A handler exists at `handlers/sessions.rs::update_session` but currently returns `501 Not Implemented`. The endpoint is registered to lock in the canonical path for future session-metadata updates (e.g., labels, delivery configuration); request/response schema is not yet stable. Callers should not depend on it.

#### Task-level Pause / Resume (reserved)

- `POST /api/v1/tasks/{id}/pause`
- `POST /api/v1/tasks/{id}/resume`

> **Status: Reserved (501).** Both endpoints are registered (`handlers/tasks.rs::pause_task`, `resume_task`) but always return `501 Not Implemented`. Task-level lifecycle is now driven by the loop driver via per-session pause/resume (`POST /api/v1/sessions/{id}/pause` / `resume`); a future revision may resurrect task-scoped control, in which case the request/response shapes will be:
>
> Request (pause):
>
> ```json
> { "reason": "user requested pause" }
> ```
>
> Request (resume):
>
> ```json
> { "message": "continue from current state" }
> ```
>
> Response (both, when implemented):
>
> ```json
> { "id": "01HVZ6K9T1...", "status": "paused", "message": null }
> ```

#### Send Prompt to Existing Session

- `POST /api/v1/sessions/{id}/prompt`

Request:

```json
{
  "prompt": [
    { "type": "text", "text": "rerun the failing checkout tests and paste the failure output" },
    { "type": "image", "uri": "https://assets.acme.dev/failure.png" }
  ]
}
```

Behavior:

- Appends the message to the session log stream and forwards it to the recorder/task controller as injected input so the running agent receives it immediately (mirrors `session/prompt` over ACP).
- If the session is paused, the server responds `409 Conflict` and does not enqueue the prompt.
- If the session is completed/failed/cancelled, the server responds `410 Gone`.
- Rate limited per tenant/project (same bucket as `session/prompt` over ACP); bodies are capped at 16 KiB to align with recorder guardrails.

Compatibility:

- Legacy `message` (string) requests remain supported and are coerced to `prompt: [{ "type": "text", "text": message }]`.

Responses:

- `202 Accepted` with echo payload:

```json
{
  "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "accepted": true,
  "ts": "2025-12-04T12:00:00Z"
}
```

- `4xx` Problem+JSON on validation/auth errors as per convention.

Notes:

- This endpoint is transport-parity with ACP `session/prompt`; IDE/TUI clients can use REST when ACP is unavailable.
- Binary payloads are not supported; attach files via existing workspace/upload or chat attachment APIs.

#### Logs and Events

- `GET /api/v1/sessions/{id}/logs?tail=1000` → historical logs.
- `GET /api/v1/sessions/{id}/events` (SSE) → live status, logs, and milestones.
- `GET /api/v1/sessions/{id}/events?type=thought,file_edit&page=1&perPage=50` → paginated historical events with filtering.
- `GET /api/v1/sessions/{id}/events?since=2025-01-01T12:00:00Z&until=2025-01-01T13:00:00Z` → events within time range.

Event payload (SSE `data:` line):

```json
{
  "type": "log",
  "level": "info",
  "message": "Running tests...",
  "tool_execution_id": "tool_exec_01H...",
  "ts": "2025-01-01T12:00:00Z"
}
```

Additional event types for agent activity:

```json
{
  "type": "thought",
  "thought": "Analyzing the codebase structure to understand the authentication flow",
  "reasoning": "Need to understand current auth implementation before making changes",
  "ts": "2025-01-01T12:00:00Z"
}
```

```json
{
  "type": "tool_use",
  "tool_name": "search_codebase",
  "tool_args": { "query": "authentication", "include_pattern": "*.ts" },
  "tool_execution_id": "tool_exec_01H...",
  "status": "started",
  "ts": "2025-01-01T12:00:05Z"
}
```

```json
{
  "type": "tool_result",
  "tool_name": "search_codebase",
  "tool_output": "Found 42 matches in 12 files",
  "tool_execution_id": "tool_exec_01H...",
  "status": "completed",
  "ts": "2025-01-01T12:00:08Z"
}
```

```json
{
  "type": "file_edit",
  "file_path": "src/auth.ts",
  "lines_added": 5,
  "lines_removed": 2,
  "description": "Enhanced error handling in authenticate function",
  "ts": "2025-01-01T12:05:00Z"
}
```

```json
{
  "type": "diff",
  "tool_execution_id": "tool_exec_01H...",
  "path": "/workspace/src/auth.ts",
  "oldText": "fn foo() {\n  println!(\"old\");\n}",
  "newText": "fn foo() {\n  println!(\"new\");\n}",
  "ts": "2025-01-01T12:05:01Z"
}
```

`diff` events are emitted automatically whenever the passthrough recorder detects a completed file write: Harbor takes a snapshot, computes the diff against the previous snapshot for the touched file, and streams the diff over SSE (and ACP). Clients can render these diffs immediately without re-fetching files. For very large files, Harbor may send truncated diffs along with a hint to fetch the full diff via `GET /api/v1/sessions/{id}/diff/{file}`.

**Workspace Lifecycle Events:**

```json
{
  "type": "workspace",
  "status": "provisioning",
  "workingCopyMode": "overlay",
  "provider": "agentfs",
  "ts": "2025-01-01T12:00:00Z"
}
```

```json
{
  "type": "workspace",
  "status": "ready",
  "mountPath": "/tmp/ah-workspace-01HVZ6K9T1...",
  "workingCopyMode": "overlay",
  "provider": "agentfs",
  "ts": "2025-01-01T12:00:05Z"
}
```

```json
{
  "type": "workspace",
  "status": "error",
  "workingCopyMode": "overlay",
  "provider": "agentfs",
  "error": "AgentFS daemon not running",
  "ts": "2025-01-01T12:00:05Z"
}
```

**Design Rationale for Async Workspace Provisioning:**

Workspace provisioning is performed asynchronously for several important reasons:

1. **Time-Consuming Operations**: Workspace provisioning can involve time-consuming operations such as:
   - Creating ZFS/Btrfs filesystem snapshots
   - Setting up OverlayFS mounts via AgentFS daemon
   - Cloning git worktrees
   - Provisioning devcontainers

2. **HTTP Timeout Constraints**: These operations may exceed typical HTTP infrastructure timeouts (e.g., load balancers, proxies, and client libraries often timeout after 30-60 seconds). Making the task creation endpoint wait for provisioning could cause spurious failures.

3. **Progressive Status Updates**: By emitting workspace lifecycle events via SSE, clients receive real-time visibility into provisioning progress and can display appropriate UI feedback.

**Client Integration Pattern:**

Clients that need to wait for workspace provisioning to complete should:

1. Subscribe to the session's SSE event stream (`GET /api/v1/sessions/{id}/events`)
2. Wait for a `workspace` event with `status: "ready"` before performing workspace-dependent operations
3. Handle `status: "error"` events gracefully with appropriate error messages

The `mountPath` field in the `ready` event provides the actual filesystem path where the isolated workspace is mounted, which may differ from the source repository path depending on the `workingCopyMode` used.

**Large diff truncation rules**

- A diff is considered “large” when either payload exceeds **64 KiB** or contains more than **2,000 lines**. This keeps SSE payloads efficient while still surfacing actionable information.
- When truncation is required, the SSE event uses the following structure:

```json
{
  "type": "diff",
  "tool_execution_id": "tool_exec_01H...",
  "path": "/workspace/src/bigfile.rs",
  "oldTextHead": "<first 200 lines>",
  "oldTextTail": "<last 50 lines>",
  "newTextHead": "<first 200 lines>",
  "newTextTail": "<last 50 lines>",
  "truncated": true,
  "fullDiffUrl": "/api/v1/sessions/01HV.../diff/src/bigfile.rs",
  "ts": "2025-01-01T12:05:01Z"
}
```

- `oldTextHead` / `newTextHead` contain the first 200 lines (clamped to the 64 KiB limit).
- `oldTextTail` / `newTextTail` contain the last 50 lines.
- `truncated: true` indicates the payload is partial.
- `fullDiffUrl` points to the REST endpoint where the complete diff can be retrieved (clients should honor auth headers when requesting it).
- When the diff fits under the thresholds, the traditional `oldText` / `newText` fields are used and `truncated` is omitted.

**Tool Execution ID (`tool_execution_id`)**: A unique identifier assigned to each tool execution, used to correlate `tool_use`, `tool_result`, and related `log` events when multiple tools are running concurrently. This field is optional for `log` events (set to `null` when the log is not associated with a specific tool execution).

**LLM Request Events** (when `--capture-all-llm-requests` is enabled):

```json
{
  "type": "llm_request",
  "model": "claude-opus-4-20250514",
  "messageCount": 12,
  "responseSummary": "I'll create the file as requested.",
  "hasToolCalls": true,
  "inputTokens": 1500,
  "outputTokens": 300,
  "isSessionTied": true,
  "timestamp": 1714300000000
}
```

- `isSessionTied`: `true` for requests that are part of the conversation flow (contain tool results, match the main system prompt). `false` for auxiliary requests (summarization, context compression, title generation) that don't produce session file entries.

**Sub-Agent Events** (when an agent uses the `Task` tool or similar sub-agent dispatch):

```json
{
  "type": "sub_agent",
  "subAgentId": "toolu_abc123",
  "parentSessionId": "sess-main-001",
  "innerEvent": {
    "type": "thought",
    "thought": "Sub-agent analyzing the code...",
    "ts": "2025-01-01T12:05:00Z"
  },
  "timestamp": 1714300000000
}
```

Sub-agent events recursively wrap inner `SessionEvent` objects. The `subAgentId` is the `tool_use_id` of the `Task` call that spawned the sub-agent. Multiple parallel sub-agents each have unique IDs.

Query parameters for events endpoint:

- `type`: Filter by event types (comma-separated: `thought,tool_use,file_edit,log,status,llm_request,sub_agent`)
- `level`: Filter by log level (`debug`, `info`, `warn`, `error`)
- `since`, `until`: Time range filtering (ISO 8601 timestamps)
- `page`, `perPage`: Pagination (default: 50, max: 200)
- `sort`: Sort order (`asc`, `desc`) (default: desc for newest first)

#### Session Recording Upstream (M10)

Lets a leader agent stream Agent Harbor Recording (AHR) frames to the server in batches as it records — see [AHR-Event-Fusion](../AHR-Event-Fusion.md) for the recording format. Used to persist `events.ahr` server-side so it survives leader restarts and can be reconstructed after network loss.

- `POST /api/v1/sessions/{id}/recording/append`

  Append a batch of length-prefixed AHR record frames to the session's `events.ahr` file.

  Request:

  ```json
  {
    "frames": "<base64-encoded bytes>",
    "lastEventSeq": 4287
  }
  ```

  - `frames`: a concatenation of length-prefixed AHR record frames in M10 format. Each frame is `u32 little-endian length || record bytes`. The server validates the length prefixes and rejects malformed buffers.
  - `lastEventSeq`: the highest event sequence number contained in this batch. Echoed back in the response so the leader can resume from the right point after disconnects.

  Response `200 OK`:

  ```json
  { "acknowledgedSeq": 4287 }
  ```

  Response `400 Bad Request` for malformed frames (truncated length prefix, mismatched record bytes). Response `501 Not Implemented` when the server has no AHR event writer configured for this deployment (e.g., a stateless gateway).

- `POST /api/v1/sessions/{id}/recording/finalize`

  Marks the end of the recording stream and writes an `events.finalized` sidecar so consumers know the file is complete. Idempotent.

  Request:

  ```json
  { "finalEventSeq": 4287 }
  ```

  Response `200 OK`:

  ```json
  { "finalizedAt": "2026-04-25T12:30:00Z" }
  ```

  The handler also flushes any registered AHR event writer for the session. Response `501 Not Implemented` if the server has no recordings directory configured.

#### Paginated Event History

Fast endpoint for the Task Details page — loads the most recent events first and supports lazy scroll-up loading.

- `GET /api/v1/sessions/{id}/events/history?limit=50&before=<timestamp_ms>`

Response `200 OK`:

```json
{
  "events": [
    { "type": "tool_use", "tool_name": "Write", "timestamp": 1714300050000, ... },
    { "type": "thought", "thought": "Analyzing...", "timestamp": 1714300045000, ... }
  ],
  "has_more": true,
  "oldest_timestamp": 1714300000000,
  "total_count": 195
}
```

Query parameters:

- `limit`: Maximum events to return (default: 50, max: 200)
- `before`: Only return events with timestamp < this value (cursor for pagination). Omit for the most recent events.

Events are returned in **reverse chronological order** (newest first). To load older events, use the `oldest_timestamp` from the response as the `before` value in the next request.

**Usage pattern for Task Details page:**

1. On page load: `GET /events/history?limit=50` → renders latest 50 events instantly
2. User scrolls up: `GET /events/history?limit=50&before=<oldest_timestamp>` → loads older events
3. For live updates: subscribe to SSE at `GET /events` (existing endpoint)

When the session is historic (server restarted), events are reconstructed from AHR recording files. The response is identical regardless of whether events come from in-memory state or AHR archives.

#### Conversation Export

Export a session's conversation as a human-readable document.

- `GET /api/v1/sessions/{id}/conversation?format=markdown`

Query parameters:

- `format`: Export format (default: `markdown`). Currently only `markdown` is supported.

Response:

```json
{
  "format": "markdown",
  "content": "# Session: Fix the login bug\n\n**Status:** completed\n...",
  "session_id": "01HVZ6K9T1..."
}
```

The markdown output includes:

- Session header with prompt, status, and timestamps
- User input sections (`## User`)
- Agent thinking sections (`## Agent (thinking)`)
- Tool usage sections (`## Tool: {name}`) with arguments
- Tool result sections with status and output
- File edit sections (`## File Edit: {path}`) with line counts
- Plan sections with entry status
- Error sections

#### Feedback

Endpoints for managing feedback requests between agents and human supervisors. Agents create feedback requests when they need human input (e.g., approval of a strategy, clarification on requirements). Supervisors respond via the REST API or WebUI.

- `POST /api/v1/tasks/{id}/feedback` → Create a feedback request.

  Request:

  ```json
  {
    "title": "Approve implementation strategy",
    "description": "I'd like to refactor the auth module using the strategy pattern. This will touch 5 files. Should I proceed?",
    "feedbackType": "approval",
    "context": {
      "milestone": "M3-implementation",
      "files": ["src/auth.ts", "src/auth-utils.ts"]
    },
    "options": ["approve", "reject", "revise"]
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
    "taskId": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
    "title": "Approve implementation strategy",
    "description": "I'd like to refactor the auth module using the strategy pattern. This will touch 5 files. Should I proceed?",
    "feedbackType": "approval",
    "status": "pending",
    "context": {
      "milestone": "M3-implementation",
      "files": ["src/auth.ts", "src/auth-utils.ts"]
    },
    "options": ["approve", "reject", "revise"],
    "createdAt": "2025-09-30T17:10:00Z"
  }
  ```

  Notes:
  - `feedbackType`: One of `"approval"`, `"question"`, `"review"`, `"clarification"`
  - `options`: Optional array of allowed response choices. When omitted, free-text responses are accepted.
  - `context`: Optional metadata for UI rendering (milestone, files, session, etc.)

- `GET /api/v1/tasks/{id}/feedback` → List feedback requests for a task.

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
        "title": "Approve implementation strategy",
        "feedbackType": "approval",
        "status": "pending",
        "createdAt": "2025-09-30T17:10:00Z"
      },
      {
        "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C2",
        "title": "Clarify error handling requirements",
        "feedbackType": "clarification",
        "status": "responded",
        "createdAt": "2025-09-30T17:05:00Z",
        "respondedAt": "2025-09-30T17:08:00Z"
      }
    ],
    "total": 2
  }
  ```

  Query parameters:
  - `status`: Filter by status (`pending`, `responded`, `withdrawn`)
  - `feedbackType`: Filter by type
  - `page`, `perPage`: Pagination

- `GET /api/v1/tasks/{id}/feedback/{fid}` → Get feedback request details.

  Response `200 OK`:

  ```json
  {
    "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
    "taskId": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
    "title": "Approve implementation strategy",
    "description": "I'd like to refactor the auth module using the strategy pattern. This will touch 5 files. Should I proceed?",
    "feedbackType": "approval",
    "status": "responded",
    "context": {
      "milestone": "M3-implementation",
      "files": ["src/auth.ts", "src/auth-utils.ts"]
    },
    "options": ["approve", "reject", "revise"],
    "response": {
      "choice": "approve",
      "comment": "Looks good, proceed with the refactor.",
      "respondedBy": "user@acme.dev",
      "respondedAt": "2025-09-30T17:15:00Z"
    },
    "createdAt": "2025-09-30T17:10:00Z"
  }
  ```

- `POST /api/v1/tasks/{id}/feedback/{fid}/respond` → Respond to a feedback request.

  Request:

  ```json
  {
    "choice": "approve",
    "comment": "Looks good, proceed with the refactor."
  }
  ```

  Response `200 OK`:

  ```json
  {
    "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
    "status": "responded",
    "response": {
      "choice": "approve",
      "comment": "Looks good, proceed with the refactor.",
      "respondedBy": "user@acme.dev",
      "respondedAt": "2025-09-30T17:15:00Z"
    }
  }
  ```

  Notes:
  - `choice`: Must be one of the `options` defined in the feedback request, or omitted for free-text responses.
  - Responding to an already-responded or withdrawn request returns `409 Conflict`.

- `DELETE /api/v1/tasks/{id}/feedback/{fid}` → Withdraw a feedback request.

  Response `200 OK`:

  ```json
  {
    "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
    "status": "withdrawn",
    "withdrawnAt": "2025-09-30T17:12:00Z"
  }
  ```

  Notes:
  - Only pending feedback requests can be withdrawn.
  - Withdrawing an already-responded request returns `409 Conflict`.

#### Milestone Progress

Endpoints for tracking task progress through milestones parsed from `.milestones.org` files.

- `GET /api/v1/tasks/{id}/milestones` → Get milestone progress for a task.

  Response `200 OK`:

  ```json
  {
    "taskId": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
    "files": [
      {
        "path": "specs/Public/Unified-E2E-Implementation.milestones.org",
        "lastModified": "2025-09-30T17:20:00Z"
      }
    ],
    "milestones": [
      {
        "id": "M1",
        "title": "Project setup and scaffolding",
        "status": "DONE",
        "deliverables": [
          { "title": "Initialize project structure", "status": "DONE" },
          { "title": "Configure CI pipeline", "status": "DONE" }
        ]
      },
      {
        "id": "M2",
        "title": "Core implementation",
        "status": "IN-PROGRESS",
        "deliverables": [
          { "title": "Implement auth module", "status": "DONE" },
          { "title": "Implement user management", "status": "TODO" },
          { "title": "Add integration tests", "status": "TODO" }
        ]
      },
      {
        "id": "M3",
        "title": "Testing and review",
        "status": "TODO",
        "deliverables": [
          { "title": "End-to-end tests", "status": "TODO" },
          { "title": "Code review", "status": "TODO" }
        ]
      }
    ],
    "summary": {
      "total": 3,
      "done": 1,
      "inProgress": 1,
      "todo": 1,
      "percentComplete": 33
    },
    "pendingFeedback": [
      {
        "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
        "title": "Approve implementation strategy",
        "milestone": "M2"
      }
    ]
  }
  ```

  Notes:
  - Milestone data is parsed from `.milestones.org` files in the task workspace.
  - `summary` provides aggregate counts across all milestones.
  - `pendingFeedback` lists feedback requests that are blocking milestone progress.

#### Task Diff

Returns the accumulated git diff for a task's workspace, comparing the working
tree against HEAD. This captures all files written by agents during task execution.

- `GET /api/v1/tasks/{id}/research-threads` - List research threads for a task.

  Returns all sessions associated with the task represented as research threads.
  Each session's prompt is used as the thread query, and session status is mapped
  to either `"active"` (running/queued/paused) or `"completed"` (completed/failed/cancelled/stopped).

  Response `200 OK`:

  ```json
  {
    "threads": [
      {
        "id": "sess-abc-123",
        "query": "Research the authentication flow in the codebase",
        "status": "active"
      },
      {
        "id": "sess-def-456",
        "query": "Investigate error handling patterns",
        "status": "completed"
      }
    ]
  }
  ```

#### Feature Catalog

- `GET /api/v1/tasks/{id}/features` - Get the feature catalog for a task.

  Returns features stored in `.ah/loop-state/feature-catalog.json` within the task's
  workspace. Each feature has an id, name, description, status, priority, complexity,
  and optional dependency list. If no feature catalog file exists, returns an empty list.

  Response `200 OK`:

  ```json
  {
    "features": [
      {
        "id": "feat-auth",
        "name": "Authentication",
        "description": "User authentication with OAuth2",
        "status": "in_progress",
        "priority": "P1",
        "complexity": "high",
        "depends_on": []
      },
      {
        "id": "feat-dashboard",
        "name": "Dashboard",
        "description": "Main dashboard view",
        "status": "proposed",
        "priority": "P2",
        "complexity": "medium",
        "depends_on": ["feat-auth"]
      }
    ],
    "total": 2,
    "by_status": {
      "proposed": 1,
      "approved": 0,
      "in_progress": 1,
      "completed": 0,
      "deferred": 0
    }
  }
  ```

  Notes:
  - Returns an empty `threads` array if the task has no sessions.
  - Currently returns ALL sessions for the task. Role-based filtering will be
    added when the loop driver tags sessions with role metadata.

- `GET /api/v1/tasks/{id}/diff` - Get accumulated workspace diff.

  Response `200 OK`:

  ```json
  {
    "taskId": "abc-123",
    "workspacePath": "/tmp/workspace",
    "diff": "diff --git a/src/greeting.py b/src/greeting.py\nnew file mode 100644\n...",
    "stat": " src/greeting.py | 5 +++++\n 1 file changed, 5 insertions(+)",
    "filesChanged": 4,
    "linesAdded": 20,
    "linesRemoved": 0,
    "untrackedFiles": []
  }
  ```

  Notes:
  - The workspace must be a git repository with at least one commit (HEAD).
  - Untracked files are included via `git add -N` (intent-to-add) so they appear in the diff.
  - `filesChanged`, `linesAdded`, and `linesRemoved` are parsed from `git diff --numstat`.

#### Task Context Files

Task-associated context files are files in (or near) a task's workspace that the user is encouraged to inspect or edit while the task is running — for example a curated backlog, a dispatcher prompt template, a learned-context cache, an audit checklist, or a user-instruction inbox. The full design rationale lives in [Long-Horizon Task Execution §Context Files API](../Long-Horizon-Task-Execution.md#context-files-api); this section is the REST contract.

The append endpoint backs the WebUI's [Manager-message popup](../WebUI-PRD.md#active-agents-row--manager-popup): the popup writes user follow-up to the task's `instructions` context file, which the Manager Agent reads on its next iteration.

The API is **deliberately generic and abstract**. The daemon lists files by short stable names without hardcoding what each name means. Interpretation of edits is the manager agent's job; the daemon never parses file contents.

- `GET /api/v1/tasks/{id}/context-files` → list registered + auto-discovered entries with filesystem metadata populated.

  Response `200 OK`:

  ```json
  {
    "files": [
      {
        "name": "backlog",
        "path": "/work/migration-campaign/.ah/backlog.md",
        "purpose": "Curated panel migration backlog",
        "editable": true,
        "appendOnly": false,
        "lastModified": "2026-04-25T10:00:00Z",
        "size": 12453,
        "etag": "\"abc123\"",
        "source": "registered"
      },
      {
        "name": "instructions",
        "path": "/work/migration-campaign/.ah/instructions.md",
        "purpose": "User-instruction inbox the manager agent reads each iteration",
        "editable": true,
        "appendOnly": true,
        "lastModified": "2026-04-25T11:30:00Z",
        "size": 4096,
        "etag": "\"def456\"",
        "source": "registered"
      }
    ]
  }
  ```

  Field semantics:
  - `name`: Kebab-case identifier, unique per task. Must match `^[a-z0-9][a-z0-9-]{0,62}$`.
  - `path`: Absolute filesystem path on the daemon host.
  - `purpose`: One-line human description; used by UIs to label the entry.
  - `editable`: `false` for files the loop driver owns exclusively (`PUT` returns `403`).
  - `appendOnly`: `true` for inboxes / append-only logs. `PUT` returns `403`; use the sibling `POST .../append` endpoint instead.
  - `etag`: Strong ETag derived from `path` + `mtime` + `size`. Used for `If-Match` on `PUT`.
  - `source`: `"registered"` (declared at task creation via `taskContextFiles` on the `CreateTaskRequest`) or `"auto-discovered"` (the daemon scans `<workspace>/.ah/` one level deep and synthesizes entries for any non-hidden regular file whose name normalizes into a valid `name`). Registered entries win on `name` collisions.

  Response `404 Not Found` when the task does not exist.

- `GET /api/v1/tasks/{id}/context-files/{name}` → return UTF-8 text content of a specific context file.

  Response `200 OK` with `Content-Type: text/plain; charset=utf-8`. Headers:
  - `ETag`: strong ETag for use with `If-Match` on subsequent `PUT`.
  - `Last-Modified`: HTTP date.

  Response `400 Bad Request` if `name` does not match `^[a-z0-9][a-z0-9-]{0,62}$`. The handler **never treats `name` as a path segment** — it looks up the absolute path through the registered/auto-discovered list, so a name can never escape the workspace.

  Response `404 Not Found` if the task does not exist or `name` is not in the listing.

- `PUT /api/v1/tasks/{id}/context-files/{name}` → replace the file's contents.

  Request body: raw UTF-8 text (`Content-Type: text/plain`). Optional request headers:
  - `If-Match: "<etag>"`: optimistic concurrency. Returns `412 Precondition Failed` on mismatch.
  - `If-Unmodified-Since: <http-date>`: alternative concurrency check. Returns `412` if the file has been modified since.

  Response `200 OK`:

  ```json
  {
    "name": "backlog",
    "size": 12881,
    "etag": "\"xyz789\""
  }
  ```

  Response headers include the fresh `ETag` and `Last-Modified`. Writes are atomic (temp+rename).

  Response `400 Bad Request` for invalid `name`. Response `403 Forbidden` if `editable: false` or `appendOnly: true` (use `POST .../append` for the latter). Response `404 Not Found` for unknown task or `name`.

- `POST /api/v1/tasks/{id}/context-files/{name}/append` → append to an append-only inbox (or any editable file).

  Request body:

  ```json
  { "text": "Pause the security reviewer; M2 acceptance criteria changed." }
  ```

  The daemon writes the bytes verbatim — callers are responsible for any leading/trailing newlines they want.

  Response `200 OK`:

  ```json
  {
    "name": "instructions",
    "size": 4192,
    "etag": "\"new789\"",
    "appendedBytes": 64
  }
  ```

  Behaviour notes:
  - The handler creates the file (and any missing parent directories) if it does not yet exist; the listing entry just declares the intended path.
  - No optimistic-concurrency check is performed on append — concurrent appends are serialized at the filesystem layer (`OpenOptions::append(true)`).
  - Response `403 Forbidden` when both `editable: false` and `appendOnly: false` (i.e., the file is loop-driver-owned).

  Response `400 Bad Request` for invalid `name`. Response `404 Not Found` for unknown task or `name`.

#### User Preferences

Per-user preferences stored server-side. In local (single-user) mode, preferences
are persisted to `~/.config/agent-harbor/preferences.json`. PUT requests use
merge semantics: only the fields present in the request body are updated.

- `GET /api/v1/user/preferences` - Get current user preferences.

  Response `200 OK`:

  ```json
  {
    "auto_show_inbox": true,
    "theme": "dark"
  }
  ```

  Notes:
  - Returns an empty object `{}` when no preferences have been saved yet.
  - Fields that have never been set are omitted from the response.

- `PUT /api/v1/user/preferences` - Update user preferences (merge).

  Request body (only include fields to update):

  ```json
  {
    "auto_show_inbox": false
  }
  ```

  Response `200 OK` (full merged preferences):

  ```json
  {
    "auto_show_inbox": false,
    "theme": "dark"
  }
  ```

  Notes:
  - Merge semantics: fields absent from the request body are left unchanged.
  - The preferences directory is created automatically if it does not exist.

#### Executor Fleet

Endpoints for querying registered executor hosts and fleet availability.

- `GET /api/v1/executors` → List registered executors.

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "name": "linux-build-01",
        "os": "linux",
        "arch": "x86_64",
        "status": "available",
        "capabilities": ["zfs", "docker", "devcontainer"],
        "currentSessions": 0,
        "maxSessions": 4,
        "lastHeartbeat": "2025-09-30T17:19:55Z"
      },
      {
        "name": "macos-arm64-01",
        "os": "macos",
        "arch": "aarch64",
        "status": "busy",
        "capabilities": ["apfs"],
        "currentSessions": 2,
        "maxSessions": 2,
        "lastHeartbeat": "2025-09-30T17:19:58Z"
      }
    ],
    "total": 2
  }
  ```

  Query parameters:
  - `os`: Filter by OS (`linux`, `macos`, `windows`)
  - `status`: Filter by status (`available`, `busy`, `offline`)

- `GET /api/v1/executors/summary` → Per-OS executor counts for dashboard display.

  Response `200 OK`:

  ```json
  {
    "linux": { "total": 3, "available": 2, "busy": 1, "offline": 0 },
    "macos": { "total": 2, "available": 0, "busy": 2, "offline": 0 },
    "windows": { "total": 1, "available": 1, "busy": 0, "offline": 0 }
  }
  ```

- `GET /api/v1/executors/fleet-availability` → Availability grouped by OS for fleet assignment planning.

  Response `200 OK`:

  ```json
  {
    "linux": {
      "available": 2,
      "hosts": [
        { "name": "linux-build-01", "status": "available" },
        { "name": "linux-build-02", "status": "available" }
      ]
    },
    "macos": {
      "available": 0,
      "hosts": [{ "name": "macos-arm64-01", "status": "busy", "currentSession": "01HVZ..." }]
    },
    "windows": {
      "available": 1,
      "hosts": [{ "name": "windows-11-01", "status": "available" }]
    }
  }
  ```

- `POST /api/v1/executors/fleet-availability/check` → Validate whether a fleet configuration can be satisfied.

  Request:

  ```json
  {
    "shape": {
      "linux": { "min": 1, "max": 2 },
      "macos": { "min": 1 }
    },
    "requiredHosts": ["linux-build-01"]
  }
  ```

  Response `200 OK` (satisfiable):

  ```json
  {
    "satisfiable": true,
    "assignment": {
      "linux": [
        { "name": "linux-build-01", "assignment": "required" },
        { "name": "linux-build-02", "assignment": "shape" }
      ],
      "macos": [{ "name": "macos-arm64-01", "assignment": "shape" }]
    }
  }
  ```

  Response `200 OK` (not satisfiable):

  ```json
  {
    "satisfiable": false,
    "unmet": [{ "os": "macos", "required": 1, "available": 0 }],
    "unavailableHosts": [
      { "name": "macos-arm64-01", "reason": "busy", "currentSession": "01HVZ..." }
    ]
  }
  ```

  Notes:
  - This endpoint does not reserve executors; it only checks availability.
  - Use this before `POST /api/v1/tasks` with `fleet.mode: "multi-os"` to pre-validate fleet requirements.

#### Manager Agent

Endpoints for querying the manager agent's online status and managing
communication channels (Slack, Discord, Email, Webhook) used for
notifications and task updates.

##### Manager Status

- `GET /api/v1/manager/status`

Response `200 OK`:

```json
{
  "online": true,
  "uptime": 3600,
  "version": "0.5.0"
}
```

##### List Channels

- `GET /api/v1/manager/channels`

Response `200 OK`:

```json
[
  {
    "id": "ch-01HVZ...",
    "type": "slack",
    "name": "Engineering Slack",
    "enabled": true,
    "config": {
      "webhook_url": "https://hooks.slack.com/services/...",
      "channel_name": "#dev-agents"
    },
    "lastUsed": "2026-04-22T10:30:00Z",
    "status": "connected"
  }
]
```

##### Create Channel

- `POST /api/v1/manager/channels`

Registers a new communication channel. The `config` object varies by `type`:

- **slack**: `webhook_url` (string, required), `bot_token` (string, optional), `channel_name` (string, required)
- **discord**: `webhook_url` (string, required), `server_id` (string, optional)
- **email**: `smtp_host` (string, required), `smtp_port` (string, required), `from_address` (string, required), `to_addresses` (string, required, comma-separated)
- **webhook**: `url` (string, required), `secret` (string, optional), `method` (string, optional, defaults to `"POST"`)

Request:

```json
{
  "type": "slack",
  "name": "Engineering Slack",
  "config": {
    "webhook_url": "https://hooks.slack.com/services/T00/B00/xxx",
    "bot_token": "xoxb-...",
    "channel_name": "#dev-agents"
  }
}
```

Response `201 Created`:

```json
{
  "id": "ch-01HVZ...",
  "type": "slack",
  "name": "Engineering Slack",
  "enabled": true,
  "config": {
    "webhook_url": "https://hooks.slack.com/services/T00/B00/xxx",
    "channel_name": "#dev-agents"
  },
  "status": "connected"
}
```

Note: Sensitive values (e.g., `bot_token`) are redacted in responses.

##### Get Channel

- `GET /api/v1/manager/channels/:id`

Response `200 OK`: Same shape as a single item in the list response.

##### Update Channel

- `PATCH /api/v1/manager/channels/:id`

Request (all fields optional):

```json
{
  "enabled": false,
  "config": {
    "channel_name": "#dev-alerts"
  }
}
```

Response `200 OK`: Updated channel object.

##### Delete Channel

- `DELETE /api/v1/manager/channels/:id`

Response `204 No Content`.

##### Test Channel

- `POST /api/v1/manager/channels/:id/test`

Sends a test message through the channel to verify connectivity.

Response `200 OK`:

```json
{
  "success": true,
  "message": "Test message delivered successfully"
}
```

On failure:

```json
{
  "success": false,
  "message": "Connection refused: invalid webhook URL"
}
```

#### Semantic Search

Endpoints for querying a workspace's semantic index (hybrid BM25 + vector search over project documentation stored in `.ah/semantic-index.db`).

- `POST /api/v1/semantic-search` - Query the workspace's semantic index.

  Request:

  ```json
  {
    "workspace_path": "/home/user/my-project",
    "query": "authentication flow",
    "doc_types": ["spec", "milestone"],
    "limit": 5
  }
  ```

  Response `200 OK`:

  ```json
  {
    "results": [
      {
        "document": {
          "id": "specs/Auth-Flow.md",
          "source_path": "specs/Auth-Flow.md",
          "doc_type": "spec",
          "title": "Authentication Flow",
          "last_modified": "2025-09-15T10:30:00Z",
          "tags": ["auth", "security"]
        },
        "score": 0.87,
        "snippet": "The authentication flow begins with...",
        "match_type": "hybrid"
      }
    ],
    "query": "authentication flow",
    "document_count": 42
  }
  ```

  Notes:
  - If the index does not exist at the workspace path, returns empty results (not an error).
  - `doc_types` is optional; valid values: `spec`, `milestone`, `code_doc`, `dependency_doc`, `memory`.
  - `limit` is optional (default: 10).

- `GET /api/v1/semantic-search/status?workspace_path=/home/user/my-project` - Check whether an index exists.

  Response `200 OK` (index exists):

  ```json
  {
    "exists": true,
    "document_count": 42,
    "db_path": "/home/user/my-project/.ah/semantic-index.db"
  }
  ```

  Response `200 OK` (no index):

  ```json
  {
    "exists": false,
    "document_count": null,
    "db_path": "/home/user/my-project/.ah/semantic-index.db"
  }
  ```

#### File Operations and Diffs

> **Status: Planned (unimplemented as of 2026-05).** None of the endpoints in this section currently have a handler in `ah-rest-server`. The Task Details page today obtains file change data via the simpler `GET /api/v1/tasks/{id}/diff` endpoint (see [Task Diff](#task-diff)) and the SSE event stream. The richer per-file browser and per-path diff endpoints described below remain as a design target; implementation will land alongside the broader workspace/file subsystem.

Endpoints for TaskDetails page file browsing and diff viewing:

- `GET /api/v1/sessions/{id}/files` → List all files modified during the session.

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "path": "src/auth.ts",
        "status": "modified",
        "lines_added": 5,
        "lines_removed": 2,
        "last_modified": "2025-01-01T12:05:00Z",
        "size_bytes": 2048,
        "change_type": "content"
      },
      {
        "path": "tests/auth.test.ts",
        "status": "added",
        "lines_added": 25,
        "lines_removed": 0,
        "last_modified": "2025-01-01T12:10:00Z",
        "size_bytes": 1024,
        "change_type": "content"
      }
    ],
    "total": 2
  }
  ```

  Query parameters:
  - `status`: Filter by file status (`added`, `modified`, `deleted`, `renamed`)
  - `path`: Filter by file path (supports wildcards)
  - `page`, `perPage`: Pagination

- `GET /api/v1/sessions/{id}/files/{filePath}` → Get detailed file information and metadata.

  Response `200 OK`:

  ```json
  {
    "path": "src/auth.ts",
    "status": "modified",
    "lines_added": 5,
    "lines_removed": 2,
    "last_modified": "2025-01-01T12:05:00Z",
    "size_bytes": 2048,
    "change_type": "content",
    "encoding": "utf-8",
    "mime_type": "text/plain",
    "history": [
      {
        "timestamp": "2025-01-01T12:05:00Z",
        "event_type": "file_edit",
        "description": "Updated authentication logic"
      }
    ]
  }
  ```

- `GET /api/v1/sessions/{id}/diff/{filePath}?context=3&full=false` → Get file diff with configurable context.

  Response `200 OK`:

  ```json
  {
    "path": "src/auth.ts",
    "status": "modified",
    "diff": "@@ -10,7 +10,12 @@ function authenticate(user) {\n-  return user.isActive;\n+  if (!user) {\n+    throw new Error('User required');\n+  }\n+\n+  if (!user.isActive) {\n+    throw new Error('User not active');\n+  }\n+\n+  return true;\n",
    "lines_added": 5,
    "lines_removed": 2,
    "context_lines": 3,
    "full_file": false,
    "file_content": null,
    "hunks": [
      {
        "old_start": 10,
        "old_lines": 7,
        "new_start": 10,
        "new_lines": 12,
        "content": "@@ -10,7 +10,12 @@ function authenticate(user) {\n-  return user.isActive;\n+  if (!user) {\n+    throw new Error('User required');\n+  }\n+\n+  if (!user.isActive) {\n+    throw new Error('User not active');\n+  }\n+\n+  return true;\n"
      }
    ]
  }
  ```

  Query parameters:
  - `context`: Number of context lines before/after changes (default: 3, max: 10)
  - `full`: Include full file content instead of just diff (default: false)
  - `format`: Diff format (`unified`, `split`, `html`) (default: unified)

- `GET /api/v1/sessions/{id}/diff?files=src/auth.ts,tests/auth.test.ts&format=html` → Get diffs for multiple files.

  Response `200 OK`:

  ```json
  {
    "files": [
      {
        "path": "src/auth.ts",
        "status": "modified",
        "diff": "@@ -10,7 +10,12 @@ ...",
        "lines_added": 5,
        "lines_removed": 2,
        "context_lines": 3,
        "full_file": false
      },
      {
        "path": "tests/auth.test.ts",
        "status": "added",
        "diff": "@@ -0,0 +1,25 @@ ...",
        "lines_added": 25,
        "lines_removed": 0,
        "context_lines": 3,
        "full_file": false
      }
    ],
    "total_lines_added": 30,
    "total_lines_removed": 2
  }
  ```

  Query parameters:
  - `files`: Comma-separated list of file paths to include (if not specified, returns all modified files)
  - `context`: Context lines for all files (default: 3)
  - `full`: Include full file content for all files (default: false)
  - `format`: Diff format (`unified`, `split`, `html`) (default: unified)

- `GET /api/v1/sessions/{id}/workspace/files?path=src&recursive=true` → Browse workspace file tree.

  Response `200 OK`:

  ```json
  {
    "path": "src",
    "type": "directory",
    "children": [
      {
        "path": "src/auth.ts",
        "type": "file",
        "size_bytes": 2048,
        "last_modified": "2025-01-01T12:05:00Z",
        "is_modified": true
      },
      {
        "path": "src/utils",
        "type": "directory",
        "children": [...]
      }
    ]
  }
  ```

  Query parameters:
  - `path`: Directory path to list (default: root)
  - `recursive`: Include subdirectories (default: false)
  - `modified_only`: Show only files modified during session (default: false)

#### Chat and Context Management

> **Status: Planned (unimplemented as of 2026-05).** No handlers exist in `ah-rest-server` for any endpoint in this section. The Task Details page currently sends follow-up messages via `POST /api/v1/sessions/{id}/prompt` (see [Send Prompt to Existing Session](#send-prompt-to-existing-session)) and reads conversation history from the SSE event stream (`GET /api/v1/sessions/{id}/events`). The chat/threads/attachments/suggestions surface described below is a future design target. Context-window usage today is surfaced through the SSE `turn_complete` events and aggregated client-side by the WebUI footer.

Endpoints for interactive chat interface with agents:

- `GET /api/v1/sessions/{id}/chat` → Get chat history for the session.

  Response `200 OK`:

  ```json
  {
    "messages": [
      {
        "id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "role": "user",
        "content": "Please fix the authentication logic in src/auth.ts",
        "timestamp": "2025-01-01T12:00:00Z",
        "attachments": []
      },
      {
        "id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
        "role": "assistant",
        "content": "I'll analyze the authentication code and fix the issues I find.",
        "timestamp": "2025-01-01T12:00:05Z",
        "attachments": [],
        "tool_calls": [
          {
            "id": "call_01HVZ6K9T1N8S6M3V3Q3F0X5B9",
            "type": "function",
            "function": {
              "name": "read_file",
              "arguments": {
                "target_file": "src/auth.ts"
              }
            }
          }
        ]
      }
    ],
    "total": 2
  }
  ```

  Query parameters:
  - `limit`: Maximum messages to return (default: 50, max: 200)
  - `before`: Return messages before this message ID
  - `after`: Return messages after this message ID

- `POST /api/v1/sessions/{id}/chat/messages` → Send a message to the agent.

  Request:

  ```json
  {
    "content": "Please review and fix the authentication logic",
    "attachments": [
      {
        "type": "file",
        "file_path": "src/auth.ts",
        "content": "function authenticate(user) { ... }"
      }
    ],
    "context_files": ["src/auth.ts", "tests/auth.test.ts"],
    "tools_enabled": ["read_file", "search_codebase", "run_terminal_cmd"],
    "model_override": "claude-3-5-sonnet-20241022"
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "role": "user",
    "content": "Please review and fix the authentication logic",
    "timestamp": "2025-01-01T12:00:00Z",
    "attachments": [...],
    "context_files": ["src/auth.ts", "tests/auth.test.ts"],
    "tools_enabled": ["read_file", "search_codebase", "run_terminal_cmd"],
    "model_override": "claude-3-5-sonnet-20241022"
  }
  ```

- `GET /api/v1/sessions/{id}/context` → Get current context window usage and configuration.

  Response `200 OK`:

  ```json
  {
    "context_window": {
      "total_tokens": 8192,
      "used_tokens": 3456,
      "remaining_tokens": 4736,
      "percentage_used": 42.2,
      "input_tokens": 2048,
      "output_tokens": 1408
    },
    "context_files": [
      {
        "path": "src/auth.ts",
        "tokens": 512,
        "last_modified": "2025-01-01T12:05:00Z"
      },
      {
        "path": "tests/auth.test.ts",
        "tokens": 256,
        "last_modified": "2025-01-01T12:10:00Z"
      }
    ],
    "enabled_tools": ["read_file", "search_codebase", "run_terminal_cmd"],
    "active_model": {
      "type": "claude-3-5-sonnet-20241022",
      "context_window": 8192,
      "input_pricing": 0.003,
      "output_pricing": 0.015
    }
  }
  ```

- `PUT /api/v1/sessions/{id}/context` → Update context configuration.

  Request:

  ```json
  {
    "add_files": ["src/utils.ts"],
    "remove_files": ["tests/old.test.ts"],
    "enable_tools": ["grep_search"],
    "disable_tools": ["run_terminal_cmd"],
    "model_override": "gpt-4"
  }
  ```

  Response `200 OK`:

  ```json
  {
    "context_window": { ... },
    "context_files": [ ... ],
    "enabled_tools": [ ... ],
    "active_model": { ... }
  }
  ```

- `GET /api/v1/sessions/{id}/models` → Get available models and their capabilities.

  Response `200 OK`:

  ```json
  {
    "models": [
      {
        "id": "claude-3-5-sonnet-20241022",
        "name": "Claude 3.5 Sonnet",
        "provider": "anthropic",
        "context_window": 8192,
        "input_pricing": 0.003,
        "output_pricing": 0.015,
        "capabilities": ["function_calling", "vision", "code_execution"],
        "status": "available"
      },
      {
        "id": "gpt-4",
        "name": "GPT-4",
        "provider": "openai",
        "context_window": 8192,
        "input_pricing": 0.03,
        "output_pricing": 0.06,
        "capabilities": ["function_calling", "vision"],
        "status": "available"
      }
    ]
  }
  ```

- `POST /api/v1/sessions/{id}/chat/messages/{messageId}/retry` → Retry a failed message or regenerate response.

  Response `200 OK`:

  ```json
  {
    "id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "role": "assistant",
    "content": "Let me try a different approach to fix the authentication logic.",
    "timestamp": "2025-01-01T12:01:00Z",
    "attachments": [],
    "tool_calls": [...]
  }
  ```

- `DELETE /api/v1/sessions/{id}/chat/messages/{messageId}` → Delete a message from chat history.

  Response `204 No Content`

#### Advanced Chat Features

> **Status: Planned (unimplemented as of 2026-05).** No handlers exist in `ah-rest-server` for the workspace-search-files, paginated chat browsing, message-edit, or thread-branching endpoints below. These remain as a design target alongside the [Chat and Context Management](#chat-and-context-management) section.

Additional endpoints for sophisticated chat interface functionality:

- `GET /api/v1/sessions/{id}/workspace/search/files?q={query}&type={type}&limit={limit}` → Search and autocomplete file paths in workspace.

  Response `200 OK`:

  ```json
  {
    "query": "src/auth",
    "files": [
      {
        "path": "src/auth.ts",
        "type": "file",
        "size_bytes": 2048,
        "last_modified": "2025-01-01T12:05:00Z",
        "is_modified": true,
        "preview": "function authenticate(user) {\n  if (!user) {\n    throw new Error('User required');\n  }\n  // ...",
        "relevance_score": 0.95
      },
      {
        "path": "src/auth-utils.ts",
        "type": "file",
        "size_bytes": 1024,
        "last_modified": "2025-01-01T12:00:00Z",
        "is_modified": false,
        "preview": "export function validateToken(token) {\n  return token && token.length > 0;\n}",
        "relevance_score": 0.87
      }
    ],
    "directories": [
      {
        "path": "src/auth/",
        "type": "directory",
        "file_count": 3,
        "last_modified": "2025-01-01T12:05:00Z"
      }
    ],
    "total": 5
  }
  ```

  Query parameters:
  - `q`: Search query (supports fuzzy matching, partial paths)
  - `type`: Filter by type (`file`, `directory`, `both`) (default: both)
  - `limit`: Maximum results (default: 20, max: 100)
  - `include_preview`: Include file content preview (default: true for files under 10KB)
  - `modified_only`: Show only files modified during session (default: false)

- `GET /api/v1/sessions/{id}/files/{filePath}/preview` → Get file content preview for attachment consideration.

  Response `200 OK`:

  ```json
  {
    "path": "src/auth.ts",
    "content_preview": "function authenticate(user) {\n  if (!user) {\n    throw new Error('User required');\n  }\n\n  if (!user.isActive) {\n    throw new Error('User not active');\n  }\n\n  return true;\n}",
    "language": "typescript",
    "size_bytes": 2048,
    "lines": 15,
    "estimated_tokens": 128,
    "is_binary": false,
    "encoding": "utf-8"
  }
  ```

  Query parameters:
  - `max_lines`: Maximum lines to preview (default: 20, max: 50)
  - `max_bytes`: Maximum bytes to preview (default: 5000, max: 10000)

- `POST /api/v1/sessions/{id}/chat/messages/{messageId}/attachments` → Add file attachments to an existing message.

  Request:

  ```json
  {
    "attachments": [
      {
        "type": "file",
        "file_path": "src/auth.ts",
        "include_full_content": true,
        "preview_lines": 20
      },
      {
        "type": "image",
        "data_url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAA...",
        "filename": "screenshot.png"
      }
    ]
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "attachments": [
      {
        "id": "att-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
        "type": "file",
        "file_path": "src/auth.ts",
        "content": "function authenticate(user) { ... }",
        "size_bytes": 2048,
        "token_count": 128
      }
    ]
  }
  ```

- `GET /api/v1/sessions/{id}/chat/messages/{messageId}/attachments/{attachmentId}` → Get specific attachment content.

  Response `200 OK`:

  ```json
  {
    "id": "att-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "type": "file",
    "file_path": "src/auth.ts",
    "content": "function authenticate(user) {\n  if (!user) {\n    throw new Error('User required');\n  }\n  // ... full file content",
    "size_bytes": 2048,
    "token_count": 128,
    "created_at": "2025-01-01T12:00:00Z"
  }
  ```

- `DELETE /api/v1/sessions/{id}/chat/messages/{messageId}/attachments/{attachmentId}` → Remove attachment from message.

  Response `204 No Content`

- `PUT /api/v1/sessions/{id}/chat/messages/{messageId}` → Edit an existing message.

  Request:

  ```json
  {
    "content": "Updated message content",
    "attachments": [
      {
        "id": "att-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
        "include_full_content": false,
        "preview_lines": 10
      }
    ]
  }
  ```

  Response `200 OK`:

  ```json
  {
    "id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "content": "Updated message content",
    "edited_at": "2025-01-01T12:05:00Z",
    "attachments": [...]
  }
  ```

- `GET /api/v1/sessions/{id}/chat/threads` → Get conversation threads for branching discussions.

  Response `200 OK`:

  ```json
  {
    "threads": [
      {
        "id": "thread-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "title": "Authentication fixes",
        "message_count": 5,
        "last_activity": "2025-01-01T12:10:00Z",
        "participants": ["user", "assistant"],
        "status": "active"
      }
    ],
    "total": 1
  }
  ```

- `POST /api/v1/sessions/{id}/chat/threads` → Create a new conversation thread.

  Request:

  ```json
  {
    "title": "Database optimization",
    "initial_message": {
      "content": "Let's discuss optimizing the database queries",
      "context_files": ["src/database.ts"]
    }
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "thread-01HVZ6K9T1N8S6M3V3Q3F0X5B9",
    "title": "Database optimization",
    "created_at": "2025-01-01T12:15:00Z",
    "initial_message_id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B10"
  }
  ```

- `GET /api/v1/sessions/{id}/chat/suggestions` → Get contextual suggestions for chat input.

  Response `200 OK`:

  ```json
  {
    "context_suggestions": [
      {
        "type": "file",
        "title": "Fix authentication logic",
        "description": "src/auth.ts has validation issues",
        "file_path": "src/auth.ts",
        "relevance": "high"
      },
      {
        "type": "action",
        "title": "Run tests",
        "description": "Execute the test suite to verify changes",
        "command": "npm test",
        "relevance": "medium"
      }
    ],
    "quick_actions": [
      {
        "id": "run_tests",
        "label": "Run Tests",
        "icon": "play",
        "action": "run_terminal_cmd",
        "params": { "command": "npm test" }
      },
      {
        "id": "format_code",
        "label": "Format Code",
        "icon": "format",
        "action": "run_terminal_cmd",
        "params": { "command": "prettier --write ." }
      }
    ]
  }
  ```

- `POST /api/v1/sessions/{id}/chat/stream` → Stream chat response in real-time (alternative to polling).

  Headers:

  ```
  Content-Type: application/json
  Accept: text/event-stream
  ```

  Request:

  ```json
  {
    "content": "Please analyze this code",
    "attachments": [...],
    "context_files": ["src/auth.ts"],
    "stream": true
  }
  ```

  SSE Response:

  ```
  event: message_start
  data: {"id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B7", "timestamp": "2025-01-01T12:00:00Z"}

  event: content_delta
  data: {"delta": "I'll analyze the authentication code"}

  event: content_delta
  data: {"delta": " and fix the issues I find."}

  event: tool_call
  data: {"tool_name": "read_file", "tool_args": {"target_file": "src/auth.ts"}}

  event: message_complete
  data: {"id": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B7", "final_content": "I'll analyze..."}
  ```

- `GET /api/v1/sessions/{id}/files/search` → Advanced file search for context inclusion.

  Response `200 OK`:

  ```json
  {
    "results": [
      {
        "path": "src/auth.ts",
        "matches": [
          {
            "line": 5,
            "content": "function authenticate(user) {",
            "line_number": 5,
            "match_type": "function_definition"
          }
        ],
        "score": 0.95,
        "language": "typescript"
      }
    ],
    "facets": {
      "languages": { "typescript": 15, "javascript": 8, "json": 3 },
      "file_types": { ".ts": 15, ".js": 8, ".json": 3 },
      "directories": { "src": 20, "tests": 6 }
    },
    "total": 26
  }
  ```

  Query parameters:
  - `q`: Search query (supports regex, fuzzy matching)
  - `path`: Restrict search to specific paths
  - `type`: File type filter (e.g., `ts`, `js`, `json`)
  - `include_pattern`: Glob pattern for file inclusion
  - `exclude_pattern`: Glob pattern for file exclusion
  - `case_sensitive`: Case sensitive search (default: false)
  - `limit`: Maximum results (default: 50, max: 200)

#### Session Timeline and Time-Travel

> **Status: Planned (unimplemented as of 2026-05).** No handlers exist in `ah-rest-server` for any endpoint in this section: `/timeline`, `/fs-snapshots`, `/moments`, `/seek`, `/session-branch`, `/summarize`, `/branches`, `/recording`. The `POST /api/v1/sessions/{id}/open/ide`, `GET .../workspace/download`, and `POST .../workspace/snapshot` endpoints described later in this section are likewise planned. This subsystem underpins the WebUI's click-to-branch and edit-to-branch affordances (see [WebUI-PRD §Forking Behavior](../WebUI-PRD.md#task-details-page)); both UI features are demonstrable in Storybook but not wired to a backend in production until this section is implemented.

Endpoints for session history navigation, branching, and time-travel functionality:

- `GET /api/v1/sessions/{id}/timeline` → Get session timeline with moments and snapshots for time-travel navigation.

  Response `200 OK`:

  ```json
  {
    "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "durationSec": 1234.5,
    "currentTime": 567.8,
    "recording": {
      "format": "cast",
      "uri": "s3://bucket/session-recordings/01HVZ6K9T1N8S6M3V3Q3F0X5B7.cast",
      "width": 120,
      "height": 30,
      "hasInput": true
    },
    "moments": [
      {
        "id": "m1",
        "ts": 12.34,
        "label": "git clone",
        "kind": "auto",
        "type": "tool_boundary",
        "description": "Cloned repository"
      },
      {
        "id": "m2",
        "ts": 45.67,
        "label": "tests passed",
        "kind": "manual",
        "type": "milestone",
        "description": "All tests passing"
      }
    ],
    "fsSnapshots": [
      {
        "id": "s1",
        "ts": 12.4,
        "label": "post-clone",
        "provider": "btrfs",
        "snapshot": {
          "id": "repo@tt-001",
          "mount": "/.snapshots/repo@tt-001",
          "size_bytes": 10485760
        },
        "branchable": true
      },
      {
        "id": "s2",
        "ts": 45.7,
        "label": "tests-passed",
        "provider": "btrfs",
        "snapshot": {
          "id": "repo@tt-002",
          "mount": "/.snapshots/repo@tt-002",
          "size_bytes": 10485760
        },
        "branchable": true
      }
    ]
  }
  ```

- `POST /api/v1/sessions/{id}/fs-snapshots` → Create a manual filesystem snapshot at current time.

  Request:

  ```json
  {
    "label": "manual-snapshot",
    "description": "User-requested snapshot for time-travel branching"
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "s3",
    "ts": 123.45,
    "label": "manual-snapshot",
    "provider": "btrfs",
    "snapshot": {
      "id": "repo@tt-003",
      "mount": "/.snapshots/repo@tt-003",
      "size_bytes": 10485760
    }
  }
  ```

- `POST /api/v1/sessions/{id}/moments` → Create a manual session moment at current time.

  Request:

  ```json
  {
    "label": "checkpoint",
    "description": "Manual checkpoint for time-travel",
    "type": "milestone"
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "m3",
    "ts": 123.45,
    "label": "checkpoint",
    "kind": "manual",
    "type": "milestone"
  }
  ```

- `POST /api/v1/sessions/{id}/seek` → Seek session player to a specific timestamp or snapshot for inspection.

  Request:

  ```json
  {
    "ts": 45.67,
    "fsSnapshotId": "s2",
    "mountReadonly": true,
    "pausePlayer": true
  }
  ```

  Response `200 OK`:

  ```json
  {
    "seekTime": 45.67,
    "fsSnapshotId": "s2",
    "mountPath": "/tmp/ah-seek-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "playerPaused": true,
    "workspaceView": "readonly"
  }
  ```

- `POST /api/v1/sessions/{id}/session-branch` → Create a new session branch from a timestamp or snapshot.

  Request:

  ```json
  {
    "fromTs": 45.67,
    "fsSnapshotId": "s2",
    "name": "fix-auth-alternative",
    "injectedMessage": "Try a different approach to fix the authentication logic",
    "autoSummarize": true
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "name": "fix-auth-alternative",
    "parentSessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "branchFromTs": 45.67,
    "fsSnapshotId": "s2",
    "injectedMessageId": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B9",
    "workspaceMount": "/tmp/ah-branch-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "status": "provisioning"
  }
  ```

- `GET /api/v1/sessions/{id}/fs-snapshots` → List all filesystem snapshots for the session.

  Response `200 OK`:

  ```json
  {
    "snapshots": [
      {
        "id": "s1",
        "ts": 12.4,
        "label": "post-clone",
        "provider": "btrfs",
        "snapshot": {
          "id": "repo@tt-001",
          "mount": "/.snapshots/repo@tt-001",
          "size_bytes": 10485760,
          "created_at": "2025-01-01T12:00:12Z"
        },
        "branchable": true,
        "used_in_branches": ["01HVZ6K9T1N8S6M3V3Q3F0X5B8"]
      }
    ],
    "total": 1
  }
  ```

  Query parameters:
  - `branchable`: Filter for snapshots that can be used for branching (default: true)
  - `limit`: Maximum snapshots to return (default: 50, max: 200)

- `POST /api/v1/sessions/{id}/summarize` → Generate a short summary name for a session or branch.

  Request:

  ```json
  {
    "prompt": "Fix authentication logic using JWT tokens instead of sessions",
    "maxLength": 30,
    "style": "kebab-case"
  }
  ```

  Response `200 OK`:

  ```json
  {
    "summary": "jwt-auth-refactor",
    "confidence": 0.85,
    "alternatives": ["fix-jwt-auth", "jwt-authentication", "auth-jwt-migration"]
  }
  ```

- `GET /api/v1/sessions/{id}/branches` → List all session branches (sub-sessions).

  Response `200 OK`:

  ```json
  {
    "branches": [
      {
        "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B8",
        "name": "jwt-auth-refactor",
        "parentSessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "branchFromTs": 45.67,
        "fsSnapshotId": "s2",
        "injectedMessageId": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B9",
        "createdAt": "2025-01-01T12:15:00Z",
        "status": "running"
      }
    ],
    "total": 1
  }
  ```

- `GET /api/v1/sessions/{id}/recording?startTime=0&endTime=100` → Get session recording data for playback.

  Response `200 OK`:

  ```json
  {
    "format": "cast",
    "width": 120,
    "height": 30,
    "events": [
      [12.34, "o", "git clone https://github.com/user/repo.git\r\n"],
      [12.45, "o", "Cloning into 'repo'...\r\n"],
      [45.67, "o", "Running tests...\r\n"]
    ],
    "moments": [
      {
        "ts": 12.34,
        "id": "m1",
        "label": "git clone"
      }
    ]
  }
  ```

  Query parameters:
  - `startTime`: Start time in seconds (default: 0)
  - `endTime`: End time in seconds (default: session duration)
  - `format`: Response format (`cast`, `ttyrec`) (default: cast)

- `GET /api/v1/sessions/{id}/files/{filePath}/content` → Get full file content for diff viewer.

  Response `200 OK`:

  ```json
  {
    "path": "src/auth.ts",
    "content": "function authenticate(user) {\n  if (!user) {\n    throw new Error('User required');\n  }\n\n  if (!user.isActive) {\n    throw new Error('User not active');\n  }\n\n  return true;\n}",
    "encoding": "utf-8",
    "size_bytes": 2048,
    "last_modified": "2025-01-01T12:05:00Z",
    "is_modified": true
  }
  ```

- `GET /api/v1/sessions/{id}/workspace/info` → Get workspace summary and metadata.

  Response `200 OK`:

  ```json
  {
    "id": "ws-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "session_id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "root_path": "/workspace",
    "snapshot_provider": "overlay",
    "size_bytes": 104857600,
    "file_count": 1247,
    "created_at": "2025-01-01T11:00:00Z",
    "mount_path": "/tmp/ah-workspace-01HVZ6K9T1...",
    "executor_id": "executor-linux-01"
  }
  ```

Additional workspace endpoints (for IDE integration and advanced features):

- `POST /api/v1/sessions/{id}/open/ide` → Launch IDE connected to workspace (existing endpoint enhanced).
- `GET /api/v1/sessions/{id}/workspace/download` → Download workspace as archive.
- `POST /api/v1/sessions/{id}/workspace/snapshot` → Create named snapshot of current workspace state.

#### Tool Execution Pipelines

> **Status: Planned (unimplemented as of 2026-05).** The three endpoints below (`pipelines`, `steps`, `steps/.../stream`) are not yet handled by `ah-rest-server`. Per-step pipeline metadata is captured today by `ah agent record` and persisted to `events.ahr`, but is not yet exposed over REST. Clients that need pipeline inspection should consume the raw `events.ahr` file or the SSE `tool_execution` events until this surface is implemented.

`ah agent record` captures shell pipelines (`cmd1 | cmd2 | …`) with per-step metadata. These REST endpoints expose that metadata so clients can inspect individual steps, stream their output, or present richer UI (e.g., per-step menus).

- `GET /api/v1/sessions/{sessionId}/executions/{executionId}/pipelines`

  Lists every pipeline observed during the execution. Supports filtering via `commandContains`, `startedAfter`, `endedBefore`, `page`, and `perPage`.

  Response `200 OK`:

  ```json
  {
    "pipelines": [
      {
        "pipelineId": "pipe-01HVZ6…",
        "startedAt": "2025-02-01T12:35:00Z",
        "endedAt": "2025-02-01T12:35:05Z",
        "bytes": { "stdout": 8192, "stderr": 0 },
        "steps": [
          {
            "stepId": "pipe-01HVZ6…:1",
            "command": "npm run build",
            "stdoutBytes": 4096,
            "stderrBytes": 0
          },
          {
            "stepId": "pipe-01HVZ6…:2",
            "command": "grep ERROR",
            "stdoutBytes": 4096,
            "stderrBytes": 0
          }
        ]
      }
    ]
  }
  ```

- `GET /api/v1/sessions/{sessionId}/executions/{executionId}/pipelines/{pipelineId}/steps/{stepId}`

  Returns detailed metadata for a single step (argv, PID, timestamps, stdout/stderr/input byte counts, byte-range anchors into the session `.ahr` file).

- `GET /api/v1/sessions/{sessionId}/executions/{executionId}/pipelines/{pipelineId}/steps/{stepId}/stream`

  Streams stdout or stderr for the selected step. Query parameters:
  - `stream`: `stdout` or `stderr` (required)
  - `follow`: `true|false` (default `false`). When `true`, the server keeps streaming live bytes until the step exits; otherwise it emits the recorded bytes and closes.

  Streams use SSE (same transport as `/logs`), include base64-encoded byte chunks plus timestamps, and respect tenant redaction policies.

#### Event Ingestion (leader → server)

The server does not initiate any connections to executors. Multi‑OS execution (sync‑fence, run‑everywhere) is performed by the leader over SSH. For connectivity, clients use the server’s HTTP CONNECT tunnel to reach each executor’s local sshd, as defined in Executor‑Enrollment. To keep the UI and automations informed, the leader pushes timeline events to the server.

- Control‑plane event flow: Session timeline events (`fence*`, `host*`, etc.) are delivered over the QUIC control channel from the leader to the server and rebroadcast on the session SSE stream. No REST ingestion endpoint is exposed for these events.

Accepted event types (minimum set):

```json
{ "type": "followersCatalog", "hosts": [{"name":"win-01","os":"windows","tags":["os=windows"]}] }
{ "type": "fenceStarted",  "snapshotId": "snap-01H...", "ts": "...", "origin": "leader", "transport": "ssh" }
{ "type": "fenceResult",   "snapshotId": "snap-01H...", "hosts": {"win-01": {"state": "consistent", "tookMs": 842}}, "ts": "..." }
{ "type": "hostStarted",    "host": "mac-02", "ts": "..." }
{ "type": "hostLog",        "host": "win-01", "stream": "stdout", "message": "Running tests...", "ts": "..." }
{ "type": "hostExited",     "host": "mac-02", "code": 0, "ts": "..." }
{ "type": "summary",        "passed": ["mac-02","lin-03"], "failed": ["win-01"], "ts": "..." }
{ "type": "note",           "message": "optional annotation", "ts": "..." }
```

#### Capability Discovery

- `GET /api/v1/agents` → List supported agent types and configurable options.
  - Response:

  ```json
  {
    "items": [
      {
        "type": "openhands",
        "versions": ["latest"]
      },
      {
        "type": "claude-code",
        "versions": ["latest"]
      }
    ]
  }
  ```

  - **Note on Experimental Features**: The server controls which experimental agents are available based on its own configuration. Client experimental feature flags have no effect on the catalog returned by this endpoint.

- `GET /api/v1/runtimes` → Available runtime kinds and images/templates.
  - Response:

  ```json
  {
    "items": [
      {
        "type": "devcontainer",
        "images": ["ghcr.io/acme/base:latest"],
        "paths": [".devcontainer/devcontainer.json"]
      },
      { "type": "local", "sandboxProfiles": ["default", "disabled"] }
    ]
  }
  ```

- `GET /api/v1/executors` → Execution hosts (terminology aligned with CLI.md).
  - Response entries include: `id`, `os`, `arch`, `snapshotCapabilities` (e.g., `zfs`, `btrfs`, `overlay`, `copy`), and health.
  - Long‑lived executors:
    - Executors register with the Remote Service when `ah serve` starts and send heartbeats including overlay status and addresses (MagicDNS/IP).
    - The `GET /executors` response includes `overlay`: `{ provider, address, magicName, state }` and `controller` hints (typically `server`).

- `GET /api/v1/executors/fleet-availability` → Check current fleet availability for multi-OS task planning.

  Response `200 OK`:

  ```json
  {
    "summary": {
      "available": { "linux": 2, "macos": 1, "windows": 0 },
      "busy": { "linux": 1, "macos": 0, "windows": 1 },
      "offline": { "linux": 0, "macos": 0, "windows": 0 }
    },
    "hosts": [
      {
        "name": "linux-build-01",
        "os": "linux",
        "arch": "x86_64",
        "status": "available",
        "tags": ["os=linux", "arch=x86_64", "has-zfs"],
        "snapshotCapabilities": ["zfs", "overlay"],
        "lastSeen": "2025-01-01T12:00:00Z"
      },
      {
        "name": "linux-build-02",
        "os": "linux",
        "arch": "x86_64",
        "status": "busy",
        "currentSession": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "tags": ["os=linux", "arch=x86_64"],
        "snapshotCapabilities": ["btrfs", "overlay"],
        "lastSeen": "2025-01-01T12:00:00Z"
      },
      {
        "name": "macos-arm64-01",
        "os": "macos",
        "arch": "arm64",
        "status": "available",
        "tags": ["os=macos", "arch=arm64"],
        "snapshotCapabilities": ["overlay", "copy"],
        "lastSeen": "2025-01-01T12:00:00Z"
      },
      {
        "name": "windows-11-01",
        "os": "windows",
        "arch": "x86_64",
        "status": "busy",
        "currentSession": "01HVZ6K9T1N8S6M3V3Q3F0X5C8",
        "tags": ["os=windows", "arch=x86_64"],
        "snapshotCapabilities": ["copy"],
        "lastSeen": "2025-01-01T12:00:00Z"
      }
    ],
    "canSatisfy": {
      "description": "Check if a fleet shape can be satisfied",
      "example": "POST /api/v1/executors/fleet-availability/check"
    }
  }
  ```

  Query parameters:
  - `os`: Filter by OS (comma-separated: `linux,macos`)
  - `status`: Filter by status (`available`, `busy`, `offline`)
  - `tag`: Filter by tag (repeatable: `tag=has-zfs&tag=arch=x86_64`)

- `POST /api/v1/executors/fleet-availability/check` → Validate if a fleet shape can be satisfied without creating a task.

  Request:

  ```json
  {
    "shape": {
      "linux": { "min": 1, "max": 2 },
      "macos": { "min": 1, "max": 1 },
      "windows": { "min": 0, "max": 1 }
    },
    "requiredHosts": ["linux-build-01"],
    "optionalHosts": ["windows-11-01"]
  }
  ```

  Response `200 OK` (can be satisfied):

  ```json
  {
    "canSatisfy": true,
    "proposedAssignment": {
      "leader": { "name": "linux-build-01", "os": "linux" },
      "followers": [{ "name": "macos-arm64-01", "os": "macos", "assignment": "shape" }]
    },
    "unassigned": {
      "optional": ["windows-11-01"]
    }
  }
  ```

  Response `200 OK` (cannot be satisfied):

  ```json
  {
    "canSatisfy": false,
    "unmet": [{ "os": "macos", "required": 1, "available": 0 }],
    "unavailableHosts": [
      { "name": "macos-arm64-01", "reason": "busy", "currentSession": "01HVZ..." }
    ]
  }
  ```

  This endpoint allows clients to validate fleet requirements before submitting a task, enabling better UX (e.g., showing which executors are needed and available).

#### Repository Branches

- `GET /api/v1/repositories/{id}/branches` → List branches for a specific repository.

  Response `200 OK`:

  ```json
  {
    "repositoryId": "repo_001",
    "branches": [
      {
        "name": "main",
        "is_default": true,
        "last_commit": "a1b2c3d4..."
      },
      {
        "name": "develop",
        "is_default": false,
        "last_commit": "e5f6g7h8..."
      },
      {
        "name": "feature/auth",
        "is_default": false,
        "last_commit": "i9j0k1l2..."
      }
    ]
  }
  ```

  The server retrieves branch information by querying the local VCS repository associated with the given repository ID. Results may be cached to improve performance for repeated queries.

#### Repository Files

- `GET /api/v1/repositories/{id}/files` → List files tracked by VCS for a specific repository.

  Response `200 OK`:

  ```json
  {
    "repositoryId": "repo_001",
    "files": [
      {
        "path": "src/main.rs",
        "detail": "Tracked file"
      },
      {
        "path": "Cargo.toml",
        "detail": "Tracked file"
      },
      {
        "path": "README.md",
        "detail": "Tracked file"
      }
    ]
  }
  ```

  The server retrieves file information by running VCS commands (e.g., `git ls-files`) on the local repository associated with the given repository ID. Files are streamed incrementally to avoid large response payloads.

#### Repository Autocomplete

- `GET /api/v1/repositories/{id}/autocomplete?q={query}&types={types}&limit={limit}&include_hidden={bool}&current_path={path}` → Unified autocomplete for files, workflows, workspace terms, absolute paths, and commands.

  This endpoint provides context-aware completion for all autocomplete triggers used in the WebUI and TUI interfaces. Designed for real-time autocomplete with sub-50ms latency.

  Query parameters:
  - `q`: Search query string (partial file path, workflow name, command, or term)
  - `types`: Comma-separated list of result types to include (default: `files,workflows`)
    - `files`: Repository files with recursive fuzzy matching (for `@` trigger)
    - `workflows`: Workflow definitions from `.agents/workflows/`
    - `workspace-terms`: Indexed dictionary of workspace terms (for free-text completion)
    - `paths`: OS absolute paths with immediate-children completion (for `/` or `~` trigger)
    - `commands`: Shell commands and subcommands (for `` ` `` trigger)
  - `limit`: Maximum number of results per type (default: 10, max: 50)
  - `include_hidden`: Include hidden files/directories (default: `false` for `paths`, `true` for `files`)
  - `current_path`: Current directory path for resolving relative paths (used with `paths` type)

  Response `200 OK`:

  ```json
  {
    "repositoryId": "repo_001",
    "query": "auth",
    "files": [
      {
        "path": "src/auth/login.ts",
        "type": "file",
        "basename": "login.ts",
        "relevanceScore": 0.95
      },
      {
        "path": "src/auth/",
        "type": "directory",
        "basename": "auth",
        "relevanceScore": 0.93
      }
    ],
    "workflows": [
      {
        "name": "auth-setup",
        "path": ".agents/workflows/auth-setup.yaml",
        "description": "Configure authentication for the project",
        "relevanceScore": 0.9
      }
    ],
    "workspace-terms": [
      {
        "term": "authentication",
        "context": "common workspace term",
        "relevanceScore": 0.88
      },
      {
        "term": "authorize",
        "context": "function name",
        "relevanceScore": 0.85
      }
    ],
    "paths": [
      {
        "path": "/usr/local/bin/auth-tool",
        "type": "file",
        "basename": "auth-tool",
        "relevanceScore": 1.0
      }
    ],
    "commands": [
      {
        "command": "auth",
        "subcommands": ["login", "logout", "refresh"],
        "description": "Authentication CLI tool",
        "relevanceScore": 1.0
      },
      {
        "command": "authenticate",
        "subcommands": [],
        "description": "Authenticate user credentials",
        "relevanceScore": 0.87
      }
    ]
  }
  ```

  Response fields by type:

  **`files`** (recursive workspace search):
  - `path`: File path relative to repository root
  - `type`: `file` or `directory`
  - `basename`: Filename or directory name (used for ranking)
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`workflows`**:
  - `name`: Workflow name derived from filename (without extension)
  - `path`: Full path to the workflow file
  - `description`: Description extracted from YAML metadata (if present)
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`workspace-terms`** (indexed dictionary):
  - `term`: Suggested term (prefix-matched, case-insensitive)
  - `context`: Source context (e.g., "function name", "variable", "common term")
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`paths`** (OS filesystem, immediate children only):
  - `path`: Absolute path
  - `type`: `file` or `directory`
  - `basename`: Name of file/directory
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`commands`** (shell command palette):
  - `command`: Canonical command name (no aliases)
  - `subcommands`: Available subcommands (empty array if none)
  - `description`: Brief command description
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  Matching algorithms by type:
  - **`files`**: Fuzzy matching (Nucleo) against full relative path, basename-focused ranking
  - **`workflows`**: Fuzzy matching against workflow name and path
  - **`workspace-terms`**: Prefix-only matching, case-insensitive
  - **`paths`**: Prefix-based per path segment, case-insensitive, respects segment boundaries
  - **`commands`**: Prefix-only matching, case-sensitive, command tokens only

  Ranking priorities (all types):
  1. Exact matches (highest score)
  2. Prefix matches
  3. Substring matches in basename/name
  4. Substring matches in full path
  5. Fuzzy character sequence matches (lowest score)

  Results within each category are sorted by `relevanceScore` in descending order. This endpoint is optimized for low latency (target: sub-50ms response time) to support real-time autocomplete.

  Performance characteristics:
  - `files`: Incremental refinement with ~30ms debounce, results from cached filesystem scan
  - `workspace-terms`: Instant (in-memory index lookup)
  - `paths`: Immediate children only (no recursive scan), results from OS filesystem API
  - `commands`: Shell-driven completion with caching, ~30ms debounce

#### Starting Points

Starting points are pre-prepared workspace baselines that a task can launch from — typically a `clean-clone` of a repository at a specific commit, or a `clean-build` baseline where setup commands (dependency installation, code generation) have already run. Reusing a baseline avoids paying setup time on every task launch and improves benchmark reproducibility. The full design lives in [Session-Starting-Points.md](../Session-Starting-Points.md); this section is the REST contract.

The endpoints require a `StartingPointProvider` to be configured on the server; deployments without one will see `501 Not Implemented`.

- `POST /api/v1/starting-points` → create a new starting point.

  Request:

  ```json
  {
    "repoUrl": "https://github.com/example/repo.git",
    "commit": "main",
    "buildCommand": "just setup && just build",
    "kind": "clean-build"
  }
  ```

  Field semantics:
  - `kind`: one of `clean-clone` (raw clone of `repoUrl` at `commit`), `clean-build` (clone + run `buildCommand` once, snapshot result), `dirty` (capture an existing working tree — currently rejected with `400`; CLI-only for now).
  - `commit`: defaults to `"HEAD"` when omitted. Accepts branch names, tags, or SHAs.
  - `buildCommand`: only meaningful for `clean-build`. Ignored for `clean-clone`.

  Response `200 OK`:

  ```json
  {
    "id": "sp-01HVZ6K9T1...",
    "kind": "clean-build",
    "repoUrl": "https://github.com/example/repo.git",
    "baseCommit": "a1b2c3d4e5f6...",
    "createdAt": "2026-04-25T10:00:00Z",
    "diskUsageBytes": 524288000,
    "creationDurationMs": 45000
  }
  ```

  Response `400 Bad Request` for invalid `kind` or `dirty` (not supported via REST). Response `500 Internal Server Error` on git or build failures. Response `501 Not Implemented` if no provider is configured.

- `GET /api/v1/starting-points?repo_url=<url>` → list starting points.

  Query parameters:
  - `repo_url` (optional): when present, returns only starting points for that repository. When omitted, returns all starting points across all repositories.

  Response `200 OK`:

  ```json
  {
    "startingPoints": [
      {
        "id": "sp-01HVZ6K9T1...",
        "kind": "clean-build",
        "repoUrl": "https://github.com/example/repo.git",
        "baseCommit": "a1b2c3d4...",
        "createdAt": "2026-04-25T10:00:00Z",
        "diskUsageBytes": 524288000,
        "creationDurationMs": 45000
      }
    ],
    "count": 1
  }
  ```

  Results are sorted newest-first. Response `501 Not Implemented` without a provider.

- `GET /api/v1/starting-points/{id}` → fetch a specific starting point.

  Response `200 OK` matches the per-entry shape from the list endpoint. Response `400 Bad Request` when the id is not found (provider returns "not found"). Response `501 Not Implemented` without a provider.

- `DELETE /api/v1/starting-points/{id}` → reclaim disk by deleting a starting point.

  Response `200 OK`:

  ```json
  { "deleted": "sp-01HVZ6K9T1..." }
  ```

  Response `400 Bad Request` if the id is not found. Response `501 Not Implemented` without a provider.

#### Draft Task Management

Drafts allow users to save incomplete task configurations for later completion and persistence across browser sessions.

- `POST /api/v1/drafts` → Create a new draft task

  Request:

  ```json
  {
    "prompt": "Implement user authentication...",
    "repo": {
      "mode": "git",
      "url": "https://github.com/user/repo.git",
      "branch": "main"
    },
    "agents": [
      {
        "type": "claude-code",
        "version": "latest",
        "count": 1
      }
    ],
    "runtime": {
      "type": "devcontainer"
    },
    "delivery": {
      "mode": "pr"
    }
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "draft-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "createdAt": "2025-01-01T12:00:00Z",
    "updatedAt": "2025-01-01T12:00:00Z"
  }
  ```

- `GET /api/v1/drafts` → List user's draft tasks

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "id": "draft-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "prompt": "Implement user authentication...",
        "repo": { "mode": "git", "url": "...", "branch": "main" },
        "agent": { "type": "claude-code", "version": "latest" },
        "runtime": { "type": "devcontainer" },
        "delivery": { "mode": "pr" },
        "createdAt": "2025-01-01T12:00:00Z",
        "updatedAt": "2025-01-01T12:00:00Z"
      }
    ]
  }
  ```

- `PUT /api/v1/drafts/{id}` → Update a draft task

- `DELETE /api/v1/drafts/{id}` → Delete a draft task

- Optional helper endpoints used by CLI completions and WebUI forms:
  - `GET /api/v1/git/refs?url=<git_url>` → Cached branch/ref suggestions for `--target-branch` UX.
  - `GET /api/v1/projects` → List known projects per tenant for filtering.
  - `GET /api/v1/repos?tenantId=<id>&projectId=<id>` → Returns repositories the service has indexed (from historical tasks or explicit imports). Each item includes `id`, `displayName`, `scmProvider`, `remoteUrl`, `defaultBranch`, and `lastUsedAt`, mirroring common REST patterns for repository catalogs.
  - `GET /api/v1/repositories/{id}/branches` → List branches for a specific repository. Returns branch information including names, default branch status, and last commit info.
  - `GET /api/v1/repositories/{id}/files` → List files tracked by VCS for a specific repository. Returns file paths and metadata.
  - `GET /api/v1/repositories/{id}/autocomplete?q=<query>&types=<types>&limit=<n>` → Unified autocomplete for files, workflows, workspace terms, absolute paths, and shell commands. Supports all TUI/WebUI autocomplete contexts in a single endpoint.
  - `GET /api/v1/workspaces?status=active` → Lists provisioned workspaces with metadata.
  - `GET /api/v1/workspaces/{id}` → Detailed view including workspace repository URLs, storage usage, task history, etc.

CLI parity:

```
ah remote repos [--tenant <id>] [--project <id>] [--json]
ah remote workspaces [--status <state>] [--json]
ah remote workspace show <WORKSPACE_ID>
```

The `ah remote` subcommands call the endpoints above and surface consistent column layouts (name, provider, branch for repos; workspace state, executor, age for workspaces). They support `--json` for scripting and respect the CLI’s existing pager/formatting options.

#### Followers and Multi‑OS Execution

- `GET /api/v1/sessions/{id}/info` → Session summary including current fleet membership (server view), health, and endpoints.

Notes:

- Sync‑fence and followers run are leader‑executed actions over SSH. They are not exposed as server‑triggered REST methods. The server observes progress via QUIC control‑plane events and rebroadcasts them on the session SSE stream.

#### Onboarding Workflow

The first-run onboarding flow lives under `/api/onboard/*` (note: **outside** the `/api/v1` namespace). The server drives a one-time setup wizard that detects installed multiplexers and agents, helps the user install the AH daemon and CLI symlink on macOS, imports credentials from existing browser sessions, and persists the resulting configuration. Aside from `GET /api/onboard/status`, every endpoint is platform- and state-dependent — handlers may legitimately return `501 Not Implemented` on unsupported platforms (e.g., macOS-specific daemon setup on Linux).

- `GET /api/onboard/status` → return the full system state needed by the wizard.

  Response `200 OK`:

  ```json
  {
    "onboardingCompleted": false,
    "platform": "darwin",
    "daemon": {
      "installed": true,
      "running": true,
      "plistPath": "~/Library/LaunchAgents/com.agentharbor.daemon.plist",
      "socketPath": "~/.agent-harbor/daemon.sock"
    },
    "cliSymlink": {
      "exists": true,
      "path": "/usr/local/bin/ah",
      "target": "/Applications/Agent Harbor.app/Contents/Resources/ah"
    },
    "fskitExtension": {
      "activated": true,
      "bundleId": "com.agentharbor.fskit"
    },
    "multiplexers": [{ "name": "tmux", "path": "/opt/homebrew/bin/tmux", "version": "3.4" }],
    "agents": [
      {
        "name": "claude-code",
        "installed": true,
        "authenticated": true,
        "configPath": "~/.claude/config.json"
      }
    ],
    "currentConfig": {
      "multiplexer": "tmux",
      "agents": ["claude-code"]
    }
  }
  ```

  `daemon`, `cliSymlink`, and `fskitExtension` are `null` on non-macOS platforms. `currentConfig` is `null` until the user has completed `POST /api/onboard/select-tools` at least once.

- `POST /api/onboard/system-setup` → install the daemon and create the CLI symlink (macOS only).

  Request:

  ```json
  { "installDaemon": true, "createCliSymlink": true }
  ```

  Response `200 OK`:

  ```json
  { "daemonInstalled": true, "cliSymlinkCreated": true, "errors": [] }
  ```

  > **Status: Stub.** The handler currently returns a placeholder response with `errors: ["System setup not yet implemented"]`. Wire-up is pending. Response `501 Not Implemented` on non-macOS platforms.

- `POST /api/onboard/select-tools` → persist the user's multiplexer and agent selections to the config file.

  Request:

  ```json
  { "multiplexer": "tmux", "agents": ["claude-code", "codex"] }
  ```

  Response `200 OK`:

  ```json
  { "success": true, "configPath": "~/.config/agent-harbor/config.toml" }
  ```

  Response `400 Bad Request` if `agents` is empty.

- `POST /api/onboard/import-credentials` → import login state for an AI service from a browser profile.

  Request:

  ```json
  { "agent": "claude", "accountName": "user@example.com" }
  ```

  Response `200 OK`:

  ```json
  { "success": false, "importedFrom": null }
  ```

  > **Status: Stub.** The handler currently returns hardcoded `success: false`. Real credential import via `ah-credentials` is pending.

- `GET /api/onboard/browser-profiles` → discover browser profiles with active AI service sessions.

  Response `200 OK`:

  ```json
  {
    "profiles": [
      {
        "browserName": "Google Chrome",
        "profileName": "Default",
        "profilePath": "~/Library/Application Support/Google/Chrome/Default",
        "services": [
          { "service": "ChatGPT", "hasCookies": true },
          { "service": "Claude", "hasCookies": true }
        ]
      }
    ]
  }
  ```

  Only profiles with cookies for at least one supported AI service (ChatGPT, Claude, Gemini, Grok) are returned.

- `POST /api/onboard/migrate-cookies` → copy AI-service cookies from one or more source browser profiles into AH's own cookie jar.

  Request:

  ```json
  {
    "profilePaths": ["~/Library/Application Support/Google/Chrome/Default"]
  }
  ```

  Response `200 OK`:

  ```json
  {
    "results": [
      {
        "source": "~/Library/Application Support/Google/Chrome/Default",
        "cookiesWritten": 47,
        "cookiesSkipped": 3,
        "warnings": []
      }
    ]
  }
  ```

  Individual per-profile failures surface as entries in `warnings`; the endpoint itself does not error out. `cookiesSkipped` counts cookies that already existed in the AH cookie jar.

- `POST /api/onboard/complete` → mark onboarding as completed in config.

  Response `200 OK`:

  ```json
  {
    "success": true,
    "onboardingCompletedAt": "2026-04-25T12:00:00Z"
  }
  ```

  > **Status: Stub.** Currently returns hardcoded values; persistence to config is pending.

- `POST /api/onboard/enable-fskit` → request user approval to activate the AgentFS FSKit extension (macOS only).

  Response `200 OK`:

  ```json
  {
    "success": true,
    "newlyEnabled": true,
    "activated": true,
    "error": null
  }
  ```

  - `newlyEnabled`: `true` if this call triggered the activation flow; `false` if it was already active.
  - `activated`: post-call state of the extension.
  - `error`: present on failure (`success: false`); the previous OSSystemExtensionManager flow required admin privileges, the new path does not.

### Authentication Examples

- API Key: `Authorization: ApiKey <token>`
- OIDC/JWT: `Authorization: Bearer <jwt>`

### Rate Limiting and Quotas

- Configurable per tenant/project/user; `429` responses include `Retry-After`.

### Observability

- Metrics: per‑session counts, durations, success rates.
- Tracing: provision → run → delivery spans with session id.

### Versioning and Compatibility

- Semantic API versioning via URL prefix (`/api/v1`).
- OpenAPI spec served at `/api/v1/openapi.json`.

### Deployment Topologies

- Single host: API + executor in one process.
- Scaled cluster: API behind LB; multiple executors with shared DB/queue; shared snapshot‑capable storage or local snapshots per host.

### Security Considerations

- Egress controls; per‑session network policies.
- Secret redaction in logs/events.

### Example: Minimal Task Creation

```bash
curl -X POST "$BASE/api/v1/tasks" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "prompt": "Refactor build pipeline to reduce flakiness.",
    "repo": {"mode": "git", "url": "git@github.com:acme/storefront.git", "branch": "agent/refactor"},
    "runtime": {"type": "devcontainer"},
    "agents": [{"type": "openhands", "version": "latest", "count": 1}],
    "output": {"format": "text", "flavor": "native", "nonInteractive": false}
  }'
```

### Alignment with CLI.md (current)

- `ah task` → `POST /api/v1/tasks` (returns `sessionId` usable for polling and SSE).
- `ah session list|get|logs|events` → `GET /api/v1/sessions[/{id}]`, `GET /api/v1/sessions/{id}/logs`, `GET /api/v1/sessions/{id}/events`.
- `ah session run <SESSION_ID> <IDE>` → `POST /api/v1/sessions/{id}/open/ide`.
- `ah session files <SESSION_ID>` → `GET /api/v1/sessions/{id}/files` (list modified files).
- `ah session diff <SESSION_ID> [FILE]` → `GET /api/v1/sessions/{id}/diff` (show file diffs).
- `ah session timeline <SESSION_ID>` → `GET /api/v1/sessions/{id}/timeline` (get session timeline and snapshots).
- `ah session branch <SESSION_ID> <TIMESTAMP|SNAPSHOT_ID>` → `POST /api/v1/sessions/{id}/session-branch` (create session branch).
- `ah session snapshots <SESSION_ID>` → `GET /api/v1/sessions/{id}/fs-snapshots` (list session snapshots).
- `ah remote agents|runtimes|executors` → `GET /api/v1/agents`, `GET /api/v1/runtimes`, `GET /api/v1/executors`.
- `ah remote repos|workspaces` → `GET /api/v1/repos`, `GET /api/v1/workspaces` (and `GET /api/v1/workspaces/{id}` for detail views).
- `ah agent followers list` → QUIC `SessionFollowers` stream for real-time membership; the REST `GET /api/v1/sessions/{id}/info` endpoint remains available for static snapshots. QUIC keeps the connection open so membership and health changes arrive with minimal latency, matching the transport used elsewhere in the control plane.
- `ah agent sync-fence|followers run` → leader‑executed over SSH; server observes via the control plane (QUIC) and rebroadcasts on session SSE.

SSE event taxonomy for sessions:

```json
{ "type": "status",  "status": "provisioning", "ts": "..." }
{ "type": "log",     "level": "info", "message": "Running tests...", "ts": "..." }
{ "type": "workspace", "status": "provisioning|ready|error", "mountPath": "...", "workingCopyMode": "overlay|snapshot|git_worktree|in_place", "provider": "agentfs|zfs|btrfs|git", "error": "...", "ts": "..." }
{ "type": "moment",  "snapshotId": "snap-01H...", "note": "post-fence", "ts": "..." }
{ "type": "delivery", "mode": "pr", "url": "https://github.com/.../pull/123", "ts": "..." }
{ "type": "fenceStarted",  "snapshotId": "snap-01H...", "ts": "..." }
{ "type": "fenceResult",   "snapshotId": "snap-01H...", "hosts": {"...": {"state": "consistent", "tookMs": 842}}, "ts": "..." }
{ "type": "hostStarted",   "host": "...", "ts": "..." }
{ "type": "hostLog",       "host": "...", "stream": "stdout", "message": "...", "ts": "..." }
{ "type": "hostExited",    "host": "...", "code": 0, "ts": "..." }
{ "type": "summary",       "passed": ["..."], "failed": ["..."], "ts": "..." }
```

### Implementation and Testing Plan

Planning and status tracking for this spec live in [REST-Service.status.md](REST-Service.status.md). That document defines milestones, success criteria, and a precise, automated test plan per specs/AGENTS.md.

#### Session Info (summary)

- `GET /api/v1/sessions/{id}/info`

Response `200 OK`:

```json
{
  "id": "01HVZ6K9T1...",
  "status": "running",
  "fleet": {
    "leader": "exec-linux-01",
    "followers": [
      { "name": "win-01", "os": "windows", "health": "ok" },
      { "name": "mac-01", "os": "macos", "health": "ok" }
    ]
  },
  "endpoints": { "events": "/api/v1/sessions/01HV.../events" }
}
```

Notes:

- Health reflects the server’s current view and recent QUIC/SSH checks.
- This is a read‑only summary used by UIs to render session topology.
