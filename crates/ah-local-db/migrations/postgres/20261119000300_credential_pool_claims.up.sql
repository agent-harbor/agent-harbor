-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the claim authority's reserve-to-consume claims of pool
-- members, VAR-AREQ3, MAS-INV24, gap G1, Q122). The two partial unique
-- indexes are the invariants: one open claim per account, one live claim per
-- member.
--
-- Hosted posture: the claim authority runs in the local daemon and on the
-- open server only; no hosted serving path reads or writes it. `ah-migrate`
-- converges it to the forced tenant floor with no serving authority
-- (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE credential_pool_claims (
    org_id            text NOT NULL,
    redeem_request_id text NOT NULL,
    account_id        text NOT NULL,
    member_id         text NOT NULL,
    computer          text NOT NULL,
    claim_owner       text NOT NULL,
    state             text NOT NULL,
    send_attempts     bigint NOT NULL DEFAULT 0,
    release_reason    text,
    created_at        text NOT NULL,
    updated_at        text NOT NULL,
    CONSTRAINT credential_pool_claims_pkey PRIMARY KEY (org_id, redeem_request_id),
    CONSTRAINT credential_pool_claims_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT credential_pool_claims_redeem_request_id_check
        CHECK (length(redeem_request_id) BETWEEN 1 AND 64),
    CONSTRAINT credential_pool_claims_account_id_check
        CHECK (length(account_id) BETWEEN 1 AND 256),
    CONSTRAINT credential_pool_claims_member_id_check
        CHECK (length(member_id) BETWEEN 1 AND 64),
    CONSTRAINT credential_pool_claims_computer_check
        CHECK (length(computer) BETWEEN 1 AND 256),
    CONSTRAINT credential_pool_claims_claim_owner_check
        CHECK (length(claim_owner) BETWEEN 1 AND 256),
    CONSTRAINT credential_pool_claims_state_check
        CHECK (state IN ('open', 'unknown', 'assigned', 'released')),
    CONSTRAINT credential_pool_claims_send_attempts_check CHECK (send_attempts >= 0)
);

CREATE UNIQUE INDEX credential_pool_claims_one_open
    ON credential_pool_claims (org_id, account_id)
    WHERE state IN ('open', 'unknown');

CREATE UNIQUE INDEX credential_pool_claims_one_live_per_member
    ON credential_pool_claims (org_id, account_id, member_id)
    WHERE state IN ('open', 'unknown', 'assigned');
