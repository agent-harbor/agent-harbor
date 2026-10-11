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
-- The column default is volatile, so PostgreSQL evaluates it once per
-- existing row when the column is added.

ALTER TABLE workspaces ADD COLUMN uid text DEFAULT (
        'ws_' || substr('01234567', 1 + floor(random() * 8)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
        || substr('0123456789ABCDEFGHJKMNPQRSTVWXYZ', 1 + floor(random() * 32)::integer, 1)
    ) NOT NULL;

ALTER TABLE workspaces ADD COLUMN enrollment_state text DEFAULT 'none'::text NOT NULL;
ALTER TABLE workspaces ADD COLUMN source_kind text;
ALTER TABLE workspaces ADD COLUMN source_repository text;
ALTER TABLE workspaces ADD COLUMN source_path text;
ALTER TABLE workspaces ADD COLUMN source_revision text;
ALTER TABLE workspaces ADD COLUMN enrolled_by text;
ALTER TABLE workspaces ADD COLUMN enrolled_at text;
ALTER TABLE workspaces ADD COLUMN unenrolled_by text;
ALTER TABLE workspaces ADD COLUMN unenrolled_at text;

ALTER TABLE workspaces ADD CONSTRAINT workspaces_enrollment_state_check
    CHECK (enrollment_state = ANY (ARRAY['none'::text, 'provisional'::text, 'enrolled'::text, 'unenrolled'::text]));
ALTER TABLE workspaces ADD CONSTRAINT workspaces_source_kind_check
    CHECK (source_kind = ANY (ARRAY['root'::text, 'dedicated'::text, 'db-only'::text]));
ALTER TABLE workspaces ADD CONSTRAINT workspaces_enrollment_check
    CHECK (enrollment_state = 'none'::text
        OR (source_kind IS NOT NULL AND enrolled_by IS NOT NULL AND enrolled_at IS NOT NULL));
ALTER TABLE workspaces ADD CONSTRAINT workspaces_unenrollment_check
    CHECK (enrollment_state <> 'unenrolled'::text
        OR (unenrolled_by IS NOT NULL AND unenrolled_at IS NOT NULL));

ALTER TABLE workspaces DROP CONSTRAINT workspaces_name_key;
DROP INDEX idx_workspaces_tenant_unique_name;

CREATE UNIQUE INDEX idx_workspaces_uid ON workspaces USING btree (uid);
CREATE UNIQUE INDEX idx_workspaces_team_unique_name
    ON workspaces USING btree (org_id, COALESCE(team_id, ''::text), name);
