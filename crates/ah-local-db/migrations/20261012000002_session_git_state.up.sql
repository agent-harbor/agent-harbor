-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Inspection is private host state; ordinary session updates never set it.
ALTER TABLE sessions ADD COLUMN git_inspection TEXT;
