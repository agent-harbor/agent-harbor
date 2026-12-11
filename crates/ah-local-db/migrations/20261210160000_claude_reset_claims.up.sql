-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The claim log of Claude's banked resets (specs/3rd-Party-Agents/Claude-Code-Web.md
-- CLD-AREQ17 and § "Design: banked resets (CLD-M10, CLD-M11)";
-- specs/Credentials-Management.md § Banked reset credits; milestone CLD-M11
-- of milestones/2026-11-19-Cloud-Sessions.milestones.org).
--
-- One row per claim attempt, keyed by its `request_id`, the id sent to
-- `POST /api/organizations/<org>/reset_rate_limits`. The row is written, and
-- committed, before the request is sent, and the same id is sent on every
-- retry of the claim. Its `state`:
-- * `open`: reserved, the request not yet answered;
-- * `unknown`: no answer says whether a reset was spent (every send timed
--   out, lost its answer, or the answer did not read). It freezes the
--   account: no new claim of it until the operator clears it;
-- * `settled`: answered; `result` is the provider's (`reset`,
--   `already_used`, `not_limited`, `cooldown`, `ineligible`,
--   `unavailable`) or `refused` (an HTTP refusal: nothing was spent);
-- * `cleared`: an `unknown` claim the operator cleared (`detail` says how).
-- The partial unique index is the invariant itself: at most one `open` or
-- `unknown` claim per account, for every claimant at once.
-- * `account`: the cloud account label; `grant_id`, `grant_kind`,
--   `grant_ends_at_ms`: the grant claimed (`grant_id` is the provider's id,
--   which the claim names; it is not a credential).
-- * `trigger`: `launcher`, `supervisor` or `operator`; `queue_depth`: the
--   cloud work queued when the claim was decided; `limited_window` and
--   `natural_reset_at_ms`: the window at its limit and when it would reset by
--   itself (the gate of CLD-AREQ17).
-- * `host`: the host that sent it (the login's holder).
-- * `reason`, `resets_left`, `cleared` (comma-separated window names),
--   `detail`: the answer, fitted to one line with no secret-shaped text.
-- * times are Unix milliseconds.
-- No column holds a token, a cookie or a request body.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE claude_reset_claims (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    request_id TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 64),
    account TEXT NOT NULL CHECK (length(account) BETWEEN 1 AND 64),
    grant_id TEXT NOT NULL CHECK (length(grant_id) BETWEEN 1 AND 40),
    grant_kind TEXT,
    grant_ends_at_ms INTEGER,
    trigger TEXT NOT NULL CHECK (trigger IN ('launcher', 'supervisor', 'operator')),
    queue_depth INTEGER NOT NULL CHECK (queue_depth >= 0),
    limited_window TEXT,
    natural_reset_at_ms INTEGER,
    host TEXT NOT NULL CHECK (length(host) BETWEEN 1 AND 256),
    state TEXT NOT NULL CHECK (state IN ('open', 'unknown', 'settled', 'cleared')),
    send_attempts INTEGER NOT NULL DEFAULT 0 CHECK (send_attempts >= 0),
    result TEXT,
    reason TEXT,
    resets_left INTEGER,
    cleared TEXT,
    detail TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, request_id)
);

-- One open claim per account; an unknown outcome freezes it.
CREATE UNIQUE INDEX claude_reset_claims_one_open
    ON claude_reset_claims (org_id, account)
    WHERE state IN ('open', 'unknown');

CREATE INDEX claude_reset_claims_by_account
    ON claude_reset_claims (org_id, account, created_at_ms);
