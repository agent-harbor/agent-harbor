-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The durable record of write-gated connector proposals and of the effects
-- their approvals perform (specs/Department-SaaS-Connectors.md § Approval
-- Proposals, "The proposal store is what runs"; operator decision A of
-- 2026-11-08, milestone M3 of the Department SaaS Connectors plan).
--
-- `connector_proposals`: one row per held write-gated tool call, keyed by the
-- proposal id (`prop_<ULID>`), which is also the idempotency key its effect
-- carries on every send.
--
-- * `document`: the whole proposal (`ah.connector-proposal.v1` JSON): the
--   exact call that runs on approval, its routing, the decision, the
--   escalations and the execution state with its receipt. It is what an
--   approval executes; the workspace artifact is only the human-readable view.
-- * `status`, `execution_state`, `claim_token`: the document's decision state,
--   effect state and live execution claim, in their own columns so a claim and
--   its outcome are conditional updates the database checks
--   (`revision = ?` and, for an outcome, `claim_token = ?`), and an operator
--   can query them without parsing the document. A claim token exists exactly
--   while the effect is `executing`.
-- * `revision`: advanced by every write; every change is a compare-and-swap
--   on it, so of two concurrent decisions exactly one is written.
--
-- `connector_proposal_effects`: the effect log, one row per execution claim
-- (keyed by the claim's random token): when it was claimed and for how long,
-- and how it ended (`outcome`, the `result` as JSON, `recorded_at`). An
-- outcome that arrived after its claim had been taken over by a later
-- approval is kept with `superseded = 1` and changes nothing else.
--
-- No foreign key to `sessions`: a proposal outlives the session that made it.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new tables. A build before this migration does not know them
-- and keeps no proposals in the database.

CREATE TABLE connector_proposals (
    id              TEXT PRIMARY KEY NOT NULL,
    org_id          TEXT NOT NULL,
    session_id      TEXT,
    extension       TEXT NOT NULL,
    department      TEXT NOT NULL,
    tool            TEXT NOT NULL,
    status          TEXT NOT NULL
        CHECK (status IN ('pending', 'approved', 'rejected')),
    execution_state TEXT NOT NULL
        CHECK (execution_state IN ('not_started', 'executing', 'executed', 'failed', 'ambiguous')),
    claim_token     TEXT,
    revision        INTEGER NOT NULL,
    document        TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    CHECK ((execution_state = 'executing') = (claim_token IS NOT NULL))
);

CREATE INDEX connector_proposals_org_status ON connector_proposals (org_id, status, id);

CREATE TABLE connector_proposal_effects (
    proposal_id   TEXT NOT NULL REFERENCES connector_proposals (id) ON DELETE CASCADE,
    claim_token   TEXT NOT NULL,
    org_id        TEXT NOT NULL,
    claimed_at    TEXT NOT NULL,
    lease_seconds INTEGER NOT NULL,
    outcome       TEXT
        CHECK (outcome IS NULL OR outcome IN ('executed', 'failed', 'ambiguous')),
    result        TEXT,
    recorded_at   TEXT,
    superseded    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (proposal_id, claim_token)
);
