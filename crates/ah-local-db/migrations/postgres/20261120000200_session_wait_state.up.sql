-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the persisted per-session wait state, milestone M1).
-- Integers are `bigint`, the type the SQLite INTEGER values decode to through
-- the `Any` driver.
--
-- No foreign key to `sessions`: a recording-only session has no store row.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): no hosted serving path reads
-- or writes this table yet. The REST server keeps the rows only in a
-- single-user deployment, so `ah-migrate` converges the table to the forced tenant
-- floor on `org_id` with no serving principal holding any authority on it
-- (`UNSERVED_TENANT_TABLES`). Serving it hosted needs the request and
-- delivery-worker grants designed first: both logins append session events,
-- and the row is written in the append's transaction.

CREATE TABLE session_wait_state (
    session_id         text NOT NULL,
    org_id             text,
    team_id            text,
    state              text,
    state_source       text,
    state_since        bigint,
    needs_input        bigint DEFAULT 0 NOT NULL,
    kind               text,
    entered_at         text,
    question           text,
    request_id         text,
    budget             text,
    counts             text,
    unobservable       text,
    sources            text,
    status             text,
    fold               text NOT NULL,
    fold_version       bigint NOT NULL,
    origin             text NOT NULL,
    store_seq          bigint DEFAULT 0 NOT NULL,
    recording_seq      bigint DEFAULT 0 NOT NULL,
    route              text,
    alive              bigint,
    runner_lease_until text,
    manager_due_at     text,
    updated_at         text NOT NULL,
    CONSTRAINT session_wait_state_pkey PRIMARY KEY (session_id)
);

CREATE INDEX idx_session_wait_state_waiting
    ON session_wait_state USING btree (org_id, needs_input, entered_at);

CREATE INDEX idx_session_wait_state_state
    ON session_wait_state USING btree (state);

CREATE INDEX idx_session_wait_state_origin
    ON session_wait_state USING btree (origin);
