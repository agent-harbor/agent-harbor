-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The claim authority's reserve-to-consume claims of pool members
-- (specs/Credentials-Management.md VAR-AREQ3 and MAS-INV24, gap G1;
-- specs/Vault-Account-Credentials.md decision Q122; milestone M27.3 of
-- milestones/Credential-Automation.milestones.org).
--
-- One row per logical claim, keyed by its `redeem_request_id`. The row is
-- written, and committed, before the claim's request is sent, and the same id
-- is sent on every retry of that claim. Its `state`:
-- * `open`: reserved, the request not yet answered;
-- * `unknown`: the request's outcome is unknown (every attempt timed out or
--   lost its answer). It blocks any new claim of the account until a
--   reconcile settles it or the operator clears it (MAS-INV24);
-- * `assigned`: the member is assigned to `computer` (the assignment is
--   recorded before the member's credential is presented, Q122);
-- * `released`: closed, `release_reason` says why (`request_ended`,
--   `rejected`, `reconciled_not_sent`, `cleared`).
-- The two partial unique indexes are the invariants themselves, enforced by
-- the database for every claimant at once: at most one `open` or `unknown`
-- claim per account (one open claim, one id: the double-claim race of gap G1
-- has one winner), and at most one live (`open`, `unknown`, `assigned`) row
-- per member (a member names one computer at a time, Q122).
-- * `account_id`: `<agent>:<name>`, the account the member belongs to.
-- * `member_id`: the credential id (`c-` and 12 hex digits) of the member.
-- * `computer`: the device the member is assigned to.
-- * `claim_owner`: the claim authority (site) that made the claim.
-- * `created_at`, `updated_at`: database time (ISO-8601 UTC, milliseconds).
-- No column holds secret material: a member is named by its id, never by a
-- token (Q124).
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE credential_pool_claims (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    redeem_request_id TEXT NOT NULL CHECK (length(redeem_request_id) BETWEEN 1 AND 64),
    account_id TEXT NOT NULL CHECK (length(account_id) BETWEEN 1 AND 256),
    member_id TEXT NOT NULL CHECK (length(member_id) BETWEEN 1 AND 64),
    computer TEXT NOT NULL CHECK (length(computer) BETWEEN 1 AND 256),
    claim_owner TEXT NOT NULL CHECK (length(claim_owner) BETWEEN 1 AND 256),
    state TEXT NOT NULL CHECK (state IN ('open', 'unknown', 'assigned', 'released')),
    send_attempts INTEGER NOT NULL DEFAULT 0 CHECK (send_attempts >= 0),
    release_reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, redeem_request_id)
);

-- MAS-INV24: one open claim per account.
CREATE UNIQUE INDEX credential_pool_claims_one_open
    ON credential_pool_claims (org_id, account_id)
    WHERE state IN ('open', 'unknown');

-- Q122: a member is live in at most one claim, so it names one computer.
CREATE UNIQUE INDEX credential_pool_claims_one_live_per_member
    ON credential_pool_claims (org_id, account_id, member_id)
    WHERE state IN ('open', 'unknown', 'assigned');
