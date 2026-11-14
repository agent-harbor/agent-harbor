-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Deletions of direct sessions that their origin has not acknowledged yet
-- (operator decision, 2026-11-12, specs/Session-Activity-States.md § How an
-- execution ends, decision 6; specs/REST-Service/API.md
-- `GET /api/v1/daemon-channel`, request kind `sessionDeleted`).
--
-- Deleting a direct session here removes its `sessions` row, and its
-- `direct_sessions` row with it, so the origin it was registered by is kept
-- in a row of its own: the server tells that origin over its reverse stream,
-- at the deletion and on every later stream, until the origin answers that it
-- holds no copy. The row then goes. No foreign key: the session row is gone.
CREATE TABLE direct_session_deletions (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    session_id TEXT NOT NULL CHECK (length(session_id) > 0),
    origin_device_id TEXT NOT NULL CHECK (length(origin_device_id) > 0),
    deleted_at TEXT NOT NULL,
    PRIMARY KEY (org_id, session_id)
);

CREATE INDEX idx_direct_session_deletions_origin
    ON direct_session_deletions (org_id, origin_device_id);
