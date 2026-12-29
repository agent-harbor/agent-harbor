---
title: Remote Mode Architecture
status: Implemented
last_updated: 2026-12-26
---

# Remote Mode Architecture

<!-- cspell:ignore RMODE -->

## Authoritative Requirements

Namespace `RMODE`.

### RMODE-AREQ1: `ah servers add --api-key` always stores the key in its own file in `keys/`, never inline `[status:approved]`

✓ Implemented 2026-11-18 in `run_add` and `migrate_inline_api_keys`
([`crates/ah-cli/src/server_catalog.rs`](../crates/ah-cli/src/server_catalog.rs)).
Operator decision of 2026-11-17, settling the "Inline keys" item of
internal issue record.
Evidence: `servers_add_api_key_never_writes_the_key_inline`,
`an_inline_server_key_is_migrated_and_still_authenticates` and
`a_read_only_dotfiles_config_keeps_its_inline_key_with_a_warning`
(`crates/ah-cli/tests/servers_proxy_cli.rs`, the real `ah` binary against a
real server), the `migration_*`, `add_inline_key_*`,
`a_failed_add_restores_the_key_file` and
`a_read_only_catalog_read_never_migrates` unit tests of `server_catalog.rs`,
and `an_entry_resolves_to_its_catalog_key_and_attribution` in
`crates/ah-cli/src/daemon/server_pool.rs` (the daemon leaves the file as it
is). The `servers_proxy_cli` tests (4 of 4) and the 27 `server_catalog` unit
tests pass on Linux as well (`nixos-ci-bare-001`, 2026-11-18, `a997a163b39`).

`ah servers add <name> <url> --api-key <key>` always writes the key to its own
file, `keys/<name>.apikey` (mode `0600`, directory `0700`) in the key store
beside the user configuration file it edits, and records it in the
`[servers.<name>]` entry as `auth_mode = "api_key"` and `api_key_file`. It
never writes the key inline into `config.toml`, whether that file is a plain
file or a dotfiles-managed symlink. The key store is the link's directory, not
the target's, as for a symlinked configuration today; where that directory is
itself a symlink, the command refuses and points to `--api-key-file`, as it
does now. `--api-key-file <path>` still records the reference it is given.
When the configuration cannot be written (a link into the Nix store, for
example), the command fails and puts `keys/<name>.apikey` back as it was, so
an entry that already references that file keeps presenting its old key to its
old URL.

An `api_key` already written inline into a user configuration's
`[servers.<name>]` entry is migrated: the key is moved into
`keys/<name>.apikey` and the entry rewritten to reference it with
`api_key_file`, leaving no key material in `config.toml`. Inline keys in the
system and managed layers are outside this requirement: Agent Harbor does not
write those files.

The operator did not specify when the migration runs. The implementation
chose the following; it is open to change:

- **Trigger.** A command that loads the user's server catalog migrates it
  first: `ah servers add`, `remove` and `list`, and every command that
  resolves a server through the catalog (`--server <name>`, `ah login`,
  `ah logout`, the credential sync). The daemon's own catalog reads (its
  server connection pool, its remote-server and account-limits resolution)
  read the file as it is and never write it (`CatalogRead::ReadOnly`).
- **Order and atomicity.** The key file is written first (atomically, mode
  `0600`), then the configuration is rewritten through the shared
  compare-and-swap writer (a temporary file renamed over it; through a
  dotfiles symlink to its target, as every writer does). An interruption
  leaves the key in at least one place; the next command finds the file
  already holding the key and finishes the rewrite. A second pass changes
  nothing. The rewrite removes only the inline value it stored, so a
  concurrent edit is kept.
- **A writable dotfiles-managed configuration** (a symlink into a writable
  checkout, as GNU stow makes) is migrated like a plain file: the link's
  target is rewritten through the link and the link kept, and the key file
  goes beside the link, outside the checkout. This is the implementation's
  choice, not part of the operator decision, and open to change (the
  alternative is to treat it like a read-only configuration and only warn).
  The rewrite leaves the key in the checkout's history if the inline key was
  ever committed, so the notice says so and asks the user to rotate the key
  if that history was shared.
- **Notice.** One line on stderr names the servers whose keys moved; for a
  dotfiles-managed file it adds that the key may remain in that file's
  history. No notice or warning quotes a key.
- **A configuration Agent Harbor may not write** (a symlink into the Nix
  store or to a read-only file, a read-only file, a read-only directory) is
  never modified. The key file is still written, and a warning on every such
  command tells the user to replace the `api_key` line with
  `api_key_file = "<path>"` in the file's source (their dotfiles).
