-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The Delegated Agent Layer's stores on PostgreSQL
-- (specs/Delegated-Agent-Layer.md § "Database schema"). The seven relations
-- existed only in the SQLite migrations, so a hub on PostgreSQL failed every
-- delegated-agent request, its audit-log reaper and its draft enqueuer
-- (issues/2026-12-01-postgresql-mode-delegated-agent-stores-query-tables-postgresql-does-not-have.org;
-- FHA-AREQ3, milestone FHA-M4 of
-- milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org).
--
-- The columns, keys and indexes are the SQLite ones (the genesis, plus
-- `delegated_agents.workspace_uid` from 20261012000001_workspace_references and
-- the `org_id` that this version's SQLite twin adds to the sessions, the audit
-- log and the pending drafts). INTEGER is bigint (the stores read i64), REAL
-- is double precision, the JSON BLOBs are bytea, and the timestamps stay
-- RFC 3339 text; text the stores compare or order is COLLATE "C", so
-- PostgreSQL orders it byte-wise as SQLite's BINARY does.
--
-- Hosted posture: no hosted serving path reads or writes these relations.
-- `ah-migrate` puts all seven under the forced tenant floor on org_id with no
-- serving authority (UNSERVED_TENANT_TABLES).

CREATE TABLE delegated_agents (
    id                                text NOT NULL,
    org_id                            text NOT NULL,
    workspace_id                      text NOT NULL,
    name                              text NOT NULL,
    purpose                           text NOT NULL,
    created_by_ah_user_id             text NOT NULL,
    created_at                        text COLLATE "C" NOT NULL,
    updated_at                        text COLLATE "C" NOT NULL,
    status                            text NOT NULL,
    sandbox_profile_id                text NOT NULL,
    workspace_template_id             text NOT NULL,
    session_scope                     text NOT NULL,
    session_ttl_secs                  bigint NOT NULL,
    session_max_messages              bigint NOT NULL,
    session_max_concurrent            bigint NOT NULL,
    ampa_adapter_installs             bytea NOT NULL,
    custom_tools_per_adapter          bytea NOT NULL,
    network_agnostic_tools            bytea NOT NULL,
    external_mcp_tools                bytea NOT NULL,
    self_reflection_tool_enabled      bigint NOT NULL,
    self_reflection_scope             text NOT NULL,
    self_reflection_max_lookback_days bigint NOT NULL,
    feeds                             bytea NOT NULL,
    mention_triggers                  bytea NOT NULL,
    follow_list                       bytea NOT NULL,
    rate_inbound_per_hour             bigint NOT NULL,
    engagement_filter                 bytea NOT NULL,
    outbound_policy                   bytea NOT NULL,
    output_filters                    bytea NOT NULL,
    rate_outbound_per_hour            bigint NOT NULL,
    rate_outbound_per_day             bigint NOT NULL,
    rate_outbound_per_target_per_day  bigint NOT NULL,
    cost_budget_per_month_usd         double precision NOT NULL,
    display_name                      text NOT NULL,
    avatar_url                        text,
    bio                               text,
    cannot_impersonate                bytea NOT NULL,
    audit_log_level                   text NOT NULL,
    audit_retention_days              bigint NOT NULL,
    allow_lower_tier_sandbox          bigint NOT NULL DEFAULT 0,
    allow_wildcard_egress             bigint NOT NULL DEFAULT 0,
    paused_due_to_cost_budget         bigint NOT NULL DEFAULT 0,
    team_id                           text,
    workspace_uid                     text,
    CONSTRAINT delegated_agents_pkey PRIMARY KEY (id)
);

CREATE INDEX delegated_agents_tenant ON delegated_agents USING btree (org_id, status);
CREATE INDEX delegated_agents_workspace ON delegated_agents USING btree (workspace_id);
CREATE INDEX idx_delegated_agents_team ON delegated_agents USING btree (org_id, team_id);

