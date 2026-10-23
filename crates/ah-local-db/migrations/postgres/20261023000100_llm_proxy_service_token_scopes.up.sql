-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Account-Limits-Dashboard.md § REST API, "Access
-- control").
--
-- Hosted posture (Hosted-Tenant-Isolation.md): no hosted serving path reads
-- or writes this table (`UNSERVED_TENANT_TABLES`); it keeps its forced tenant
-- floor on `org_id`, which a new column does not change.

ALTER TABLE llm_proxy_tokens ADD COLUMN scopes text NOT NULL DEFAULT '';
