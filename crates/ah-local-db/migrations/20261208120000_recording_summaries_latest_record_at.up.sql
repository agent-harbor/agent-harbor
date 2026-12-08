-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- When a session's recording last grew: the newest AHR record header time
-- the fold has read, RFC 3339. The session's updatedAt in the list and the
-- show (Session-Analytics.md: activity advances updatedAt), where the list's
-- summary otherwise knows only its session-info records' times.
--
-- Filled by the normal fold pass from the record headers of the blocks it
-- reads (no payload is decoded for it), so it needs no new fold version.
-- NULL for a row folded before this column: the backfill fills it with the
-- row's recording_modified_ms (when the file was last written), no file read.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column. A build before this migration does not read
-- it, and its upserts leave it as it was.

ALTER TABLE recording_summaries ADD COLUMN latest_record_at TEXT;
