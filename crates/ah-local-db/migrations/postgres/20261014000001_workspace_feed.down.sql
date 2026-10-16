-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261014000001_workspace_feed (PostgreSQL). See the SQLite file.

DROP TABLE IF EXISTS workspace_feed_refs;

DROP TABLE IF EXISTS workspace_feed_repositories;

DROP TABLE IF EXISTS workspace_feed_checkpoints;

DROP TABLE IF EXISTS workspace_feed_events;
