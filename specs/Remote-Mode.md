---
title: Remote Mode Architecture
status: Implemented
last_updated: 2026-09-23
---

# Remote Mode Architecture

## 1. Overview

Agent Harbor's runtime architecture unifies local and remote execution around a consistent daemon-and-REST foundation. With the introduction of **auto-daemonization** ([`Auto-Daemonization.md`](Auto-Daemonization.md)), the operational differences between local and remote environments are structured around two distinct operational concepts:

1. **Connected Servers (`servers`)**: The remote server(s) that the **local resident daemon** (`ah-server`) optionally connects to when operating as part of a larger fleet.
   - **Multi-Server Aggregation**: Configured servers can be **more than one** ($N \ge 1$), spanning self-hosted OSS servers, internal corporate clusters, and cloud platform instances—or **any mix of them**.
   - **Ties directly to `ah server`**: Every remote node runs an Agent Harbor server (`ah server start`). The local workstation's daemon connects to these servers (`ah servers add <name> <url>`), registers as an executor, and **aggregates monitoring data across all connected servers and local sessions**.
   - **Unified Tray Activity**: The desktop system tray icon and menu bar query the local daemon to display the aggregate activity across **all my sessions on all servers I am currently connected to**.
   - **OSS & Commercial Support**: Connected servers can be Open Source edition instances (authenticated via per-user API keys or cooperative user attribution) or Commercial Platform instances (authenticated via SSO, OIDC, and passkeys), or any combination.

