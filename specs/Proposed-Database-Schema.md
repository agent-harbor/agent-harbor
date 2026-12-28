# Proposed Database Schema (Multi-Tenant Access Point)

## Overview

This document is to describe the access point's database schema as the migrations build it.
The schema changes only by forward migrations, or by a flatten under
[Database-Promotion-Gates.md](Database-Promotion-Gates.md). `task_launch_params` stays a
table of its own. _Design choice, 2026-12-27._

☐ The table sections below still come from an earlier proposal for a new schema. Until each
one is compared with the migrations and corrected, the migrations in
`crates/ah-local-db/migrations/` are right wherever the two differ. Known differences: no
`tenants` or `executors` table exists (sections 1 and 11), `tasks` lacks most of the columns
listed in section 4, the search tables of section 8 don't exist, and three extension tables
(`extension_owner_grants`, `extension_setup_plans`, `extension_setup_records`) exist that
section 12 leaves out. The tenant column is `org_id`, not `tenant_id`. Section 13 (the
tenant-scoped history store) is a later, approved design and is not affected.

**What the earlier proposal wanted to change:**

- Add `tenant_id` to all tables from the start
- Properly track AHR recordings with metadata
- Support full-text and semantic search via extracted content (not raw event duplication)
- Keep `fs_snapshots` for Agent Time-Travel (links moments to filesystem snapshots)
- Keep `repos` and `workspaces` for organizational structure
- Keep `drafts` separate from `tasks` for ORM simplicity
- (Not done: `task_launch_params` was to be merged into `tasks`, and `kv`, `agents`,
  `runtimes` and the legacy `events` were to be dropped. All of them stay.)

**Design Principle for Search:**
AHR files are the source of truth for session recordings. Rather than duplicating
all events to the database, we extract searchable content (commands, errors, file
names, tool calls) into a search-optimized structure. This enables full-text search
and semantic search without data duplication.

## Schema Design

### Core Tables

#### 1. tenants

Tenant registration and metadata.

```sql
CREATE TABLE tenants (
    id TEXT PRIMARY KEY,                    -- UUID
    name TEXT NOT NULL,                     -- Display name
    slug TEXT NOT NULL UNIQUE,              -- URL-safe identifier
    status TEXT NOT NULL DEFAULT 'active',  -- active, suspended, deleted
    settings JSONB,                         -- Tenant-specific settings
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_tenants_slug ON tenants(slug);
CREATE INDEX idx_tenants_status ON tenants(status);

-- Bootstrap default tenant (tenant zero) for single-user deployments
-- This row is always present and used when deployment_mode = "single_user"
INSERT INTO tenants (id, name, slug, status) VALUES
    ('00000000-0000-0000-0000-000000000000', 'Default', 'default', 'active');
```

**Deployment Modes:**

The system supports two deployment modes configured via `deployment_mode` setting:

| Mode           | Default For | Authentication | Tenant Resolution  |
| -------------- | ----------- | -------------- | ------------------ |
| `single_user`  | SQLite      | None required  | Always tenant zero |
| `multi_tenant` | PostgreSQL  | JWT required   | From JWT claims    |

_Amended 2026-11-15:_ "Default For" is only the default inferred from the database URL
(`DeploymentMode::from_database_url`), and that inference is unchanged. The OSS fleet hub may
explicitly select `single_user` semantics **on PostgreSQL** (the single-owner PostgreSQL mode,
`AH_HUB_POSTGRES_URL`; [One-Click-Cloud-Launchers.md](One-Click-Cloud-Launchers.md) § Database
Profile Selection): one owner principal, API-key authentication, no JWT tenancy, no row-level
security. A PostgreSQL URL alone never selects it.

_Proposed 2026-12-25, pending approval:_ `deployment_mode` takes the two values above, also written
`single-user` and `multi-tenant`. A server does not start on any other value, and its error names
the value. Without a `deployment_mode`, it does not start on a database that is neither SQLite nor
PostgreSQL. A key of the `[server]` section that it does not know is named in a warning at start.

**Safety Guardrail:** In single-user mode, unauthenticated requests are _always_
assigned to tenant zero (`00000000-0000-0000-0000-000000000000`). There is no way
to access other tenants without JWT authentication. This ensures that even if
other tenants exist in the database, they remain protected.

