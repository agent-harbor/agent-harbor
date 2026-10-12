-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Legacy integer keys of the DB workspace configuration scope move to the
-- workspace identity (specs/Workspace-Repositories.md "Identity" → Migration;
-- specs/Configuration.md "Database layers"; campaign milestone WA1).
--
-- The DB workspace scope (`config_fragments` and `config_files` rows with
-- `scope = 'workspace'`) used to be keyed by the catalog's integer
-- `workspaces.id`, written as a decimal string: that is what the
-- extras-defaults endpoint's integer `workspaceId` stored. It is keyed by the
-- `ws_<ULID>` identity now, and no reader looks a workspace's layer up by the
-- integer any more, so an entry still under its integer key is invisible.
--
-- `ah workspace migrate` moves such keys on a developer machine, with a dry
-- run, but nothing moves them on a server, where no one runs that command. The
-- mapping needs no judgement — the integer is the catalog row's primary key,
-- and the row carries the identity — so it is made here, on both engines:
--
-- * A key moves only when it is exactly the decimal spelling of the id of a
--   workspace of the same organization (`CAST(id AS TEXT)`, so `007` or ` 7`
--   are not taken for 7), and that workspace has no entry of the same name
--   under its identity already. Nothing is merged or overwritten.
-- * Every other key is left exactly as it is: an id no workspace has any more
--   (deleted; migration 20261012000001_workspace_references made sure such an
--   id is never issued again), another organization's id, a non-canonical
--   spelling, or an entry whose identity already has one of that name. They
--   stay visible to `ah workspace migrate`, which reports each with its
--   reason, and on PostgreSQL this migration reports how many it left (below).
-- * Only `scope_key` changes, so every document, pin, version and audit
--   column is kept.
--
-- Two integer keys can never move to the same identity (each id names one
-- row), so the keys moved by one statement cannot collide with each other.

UPDATE config_fragments
   SET scope_key = (SELECT w.uid FROM workspaces AS w
                     WHERE CAST(w.id AS TEXT) = config_fragments.scope_key
                       AND w.org_id = config_fragments.org_id)
 WHERE scope = 'workspace'
   AND EXISTS (SELECT 1 FROM workspaces AS w
                WHERE CAST(w.id AS TEXT) = config_fragments.scope_key
                  AND w.org_id = config_fragments.org_id)
   AND NOT EXISTS (SELECT 1 FROM workspaces AS w
                     JOIN config_fragments AS taken
                       ON taken.org_id = config_fragments.org_id
                      AND taken.scope = 'workspace'
                      AND taken.scope_key = w.uid
                      AND taken.fragment_name = config_fragments.fragment_name
                    WHERE CAST(w.id AS TEXT) = config_fragments.scope_key
                      AND w.org_id = config_fragments.org_id);

UPDATE config_files
   SET scope_key = (SELECT w.uid FROM workspaces AS w
                     WHERE CAST(w.id AS TEXT) = config_files.scope_key
                       AND w.org_id = config_files.org_id)
 WHERE scope = 'workspace'
   AND EXISTS (SELECT 1 FROM workspaces AS w
                WHERE CAST(w.id AS TEXT) = config_files.scope_key
                  AND w.org_id = config_files.org_id)
   AND NOT EXISTS (SELECT 1 FROM workspaces AS w
                     JOIN config_files AS taken
                       ON taken.org_id = config_files.org_id
                      AND taken.scope = 'workspace'
                      AND taken.scope_key = w.uid
                      AND taken.name = config_files.name
                    WHERE CAST(w.id AS TEXT) = config_files.scope_key
                      AND w.org_id = config_files.org_id);
