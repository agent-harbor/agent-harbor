-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Conversation dispatch through admission and the binding-level budget
-- ledger (specs/Execution-Profiles.md "Admission", "Binding budgets";
-- specs/External-Conversation-Routing.md "Conversation dispatch"; campaign
-- milestone WA5).
--
-- * `execution_contracts` gains the `conversation` caller kind (an inbound
--   chat or email message launching a task) and the caller-owned `binding`
--   column: the binding a launch was started by (`schedule:<id>`,
--   `conversation:<channel id>`), inherited by every child launch narrowed from
--   it. A binding's ledger is derived from the tasks admitted under it, so
--   the column is what child accounting reads.
--   Neither is part of the contract document, so digests are unchanged.
--
--   SQLite cannot change a CHECK constraint in place, so the table is rebuilt
--   in the migration runner's transaction, as `20261015000004` rebuilt the
--   feed tables: the old table is renamed away (SQLite rewrites its
--   self-referencing foreign key to follow it), the new one is created under
--   the final name with the final foreign key text, the rows are copied in
--   their insertion order (every parent before its children, so the
--   immediate foreign key holds row by row), and the old table is dropped.
--   The immutability triggers go with the old table and are recreated.
--
-- * `binding_budgets`: a binding's spend ceiling, a lifetime ceiling with
--   explicit top-ups (the open question of Execution-Profiles.md, decided):
--   raising `total` is the top-up. What was spent is never stored here; it is
--   derived from the sessions of the binding's tasks, children included.
--
-- * `conversation_dispatches`: one row per inbound conversation message
--   dispatched onto task creation, under the channel that received it
--   (`channel_id`: the `channels` row of the bot, or the channel type of a
--   registration that has no row). Two bots of one organization may share a
--   chat, so a conversation is a chat as one channel sees it, and its
--   replies are posted through that channel only. `seq` orders a
--   conversation's replies:
--   a reply is delivered only after every earlier dispatch of the same
--   conversation is settled (delivered, rejected), which keeps output
--   ordering across a restart. `prompt` is the text the task is launched
--   with, so a dispatch interrupted before its task existed is relaunched
--   (under the same idempotency key) after a restart. `approval = 'draft'`
--   holds a finished reply as a draft until it is approved or rejected;
--   `outbound_message_id` and `delivered_at` are the outbound receipt (the
--   `channel_messages` row of the delivered reply), written once.

DROP TRIGGER execution_contracts_no_update;
DROP TRIGGER execution_contracts_no_delete;
DROP INDEX idx_execution_contracts_idempotency;
DROP INDEX idx_execution_contracts_task;
DROP INDEX idx_execution_contracts_session;
DROP INDEX idx_execution_contracts_parent;
ALTER TABLE execution_contracts RENAME TO execution_contracts_before_conversation;

CREATE TABLE execution_contracts (
    org_id             TEXT NOT NULL,
    contract_id        TEXT NOT NULL CHECK (contract_id LIKE 'ctr_%'),
    team_key           TEXT NOT NULL DEFAULT '',
    digest             TEXT NOT NULL CHECK (digest LIKE 'sha256:%' AND length(digest) = 71),
    document           TEXT NOT NULL,
    origins            TEXT NOT NULL,
    caller_kind        TEXT NOT NULL CHECK (caller_kind IN
        ('manual', 'schedule', 'delegated-agent', 'sub-session', 'operation',
         'conversation')),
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
       scope_workspace, created_at, NULL
FROM execution_contracts_before_conversation
ORDER BY rowid;

DROP TABLE execution_contracts_before_conversation;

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

CREATE TABLE binding_budgets (
    org_id     TEXT NOT NULL,
    binding    TEXT NOT NULL CHECK (length(binding) > 0),
    unit       TEXT NOT NULL CHECK (unit IN ('tokens', 'usd')),
    total      REAL NOT NULL CHECK (total > 0),
    updated_by TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, binding)
);

CREATE TABLE conversation_dispatches (
    org_id              TEXT NOT NULL,
    dispatch_id         TEXT NOT NULL CHECK (dispatch_id LIKE 'cdp_%'),
    channel_id          TEXT NOT NULL CHECK (length(channel_id) > 0),
    channel_type        TEXT NOT NULL CHECK (length(channel_type) > 0),
    conversation_id     TEXT NOT NULL CHECK (length(conversation_id) > 0),
    seq                 INTEGER NOT NULL CHECK (seq >= 1),
    message_key         TEXT NOT NULL CHECK (length(message_key) > 0),
    inbound_message_id  INTEGER,
    prompt              TEXT NOT NULL,
    approval            TEXT NOT NULL CHECK (approval IN ('autonomous', 'draft')),
    state               TEXT NOT NULL CHECK (state IN
        ('launching', 'running', 'refused', 'ready', 'draft', 'approved', 'rejected',
         'delivered')),
    task_id             TEXT,
    reply               TEXT,
    refusal             TEXT,
    decided_by          TEXT,
    decided_at          TEXT,
    outbound_message_id INTEGER,
    delivered_at        TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (org_id, dispatch_id),
    UNIQUE (org_id, channel_id, conversation_id, message_key),
    UNIQUE (org_id, channel_id, conversation_id, seq),
    CHECK (state <> 'delivered' OR delivered_at IS NOT NULL)
);

CREATE INDEX idx_conversation_dispatches_unsettled
    ON conversation_dispatches(org_id, channel_id, conversation_id, seq)
    WHERE state NOT IN ('delivered', 'rejected');
