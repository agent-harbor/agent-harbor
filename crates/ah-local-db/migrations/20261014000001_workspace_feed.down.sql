-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261014000001_workspace_feed. The workspace event log, every
-- subscriber's checkpoint and the commit producer's recorded tips are lost; a
-- later sweep takes a new baseline.

DROP TABLE IF EXISTS workspace_feed_refs;

DROP TABLE IF EXISTS workspace_feed_repositories;

DROP TABLE IF EXISTS workspace_feed_checkpoints;

DROP INDEX IF EXISTS idx_workspace_feed_events_org;

DROP TABLE IF EXISTS workspace_feed_events;
