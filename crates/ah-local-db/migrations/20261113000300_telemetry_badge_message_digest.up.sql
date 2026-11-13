-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The private commit message digest of the per-user badge ledger
-- (specs/Public-Telemetry-Badges.md § "Commit & PR Deduplication Ledger",
-- "Commits without a patch id"; milestone M2 of
-- milestones/2026-10-22-Public-Telemetry-Badges.milestones.org).
--
-- A ledger row without a patch id (recorded before patch ids existed, a
-- merge, an empty commit) is counted once with another row of its repository
-- that carries the same commit message close in time. Each row keeps the
-- digest of its commit's message, SHA256("ah-badge-msg-v1:" || canonical
-- message); the message itself is never stored.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column. Rows written before it, or by a build that
-- predates it, have none and gain one when a session re-observes the commit
-- with a digest.
ALTER TABLE badge_attributed_commits ADD COLUMN message_digest_sha256 TEXT;
