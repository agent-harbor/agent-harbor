-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Channel symmetry (specs/Communication-Channels.md § "Channel Symmetry"): a
-- feedback request goes back on the channel its task arrived on. Mirrors the
-- SQLite migration of the same version, which explains each column.
--
-- Nothing here reads or rewrites existing rows: both relations are under
-- FORCE ROW LEVEL SECURITY on a converged hosted database, and a request
-- created before this migration has no recorded origin, which is the truth.

ALTER TABLE tasks ADD COLUMN origin jsonb;

ALTER TABLE feedback_requests ADD COLUMN origin jsonb;

ALTER TABLE feedback_requests ADD COLUMN origin_channel text;

ALTER TABLE feedback_requests ADD COLUMN channel_delivery jsonb;

CREATE INDEX idx_feedback_requests_origin_channel
    ON feedback_requests USING btree (org_id, origin_channel, created_at);
