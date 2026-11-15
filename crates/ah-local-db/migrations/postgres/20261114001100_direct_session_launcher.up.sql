-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (LRC-AREQ1, a direct session's launcher on record).
--
-- Hosted posture: as for 20261029000100_direct_sessions, the registration
-- route is served by single-user servers only, so no hosted serving path
-- reads or writes this column.

ALTER TABLE direct_sessions ADD COLUMN launcher_user_id text;
