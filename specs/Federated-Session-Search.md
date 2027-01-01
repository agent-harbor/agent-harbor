---
title: Federated Session Search and Native Session Ingestion
status: Draft
last_updated: 2026-12-08
---

# Federated Session Search and Native Session Ingestion

## Summary

This specification defines **Federated Session Search** across the Agent Harbor fleet and **on-the-fly ingestion** of non-Agent-Harbor agent-native sessions. Under this design, the **local workstation node is treated symmetrically as one of the nodes that contributes search results and session files**:

- **Local Search**: When search executes locally (whether in standalone/offline mode or as part of a federated sweep), Agent Harbor searches local Agent Harbor sessions in SQLite and simultaneously scans the local machine for native session stores created by standalone developer agents (e.g. Claude Code `~/.claude/projects/`, OpenAI Codex CLI `~/.codex/sessions/`, OpenCode, Google Gemini CLI, Goose, Grok, GitHub Copilot CLI, Cursor, AntiGravity).
- **Federated Remote Search**: When connected to upstream servers, the server searches its own persistent store and simultaneously **fans out the query to the enrolled executors that the caller may search** (§3.3), which execute the same native session search across their respective machines.

All native search hits delivered—whether originating from the local workstation or remote executors—explicitly indicate that they are **not Agent Harbor sessions** (`session_kind: "agent_native"`). When a developer inspects or views such a session in any UI surface (TUI, WebUI, CLI), Agent Harbor executes a **native-format-to-AHR converter on the fly** to stream standard `SessionEvent` records without requiring prior database migration or ingestion. Developers can **fork** any native session and **resume** one whose agent can resume it in place; because native sessions were run outside Agent Harbor without historical filesystem copy-on-write snapshots, forking is performed with an **explicit disclaimer** that historical workspace files cannot be rolled back to past moments in time.

## Implementation Status

| Component                                                 | Status | Notes                                                                                                                           |
| --------------------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------- |
| Native Format Watchers & Parsers (`ah-agents`)            | ✓      | Watchers exist for Claude Code, Codex, OpenCode, Gemini, Goose, Grok, Qwen, Copilot, AntiGravity                                |
| Native Session File CLI (`ah session-file`)               | ✓      | Inspect, list, convert, `ah session migrate` ([spec](Native-Session-Migration.md))                                              |
| Local Node Native Session Scanner                         | ☐      | Planned (Ripgrep/metadata indexer over local `~/.claude`, `~/.codex`, etc.)                                                     |
| Server-to-Executor Fan-out RPC                            | ☐      | Planned (`SearchNativeSessionsRequest` over executor QUIC/gRPC)                                                                 |
| Executor Native Session Scanner                           | ☐      | Planned (Reuses local scanner across enrolled fleet executors)                                                                  |
| Search Hit Classification (`session_kind`)                | ✓      | FSA5: `SessionSearchHit` (`ah-rest-api-contract`); the server returns `agent_harbor` hits                                       |
| On-the-Fly AHR / `SessionEvent` Streaming                 | ☐      | Planned (Local or executor streams converted timeline events on demand)                                                         |
| Snapshotless Forking with Disclaimers                     | ☐      | Planned (CLI prompt banner and TUI/WebUI warning modal)                                                                         |
| Unified CLI (`ah search --sessions`, `ah session search`) | ☐      | `ah search --sessions` asks one server (FSA5); fan-out, merge and `ah session search` planned                                   |
| Federated TUI & WebUI Search Integration                  | ☐      | Planned (Federated result feed with origin and native badges)                                                                   |
| Import of native sessions as recorded sessions            | ☐      | FSA3–FSA6 ✓ (indexed, searchable, `ah session import --upload`); fleet backfill FSA8 planned ([spec](Fleet-Session-Archive.md)) |
| Native resume in place on an executor (§7.1)              | ✓      | FSA7b: `ah session resume --native <agent>:<id> --executor <e>`; built, not available in this release                           |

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
7. **Seamless Resumption & Forking**: Any native session can be forked into an Agent Harbor supervised session, and one whose agent resumes sessions in place ([Fleet-Session-Archive.md](Fleet-Session-Archive.md) §5, "Native session in place") can be resumed in its native format.
8. **Honest Snapshot Disclaimers**: Explicitly inform the user whenever forking a native session that filesystem copy-on-write snapshots are unavailable for past turns, preventing developer confusion about workspace state.

