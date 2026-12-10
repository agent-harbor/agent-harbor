---
title: Local Mode Architecture
status: Implemented
last_updated: 2026-11-21
---

# Local Mode Architecture

## 1. Overview

**Local Mode** is the default operating model of Agent Harbor. When a user runs `ah` commands on their workstation, Agent Harbor executes entirely within the boundary of the local machine. It provides a complete, autonomous development environment for coding agents with zero external dependencies, supporting offline operation, hermetic sandboxing, instant state persistence, and real-time observability.

The cornerstone of Local Mode is **auto-daemonization** ([`Auto-Daemonization.md`](Auto-Daemonization.md)): any client invocation (`ah agent start`, `ah list`, `ah tui`, etc.) transparently verifies or launches a background daemon (`ah-server`). All concurrent client interactions—CLI invocations, TUI dashboards, browser WebUIs, and IDE extensions—interact with this single local daemon instance over local IPC and REST endpoints.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                             Local Workstation                               │
│                                                                             │
│  ┌────────────┐   ┌────────────┐   ┌────────────┐   ┌────────────────────┐  │
│  │   ah CLI   │   │   ah TUI   │   │   WebUI    │   │   IDE Extension    │  │
│  └──────┬─────┘   └──────┬─────┘   └──────┬─────┘   └─────────┬──────────┘  │
│         │                │                │                   │             │
│         ▼                ▼                ▼                   ▼             │
│  ┌───────────────────────────────────────────────────────────────────────┐  │
│  │                    Local Daemon (`ah-server`)                         │  │
│  │                                                                       │  │
│  │  ┌──────────────────┐  ┌──────────────────┐  ┌─────────────────────┐  │  │
│  │  │ Local Task/      │  │ Domain Event Bus │  │ SQLite Database     │  │  │
│  │  │ Session Manager  │  │ (SessionEvent)   │  │ (state.db in WAL)   │  │  │
│  │  └────────┬─────────┘  └────────┬─────────┘  └──────────┬──────────┘  │  │
│  │           │                     │                       │             │  │
│  │           ▼                     ▼                       ▼             │  │
│  │  ┌──────────────────┐  ┌──────────────────┐  ┌─────────────────────┐  │  │
│  │  │ Local Executors  │  │ Recordings Engine│  │ Local Filesystem     │  │  │
│  │  │ (PTY / ACP)      │  │ (events.ahr)     │  │ (AgentHarborFS)     │  │  │
│  │  └────────┬─────────┘  └──────────────────┘  └─────────────────────┘  │  │
│  └───────────┼───────────────────────────────────────────────────────────┘  │
│              │                                                              │
│              ▼ (Sandboxed Subprocess)                                       │
│  ┌───────────────────────────────────────────────────────────────────────┐  │
│  │                Coding Agent (Claude, Codex, OpenCode, …)              │  │
│  └───────────────────────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Core Principles & Guarantees

1. **Zero External Dependencies**: Local Mode operates fully offline. Task initialization, execution, tool calling, checkpointing, and replay require no internet access or external coordinator.
2. **Transparent Auto-Daemonization**: Users never need to manually start, stop, or configure background services. The CLI discovers the daemon via ephemeral discovery files (`.ah/server.port` or `~/.agent-harbor/server.port`) and spawns one in milliseconds if absent.
3. **Multi-Client Concurrency**: Multiple terminals, TUIs, IDEs, and browser windows can attach to the same session simultaneously without conflict. The local daemon acts as the single source of truth.
4. **Complete Durable Provenance**: Every turn, tool invocation, PTY byte, and lifecycle state change is immediately captured to local SQLite and compressed `.ahr` append-only files.
5. **Hermetic Sandboxing**: Agents run inside OS-native isolation mechanisms (FUSE/AgentHarborFS, landlock/seccomp on Linux, sandbox-exec on macOS, Detours/job objects on Windows) to safeguard the user's workstation.

---

## 3. Subsystem Architecture

### 3.1 Daemon Lifecycle & Discovery

