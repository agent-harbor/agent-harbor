-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The variant a collector last read (specs/Account-Limits-Dashboard.md
-- § Collector health, "Variant recognition", rule 6; milestone AL24 of
-- milestones/2026-10-21-Account-Limits-Dashboard.milestones.org).
--
-- Every parser of an external shape (a usage body, an agent's usage screen,
-- a browser page) declares the shapes it knows as variants, each with an id
-- registered in the breakage registry. `last_variant` is the id the
-- collector's last parsed answer matched, or `unknown` when none did: a
-- registry identifier (`^[a-z][a-z0-9_]{0,23}$`), never text of an answer.
-- NULL until a run of the collector parsed an answer.
ALTER TABLE account_limit_collector_state ADD COLUMN last_variant TEXT;
