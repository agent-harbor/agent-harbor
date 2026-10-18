-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261017000100_conversation_dispatch_and_binding_budgets.
-- Conversation dispatch state and binding budgets are lost, and the
-- `binding` column of every admitted contract with it. A contract admitted
-- for a `conversation` caller cannot be represented by the previous shape,
-- so the copy then fails on the old caller-kind CHECK and the revert is
-- refused rather than silently dropping that launch record.

DROP INDEX IF EXISTS idx_conversation_dispatches_unsettled;
DROP TABLE IF EXISTS conversation_dispatches;
DROP TABLE IF EXISTS binding_budgets;

DROP TRIGGER execution_contracts_no_update;
DROP TRIGGER execution_contracts_no_delete;
DROP INDEX idx_execution_contracts_binding;
DROP INDEX idx_execution_contracts_idempotency;
DROP INDEX idx_execution_contracts_task;
DROP INDEX idx_execution_contracts_session;
DROP INDEX idx_execution_contracts_parent;
ALTER TABLE execution_contracts RENAME TO execution_contracts_with_conversation;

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

INSERT INTO execution_contracts
    (org_id, contract_id, team_key, digest, document, origins, caller_kind, caller_ref,
     task_id, session_id, parent_contract_id, idempotency_key, request_digest, principal,
     scope_workspace, created_at)
SELECT org_id, contract_id, team_key, digest, document, origins, caller_kind, caller_ref,
       task_id, session_id, parent_contract_id, idempotency_key, request_digest, principal,
       scope_workspace, created_at
FROM execution_contracts_with_conversation
ORDER BY rowid;

DROP TABLE execution_contracts_with_conversation;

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