This design avoids credential management friction for local/personal deployments
while maintaining security invariants at the middleware layer.

#### 2. repos

Repositories known to the system.

```sql
CREATE TABLE repos (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),

    -- Repository identity
    vcs TEXT NOT NULL DEFAULT 'git',        -- git, svn, etc.
    root_path TEXT,                         -- Local filesystem path
    remote_url TEXT,                        -- Remote URL (e.g., github.com/org/repo)
    default_branch TEXT,                    -- main, master, etc.

    -- Timestamps
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    -- Uniqueness within tenant
    UNIQUE(tenant_id, root_path),
    UNIQUE(tenant_id, remote_url)
);

CREATE INDEX idx_repos_tenant ON repos(tenant_id);
```

#### 3. workspaces

Named logical groupings for organizing tasks and sessions.

```sql
CREATE TABLE workspaces (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),

    -- Workspace identity
    name TEXT NOT NULL,
    external_id TEXT,                       -- External system reference (e.g., project ID)
    description TEXT,

    -- Optional repo association
    repo_id BIGINT REFERENCES repos(id),

    -- Timestamps
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    UNIQUE(tenant_id, name)
);

CREATE INDEX idx_workspaces_tenant ON workspaces(tenant_id);
CREATE INDEX idx_workspaces_external_id ON workspaces(tenant_id, external_id);
```

#### 4. tasks

First-class user work unit. The launch parameters are in `task_launch_params`, a table of
its own; the columns below still show the proposal that merged them.

```sql
CREATE TABLE tasks (
    id TEXT PRIMARY KEY,                    -- UUID
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    workspace_id BIGINT REFERENCES workspaces(id),
    repo_id BIGINT REFERENCES repos(id),

    -- User request
    prompt TEXT NOT NULL,                   -- User's original prompt

    -- Workspace/repo context
    workspace_path TEXT,                    -- Local workspace path on executor
    repo_branch TEXT,                       -- Git branch
    repo_commit TEXT,                       -- Git commit SHA

    -- Execution config
    agent_type TEXT,                        -- Agent type (claude-code, opencode, etc.)
    agent_config JSONB,                     -- Agent-specific configuration
    runtime_type TEXT,                      -- local, devcontainer, disabled
    runtime_config JSONB,                   -- Runtime-specific configuration

    -- Status
    status TEXT NOT NULL DEFAULT 'pending', -- pending, running, paused, completed, failed, cancelled

    -- Timestamps
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at TIMESTAMPTZ
);

CREATE INDEX idx_tasks_tenant ON tasks(tenant_id);
CREATE INDEX idx_tasks_workspace ON tasks(workspace_id);
CREATE INDEX idx_tasks_tenant_status ON tasks(tenant_id, status);
CREATE INDEX idx_tasks_tenant_created ON tasks(tenant_id, created_at DESC);
```

#### 5. drafts

Draft tasks before execution (separate from tasks for ORM simplicity).

```sql
CREATE TABLE drafts (
    id TEXT PRIMARY KEY,                    -- UUID
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    workspace_id BIGINT REFERENCES workspaces(id),

    -- Draft content
    description TEXT NOT NULL,
    repository TEXT,                        -- Repo URL or path
    branch TEXT,
    models TEXT,                            -- Comma-separated model list

    -- Status
    status TEXT NOT NULL DEFAULT 'draft',   -- draft, submitted, discarded

    -- Timestamps
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_drafts_tenant ON drafts(tenant_id);
CREATE INDEX idx_drafts_tenant_status ON drafts(tenant_id, status);
```

#### 6. sessions

Agent execution sessions within a task.