Goal 6 governs sessions that were never recorded. The separate path that turns a native session into a recorded one is **import** ([Fleet-Session-Archive.md](Fleet-Session-Archive.md)): a host converts its native session files to AHR and uploads them to its server as imported sessions, outside any search. From then on the server's own index finds them, and their hits carry their provenance (§5). Federated search does not trigger, wait for, or depend on an import.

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
            Dev->>Daemon: ah session inspect <hit.native_ref>
            Daemon->>Server: GET /api/v1/native-sessions/<native_ref>/events
            Server->>Exec: RPC StreamNativeSessionEvents(native_ref)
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
     - `event: done` — Emitted when all nodes (Tier 1 and Tier 2) have completed, failed or reached their timeout deadline. It counts each outcome (`completed_nodes`, `timed_out_nodes`, `failed_nodes`), so a client tells a complete search from a partial one.
   - A query is its stream. A client that replaces a query closes the old stream, and a closed stream cancels the query: the server cancels its outstanding executor requests rather than letting them run to `timeout_ms`.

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
data: {"total_hits":3,"completed_nodes":4,"timed_out_nodes":0,"failed_nodes":0,"elapsed_ms":142}
```

### 3.2 Tier 1: Client / Local Daemon to Local Node & Upstream Servers

The developer issues a search from the CLI (`ah search --sessions <query>`, `ah session search <query>`, `ah threads search <query>`), the TUI filter bar, Slint UI, or WebUI. The request travels to the local resident daemon via the Unix domain socket, named pipe, or local REST endpoint.

The local daemon initiates parallel streaming searches across:

1. **Local Node Provider**:
   - **Unified Encrypted AH Session & Chat History Search**: Queries both local Agent Harbor **coding sessions** (`SessionKind::Coding`, indexed from `.ahr` recordings and supervised tasks) and **chat sessions** (`SessionKind::Chat`, interactive human chats, backfilled web threads from ChatGPT/Claude/Gemini/Grok, and `ah ask` consultations) through the `HistoryStore` seam over the page-encrypted `history.sqlite` (SDS3): SQLite FTS5 indexes — `unicode61` for words, phrases and prefixes and `trigram` for substrings — ranked with `bm25()` and a title weight, with optional `ah-semantic-index` vector embeddings (see [`Encrypted-Chat-History-Database.md`](./Encrypted-Chat-History-Database.md)), and with `SessionKindFilter` (`All | Coding | Chat`) and `ChatOriginFilter` (`HumanOnly | AgentAskOnly | All`). Because every page of `history.sqlite` is SQLCipher-encrypted, the FTS5 inverted lists leak nothing on disk, which is why they replace the former HMAC-SHA-256 blind index and the in-memory BM25 snapshot.
   - **Local Native Scanner**: Runs format-optimized scans across the local workstation's filesystem (`~/.claude/projects`, `~/.codex/sessions`, Goose SQLite, OpenCode multi-file, etc.).
2. **Upstream Servers**:
   - Every connected upstream server in parallel over persistent HTTP/2 or HTTP/3 streaming connections (`GET /api/v1/search/sessions?stream=true`).

### 3.3 Tier 2: Server to Enrolled Executors

When an Agent Harbor server receives a session search request, it executes two concurrent operations:

1. Queries its central database and optional search indices (FTS5 / semantic embeddings) for registered Agent Harbor sessions, streaming hits immediately. These include sessions imported from native stores ([Fleet-Session-Archive.md](Fleet-Session-Archive.md) §4), which the server indexed when their upload was finalized; their hits carry their provenance: origin node and host, native id and path (§5). Built (FSA5): `GET /api/v1/search/sessions` searches the server's session index of the caller's tenant (Fleet-Session-Archive.md §4 specifies the index, what it covers and within which bounds, its ranking and the excerpt route). Without `stream=true` it answers one JSON object (`SessionSearchResponse`, Fleet-Session-Archive.md §4); with it, the §3.1 stream (Server-Sent Events for `Accept: text/event-stream`, else newline-delimited `{"event", "data"}` objects), in which the server is the only node until item 2 is built.
2. Fans out the search to the actively connected executors in the caller's scope (below) via the existing control-plane RPC multiplexer:

```protobuf
message SearchNativeSessionsRequest {
  string query = 1;
  repeated string agent_types = 2; // e.g. ["claude-code", "codex", "opencode"]
  repeated string workspace_roots = 3; // optional scope restrictions
  uint32 limit = 4; // default 20 per executor
  uint32 timeout_ms = 5; // default 3000 ms
  SearchScope scope = 6; // set by the server, never copied from the caller's request
}

message SearchScope {
  string tenant_id = 1;
  string principal_id = 2;
  repeated string team_ids = 3;
}

