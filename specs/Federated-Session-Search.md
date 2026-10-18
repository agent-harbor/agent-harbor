---
title: Federated Session Search and Native Session Ingestion
status: Draft
last_updated: 2026-10-17
---

# Federated Session Search and Native Session Ingestion

## Summary

This specification defines **Federated Session Search** across the Agent Harbor fleet and **on-the-fly ingestion** of non-Agent-Harbor agent-native sessions. Under this design, the **local workstation node is treated symmetrically as one of the nodes that contributes search results and session files**:

- **Local Search**: When search executes locally (whether in standalone/offline mode or as part of a federated sweep), Agent Harbor searches local Agent Harbor sessions in SQLite and simultaneously scans the local machine for native session stores created by standalone developer agents (e.g. Claude Code `~/.claude/projects/`, OpenAI Codex CLI `~/.codex/sessions/`, OpenCode, Google Gemini CLI, Goose, Grok, GitHub Copilot CLI, Cursor, AntiGravity).
- **Federated Remote Search**: When connected to upstream servers, the server searches its own persistent store and simultaneously **fans out the query to all enrolled executors**, which execute the same native session search across their respective machines.

All native search hits delivered—whether originating from the local workstation or remote executors—explicitly indicate that they are **not Agent Harbor sessions** (`session_kind: "agent_native"`). When a developer inspects or views such a session in any UI surface (TUI, WebUI, CLI), Agent Harbor executes a **native-format-to-AHR converter on the fly** to stream standard `SessionEvent` records without requiring prior database migration or ingestion. Developers can **resume** or **fork** native sessions; because native sessions were run outside Agent Harbor without historical filesystem copy-on-write snapshots, forking is performed with an **explicit disclaimer** that historical workspace files cannot be rolled back to past moments in time.

## Implementation Status

| Component                                                 | Status | Notes                                                                                            |
| --------------------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------ |
| Native Format Watchers & Parsers (`ah-agents`)            | ✓      | Watchers exist for Claude Code, Codex, OpenCode, Gemini, Goose, Grok, Qwen, Copilot, AntiGravity |
| Native Session File CLI (`ah session-file`)               | ✓      | Inspect, list, convert, `ah session migrate` ([spec](Native-Session-Migration.md))               |
| Local Node Native Session Scanner                         | ☐      | Planned (Ripgrep/metadata indexer over local `~/.claude`, `~/.codex`, etc.)                      |
| Server-to-Executor Fan-out RPC                            | ☐      | Planned (`SearchNativeSessionsRequest` over executor QUIC/gRPC)                                  |
| Executor Native Session Scanner                           | ☐      | Planned (Reuses local scanner across enrolled fleet executors)                                   |
| Search Hit Classification (`session_kind`)                | ☐      | Planned (`agent_harbor` vs `agent_native` discriminant in wire types)                            |
| On-the-Fly AHR / `SessionEvent` Streaming                 | ☐      | Planned (Local or executor streams converted timeline events on demand)                          |
| Snapshotless Forking with Disclaimers                     | ☐      | Planned (CLI prompt banner and TUI/WebUI warning modal)                                          |
| Unified CLI (`ah search --sessions`, `ah session search`) | ☐      | Planned (Brokered via local resident daemon, works offline and connected)                        |
| Federated TUI & WebUI Search Integration                  | ☐      | Planned (Federated result feed with origin and native badges)                                    |

---

## 1. Goals & Non-Goals

### Goals