```sql
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,                    -- UUID
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    workspace_id BIGINT REFERENCES workspaces(id),
    repo_id BIGINT REFERENCES repos(id),

    -- Execution context
    executor_id TEXT,                       -- Which executor ran this session
    workspace_path TEXT,                    -- Workspace path on executor

    -- Recording (AHR file)
    recording_path TEXT,                    -- Path to .ahr file (relative to storage root)
    recording_size_bytes BIGINT,            -- Size of recording file
    recording_duration_ms BIGINT,           -- Duration in milliseconds
    recording_status TEXT DEFAULT 'recording', -- recording, finalized, archived
    -- How the server receives the recording (Fleet-Session-Archive.md §3
    -- "Session properties"): NULL when it ingests it from the running
    -- session; the current recording generation (from 1) when only the
    -- session's origin node uploads it, under recording generations (an
    -- imported session's). It gates the generation check of append and
    -- finalize, the QUIC ingest's refusal and the sub-session projection.
    -- Provenance (origin, native ids) is descriptive and lives in
    -- imported_sessions; filesystem snapshots are derived from the snapshot
    -- columns and fs_snapshots, never from how the session was created.
    recording_generation BIGINT CHECK (recording_generation IS NULL OR recording_generation >= 1),

    -- Session branching (Agent Time-Travel)
    parent_session_id TEXT REFERENCES sessions(id), -- If this is a SessionBranch
    parent_snapshot_id BIGINT,              -- FsSnapshot this was branched from
    branch_message TEXT,                    -- Injected message when branching

    -- Status
    status TEXT NOT NULL DEFAULT 'queued',  -- queued, provisioning, running, paused, completed, failed, cancelled
    exit_code INTEGER,                      -- Process exit code (null if still running)
    error_message TEXT,                     -- Error details if failed

    -- Timestamps
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ended_at TIMESTAMPTZ
);

CREATE INDEX idx_sessions_tenant ON sessions(tenant_id);
CREATE INDEX idx_sessions_task ON sessions(task_id);
CREATE INDEX idx_sessions_tenant_status ON sessions(tenant_id, status);
CREATE INDEX idx_sessions_tenant_started ON sessions(tenant_id, started_at DESC);
CREATE INDEX idx_sessions_executor ON sessions(executor_id);
CREATE INDEX idx_sessions_parent ON sessions(parent_session_id);
```

#### 7. fs_snapshots

Filesystem snapshots for Agent Time-Travel. Links SessionMoments to actual
filesystem snapshots (ZFS, Btrfs, AgentHarborFS). This is the database representation
of REC_SNAPSHOT records from AHR files, with the actual filesystem snapshot reference.

```sql
CREATE TABLE fs_snapshots (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,

    -- Snapshot identity
    label TEXT,                             -- Human-readable label (e.g., "post-clone", "pre-test")
    kind TEXT NOT NULL DEFAULT 'auto',      -- auto (tool boundary), manual, milestone

    -- Position in recording timeline
    ts_ns BIGINT NOT NULL,                  -- Wall clock timestamp (nanoseconds since epoch)
    pty_byte_offset BIGINT,                 -- Byte offset in PTY stream (for seek)

    -- Filesystem snapshot provider
    provider TEXT NOT NULL,                 -- zfs, btrfs, agentharborfs, git
    snapshot_ref TEXT NOT NULL,             -- Provider-specific reference (e.g., "pool/dataset@snap-001")
    snapshot_path TEXT,                     -- Mount path when mounted read-only

    -- Snapshot metadata
    metadata JSONB,                         -- Provider-specific details

    -- Timeline indexes (for time-travel navigation)
    expected_event_idx INTEGER,             -- Index into ExpectedEventTimeline
    observed_event_idx INTEGER,             -- Index into ObservedEventTimeline

    -- Timestamps
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_fs_snapshots_tenant ON fs_snapshots(tenant_id);
CREATE INDEX idx_fs_snapshots_session ON fs_snapshots(session_id);
CREATE INDEX idx_fs_snapshots_session_ts ON fs_snapshots(session_id, ts_ns);
CREATE INDEX idx_fs_snapshots_label ON fs_snapshots(session_id, label);
```

### Search Infrastructure

The schema supports configurable search features. Administrators can disable
search entirely, enable only basic search (task prompts), or enable full
content extraction. Configuration is set in the server config file.

#### Search Configuration

