-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261027000200_sessions_imported_marker.

ALTER TABLE sessions DROP COLUMN imported;