CREATE TABLE delegated_agent_workspace_templates (
    id                    text NOT NULL,
    org_id                text NOT NULL,
    name                  text NOT NULL,
    description           text,
    components            bytea NOT NULL,
    ephemeral_dirs        bytea NOT NULL,
    created_by_ah_user_id text NOT NULL,
    created_at            text COLLATE "C" NOT NULL,
    updated_at            text COLLATE "C" NOT NULL,
    team_id               text,
    CONSTRAINT delegated_agent_workspace_templates_pkey PRIMARY KEY (id)
);

CREATE INDEX delegated_agent_workspace_templates_tenant
    ON delegated_agent_workspace_templates USING btree (org_id);

CREATE TABLE delegated_agent_sessions (
    id                 text NOT NULL,
    delegated_agent_id text NOT NULL,
    scope_key          text COLLATE "C" NOT NULL,
    sandbox_handle     bytea NOT NULL,
    workspace_path     text NOT NULL,
    executor_id        text NOT NULL,
    started_at         text COLLATE "C" NOT NULL,
    last_activity_at   text COLLATE "C" NOT NULL,
    expires_at         text COLLATE "C" NOT NULL,
    message_count      bigint NOT NULL DEFAULT 0,
    state              text NOT NULL,
    state_payload      bytea,
    org_id             text NOT NULL DEFAULT '',
    CONSTRAINT delegated_agent_sessions_pkey PRIMARY KEY (id),
    CONSTRAINT delegated_agent_sessions_delegated_agent_id_fkey
        FOREIGN KEY (delegated_agent_id) REFERENCES delegated_agents (id)
);

CREATE INDEX delegated_agent_sessions_expiry
    ON delegated_agent_sessions USING btree (state, expires_at);
CREATE INDEX delegated_agent_sessions_scope
    ON delegated_agent_sessions USING btree (delegated_agent_id, scope_key, state);
CREATE INDEX delegated_agent_sessions_tenant
    ON delegated_agent_sessions USING btree (org_id);

CREATE TABLE delegated_agent_audit_log (
    id                 bigserial NOT NULL,
    delegated_agent_id text NOT NULL,
    session_id         text,
    ts                 text COLLATE "C" NOT NULL,
    kind               text NOT NULL,
    payload            bytea NOT NULL,
    redactions_applied bytea,
    org_id             text NOT NULL DEFAULT '',
    CONSTRAINT delegated_agent_audit_log_pkey PRIMARY KEY (id)
);

CREATE INDEX delegated_agent_audit_log_da
    ON delegated_agent_audit_log USING btree (delegated_agent_id, ts);
CREATE INDEX delegated_agent_audit_log_kind
    ON delegated_agent_audit_log USING btree (delegated_agent_id, kind, ts);
CREATE INDEX delegated_agent_audit_log_session
    ON delegated_agent_audit_log USING btree (session_id, ts);
CREATE INDEX delegated_agent_audit_log_tenant
    ON delegated_agent_audit_log USING btree (org_id);

