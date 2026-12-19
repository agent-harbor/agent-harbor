# State Persistence

<!-- cspell:words DBSTATUS DIRECTONLY -->

This document specifies how Agent Harbor (AH) persists CLI/TUI state locally and how it aligns with a remote server. It defines selection rules, storage locations, and the **base local SQL schema** used by the local state database and mirrored (logically) by a single-node server. It is **not** the whole-system schema authority: the durable-HA tables (instance leases, shards/gateways, operations/commands, retirements, inventory leases, routing, policy-decision log, salvage-window extensions, event spool) are owned by [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) and related specs. The [schema-ownership index](#schema-ownership-index) below names each table's owner.

## Overview

- AH operates against one of two backends:
  - **Local SQLite**: the CLI performs state mutations directly against a per‑user SQLite database. Multiple `ah` processes may concurrently read/write this DB.
  - **Remote REST**: the CLI talks to a remote server which implements the same logical schema and API endpoints.

Both backends share the same logical data model so behavior is consistent.

## Backend Selection

- If a `remote-server` is provided via the configuration system (or via an equivalent CLI flag), AH uses the REST API of that server.
- Otherwise, AH uses the local SQLite database.
- **Server deployments** select the durable backend by topology: a
  single-node server may use local SQLite; an **active-active** server
  fleet uses a **shared Postgres** (the `sqlx-postgres` path) as the one
  source of truth that all replicas read/write. The instance-lease, work-
  queue, and fencing primitives in
  [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)
  rely on `SELECT … FOR UPDATE SKIP LOCKED` and conditional compare-and-
  swap, which require the Postgres backend in multi-replica mode.

All behavior follows standard configuration layering (CLI flags > env > project‑user > project > user > system).

## DB Locations

- Local SQLite DB, for a `release`-channel build:
  - Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/state.db`
  - macOS: `~/Library/Application Support/agent-harbor/state.db`
  - Windows: `%LOCALAPPDATA%\agent-harbor\state.db`
  - Custom (when `AH_HOME` is set): `$AH_HOME/state.db`

Development, test and CI builds never use the release paths by default: each
build has a compile-time **build channel**, and a `dev` build resolves its own
state root (`agent-harbor-dev/<checkout>/` beside the release one), as do the
daemon database, the credential store, the PID file and the sockets. Test
processes have no default at all. A database created under a retired genesis
migration is reset automatically at the same path, with the original kept in
`quarantine/` and its rows imported. The full path table, the opt-in for
sharing release state and the behaviour when a database carries another
build's migrations are in [Local-State-Isolation.md](Local-State-Isolation.md)
(DBISO-AREQ1 to DBISO-AREQ20).

SQLite is opened in WAL mode. Migrations are applied by the shared runner
([Database-Migrations.md](../docs/Database-Migrations.md)).

The `AH_HOME` environment variable can override the default database location. When set, the database file is located at `$AH_HOME/state.db` instead of the platform-specific default path (see [Configuration.md](Configuration.md)).

## Relationship to Prior Drafts

Earlier drafts described PID‑like JSON session records and a local daemon. These are no longer part of the design. The SQLite database is the sole local source of truth; the CLI talks directly to it.

## Schema-ownership index

This file defines the **base local schema only**. Every durable table lives in
exactly one owning spec + migration; nothing below is duplicated in the HA
tables and vice-versa. The `user_version` here tracks only the base-local
migrations; the HA tables carry their own migration lineage in the HA spec.

| Table(s)                                                                                                                                                                            | Owner spec / migration                                                                                                                                                                         |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `repos`, `workspaces`, `agents`, `runtimes`, `sessions`, `tasks`, `events`, `drafts`, `kv`                                                                                          | **this file** (base local schema)                                                                                                                                                              |
| `executors`, `executor_capabilities`, `executor_metadata`, `executor_history`                                                                                                       | **this file** (server executor state)                                                                                                                                                          |
| `executor_features`                                                                                                                                                                 | [Executor-Enrollment.md §6.8](Executor-Enrollment.md)                                                                                                                                          |
| `policy_decision_log`                                                                                                                                                               | [Executor-Enrollment.md §3.4.1](Executor-Enrollment.md) (route-level RBAC)                                                                                                                     |
| `execution_profile_revisions`, `execution_profile_bindings`, `execution_profile_binding_revisions`                                                                                  | [Execution-Profiles.md](Execution-Profiles.md#published-revisions-and-bindings) (immutable published revisions and binding pins)                                                               |
| `execution_contracts`                                                                                                                                                               | [Execution-Profiles.md](Execution-Profiles.md#admission) (immutable admitted execution contracts, persisted before dispatch)                                                                   |
| `binding_budgets`                                                                                                                                                                   | [Execution-Profiles.md](Execution-Profiles.md#binding-budgets) (binding spend ceilings; spend is derived from the binding's tasks)                                                             |
| `conversation_dispatches`                                                                                                                                                           | [External-Conversation-Routing.md](External-Conversation-Routing.md#conversation-dispatch) (inbound messages dispatched onto tasks: order, drafts, delivery receipts)                          |
| `imported_sessions`                                                                                                                                                                 | [Fleet-Session-Archive.md](Fleet-Session-Archive.md#3-import-flow) (imported sessions: provenance, the unique key and the native-file check values)                                            |
| `task_operations`                                                                                                                                                                   | [Graph-Workflows.md](Graph-Workflows.md#shared-operation-api) (durable task operations)                                                                                                        |
| `workspace_feed_events`, `workspace_feed_checkpoints`, `workspace_feed_repositories`, `workspace_feed_refs`                                                                         | [Workspace-Feed.md](Workspace-Feed.md#what-the-feed-carries) (workspace event feed, migration `20261014000001_workspace_feed`)                                                                 |
| `task_wait_events`                                                                                                                                                                  | [Graph-Workflows.md](Graph-Workflows.md#shared-operation-api) (events buffered for `wait` operations)                                                                                          |
| `workflow_runs`, `workflow_node_instances`                                                                                                                                          | [Graph-Workflows.md](Graph-Workflows.md#lowering-and-durable-execution) (durable workflow-graph runs and their node instances)                                                                 |
| `connector_proposals`, `connector_proposal_effects`                                                                                                                                 | [Department-SaaS-Connectors.md](Department-SaaS-Connectors.md#approval-proposals) (write-gated connector proposals and their effect log)                                                       |
| `recordings_index`, `chat_history_meta`, `chat_sessions`, `chat_blind_index`, `chat_fts_snapshots`, `chat_backfill_cursors`                                                         | [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md) & [ah-agent-record.md](ah-agent-record.md) (unified encrypted coding + chat session store & `.ahr` recording catalog) |
| `instance_leases`, `server_nodes`, `shards`, `executor_gateways`, `operations`, `commands`, `shard_retirements`, `inventory_leases`, `salvage_window_extensions`, `org_cell_routes` | [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) (durable-HA layer, PostgreSQL-normative)                                                                                |

**Hosted forced-RLS / security-scoped-tables coverage.** In hosted
multi-tenant mode every table that carries tenant-scoped rows MUST be under
forced row-level security, keyed on its tenant column, with the signed-org
`ah_tenant_isolation` policy. That covers the base local tenant tables **and**
every durable-HA table above. The alternative is an explicit review that the
request login cannot reach the table at all. A table carries tenant-scoped rows
when it has an `org_id`, `owner_org_id`, `tenant_id` or `tenant` column. A new
tenant table cannot ship without its convergence, a boot posture check, its
guardrail classification and a cross-tenant negative test through the real
request login. A table present in the schema but absent from the registry fails
the hosted boot assertion.

The registry itself is
[Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry). It gives every
tenant table's column, class and per-role privileges, how `ah-migrate` and the
platform converge them, and how the boot checks and the catalog guardrail
enforce them. It also lists the tables that are still
[known gaps](Hosted-Tenant-Isolation.md#known-gaps). The catalog-wide boot
refusal in the last sentence above is enforced today by the guardrail test, not
yet at boot ([enforcement gaps](Hosted-Tenant-Isolation.md#enforcement-gaps)).

The org→cell directory tables (`org_cell_routes` and its cache and history)
are in scope even though they hold routing metadata only, never tenant
execution state
([Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md#scaling-evolution-a-cell-based-topology-target)).
Each row is keyed by an org, so in a cell database they take the forced floor
with no serving authority. The reasoning is in
[Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#the-orgcell-directory-tables).

## SQL Schema (SQLite dialect)

This schema models repositories, workspaces, tasks, sessions, runtimes, agents, events, and server executor state. Filesystem snapshots are provider‑authoritative (ZFS/Btrfs/Git/AgentHarborFS) and are not duplicated in SQLite; the CLI may record minimal references in session events for convenience. It is the **base local schema**; the durable-HA tables are defined and versioned in their owning specs (see the [schema-ownership index](#schema-ownership-index)), not here.

````sql
-- Base-local schema versioning. `user_version` tracks ONLY the base-local
-- migrations in this file. The durable-HA tables (instance_leases, server_nodes,
-- shards, and the rest of the schema-ownership index) are authoritative in
-- Durable-Execution-State-and-HA.md and carry their own migration lineage;
-- in single-node SQLite mode they are materialized from that spec's migration
-- (20260618000002_add_instance_leases and successors), not redefined here.
PRAGMA user_version = 3;

-- Repositories known to the system (local path and/or remote URL)
CREATE TABLE IF NOT EXISTS repos (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  vcs           TEXT NOT NULL,                 -- git|hg|pijul|...
  root_path     TEXT,                          -- local filesystem root (nullable in REST)
  remote_url    TEXT,                          -- canonical remote URL (nullable in local)
  default_branch TEXT,
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  UNIQUE(root_path),
  UNIQUE(remote_url)
);

-- Workspaces are named logical groupings on some servers. Optional locally.
CREATE TABLE IF NOT EXISTS workspaces (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  name         TEXT NOT NULL,
  external_id  TEXT,                           -- server-provided ID (REST)
  created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  UNIQUE(name)
);

-- Agents catalog (type + version descriptor)
CREATE TABLE IF NOT EXISTS agents (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  name         TEXT NOT NULL,                  -- e.g., 'openhands', 'claude-code'
  version      TEXT NOT NULL,                  -- 'latest' or semver-like
  metadata     TEXT,                           -- JSON string for extra capabilities
  UNIQUE(name, version)
);

-- Runtime definitions (devcontainer, local, disabled, etc.)
CREATE TABLE IF NOT EXISTS runtimes (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  type         TEXT NOT NULL,                  -- devcontainer|local|disabled
  devcontainer_path TEXT,                      -- when type=devcontainer
  metadata     TEXT                            -- JSON string
);

-- Sessions are concrete agent runs bound to a repo (and optionally a workspace)
CREATE TABLE IF NOT EXISTS sessions (
  id           TEXT PRIMARY KEY,               -- stable ULID/UUID string
  repo_id      INTEGER NOT NULL REFERENCES repos(id) ON DELETE RESTRICT,
  workspace_id INTEGER REFERENCES workspaces(id) ON DELETE SET NULL,
  agent_id     INTEGER NOT NULL REFERENCES agents(id) ON DELETE RESTRICT,
  runtime_id   INTEGER NOT NULL REFERENCES runtimes(id) ON DELETE RESTRICT,
  multiplexer_kind TEXT,                       -- tmux|zellij|screen
  mux_session  TEXT,
  mux_window   INTEGER,
  pane_left    TEXT,
  pane_right   TEXT,
  pid_agent    INTEGER,
  status       TEXT NOT NULL,                  -- created|running|failed|succeeded|cancelled
  log_path     TEXT,
  workspace_path TEXT,                         -- per-task filesystem workspace
  started_at   TEXT NOT NULL,
  ended_at     TEXT
);

-- Tasks capture user intent and parameters used to launch a session
CREATE TABLE IF NOT EXISTS tasks (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  prompt       TEXT NOT NULL,
  branch       TEXT,
  delivery     TEXT,                           -- pr|branch|patch
  instances    INTEGER DEFAULT 1,
  labels       TEXT,                           -- JSON object k=v
  browser_automation INTEGER NOT NULL DEFAULT 1, -- 1=true, 0=false
  browser_profile  TEXT,
  chatgpt_username TEXT,
  codex_workspace  TEXT
);

-- Event log per session for diagnostics and incremental state
CREATE TABLE IF NOT EXISTS events (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  ts           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  type         TEXT NOT NULL,
  data         TEXT                             -- JSON payload
);

CREATE INDEX IF NOT EXISTS idx_events_session_ts ON events(session_id, ts);

-- Draft tasks that can be saved and resumed later
CREATE TABLE IF NOT EXISTS drafts (
  id           TEXT PRIMARY KEY,               -- stable ULID/UUID string
  description  TEXT NOT NULL,                  -- user-provided task description
  repository   TEXT NOT NULL,                  -- repository identifier (ID or URL)
  branch       TEXT,                           -- target branch name
  agents       TEXT NOT NULL,                  -- JSON array of selected agents with counts
  created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Key/value subsystem for small, fast lookups (scoped configuration, caches)
CREATE TABLE IF NOT EXISTS kv (
  scope        TEXT NOT NULL,                  -- user|repo|repo-user|system|...
  k            TEXT NOT NULL,
  v            TEXT,
  PRIMARY KEY (scope, k)
);

-- Example kv entries for TUI state persistence:
-- scope='user', k='tui.last_agents', v='[{"name":"claude-code","count":1}]'  -- Last selected agents
-- scope='repo-user', k='tui.last_branch', v='"main"'                        -- Last selected branch per repo

## TUI State Persistence

The TUI maintains user selections and preferences across sessions using the local database. This ensures a consistent experience and reduces repetitive configuration.

### Agent Selector State

The Agent Selector maintains the last selected agents/models across TUI sessions:

- **Storage**: Persisted in the `kv` table with scope `user` and key `tui.last_agents`
- **Format**: JSON array of selected agents with counts: `[{"name":"claude-code","count":1},{"name":"gpt-4","count":2}]`
- **Usage**: Used as default values when creating new draft task cards
- **Updates**: Automatically updated whenever a user confirms agent selection in the modal

### Repository and Branch Selections

Repository and branch selections are persisted per repository scope:

- **Repository**: Last selected repository stored with key `tui.last_repository`
- **Branch**: Last selected branch per repository stored with scope `repo-user` and key `tui.last_branch`
- **Scope**: Uses `repo-user` scope to maintain separate preferences per repository

## Server Executor State

The server (`ah server`) maintains executor state using a dual-layer architecture to optimize performance and reliability. This section defines what executor data is persisted and how it's managed.

### Persistent State (Database)

Permanent executor characteristics that survive server restarts are stored in SQLite:

```sql
-- Executor identity and enrollment
CREATE TABLE IF NOT EXISTS executors (
  executor_id         TEXT PRIMARY KEY,           -- SPIFFE ID (e.g., spiffe://org/ah/agent/node-123)
  enrollment_timestamp TEXT NOT NULL,             -- ISO 8601 timestamp
  identity_provider   TEXT NOT NULL,             -- spiffe|files|vault|exec
  identity_metadata   TEXT,                       -- JSON: cert info, SPIFFE details, etc.
  friendly_name       TEXT,                       -- Optional human-readable name
  owner_user          TEXT,                       -- Who enrolled this executor
  created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Hardware capabilities and resources (static)
CREATE TABLE IF NOT EXISTS executor_capabilities (
  executor_id         TEXT PRIMARY KEY REFERENCES executors(executor_id) ON DELETE CASCADE,
  os_name             TEXT NOT NULL,              -- linux|macos|windows
  os_version          TEXT NOT NULL,
  architecture        TEXT NOT NULL,              -- x86_64|arm64|aarch64
  cpu_cores           INTEGER NOT NULL,           -- Logical cores available
  memory_bytes        INTEGER NOT NULL,           -- Total RAM in bytes
  storage_bytes       INTEGER NOT NULL,           -- Ephemeral storage capacity
  gpu_info            TEXT,                       -- JSON: [{vendor, model, vram, driver}]
  supported_runtimes  TEXT NOT NULL,              -- JSON: ["devcontainer", "vm", "bare"]
  supported_agents    TEXT NOT NULL,              -- JSON: ["claude", "codex", "openhands"]
  network_tier        TEXT,                       -- bandwidth/latency classification
  ssh_endpoint        TEXT,                       -- host:port for SSH tunneling
  created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Labels, tags, and authorization policies (configurable)
CREATE TABLE IF NOT EXISTS executor_metadata (
  executor_id         TEXT PRIMARY KEY REFERENCES executors(executor_id) ON DELETE CASCADE,
  labels              TEXT,                       -- JSON: {"region": "us-west", "gpu": "true"}
  tags                TEXT,                       -- JSON: ["production", "high-mem"]
  authorization_rules TEXT,                       -- JSON: user→executor→verb permissions
  custom_config       TEXT,                       -- JSON: executor-specific settings
  security_policy     TEXT,                       -- JSON: sandbox policies, auth rules
  created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Historical enrollment and authorization events
CREATE TABLE IF NOT EXISTS executor_history (
  id                  INTEGER PRIMARY KEY AUTOINCREMENT,
  executor_id         TEXT NOT NULL REFERENCES executors(executor_id) ON DELETE CASCADE,
  event_type          TEXT NOT NULL,              -- enrolled|re_enrolled|revoked|disabled|etc.
  event_data          TEXT,                       -- JSON: details about the event
  event_timestamp     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_executor_history_executor_ts ON executor_history(executor_id, event_timestamp);
````

**Persistence Rules:**

- Executor identity and capabilities are permanent and rarely change
- Labels/tags can be updated by administrators
- Historical events are retained for audit and debugging

### Durable instance leases (provisioned-resource state)

Anything the server provisions on demand that **costs money or needs
cleanup** — ephemeral cloud VMs (SC13 adapters), devcontainers, pods,
Nomad allocs, local VMs — is recorded in a durable **instance-lease**
table _before_ it is created, and only marked terminal _after_ the
substrate confirms it is gone. This binding is **not** ephemeral: it must
survive a server crash or hot upgrade so a reconciler can re-adopt live
work and reap orphans (otherwise a crash mid-session leaks a billing
instance). The lease/`commands`/`server_nodes`/`executor_gateways`
schema, the crash-safe write-ahead invariants, the tag-based reaper, and
the fencing tokens that make this safe under multiple active-active
replicas are specified in
[Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md).
The session↔instance binding lives there (durable), not in the ephemeral
layer below.

As of Durable-Execution-State-and-HA.md **M1**, this is implemented: the
`instance_leases`, `server_nodes`, and `shards` tables exist in both the
SQLite and PostgreSQL dialects (migration `20260618000002_add_instance_leases`,
schema `user_version` 3), and a write-ahead `LeaseStore`
(`crates/ah-local-db/src/instance_leases.rs`) records a `creating` lease and
commits it **before** any substrate create (I1), stamps every created
resource with `lease_id` + `ah-owner=<deployment-id>` tags (I2), and only
marks a lease `terminated` after the substrate confirms the resource is gone
(I3). The session→instance binding is therefore **durable**, no longer
"volatile by design": it survives a server crash or hot upgrade so the
reconciler can re-adopt live work and reap orphans.

### Ephemeral State (In-Memory)

Runtime state that can be cheaply _reconstructed_ from durable data is
held in memory only:

- **Connection State**: Active QUIC connection handles, connection quality metrics (the _fact_ of which replica owns a connection is durable — see `executor_gateways` in the HA spec)
- **Heartbeat Data**: Recent timestamps, latency measurements, connection counters
- **Caches/indexes**: in-memory projections of the executor and lease tables for fast lookup

**Ephemeral State Management:**

- Automatically rebuilt from persistent data (executors + instance leases) on server startup
- Volatile by design - lost on server restart or crash, then **reconciled** against the durable lease table (never silently dropped)
- High-performance for runtime operations

> **Note (was previously here):** "Session Assignments / resource
> reservations / fleet coordination" used to be listed as volatile
> in-memory state. That was unsafe for on-demand instances — it is now
> durable via instance leases (above). Fleet leader/follower roles are
> replaced by **team-sharded ownership** (each team owned by one replica
> at a time; a durable `shards` row with a lease + `epoch` fencing token,
> claimed leaderlessly via `SELECT … FOR UPDATE SKIP LOCKED`) in the HA
> spec.

### State Synchronization

The server maintains consistency between persistent and ephemeral layers:

- **Startup**: Load executor identities/capabilities from DB into memory
- **Enrollment**: New executors written to DB, loaded into memory
- **Updates**: Configuration changes persisted to DB, reflected in memory
- **Cleanup**: Failed connections removed from memory, reconnection attempted
- **Health Checks**: Ephemeral state validated against persistent configuration

This dual-layer design ensures reliability (persistent data survives restarts) while maintaining performance (ephemeral data stays fast).

## Filesystem Snapshots

- The source of truth for snapshot state is the filesystem provider (ZFS/Btrfs/Git/AgentHarborFS). The local SQLite database does not include an `fs_snapshots` table.
- The CLI MAY record minimal snapshot references in the `events` table (e.g., `type = "snapshot-created"`) with a JSON payload such as `{ "provider": "zfs", "ref": "pool/dataset@ts", "path": "/pool/dataset" }` to aid UX and diagnostics.
- Any enumeration of snapshots for time‑travel or branching queries the provider directly rather than relying on a local mirror.

### Schema Versioning

- Migrations are versioned files applied by the shared runner and recorded in its tracking table, not `PRAGMA user_version`; the rules are in [Database-Migrations.md](../docs/Database-Migrations.md). What a build does when a database carries migrations it does not recognise (another channel's, another release's, renumbered or back-dated ones, or a retired lineage's) is defined in [Local-State-Classes.md](Local-State-Classes.md).

### Concurrency and Locking

- SQLite operates in WAL mode to minimize writer contention. Multiple `ah` processes can write concurrently; all writes use transactions with retry on `SQLITE_BUSY`.
- **A transaction that will write must write first.** A deferred SQLite transaction that reads before its first write holds a read snapshot. If another connection commits in between, the transaction cannot be promoted to a writer: it fails at once with `SQLITE_BUSY` (`SQLITE_BUSY_SNAPSHOT`), which the busy timeout cannot wait out. A read-then-write transaction therefore makes its first statement a write, so it takes the writer lock up front and waits its turn. That write is either the real, guarded write (`UPDATE … WHERE status = 'pending'`, then read back), or a no-op lock write, or `BEGIN IMMEDIATE`. Examples:
  - `PolicyDecisionLogStore::lock_chain_on` (`UPDATE policy_decision_log SET seq = seq WHERE 1 = 0`) as the first statement of the executor share;
  - the team-management guard `lock_team_in_org` (`UPDATE teams SET status = status`);
  - the invitation accept's org lock;
  - `LoginRequestStore::transition`'s guarded UPDATE;
  - `TaskStore::update`.

  On PostgreSQL the same statement is the row or advisory lock that serializes the operation under READ COMMITTED. A test for each such path holds the SQLite writer lock on a file-backed WAL database and requires the operation to wait and succeed. Example: `team_mutations_write_first_and_wait_for_a_concurrent_sqlite_writer`.

- **Every connection's page cache is sized by its pool.** On a SQLCipher file a page-cache miss reads the page and decrypts it (an HMAC-SHA512 and an AES pass per page). SQLite's default cache of about 2 MiB per connection holds little of a multi-gigabyte file's b-tree, so its interior pages are evicted and decrypted again on every miss. Every SQLite connection the hub opens sets `PRAGMA cache_size = -<KiB>` right after its key, from its pool's configured size. The connections are those of the pools `main`, `read`, `side`, `notification` and its poll pool `notification_poll`, and `history`, plus the `backup` connection. The sizes are per pool, from the hub option `sqlitePageCache` (per pool, in MiB). Unset, a pool keeps SQLite's default of about 2 MiB. The hub refuses to start when the sum over the pools of `max_connections` × cache exceeds the option's `budgetMiB` (default 1024, ceiling 2048). Pools keep their caches warm: a pool with a cache configured has no idle timeout and a connection lifetime of hours, and the `history` pool keeps at least one connection.
- **The page cache is observed per pool.** Every SQLite connection of the process can call `ah_db_status`. It is an SQL function registered once per process with `sqlite3_auto_extension`, before the first pool opens. It is `SQLITE_DIRECTONLY` (no schema, trigger or view can call it) and not deterministic. A pool's connection names its pool to the function when it connects. When a connection is released to its pool, the pool runs `SELECT ah_db_status()`, at most once a second per connection. The call reads the connection's `SQLITE_DBSTATUS_CACHE_HIT`, `SQLITE_DBSTATUS_CACHE_MISS` and `SQLITE_DBSTATUS_CACHE_USED` and adds their change since its last read to its pool's totals. The read never fails a release; a failed read is counted. The hub exports, per pool:
  - `ah_hub_db_page_cache_hits_total{pool}` and `ah_hub_db_page_cache_misses_total{pool}` (counters), and `ah_hub_db_page_cache_used_bytes{pool}` (gauge), each summed over the pool's connections;
  - `ah_hub_db_page_cache_budget_bytes{pool}` (gauge): the configured cache × `max_connections`;
  - `ah_hub_db_connections_closed_total{pool,reason}` (counter), since a closed connection's cache is lost. `lifetime` is a connection older than the pool's maximum lifetime. `idle` is one unused for the pool's idle timeout. `error` is any other close, such as a connection that failed;
  - `ah_hub_db_status_errors_total{pool}` (counter): failed status reads and failed pool namings.
- **Slow acquires are labelled by their own pool.** `sqlx` names no pool in its acquisition event, so `ah_hub_db_pool_acquire_duration_seconds{pool}` tells the pools apart by their slow-acquire thresholds, one per pool. `read` uses 1 s and `main` 2 s. `side`, `notification`, `notification_poll` and `history` use 2 s plus 1, 2, 3 and 4 ms. A slow `history` acquisition is therefore labelled `history`, not `main`.

- **SQLite keeps no global memory statistics.** The bundled SQLite (SQLCipher, through `libsqlite3-sys`) is built with `SQLITE_DEFAULT_MEMSTATUS=0`. `LIBSQLITE3_FLAGS` carries it, in `.cargo/config.toml`'s `[env]` for cargo builds and in `nix/workspace-rust-platform.nix` for the Nix builds. With the statistics on, every `sqlite3_malloc` and `sqlite3_free` in the process takes one global mutex (`SQLITE_MUTEX_STATIC_MEM`). That mutex is a contention point between connections, and under a recorder it accounted for 39 % of a daemon's atomic operations (59 % in a release build). The cost is that `sqlite3_memory_used`, `sqlite3_memory_highwater`, the `SQLITE_STATUS_MEMORY_USED` status, and the soft and hard heap limits (`sqlite3_soft_heap_limit64`, `PRAGMA soft_heap_limit`/`hard_heap_limit`) no longer track anything. Nothing in Agent Harbor uses them, and nothing may start to without turning the statistics back on. Test: `ah-local-db` `connection::tests::sqlite_is_built_without_global_memory_statistics`.

### Security and Privacy

- Secrets are never stored in plain text in this DB. Authentication with remote services uses OS‑level keychains or scoped token stores managed by the CLI and/or OS keychain helpers.

## Repo Detection

When `--repo` is not supplied, AH detects a repository by walking up from the current directory until it finds a VCS root. All supported VCS are checked (git, hg, etc.). If none is found, commands requiring a repository fail with a clear error.

## Workspaces

`--workspace` is only meaningful when speaking to a server that supports named workspaces. Local SQLite mode does not define workspaces by default. Commands that specify `--workspace` while the active backend does not support workspaces MUST fail with a clear message.