1. **Unified Node Architecture**: The local workstation node is architecturally symmetric to remote fleet nodes. It contributes both managed Agent Harbor sessions and unmanaged 3rd-party agent sessions discovered locally.
2. **Offline & Standalone Parity**: When running purely locally (no upstream servers configured or workstation offline), `ah search --sessions` and `ah session search` discover local agent-native sessions, stream converted events, and support resume/forking without requiring any network connectivity.
3. **Fleet-Wide Discovery**: In Connected Servers Mode, a single search query seamlessly spans the local machine, upstream server registries, and remote enrolled executors.
4. **Two-Tier Fan-Out**:
   - **Tier 1 (Client/Local Daemon → Upstream Servers & Local Node)**: Broadcast across local node provider and all configured upstream servers (`[servers.<name>]`).
   - **Tier 2 (Upstream Server → Enrolled Executors)**: Fan-out across all active enrolled executors connected to each server.
5. **Explicit Hit Classification**: Every search hit unambiguously identifies whether it is a managed Agent Harbor session (`agent_harbor`) or an unmanaged 3rd-party agent session (`agent_native`), along with its origin (`origin_node: "local"` or remote server/executor ID).
6. **On-the-Fly Conversion**: Zero-cost discovery; neither local daemons nor remote executors pre-convert historical logs into the database. Conversion to AHR / `SessionEvent`s happens dynamically only when a session is inspected, previewed, or forked.
7. **Seamless Resumption & Forking**: Any native session can be resumed in its native format or forked into an Agent Harbor supervised session.
8. **Honest Snapshot Disclaimers**: Explicitly inform the user whenever forking a native session that filesystem copy-on-write snapshots are unavailable for past turns, preventing developer confusion about workspace state.

### Non-Goals

- Retroactive filesystem snapshot creation for past events (files that changed during an unmanaged Claude Code or Codex session cannot be reconstructed post-facto without underlying OS snapshots).
- Modifying or corrupting third-party native session files during discovery or search (native session scanning must be strictly read-only).
- Replacing full-text code search (ripgrep across workspace git trees); this spec specifically addresses _conversation and session history_.

---

## 2. Architecture & Topology

```mermaid
sequenceDiagram
    autonumber
    actor Dev as Developer (CLI / TUI / WebUI)
    participant Daemon as Local Resident Daemon
    participant LocalScanner as Local Node Scanner
    participant Server as Upstream AH Server
    participant Exec as Remote Enrolled Executor

    Dev->>Daemon: ah search --sessions "database migration retry"
    par Tier 1: Local Node & Upstream Servers Fan-Out
        Daemon->>Daemon: Query local SQLite (Agent Harbor sessions)
        Daemon->>LocalScanner: Scan local workstation (~/.claude, ~/.codex, etc.)
        Daemon->>Server: GET /api/v1/search/sessions?q=database+migration+retry
    end
    par Tier 2: Server to Remote Executors Fan-Out
        Server->>Server: Search server database (Agent Harbor sessions)
        Server->>Exec: RPC SearchNativeSessionsRequest(query)
    end
    Exec->>Exec: Scan remote executor (~/.claude, ~/.codex, etc.)
    LocalScanner-->>Daemon: Local Native Hits ([HitLocal (native:claude)])
    Exec-->>Server: SearchNativeSessionsResponse([HitRemote (native:codex)])
    Server-->>Daemon: Merged Server Results ([Server AH Sessions, HitRemote])
    Daemon-->>Dev: Unified Ranked Hits (Local AH + Local Native + Server AH + Remote Native)

    opt Inspect or View Session
        alt Session is Local Native
            Dev->>Daemon: ah session inspect <hit-local-id>
            Daemon->>LocalScanner: Convert local native file -> AHR / SessionEvents on the fly
            Daemon-->>Dev: Render Session Viewer / Timeline
        else Session is Remote Native
            Dev->>Daemon: ah session inspect <hit-remote-id>
            Daemon->>Server: GET /api/v1/sessions/<hit-remote-id>/events
            Server->>Exec: RPC StreamNativeSessionEvents(hit.path)
            Exec->>Exec: Convert native JSONL -> AHR / SessionEvents on the fly
            Exec-->>Server: Stream<SessionEvent>
            Server-->>Daemon: Stream<SessionEvent>
            Daemon-->>Dev: Render Session Viewer / Timeline
        end
    end

    opt Fork Session
        Dev->>Daemon: ah session fork <hit-id>
        Dev-->>Dev: Display Snapshotless Disclaimer Banner & Confirm
        Daemon->>Daemon: Provision child session starting from converted events
    end
```

