---
title: Remote Mode Architecture
status: Implemented
last_updated: 2026-09-23
---

# Remote Mode Architecture

## 1. Overview

Agent Harbor's runtime architecture unifies local and remote execution around a consistent daemon-and-REST foundation. With the introduction of **auto-daemonization** ([`Auto-Daemonization.md`](Auto-Daemonization.md)), the operational differences between local and remote environments have been minimized:

1. **Default Local Daemon**: A local daemon (`ah-server`) is always created on the user's workstation to manage local sessions, local SQLite storage, and hardware execution resources.
2. **Connected / Enrolled Mode (Multi-Server Executor)**: When a user authenticates with one or more remote servers (`ah login <server>`), the local daemon connects to those remote servers and registers this workstation as an **executor**. The local daemon can simultaneously serve as an executor for **multiple remote servers**, polling or receiving tasks, running agents within local sandboxes, and streaming telemetry back.
3. **Explicit Remote Mode (Thin Client)**: When a user explicitly specifies a target remote server when invoking CLI commands (e.g. via `--remote-server <url>` or `--server <url>`), auto-daemonization is **skipped**. The CLI operates as a pure **thin client**, dispatching REST API calls directly to the remote server and streaming execution logs and TUI updates across the network.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ 1. LOCAL EXECUTION (Default)                                                │
│                                                                             │
│     ah CLI ─────────▶ Local Daemon (`ah-server`) ────────▶ Local Agent      │
│                            │                                                │
│                            ▼                                                │
│                      Local SQLite                                           │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ 2. CONNECTED / ENROLLED MODE (Multi-Server Executor)                        │
│                                                                             │
│     Remote Server A ◀───┐                                                   │
│     (Task Dispatch)     │ (Enrollment Channel & SSE)                        │
│                         ▼                                                   │
│     Remote Server B ◀── Local Daemon (`ah-server`) ──────▶ Local Sandboxed  │
│     (Task Dispatch)     │                                  Agent Execution  │
│                         ▼                                                   │
│                    Local SQLite                                             │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ 3. EXPLICIT REMOTE MODE (Thin Client)                                       │
│                                                                             │
│     ah CLI ───────────────────────────────────────▶ Remote Server           │
│     (--remote-server https://harbor.corp.com)       (Dispatches & Records)  │
│     [No Local Daemon Spawned]                                               │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Operating Modes & Taxonomy

| Operating Mode | Invocation | Local Daemon Status | Task Scheduling & Authority | Agent Execution Location |
| :--- | :--- | :--- | :--- | :--- |
| **Local Mode** | `ah agent start ...` | Auto-spawned locally | Local `ah-server` & SQLite | Local workstation |
| **Connected / Enrolled Mode** | User runs `ah login <server>` | Running locally; enrolled to remote server(s) | Remote Server(s) dispatch; local daemon manages execution | Local workstation (acting as executor) |
| **Explicit Remote Mode** | `ah --remote-server <url> ...` | Not started (thin client) | Target Remote Server | Remote cluster or enrolled remote executors |

---

## 3. Connected / Enrolled Mode: Multi-Server Executor

### 3.1 Authentication & Enrollment
Connecting a local workstation to a remote server is an act of **signing in**, rather than managing infrastructure:
```bash
# Authenticate workstation with corporate Harbor server
ah login https://harbor.internal.corp

# Authenticate workstation with a second community or project server
ah login https://hub.agentharbor.org
```
When `ah login` completes:
1. The authentication tokens are saved in the local credentials vault (`crates/ah-credentials`).
2. The running local daemon detects the new login credentials (or reads them on startup).
3. The daemon establishes an authenticated, persistent control connection to the remote server (`POST /api/v1/fleet/enroll`).
4. The remote server registers the host into its active executor inventory ([`Executor-Enrollment.md`](Executor-Enrollment.md)).

### 3.2 Multi-Server Executor Operation
A key capability of the local daemon is supporting **multi-server enrollment**:
- A single `ah-server` instance can maintain concurrent enrollment sessions with multiple independent remote servers (`Remote Server A`, `Remote Server B`, etc.).
- The daemon tags each task and session with its originating server authority (`origin_server`).
- Sandbox isolation and credentials isolation ensure that tasks dispatched from `Server A` cannot access tokens, workspaces, or state from `Server B`.
- Resource controls (concurrency caps, memory limits, CPU quotas) are managed globally by the local daemon across all enrolled servers to avoid host exhaustion.

### 3.3 Task Execution & Telemetry Streaming
When an enrolled remote server dispatches a task to the local daemon:
1. **Task Provisioning**: The local daemon receives a `CreateTaskRequest` payload over the enrollment channel or task assignment queue.
2. **Workspace Preparation**: The local daemon materializes the repository and snapshot via AgentHarborFS ([`specs/AgentHarborFS.md`](AgentHarborFS.md)).
3. **Execution**: The local daemon launches the sandboxed agent (`PtyRunningAgent` or `AcpAgentSession`).
4. **Telemetry & Event Fan-Out**:
   - The local daemon persists the recording in `<recordings_dir>/<session_id>/events.ahr`.
   - The daemon streams [`SessionEvent`](Session-Events.md) updates upstream to the remote server via SSE or multiplexed gRPC/WebSocket.
   - Remote users viewing the server's WebUI observe real-time progress as if the agent were running directly on the server.
5. **Human Fallback & Question Routing**:
   - If the agent emits a blocking question (`SessionEvent::AgentQuestion`), the local daemon forwards the park event to the remote server.
   - The remote user or Manager Agent submits an answer via `POST /api/v1/sessions/{id}/prompt` or `POST /api/v1/sessions/{id}/deliver`.
   - The local daemon injects the keystrokes or ACP reply and resumes execution seamlessly.

---

## 4. Explicit Remote Mode: Thin Client

When an operator wants to interact directly with a remote Agent Harbor instance without executing anything locally, they specify an explicit remote server:

```bash
# Query tasks directly on a remote server
ah --remote-server https://harbor.internal.corp list

# Start a task scheduled to execute on the remote infrastructure
ah --remote-server https://harbor.internal.corp agent start --agent opencode --prompt "Run database migration"

# Attach interactive TUI to a remote session
ah --remote-server https://harbor.internal.corp session attach <session-id>
```

### 4.1 Thin Client Behaviors
1. **Auto-Daemonization Bypass**: The CLI detects the explicit `--remote-server` (or `--server`, or `AH_SERVER_URL` environment override) flag. It does **not** check for a local `server.port` file and does **not** spawn a local `ah-server` background process.
2. **Direct REST API Calls**: The CLI formats the request and sends HTTP REST requests directly to the remote server endpoint using `crates/ah-rest-client`.
3. **Remote Stream Rendering**:
   - For listing and query commands, the client parses JSON responses and prints formatted terminal tables.
   - For interactive sessions (`ah session attach` or interactive start), the client opens an SSE connection (`GET /api/v1/sessions/{id}/events`) and renders the interactive TUI directly from the incoming remote `SessionEvent` stream.
   - Key inputs typed in the local terminal are relayed to the remote server via `POST /api/v1/sessions/{id}/prompt`.

---

## 5. Security & Isolation in Remote Execution

1. **Mutual TLS and Bearer Authentication**: Remote server communication enforces HTTPS with JWT bearer tokens.
2. **Local Sandboxing**: Enrolled executors execute untrusted code in localized sandboxes with strictly defined filesystem boundaries and egress broker policies ([`Sandboxing/`](Sandboxing/)).
3. **Workstation Sovereignty**:
   - Users control remote task acceptance via `ah server remote-tasks [enable|disable]`.
   - When disabled, the local daemon runs only locally initiated tasks and ignores remote dispatch requests.
   - User approval policies (`ApprovalPolicy::always_human` vs `auto_within_boundary`) remain enforceable locally regardless of remote dispatch origin.

---

## 6. Related Specifications

- [`Local-Mode.md`](Local-Mode.md) — Base autonomous local architecture.
- [`Auto-Daemonization.md`](Auto-Daemonization.md) — Background daemon lifecycle and port discovery.
- [`Executor-Enrollment.md`](Executor-Enrollment.md) — Protocol for registering and authenticating worker nodes.
- [`Fleet-Connect.md`](Fleet-Connect.md) — Cross-host networking, relay transports, and routing.
- [`Session-Lifecycle.md`](Session-Lifecycle.md) — Lifecycle events, dormancy, and delivery mechanics.
- [`REST-Service/API.md`](REST-Service/API.md) — HTTP/REST API endpoints and schemas.
