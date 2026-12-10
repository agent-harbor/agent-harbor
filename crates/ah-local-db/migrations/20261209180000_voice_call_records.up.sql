-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The hub's call records (specs/Voice-Channel.md § The Prepared Call: "The
-- hub keeps every call's record (its outcome, duration, decisions, and
-- verdicts with their states) in its own store, so it survives a restart";
-- specs/REST-Service/API.md `GET /api/v1/voice/call-records`; approved
-- 2026-12-05 by ZK, call-surfaces q8).
--
-- One row per call request or urgent call (org_id, record_id = its ring id),
-- written when it starts ringing and rewritten whole on every change: its end,
-- the answered call's end, a decision, a verdict's state. The hub's ring and
-- call state stays in memory; this row is what outlives a restart and what the
-- call history reads.
-- * `kind`: `call_request` or `urgent_call`.
-- * `call_id`: the call the answer opened; NULL until answered, and for a ring
--   that ended another way.
-- * `outcome`: how the ring ended (`answered`, `declined`, `later`, `text_me`,
--   `unanswered`); NULL while it rings.
-- * `answered_on`: the label of the surface that gave the winning response.
-- * `end_reason`: why the answered call ended (`user_requested`,
--   `client_closed`, `engine_unavailable`, ...).
-- * `origin_json`: the conversation or session that raised it (API.md
--   `origin`), as `{"conversation": id}` or `{"session": id}`.
-- * `decisions_json`, `verdicts_json`: JSON arrays, the call's decisions as the
--   call engine reported them and its verdicts with their numbers, states and
--   texts (API.md `GET /voice/calls/{callId}/verdicts`).
-- * Times are Unix milliseconds: `rang_at_ms` when it started ringing,
--   `answered_at_ms`, `ended_at_ms` when the call (or the unanswered ring)
--   ended, `updated_at_ms` the last write. The history lists by `rang_at_ms`.
-- No column holds secret material or audio: a product call keeps no audio
-- (call-surfaces question 3, § 4).
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE voice_call_records (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    record_id TEXT NOT NULL CHECK (length(record_id) BETWEEN 1 AND 256),
    kind TEXT NOT NULL CHECK (length(kind) BETWEEN 1 AND 64),
    call_id TEXT CHECK (call_id IS NULL OR length(call_id) BETWEEN 1 AND 256),
    title TEXT NOT NULL,
    outcome TEXT,
    answered_on TEXT,
    end_reason TEXT,
    origin_json TEXT,
    decisions_json TEXT NOT NULL DEFAULT '[]',
    verdicts_json TEXT NOT NULL DEFAULT '[]',
    rang_at_ms INTEGER NOT NULL,
    answered_at_ms INTEGER,
    ended_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, record_id)
);

-- The history: an organization's records, newest first, since a time.
CREATE INDEX voice_call_records_org_rang
    ON voice_call_records (org_id, rang_at_ms);
