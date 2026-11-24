-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Spend-Circuit-Breakers.md § "Workspace-Template
-- Circuit Breaker"). Integers are `bigint`, the type the SQLite INTEGER
-- values decode to through the `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the relation is keyed by
-- `org_id`. No hosted serving path reads or writes it in this version: the
-- breaker is measured by the dispatch gate, which runs in the local daemon
-- and on the open server, like the spend ledger it reads. `ah-migrate`
-- converges it to the forced tenant floor (`ah_tenant_isolation` on
-- `org_id`) with no serving authority (`UNSERVED_TENANT_TABLES`).

CREATE TABLE workspace_breaker_states (
    org_id                text NOT NULL,
    workspace_uid         text NOT NULL,
    window_kind           text NOT NULL,
    window_start_ms       bigint NOT NULL,
    state                 text NOT NULL,
    ceiling_microdollars  bigint,
    spent_microdollars    bigint NOT NULL,
    transitioned_at_ms    bigint NOT NULL,
    CONSTRAINT workspace_breaker_states_pkey
        PRIMARY KEY (org_id, workspace_uid, window_kind, window_start_ms),
    CONSTRAINT workspace_breaker_states_org_id_check CHECK (length(org_id) >= 1),
    CONSTRAINT workspace_breaker_states_workspace_uid_check CHECK (length(workspace_uid) >= 1),
    CONSTRAINT workspace_breaker_states_window_kind_check
        CHECK (window_kind IN ('daily', 'monthly')),
    CONSTRAINT workspace_breaker_states_state_check
        CHECK (state IN ('unlimited', 'armed', 'tripped')),
    CONSTRAINT workspace_breaker_states_ceiling_check
        CHECK (ceiling_microdollars IS NULL OR ceiling_microdollars >= 0),
    CONSTRAINT workspace_breaker_states_spent_check CHECK (spent_microdollars >= 0)
);
