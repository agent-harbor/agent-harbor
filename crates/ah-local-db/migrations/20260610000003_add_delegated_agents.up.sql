-- Delegated Agent Layer F.1: persistence schema.
--
-- See specs/Public/Delegated-Agent-Layer.md §"Database schema".
--
-- Five tables compose the layer:
--
--   * `delegated_agents`                       — the canonical configuration
--     record (tenant-scoped, soft-delete via `status = Revoked`).
--   * `delegated_agent_workspace_templates`    — separate so one template can
--     back many agents.
--   * `delegated_agent_sessions`               — per-thread / per-burst
--     ephemeral runtime records (F.4).
--   * `delegated_agent_audit_log`              — append-only host-owned audit
--     trail referenced by the self-reflection tool (F.12).
--   * `delegated_agent_pending_drafts`         — outbound drafts awaiting
--     human approval; correlated with notification rows (F.9).
--
-- Column encodings (must stay in sync with
-- `crates/ah-local-db/src/delegated_agents.rs`):
--
--   * Complex fields (enums with payloads, vectors of structs) are stored
--     as JSON bytes in `BLOB` columns. The spec text originally suggested
--     postcard; we use JSON because Phase A established (and AMPA E.4
--     confirmed) that postcard cannot round-trip serde adjacently-tagged
--     enums without an envelope, while JSON tolerates every shape and
--     remains dev-tool inspectable via `sqlite3`.
--
--   * Enum tag columns (`status`, `session_scope`, `self_reflection_scope`,
--     `audit_log_level`) hold the snake_case form of the Rust enum name
--     ("active", "thread", "own_threads_only", "summary"); decoded by the
--     Rust store via `serde::from_str` of the camelCase JSON form so the
--     wire shape lines up with the REST surface.
--
--   * Timestamps (`created_at`, `updated_at`, `started_at`, ...) hold RFC
--     3339 UTC strings — same convention as every other timestamp column
--     in the workspace.
--
-- Soft-delete: `DELETE /api/v1/delegated-agents/{id}` flips
-- `status` to `revoked` rather than removing the row, so audit-log
-- entries that reference the agent never become orphans. The list
-- handler filters revoked rows out by default.
CREATE TABLE delegated_agents (
    id                      TEXT PRIMARY KEY,         -- UUIDv7
    tenant_id               TEXT NOT NULL,
    workspace_id            TEXT NOT NULL,
    name                    TEXT NOT NULL,
    purpose                 TEXT NOT NULL,
    created_by_ah_user_id   TEXT NOT NULL,
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL,
    status                  TEXT NOT NULL,            -- active | paused | revoked | quarantined

    sandbox_profile_id      TEXT NOT NULL,
    workspace_template_id   TEXT NOT NULL,

    session_scope           TEXT NOT NULL,            -- thread | burst | single
    session_ttl_secs        INTEGER NOT NULL,
    session_max_messages    INTEGER NOT NULL,
    session_max_concurrent  INTEGER NOT NULL,

    ampa_adapter_installs            BLOB NOT NULL,   -- JSON Vec<String>
    custom_tools_per_adapter         BLOB NOT NULL,   -- JSON Map<String, Vec<String>>
    network_agnostic_tools           BLOB NOT NULL,   -- JSON Vec<String>
    external_mcp_tools               BLOB NOT NULL,   -- JSON Vec<String>
    self_reflection_tool_enabled     INTEGER NOT NULL, -- bool
    self_reflection_scope            TEXT NOT NULL,   -- own_threads_only | own_activity | own_tenant_history
    self_reflection_max_lookback_days INTEGER NOT NULL,

    feeds                   BLOB NOT NULL,            -- JSON Vec<MonitorFeed>
    mention_triggers        BLOB NOT NULL,            -- JSON Vec<MentionTrigger>
    follow_list             BLOB NOT NULL,            -- JSON Vec<FollowTarget>
    rate_inbound_per_hour   INTEGER NOT NULL,
    engagement_filter       BLOB NOT NULL,            -- JSON EngagementFilter

    outbound_policy         BLOB NOT NULL,            -- JSON OutboundPolicy
    output_filters          BLOB NOT NULL,            -- JSON Vec<OutputFilter>
    rate_outbound_per_hour  INTEGER NOT NULL,
    rate_outbound_per_day   INTEGER NOT NULL,
    rate_outbound_per_target_per_day INTEGER NOT NULL,
    cost_budget_per_month_usd REAL NOT NULL,

    display_name            TEXT NOT NULL,
    avatar_url              TEXT,
    bio                     TEXT,
    cannot_impersonate      BLOB NOT NULL,            -- JSON Vec<String>

    audit_log_level         TEXT NOT NULL,            -- summary | detailed | full_trace
    audit_retention_days    INTEGER NOT NULL,

    allow_lower_tier_sandbox INTEGER NOT NULL DEFAULT 0,
    allow_wildcard_egress    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX delegated_agents_tenant ON delegated_agents (tenant_id, status);
CREATE INDEX delegated_agents_workspace ON delegated_agents (workspace_id);

CREATE TABLE delegated_agent_workspace_templates (
    id                  TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL,
    name                TEXT NOT NULL,
    description         TEXT,
    components          BLOB NOT NULL,                -- JSON Vec<WorkspaceTemplateComponent>
    ephemeral_dirs      BLOB NOT NULL,                -- JSON Vec<String>
    created_by_ah_user_id TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
CREATE INDEX delegated_agent_workspace_templates_tenant
    ON delegated_agent_workspace_templates (tenant_id);

CREATE TABLE delegated_agent_sessions (
    id                  TEXT PRIMARY KEY,
    delegated_agent_id  TEXT NOT NULL REFERENCES delegated_agents(id),
    scope_key           TEXT NOT NULL,
    sandbox_handle      BLOB NOT NULL,                -- opaque to host; sandbox-system-specific
    workspace_path      TEXT NOT NULL,
    executor_id         TEXT NOT NULL,
    started_at          TEXT NOT NULL,
    last_activity_at    TEXT NOT NULL,
    expires_at          TEXT NOT NULL,
    message_count       INTEGER NOT NULL DEFAULT 0,
    state               TEXT NOT NULL                 -- provisioning | active | awaiting:<reason> | expired | terminated | failed
);
CREATE INDEX delegated_agent_sessions_scope
    ON delegated_agent_sessions (delegated_agent_id, scope_key, state);
CREATE INDEX delegated_agent_sessions_expiry
    ON delegated_agent_sessions (state, expires_at);

CREATE TABLE delegated_agent_audit_log (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    delegated_agent_id  TEXT NOT NULL,
    session_id          TEXT,
    ts                  TEXT NOT NULL,
    kind                TEXT NOT NULL,                -- inbound | tool_call | outbound | draft | approval | policy_violation | sandbox_event | filtered_inbound | engagement_reject | quota_exceeded
    payload             BLOB NOT NULL,                -- JSON payload (shape depends on kind)
    redactions_applied  BLOB
);
CREATE INDEX delegated_agent_audit_log_da
    ON delegated_agent_audit_log (delegated_agent_id, ts);
CREATE INDEX delegated_agent_audit_log_session
    ON delegated_agent_audit_log (session_id, ts);
CREATE INDEX delegated_agent_audit_log_kind
    ON delegated_agent_audit_log (delegated_agent_id, kind, ts);

CREATE TABLE delegated_agent_pending_drafts (
    id                      TEXT PRIMARY KEY,
    delegated_agent_id      TEXT NOT NULL REFERENCES delegated_agents(id),
    session_id              TEXT REFERENCES delegated_agent_sessions(id),
    scope_key               TEXT NOT NULL,
    target_install_id       TEXT NOT NULL,
    target_reference        BLOB NOT NULL,
    kind                    TEXT NOT NULL,
    body                    TEXT NOT NULL,
    body_format             TEXT NOT NULL,
    rendering_hints         BLOB,
    attachments             BLOB,
    created_at              TEXT NOT NULL,
    expires_at              TEXT NOT NULL,
    correlated_notification_id TEXT NOT NULL,
    decision                TEXT,                     -- approve | reject | edit_and_approve | expired
    decision_by             TEXT,
    decision_at             TEXT,
    edited_body             TEXT,
    reject_reason           TEXT
);
CREATE INDEX delegated_agent_pending_drafts_da
    ON delegated_agent_pending_drafts (delegated_agent_id, decision, created_at);
CREATE INDEX delegated_agent_pending_drafts_notification
    ON delegated_agent_pending_drafts (correlated_notification_id);
