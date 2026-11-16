-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The chat-platform installs (specs/External-Conversation-Routing.md
-- "`chat_org_installs` — per-tenant install of the bot in a network org") on
-- PostgreSQL. The relation existed only in the SQLite genesis, so on the
-- real-hosted plane every caller of `ChatOrgInstallStore` failed
-- (issues/2026-09-30-chat-org-installs-have-no-hosted-postgresql-store.org).
-- The columns, keys and indexes are the SQLite genesis ones; the SQLite twin of
-- this version changes nothing.
--
-- Hosted posture (specs/Hosted-Tenant-Isolation.md, class R): `ah-migrate`
-- converges the relation to the forced tenant floor on `org_id` with request
-- SELECT, INSERT and UPDATE (nothing deletes an install: revocation sets
-- `revoked_at`) and USAGE on the id sequence, which the inserts draw from
-- through the column default. Every hosted accessor runs in the install's
-- organization's signed transaction; the store refuses the lookups that name
-- no organization (a webhook's routing secret, a forge installation id, a
-- Slack team) on the hosted plane.

CREATE TABLE chat_org_installs (
    id                      bigserial NOT NULL,
    channel_id              text NOT NULL,
    channel_type            text NOT NULL,
    platform_org_id         text NOT NULL,
    platform_base_url       text,
    access_token_enc        bytea NOT NULL,
    org_id                  text NOT NULL,
    installed_by_ah_user_id text NOT NULL,
    installed_at            text NOT NULL,
    revoked_at              text,
    install_metadata        text,
    enterprise_id           text,
    CONSTRAINT chat_org_installs_pkey PRIMARY KEY (id),
    CONSTRAINT chat_org_installs_channel_id_fkey FOREIGN KEY (channel_id)
        REFERENCES channels(id)
);

CREATE UNIQUE INDEX idx_chat_org_installs_active_unique
    ON chat_org_installs USING btree (channel_type, platform_org_id, org_id)
    WHERE revoked_at IS NULL;

CREATE INDEX idx_chat_org_installs_enterprise_id
    ON chat_org_installs USING btree (channel_type, enterprise_id)
    WHERE enterprise_id IS NOT NULL AND revoked_at IS NULL;

CREATE INDEX idx_chat_org_installs_tenant
    ON chat_org_installs USING btree (org_id);
