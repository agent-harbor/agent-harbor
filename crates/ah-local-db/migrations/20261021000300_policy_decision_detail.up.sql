-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Data-source read audit (specs/Sensitive-Data-Sources.md § "Audit"; SDS6).
--
-- Every content read through a data endpoint appends a row to the hash-chained
-- policy decision log, verb `data-source.read`. Its fixed columns cannot carry
-- what such a record needs (the principal kind and session, the sources, the
-- item ids, the bytes served, whether masking was lifted, the step-up grant
-- used), so the log gains one optional column:
--
-- * `detail` is a JSON object written by the deciding layer, or NULL. The
--   per-row event hash covers it when it is present
--   (`ah_local_db::policy_decision_log`), so a row whose detail is edited no
--   longer verifies; a NULL detail hashes exactly as before this migration, so
--   every existing chain still verifies.
--
-- The index serves the audit listing (`ah audit data-sources`): the newest
-- rows of one verb in one organization's chain.
--
-- The migration only adds a nullable column and an index; it rewrites no row,
-- so the append-only trigger is not involved.
ALTER TABLE policy_decision_log ADD COLUMN detail TEXT;

CREATE INDEX idx_policy_decision_log_verb_seq ON policy_decision_log (org_id, verb, seq);
