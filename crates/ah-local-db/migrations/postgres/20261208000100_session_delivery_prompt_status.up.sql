-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- How far a delivered message got into the agent (specs/REST-Service/API.md
-- § prompt, `promptStatus`, a proposed amendment; specs/Session-Lifecycle.md
-- § Unified Delivery).
--
-- `delivery_evidence` names what confirmed the delivery: `structured` (a
-- structured-prompt consumer accepted it as a turn), `boundary` (the session's
-- recorder submitted it at the prompt boundary and confirmed the submit) or
-- `terminal_unverified` (written to the terminal of a recorder that predates
-- boundary delivery, which nothing confirms). NULL on every row written before
-- this migration, and while nothing has confirmed the message.
--
-- `processed_at` is when the session's recorder saw the agent start the turn
-- the message submitted. NULL until then, and for every route that cannot see
-- it.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): nullable columns. An older build neither reads nor writes them.

ALTER TABLE session_delivery_operations ADD COLUMN delivery_evidence text;
ALTER TABLE session_delivery_operations ADD COLUMN processed_at text;
