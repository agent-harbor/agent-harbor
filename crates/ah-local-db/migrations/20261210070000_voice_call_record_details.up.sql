-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The call history's details (specs/WebUI-PRD.md WCALL-AREQ7: "its reason or
-- situation ... An urgent call shows its 'was this urgent?' mark";
-- specs/Voice-Channel.md § Records).
-- * `details_json`: the ring's details, a JSON object written with the whole
--   record: `situation`, and for an urgent call `reason`, `urgency` and
--   `whyNow`.
-- * `urgent_mark`: the user's "was this urgent?" mark of an urgent call, `yes`
--   or `no`; NULL until given. Written only by its own statement, never by
--   the record's whole-record write, so a later write of the record keeps it.
ALTER TABLE voice_call_records ADD COLUMN details_json text NOT NULL DEFAULT '{}';
ALTER TABLE voice_call_records ADD COLUMN urgent_mark text;
