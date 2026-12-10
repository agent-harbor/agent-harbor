-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The claim log of Claude's banked resets: the PostgreSQL twin of
-- migrations/20261210000100_claude_reset_claims.up.sql, which documents it.
CREATE TABLE claude_reset_claims (
    org_id              text NOT NULL,
    request_id          text NOT NULL,
    account             text NOT NULL,
    grant_id            text NOT NULL,
    grant_kind          text,
    grant_ends_at_ms    bigint,
    trigger             text NOT NULL,
    queue_depth         bigint NOT NULL,
    limited_window      text,
    natural_reset_at_ms bigint,
    host                text NOT NULL,
    state               text NOT NULL,
    send_attempts       bigint NOT NULL DEFAULT 0,
    result              text,
    reason              text,
    resets_left         bigint,
    cleared             text,
    detail              text,
    created_at_ms       bigint NOT NULL,
    updated_at_ms       bigint NOT NULL,
    CONSTRAINT claude_reset_claims_pkey PRIMARY KEY (org_id, request_id),
    CONSTRAINT claude_reset_claims_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT claude_reset_claims_request_id_check
        CHECK (length(request_id) BETWEEN 1 AND 64),
    CONSTRAINT claude_reset_claims_account_check CHECK (length(account) BETWEEN 1 AND 64),
    CONSTRAINT claude_reset_claims_grant_id_check CHECK (length(grant_id) BETWEEN 1 AND 40),
    CONSTRAINT claude_reset_claims_trigger_check
        CHECK (trigger IN ('launcher', 'supervisor', 'operator')),
    CONSTRAINT claude_reset_claims_queue_depth_check CHECK (queue_depth >= 0),
    CONSTRAINT claude_reset_claims_host_check CHECK (length(host) BETWEEN 1 AND 256),
    CONSTRAINT claude_reset_claims_state_check
        CHECK (state IN ('open', 'unknown', 'settled', 'cleared')),
    CONSTRAINT claude_reset_claims_send_attempts_check CHECK (send_attempts >= 0)
);

CREATE UNIQUE INDEX claude_reset_claims_one_open
    ON claude_reset_claims (org_id, account)
    WHERE state IN ('open', 'unknown');

CREATE INDEX claude_reset_claims_by_account
    ON claude_reset_claims (org_id, account, created_at_ms);
