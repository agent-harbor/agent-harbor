-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Sensitive-Data-Sources.md § "Audit"; SDS6).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): `policy_decision_log` keeps
-- its forced tenant floor on `org_id` and its request grants (SELECT, INSERT);
-- a new column is covered by both, and the append-only trigger still refuses
-- UPDATE and DELETE.

ALTER TABLE policy_decision_log ADD COLUMN detail text;

CREATE INDEX idx_policy_decision_log_verb_seq
    ON policy_decision_log USING btree (org_id, verb, seq);
