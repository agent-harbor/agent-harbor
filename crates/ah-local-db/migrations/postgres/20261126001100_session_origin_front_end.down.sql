-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261126001100_session_origin_front_end.

ALTER TABLE sessions DROP COLUMN origin_front_end;