### 2.1 Unified Node Model: Local Node Symmetry

Agent Harbor models the **local developer workstation as just another node** in the system:

1. **Node Equality**: The local workstation node runs the same discovery and conversion abstractions that remote executors execute.
2. **Dual-Store Contribution**: Like any other node or executor, the workstation contributes:
   - **First-class Agent Harbor sessions** (managed via local SQLite and AgentHarborFS).
   - **Third-party agent-native sessions** created by standalone developer agents running directly in developer terminal windows (Claude Code `~/.claude/projects/`, Codex `~/.codex/sessions/`, OpenCode, Goose, etc.).
3. **Offline / Standalone Operation**:
   - When no upstream servers are configured or the developer's laptop is disconnected from the network, `ah search --sessions` operates purely against the local node.
   - It seamlessly surfaces both local Agent Harbor sessions and local third-party native sessions.
   - On-the-fly conversion and snapshotless forking work completely offline on the local node.
4. **Federated Aggregation**: When upstream servers are connected, the local daemon aggregates the local node's search results with results received from remote servers and their executors into a single unified list.

---

## 3. Two-Tier Search Fan-Out Protocol & Asynchronous Streaming Delivery

### 3.1 Asynchronous Streaming Architecture

Search results are delivered **asynchronously with streaming** as soon as they are ready:

1. **Zero Wait for Slowest Node**: The search sweep does not block waiting for the slowest executor or disk scan to complete. Hits are dispatched over the wire immediately as each provider produces them.
2. **Immediate Progressive UI Population**:
   - The TUI filter bar and WebUI results view subscribe to the search stream.
   - As hits arrive, they are instantly inserted into the live results page with visual badges (`[Local Native: Claude]`, `[Remote: Codex @ worker-3]`, `[Local: Agent Harbor]`).
   - The UI re-sorts and updates the result list smoothly while displaying a subtle progress indicator showing how many nodes have reported in.
3. **Transport Protocol**:
   - HTTP endpoint `/api/v1/search/sessions` supports Server-Sent Events (SSE, `text/event-stream`) and Chunked Newline-Delimited JSON (`application/x-ndjson`).
   - Event types:
     - `event: hit` — Emitted whenever a node (local scanner, local AH index, or remote executor) finds a matching session.
     - `event: progress` — Emitted when an individual node completes its search (e.g. `{"node": "local", "status": "completed", "duration_ms": 12}`).
     - `event: done` — Emitted when all nodes (Tier 1 and Tier 2) have completed or reached their timeout deadline.

```http
GET /api/v1/search/sessions?q=<query>&stream=true&include_native=true HTTP/1.1
Host: local-daemon
Accept: text/event-stream

event: hit
data: {"session_kind":"agent_harbor","session_id":"ses-01924b1f","title":"Database migration fix","origin_node":"local","score":0.95,...}

event: hit
data: {"session_kind":"agent_native","session_id":"claude-prj-abc","source_agent":"claude-code","title":"Fix websocket retry","origin_node":"local",...}

event: hit
data: {"session_kind":"agent_native","session_id":"codex-20260924","source_agent":"codex","title":"Refactor router","origin_node":"exec-gpu-01","origin_server":"prod-east",...}

event: done
data: {"total_hits":3,"completed_nodes":4,"timed_out_nodes":0,"elapsed_ms":142}
```

### 3.2 Tier 1: Client / Local Daemon to Local Node & Upstream Servers

The developer issues a search from the CLI (`ah search --sessions <query>`, `ah session search <query>`, `ah threads search <query>`), the TUI filter bar, Slint UI, or WebUI. The request travels to the local resident daemon via the Unix domain socket, named pipe, or local REST endpoint.

