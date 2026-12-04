-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The GitHub-Channel stores on PostgreSQL: the project bindings
-- (specs/External-Conversation-Routing.md "chat_project_bindings") and the
-- webhook delivery claims that de-duplicate retried deliveries. Both relations
-- existed only in the SQLite genesis, so a single-owner hub on PostgreSQL
-- failed every binding lookup and every delivery claim
-- (issues/2026-12-01-postgresql-mode-github-channel-stores-query-tables-postgresql-does-not-have.org;
-- FHA-AREQ3, milestone FHA-M4 of
-- milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org). The columns,
-- keys and indexes are the SQLite ones (the genesis, plus the nullable
-- `workspace_uid` that 20261012000001_workspace_references added to
-- chat_project_bindings and that WorkspaceReferences reads); the SQLite twin
-- of this version changes nothing.
--
-- Types: INTEGER is bigint (the stores read i64), and the timestamps stay
-- RFC 3339 text, as on SQLite. Text the stores compare or order is
-- COLLATE "C", so PostgreSQL orders it byte-wise as SQLite's BINARY does.
--
-- Hosted posture: no hosted serving path reads or writes either relation.
-- `ah-migrate` puts chat_project_bindings under the forced tenant floor on
-- org_id with no serving authority (UNSERVED_TENANT_TABLES), and revokes every
-- serving role's authority on chat_webhook_deliveries, which has no tenant
-- column: a delivery is claimed before it is routed to any organization
-- (UNSERVED_TENANTLESS_TABLES).

CREATE TABLE chat_project_bindings (
    id                    bigserial NOT NULL,
    channel_type          text NOT NULL,
    platform_project_id   text NOT NULL,
    platform_project_path text,
    org_id                text NOT NULL,
    workspace_id          text NOT NULL,
    bound_by_ah_user_id   text NOT NULL,
    bound_at              text COLLATE "C" NOT NULL,
    revoked_at            text COLLATE "C",
    workspace_uid         text,
    CONSTRAINT chat_project_bindings_pkey PRIMARY KEY (id)
);

CREATE UNIQUE INDEX idx_chat_project_bindings_active_unique
    ON chat_project_bindings USING btree (channel_type, platform_project_id)
    WHERE revoked_at IS NULL;

CREATE INDEX idx_chat_project_bindings_tenant
    ON chat_project_bindings USING btree (org_id);

CREATE INDEX idx_chat_project_bindings_workspace
    ON chat_project_bindings USING btree (workspace_id);

CREATE TABLE chat_webhook_deliveries (
    delivery_id  text NOT NULL,
    channel_type text NOT NULL,
    received_at  text COLLATE "C" NOT NULL,
    install_id   bigint,
    event_type   text,
    CONSTRAINT chat_webhook_deliveries_pkey PRIMARY KEY (delivery_id)
);

CREATE INDEX idx_chat_webhook_deliveries_channel_type
    ON chat_webhook_deliveries USING btree (channel_type);
