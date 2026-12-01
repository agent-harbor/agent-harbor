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
--
-- PostgreSQL twin of the SQLite migration of the same version. Installing
-- an Extension on a multi-tenant server is not offered yet (Extensions.md:
-- the open marketplace is single-tenant), so on hosted PostgreSQL the table
-- takes the forced tenant floor with no serving authority
-- (UNSERVED_TENANT_TABLES in crates/ah-migrate/src/lib.rs).

CREATE TABLE extension_owner_grants (
    org_id     text NOT NULL,
    document   text NOT NULL,
    enforced   text NOT NULL DEFAULT '[]',
    generation bigint NOT NULL,
    updated_by text,
    updated_at text NOT NULL,
    CONSTRAINT extension_owner_grants_pkey PRIMARY KEY (org_id),
    CONSTRAINT extension_owner_grants_generation_check CHECK (generation >= 1)
);
