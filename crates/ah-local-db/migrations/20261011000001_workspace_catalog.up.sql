-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The workspace catalog (specs/Workspace-Repositories.md "Identity";
-- campaign milestone WA1).
--
-- * `uid` is the workspace's opaque identity, `ws_` followed by a ULID
--   (https://github.com/ulid/spec). The catalog API and `ah workspace enroll`
--   always supply it. The column default exists for the rows that predate it
--   and for any writer that does not name one (the integer `id` stays the
--   internal key that `sessions.workspace_id` and the extras-defaults DB scope
--   use): it draws 128 random bits in the canonical ULID alphabet, so a
--   backfilled identity is a syntactically valid ULID whose time component is
--   meaningless, which is harmless because the identity is opaque.
-- * The global `UNIQUE(name)` and the per-organization unique name are
--   replaced by uniqueness per owning team, so two teams may use one name
--   (specs/Workspaces.md "Multi-tenant scoping"). `team_id` is NULL for an
--   organization-level workspace (and for every workspace of a local,
--   single-user installation); the index compares it through
--   `COALESCE(team_id, '')`, so organization-level names are unique among
--   themselves rather than never colliding (NULLs are distinct in a plain
--   unique index).
-- * The enrollment columns record what an enrollment accepted: the
--   configuration source (kind, repository, path), its revision and the
--   enrolling principal. `enrollment_state` is
--     none        never enrolled;
--     provisional enrolled offline on a developer machine, not yet registered
--                 with a server (local databases only);
--     enrolled    enrolled by a principal with workspace-administration
--                 permission (on a developer machine: registered with its
--                 server, whose answer is mirrored here);
--     unenrolled  the enrollment was revoked. The row, and every task and
--                 session that references the workspace, remain; the accepted
--                 source and revision are kept as history, and nothing trusts
--                 them any more.
--   A revision is NULL for a `db-only` source, which has no workspace file.
--
-- SQLite cannot drop a table constraint, so the table is rebuilt in the
-- migration runner's transaction. `sessions.workspace_id` references
-- `workspaces(id)`, and the runner's connections enforce foreign keys, so
-- dropping the old table would fail on its referenced rows; deferring the
-- checks to the commit lets the rows reappear, with the same ids, in the new
-- table first. Inserting a parent row settles the deferred violations of the
-- child rows that reference it, so a database whose sessions reference a
-- workspace commits cleanly, and one whose rows were lost would not.

PRAGMA defer_foreign_keys = ON;

CREATE TABLE workspaces_before_catalog AS SELECT * FROM workspaces;

DROP TABLE workspaces;

CREATE TABLE workspaces (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    external_id TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    team_id TEXT,
    uid TEXT NOT NULL DEFAULT (
        'ws_' || substr('01234567', 1 + (random() & 7), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + (random() & 31), 1)
    ),
    enrollment_state TEXT NOT NULL DEFAULT 'none'
        CHECK (enrollment_state IN ('none', 'provisional', 'enrolled', 'unenrolled')),
    source_kind TEXT CHECK (source_kind IN ('root', 'dedicated', 'db-only')),
    source_repository TEXT,
    source_path TEXT,
    source_revision TEXT,
    enrolled_by TEXT,
    enrolled_at TEXT,
    unenrolled_by TEXT,
    unenrolled_at TEXT,
    CHECK (enrollment_state = 'none'
        OR (source_kind IS NOT NULL AND enrolled_by IS NOT NULL AND enrolled_at IS NOT NULL)),
    CHECK (enrollment_state <> 'unenrolled'
        OR (unenrolled_by IS NOT NULL AND unenrolled_at IS NOT NULL))
);

INSERT INTO workspaces (id, name, external_id, created_at, org_id, team_id)
SELECT id, name, external_id, created_at, org_id, team_id
  FROM workspaces_before_catalog;

DROP TABLE workspaces_before_catalog;

CREATE INDEX idx_workspaces_external_id ON workspaces(org_id, external_id)
    WHERE external_id IS NOT NULL;
CREATE INDEX idx_workspaces_team ON workspaces(org_id, team_id);
CREATE INDEX idx_workspaces_tenant ON workspaces(org_id);
CREATE INDEX idx_workspaces_tenant_name ON workspaces(org_id, name);
CREATE UNIQUE INDEX idx_workspaces_uid ON workspaces(uid);
CREATE UNIQUE INDEX idx_workspaces_team_unique_name
    ON workspaces(org_id, COALESCE(team_id, ''), name);