- **Name collision.** When `keys/<name>.apikey` already holds a different
  key, neither the file nor the entry is changed, and a warning names the
  file. An entry that sets both `api_key_file` and an inline `api_key` only
  loses the inline copy when the file holds the same key; otherwise it is
  left as it is, with a warning.
- **Unusable names and folded directories.** A server name that is not a
  plain file name, or a configuration directory that is itself a symlink
  (GNU stow folding), leaves the entry as it is, with a warning;
  `ah servers add` refuses those cases and points to `--api-key-file`.

Rationale: the user `config.toml` is a configuration layer, so it stays
readable inside the sandbox, while the `keys/` store beside it is hidden from
sandboxed workloads on every backend
([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md),
[Local-Sandboxing-on-macOS.md](Sandboxing/Local-Sandboxing-on-macOS.md) §5.2).
An inline key is therefore readable by a sandboxed agent, and a key in
`keys/` is not. Writing every key to the store, not only those behind a
symlink, closes that, and it keeps the key out of a configuration file that
may later be committed to a dotfiles repository.

Observed when it holds: after `ah servers add` with `--api-key`, into a plain
user configuration and into a symlinked one, the configuration holds no
`api_key` value and its entry names `keys/<name>.apikey`, which holds the key
with mode `0600`; a user configuration that held an inline key holds none
after the migration and the server still authenticates; and a sandboxed
workload reading the user configuration finds no key.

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
│ 2. CONNECTED SERVERS MODE (Local Daemon + Multiple Upstream Servers)        │
│                                                                             │
│     Local UI Surfaces (Dashboards, WebUI, Desktop Tray) & CLI Invocations   │
│     [ Multiple concurrent local UIs: ah tui, ah session attach/view/stop ]  │
│       │                                                                     │
│       ▼ (Local IPC / Domain Socket / Loopback REST)                         │
│     Local Resident Daemon (`ah-server`)                                     │
│       │                                                                     │
│       ├─- Single persistent connection ──▶ Server A (Team Server)           │
│       │   (Adaptive SSE/gRPC Stream)       (Auth: ApiKey / OIDC)            │
│       │                                                                     │
│       ├─- Single persistent connection ──▶ Server B (Lab / Personal)        │
│       │   (Adaptive SSE/gRPC Stream)       (Auth: ApiKey / Header)          │
│       │                                                                     │
│       └─- Local Workstation Execution ───▶ Local Sandboxed Agent Tasks      │
│           (Managed via Local Mux/DB)       (ah claude, ah codex, etc.)      │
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

| Operating Mode             | Invocation                             | Local Daemon Status                                       | Target / Authority                                                         | Agent Execution Location                                  | Fleet & UI Experience                                                                                                                                         |
| :------------------------- | :------------------------------------- | :-------------------------------------------------------- | :------------------------------------------------------------------------- | :-------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Local Mode**             | `ah agent start ...`                   | Auto-spawned locally                                      | Local `ah-server` & SQLite                                                 | Local workstation                                         | Reports local sessions only (`scope: local`).                                                                                                                 |
| **Connected Servers Mode** | `ah servers add ...` or `ah login ...` | Running locally; holds 1 persistent connection per server | Connected Server(s) dispatch & sync; local daemon brokers all UI & CLI ops | Local workstation (as executor) and/or remote fleet nodes | **Unified Federation**: Live multi-server dashboard feed, transparent CLI brokering, adaptive event streaming, federated search, and aggregated tray metrics. |
| **Direct API Server Mode** | `ah --api-base-url <url> ...`          | Not started (thin client)                                 | Target Remote API Server                                                   | Remote cluster or enrolled remote executors               | Thin client (CLI interacts directly with target endpoint; does not touch local daemon, tray feed, or local multiplexer).                                      |

---

## 3. Connected Servers Mode: Federated Architecture

Connected Servers Mode turns the developer's workstation into a first-class participant in a multi-server environment while preserving local responsiveness and workstation sovereignty.

### 3.1 Daemon Upstream Connection Management (Single Persistent Connection)

The **local resident daemon** (`ah-server`) owns all network transport between the workstation and remote servers:

- **One Connection Per Server**: For each configured server in `[servers.<name>]`, the local daemon establishes and maintains exactly **one persistent authenticated multiplexed connection** (using HTTP/2, SSE, WebSocket, or QUIC).
- **No Per-Command Connection Storms**: Individual CLI commands (`ah session view`, `ah session stop`), local TUI dashboards, and background workers never open independent connections to remote servers. They connect strictly to the local daemon over the local IPC socket (`control_sock`).
- **Resilience & Reconnection**: If an upstream connection drops, the local daemon manages exponential-backoff retries and diff-recovery replays. Local UI surfaces and CLI commands continue operating against cached state and receive seamless reconnection events.

