-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261114001100_direct_session_launcher.

ALTER TABLE direct_sessions DROP COLUMN launcher_user_id;