```toml
[search]
# Master switch: disabled | minimal | lightweight | full
strategy = "lightweight"

# Content types extracted for FTS (read only when strategy = full)
# Options: prompt, commands, tool_calls, errors, file_changes, summaries
index_content = ["prompt", "summaries"]

# Semantic search (embeddings; read only when strategy = lightweight or full)
embeddings_enabled = false
embeddings_model = "openai/text-embedding-ada-002"
embeddings_dimensions = 1536

# Background indexing
async_indexing = true          # Index after session ends vs real-time
reindex_on_startup = false     # Rebuild indexes on server start
```

**Strategy options:**

| Strategy      | FTS                                           | Embeddings | Storage | Use case                     |
| ------------- | --------------------------------------------- | ---------- | ------- | ---------------------------- |
| `disabled`    | No                                            | No         | None    | Minimal deployments, privacy |
| `minimal`     | Task prompts only                             | No         | Tiny    | Basic findability            |
| `lightweight` | Task prompts, plus session summary + keywords | Optional   | Small   | Balanced                     |
| `full`        | Task prompts, plus the `index_content` types  | Optional   | Larger  | Maximum searchability        |

`strategy` decides what is stored; the other keys refine it and never widen it:

| Strategy      | Populated                                                                                           | `index_content`   | `embeddings_enabled` |
| ------------- | --------------------------------------------------------------------------------------------------- | ----------------- | -------------------- |
| `disabled`    | nothing                                                                                             | ignored           | ignored              |
| `minimal`     | the task prompt index (below)                                                                       | ignored           | ignored              |
| `lightweight` | the task prompt index; `sessions.search_*` (8a)                                                     | ignored           | fills 8c when `true` |
| `full`        | the task prompt index; one `session_search_content` row per extracted item of each listed type (8b) | selects the types | fills 8c when `true` |

A query matches a session when its task's prompt matches, or when the
session's own search data under the active strategy matches. When a strategy
populates nothing, its columns and tables are left empty (they may still exist
in the schema for later enablement).

Every strategy except `disabled` keeps one expression index on the task
prompt:

```sql
CREATE INDEX idx_tasks_prompt_fts ON tasks
    USING GIN(to_tsvector('english', prompt));
```

#### 8a. Lightweight Search (Option D) - Session-level metadata

When `strategy = lightweight`, search metadata is stored directly on the
sessions table. AHR files remain the source of truth for detailed content.

```sql
-- Add these columns to sessions table (shown separately for clarity)
ALTER TABLE sessions ADD COLUMN search_summary TEXT;       -- AI-generated or extracted summary
ALTER TABLE sessions ADD COLUMN search_keywords TEXT[];    -- Extracted keywords/tags
ALTER TABLE sessions ADD COLUMN search_vector TSVECTOR;    -- Generated from summary + keywords (the prompt is matched through idx_tasks_prompt_fts)

-- Trigger to auto-update search_vector
CREATE OR REPLACE FUNCTION update_session_search_vector() RETURNS TRIGGER AS $$
BEGIN
    NEW.search_vector := to_tsvector('english',
        COALESCE(NEW.search_summary, '') || ' ' ||
        COALESCE(array_to_string(NEW.search_keywords, ' '), '')
    );
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER session_search_vector_update
    BEFORE INSERT OR UPDATE ON sessions
    FOR EACH ROW EXECUTE FUNCTION update_session_search_vector();

-- Full-text search index on sessions
CREATE INDEX idx_sessions_search_fts ON sessions USING GIN(search_vector);
CREATE INDEX idx_sessions_keywords ON sessions USING GIN(search_keywords);
```

**Lightweight search fields:**

| Field             | Source                    | Example                                                        |
| ----------------- | ------------------------- | -------------------------------------------------------------- |
| `search_summary`  | AI-generated or heuristic | "Fixed auth bug by adding null check to middleware"            |
| `search_keywords` | Extracted from content    | `["auth", "typescript", "npm", "test-failure", "src/auth.ts"]` |
| `search_vector`   | Auto-generated            | tsvector for FTS                                               |

#### 8b. Full Search (Option A) - Detailed content extraction

When `strategy = full`, detailed searchable content is extracted into
a separate table. This enables content-type filtering and precise seek positions.

