-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Fleet-Session-Archive.md §3 "Registration"; FSA4).
-- `converter_version` and `native_len` are `bigint`, the type the SQLite
-- INTEGER values decode to through the `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization, so `ah-migrate` converges `imported_sessions` to the forced
-- tenant floor on `org_id`, with request SELECT, INSERT and UPDATE. The
-- registration route writes and reads it in the request's signed tenant
-- transaction; nothing deletes a row but the cascade of its session's
-- deletion.

CREATE TABLE imported_sessions (
    session_id                     text NOT NULL,
    org_id                         text NOT NULL,
    origin_node                    text NOT NULL,
    agent                          text NOT NULL,
    native_session_id              text NOT NULL,
    origin_host                    text,
    native_path                    text,
    agent_version                  text,
    model                          text,
    converter_version              bigint NOT NULL,
    native_len                     bigint NOT NULL,
    native_sha256                  text NOT NULL,
    parent_native_session_id       text,
    parent_relation                text,
    continued_in_native_session_id text,
    owner_user_id                  text,
    imported_at                    text NOT NULL,
    updated_at                     text NOT NULL,
    CONSTRAINT imported_sessions_pkey PRIMARY KEY (session_id),
    CONSTRAINT imported_sessions_session_id_fkey FOREIGN KEY (session_id)
        REFERENCES sessions(id) ON DELETE CASCADE,
    CONSTRAINT imported_sessions_key
        UNIQUE (org_id, origin_node, agent, native_session_id),
    CONSTRAINT imported_sessions_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT imported_sessions_origin_node_check CHECK (length(origin_node) > 0),
    CONSTRAINT imported_sessions_agent_check CHECK (length(agent) > 0),
    CONSTRAINT imported_sessions_native_session_id_check
        CHECK (length(native_session_id) > 0),
    CONSTRAINT imported_sessions_converter_version_check CHECK (converter_version >= 1),
    CONSTRAINT imported_sessions_native_len_check CHECK (native_len >= 0),
    CONSTRAINT imported_sessions_native_sha256_check CHECK (length(native_sha256) = 64),
    CONSTRAINT imported_sessions_parent_relation_check
        CHECK (parent_relation IS NULL OR parent_relation IN ('sub_agent', 'fork'))
);

CREATE INDEX idx_imported_sessions_parent
    ON imported_sessions USING btree (org_id, origin_node, agent, parent_native_session_id);

CREATE INDEX idx_imported_sessions_continued_in
    ON imported_sessions USING btree
    (org_id, origin_node, agent, continued_in_native_session_id);
