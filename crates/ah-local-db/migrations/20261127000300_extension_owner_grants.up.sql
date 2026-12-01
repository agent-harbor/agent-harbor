-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Each organization's owner grants record (specs/Extensions.md
-- "Capability-bearing parts and grants"; milestones M9f and M9d of
-- 2026-11-04-Status-Row-And-Cost-Meter). A server organization has no
-- configuration layer that may approve an Extension's capabilities: every
-- database configuration scope is an administrator ceiling. Its approvals,
-- and the install record of each Extension it installed, live here instead,
-- as one `extensions`-rooted document per organization, written only by the
-- server's install, approve and revoke routes.
--
-- `generation` is the optimistic-concurrency token of the install
-- transaction (`ah_extensions::FragmentGeneration`): a write names the
-- generation it read and is refused when the row moved.

CREATE TABLE extension_owner_grants (
    org_id TEXT NOT NULL PRIMARY KEY,
    document TEXT NOT NULL,
    enforced TEXT NOT NULL DEFAULT '[]',
    generation INTEGER NOT NULL CHECK (generation >= 1),
    updated_by TEXT,
    updated_at TEXT NOT NULL
);