The local daemon initiates parallel streaming searches across:

1. **Local Node Provider**:
   - **Unified Encrypted AH Session & Chat History Search (`EncryptedChatHistoryStore`)**: Queries both local Agent Harbor **coding sessions** (`SessionKind::Coding`, indexed from `.ahr` recordings and supervised tasks) and **chat sessions** (`SessionKind::Chat`, interactive human chats, backfilled web threads from ChatGPT/Claude/Gemini/Grok, and `ah ask` consultations) using the HMAC-SHA-256 blind token/trigram index (`chat_blind_index`), encrypted warm BM25 snapshot (`chat_fts_snapshots`), and optional `ah-semantic-index` vector embeddings (see [`Encrypted-Chat-History-Database.md`](./Encrypted-Chat-History-Database.md)), with `SessionKindFilter` (`All | Coding | Chat`) and `ChatOriginFilter` (`HumanOnly | AgentAskOnly | All`).
   - **Local Native Scanner**: Runs format-optimized scans across the local workstation's filesystem (`~/.claude/projects`, `~/.codex/sessions`, Goose SQLite, OpenCode multi-file, etc.).
2. **Upstream Servers**:
   - Every connected upstream server in parallel over persistent HTTP/2 or HTTP/3 streaming connections (`GET /api/v1/search/sessions?stream=true`).

### 3.3 Tier 2: Server to Enrolled Executors

When an Agent Harbor server receives a session search request, it executes two concurrent operations:

1. Queries its central database and optional search indices (FTS5 / semantic embeddings) for registered Agent Harbor sessions, streaming hits immediately.
2. Fans out the search to **all actively connected executors** via the existing control-plane RPC multiplexer:

```protobuf
message SearchNativeSessionsRequest {
  string query = 1;
  repeated string agent_types = 2; // e.g. ["claude-code", "codex", "opencode"]
  repeated string workspace_roots = 3; // optional scope restrictions
  uint32 limit = 4; // default 20 per executor
  uint32 timeout_ms = 5; // default 3000 ms
}

message SearchNativeSessionsResponse {
  string executor_id = 1;
  string hostname = 2;
  repeated NativeSessionSearchHit hits = 3;
  bool truncated = 4;
}
```

As each executor finishes or streams back hits, the server immediately forwards them to the downstream local daemon stream without waiting for other executors. If an individual executor is slow or fails to respond within `timeout_ms`, the server logs a warning, skips that executor, and completes the stream without failing the developer's search.

---

## 4. Node Agent-Native Session Discovery (Local Workstation & Remote Executors)

Every node in Agent Harbor—whether the local developer workstation running the local resident daemon or a remote enrolled executor running `ah server enrollment-agent`—executes the exact same native discovery logic:

| Agent Software         | Standard Discovery Locations                                                      | Format        |
| ---------------------- | --------------------------------------------------------------------------------- | ------------- |
| **Claude Code**        | `~/.claude/projects/*/session.jsonl`<br>`<repo>/.claude/projects/*/session.jsonl` | JSONL events  |
| **OpenAI Codex CLI**   | `~/.codex/sessions/*.jsonl`<br>`~/.codex/history.jsonl`                           | JSONL records |
| **OpenCode**           | `~/.local/share/opencode/opencode.db`<br>`~/.opencode/sessions/*.json`            | SQLite / JSON |
| **Google Gemini CLI**  | `~/.gemini/sessions/*.json`<br>`~/.gemini/history/`                               | JSON          |
| **Goose**              | `~/.local/share/goose/sessions/*.jsonl`<br>`~/.config/goose/sessions/`            | JSONL         |
| **Grok (xAI)**         | `~/.grok/sessions/*.jsonl`                                                        | JSONL         |
| **Qwen Code**          | `~/.qwen/sessions/*.jsonl`                                                        | JSONL         |
| **GitHub Copilot CLI** | `~/.copilot/session-state/*.json`                                                 | JSON          |
| **AntiGravity**        | `~/.gemini/antigravity{,-cli}/brain/*/…/transcript{_full,}.jsonl`                 | JSONL         |
| **Cursor CLI**         | `~/.cursor/sessions/`<br>`<repo>/.cursor/`                                        | JSON          |

