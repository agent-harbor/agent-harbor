# Proposed Database Schema (Multi-Tenant Access Point)

## Overview

This document proposes a simplified, multi-tenant database schema for the Agent Harbor
access point. It replaces the existing 9-migration schema with a clean, unified design
that reflects actual software requirements.

**Key Changes:**

- Add `tenant_id` to all tables from the start
- Properly track AHR recordings with metadata
- Support full-text and semantic search via extracted content (not raw event duplication)
- Keep `fs_snapshots` for Agent Time-Travel (links moments to filesystem snapshots)
- Keep `repos` and `workspaces` for organizational structure
- Keep `drafts` separate from `tasks` for ORM simplicity
- Merge `task_launch_params` into `tasks`
- Drop truly unused tables: `kv`, `agents`, `runtimes`, legacy `events`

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

First-class user work unit. Contains all launch parameters (merged from task_launch_params).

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
filesystem snapshots (ZFS, Btrfs, AgentFS). This is the database representation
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
    provider TEXT NOT NULL,                 -- zfs, btrfs, agentfs, git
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

# What content to index for FTS (when strategy != disabled)
# Options: prompt, commands, tool_calls, errors, file_changes, summaries
index_content = ["prompt", "summaries"]

# Semantic search (embeddings)
embeddings_enabled = false
embeddings_model = "openai/text-embedding-ada-002"
embeddings_dimensions = 1536

# Background indexing
async_indexing = true          # Index after session ends vs real-time
reindex_on_startup = false     # Rebuild indexes on server start
```

**Strategy options:**

| Strategy      | FTS                | Embeddings | Storage | Use case                     |
| ------------- | ------------------ | ---------- | ------- | ---------------------------- |
| `disabled`    | No                 | No         | None    | Minimal deployments, privacy |
| `minimal`     | Task prompts only  | No         | Tiny    | Basic findability            |
| `lightweight` | Summary + keywords | Optional   | Small   | Balanced                     |
| `full`        | All content types  | Optional   | Larger  | Maximum searchability        |

When `strategy = disabled`, the search columns and tables are not populated
(but may still exist in schema for future enablement).

#### 8a. Lightweight Search (Option D) - Session-level metadata

When `search_strategy = lightweight`, search metadata is stored directly on the
sessions table. AHR files remain the source of truth for detailed content.

```sql
-- Add these columns to sessions table (shown separately for clarity)
ALTER TABLE sessions ADD COLUMN search_summary TEXT;       -- AI-generated or extracted summary
ALTER TABLE sessions ADD COLUMN search_keywords TEXT[];    -- Extracted keywords/tags
ALTER TABLE sessions ADD COLUMN search_vector TSVECTOR;    -- Generated from summary + keywords + prompt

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

When `search_strategy = full`, detailed searchable content is extracted into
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
SELECT s.id, s.prompt, e.chunk_text,
       e.embedding <=> $query_embedding AS distance
FROM sessions s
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

#### 12. tenant_extras

The tenant/team-wide **enabled set** for [Extras](Extras.md), each Extra's
user-settable options, and its disabled/remediation state. This is the
authoritative enablement record — it replaces the ephemeral, rewritten-on-change
plugin-enablement file (see the note below). Follows the `org_sso_configs` /
`share_grants` precedent: a typed, tenant-scoped row with a JSON `options`
column.

```sql
CREATE TABLE tenant_extras (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    extra_ref TEXT NOT NULL,                -- Extra reference: name[@version]

    state TEXT NOT NULL DEFAULT 'enabled',  -- enabled | disabled
    options JSONB,                          -- per-extra option values (typed by the manifest [[options]] schema)

    disabled_reason TEXT,                   -- set when state = 'disabled' (e.g. offered catalog entry removed)
    remediation_md TEXT,                    -- admin-supplied markdown shown on the disabled card / in `ah extras info`

    team_id TEXT,                           -- optional, nullable — future team-scoping (no first-class teams table yet)

    enabled_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    PRIMARY KEY (tenant_id, extra_ref)
);

CREATE INDEX idx_tenant_extras_tenant ON tenant_extras(tenant_id);
CREATE INDEX idx_tenant_extras_state ON tenant_extras(tenant_id, state);
```

