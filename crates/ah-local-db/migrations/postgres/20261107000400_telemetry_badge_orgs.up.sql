-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model. Flags are `bigint` so both backends decode them as i64.
--
-- Hosted posture (specs/Hosted-Tenant-Isolation.md, class B): the four badge
-- relations and `org_telemetry_badge_settings` are user-scoped cross-tenant
-- data that only the dedicated badge service role reaches. `ah-migrate`
-- converges that posture (`converge_badge_service`); this file only shapes
-- the relations.

ALTER TABLE badge_attributed_commits ADD COLUMN org_id text;
UPDATE badge_attributed_commits SET org_id = (
    SELECT sessions.org_id::text FROM sessions
     WHERE sessions.id = badge_attributed_commits.first_session_id);

ALTER TABLE badge_attributed_prs ADD COLUMN org_id text;
UPDATE badge_attributed_prs SET org_id = (
    SELECT sessions.org_id::text FROM sessions
     WHERE sessions.id = badge_attributed_prs.first_session_id);

ALTER TABLE user_telemetry_badge_configs
    ADD COLUMN hidden_org_ids text DEFAULT '[]'::text NOT NULL;

CREATE TABLE org_telemetry_badge_settings (
    org_id         text NOT NULL,
    badges_opt_out bigint DEFAULT 0 NOT NULL,
    updated_at     text NOT NULL,
    CONSTRAINT org_telemetry_badge_settings_pkey PRIMARY KEY (org_id),
    CONSTRAINT org_telemetry_badge_settings_opt_out_check CHECK (badges_opt_out IN (0, 1))
);
