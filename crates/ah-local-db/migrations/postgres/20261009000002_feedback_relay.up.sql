-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Feedback relay across a provider-native hand-off. Mirrors the SQLite
-- migration of the same version, which explains each column.
--
-- Nothing here reads or rewrites existing rows: the relation is under FORCE
-- ROW LEVEL SECURITY on a converged hosted database, and no request created
-- before this migration was relayed, which is what NULL records.

ALTER TABLE feedback_requests ADD COLUMN relayed_from jsonb;

ALTER TABLE feedback_requests ADD COLUMN relay_key text;

CREATE UNIQUE INDEX idx_feedback_requests_relay_key
    ON feedback_requests USING btree (org_id, relay_key);
