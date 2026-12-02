-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Responsibility bindings (specs/Session-Handles.md SH-AREQ9, SH-AREQ10).
--
-- A responsibility is a label (a session name without `@`, such as
-- `main-manager`) that the operator binds to a full handle
-- `<qualifier>:<name>` on the hub. The binding is to the handle, never to a
-- session id, so it follows the handle to every session that takes it over
-- (SH-AREQ5) and `responsibility:<label>` names whichever session holds the
-- handle now. One handle per label in a tenant: the key is (org_id, label).
-- The handle need not be held when it is bound, so `qualifier`/`name` are
-- not a foreign key into `session_handles`.
CREATE TABLE session_responsibilities (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    label TEXT NOT NULL CHECK (length(label) BETWEEN 1 AND 64),
    qualifier TEXT NOT NULL CHECK (length(qualifier) > 0),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    bound_at TEXT NOT NULL,
    PRIMARY KEY (org_id, label)
);

-- The labels a handle's holder is responsible for (`Responsible for:`).
CREATE INDEX idx_session_responsibilities_handle
    ON session_responsibilities (org_id, qualifier, name);
