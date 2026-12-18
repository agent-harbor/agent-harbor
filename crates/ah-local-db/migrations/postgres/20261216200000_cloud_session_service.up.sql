-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The service a cloud session runs on (specs/Cloud-Environments.md CENV-AREQ3,
-- § The `CloudService` trait and the registry; milestone CENV-M4 of
-- milestones/2026-12-15-Cloud-Environments.milestones.org): one of `claude`,
-- `codex`, `cursor`, `copilot`, `antigravity`, or empty for not known, which
-- is Claude Code (every row written before this migration). A launch fact,
-- written only through the record's merge rule
-- (`ah_domain_types::cloud_session::merge_cloud_session`). It holds no secret
-- material.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a defaulted column. A build that predates it names its columns in every
-- statement, so it neither reads nor clears `service`.
ALTER TABLE cloud_sessions ADD COLUMN service TEXT NOT NULL DEFAULT ''
    CHECK (service IN ('', 'claude', 'codex', 'cursor', 'copilot', 'antigravity'));
