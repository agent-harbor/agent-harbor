-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Nothing to undo. The up migration only moved legacy integer keys of the DB
-- workspace scope to the identity, which is how the previous version
-- (20261012000001_workspace_references) already keys the scope; its readers
-- look entries up by identity only. Moving them back would hide them again,
-- and would also catch entries written under their identity after the
-- upgrade, which never had an integer key. The statement is a no-op so that
-- the file has a statement to run.

SELECT 1;