```sql
CREATE TABLE session_search_content (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,

    -- Content type
    content_type TEXT NOT NULL,             -- prompt, command, tool_call, error, file_change, summary

    -- Searchable text
    content TEXT NOT NULL,                  -- Extracted text content

    -- Position in session (for linking back to recording)
    ts_ns BIGINT,                           -- Timestamp in recording
    pty_byte_offset BIGINT,                 -- Byte offset for seek

    -- Metadata
    metadata JSONB,                         -- Type-specific metadata (e.g., tool name, exit code)

    -- Full-text search (PostgreSQL)
    search_vector TSVECTOR GENERATED ALWAYS AS (to_tsvector('english', content)) STORED,

    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Full-text search index
CREATE INDEX idx_session_search_fts ON session_search_content USING GIN(search_vector);

-- Standard indexes
CREATE INDEX idx_session_search_tenant ON session_search_content(tenant_id);
CREATE INDEX idx_session_search_session ON session_search_content(session_id);
CREATE INDEX idx_session_search_type ON session_search_content(tenant_id, content_type);
```

**Content types extracted:**

| content_type  | Source                  | Example content                          |
| ------------- | ----------------------- | ---------------------------------------- |
| `prompt`      | Task prompt             | "Fix the authentication bug in login.ts" |
| `command`     | Shell commands from PTY | "npm test", "git commit -m '...'"        |
| `tool_call`   | Agent tool invocations  | "Read file: src/auth.ts"                 |
| `error`       | Error messages          | "TypeError: Cannot read property..."     |
| `file_change` | Files modified          | "Modified: src/auth.ts (+15, -3)"        |
| `summary`     | Periodic AI summary     | "Completed test fixes, moving to build"  |

#### 8c. Session Embeddings (shared by both strategies)

Vector embeddings for semantic search. Multiple chunks per session allow
searching long sessions effectively. Works with both lightweight and full strategies.

```sql
CREATE TABLE session_embeddings (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,

    -- Chunk identity
    chunk_index INTEGER NOT NULL,           -- Order within session (0, 1, 2, ...)
    chunk_type TEXT NOT NULL,               -- prompt, activity_window, summary, tool_sequence

    -- Content that was embedded
    chunk_text TEXT NOT NULL,               -- The text that was embedded
    chunk_tokens INTEGER,                   -- Token count (for context window tracking)

    -- Position in session (optional, for seek)
    start_ts_ns BIGINT,                     -- Start of chunk in recording
    end_ts_ns BIGINT,                       -- End of chunk in recording

    -- Vector embedding (requires pgvector extension)
    embedding VECTOR(1536),                 -- Dimension depends on model (1536 = OpenAI ada-002)

    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    UNIQUE(session_id, chunk_index)
);

-- Vector similarity search index
CREATE INDEX idx_session_embeddings_vector ON session_embeddings
    USING ivfflat(embedding vector_cosine_ops) WITH (lists = 100);

-- Standard indexes
CREATE INDEX idx_session_embeddings_tenant ON session_embeddings(tenant_id);
CREATE INDEX idx_session_embeddings_session ON session_embeddings(session_id);
CREATE INDEX idx_session_embeddings_type ON session_embeddings(tenant_id, chunk_type);
```

**Chunking strategy:**

| chunk_type        | Description                | Typical size     |
| ----------------- | -------------------------- | ---------------- |
| `prompt`          | Task prompt and context    | 1 chunk          |
| `activity_window` | Rolling window of activity | ~500 tokens each |
| `summary`         | Periodic or final summary  | 1-3 chunks       |
| `tool_sequence`   | Sequence of tool calls     | Variable         |

**Semantic search query example:**

```sql
-- Find sessions similar to a query (requires pgvector)
SELECT s.id, t.prompt, e.chunk_text,
       e.embedding <=> $query_embedding AS distance
FROM sessions s
JOIN tasks t ON t.id = s.task_id
JOIN session_embeddings e ON s.id = e.session_id
WHERE s.tenant_id = $tenant_id
ORDER BY e.embedding <=> $query_embedding
LIMIT 10;
```

### Search Strategy Comparison

