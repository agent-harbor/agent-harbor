-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Direct sessions (specs/Auto-Daemonization.md § AHR streaming upstream,
-- step 0; specs/REST-Service/API.md `PUT /api/v1/sessions/{id}/direct`;
-- milestone M20 of milestones/2026-10-13-Self-Hosted-Fleet.milestones.org).
--
-- A direct session is a live session that runs on another machine and was
-- registered here by that machine's local daemon. On the server it is an
-- ordinary `sessions` row with no placement plus one row here, which records
-- its origin: the device id of the machine that registered it. Only that
-- origin may register the session again or upload its recording. The row
-- holds no working directory, prompt or other launch parameter.
CREATE TABLE direct_sessions (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    origin_device_id TEXT NOT NULL CHECK (length(origin_device_id) > 0),
    agent TEXT,
    registered_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_direct_sessions_origin ON direct_sessions (org_id, origin_device_id);
