-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261118000200_task_launch_params_session_index.

DROP INDEX IF EXISTS idx_task_launch_params_session;
