-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model.
--
-- Hosted posture (specs/Hosted-Tenant-Isolation.md, class B): the column
-- belongs to `badge_attributed_commits`, which only the badge service role
-- reaches; `ah-migrate` converges that posture, and a new column inherits
-- the table's privileges and policies.

ALTER TABLE badge_attributed_commits ADD COLUMN message_digest_sha256 text;
