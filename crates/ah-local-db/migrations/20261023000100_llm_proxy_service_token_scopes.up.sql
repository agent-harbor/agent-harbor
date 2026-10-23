-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Scopes of a remote LLM proxy service token
-- (specs/Account-Limits-Dashboard.md § REST API, "Access control"; milestone
-- AL15 of milestones/2026-10-21-Account-Limits-Dashboard.milestones.org).
--
-- A service token authenticates a proxy to the introspection and
-- registration routes. `scopes` lists, space-separated, what else it may do;
-- '' grants nothing more. The one scope today is `account-limits:write`: the
-- proxy may post its limit observations to
-- `POST /api/v1/account-limits/observations:batch` (sink (c), AL17). Device
-- tokens never carry a scope. No secret is stored here.
ALTER TABLE llm_proxy_tokens ADD COLUMN scopes TEXT NOT NULL DEFAULT '';