**As implemented (Federated-Remote-Daemon M1).** The pool is `ah_server::server_pool::ServerConnectionPool`, started by the daemon runtime (`crates/ah-cli/src/daemon/runtime.rs`, `crates/ah-cli/src/daemon/server_pool.rs`):

- **Transport.** One `RestClient` per enabled entry, built for a single long-lived connection: HTTP/2 negotiated through ALPN over `https://`, HTTP/2 with prior knowledge (h2c, which every `ah server` accepts) over `http://`. A plaintext server that answers in HTTP/1.1 only gets HTTP/1.1 keep-alive for that connection attempt (the stream then holds one connection and requests share one more). Redirects are never followed, so the credential stays on the configured URL. Requests and the stream are multiplexed on the one HTTP/2 connection; callers take the pooled client per operation (`ServerConnectionPool::client`).
- **Credential.** Resolved with the `--server <name>` resolution (`server_access::resolve_server_access`): the stored `ah login` session, renewed through the client's `CredentialRenewal` hook, else the catalog's API key; plus `user_id` attribution. Resolved again after the server refuses it.

  ☐ A credential is to cross a network only inside TLS. Every client of `ah` that sends an API key or a login session (REST, renewal, event streams, WebSocket) refuses a plain `http://` server URL whose host isn't a loopback host, before it sends anything, unless `allow_plain_http = true` is set for that server entry, for a network that the operator trusts to protect the traffic. It counts only when the user's or the system's configuration file sets it, never a workspace or repository file, the environment or a flag. Stricter rules, such as that for bootstrap tokens, stay. This is the rule of [Remote-LLM-Proxy-Trust.md § Device authentication](Remote-LLM-Proxy-Trust.md#device-authentication) (Q29) for every credential. The setting ships one release before the refusal, and until the refusal the client only warns, so that a fleet can set it first. _Design choice, 2026-12-27._

