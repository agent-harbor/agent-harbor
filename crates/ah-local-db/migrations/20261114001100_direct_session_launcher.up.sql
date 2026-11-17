-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The launcher on record of a direct session (specs/LLM-Request-Capture.md
-- LRC-AREQ1, "remote proxy"; specs/REST-Service/API.md
-- `PUT /api/v1/sessions/{id}/direct`).
--
-- A direct session has no task, so it had no launcher on record, and the hub
-- refused every usage record a remote proxy posted for it under a device
-- token issued by a user. The launcher of a direct session is the user its
-- first registration was authenticated as, the user the registering daemon's
-- own device token is issued by. NULL is the deployment owner of a
-- single-user server (a caller with no user id), and also every row
-- registered before this column existed.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column. A build before this migration registers
-- rows without it, which keep the old behaviour.
ALTER TABLE direct_sessions ADD COLUMN launcher_user_id TEXT;
