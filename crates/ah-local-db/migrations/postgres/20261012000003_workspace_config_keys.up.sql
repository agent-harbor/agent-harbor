-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Legacy integer keys of the DB workspace configuration scope move to the
-- workspace identity. The PostgreSQL twin of the SQLite migration of the same
-- version, which explains the rule: a key moves only when it is exactly the
-- decimal id of a workspace of the same organization whose identity has no
-- entry of that name yet; every other key is left as it is, never guessed.
--
-- This is the path that reaches hosted databases, where nobody runs
-- `ah workspace migrate`. It differs from the SQLite twin in two ways:
--
-- * Row-level security. On a converged hosted database `config_fragments`,
--   `config_files` and `workspaces` are under FORCE ROW LEVEL SECURITY with
--   policies keyed by the signed organization, which this unsigned migrating
--   owner matches nowhere: the statements would silently see no row. As in
--   20261004000001_vault_storage_split, FORCE is lifted for the move and
--   restored exactly where it was set, inside the runner's single
--   transaction, so no other session ever observes the relations unforced.
--   Grants are untouched: the move changes no privilege any role holds.
-- * Reporting. The keys left under an integer spelling are counted after the
--   move and, when there are any, reported with RAISE WARNING (a server
--   notice the migration runner logs). They are reported by count only, so
--   no organization's fragment names reach the log.
--
-- `org_id` is text in the configuration tables and uuid in `workspaces`; the
-- comparison is against the uuid's canonical text, which is the form every
-- tenant-scoped configuration row is written and filtered with
-- (`org_id::text = current_org_id()`).

DO $ah_workspace_config_keys$
DECLARE
    fragments_forced boolean;
    files_forced boolean;
    workspaces_forced boolean;
    left_fragments bigint;
    left_files bigint;
BEGIN
    SELECT relforcerowsecurity INTO fragments_forced
      FROM pg_catalog.pg_class WHERE oid = 'config_fragments'::regclass;
    SELECT relforcerowsecurity INTO files_forced
      FROM pg_catalog.pg_class WHERE oid = 'config_files'::regclass;
    SELECT relforcerowsecurity INTO workspaces_forced
      FROM pg_catalog.pg_class WHERE oid = 'workspaces'::regclass;
    ALTER TABLE config_fragments NO FORCE ROW LEVEL SECURITY;
    ALTER TABLE config_files NO FORCE ROW LEVEL SECURITY;
    ALTER TABLE workspaces NO FORCE ROW LEVEL SECURITY;

    UPDATE config_fragments AS f
       SET scope_key = w.uid
      FROM workspaces AS w
     WHERE f.scope = 'workspace'
       AND w.id::text = f.scope_key
       AND w.org_id::text = f.org_id
       AND NOT EXISTS (SELECT 1 FROM config_fragments AS taken
                        WHERE taken.org_id = f.org_id
                          AND taken.scope = 'workspace'
                          AND taken.scope_key = w.uid
                          AND taken.fragment_name = f.fragment_name);

    UPDATE config_files AS f
       SET scope_key = w.uid
      FROM workspaces AS w
     WHERE f.scope = 'workspace'
       AND w.id::text = f.scope_key
       AND w.org_id::text = f.org_id
       AND NOT EXISTS (SELECT 1 FROM config_files AS taken
                        WHERE taken.org_id = f.org_id
                          AND taken.scope = 'workspace'
                          AND taken.scope_key = w.uid
                          AND taken.name = f.name);

    SELECT count(*) INTO left_fragments FROM config_fragments
     WHERE scope = 'workspace' AND scope_key ~ '^[0-9]+$';
    SELECT count(*) INTO left_files FROM config_files
     WHERE scope = 'workspace' AND scope_key ~ '^[0-9]+$';
    IF left_fragments + left_files > 0 THEN
        RAISE WARNING 'workspace configuration keys: % fragment(s) and % file(s) of the DB workspace scope are still keyed by an integer that names no workspace of their organization, or whose workspace already has an entry of that name under its identity; they were left unchanged and are not read',
            left_fragments, left_files;
    END IF;

    IF fragments_forced THEN
        ALTER TABLE config_fragments FORCE ROW LEVEL SECURITY;
    END IF;
    IF files_forced THEN
        ALTER TABLE config_files FORCE ROW LEVEL SECURITY;
    END IF;
    IF workspaces_forced THEN
        ALTER TABLE workspaces FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_workspace_config_keys$;
