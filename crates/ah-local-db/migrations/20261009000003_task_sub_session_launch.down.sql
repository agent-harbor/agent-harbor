-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261009000003_task_sub_session_launch.

ALTER TABLE tasks DROP COLUMN sub_session_launch;
