-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The front-end a session was started from (specs/Session-Lifecycle.md,
-- Every Session on the Lifecycle Feed, FES-AREQ10): `cli`, `ah-lite`,
-- `webui`, `tui`, `manager`, or a front-end id an extension contributes.
--
-- Written with the row and never changed. Rows written before this migration
-- did not record it, which the spec spells `unknown`, so the column defaults
-- to it and is never NULL. There is no CHECK: the set of front-end ids is
-- open (extensions add their own), and the application validates a value
-- before writing it and reads one it cannot parse as `unknown`.

ALTER TABLE sessions ADD COLUMN origin_front_end TEXT NOT NULL DEFAULT 'unknown';
