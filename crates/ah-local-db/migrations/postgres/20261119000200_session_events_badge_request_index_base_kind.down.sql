-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261119000200_session_events_badge_request_index_base_kind: drops
-- only the index it created; the two-kind index of 20261119000100 stays.

DROP INDEX IF EXISTS idx_session_events_badge_requests_v2;
