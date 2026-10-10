-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Durable delivery of feedback requests on their origin channel. Mirrors the
-- SQLite migration of the same version, which explains the columns and the
-- state machine.
--
-- Nothing here reads or rewrites existing rows: the relation is under FORCE
-- ROW LEVEL SECURITY on a converged hosted database. Every existing row
-- therefore keeps the `done` default and is never re-delivered, which is the
-- at-most-once choice for a row whose delivery outcome this schema never
-- recorded.

ALTER TABLE feedback_requests ADD COLUMN delivery_state text NOT NULL DEFAULT 'done'
    CHECK (delivery_state IN ('pending', 'in_flight', 'done'));

ALTER TABLE feedback_requests ADD COLUMN delivery_lease_until text;

CREATE INDEX idx_feedback_requests_delivery_backlog
    ON feedback_requests USING btree (delivery_state, id)
    WHERE delivery_state <> 'done';