### 4.1 Format-Optimized Search Strategies

Local search (and executor search) is tailored to the exact storage format of each agent to achieve maximum performance and minimum latency:

1. **Goose (SQLite / WAL)**:
   - Modern Goose stores sessions in `<goose-dir>/sessions.db`.
   - Instead of loading files into memory, Agent Harbor executes a direct read-only query against the SQLite database:
     `SELECT session_id, message_text, created_at FROM messages WHERE message_text LIKE '%<query>%' ORDER BY created_at DESC LIMIT 20;`
   - If SQLite FTS is enabled in Goose's database, full-text match queries (`MATCH`) are executed.
   - For legacy Goose installations, it scans `YYYYMMDD_HHMMSS.jsonl` files.
2. **OpenCode (Multi-file & SQLite Storage)**:
   - OpenCode 1.1.x stores session metadata in `storage/session/{projectID}/ses_*.json` and parts/turns in `storage/part/` or SQLite `opencode.db`.
   - The scanner checks `opencode.db` via direct indexed SQL, or performs directory-bounded ripgrep scans over `storage/part/` correlated back to the session JSON via `sessionID`.
3. **Claude Code & OpenAI Codex (Streaming JSONL)**:
   - Scans `~/.claude/projects/*/*.jsonl` and `~/.codex/sessions/**/*.jsonl`.
   - Uses a memory-mapped, buffer-efficient line scanner that targets `"text"`, `"content"`, `"name"`, and `"prompt"` JSON properties.
   - Fast short-circuit: stops evaluating a line once a match is found and extracts snippet context.
4. **AntiGravity Transcripts**:
   - Scans `<root>/brain/*/.system_generated/logs/transcript.jsonl` under both data roots, `~/.gemini/antigravity` (written with `--app_data_dir=antigravity`) and `~/.gemini/antigravity-cli` (where `brain/<id>` may be a symlink into the former), reporting each conversation once.
   - Reads compact `transcript.jsonl` matching user turns and planner responses, reading `transcript_full.jsonl` only when hit snippets require expansion. Conversion, inspection and migration always resolve to `transcript_full.jsonl` when it exists, since `transcript.jsonl` elides long fields ([Native-Session-Migration.md](Native-Session-Migration.md) R1).
5. **Gemini CLI, GitHub Copilot, Cursor (JSON)**:
   - Scans session files in `~/.gemini/history/`, `~/.copilot/session-state/`, `~/.cursor/sessions/`.
   - Targets message arrays and user interaction objects.

### 4.2 Agent Harbor Unified Encrypted Session & Chat History Index

For managed Agent Harbor coding sessions and chat conversations, local search uses the **Unified Encrypted Session & Chat History Index** (`crates/ah-local-db/src/chat_history.rs`, specified in [`Encrypted-Chat-History-Database.md`](./Encrypted-Chat-History-Database.md)):

