-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261119000100_session_events_badge_request_index.

DROP INDEX IF EXISTS idx_session_events_badge_requests;
