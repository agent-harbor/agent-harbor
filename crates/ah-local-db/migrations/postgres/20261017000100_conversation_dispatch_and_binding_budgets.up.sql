-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Conversation dispatch through admission and the binding-level budget
-- ledger (specs/Execution-Profiles.md "Admission", "Binding budgets"; campaign
-- milestone WA5). The PostgreSQL half of the SQLite migration of the same
-- version; see that file for the model.
--
-- * `execution_contracts` gains the `conversation` caller kind and the
--   caller-owned `binding` column. PostgreSQL changes the CHECK constraint
--   and adds the column in place; the immutability trigger refuses UPDATE
--   and DELETE of rows, not DDL, so existing rows keep their records with a
--   NULL binding.
-- * `binding_budgets` and `conversation_dispatches` are org-scoped like
--   every hosted tenant relation.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization, so `ah-migrate` converges both new relations to the forced
-- tenant floor on `org_id`. The request role gets SELECT, INSERT and UPDATE
-- on `conversation_dispatches` (a dispatch advances through its states; none
-- is deleted) and SELECT, INSERT, UPDATE and DELETE on `binding_budgets`
-- (an operator sets, tops up and removes a ceiling).

ALTER TABLE execution_contracts DROP CONSTRAINT execution_contracts_caller_kind_check;

ALTER TABLE execution_contracts ADD CONSTRAINT execution_contracts_caller_kind_check
    CHECK (caller_kind = ANY (ARRAY[
        'manual'::text, 'schedule'::text, 'delegated-agent'::text, 'sub-session'::text,
        'operation'::text, 'conversation'::text]));

ALTER TABLE execution_contracts ADD COLUMN binding text;

ALTER TABLE execution_contracts ADD CONSTRAINT execution_contracts_binding_check
    CHECK (binding IS NULL OR length(binding) > 0);

CREATE INDEX idx_execution_contracts_binding
    ON execution_contracts USING btree (org_id, binding)
    WHERE binding IS NOT NULL;

CREATE TABLE binding_budgets (
    org_id     text NOT NULL,
    binding    text NOT NULL,
    unit       text NOT NULL,
    total      double precision NOT NULL,
    updated_by text,
    updated_at text NOT NULL,
    CONSTRAINT binding_budgets_pkey PRIMARY KEY (org_id, binding),
    CONSTRAINT binding_budgets_binding_check CHECK (length(binding) > 0),
    CONSTRAINT binding_budgets_unit_check CHECK (unit = ANY (ARRAY['tokens'::text, 'usd'::text])),
    CONSTRAINT binding_budgets_total_check CHECK (total > 0)
);

CREATE TABLE conversation_dispatches (
    org_id              text NOT NULL,
    dispatch_id         text NOT NULL,
    channel_id          text NOT NULL,
    channel_type        text NOT NULL,
    conversation_id     text NOT NULL,
    seq                 bigint NOT NULL,
    message_key         text NOT NULL,
    inbound_message_id  bigint,
    prompt              text NOT NULL,
    approval            text NOT NULL,
    state               text NOT NULL,
    task_id             text,
    reply               text,
    refusal             text,
    decided_by          text,
    decided_at          text,
    outbound_message_id bigint,
    delivered_at        text,
    created_at          text NOT NULL,
    updated_at          text NOT NULL,
    CONSTRAINT conversation_dispatches_pkey PRIMARY KEY (org_id, dispatch_id),
    CONSTRAINT conversation_dispatches_message_key
        UNIQUE (org_id, channel_id, conversation_id, message_key),
    CONSTRAINT conversation_dispatches_seq
        UNIQUE (org_id, channel_id, conversation_id, seq),
    CONSTRAINT conversation_dispatches_dispatch_id_check CHECK (dispatch_id LIKE 'cdp_%'),
    CONSTRAINT conversation_dispatches_channel_id_check CHECK (length(channel_id) > 0),
    CONSTRAINT conversation_dispatches_channel_type_check CHECK (length(channel_type) > 0),
    CONSTRAINT conversation_dispatches_conversation_id_check CHECK (length(conversation_id) > 0),
    CONSTRAINT conversation_dispatches_seq_check CHECK (seq >= 1),
    CONSTRAINT conversation_dispatches_message_key_check CHECK (length(message_key) > 0),
    CONSTRAINT conversation_dispatches_approval_check
        CHECK (approval = ANY (ARRAY['autonomous'::text, 'draft'::text])),
    CONSTRAINT conversation_dispatches_state_check CHECK (state = ANY (ARRAY[
        'launching'::text, 'running'::text, 'refused'::text, 'ready'::text, 'draft'::text,
        'approved'::text, 'rejected'::text, 'delivered'::text])),
    CONSTRAINT conversation_dispatches_delivered_check
        CHECK (state <> 'delivered'::text OR delivered_at IS NOT NULL)
);

CREATE INDEX idx_conversation_dispatches_unsettled
    ON conversation_dispatches USING btree (org_id, channel_id, conversation_id, seq)
    WHERE state <> ALL (ARRAY['delivered'::text, 'rejected'::text]);
