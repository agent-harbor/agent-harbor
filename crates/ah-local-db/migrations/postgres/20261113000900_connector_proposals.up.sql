-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Department-SaaS-Connectors.md § Approval Proposals,
-- "The proposal store is what runs"). Integers are `bigint`, the type the
-- SQLite INTEGER values decode to through the `Any` driver.
--
-- No foreign key to `sessions`: a proposal outlives the session that made it.
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class U): proposals are a
-- single-operator feature (a multi-tenant server answers 404 on every
-- proposal route), so no hosted serving path reads or writes these tables;
-- `ah-migrate` converges both to the forced tenant floor on `org_id` with no
-- serving principal holding any authority on them.

CREATE TABLE connector_proposals (
    id              text NOT NULL,
    org_id          text NOT NULL,
    session_id      text,
    extension       text NOT NULL,
    department      text NOT NULL,
    tool            text NOT NULL,
    status          text NOT NULL,
    execution_state text NOT NULL,
    claim_token     text,
    revision        bigint NOT NULL,
    document        text NOT NULL,
    created_at      text NOT NULL,
    updated_at      text NOT NULL,
    CONSTRAINT connector_proposals_pkey PRIMARY KEY (id),
    CONSTRAINT connector_proposals_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT connector_proposals_status_check
        CHECK (status IN ('pending', 'approved', 'rejected')),
    CONSTRAINT connector_proposals_execution_state_check
        CHECK (execution_state IN ('not_started', 'executing', 'executed', 'failed', 'ambiguous')),
    CONSTRAINT connector_proposals_claim_check
        CHECK ((execution_state = 'executing') = (claim_token IS NOT NULL))
);

CREATE INDEX connector_proposals_org_status ON connector_proposals (org_id, status, id);

CREATE TABLE connector_proposal_effects (
    proposal_id   text NOT NULL,
    claim_token   text NOT NULL,
    org_id        text NOT NULL,
    claimed_at    text NOT NULL,
    lease_seconds bigint NOT NULL,
    outcome       text,
    result        text,
    recorded_at   text,
    superseded    bigint DEFAULT 0 NOT NULL,
    CONSTRAINT connector_proposal_effects_pkey PRIMARY KEY (proposal_id, claim_token),
    CONSTRAINT connector_proposal_effects_proposal_id_fkey FOREIGN KEY (proposal_id)
        REFERENCES connector_proposals (id) ON DELETE CASCADE,
    CONSTRAINT connector_proposal_effects_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT connector_proposal_effects_outcome_check
        CHECK (outcome IS NULL OR outcome IN ('executed', 'failed', 'ambiguous'))
);
