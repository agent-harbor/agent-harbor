-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model. Replicas sharing this database see one binding per
-- session, so a session resumed or migrated through any replica keeps its
-- account, and the live per-account count is fleet-wide.

ALTER TABLE sessions ADD COLUMN associated_account text;
ALTER TABLE sessions ADD COLUMN associated_provider text;
ALTER TABLE sessions ADD COLUMN account_lineage text NOT NULL DEFAULT '[]';
ALTER TABLE sessions ADD COLUMN effective_allowed_providers text;
ALTER TABLE sessions ADD COLUMN effective_allowed_accounts text;
ALTER TABLE sessions ADD COLUMN history_exposed_repositories text NOT NULL DEFAULT '[]';

CREATE INDEX idx_sessions_org_account_status
    ON sessions (org_id, associated_account, status);
