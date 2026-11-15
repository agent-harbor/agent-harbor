-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The Manager as a launch caller: a session the server spawns for one
-- evaluation of the Manager (specs/Manager-Agent.md § The seed, "the fresh
-- spawn host") is admitted like any task, with caller `manager`
-- (specs/Execution-Profiles.md § Admission, "Callers"). SQLite cannot alter a
-- CHECK, so the table is rebuilt with every row, index and trigger it had.

DROP TRIGGER execution_contracts_no_update;
DROP TRIGGER execution_contracts_no_delete;
DROP INDEX idx_execution_contracts_binding;
DROP INDEX idx_execution_contracts_idempotency;
DROP INDEX idx_execution_contracts_task;
DROP INDEX idx_execution_contracts_session;
DROP INDEX idx_execution_contracts_parent;
ALTER TABLE execution_contracts RENAME TO execution_contracts_before_manager;

CREATE TABLE execution_contracts (
    org_id             TEXT NOT NULL,
    contract_id        TEXT NOT NULL CHECK (contract_id LIKE 'ctr_%'),
    team_key           TEXT NOT NULL DEFAULT '',
    digest             TEXT NOT NULL CHECK (digest LIKE 'sha256:%' AND length(digest) = 71),
    document           TEXT NOT NULL,
    origins            TEXT NOT NULL,
    caller_kind        TEXT NOT NULL CHECK (caller_kind IN
        ('manual', 'schedule', 'delegated-agent', 'sub-session', 'operation',
         'conversation', 'manager')),
    caller_ref         TEXT,
    task_id            TEXT,
    session_id         TEXT,
    parent_contract_id TEXT,
    idempotency_key    TEXT CHECK (idempotency_key IS NULL OR length(idempotency_key) > 0),
    request_digest     TEXT,
    principal          TEXT,
    scope_workspace    TEXT,
    created_at         TEXT NOT NULL,
    binding            TEXT CHECK (binding IS NULL OR length(binding) > 0),
    PRIMARY KEY (org_id, contract_id),
    FOREIGN KEY (org_id, parent_contract_id)
        REFERENCES execution_contracts(org_id, contract_id),
    CHECK (task_id IS NOT NULL OR session_id IS NOT NULL)
);

INSERT INTO execution_contracts
    (org_id, contract_id, team_key, digest, document, origins, caller_kind, caller_ref,
     task_id, session_id, parent_contract_id, idempotency_key, request_digest, principal,
     scope_workspace, created_at, binding)
SELECT org_id, contract_id, team_key, digest, document, origins, caller_kind, caller_ref,
       task_id, session_id, parent_contract_id, idempotency_key, request_digest, principal,
       scope_workspace, created_at, binding
FROM execution_contracts_before_manager
ORDER BY rowid;

DROP TABLE execution_contracts_before_manager;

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

CREATE INDEX idx_execution_contracts_binding
    ON execution_contracts(org_id, binding)
    WHERE binding IS NOT NULL;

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
