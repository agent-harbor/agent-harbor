-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Per-session prompt snapshots (specs/Enabled-Practices.md § "Prompt
-- assembly"; milestone EP2 of
-- milestones/2026-10-06-Enabled-Practices.milestones.org).
--
-- Assembly happens once per session, at creation. The session records the
-- expanded prompt, the resolved Extension set with versions and the
-- configuration origins, so its instructions can be explained and reproduced;
-- a resumed or forked session reuses the snapshot, and a sub-session inherits
-- its parent's configuration and Extension versions from it.
--
-- * `snapshot` is the JSON `ah_prompt_assembly::PromptSnapshot` document
--   (format 1): role, tier, delivery channel, system text, task-turn text,
--   base and role references, Extension versions and origins, and the
--   configuration subtrees a sub-session inherits.
-- * `system_sha256` is the lowercase hex SHA-256 of the system text, so two
--   sessions' system prefixes compare without reading the documents.
-- * One row per session, written once: a second assembly for the same
--   session (a relaunch) keeps the first.
CREATE TABLE session_prompt_snapshots (
    session_id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    role TEXT NOT NULL,
    system_sha256 TEXT NOT NULL CHECK (length(system_sha256) = 64),
    snapshot TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX idx_session_prompt_snapshots_org ON session_prompt_snapshots (org_id);
