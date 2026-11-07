-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Session handles (specs/Session-Handles.md; milestone M2 of
-- milestones/2026-11-06-Session-Handles.milestones.org).
--
-- A session's handle is its name in a scope: `<qualifier>:<name>`, unique
-- among the live sessions of that scope (SH-AREQ5). Each row is one binding
-- of a name to a session. A binding is current while `released_at` is NULL;
-- when the name moves to a replacement session, or a new session claims the
-- name of one that has ended, the old row is released (with the reason) and a
-- new one is written, so the rows are also the handle's history.
--
-- At most one current binding per name in a scope, enforced by the partial
-- unique index. At most one current binding per session, so a session has
-- exactly one handle. A child session (`<parent>.<suffix>`) has none.
CREATE TABLE session_handles (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('host', 'workspace', 'project', 'org')),
    qualifier TEXT NOT NULL CHECK (length(qualifier) > 0),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    -- Whether the session asked for this name (`--name`) or was given it.
    origin TEXT NOT NULL CHECK (origin IN ('requested', 'generated')),
    bound_at TEXT NOT NULL,
    released_at TEXT,
    -- Why the binding ended: `replaced` (another session took the name with
    -- --replace), `holder_ended` (a new session claimed the name of an ended
    -- one), `renamed` (the session took another name).
    release_reason TEXT CHECK (release_reason IN ('replaced', 'holder_ended', 'renamed')),
    CHECK ((released_at IS NULL) = (release_reason IS NULL))
);

CREATE UNIQUE INDEX idx_session_handles_current_name
    ON session_handles (org_id, scope_kind, qualifier, name)
    WHERE released_at IS NULL;

CREATE UNIQUE INDEX idx_session_handles_current_session
    ON session_handles (session_id)
    WHERE released_at IS NULL;

-- Short handles (`@name`) are matched across qualifiers.
CREATE INDEX idx_session_handles_name ON session_handles (org_id, name);