1. **HMAC-SHA-256 Blind Index + Encrypted BM25 Ranking (`chat_sessions`, `chat_blind_index`, `chat_fts_snapshots`)**: Both coding sessions (`SessionKind::Coding`, populated from `.ahr` recordings and `SessionStore`) and chat sessions (`SessionKind::Chat`, populated from interactive chats, backfilled web threads, and `ah ask`) are `zstd`-compressed and sealed with key-committing AEAD (`AES-256-GCM` / `XChaCha20-Poly1305`) at rest, indexed via 128-bit keyed HMAC-SHA-256 word and trigram tokens (`K_idx`), and ranked with BM25 in memory after AEAD verification. Callers can filter by `SessionKindFilter` (`All`, `Coding`, `Chat`) and `ChatOriginFilter` (`HumanOnly`, `AgentAskOnly`, `All`).
2. **Semantic Vector Index**: When `ah-semantic-index` is enabled (see `specs/Semantic-Index.md`), semantic embeddings match conceptual queries (e.g. "auth failure retry loop") even when exact keywords differ, with vector shards sealed under `K_fts` at rest.
3. **Graceful Fallback**: If encrypted index snapshots are cold, Tier 1 (`chat_blind_index`) narrows candidates in $O(1)$ B-tree lookups and Tier 2 decrypts only matching candidate rows alongside standard `sessions` metadata.

---

## 5. Hit Classification & Data Schema

All search results returned to clients adhere to a unified schema with an explicit `session_kind` discriminant. Local hits carry `origin_node: "local"`:

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "session_kind", rename_all = "snake_case")]
pub enum SessionSearchHit {
    /// Native Agent Harbor session managed with full supervision
    AgentHarbor {
        session_id: String,
        task_id: Option<String>,
        title: String,
        origin_node: String,          // "local" or executor ID
        origin_server: Option<String>,// None for local, Some("work-server") for remote
        agent_type: String,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
        matched_snippet: String,
        score: f32,
        has_filesystem_snapshots: bool, // true
    },
    /// Discovered 3rd-party agent session running outside Agent Harbor
    AgentNative {
        session_id: String,
        source_agent: AgentType,      // ClaudeCode, Codex, OpenCode, etc.
        title: String,
        origin_node: String,          // "local" or executor ID
        origin_server: Option<String>,// None for local, Some("work-server") for remote
        node_hostname: String,
        native_file_path: String,
        working_directory: Option<String>,
        created_at: Option<DateTime<Utc>>,
        updated_at: DateTime<Utc>,
        matched_snippet: String,
        score: f32,
        has_filesystem_snapshots: bool, // false
        resumable: bool,               // true
        forkable: bool,                // true
    },
}
```

### JSON Representation

```json
{
  "session_kind": "agent_native",
  "session_id": "claude-project-alpha-7f8e9a",
  "source_agent": "claude-code",
  "title": "Fix memory leak in websocket listener",
  "origin_node": "local",
  "origin_server": null,
  "node_hostname": "developer-laptop.local",
  "native_file_path": "/Users/developer/.claude/projects/-work-repo/session.jsonl",
  "working_directory": "/Users/developer/work/repo",
  "created_at": "2026-09-24T14:10:00Z",
  "updated_at": "2026-09-25T09:15:22Z",
  "matched_snippet": "User: Please investigate the database migration retry loop failure in...",
  "score": 0.88,
  "has_filesystem_snapshots": false,
  "resumable": true,
  "forkable": true
}
```

---

## 6. On-The-Fly AHR / `SessionEvent` Conversion Pipeline

When a developer clicks or inspects an `agent_native` session hit, Agent Harbor does **not** perform an expensive persistent database import. Instead, it streams converted events **on the fly**:

```
[Native Session File on Local Workstation OR Remote Executor]
         │ (e.g. ~/.claude/.../session.jsonl)
         ▼
[SessionFileWatcher / Parser] (ah-agents)
         │ Emits ObservedEventTimeline
         ▼
[AhrWriter / SessionEvent Adapter]
         │ Produces SessionEvent stream
         ▼
[Local Resident Pipeline]  OR  [Executor RPC QUIC Transport]
         │                                   │
         │                                   ▼
         │                         [Server REST / SSE Proxy]
         │                                   │
         └─────────────────┬─────────────────┘
                           ▼
                 [Local Resident Daemon]
                           │
                           ▼
                 [UI View / Timeline] (Fully populated!)
