-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Session-Activity-States.md § "Recording summaries are
-- kept as recordings are written"; agent-harbor#673). Integers are `bigint`,
-- the type the SQLite INTEGER values decode to through the `Any` driver;
-- blobs are `bytea`.
--
-- No foreign key to `sessions`: a recording-only session has no store row.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): only a single-user server
-- lists sessions from their recordings and keeps these rows, so no hosted
-- serving path reads or writes this table; `ah-migrate` converges it to the
-- forced tenant floor on `org_id` with no serving principal holding any
-- authority on it.

CREATE TABLE recording_summaries (
    session_id            text NOT NULL,
    org_id                text NOT NULL,
    fold_version          bigint NOT NULL,
    file_identity         text NOT NULL,
    head_bytes            bytea NOT NULL,
    boundary_bytes        bytea NOT NULL,
    folded_offset         bigint NOT NULL,
    stalled               bigint DEFAULT 0 NOT NULL,
    recording_len         bigint NOT NULL,
    recording_modified_ms bigint NOT NULL,
    agent_event_count     bigint NOT NULL,
    status                text,
    status_at             text,
    started_at            text,
    latest_event_at       text,
    task_prompt           text,
    first_prompt_title    text,
    fold_state            text NOT NULL,
    updated_at            text NOT NULL,
    CONSTRAINT recording_summaries_pkey PRIMARY KEY (session_id),
    CONSTRAINT recording_summaries_org_id_check CHECK (length(org_id) > 0)
);

CREATE INDEX idx_recording_summaries_modified
    ON recording_summaries USING btree (recording_modified_ms DESC);