2. **Direct API Base URL**: An explicit remote server URL (passed via `--api-base-url <url>`) that **ends up replacing the automatically launched daemon** for the purposes of specific commands. It explicitly signifies that the command is targeting this particular Agent Harbor REST API server rather than talking to the local daemon.
   - **Auto-Daemonization Bypass**: When `--api-base-url` is provided, auto-daemonization is **skipped entirely**. No local background daemon is spawned, checked, or registered.
   - **Stateless Thin Client**: The CLI operates as a pure HTTP/REST thin client, dispatching calls directly to the specified API server and streaming execution logs and TUI updates across the network.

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
│ 2. CONNECTED SERVERS MODE (Local Daemon + Multiple Servers)                 │
│                                                                             │
│     System Tray / Menu Bar                                                  │
│       ▲ [ Aggregate: 4 active agents | 1,420 tokens/sec across all servers] │
│       │ GET /api/v1/metrics/tokens                                          │
│     Local Daemon (`ah-server`) ──────────────────────────▶ Local Sandboxed  │
│       │  ▲ (Polls & Streams SSE)                            Agent Execution │
│       │  │                                                                  │
│       ├─-┼───────────────▶ Server A (OSS: Work / Team Server)                │
│       │  │                 (Auth: per-user API key / X-User-Id)             │
│       │  │                                                                  │
│       └──┼───────────────▶ Server B (OSS: Lab / Personal Server)            │
│          │                 (Auth: per-user API key / X-User-Id)             │
│          │                                                                  │
│          └───────────────▶ Server C (Commercial: Cloud Hub)                 │
│                            (Auth: OIDC / OAuth2 Bearer)                     │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ 3. DIRECT API SERVER EXECUTION (Thin Client Bypass)                         │
│                                                                             │
│     ah CLI ───────────────────────────────────────▶ Remote API Server       │
│     (--api-base-url https://harbor.corp.com)        (Direct Execution)      │
│     [No Local Daemon Spawned or Consulted]                                  │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Operating Modes & Taxonomy

| Operating Mode | Invocation | Local Daemon Status | Target / Authority | Agent Execution Location | Fleet & Tray Monitoring |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Local Mode** | `ah agent start ...` | Auto-spawned locally | Local `ah-server` & SQLite | Local workstation | Reports local sessions only (`scope: local`) |
| **Connected Servers Mode** | `ah servers add ...` or `ah login ...` | Running locally; connected to 1..N servers | Connected Server(s) dispatch & sync; local daemon manages execution | Local workstation (as executor) and/or remote fleet nodes | **Unified aggregate**: Tray shows sum of active agents & token rates across all connected servers + local sessions |
| **Direct API Server Mode** | `ah --api-base-url <url> ...` | Not started (thin client) | Target Remote API Server | Remote cluster or enrolled remote executors | None (CLI interacts directly with target endpoint; does not touch local tray feed) |

---

## 3. Connected Servers Mode: Multi-Server Fleet & Executor

### 3.1 Authentication & Server Configuration
Connecting a local workstation to one or more remote servers can be performed through two paths depending on the server edition:

#### A. Open Source Edition Servers (`ah servers add`)
In the Open Source edition, servers do not require enterprise SSO or OIDC providers. Remote servers are added locally using **per-user API keys** and/or cooperative user identities:
```bash
# Add an OSS team server with a user-scoped API key
ah servers add work-server https://harbor.internal.corp --api-key sk-alice-team-01 --user alice

# Add a personal lab server with self-identification
ah servers add home-lab http://192.168.1.100:4000 --user alice
```
This writes to the workstation's `~/.config/agent-harbor/config.toml`:
```toml
[servers.work-server]
url = "https://harbor.internal.corp"
auth_mode = "api_key"
api_key = "sk-alice-team-01"
user_id = "alice"
enabled = true

[servers.home-lab]
url = "http://192.168.1.100:4000"
auth_mode = "header"
user_id = "alice"
enabled = true
```

#### B. Commercial Platform Servers (`ah login`)
For commercial platform deployments, workstations authenticate via corporate SSO, passkeys, or OAuth2:
```bash
# Authenticate workstation with corporate Harbor cloud
ah login https://hub.agentharbor.com
```
When `ah login` completes:
1. The tokens (refresh token, access token, tenant scope) are persisted in the local credentials vault (`crates/ah-credentials`).
2. A server entry is registered automatically under `[servers.<name>]` with `auth_mode = "oauth2"`.

#### C. Server Connection & Registration
Regardless of auth mode, when the local daemon runs or starts up:
1. The daemon reads all enabled `[servers.*]` configurations.
2. It establishes persistent authenticated control connections (`POST /api/v1/fleet/enroll` or persistent SSE channels).
3. In the OSS edition, request headers carry `Authorization: ApiKey <key>` and/or `X-User-Id: <user_id>`, ensuring all tasks created and feedback submitted on the remote server are attributed to `tasks.created_by_user_id` and `user_questions.responder_user_id`.

### 3.2 Multi-Server Operation
The local daemon is designed from the ground up for **multi-server operation**:
- A single workstation daemon maintains concurrent, independent connections to $N$ remote servers (`Server A`, `Server B`, etc.).
- The daemon tags each task and session with its originating server authority (`origin_server`).
- Sandbox isolation and credentials isolation ensure that tasks dispatched from `Server A` cannot access tokens, workspaces, or state from `Server B`.
- Host resource controls (concurrency caps, memory limits, CPU quotas) are managed globally by the local daemon across all enrolled servers to avoid host exhaustion.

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

### 3.4 Multi-Server Tray Icon & Fleet Activity Aggregation
A primary responsibility of the local daemon on the developer's workstation is acting as the **central monitoring aggregator** for desktop UI components, specifically the **System Tray / Menu Bar icon** ([`Agent-Harbor-GUI.md`](Agent-Harbor-GUI.md)):

```
[Local Sessions] ──┐
                   ▼
[Server A SSE]   ──▶  Local Daemon (TokenRateAggregator) ──▶ Desktop Tray Icon
                   ▲  [ Merges snapshots every 2s ]          (Aggregate Rate & Breakdown)
[Server B SSE]   ──┘
```

1. **Remote Metrics Subscriptions**:
   - For every enabled server, the local daemon maintains a background SSE subscription to `GET /api/v1/metrics/tokens?scope=fleet`.
2. **Rollup Computation**:
   - Every 2 seconds, [`TokenRateAggregator`](../crates/ah-rest-server/src/tray_metrics.rs) calculates the combined rollup:
     $$\text{activeAgents}_{\text{total}} = \text{activeAgents}_{\text{local}} + \sum_{i=1}^N \text{activeAgents}_{\text{server}_i}$$
     $$\text{tokensPerSec}_{\text{total}} = \text{tokensPerSec}_{\text{local}} + \sum_{i=1}^N \text{tokensPerSec}_{\text{server}_i}$$
3. **Multi-Server TrayActivity Frame**:
   The local daemon exposes `GET /api/v1/metrics/tokens` on loopback for the tray application. The returned [`TrayActivity`](../crates/ah-rest-server/src/tray_metrics.rs) snapshot extends `executors` to report per-server and per-executor metrics:
   ```json
   {
     "activeAgents": 4,
     "tokensPerSec": 1420.5,
     "scope": "fleet",
     "executors": [
       { "deviceName": "This Workstation (Local)", "activeAgents": 1, "tokensPerSec": 320.0, "online": true },
       { "deviceName": "Work OSS Server (Remote)", "activeAgents": 2, "tokensPerSec": 850.5, "online": true },
       { "deviceName": "Lab Server (Remote)", "activeAgents": 1, "tokensPerSec": 250.0, "online": true }
     ]
   }
   ```
4. **Fault Tolerance & Graceful Degradation**:
   - If a remote server connection drops, the local daemon does **not** fail or clear the tray icon.
   - The disconnected server is flagged with `online: false` in the breakdown, and the remaining servers and local sessions continue updating the tray normally.

---

## 4. Direct API Server Mode: Thin Client Bypass

When an operator wants to execute commands directly against a specific remote Agent Harbor instance without involving or starting a local daemon, they supply a **Direct API Base URL**:

```bash
# Query tasks directly on a remote server
ah --api-base-url https://harbor.internal.corp list

# Start a task scheduled to execute directly on remote infrastructure
ah --api-base-url https://harbor.internal.corp agent start --agent opencode --prompt "Run database migration"

# Attach interactive TUI directly to a remote session
ah --api-base-url https://harbor.internal.corp session attach <session-id>
```

> **Note on Flags & Environment Variables**: `--api-base-url <url>` is the canonical flag for this mode (matching the `AH_API_BASE_URL` environment variable, as the CLI framework automatically prepends `AH_` to options). It makes explicit that the specified endpoint is the base URL for the Agent Harbor REST API for this command. No legacy flags (`--remote-server`) are retained.

### 4.1 Thin Client Behaviors
1. **Auto-Daemonization Bypass**: The CLI detects the explicit `--api-base-url` flag. It **bypasses auto-daemonization completely**:
   - It does not search for or read `server.port` or `server.pid`.
   - It does not spawn a local `ah-server` background process.
   - It does not modify local SQLite databases or local tray state.
2. **Direct REST API Calls**: The CLI formats the request and sends HTTP REST requests directly to the remote server endpoint using `crates/ah-rest-client`.
3. **Remote Stream Rendering**:
   - For listing and query commands, the client parses JSON responses and prints formatted terminal tables.
   - For interactive sessions (`ah session attach` or interactive start), the client opens an SSE connection (`GET /api/v1/sessions/{id}/events`) and renders the interactive TUI directly from the incoming remote `SessionEvent` stream.
   - Key inputs typed in the local terminal are relayed to the remote server via `POST /api/v1/sessions/{id}/prompt`.

---

## 5. Security & Isolation in Remote Execution

1. **Authentication Options**:
   - **OSS Edition**: Token authentication via `ApiKey <key>` headers or pre-shared JWT secrets (`Bearer <token>`). Optional cooperative identity via `X-User-Id`.
   - **Commercial Platform**: Mutual TLS, OIDC, and asymmetric JWT bearer tokens.
2. **Local Sandboxing**: Enrolled executors execute untrusted code in localized sandboxes with strictly defined filesystem boundaries and egress broker policies ([`Sandboxing/`](Sandboxing/)).
3. **Workstation Sovereignty**:
   - Users control remote task acceptance via `ah server remote-tasks [enable|disable]`.
   - When disabled, the local daemon runs only locally initiated tasks and ignores remote dispatch requests.
   - User approval policies (`ApprovalPolicy::always_human` vs `auto_within_boundary`) remain enforceable locally regardless of remote dispatch origin.

---

## 6. Planned Changes & Implementation Roadmap

Implementation tracking and verification criteria for Remote Mode live in [2026-09-24-Remote-Mode.milestones.org](../milestones/2026-09-24-Remote-Mode.milestones.org).

| Feature / Component | Status | Description |
| :--- | :---: | :--- |
| **Direct API Base URL Flag (`--api-base-url`)** | 🚧 | Implement canonical `--api-base-url` (bypass local daemon; env: `AH_API_BASE_URL`). |
| **`[servers]` Configuration** | ☐ | Add multi-server TOML schema (`[servers.<name>]`) to `config.toml`, deprecating scalar `remote-server`. |
| **CLI Server Catalog Management** | ☐ | Introduce `ah servers add`, `ah servers list`, `ah servers remove` commands. |
| **OSS User Attribution** | ☐ | Support per-user API keys and `user_id` mapping in `ah-rest-server` and `ah-local-db` in single-user mode. |
| **Multi-Server Tray Aggregator** | ☐ | Update `TokenRateAggregator` in `tray_metrics.rs` to subscribe to $N$ connected servers and merge activity snapshots for the desktop tray. |
| **Tray Tooltip Breakdown** | ☐ | Extend `TrayActivity.executors` in the Electron / Tier-1 launcher to render per-server status. |

---

## 7. Related Specifications

- [`Local-Mode.md`](Local-Mode.md) — Base autonomous local architecture.
- [`Auto-Daemonization.md`](Auto-Daemonization.md) — Background daemon lifecycle, socket activation, and tray data feed.
- [`Agent-Harbor-GUI.md`](Agent-Harbor-GUI.md) — Desktop tray icon specification and `TrayActivity` contract.
- [`Executor-Enrollment.md`](Executor-Enrollment.md) — Protocol for registering and authenticating worker nodes.
- [`Fleet-Connect.md`](Fleet-Connect.md) — Cross-host networking, relay transports, and routing.
- [`Session-Lifecycle.md`](Session-Lifecycle.md) — Lifecycle events, dormancy, and delivery mechanics.
- [`REST-Service/API.md`](REST-Service/API.md) — HTTP/REST API endpoints and schemas.

