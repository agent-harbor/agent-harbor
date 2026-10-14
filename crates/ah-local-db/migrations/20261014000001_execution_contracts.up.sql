-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Admitted execution contracts (specs/Execution-Profiles.md "Admission";
-- campaign milestone WA5).
--
-- Every launch path — `POST /api/v1/tasks` from any client, a schedule
-- occurrence, a delegated agent's session, an SDK sub-session, a durable
-- session operation — resolves its settings to one execution contract and
-- persists it here BEFORE anything is dispatched. The executor launches a
-- session under the contract recorded for it (its own, or its task's) and
-- re-checks the grants in force at dispatch: a recorded contract is the
-- record of what was admitted, never a grant of its own.
--
-- * `document` is the contract's RFC 8785 canonical JSON and `digest` its
--   content address (`sha256:` of it), verified when a contract is read
--   back. Caller-owned facts are columns, not part of the document, so
--   equivalent settings from any caller have the same digest: who launched
--   (`caller_kind`, `caller_ref` — a schedule occurrence, an operation, a
--   delegated agent's scope), the field `origins`, the `idempotency_key`
--   and the digest of the request it came with, the admitting `principal`,
--   the team (`team_key`, '' for the organization level) and the workspace
--   whose configuration layer the profile resolved in (`scope_workspace`).
-- * A task's own contract has `task_id` and no `session_id`, and is
--   written before the task row exists: there is deliberately no foreign
--   key to `tasks`, so a launch that stops between the two is recovered by
--   its idempotency key with the contract it was admitted under. A child
--   launch (sub-session, operation session, delegated-agent session) has
--   its `session_id` and the contract it was narrowed from
--   (`parent_contract_id`).
-- * Rows are immutable and never deleted (triggers): a session's launch
--   record must not change under it, and history outlives the task.

CREATE TABLE execution_contracts (
    org_id             TEXT NOT NULL,
    contract_id        TEXT NOT NULL CHECK (contract_id LIKE 'ctr_%'),
    team_key           TEXT NOT NULL DEFAULT '',
    digest             TEXT NOT NULL CHECK (digest LIKE 'sha256:%' AND length(digest) = 71),
    document           TEXT NOT NULL,
    origins            TEXT NOT NULL,
    caller_kind        TEXT NOT NULL CHECK (caller_kind IN
        ('manual', 'schedule', 'delegated-agent', 'sub-session', 'operation')),
    caller_ref         TEXT,
    task_id            TEXT,
    session_id         TEXT,
    parent_contract_id TEXT,
    idempotency_key    TEXT CHECK (idempotency_key IS NULL OR length(idempotency_key) > 0),
    request_digest     TEXT,
    principal          TEXT,
    scope_workspace    TEXT,
    created_at         TEXT NOT NULL,
    PRIMARY KEY (org_id, contract_id),
    FOREIGN KEY (org_id, parent_contract_id)
        REFERENCES execution_contracts(org_id, contract_id),
    CHECK (task_id IS NOT NULL OR session_id IS NOT NULL)
);

CREATE UNIQUE INDEX idx_execution_contracts_idempotency
    ON execution_contracts(org_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE UNIQUE INDEX idx_execution_contracts_task
    ON execution_contracts(org_id, task_id)
    WHERE task_id IS NOT NULL AND session_id IS NULL;

CREATE UNIQUE INDEX idx_execution_contracts_session
    ON execution_contracts(org_id, session_id)
    WHERE session_id IS NOT NULL;

CREATE INDEX idx_execution_contracts_parent
    ON execution_contracts(org_id, parent_contract_id)
    WHERE parent_contract_id IS NOT NULL;

CREATE TRIGGER execution_contracts_no_update
BEFORE UPDATE ON execution_contracts
BEGIN
    SELECT RAISE(ABORT, 'admitted execution contracts are immutable');
END;

CREATE TRIGGER execution_contracts_no_delete
BEFORE DELETE ON execution_contracts
BEGIN
    SELECT RAISE(ABORT, 'admitted execution contracts are immutable');
END;
