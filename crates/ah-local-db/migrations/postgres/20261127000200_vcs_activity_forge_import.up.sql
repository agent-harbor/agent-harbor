-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- PostgreSQL twin of the SQLite migration of the same id: what the VCS
-- activity metrics forge import asked each forge, and when
-- (specs/VCS-Activity-Metrics.md "Forge import"; milestone VAM-M4). See the
-- SQLite file for the subjects and how often each is asked again.
--
-- A multi-tenant server never runs the import (it never runs the VCS
-- activity consumer), so the table takes the unserved hosted posture of the
-- registry tables (UNSERVED_TENANT_TABLES in crates/ah-migrate).

CREATE TABLE vcs_forge_lookups (
    org_id       text NOT NULL,
    forge        text NOT NULL,
    kind         text NOT NULL,
    subject      text NOT NULL,
    looked_up_at bigint NOT NULL,
    outcome      text NOT NULL,
    CONSTRAINT vcs_forge_lookups_pkey PRIMARY KEY (org_id, forge, kind, subject),
    CONSTRAINT vcs_forge_lookups_forge_check
        CHECK (length(forge) >= 1 AND length(forge) <= 253),
    CONSTRAINT vcs_forge_lookups_kind_check
        CHECK (kind = ANY (ARRAY['self', 'email', 'keys'])),
    CONSTRAINT vcs_forge_lookups_subject_check
        CHECK (length(subject) <= 320),
    CONSTRAINT vcs_forge_lookups_outcome_check
        CHECK (outcome = ANY (ARRAY['found', 'not_found']))
);
