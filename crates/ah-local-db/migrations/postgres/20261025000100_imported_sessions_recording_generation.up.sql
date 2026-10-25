-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Fleet-Session-Archive.md §3 "Native-file check"; FSA4).
-- `bigint`, the type the SQLite INTEGER value decodes to through the `Any`
-- driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the table keeps its forced
-- tenant floor on `org_id` and the request role's SELECT, INSERT and UPDATE,
-- which a new column does not change.

ALTER TABLE imported_sessions
    ADD COLUMN recording_generation bigint NOT NULL DEFAULT 1,
    ADD CONSTRAINT imported_sessions_recording_generation_check
        CHECK (recording_generation >= 1);
