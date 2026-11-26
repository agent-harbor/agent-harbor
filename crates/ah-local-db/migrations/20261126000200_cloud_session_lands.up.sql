-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- What `ah cloud land` did for a cloud session
-- (specs/3rd-Party-Agents/Claude-Code-Web.md § "What `land` records";
-- milestone CLD-M5 of milestones/2026-11-19-Cloud-Sessions.milestones.org).
--
-- `lands` is a JSON array of entries, one per landing target and source
-- ({target_repo, target_branch, source, step, status, detail, landed_commit,
-- host, updated_at_ms}), sorted by (target_repo, target_branch, source). It is
-- written only through the record's merge rule
-- (`ah_domain_types::cloud_session::merge_cloud_session`, which joins it per
-- key by the newer updated_at_ms). No entry holds secret material.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a defaulted column. A build that predates it names its columns in every
-- statement, so it neither reads nor clears `lands`.
ALTER TABLE cloud_sessions ADD COLUMN lands TEXT NOT NULL DEFAULT '[]';