-- The audit log is append-only except retention
-- (specs/Delegated-Agent-Layer.md § "Security model", "Audit trail"): past
-- audit_retention_days a row is deleted, or at the Summary level its payload is
-- replaced by the redaction marker {"redacted":true}. Any other UPDATE is
-- refused here, as on SQLite (this version's SQLite twin); DELETE is the
-- retention reaper's and stays allowed.
CREATE FUNCTION delegated_agent_audit_log_retention_only() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.delegated_agent_id IS DISTINCT FROM OLD.delegated_agent_id
       OR NEW.session_id IS DISTINCT FROM OLD.session_id
       OR NEW.ts IS DISTINCT FROM OLD.ts
       OR NEW.kind IS DISTINCT FROM OLD.kind
       OR NEW.redactions_applied IS DISTINCT FROM OLD.redactions_applied
       OR NEW.org_id IS DISTINCT FROM OLD.org_id
       OR convert_from(NEW.payload, 'UTF8')::jsonb IS DISTINCT FROM '{"redacted":true}'::jsonb
    THEN
        RAISE EXCEPTION 'delegated_agent_audit_log is append-only: only retention may redact a payload';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER delegated_agent_audit_log_retention_only
    BEFORE UPDATE ON delegated_agent_audit_log
    FOR EACH ROW EXECUTE FUNCTION delegated_agent_audit_log_retention_only();

CREATE TABLE delegated_agent_cost_ledger (
    id            bigserial NOT NULL,
    org_id        text NOT NULL,
    agent_id      text NOT NULL,
    period_month  text COLLATE "C" NOT NULL,
    cost_cents    bigint NOT NULL DEFAULT 0,
    last_event_at text COLLATE "C" NOT NULL,
    CONSTRAINT delegated_agent_cost_ledger_pkey PRIMARY KEY (id),
    CONSTRAINT delegated_agent_cost_ledger_org_id_agent_id_period_month_key
        UNIQUE (org_id, agent_id, period_month)
);

CREATE INDEX ix_dao_cost_ledger_agent
    ON delegated_agent_cost_ledger USING btree (org_id, agent_id);

CREATE TABLE delegated_agent_outbound_counters (
    id          bigserial NOT NULL,
    org_id      text NOT NULL,
    agent_id    text NOT NULL,
    bucket_kind text NOT NULL,
    bucket_key  text COLLATE "C" NOT NULL,
    count       bigint NOT NULL DEFAULT 0,
    created_at  text COLLATE "C" NOT NULL,
    CONSTRAINT delegated_agent_outbound_counters_pkey PRIMARY KEY (id),
    CONSTRAINT delegated_agent_outbound_counters_org_id_agent_id_bucket_kind_bucket_key_key
        UNIQUE (org_id, agent_id, bucket_kind, bucket_key)
);

CREATE INDEX ix_dao_counters_agent
    ON delegated_agent_outbound_counters USING btree (org_id, agent_id, bucket_kind);

CREATE TABLE delegated_agent_pending_drafts (
    id                         text NOT NULL,
    delegated_agent_id         text NOT NULL,
    session_id                 text,
    scope_key                  text COLLATE "C" NOT NULL,
    target_install_id          text NOT NULL,
    target_reference           bytea NOT NULL,
    kind                       text NOT NULL,
    body                       text NOT NULL,
    body_format                text NOT NULL,
    rendering_hints            bytea,
    attachments                bytea,
    created_at                 text COLLATE "C" NOT NULL,
    expires_at                 text COLLATE "C" NOT NULL,
    correlated_notification_id text NOT NULL,
    decision                   text,
    decision_by                text,
    decision_at                text COLLATE "C",
    edited_body                text,
    reject_reason              text,
    sent_at                    text COLLATE "C",
    platform_message_id        text,
    adapter_extras             bytea,
    org_id                     text NOT NULL DEFAULT '',
    CONSTRAINT delegated_agent_pending_drafts_pkey PRIMARY KEY (id),
    CONSTRAINT delegated_agent_pending_drafts_delegated_agent_id_fkey
        FOREIGN KEY (delegated_agent_id) REFERENCES delegated_agents (id),
    CONSTRAINT delegated_agent_pending_drafts_session_id_fkey
        FOREIGN KEY (session_id) REFERENCES delegated_agent_sessions (id)
);

CREATE INDEX delegated_agent_pending_drafts_da
    ON delegated_agent_pending_drafts USING btree (delegated_agent_id, decision, created_at);
CREATE INDEX delegated_agent_pending_drafts_notification
    ON delegated_agent_pending_drafts USING btree (correlated_notification_id);
CREATE INDEX delegated_agent_pending_drafts_tenant
    ON delegated_agent_pending_drafts USING btree (org_id);