| Aspect                 | Lightweight (D)                 | Full (A)                          |
| ---------------------- | ------------------------------- | --------------------------------- |
| Storage overhead       | Minimal                         | Higher                            |
| Query precision        | Session-level                   | Content-level                     |
| Seek to position       | No                              | Yes (via ts_ns)                   |
| Filter by content type | No                              | Yes                               |
| Setup complexity       | Simple                          | More complex                      |
| Best for               | Quick deployment, smaller scale | Large deployments, precise search |

Both strategies use `session_embeddings` for semantic search.

#### 9. feedback_requests

Human feedback requests during task execution.

```sql
CREATE TABLE feedback_requests (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,

    -- Request details
    feedback_type TEXT NOT NULL DEFAULT 'question', -- question, options, confirmation, information
    question TEXT NOT NULL,
    options JSONB,                          -- For multiple choice

    -- Rich content
    content_dir TEXT,                       -- Path to HTML content directory

    -- Response
    status TEXT NOT NULL DEFAULT 'pending', -- pending, answered, expired, withdrawn
    response JSONB,
    answered_at TIMESTAMPTZ,
    answered_by TEXT,                       -- User ID who answered

    -- Timestamps
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ
);

-- Indexes
CREATE INDEX idx_feedback_tenant ON feedback_requests(tenant_id);
CREATE INDEX idx_feedback_task ON feedback_requests(task_id);
CREATE INDEX idx_feedback_status ON feedback_requests(status);
CREATE INDEX idx_feedback_pending_expires ON feedback_requests(expires_at)
    WHERE status = 'pending' AND expires_at IS NOT NULL;
```

#### 10. audit_events

Security audit log for filesystem access decisions (sandbox).

```sql
CREATE TABLE audit_events (
    id BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    session_id TEXT,                        -- Optional correlation (NOT a FK - sandbox is independent)

    -- Event details
    event_type TEXT NOT NULL,               -- fs_access_decision, etc.
    path TEXT NOT NULL,                     -- Filesystem path accessed
    operation TEXT NOT NULL,                -- read, write, execute, etc.
    pid INTEGER NOT NULL,                   -- Process ID

    -- Decision
    allowed BOOLEAN NOT NULL,
    reason TEXT,                            -- Denial reason if not allowed
    details JSONB,                          -- Additional metadata

    -- Timestamps
    ts BIGINT NOT NULL,                     -- Unix timestamp (seconds)
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Indexes for security analysis
CREATE INDEX idx_audit_tenant ON audit_events(tenant_id);
CREATE INDEX idx_audit_session ON audit_events(session_id);
CREATE INDEX idx_audit_ts ON audit_events(ts);
CREATE INDEX idx_audit_path ON audit_events(path);
CREATE INDEX idx_audit_denied ON audit_events(tenant_id, ts) WHERE NOT allowed;
```

#### 11. executors

Registered executors (workers) for task execution.

```sql
CREATE TABLE executors (
    id TEXT PRIMARY KEY,                    -- UUID
    tenant_id TEXT NOT NULL REFERENCES tenants(id),

    -- Identity
    name TEXT NOT NULL,
    hostname TEXT,

    -- Capabilities
    os TEXT NOT NULL,                       -- linux, darwin, windows
    arch TEXT NOT NULL,                     -- x86_64, aarch64
    tags JSONB,                             -- Key-value tags for selection

    -- Connection
    status TEXT NOT NULL DEFAULT 'offline', -- online, offline, draining
    last_seen_at TIMESTAMPTZ,
    quic_address TEXT,                      -- QUIC endpoint address

    -- Timestamps
    enrolled_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Indexes
CREATE INDEX idx_executors_tenant ON executors(tenant_id);
CREATE INDEX idx_executors_tenant_status ON executors(tenant_id, status);
CREATE INDEX idx_executors_os ON executors(tenant_id, os);
```

#### 12. Extensions: no bespoke tables (all state is configuration)