- `state` drives the removal → disabled state machine: `enabled →
disabled(reason, remediation) → {re-enabled on re-add | purged on explicit
removal}`. A `disabled` `affects_sessions = true` Extra is excluded from every
  session's effective set (never injected); a `disabled` UI-plugin Extra renders
  a remediation card instead of its live surface.
- OSS-local uses the nil-UUID `DEFAULT_TENANT_ID`
  (`00000000-0000-0000-0000-000000000000`, tenant zero); the hosted platform
  uses real org UUIDs and registers this table into the forced-RLS layer.

#### 13. workspace_extra_defaults

Per-workspace default Extra set + option overrides, keyed on the `workspaces`
table.

```sql
CREATE TABLE workspace_extra_defaults (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    workspace_id BIGINT NOT NULL REFERENCES workspaces(id),
    extra_ref TEXT NOT NULL,                -- Extra reference: name[@version]

    options JSONB,                          -- per-workspace option overrides
    team_id TEXT,                           -- optional, nullable — future team-scoping

    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    PRIMARY KEY (tenant_id, workspace_id, extra_ref)
);

CREATE INDEX idx_workspace_extra_defaults_tenant ON workspace_extra_defaults(tenant_id);
CREATE INDEX idx_workspace_extra_defaults_workspace ON workspace_extra_defaults(tenant_id, workspace_id);
```

#### 14. repo_extra_defaults

Per-repository default Extra set + option overrides, keyed on the repository
catalog. Repository defaults apply to every workspace that includes the repo.

```sql
CREATE TABLE repo_extra_defaults (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    repo_id BIGINT NOT NULL REFERENCES repos(id),
    extra_ref TEXT NOT NULL,                -- Extra reference: name[@version]

    options JSONB,                          -- per-repository option overrides
    team_id TEXT,                           -- optional, nullable — future team-scoping

    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    PRIMARY KEY (tenant_id, repo_id, extra_ref)
);

CREATE INDEX idx_repo_extra_defaults_tenant ON repo_extra_defaults(tenant_id);
CREATE INDEX idx_repo_extra_defaults_repo ON repo_extra_defaults(tenant_id, repo_id);
```

The effective default set for a task is `UNION(tenant_extras,
workspace_extra_defaults, repo_extra_defaults)` (deduped by Extra name), then
per-task / per-role `--with` / `--without` overrides, then the monotonic policy
floor + entitlement gate + disabled-state clamp. All three tables live in the
single `ah-local-db` database (SQLite) with a `migrations/postgres/` twin, so the
same tables exist in **both** deployments; the platform **extends** the local
schema rather than owning a separate database. The tenant-scoped tables register
into the hosted forced-RLS layer (`platform/.../schema/rls.sql` +
`TENANT_SCOPED_TABLES` in `schema/mod.rs`) alongside `org_sso_configs` /
`share_grants`.

> **Supersedes the ephemeral plugin-enablement file.** The
> [Plugin-Framework](Plugin-Framework.md)'s per-`(tenant, plugin)` enablement —
> historically the ephemeral `AH_PLUGIN_HOST_ENABLEMENT_FILE` plus an in-memory
> map that was **not** rehydrated on boot — is superseded by rows in these
> tables. On host reload the enablement file is **regenerated from the
> database** as a read-only projection, so enablement **survives restart**. A
> pure `[[ui_plugins]]`-only Extra enables through the same rows, so one model
> serves both agent-affecting and UI-surface Extras.

### Dropped Tables

The following tables from the current schema are **dropped**:

| Table                | Reason                                                                             |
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

Since there are no production deployments:

1. **Drop all existing migrations** - Replace with single unified schema
2. **Use sqlx migrations** - Version-controlled SQL files in `migrations/` directory
3. **Initial migration** - `001_initial_schema.sql` contains the complete schema
4. **Separate files per backend** - `001_initial_schema.up.sql` for both SQLite and PostgreSQL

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
