-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Imported sessions (specs/Fleet-Session-Archive.md §3 "Registration";
-- milestone FSA4 of milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
--
-- An imported session is an ordinary `sessions` row (no placement, a terminal
-- status) plus one row here. The presence of the row is the session kind
-- `imported`; the `sessions` column lists every session query reads stay
-- unchanged. `VcsInfo`, `parent_session_ids` and `continues_from` use the
-- columns `sessions` and `task_launch_params` already have.
--
-- The key is (org_id, origin_node, agent, native_session_id), unique within
-- the tenant. `origin_node` is the executor id of the importing machine.
-- `native_len` and `native_sha256` describe the covered native bytes the
-- recording was converted from (the native-file check); `converter_version`
-- is the import pipeline's CONVERTER_VERSION that produced it.
--
-- `parent_native_session_id` / `parent_relation` name the session this one
-- is a sub-agent ('sub_agent') or fork ('fork') of, and
-- `continued_in_native_session_id` the session that continued this one (a
-- Claude Code `continued-in` record). The server resolves both to
-- `sessions.parent_session_ids` / `sessions.continues_from` when the named
-- session is imported under the same origin_node and agent, in either order
-- of arrival. `owner_user_id` is the user the session belongs to; NULL is the
-- deployment owner of a single-user server. Times are RFC 3339 text, as in
-- `sessions`. No column holds secret material.
CREATE TABLE imported_sessions (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    origin_node TEXT NOT NULL CHECK (length(origin_node) > 0),
    agent TEXT NOT NULL CHECK (length(agent) > 0),
    native_session_id TEXT NOT NULL CHECK (length(native_session_id) > 0),
    origin_host TEXT,
    native_path TEXT,
    agent_version TEXT,
    model TEXT,
    converter_version INTEGER NOT NULL CHECK (converter_version >= 1),
    native_len INTEGER NOT NULL CHECK (native_len >= 0),
    native_sha256 TEXT NOT NULL CHECK (length(native_sha256) = 64),
    parent_native_session_id TEXT,
    parent_relation TEXT CHECK (parent_relation IS NULL OR parent_relation IN ('sub_agent', 'fork')),
    continued_in_native_session_id TEXT,
    owner_user_id TEXT,
    imported_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (org_id, origin_node, agent, native_session_id)
);

CREATE INDEX idx_imported_sessions_parent
    ON imported_sessions (org_id, origin_node, agent, parent_native_session_id);

CREATE INDEX idx_imported_sessions_continued_in
    ON imported_sessions (org_id, origin_node, agent, continued_in_native_session_id);
