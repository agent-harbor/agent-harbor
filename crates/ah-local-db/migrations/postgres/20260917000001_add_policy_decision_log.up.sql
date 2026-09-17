-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- PostgreSQL twin of the Fleet Connect M1 executor-plane policy tables. See the
-- SQLite sibling in `migrations/` for the full rationale.
--
-- Type mapping vs the SQLite source: INTEGER counters become BIGINT, BLOB
-- becomes BYTEA. `org_id` / `org_id` stay TEXT (matching the existing
-- `issued_svids.tenant`), so a portable executor id never has to be cast.

CREATE TABLE IF NOT EXISTS policy_decision_log (
    org_id         TEXT NOT NULL,
    seq            BIGINT NOT NULL,
    decision_id    TEXT NOT NULL,
    request_id     TEXT NOT NULL,
    actor_id_hash  TEXT NOT NULL,
    executor_id    TEXT,
    verb           TEXT NOT NULL,
    decision       TEXT NOT NULL CHECK (decision IN ('allow', 'deny')),
    reason_code    TEXT NOT NULL,
    policy_version TEXT NOT NULL,
    access_epoch   BIGINT NOT NULL,
    trace_id       TEXT NOT NULL,
    decided_at     BIGINT NOT NULL,
    prev_hash      BYTEA NOT NULL,
    event_hash     BYTEA NOT NULL,
    PRIMARY KEY (org_id, seq)
);

CREATE UNIQUE INDEX IF NOT EXISTS policy_decision_log_decision_id_uq
    ON policy_decision_log(decision_id);

CREATE INDEX IF NOT EXISTS idx_policy_decision_log_actor_window
    ON policy_decision_log(org_id, actor_id_hash, verb, decided_at);

-- Append-only. The hosted deployment additionally withholds UPDATE/DELETE
-- grants from the serving role; the trigger is the belt that holds even when a
-- migration or superuser session forgets the braces.
CREATE OR REPLACE FUNCTION policy_decision_log_append_only()
RETURNS TRIGGER AS $$
BEGIN
    RAISE EXCEPTION 'policy_decision_log is append-only';
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS policy_decision_log_no_mutation ON policy_decision_log;
CREATE TRIGGER policy_decision_log_no_mutation
BEFORE UPDATE OR DELETE ON policy_decision_log
FOR EACH ROW EXECUTE FUNCTION policy_decision_log_append_only();

CREATE TABLE IF NOT EXISTS org_executor_policies (
    org_id              TEXT PRIMARY KEY,
    self_enroll_allowed SMALLINT NOT NULL DEFAULT 1
        CHECK (self_enroll_allowed IN (0, 1)),
    policy_name         TEXT NOT NULL DEFAULT 'executor.self_enroll.default',
    policy_version      TEXT NOT NULL DEFAULT 'v1',
    access_epoch        BIGINT NOT NULL DEFAULT 0 CHECK (access_epoch >= 0),
    updated_at          BIGINT NOT NULL DEFAULT 0
);

ALTER TABLE issued_svids ADD COLUMN IF NOT EXISTS owner_user_id TEXT;

CREATE INDEX IF NOT EXISTS idx_issued_svids_owner
    ON issued_svids(tenant, owner_user_id);