message SearchNativeSessionsResponse {
  string executor_id = 1;
  string hostname = 2;
  repeated NativeSessionSearchHit hits = 3;
  bool truncated = 4;
  bool partial = 5; // a store was skipped
}
```

**Scope** (☐ planned, with the fan-out). The server asks only executors of the tenant in the caller's authenticated identity, never a tenant named in the request. An owner-scoped executor ([Executor-Enrollment.md](Executor-Enrollment.md) § 2.4) is asked only for its owner and for members of a team it is shared with. The request carries the scope, and the executor checks it again before it scans. An executor searches only stores whose owner it knows and the scope covers; a store without a known owner is skipped. The `done` event then carries `"partial": true`. It says that the result is partial without naming what the caller may not see. _Design choice, 2026-12-23._

As each executor finishes or streams back hits, the server immediately forwards them to the downstream local daemon stream without waiting for other executors. If an individual executor is slow or fails to respond within `timeout_ms`, the server logs a warning, skips that executor (its hits already forwarded stay), counts it in `done` as timed out or failed, and completes the stream without failing the developer's search.

---

## 4. Node Agent-Native Session Discovery (Local Workstation & Remote Executors)

Every node in Agent Harbor—whether the local developer workstation running the local resident daemon or a remote enrolled executor running `ah server enrollment-agent`—executes the exact same native discovery logic:

| Agent Software           | Standard Discovery Locations                                                                                                                                                                                                                                                                                 | Format               |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------- |
| **Claude Code**          | `~/.claude/projects/<cwd-slug>/<session-id>.jsonl`<br>`~/.claude/projects/<cwd-slug>/<session-id>/subagents/agent-<id>.jsonl` (sub-agents)<br>`~/.claude/projects/<cwd-slug>/<session-id>/subagents/workflows/<workflow>/agent-<id>.jsonl` (a workflow's sub-agents)                                         | JSONL events         |
| **OpenAI Codex CLI**     | `~/.codex/sessions/**/rollout-*.jsonl`<br>`~/.codex/archived_sessions/**/rollout-*.jsonl` (archived threads)                                                                                                                                                                                                 | JSONL records        |
| **OpenCode**             | `~/.local/share/opencode/opencode{,-<channel>}.db`<br>`~/.local/share/opencode/storage/session/**/*.json`<br>`%LOCALAPPDATA%\opencode\` (Windows)                                                                                                                                                            | SQLite / JSON        |
| **Google Gemini CLI**    | `~/.gemini/tmp/<project-id>/chats/session-*.jsonl` (before 0.4x `session-*.json`)                                                                                                                                                                                                                            | JSONL                |
| **Goose**                | `~/.local/share/goose/sessions/sessions.db`<br>`~/.local/share/goose/sessions/*.jsonl` (legacy)                                                                                                                                                                                                              | SQLite / JSONL       |
| **Grok (xAI)**           | `~/.grok/sessions/<url-encoded-cwd>/<session-id>/chat_history.jsonl`                                                                                                                                                                                                                                         | JSONL                |
| **Qwen Code**            | `~/.qwen/projects/<cwd-slug>/chats/<session-uuid>.jsonl`                                                                                                                                                                                                                                                     | JSONL                |
| **GitHub Copilot CLI**   | `~/.copilot/session-state/<session-uuid>/events.jsonl`<br>`~/.copilot/session-state/<session-uuid>.jsonl` (older layout)                                                                                                                                                                                     | JSONL                |
| **AntiGravity**          | `~/.gemini/antigravity{,-cli}/brain/*/…/transcript{_full,}.jsonl`                                                                                                                                                                                                                                            | JSONL                |
| **Cursor**               | `~/.cursor/chats/<md5(cwd)>/<id>/store.db` (CLI)<br>`~/.cursor/projects/<cwd-slug>/agent-transcripts/<id>/<id>.jsonl` (lossy projection; a sub-agent's under `<parent>/subagents/`)<br>`~/Library/Application Support/Cursor/User/globalStorage/state.vscdb` (IDE)                                           | SQLite / JSONL       |
| **VS Code Copilot Chat** | `~/Library/Application Support/Code/User/workspaceStorage/<window>/chatSessions/<id>.json` (flat, before VS Code 1.109) or `.jsonl` (mutation log)<br>`…/User/globalStorage/emptyWindowChatSessions/<id>.json[l]`<br>`Code - Insiders` alike; `~/.config/Code/User` (Linux), `%APPDATA%\Code\User` (Windows) | JSON / JSONL         |
| **Windsurf**             | `~/.codeium/windsurf/cascade/<id>.pb` (sealed protobuf trajectory, read as AntiGravity's IDE `.pb`)                                                                                                                                                                                                          | Protobuf             |
| **Zed**                  | `~/Library/Application Support/Zed/threads/threads.db` (many threads; zstd-compressed JSON rows)<br>`…/Zed/threads/threads-db.1.mdb/data.mdb` (legacy LMDB store)<br>`~/.config/zed/conversations/*.zed.json` (text threads); `~/.local/share/zed` (Linux), `%LOCALAPPDATA%\Zed` (Windows)                   | SQLite / LMDB / JSON |

These are the default paths. The parsers honour each agent's own overrides:
`CLAUDE_CONFIG_DIR` replaces `~/.claude`, `CODEX_HOME` replaces `~/.codex`,
`XDG_DATA_HOME` moves OpenCode (on every platform: OpenCode has no Windows or
macOS data directory of its own, and on Windows `%LOCALAPPDATA%\opencode`, where
the conventional `XDG_DATA_HOME=%LOCALAPPDATA%` puts it, is read as well, so
that a reader running without the environment OpenCode ran with, such as a
service or a daemon, still finds that store;
`opencode_data_dir_candidates` in `crates/ah-core/src/agent_paths.rs`),
`GOOSE_PATH_ROOT` and the platform data
directory move Goose (`%APPDATA%/Block/goose/data` on Windows), and
`GROK_HOME`, `GEMINI_CLI_HOME`, `QWEN_RUNTIME_DIR` / `QWEN_HOME`,
`COPILOT_HOME` and `GEMINI_DIR` (AntiGravity) do the same for theirs, and
Cursor keeps its CLI stores under `$CURSOR_CONFIG_DIR` (else
`$XDG_CONFIG_HOME/cursor`) and its transcripts under `$CURSOR_DATA_DIR`; the
IDE store is `$XDG_CONFIG_HOME/Cursor/User` (default `~/.config`) on Linux and
`%APPDATA%\Cursor\User` on Windows. The
table follows the store roots and file filters the parsers are tested
against: `native_session_watch_roots` and `is_native_session_file` in
`crates/ah-agents/src/session_watchers/recorder_ingest.rs`, and
`AgyDataRoots` in `crates/ah-agents/src/agy_session/source.rs`; for Cursor,
which the recorder does not tail (Agent Harbor reads Cursor sessions but does
not record its launches through them), `crates/ah-agents/src/cursor_session/paths.rs`.
The Cursor formats are in `docs/research/Cursor-Session-File-Format.md`.

A reader that covers whole stores, such as the import's dry run
(`ah session-file audit`, Fleet-Session-Archive.md §6), also reads Codex
`archived_sessions/`, where Codex moves archived threads, and splits each
SQLite store that holds many sessions (OpenCode `opencode.db`, Goose
`sessions.db`, the Cursor IDE's `state.vscdb`) into one session per row
(`list_sqlite_sessions` in the OpenCode, Goose and Cursor watchers), where
`ah session-file inspect` and `convert` read only the most recently updated
one. A store session without messages is
empty, not a session to convert. OpenCode can hold one session several times:
its JSON-to-SQLite migration leaves the JSON storage in place, and each
release channel keeps its own store (`opencode.db`, `opencode-<channel>.db`).
Every reader of a data directory therefore keys OpenCode sessions by id and
reads one copy (`OpenCodeSessionIndex` in
`crates/ah-agents/src/session_watchers/opencode_index.rs`; the rule is in
`docs/research/OpenCode-Session-File-Format.md` § "Storage Migration"), and
`ah session-file list` leaves out a JSON session file whose session it lists
as a store. A JSON session without messages is empty too. A Cursor
conversation is read once as well: an agent transcript is a projection Cursor
writes from the CLI store of its conversation, so a transcript whose
conversation (or, for a sub-agent's transcript, whose parent conversation)
has a readable store is a duplicate copy
(`ah_agents::cursor_session::keep_one_copy_per_conversation`). Of the overrides above, the audit honours
`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `COPILOT_HOME`, `GEMINI_DIR`, Cursor's
`CURSOR_CONFIG_DIR`, `XDG_CONFIG_HOME`, `CURSOR_DATA_DIR` and `APPDATA` (reading
Cursor's default `~/.cursor` too) and, for
OpenCode, `XDG_DATA_HOME` (and `LOCALAPPDATA` on Windows), reading OpenCode's
default directory as well, since a store written before the variable changed
stays where it was; it reads the other agents' default paths. A store that
OpenCode wrote under some other `XDG_DATA_HOME` (a per-project value set by
direnv, say) is read by running the audit, or the import, with
`XDG_DATA_HOME` set to that value.

Some store files are no sessions, although they sit among the session files
or share their extension. Discovery recognizes them by name and place
(`non_session_store_file` in
`crates/ah-agents/src/session_watchers/store_layout.rs`) and never lists,
watches or converts them:

- Claude Code's workflow tool journal,
  `<cwd-slug>/<session-id>/subagents/workflows/<workflow>/journal.jsonl`
  (records `launched`, `started`, `result`). The workflow's sub-agent
  transcripts beside it are sessions.
- Grok's search index, `~/.grok/sessions/session_search.sqlite`. Grok
  derives it from its transcripts, and it holds no transcript of its own.
- Gemini CLI's `~/.gemini/tmp/<project>/.project_root`, which Gemini CLI
  writes for every project directory, whether or not a chat is ever saved
  under `chats/`; its prompt log `logs.json`, whose prompts are also messages
  of their session files; and its `/chat save` copies,
  `checkpoint-<tag>.json`, of a conversation its session file holds.

A Grok session directory has a `summary.json` from the moment the session
starts, and a `chat_history.jsonl` only once it has a message. A directory
with only the summary has nothing to search or convert, so discovery does
not list it. A whole-store reader counts it from its summary: as an empty
session when the summary counts no message, and as a missing transcript
otherwise (Fleet-Session-Archive.md §6). The layouts are recorded in the
Claude and Grok research docs and in
[Gemini-CLI.md](3rd-Party-Agents/Gemini-CLI.md).

### 4.1 Format-Optimized Search Strategies

Local search (and executor search) is tailored to the exact storage format of each agent to achieve maximum performance and minimum latency:

Every strategy below reads a store an agent may still be writing under the native read contract of [Native-Session-Migration.md](Native-Session-Migration.md) R2: a last line without a newline stays unread, and a store that cannot be scanned to its end yields no hits for that session rather than hits from a prefix. A store is opened read-only and its scan stops at the request's deadline; a node that stops early reports `truncated`, as §3.3 describes for executors.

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
5. **Gemini CLI, Qwen Code, GitHub Copilot, Grok (JSONL)**:
   - Scans the per-session JSONL files of the table above (`~/.gemini/tmp/*/chats/`, `~/.qwen/projects/*/chats/`, `~/.copilot/session-state/`, `~/.grok/sessions/`) with the same line scanner as Claude Code and Codex.
   - Targets message records and user interaction objects.
6. **Cursor (SQLite and JSONL)**:
   - Reads each CLI `store.db` (its model messages, compacted ones included) and each Cursor IDE conversation of `state.vscdb` through the Cursor reader, and the agent transcripts of conversations no readable store holds with the line scanner. A transcript whose conversation has a store is a copy of it, and is skipped.
7. **VS Code Copilot Chat (JSON and JSONL)**:
   - Reads each session through the Copilot Chat reader: a flat document whole, a `.jsonl` log replayed to the document it describes. A session's flat file beside its log, and a transferred copy, are copies, and are skipped; `chatEditingSessions/` holds editor state, no session (`docs/research/VSCode-Copilot-Chat-Session-Format.md`).
8. **Windsurf (sealed protobuf)**:
   - Reads each Cascade through the AntiGravity trajectory decoder; `implicit/<id>.pb` is a merged copy of the Cascades' steps, no session (`docs/research/Windsurf-Session-Format.md`).
9. **Zed (SQLite, LMDB and JSON)**:
   - Reads each thread of `threads.db` (opened without side files) and of the legacy LMDB store (parsed in place, no LMDB library, no lock file) through the Zed reader, and each text thread whole. An LMDB thread that `threads.db` also holds is the original of the copy Zed's migration made, and is skipped; the abandoned bincode store `threads-db.0.mdb` is counted, not read (`docs/research/Zed-Agent-Thread-Format.md`).

### 4.2 Agent Harbor Unified Encrypted Session & Chat History Index

For managed Agent Harbor coding sessions and chat conversations, local search uses the **Unified Encrypted Session & Chat History Index** in the page-encrypted `history.sqlite` (`crates/ah-local-db/src/history/fts_store.rs`, specified in [`Encrypted-Chat-History-Database.md`](./Encrypted-Chat-History-Database.md)):

1. **On-disk FTS5 inside SQLCipher (`conversations`, `conversations_words`, `conversations_subs`)**: Both coding sessions (`SessionKind::Coding`, populated from `.ahr` recordings and `SessionStore`) and chat sessions (`SessionKind::Chat`, populated from interactive chats, backfilled web threads, and `ah ask`) are stored in `history.sqlite`, whose every page — the conversations, the FTS5 shadow tables and the WAL — is SQLCipher-encrypted (SDS3). Two external-content FTS5 indexes cover the conversations (`unicode61` for words, phrases and prefixes; `trigram` for substrings), ranked with `bm25()` and a title weight. Payloads stay `zstd`-compressed; the former per-row AEAD envelope and the HMAC-SHA-256 blind index are no longer needed, because page encryption hides the index structure. Callers filter by `SessionKindFilter` (`All`, `Coding`, `Chat`) and `ChatOriginFilter` (`HumanOnly`, `AgentAskOnly`, `All`).
2. **Semantic Vector Index**: When `ah-semantic-index` is enabled (see `specs/Semantic-Index.md`), semantic embeddings match conceptual queries (e.g. "auth failure retry loop") even when exact keywords differ, with vector shards sealed under `K_fts` at rest.
3. **Per-reader masking**: The on-disk FTS5 indexes narrow the candidate conversations; the final `bm25()` ranking and the snippet are computed over the decrypted, **masked** candidates, so a secret a reader may not see is dropped from what is matched and quoted (masking is per-principal and cannot live in the shared on-disk index).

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
        score: f32,                   // orders hits of this source only
        tier: MatchTier,              // created | authored | observed | scattered
        phrase: bool,                 // the whole query matched as a phrase
        has_filesystem_snapshots: bool, // the session's own snapshot state
        /// The session's provenance, where it has one (an imported
        /// session's; Fleet-Session-Archive.md §3): absent otherwise.
        native_session_id: Option<String>, // the agent's own session id
        native_file_path: Option<String>,  // path on the origin machine
        node_hostname: Option<String>,     // hostname of the origin machine
        working_directory: Option<String>, // cwd recorded in the native file
                                           // (or in a live session's recording)
        /// Where the best match was (`pull_request_call`,
        /// `linked_pull_request`, `user_message`, `assistant_message`,
        /// `thinking`, `tool_call`, `metadata`, `tool_result`, `log`,
        /// `urls`); absent when the query's words are spread over the session.
        matched_in: Option<String>,
        /// The pull requests the session is linked to.
        #[serde(default)]
        pull_requests: Vec<String>,
        /// ☐ The session was too long to be indexed in full
        /// (Fleet-Session-Archive.md §4).
        #[serde(default)]
        index_truncated: bool,
        /// `native` or `imported`, from the entry's `coding_source`
        /// (a hub's hits; absent from a hit that no hub served).
        source: Option<HitSource>,
    },
    /// Discovered 3rd-party agent session running outside Agent Harbor
    AgentNative {
        session_id: String,
        source_agent: String,         // "claude-code", "codex", "opencode", …
        title: String,
        origin_node: String,          // "local" or executor ID
        origin_server: Option<String>,// None for local, Some("work-server") for remote
        node_hostname: String,
        native_file_path: String,
        native_ref: Option<String>,   // a remote hit's inspection reference (§6); None for local
        working_directory: Option<String>,
        created_at: Option<DateTime<Utc>>,
        updated_at: DateTime<Utc>,
        matched_snippet: String,
        score: f32,                   // orders hits of this source only
        tier: MatchTier,
        phrase: bool,
        has_filesystem_snapshots: bool, // false
        resumable: bool,               // the agent resumes in place (§7.1); false for a read-only source
        forkable: bool,                // true: a fork converts the session (§7.2)
        source: Option<HitSource>,     // `imported` when a hub serves it; absent otherwise
    },
    /// A chat of the caller's chat history, served by a hub
    /// (Hub-Synced-Session-Search.md, "The `source:` key on the hub")
    Chat {
        session_id: String,           // `<provider>:<account_key>:<id>`
        provider: String,             // "chatgpt", "claude", "gemini", "grok"
        account: Option<String>,      // the account's label (its email), if any
        title: String,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
        matched_snippet: String,
        score: f32,                   // orders hits of this source only
        tier: MatchTier,              // always `authored`: a chat's text is all authored
        phrase: bool,
        source: HitSource,            // `chat` (origin `human`) or `browser` (origin `agent_ask`)
    },
}

/// Where a hit's item comes from: the values of the `source:` key.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitSource {
    Native,   // a coding session recorded by Agent Harbor
    Imported, // a coding session converted from a native store, or found in place
    Chat,     // a human chat: backfilled, imported or synced
    Browser,  // a chat Agent Harbor's browser automation created
}
```

An **imported** session ([Fleet-Session-Archive.md](Fleet-Session-Archive.md)) is a recorded session on the server, so its hit is `agent_harbor`, carrying its provenance:

- `session_id` is the server's session id; `native_session_id` is the id the agent gave it, and `agent_type` is the agent that wrote it.
- `origin_node` is the executor id of the machine it was imported from, the same id that machine's live `agent_native` hits carry. `node_hostname`, `native_file_path` and `working_directory` are the values recorded on that machine at import.
- `has_filesystem_snapshots` is the session's own snapshot state, never how it was created ([Fleet-Session-Archive.md §3](Fleet-Session-Archive.md#3-import-flow), "Session properties"): `false` for an imported session, which ran outside Agent Harbor, and for a direct or continuation session, until a snapshot is taken of it.
- A live session the server ran itself has `origin_node: "local"`. `task_id` is `null` in the server's hits (FSA5). The server leaves `origin_server` `null`; the client that queried it names it.
- Absent optional fields keep the type compatible with hits produced before import existed. A hit has no `imported` flag since FSA10; a hit of an earlier server carries `imported`, which a client ignores. A client tells a hit with provenance by its `native_session_id`.

A **chat** hit (`session_kind: "chat"`) is served by a hub that searches the caller's chats beside its session index ([Hub-Synced-Session-Search.md → "The `source:` key on the hub"](Hub-Synced-Session-Search.md#the-source-key-on-the-hub)). It is one of the caller's own chats, read through the chat-session store; `account` is the account's label, never its key. A hub sets `source` on every hit it serves, of every kind, and a `source:` filter selects among them; a hit that no hub served (a local scanner's) has none.

**Ordering across sources.** Hits come from rankers that do not share a scale: the server's index (Fleet-Session-Archive.md §4, "Ranking"), the server's chat-session store, the local history index and each native scanner. A hit's `score` therefore orders hits of the source that produced it and is never compared with another source's. Every source classifies its best match into the tiers of Fleet-Session-Archive.md §4 (`created`, `authored`, `observed`, `scattered`) and says whether the whole query matched as a phrase; a native scanner classifies by the record it matched in, as that section does for turns. A merged list, in the client or a server that merges, orders by tier, then a phrase before words, then the most recently updated session, so the order does not depend on which sources answered first or how each scales its score. Chat hits follow the same rule among coding-session hits: a hub merges the two by tier, then phrase, then recency, and a chat hit's tier is `authored`.

An `agent_native` hit and an imported `agent_harbor` hit for the same session, that is the same `origin_node`, agent and native session id (the `agent_native` hit's `session_id`), are one result. The merged result is the imported hit, which the server can show and resume even when the origin machine is offline.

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
  "tier": "authored",
  "phrase": true,
  "has_filesystem_snapshots": false,
  "resumable": true,
  "forkable": true
}
```

An imported session, served from the server's index:

```json
{
  "session_kind": "agent_harbor",
  "session_id": "01924c7a-5d10-7e3b-9a51-6c2f0e8d4b17",
  "task_id": null,
  "title": "Rotate runner tokens",
  "origin_node": "exec-build-03",
  "origin_server": "work-server",
  "agent_type": "claude-code",
  "created_at": "2026-09-24T14:10:00Z",
  "updated_at": "2026-09-25T09:15:22Z",
  "matched_snippet": "gh pr create --repo example-org/infra ...",
  "score": 0.91,
  "tier": "created",
  "phrase": false,
  "has_filesystem_snapshots": false,
  "native_session_id": "5b0c9d2e-1a2b-4c3d-8e4f-0a1b2c3d4e5f",
  "native_file_path": "/home/dev/.claude/projects/-home-dev-work-infra/5b0c9d2e-1a2b-4c3d-8e4f-0a1b2c3d4e5f.jsonl",
  "node_hostname": "build-03",
  "working_directory": "/home/dev/work/infra",
  "source": "imported"
}
```

A chat, served by a hub:

```json
{
  "session_kind": "chat",
  "session_id": "chatgpt:id:user-0123456789abcdefABCDEF01:6751c2e0-8f3a-800c-9e21-4b7d0c2a1f55",
  "provider": "chatgpt",
  "account": "developer@example.org",
  "title": "Retry policy for flaky migrations",
  "created_at": "2026-12-01T10:02:11Z",
  "updated_at": "2026-12-01T10:20:45Z",
  "matched_snippet": "...back off exponentially and cap the database migration retry at...",
  "score": 7.4,
  "tier": "authored",
  "phrase": true,
  "source": "browser"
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

### Addressing a remote native session

A remote native session is not a recorded session, so it has no session id on
the server and is never read through `/api/v1/sessions/{id}`. The server that
forwards a remote `agent_native` hit gives it a `native_ref`: an opaque
reference the server issues and keeps, naming the executor, the native store
root the executor's scanner found the file under, the file, its size and
modification time when the hit was made, and the caller and scope the search
ran for. A reference expires with the search's result set.

`GET /api/v1/native-sessions/{native_ref}/events` streams the session's
converted events. The server authorizes every request again, as the caller the
reference was issued to, against the scope the search was allowed (an unknown,
expired or foreign reference is `404`), and calls `StreamNativeSessionEvents`
with the reference's executor, root and file, never with a path a client sent.
The executor reads the file only when it lies inside one of the native store
roots of §4 after symbolic links are resolved, and answers
`409 native-session-changed` when the file's size or modification time no
longer match the reference, so the caller searches again rather than reading
a transcript the hit did not describe.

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
   - For AHR generation, `ah session import` (`crates/ah-cli/src/session_import.rs`, Fleet-Session-Archive.md §3) converts the native file into `SessionEvent` AHR records, verified by `crates/ah-cli/tests/session_import_fidelity.rs`.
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
- **Command form**: `ah session resume <id>` already resumes Agent Harbor sessions through the server (`POST /api/v1/sessions/{id}/resume`), so a native session is named with `--native <agent>:<native-id>`, plus `--executor <e>` when it is remote ([Fleet-Session-Archive.md](Fleet-Session-Archive.md) §5). A session that has been imported can also be resumed from its archived AHR on any executor (the same section).

**Implementation Status:** ◐ Remote resume in place, with the executor named, is built (FSA7b of [the Fleet Session Archive plan](../milestones/2026-10-21-Fleet-Session-Archive.milestones.org)); the local form and routing from a search hit are not built (Federated Session Search M5).

- **Not available in this release:** the server and the command refuse the in-place resume and say to start a new session instead ([Fleet-Session-Archive.md §5](Fleet-Session-Archive.md#5-resume), "Native session in place").
- **Built (FSA7b):** `ah session resume --native <agent>:<native-id> --executor <e> --non-interactive --message <turn>` for Claude Code and Codex. The server (`POST /api/v1/native-sessions/resume`) places a continuation on `e` and sends it `PullRpcRequest::ResumeAgent` with the source `ResumeSource::Native` over the enrollment control channel, reusing the placement, durable dispatch and outcome FSA7 built for archived recordings. Only an executor that advertises `sessions.resume` with `native` in its `sources` is sent one. On `e`, the session is found in the agent's own store. An unknown id is refused as `resume_source_not_found`, naming the id. A session that a live process owns is refused as `resume_source_in_use`, naming the evidence: Claude Code's live-session registry, Codex's thread writer lock, an open descriptor, or a write in the last 60 s. Otherwise one non-interactive turn of the agent's own resume runs in the session's recorded working directory, under `ah agent record --follow-native-session`. The transcript grows in place, and the continuation's recording holds only the new turns. The continuation continues no session of the server: it names its source in the label `agentHarbor.continuation.nativeSource`. [Fleet-Session-Archive.md §5](Fleet-Session-Archive.md#5-resume), "Native session in place", specifies it.
- **Not built, and never part of FSA7b:** resuming a local native session through the local daemon (`origin_node: "local"` above), and routing the resume of a native session chosen from a federated search hit to the executor that holds it. FSA7b's deliverable was the remote form with the executor named (`--executor <e>`); both of these remain with M5 of [the Federated Session Search plan](../milestones/2026-09-25-Federated-Session-Search.milestones.org) ("route to executor, locate native session file"), which depends on the search hits of its earlier milestones. The FSA7b resume runs one non-interactive turn, because no terminal is attached to an executor's agent.

### 7.2 Forking (`ah session fork <id>` / `ah session branch <id>`)

Developers can branch or fork a native session (local or remote) to explore an alternate solution or switch agent software (e.g. branching a Claude Code session into a Codex session).

Because native sessions were executed without Agent Harbor's copy-on-write filesystem layer (AgentHarborFS / ZFS / Btrfs snapshots), historical file states at intermediate turns **do not exist**.

#### Mandatory Disclaimer Policy

The warning follows the session's snapshots, not its kind. Whenever a session without filesystem snapshots is forked, that is every `agent_native` session and every `agent_harbor` session whose `has_filesystem_snapshots` is `false` (an imported session, for one), the system MUST enforce an explicit warning, and the fork starts from the current files of the target workspace:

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

In the TUI and WebUI, clicking **Fork** or pressing `F` on the card of a session without filesystem snapshots opens a modal dialog featuring an amber caution icon, explaining the snapshotless condition, with `[Proceed with Fork]` and `[Cancel]` buttons.

---

## 8. CLI Surface Specifications

### 8.1 `ah search --sessions`

`ah search --sessions <QUERY>` searches all Agent Harbor and agent-native
sessions across the local machine, connected upstream servers, and enrolled
executors. Its options and output formats are specified in
[CLI/search.md](CLI/search.md) § `ah search`.

`ah session show <ID> --around <QUERY> [--context <N>]` prints the turns of
one session around the turns that match.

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

- [`Fleet-Session-Archive.md`](Fleet-Session-Archive.md) — Import: native sessions converted to AHR and uploaded to the server as recorded sessions; `imported` and the origin fields of the §5 hit schema; resume of archived sessions and native resume in place (§7.1).
- [`Remote-Mode.md`](Remote-Mode.md) — Persistent server connection pool and federated daemon architecture.
- [`Auto-Daemonization.md`](Auto-Daemonization.md) — Fleet reconciliation and executor enrollment.
- [`Executor-Enrollment.md`](Executor-Enrollment.md) — Secure server-to-executor communication channels.
- [`Semantic-Index.md`](Semantic-Index.md) — Semantic and BM25 document indexing.
- [`TUI-PRD.md`](TUI-PRD.md) — Terminal UI dashboard and federated search bar.
- [`CLI/search.md`](CLI/search.md) — CLI specification for `ah search`.
- [`CLI/session.md`](CLI/session.md) — CLI specification for `ah session` lifecycle.
- [`milestones/2026-09-25-Federated-Session-Search.milestones.org`](../milestones/2026-09-25-Federated-Session-Search.milestones.org) — Execution milestones.
