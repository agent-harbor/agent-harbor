-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261208000100_session_delivery_prompt_status.

ALTER TABLE session_delivery_operations DROP COLUMN processed_at;
ALTER TABLE session_delivery_operations DROP COLUMN delivery_evidence;
