-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- A call's transcript in its record (specs/Voice-Channel.md § Records: the
-- record has "the transcript, the decisions and the verdict"; WebUI-PRD.md
-- WCALL-AREQ7: a call's page shows its transcript after the call).
-- `transcript_json`: a JSON array of the call's spoken turns, each `role`,
-- `turn` and `text` (and the engine's `kind`, when it named one), as the
-- call's `transcript` events carried them; written with the whole record.
ALTER TABLE voice_call_records ADD COLUMN transcript_json text NOT NULL DEFAULT '[]';