- **Stream and liveness.** The one long-lived stream is the server's tray feed (`GET /api/v1/metrics/tokens?scope=fleet`), read over the pooled connection; its frames feed the desktop tray's multi-server roll-up (§3.4 tray aggregation), which therefore no longer opens a subscription of its own. A server is offline when the stream ends or stays silent for 45 s, when the 15-second health probe (`GET /api/v1/healthz`) fails or takes over 10 s, or when an HTTP/2 PING goes unanswered. A server that does not serve the stream is kept online by the probe alone.
- **Reconnect.** Exponential backoff from 1 s, doubling, jittered ±20 %, capped at 30 s. Connecting does not reset it: a connection resets the backoff only once it has proved stable, i.e. it delivered a stream frame or a successful health probe at least **10 s** after it came online (the _stability window_: five tray frames, and shorter than the probe interval, so a healthy server is recognized at its first frame after 10 s and a stream-less one at its first probe). A connection that drops sooner — a server that accepts and closes at once, or crashes on every connect — counts as one more failure, so the delay keeps doubling up to the cap instead of retrying about once a second forever. `consecutive_failures` in the status rows follows the same rule.
- **Presence and status.** Online/offline changes are published to the pool's subscribers and observers (the tray marks the server offline). The control socket answers `GetServerConnections` with one row per server — state, negotiated protocol, whether the stream is up, last-seen and probe round-trip time, consecutive failures, pending retry delay, failure kind and a credential-free error — which `ah servers status` prints.
- **Open streams.** A server bounds the streams one connection may hold at once (a hyper server's default is 200 concurrent streams), and every long-lived stream on the pooled connection holds one of them for as long as it is open. Once they are all taken, each new request waits until the daemon's request timeout resets it, and a server closes a connection after enough such resets (hyper's default is 20): devices' connections were closed that way every 10 to 60 minutes on 2026-12-09, and gpu-server-002 was offline for 40 minutes. So the daemon counts every long-lived stream it holds open on each server's connection, by kind, for exactly as long as the stream is open, however it ends: `pool` (the tray feed above), `reverse_stream` (Auto-Daemonization's daemon channel), `lifecycle_feed` (§3.2), `elevated_events` and `elevated_pty` (an elevated session's two streams, §3.2), `fleet_events` (a remote session's events relayed to a local fleet view) and `attach_reply` (a relayed attachment's reply body, streamed for the attachment's life). Each status row carries the non-zero counts as `open_streams`, and when one server's total reaches 150 the daemon logs a WARN (`upstream_open_streams_high`) naming every kind's count, once, until the total falls below 100 again (`upstream_open_streams_normal`).
- **Catalog changes.** The pool is reconciled at startup, by the `servers` config-reload subsystem (`ah servers add|remove`), and by a 5-second re-read of the catalog file, so adding, removing, enabling, disabling or editing an entry takes effect without a restart; an unchanged entry keeps its connection.
- **Diff recovery (Federated-Remote-Daemon M2).** The coarse lifecycle feed (§3.2) carries a resume cursor; the daemon keeps the cursor of the last change it applied per server across reconnects, so after an outage the server replays exactly the changes it missed and the daemon's session index converges without listing anything. It lists the server's sessions only when the server cannot replay (first connection, a cursor older than the server's replay window, a server restart).

### 3.2 Adaptive Traffic Throttling (Smart Subscriptions)

To prevent network saturation, cloud egress charges, and excessive local CPU load across large fleets, the daemon employs an **adaptive subscription model**:

1. **Coarse Lifecycle Subscription (Default / Ambient)**:
   - When no local UI is actively inspecting a remote session, the daemon subscribes only to high-level lifecycle events:
     - `SessionCreated`, `SessionStatusChanged`, `SessionCompleted`, `SessionFailed`
     - Per-server token rate snapshots (for system tray rollup)
   - Bandwidth consumption in this state is negligible (~few bytes/sec per server).
2. **Granular Telemetry Elevation (On-Demand / Active View)**:
   - When a local UI surface (TUI dashboard, WebUI tab, or `ah session attach` CLI process) focuses, opens, or attaches to a remote session:
     - The UI informs the local daemon (`SubscribeSessionEvents(session_id)`).
     - The daemon dynamically elevates its upstream subscription for that `session_id` to stream fine-grained events: PTY output chunks, tool invocation payloads, and diff snapshots.
     - Keystrokes or prompts from the local UI are relayed over the existing upstream connection (`POST /api/v1/sessions/{id}/prompt`).
3. **Automatic Downgrade**:
   - When the user detaches, closes the tab, or scrolls away from the session in the dashboard, the local daemon detects that zero local subscribers remain.
   - It signals the upstream server to stop streaming fine-grained frames, returning to the coarse ambient subscription.

**As implemented (Federated-Remote-Daemon M2).**

- **Lifecycle feed (server).** `GET /api/v1/session-lifecycle/events` is an authenticated, tenant-scoped Server-Sent Events stream (scoped like `GET /api/v1/sessions`: the caller's organization, then [Resource Ownership](Organizations-and-Teams.md#resource-ownership)). Frames: `lifecycle` (a `SessionLifecycleEvent`: `kind` = `session_created`, `session_status_changed`, `session_completed` — any terminal status, the `status` field says which, so `SessionFailed` is `session_completed` with `status: failed` — or `session_removed`; plus session id, status, previous status, agent, credential-free repository URL and timestamps), `resync` and `caught_up`. Each `lifecycle` frame's SSE `id` is a cursor `<epoch>-<seq>`; `?after=<cursor>` (or `Last-Event-ID`) replays exactly the later changes and then sends `caught_up`. A missing, malformed, foreign-epoch or too-old cursor gets `resync` first: the client lists the sessions and continues on the same stream. The source is a per-process journal the session stores fill at every status change (creation, `update_session`, the recorder's terminal publication, a refresh that finds a newer durable status, deletion) and at a direct session's registration (`PUT /api/v1/sessions/{id}/direct`: the first as its creation, a later one that changes its status as that change; the registration writes its row itself, so it records the change in the journal without adding an event to the origin's recording), keeping the last 4096 changes. The journal survives a server restart (Hub Hot-Path Performance HHP-M3, L9): it is written beside the server's database within a second of each change (its epoch, its replay window, and the status it last published of each session still active), and a starting server continues it. The epoch stays the same, so a cursor from before the restart replays what its client missed instead of resyncing every daemon at once. Numbering resumes past a gap, so a cursor naming a change the previous process made after it last wrote the journal resyncs. Each session last published as active is compared with its row, and a change made while the server was down (such as a start-up settling a session whose recorder is gone) is published as a change. A server whose journal file is missing or unreadable starts a new epoch, as before. Contract: `ah_rest_api_contract::session_lifecycle`.
- **Coarse sync (daemon).** `ah_server::lifecycle_sync` follows each pooled server's feed through `ServerConnectionPool::client` (one more HTTP/2 stream on the server's one connection) into `ah_server::session_index::RemoteSessionIndex` (session id → server, executor, status, agent, repo, timestamps; per-server sync state). Servers without the feed are refreshed from their session list every 60 s while online. Such a server predates keyset pages too, so the refresh reads it by `offset`: each page also reads the sessions before it, about H²/400 rows a refresh for a list of H sessions in pages of 200. The control socket answers `GetRemoteSessions` with the index.
- **Origin (Self-Hosted-Fleet M13).** A session's origin is its server (the catalog name) and, when it runs on an enrolled executor, that executor. Each `lifecycle` frame carries `executor`, filled in by the server when it sends the frame exactly as `GET /api/v1/sessions/{id}/info` reports `executorId` (the session's executor route, else the executor its placement assigned it to in `hosted_executor_assignments`, read in the caller's tenant scope), so a replayed change names where the session runs now. The session list a resync reads does not say; for the sessions in progress whose executor the index does not know yet, the sync asks `GET /api/v1/sessions/{id}/info`, eight at a time over the pooled connection. An executor once known is kept when a later frame or resync omits it.
- **Elevation and downgrade (daemon).** `SubscribeSessionEvents(session_id[, server])` on the control socket elevates the session: the daemon opens `GET /api/v1/sessions/{id}/events` and `GET /api/v1/sessions/{id}/pty` through the pooled client and fans their frames out to every local subscriber as `SessionStreamFrame` pushes (a late subscriber starts from the frames already streamed). Each subscription holds a lease counted down on drop — `UnsubscribeSessionEvents`, the control connection closing, or the forwarding task ending — and at zero the elevation is aborted, which resets both upstream streams. After a reconnect the event stream resumes from its history cursor; the PTY stream restarts with the server's backlog (`connected { resumed: true }`). There is no separate "stop" call to the server: closing the stream is the signal.
- **Local WebUI (Self-Hosted-Fleet M15).** The daemon's REST API lists the index's sessions in `GET /api/v1/sessions` with their origin (the `agentHarbor.server` and `agentHarbor.executorId` labels) and follows each one's status on its `/events` stream from the index alone, so the session cards stay live without elevating anything. The WebUI terminal panel's `GET /api/v1/sessions/{id}/terminal` of a fleet session is the elevation trigger: the daemon holds an elevation lease for as long as the socket is open and attaches the terminal through the same opener as `ah session attach` (§3.5).

**Resync walk (daemon)** `[status:approved]`. Approved by the operator on 2026-12-11 (relayed by agent-upgrades); built by Hub Hot-Path Performance HHP-M11. A resync reads the server's session list newest first, by keyset ([API.md § List Sessions](REST-Service/API.md#list-sessions)): the first request is `GET /api/v1/sessions?perPage=200`, and each next one follows the response's `nextPage` (`after=<cursor>`) as given. Each session is read once, and each page costs the server the same wherever it is in the list. Pages read by keyset do not move: a session created during the walk sorts before the pages read or is listed in order, and a deletion shifts no later page, so the walk misses no session that lives through it. The changes made during the walk come from the feed. The walk belongs to the `resync` frame that asked for it, and once its last page is read the daemon rebuilds the server's part of the index from the sessions read, so a session absent from a completed walk leaves the index, and then reads the feed's changes after that frame's cursor: a session deleted after its page was read leaves the index by its `session_removed`, and one created above the first page arrives by its `session_created`. The walk is kept in the daemon's local database per server as each page is read: the `resync` frame's cursor (and with it the server's epoch), the cursor of the last page read, and the sessions read. A relaunched daemon opens the feed at the stored frame cursor. When the server can replay from it, the daemon reads the list from the page after the last one read, never from the first, and then applies the replay. When the server answers `resync` instead (another epoch, or a cursor past its replay window), the stored walk is discarded and the new resync starts at the first page. A completed walk is deleted. A server whose `nextPage` does not name `after=` (one from before keyset pages) is read by `offset`, each page starting one session inside the one before: a page that does not start with a session already read means sessions were deleted from the pages read and moved up onto them, and the walk reads further up the list until a page does (#675). Its walk is kept for a relaunch the same way, with its offset in place of the page cursor.

### 3.3 Federated Multi-Server TUI Dashboard & Concurrency

The local TUI dashboard (`ah tui` / `ah dashboard`) provides ambient awareness of the developer's entire working estate:

- **Universal Task Feed**: When `ah tui` launches, it queries the local daemon (`TaskManager::get_initial_tasks()`). The daemon returns a merged list of all tasks across:
  - Local workstation draft tasks and local executor runs
  - Tasks and sessions running on `Server A` (e.g. corporate cluster)
  - Tasks and sessions running on `Server B` (e.g. personal lab)
- **Origin Badges**: Each card in the "Existing Tasks" feed displays an origin indicator: `[local]`, `[work-server]`, `[home-lab]`.
- **Multiple Concurrent Dashboards**: Users can launch multiple `ah tui` instances simultaneously across different terminal windows or tmux sessions. Every dashboard instance connects to the local daemon via loopback IPC; state and event subscriptions are multiplexed by the daemon with zero redundant remote network calls.

### 3.4 Multiplexer Awareness: Local Panes vs. Remote Session Views

The local dashboard seamlessly bridges local process multiplexing and remote session interaction:

- **Local Dashboard-Spawned Sessions**: If a session was initiated locally via the dashboard's task launcher ("Go" button), the dashboard drives the configured local terminal multiplexer (e.g. tmux panes, native panes). Switching to the session focuses or splits the local multiplexer pane.
- **Remote & External Sessions**: For sessions executing remotely on an upstream server or another computer:
  - The dashboard recognizes that the task is external/remote.
  - Clicking "View" or pressing Enter embeds the **remote attach viewer** (powered by the same machinery as `ah session attach`).
  - The local daemon streams PTY frames from the upstream server into the dashboard's viewer widget and routes local input back to the remote session. No local git checkout or local agent process is required.

### 3.5 Transparent CLI Brokering

All session inspection and control commands (`ah session list`, `ah session view <id>`, `ah session attach <id>`, `ah session stop <id>`, `ah session prompt <id>`, `ah tasks`) follow the auto-daemonization protocol:

1. The CLI command connects to the local resident daemon on `control_sock`.
2. The daemon consults its in-memory **Session Routing Table**:
   - If `<id>` belongs to a local session, the daemon handles it directly against local storage and local processes.
   - If `<id>` belongs to a remote server (`Server A`), the daemon transparently proxies the command over its persistent connection to `Server A`.
3. **Zero Locality Friction**: The user does not need to know which server or machine is running a session. Running `ah session attach session-xyz` or `ah session stop session-xyz` works immediately from any terminal on the workstation.

**As implemented (Federated-Remote-Daemon M3).**

- **Routing table (daemon).** `ah_server::session_router::SessionRoutingTable`, held by the `UpstreamBroker`, maps a session id to `Locality::Local` or `Locality::Remote(<server>)`, in this order: a session the daemon's own session store holds (the store behind its loopback REST API, which the CLI's local path reads) is local; otherwise the M2 index of remote sessions (`RemoteSessionIndex::server_of`) names its server; a session the index does not list yet is asked for on every online server (`GET /api/v1/sessions/{id}`, in parallel, 5 s per server) before the call fails, and a hit is added to the index. Local first means a session that both this daemon and a server know is handled here. A session id names a session only together with its server: when the index or the discovery finds the id on more than one server, a request without a server name is answered `ambiguous` with the servers that claim it, and nothing is sent to any of them; the request is repeated with a server name.
- **Proxying.** A remote operation goes through the session's server's pooled client (`ServerConnectionPool::client`, taken per operation): one more HTTP/2 stream on the daemon's one connection to it, 60 s at most. A server that is not online is never dialled for it; the answer is its `GetServerConnections` row. The routing table does not run local operations: it answers `local` and the caller keeps its local path, so local sessions behave exactly as before.
- **Control socket.** Five requests appended after M2's (`GetSession`, `StopSession`, `SendSessionPrompt` — `SendPrompt` remains the task manager's follow-up prompt —, `GetSessionDiff` with an optional file path and `SessionFileDiffQuery`, `GetSessionTimeline`), each with an optional server name, all answered with a JSON `Result<SessionRouteReply, String>`: `local`; `remote` with the server's JSON answer; `remote_failed` with its HTTP status and problem detail; `server_offline` with the status row; `not_found` with the servers asked and those that could not be (offline ones, with their state); `ambiguous` with the servers that list the session id, for a request without a server name. `Err` is a daemon without a pool or a malformed session id. Replies never carry a credential.
- **CLI.** `ah session view`, `stop`, `prompt`, `diff` and `timeline` (and, since Self-Hosted-Fleet M13, `attach`) with no explicit target first ask a running daemon. A remote session's answer is printed exactly as the local one is (same text, same `--json` document, same exit status). `view` stays local-first (an explicit `--session-socket` / `--remote-via-daemon`, or a session socket on this machine, is used with no daemon call); a remote session is viewed read-only through the daemon's M2 elevation of it (`SubscribeSessionEvents`, rendering its PTY frames; typed keys are dropped and the log says so; the Share popup points at `ah session share --server`), and leaving the viewer releases the elevation. A session on an offline server fails with that server's state, last error and next retry. A session nobody knows takes the local path, whose error then names the servers that were asked.
- **Attach (Self-Hosted-Fleet M13).** `ah session attach <id>` with no explicit target, for a session this machine neither runs nor holds, asks the daemon with `AttachSessionTerminal {session_id, server, options}` (read-only, backlog, viewport). The routing table resolves the session as above; for a remote one the daemon opens the server's terminal WebSocket (`GET /api/v1/sessions/{id}/terminal?framing=binary`) with the pooled client's credential — the stored `ah login` session, renewed on a `401`, or the catalog API key — through the same transport, framing and reconnect `ah session attach --server` uses (`crates/ah-cli/src/session_attach.rs`), answers `remote`, and from then on bridges the control connection to the terminal as a raw session-socket byte stream, exactly as after `OpenSessionSocketTunnel`. The CLI renders it with the attach's usual terminal (repaint, input, detach key, predictive echo for a remote transport). Every other answer leaves the connection in request mode: `local` (the usual local attach), `server_offline` and `remote_failed` (the command fails with the reason), `not_found` (the usual path, whose error names the servers asked). Unlike the requests above, the attach is not a stream on the pooled HTTP/2 connection: a WebSocket upgrade is an HTTP/1.1 exchange (RFC 6455 §4.1), and carrying one over HTTP/2 (RFC 8441) is served by neither side's HTTP stack, so the daemon opens one connection to the server for as long as the attach lasts. The CLI still opens none, and the credential never leaves the daemon.
- **Fallback.** The pre-M3 behaviour is kept, unchanged, when the command names a target (`--server`, `--remote-server`, `--api-base-url` or their environment variables, or a configured `remote-server`), when no daemon is running (brokering never starts one; the local path decides that as before), and when the running daemon cannot broker (no pool, or a daemon that predates these requests, which closes the connection on a request it cannot decode). Brokering takes full session ids; prefix expansion still lists the local target's sessions.

### 3.6 Federated Search Across Upstream Servers & Enrolled Executors

The search function across all UI surfaces (the TUI filter bar search input, WebUI search bar, `ah tasks --search <query>`, `ah search --sessions <query>`, and `ah session search <query>`) is federated across a two-tier topology:

1. **Tier 1 (Client / Local Daemon → Local Node & Upstream Servers)**:
   - The client sends the search query to the local daemon.
   - The local daemon treats the **local workstation symmetrically as a contributing node**, executing concurrent searches across:
     - Local SQLite full-text search across local tasks, drafts, and local Agent Harbor sessions.
     - Local native scanner sweeping workstation agent stores (`~/.claude/projects/`, `~/.codex/sessions/`, OpenCode, etc.).
     - Parallel HTTP/gRPC search requests to all connected upstream servers: `GET /api/v1/search/sessions?q=<query>` (and `GET /api/v1/tasks?search=<query>`).
   - If no upstream servers are connected (or the workstation is offline), local search continues to discover and serve both local Agent Harbor and local agent-native sessions with full feature parity.

2. **Tier 2 (Upstream Servers → Enrolled Executors)**:
   - Upon receiving the search request, each upstream server queries its central database for Agent Harbor sessions.
   - Concurrently, the server **fans out the query to the enrolled executors in the caller's scope** via the control-plane RPC: `SearchNativeSessionsRequest`. [Federated-Session-Search.md](Federated-Session-Search.md) §3.3 defines the scope.
   - Each executor scans its local filesystem for **non-Agent-Harbor agent-native sessions** (Claude Code `~/.claude/projects/`, OpenAI Codex `~/.codex/sessions/`, OpenCode, Gemini, Goose, Grok, etc.).

3. **Hit Classification (`session_kind`)**:
   - Hits returned from executors explicitly indicate that they are **not Agent Harbor sessions** (`session_kind: "agent_native"`, `is_agent_harbor: false`, `has_filesystem_snapshots: false`).
   - The local daemon collects, deduplicates, and ranks the results by relevance and recency, returning a single merged list tagged with server and executor origin badges (`[local]`, `[server:work]`, `[native:claude]`).

4. **On-the-Fly Conversion & Inspection**:
   - Selecting an `agent_native` session hit does not require prior database ingestion. The executor executes a **native-format-to-AHR converter on the fly** (using `SessionFileWatcher` and `events_to_timeline`), streaming standard `SessionEvent` records to the server and UI to populate the session viewer.

5. **Resuming & Snapshotless Forking**:
   - Developers can resume the session on the executor or fork it into an Agent Harbor supervised session.
   - Native sessions ran outside Agent Harbor without historical filesystem copy-on-write snapshots, so a fork is snapshotless and carries the disclaimer of [Federated-Session-Search.md §7.2](Federated-Session-Search.md#72-forking-ah-session-fork-id--ah-session-branch-id).

For complete wire schemas, scanner mechanics, and conversion pipelines, see the authoritative specification in [`Federated-Session-Search.md`](Federated-Session-Search.md) and [`milestones/2026-09-25-Federated-Session-Search.milestones.org`](../milestones/2026-09-25-Federated-Session-Search.milestones.org).

### 3.7 Multi-Server Tray Icon & Fleet Activity Aggregation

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
       {
         "deviceName": "This Workstation (Local)",
         "activeAgents": 1,
         "tokensPerSec": 320.0,
         "online": true
       },
       {
         "deviceName": "Work OSS Server (Remote)",
         "activeAgents": 2,
         "tokensPerSec": 850.5,
         "online": true
       },
       {
         "deviceName": "Lab Server (Remote)",
         "activeAgents": 1,
         "tokensPerSec": 250.0,
         "online": true
       }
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
2. **Isolation**: An enrolled executor runs each session in a guest VM of its own when it is set to `session-runtime = guest`; a session gets the isolation its executor provides ([Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains)).
3. **Workstation Sovereignty**:
   - Users control remote task acceptance via `ah server remote-tasks [enable|disable]`.
   - When disabled, the local daemon runs only locally initiated tasks and ignores remote dispatch requests.
   - User approval policies (`ApprovalPolicy::always_human` vs `auto_within_boundary`) remain enforceable locally regardless of remote dispatch origin.

---

## 6. Planned Changes & Implementation Roadmap

Implementation tracking and verification criteria for Remote Mode live in:

- [`milestones/2026-09-24-Remote-Mode.milestones.org`](../milestones/2026-09-24-Remote-Mode.milestones.org) (Core CLI flags, user attribution, server catalog & tray rollup)
- [`milestones/2026-09-25-Federated-Remote-Daemon.milestones.org`](../milestones/2026-09-25-Federated-Remote-Daemon.milestones.org) (Persistent connection pool, adaptive throttling, federated dashboard, CLI brokering, federated search)

| Feature / Component                             | Status | Description                                                                                                                                                                                   |
| :---------------------------------------------- | :----: | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Direct API Base URL Flag (`--api-base-url`)** |   ✅   | Done (Remote-Mode M1): global `--api-base-url` / `AH_API_BASE_URL` selects the direct target and never starts or consults a daemon.                                                           |
| **OSS User Attribution**                        |   ✅   | Done (Remote-Mode M2): `[auth.api_keys]` and `X-User-Id` attribute tasks and question responses in single-user mode.                                                                          |
| **`[servers]` Configuration**                   |   🚧   | Done (Remote-Mode M3): `[servers.<name>]` catalog, `ah servers add/list/status/remove`, daemon reload. Open: aliasing the legacy `[[server]]` array.                                          |
| **Persistent Upstream Connection Pool**         |   ✅   | Done (FRD M1, M2): 1 persistent connection per server, probes, jittered backoff reconnect, status RPC, diff recovery; authenticated with the entry's `ah login` session (renewed) or API key. |
| **Adaptive Event Streaming**                    |   ✅   | Done (FRD M2): lifecycle feed with resume cursor, daemon session index with server and executor origin (Self-Hosted-Fleet M13), on-demand elevation and downgrade over the pool.              |
| **Federated TUI Dashboard**                     |   ☐    | Multi-dashboard support; unified task card list with origin badges; multiplexer-aware local vs remote attach (FRD M4, M5).                                                                    |
| **Transparent CLI Brokering**                   |   🚧   | Done (FRD M3, Self-Hosted-Fleet M13): `ah session view/stop/prompt/diff/timeline/attach` routed through the daemon's session routing table. Open: a federated `ah session list` (FRD M4).     |
| **Federated Search**                            |   ☐    | Parallel search broadcast across connected upstream servers and local database with merged results (FRD M6).                                                                                  |
| **Multi-Server Tray Aggregator**                |   ✅   | Done (Remote-Mode M4; fed by the connection pool since FRD M1): local and per-server activity merged, a dropped server marked offline.                                                        |

---

## 7. Related Specifications

- [`Local-Mode.md`](Local-Mode.md) — Base autonomous local architecture.
- [`Auto-Daemonization.md`](Auto-Daemonization.md) — Background daemon lifecycle, socket activation, and tray data feed.
- [`TUI-PRD.md`](TUI-PRD.md) — Terminal User Interface specification and federated dashboard layout.
- [`CLI/session.md`](CLI/session.md) — Interactive session attach, view, and remote control CLI specification.
- [`Agent-Harbor-GUI.md`](Agent-Harbor-GUI.md) — Desktop tray icon specification and `TrayActivity` contract.
- [`Executor-Enrollment.md`](Executor-Enrollment.md) — Protocol for registering and authenticating worker nodes.
- [`Fleet-Connect.milestones.org`](../milestones/Fleet-Connect.milestones.org) — Cross-host networking, relay transports, and routing.
- [`Session-Lifecycle.md`](Session-Lifecycle.md) — Lifecycle events, dormancy, and delivery mechanics.
- [`REST-Service/API.md`](REST-Service/API.md) — HTTP/REST API endpoints and schemas.