- **Binary**: `ah-server` (built from `crates/ah-server` and `crates/ah-rest-server`).
- **Discovery Artifacts**:
  - `server.port`: Contains the local loopback TCP port (e.g. `127.0.0.1:41235`).
  - `server.pid`: Stores the daemon process ID for liveness verification and stale detection.
  - `daemon.sock`: Optional Unix domain socket path for low-latency local IPC.
- **Port Allocation**: Dynamic ephemeral port binding prevents conflicts with other development services on the workstation.
- **Shutdown & Idling**: Daemons can run persistently or auto-terminate after a configurable idle period if no active sessions or clients exist.

### 3.2 State Persistence (SQLite)

Local Mode persists metadata in an embedded SQLite database (`state.db`) located within the workspace directory (`.ah/state.db`) or user home (`~/.agent-harbor/state.db`):

- **WAL Mode Enabled**: Write-Ahead Logging (`PRAGMA journal_mode=WAL;`) ensures high-concurrency read access for multiple clients while the daemon commits state changes.
- **Managed Tables**:
  - `tasks`: Task definitions, status, targets, and spend ceilings.
  - `sessions`: Session instances, execution handles, and liveness states (`Live`, `Dormant`, `Resuming`).
  - `recordings_index`: Catalog of session recording files, event counts, byte sizes, and timestamps.
  - `history.sqlite` (`conversations` with its `conversations_words`/`conversations_subs` FTS5 indexes, `history_sync_cursors`): the unified encrypted session & chat history store, a separate SQLCipher page-encrypted database beside `daemon.sqlite` (SDS3). Every page, including the FTS5 shadow tables and the WAL, is encrypted; payloads stay `zstd`-compressed. SQLite FTS5 (`unicode61` words, `trigram` substrings, `bm25()` with a title weight) replaces the former `chat_blind_index` and in-memory BM25 snapshot. It covers both coding sessions (`session_kind = 'coding'`) and interactive/backfilled chat sessions (`session_kind = 'chat'`; see [`Encrypted-Chat-History-Database.md`](Encrypted-Chat-History-Database.md)). `daemon.sqlite` itself is SQLCipher-encrypted with a separate daemon key. Status (2026-11-17): this is the SDS3 design; the store, its migration and the keyed `daemon.sqlite` open are built and tested on Linux, but the daemon still keeps the history in `daemon.sqlite` (`chat_sessions`, row-encrypted) and opens `daemon.sqlite` unkeyed until the cutover questions in [`Encrypted-Chat-History-Database.md`](Encrypted-Chat-History-Database.md) § "Page-level encryption of the history database (SDS2, SDS3)" and § "Encrypting `daemon.sqlite` (SDS3)" are settled.
  - `credentials`: Local encrypted credentials and API tokens.
  - `suggestions`: Pending and resolved agent suggestions and human answers.

See [`State-Persistence.md`](State-Persistence.md) for full schema details.

### 3.3 Domain Event Bus

All runtime activity within the local daemon flows through a unified in-memory event bus:

- **Event Type**: [`SessionEvent`](Session-Events.md) (defined canonically in `ah-domain-types`).
- **Traits**: Producers implement `AgentActivitySource<Event = SessionEvent>`, and consumers implement `AgentActivitySink<Event = SessionEvent>`.
- **Fan-Out**:
  - **TUI & CLI Subscribers**: Receive events directly or via lightweight local IPC pipes.
  - **REST API Subscribers**: Stream events via Server-Sent Events (`GET /api/v1/sessions/{id}/events`).
  - **Storage Sink**: Commits events to `.ahr` files.

### 3.4 Recording Engine (`ah-recorder`)

