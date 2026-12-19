-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Inbound agent policies and the audit of the sessions they launch
-- (specs/Inbound-Agent-Policies.md § "Data Model" and § "The template's
-- fields"; milestone Inbound-Agent-Policies M0).
--
-- inbound_agent_policies: one row per policy of an organization: its match
-- dimensions (NULL is a wildcard), its priority, its session template (JSON,
-- validated against specs/Schemas/inbound-agent-policy-template.schema.json
-- before it is written), its version (bumped by every edit) and whether it is
-- a built-in (written the first time the organization's policies are read;
-- never deleted). `org_id` stands where the spec's sketch has `tenant_id`.
--
-- inbound_session_audit: one row per inbound event the policies decided: the
-- policy and version that decided it, the binding and grant tier resolved,
-- the session it launched (NULL when triage declined) and the decision.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new tables. A build before this migration resolves no policy.

CREATE TABLE inbound_agent_policies (
    id                TEXT PRIMARY KEY NOT NULL,
    org_id            TEXT NOT NULL,
    name              TEXT NOT NULL,
    channel_type      TEXT,
    install_id        INTEGER REFERENCES chat_org_installs (id),
    conversation_kind TEXT,
    binding_state     TEXT,
    grant_tier        TEXT,
    message_kind      TEXT,
    input_mode        TEXT,
    speaker_state     TEXT,
    endpoint_id       TEXT,
    priority          INTEGER NOT NULL DEFAULT 0,
    template          TEXT NOT NULL,
    version           INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1),
    built_in          INTEGER NOT NULL DEFAULT 0 CHECK (built_in IN (0, 1)),
    created_by        TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    UNIQUE (org_id, name)
);

CREATE TABLE inbound_session_audit (
    id                  TEXT PRIMARY KEY NOT NULL,
    org_id              TEXT NOT NULL,
    inbound_event_id    TEXT NOT NULL,
    policy_id           TEXT NOT NULL,
    policy_version      INTEGER NOT NULL,
    resolved_binding    TEXT,
    resolved_grant_tier TEXT,
    session_id          TEXT,
    decision            TEXT NOT NULL CHECK (decision IN ('launched', 'declined', 'deferred_to_manager')),
    created_at          TEXT NOT NULL
);

CREATE INDEX inbound_session_audit_org_event ON inbound_session_audit (org_id, inbound_event_id);