```

### Conversion Mechanics & Existing Code Reuse

The on-the-fly streaming pipeline reuses Agent Harbor's battle-tested session conversion and watcher infrastructure rather than reimplementing parsers:

1. **Watcher Re-use (`crates/ah-agents/src/session_watchers/`)**:
   - The node (local resident daemon or executor) uses `ah_agents::session_watchers::create_watcher_for_path(&path)` to automatically detect the agent format and instantiate the corresponding parser:
     - `ClaudeCodeSessionWatcher` (`claude_code.rs`)
     - `CodexSessionWatcher` (`codex.rs`)
     - `GooseSessionWatcher` (`goose.rs`)
     - `OpenCodeSessionWatcher` (`opencode.rs`)
     - `GrokSessionWatcher` (`grok.rs`)
     - `GeminiSessionWatcher` (`gemini.rs`)
     - `QwenSessionWatcher` (`qwen.rs`)
     - `CopilotSessionWatcher` (`copilot.rs`)
     - `AntiGravitySessionWatcher` (`agy.rs`)
2. **Timeline Generation (`crates/ah-cli/src/session_file_cmd.rs`)**:
   - Reuses `read_native_session` and `events_to_timeline` to translate parsed `SessionFileEvent` streams into unified `ObservedEventTimeline` records (`UserMessage`, `AgentMessage`, `ToolExecution`, `TerminalCommand`, `FileModification`).
   - For AHR generation, `write_timeline_to_ahr` formats the timeline into canonical AHR byte records verified by `tests/e2e-tests/acp-client-runs-scenario/tests/session_format_roundtrip.rs`.
3. **Streaming Wire Format**: As events are parsed, `rest_session_event_to_observed_kind` / `SessionEvent` records are streamed over a multiplexed QUIC/gRPC channel or SSE stream to the requesting client.
4. **Client Rendering**: The TUI (`crates/ah-tui/src/viewer.rs`), WebUI session timeline component, and CLI (`ah session inspect`) receive standard `SessionEvent` payloads, rendering syntax-highlighted code blocks, tool executions, and diffs identically to first-class Agent Harbor sessions.

---

## 7. Resuming & Forking Semantics

Native sessions discovered on either the local workstation or remote executors support two continuation operations:

### 7.1 Resuming (`ah session resume <id>`)

- **Execution Routing**:
  - If the native session is **local** (`origin_node: "local"`), the local daemon resumes the session directly on the developer's workstation.
  - If the native session is **remote**, the resume request is routed over the server's control plane to the target executor hosting the file.
- **Native Context Continuation**:
  - If the native tool CLI (e.g. `claude`, `codex`) is installed on the node, Agent Harbor invokes the agent with the existing project/session directory (`claude --resume` or `codex resume <session-id>`).
  - The agent process is wrapped by Agent Harbor's supervisor (`ah agent record`) so that all _subsequent_ turns are captured into Agent Harbor AHR and streamed to the fleet.

### 7.2 Forking (`ah session fork <id>` / `ah session branch <id>`)

Developers can branch or fork a native session (local or remote) to explore an alternate solution or switch agent software (e.g. branching a Claude Code session into a Codex session).

Because native sessions were executed without Agent Harbor's copy-on-write filesystem layer (AgentHarborFS / ZFS / Btrfs snapshots), historical file states at intermediate turns **do not exist**.

#### Mandatory Disclaimer Policy

Whenever an `agent_native` session is forked, the system MUST enforce an explicit warning:

> **⚠️ Warning: Forking Native Agent Session Without Filesystem Snapshots**
>
> This session was originated outside Agent Harbor by **Claude Code** (`exec-linux-fast-01`).
>
> - **Conversation History**: Full conversation turns, prompts, and tool outputs will be imported and preserved in the new child session.
> - **Filesystem State**: Workspace files **cannot be restored** to the exact historical moment of the fork point. The new session will use the current files present on the target workspace.
> - **Subsequent Snapshots**: All future operations in this new child session will have complete Agent Harbor filesystem snapshots and AHR recordings.

#### CLI Confirmation

```bash
$ ah session fork claude-project-alpha-7f8e9a --agent codex
⚠️  WARNING: Forking from an external native agent session (Claude Code).
Historical filesystem snapshots are unavailable; the current workspace state will be used.