Every local session is recorded with byte-perfect fidelity. ☐ Recordings are not yet encrypted at rest ([Encrypted-Chat-History-Database.md § Known Defects](Encrypted-Chat-History-Database.md#known-defects) 6):

- **Session Event Log**: Stored at `<recordings_dir>/<session_id>/events.ahr`.
- **Raw PTY Stream**: Stored at `<recordings_dir>/<session_id>/recording.ahr` (compressed via Brotli into `AHRC` blocks; the `AHRE` envelope meant to seal it at rest is not wired, and readers pass a plain `AHRC` file through).
- **Index Synchronization & Unified Search**: The daemon updates `recordings_index` in SQLite upon frame ingestion and indexes normalized prompts, turns, and command summaries into `EncryptedChatHistoryStore` (`session_kind = 'coding'`), enabling fast session hydration and unified keyword search across coding and chat sessions.

See [`ah-agent-record.md`](ah-agent-record.md) and [`Encrypted-Chat-History-Database.md`](Encrypted-Chat-History-Database.md) for recording and encryption details.

### 3.5 Local Agent Execution

The daemon launches and supervises agent processes locally:

- **PTY Execution**: Via `PtyRunningAgent` for terminal-based CLIs (e.g. Claude Code, Codex CLI). Output is parsed through an in-memory `vt100` parser to recognize prompts, tool outputs, and blocking questions.
- **ACP Execution**: Via `AcpAgentSession` for agents natively supporting the Agent Client Protocol (e.g. OpenCode, Goose).
- **Session Continuation**: When a dormant session receives input via `POST /api/v1/sessions/{id}/prompt` or `POST /api/v1/sessions/{id}/deliver`, the local daemon materializes a new agent process, restores filesystem state, and replays history smoothly.

### 3.6 Repository State Fetcher (◐ In progress)

The daemon keeps a model of the remote state of the workspace's repositories (branches, tips, default branch, when each was last confirmed), refreshed by periodic fetching and published to the features that need it (badge merge detection, the workspace feed, starting-point staleness):

- **On by default**: active remotes every 5 minutes, dormant ones hourly, with the user's own git credentials and never a prompt; an unusable credential or SSH agent is reported as `auth_required`.
- **Mirrors, not checkouts**: remotes are fetched into daemon-owned bare mirrors (or the user's Reprobuild clone caches, when configured); the user's checkouts are never written.
- **Local data**: the model and the mirrors stay on the machine; rounds do not count as daemon activity for idle shutdown.

See [`Repository-State-Fetcher.md`](Repository-State-Fetcher.md).

---

## 4. CLI Interaction in Local Mode

In Local Mode, CLI commands communicate with the local daemon transparently:

```bash
# Launch a coding task (spawns daemon if not running, creates task, opens TUI)
ah agent start --agent opencode --prompt "Refactor user authentication"

# List tasks managed by the local daemon
ah list

# Inspect session status
ah session status <session-id>

# Replay an existing session recording locally
ah agent replay <session-id>
```

When commands run, the client checks for the local port file:

1. If present and responsive, client sends REST API request to `http://127.0.0.1:<port>`.
2. If missing or unresponsive, client launches `ah server --daemonize`, awaits the port file creation, and proceeds.

---

## 5. Transition to Connected / Remote Execution

Local Mode represents the baseline execution environment. A local daemon can seamlessly expand its operational capabilities without changing its local storage or execution model:

- **Enrolled Execution**: When `ah login <server>` is run, the local daemon authenticates with one or more remote servers and acts as an executor on their behalf.
- **Explicit Remote Mode**: When invoked with `--remote-server <url>`, the CLI bypasses the local daemon entirely and operates as a thin client against the specified remote server.

See [`Remote-Mode.md`](Remote-Mode.md) for details on multi-server enrollment and remote execution.

---

## 6. Related Specifications

- [`Auto-Daemonization.md`](Auto-Daemonization.md) — Spawning, socket discovery, and resident lifecycle.
- [`State-Persistence.md`](State-Persistence.md) — Local SQLite schema and migration management.
- [`Session-Lifecycle.md`](Session-Lifecycle.md) — `Session` abstraction, liveness, and delivery.
- [`Session-Events.md`](Session-Events.md) — Unified event bus and `SessionEvent` variants.
- [`ah-agent-record.md`](ah-agent-record.md) — PTY and event stream persistence.
- [`Remote-Mode.md`](Remote-Mode.md) — Connected enrollment and thin-client remote execution.
- [`Repository-State-Fetcher.md`](Repository-State-Fetcher.md) — Periodic fetching and the model of the workspace's remotes (planned).