The [Extensions](Extensions.md) subsystem adds **no tables of its own**. Enablement,
per-extension options, **and** the admin disabled/remediation state all live in the
reform's `config_fragments` table as the `extensions` fragment
(`(tenant_id, scope, scope_key, fragment_name = "extensions")` at the
`tenant` | `team` | `workspace` | `repo` scopes; see
[Configuration.md → Database Configuration Source](Configuration.md#database-configuration-source)
and [Extensions.md → Configuration-Backed Enablement](Extensions.md)):

- **Enablement** — `extensions.<name>.enabled = true | false`.
- **Options** — `extensions.<name>.options.<key> = <value>`.
- **Disabled state** — `extensions.<name>.disabled = true` with
  `extensions.<name>.disabled-reason`, an inline `extensions.<name>.remediation` message
  string, and an `extensions.<name>.remediation-file` file reference (an
  `ah-db://$org|$team/<name>` virtual file, an `ah-lib://<path>` asset, or a
  repo-relative path). Disabled
  state is configuration too: an admin's removal is a configuration act that drives
  the server's in-memory behavior and the end-user surface. On removal the
  tenant/team fragment sets `extensions.<name>.disabled = true` and **pins** it (in the
  fragment's `enforced` array), so no higher-precedence layer can resurrect a
  removed Extension — the pin is the fail-safe. Re-adding clears the disabled keys.

The general configuration engine merges the fragment across scopes; the resolver
excludes any Extension whose merged `extensions.<name>.disabled` is `true` and surfaces its
remediation. Because these are ordinary fragment keys, they inherit the reform's
provenance, `ah config <key> --explain`, and pin semantics with no extensions-specific
storage or inspection path.

> **The former `tenant_extras`, `workspace_extra_defaults`, and
> `repo_extra_defaults` tables are removed.** The [Plugin-Framework](Plugin-Framework.md)'s
> per-`(tenant, plugin)` enablement is likewise the resolved `extensions.<name>.enabled`
> keys — its historical ephemeral `AH_PLUGIN_HOST_ENABLEMENT_FILE` is regenerated
> from the merged configuration on reload as a read-only projection, so enablement
> **survives restart**. One model serves both agent-affecting and UI-surface
> Extensions.

#### 13. ☐ Tenant-scoped history store (FSA12)

The encrypted chat and session history follows the tenant rule of this
document. In the implemented schema the tenant column is `org_id`, not
`tenant_id`. The design is in
[Encrypted-Chat-History-Database.md § Tenant-scoped history](Encrypted-Chat-History-Database.md#-tenant-scoped-history-fsa12).
In summary:

- **Tenant zero is the single-user case, not a special case.**
  - A `single_user` deployment's history is tenant zero's history, and its
    one user owns all of it. Its key is the daemon's history master key, so
    an OSS installation keeps its data and its key as they are.
  - A `multi_tenant` deployment holds one history per organization. Within
    it, each member sees only their own chats; coding sessions follow the
    team filter.
- **One PostgreSQL database per tenant.** This is an operator requirement
  of 2026-11-17, not yet implemented
  ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#-planned-one-postgresql-database-per-tenant)).
  Once built, it supersedes this document's premise of one shared database with
  `tenant_id` on every table and app-level sharding by tenant. Inside a
  tenant's database `org_id` stays as a constant column, so that one schema
  serves the shared database, a tenant database and SQLite alike. A
  commercial tenant's history key is its database's encryption key, so
  per-tenant history keys arrive with the per-tenant database (operator
  decision, 2026-11-17); no history-key table is added to the shared
  database.
- **Every history table that holds tenant rows carries `org_id`**, and
  every member's table also carries `owner_user_id`.
  - On PostgreSQL the two are the first columns of every key.
  - On SQLite they are defaulted columns (tenant zero, and `''` for the
    one user), and the existing keys stay as they are
    ([Database-Migrations.md](../docs/Database-Migrations.md) rule 8).
  - This covers the sync-state tables (`chat_backfill_cursors`,
    `chat_sync_*`, `chat_accounts`, `chat_session_aliases`), which today
    exist only on SQLite.
- **Search on PostgreSQL is PostgreSQL's own full-text search.** It uses
  `tsvector` and `tsquery` with GIN indexes, and the `pg_trgm` extension,
  which the store requires, for substrings. Both were decided on
  2026-11-17, as the counterpart of SDS3's FTS5 in `history.sqlite`, and
  are built after SDS3.
- **Moving a tenant between deployments** is specified in
  [Tenant-Data-Moves.md](Tenant-Data-Moves.md) (approved 2026-11-24). Between OSS and the
  commercial platform a move keeps the tenant's ids and re-seals its
  history; a move into the commercial platform waits for the tenant's own
  database. A move between commercial deployments lifts the tenant's
  database, and that lift is specified in the platform repo's
  `specs/Platform-On-Prem-Migration.md` (operator decisions, 2026-11-17).

### Tables The Proposal Wanted To Drop

None of these tables is dropped by this document. The first migration creates `agents`,
`runtimes`, `events`, `kv` and `task_launch_params`. A table goes only by a forward migration,
or by a flatten:

| Table                | What the proposal said                                                             |
| -------------------- | ---------------------------------------------------------------------------------- |
| `agents`             | Agent config now embedded in `tasks.agent_config` JSON                             |
| `runtimes`           | Runtime config now embedded in `tasks.runtime_config` JSON                         |
| `events`             | Raw events stay in AHR files; search content extracted to `session_search_content` |
| `kv`                 | Completely unused, no references found in codebase                                 |
| `task_launch_params` | Merged into `tasks` table                                                          |
| `schema_migrations`  | Use sqlx migrations instead                                                        |

### Preserved Tables (with modifications)

| Table          | Status                                               |
| -------------- | ---------------------------------------------------- |
| `repos`        | Kept - organizational structure, tenant-scoped       |
| `workspaces`   | Kept - organizational structure, tenant-scoped       |
| `drafts`       | Kept separate - ORM mapping simplicity               |
| `fs_snapshots` | Kept - essential for Agent Time-Travel, restructured |

## Migration Strategy

The rules are in [Database-Promotion-Gates.md](Database-Promotion-Gates.md): a frozen
migration is never edited or deleted, except by a registered flatten. The migrations are in
`crates/ah-local-db/migrations/`, with the PostgreSQL ones in its `postgres/` directory.

### SQLite Compatibility Notes

For SQLite backend (development/testing):

- Use `TEXT` instead of `TIMESTAMPTZ`, store as ISO 8601
- Use `INTEGER` instead of `BIGSERIAL`
- Use `TEXT` instead of `JSONB`, store as JSON string
- No `BOOLEAN` type, use `INTEGER` (0/1)

## App-Level Sharding Design

For app-level sharding (M13), the schema supports routing by tenant:

```rust
pub struct ShardedDatabase {
    shards: HashMap<ShardId, Pool<Postgres>>,
    tenant_to_shard: HashMap<TenantId, ShardId>,
}

impl ShardedDatabase {
    pub fn get_pool(&self, tenant_id: &TenantId) -> &Pool<Postgres> {
        let shard_id = self.tenant_to_shard.get(tenant_id)
            .expect("Tenant not assigned to shard");
        &self.shards[shard_id]
    }
}
```

Shard assignment strategies:

1. **Hash-based**: `shard_id = hash(tenant_id) % num_shards`
2. **Directory-based**: Lookup table in a coordination database
3. **Range-based**: Tenant ID ranges per shard

The schema is designed so all queries for a single tenant hit only one shard.

## Indexes for Multi-Tenant Queries

All tables have `(tenant_id, ...)` composite indexes to ensure:

1. Tenant-scoped queries use index-only scans
2. Cross-tenant queries (admin) are still possible
3. Partition pruning works when partitioning by tenant_id

## Table Sizes and Retention

Estimated row counts per tenant per month:

| Table               | Rows/Tenant/Month | Retention                      |
| ------------------- | ----------------- | ------------------------------ |
| tasks               | ~100-1000         | Indefinite                     |
| sessions            | ~100-1000         | Indefinite                     |
| session_events      | ~10K-100K         | 90 days                        |
| recordings          | ~100-1000         | Indefinite (files may archive) |
| recording_snapshots | ~1K-10K           | Matches recording              |
| feedback_requests   | ~10-100           | Indefinite                     |
| audit_events        | ~100K-1M          | 30 days                        |
| executors           | ~1-100            | Indefinite                     |

Retention policies:

- `session_events`: Archive or delete after 90 days
- `audit_events`: Delete after 30 days (or archive to cold storage)
- `recordings`: Archive files to S3/GCS, keep metadata