Do you want to proceed? [y/N]: y
✓ Forked session created: session-01924b1f-7c42 (Codex on exec-linux-fast-01)
```

For non-interactive scripts and CI workflows, the disclaimer can be acknowledged using `--yes` / `-y` or `--no-snapshot-warning`.

#### TUI & WebUI Modal

In the TUI and WebUI, clicking **Fork** or pressing `F` on an `agent_native` task card opens a modal dialog featuring an amber caution icon, explaining the snapshotless condition, with `[Proceed with Fork]` and `[Cancel]` buttons.

---

## 8. CLI Surface Specifications

### 8.1 `ah search --sessions`

```text
ah search --sessions [OPTIONS] <QUERY>

DESCRIPTION
  Search across all Agent Harbor and agent-native sessions across the local
  machine, connected upstream servers, and enrolled executors.

OPTIONS
  --agent <AGENT>            Filter by agent type (e.g. claude-code, codex, opencode)
  --server <NAME|all>        Target specific upstream server (default: all)
  --executor <NAME|all>      Target specific executor (default: all)
  --include-native <BOOL>    Include external agent-native sessions (default: true)
  --limit <N>                Maximum results to return (default: 20)
  --format <text|json>       Output format (default: text)
  --timeout <SECS>           Search timeout per executor in seconds (default: 3)
```

#### Example Output

```text
$ ah search --sessions "migration retry"

RESULTS (3 hits across 1 server, 2 executors):

[server:work / native:claude]  claude-project-alpha-7f8e9a
  Title:     Fix memory leak in websocket listener
  Executor:  exec-linux-fast-01 (/home/developer/.claude/projects/-work-repo)
  Updated:   2026-09-25 09:15:22 UTC
  Matched:   ...investigate the database migration retry loop failure in...
  Snapshots: NONE (native external session)

[local / harbor]               session-019249ea-11bc
  Title:     Postgres migration step 4 retry mechanism
  Executor:  localhost
  Updated:   2026-09-24 18:30:00 UTC
  Matched:   ...added retry logic to migration script runner...
  Snapshots: AVAILABLE (AgentHarborFS)

[server:work / native:codex]   codex-session-bb34a9
  Title:     Migration benchmark harness
  Executor:  build-box-02 (/var/lib/codex/sessions)
  Updated:   2026-09-23 11:04:12 UTC
  Matched:   ...benchmark migration retry interval under load...
  Snapshots: NONE (native external session)
```

### 8.2 `ah session search`

`ah session search <QUERY>` is provided as a direct subcommand alias for `ah search --sessions <QUERY>`, ensuring natural discoverability within the session management hierarchy.

---

## 9. Cross-References

- [`Remote-Mode.md`](Remote-Mode.md) — Persistent server connection pool and federated daemon architecture.
- [`Auto-Daemonization.md`](Auto-Daemonization.md) — Fleet reconciliation and executor enrollment.
- [`Executor-Enrollment.md`](Executor-Enrollment.md) — Secure server-to-executor communication channels.
- [`Semantic-Index.md`](Semantic-Index.md) — Semantic and BM25 document indexing.
- [`TUI-PRD.md`](TUI-PRD.md) — Terminal UI dashboard and federated search bar.
- [`CLI/search.md`](CLI/search.md) — CLI specification for `ah search`.
- [`CLI/session.md`](CLI/session.md) — CLI specification for `ah session` lifecycle.
- [`milestones/2026-09-25-Federated-Session-Search.milestones.org`](../milestones/2026-09-25-Federated-Session-Search.milestones.org) — Execution milestones.
