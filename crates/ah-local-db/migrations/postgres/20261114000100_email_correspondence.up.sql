-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Communication-Channels.md EML-AREQ3).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization. No real-hosted serving path reads or writes these tables yet
-- (the Email Channel's mailbox polling is a single-user server's), so
-- `ah-migrate` converges them to the forced tenant floor on `org_id` with no
-- serving principal holding any authority on them.

CREATE TABLE email_threads (
    org_id               text NOT NULL,
    thread_id            text NOT NULL,
    channel_id           text NOT NULL,
    counterparty         text NOT NULL,
    subject              text NOT NULL,
    asked                text NOT NULL,
    owner_kind           text NOT NULL,
    owner_id             text NOT NULL,
    turn                 text NOT NULL,
    last_sent_at         text NOT NULL,
    last_sent_message_id text NOT NULL,
    follow_up_at         text,
    follow_up_task_id    text,
    follow_up_text       text,
    reminder_request_id  text,
    outcome              text,
    outcome_note         text,
    created_at           text NOT NULL,
    updated_at           text NOT NULL,
    CONSTRAINT email_threads_pkey PRIMARY KEY (org_id, thread_id),
    CONSTRAINT email_threads_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT email_threads_thread_id_check CHECK (length(thread_id) > 0),
    CONSTRAINT email_threads_channel_id_check CHECK (length(channel_id) > 0),
    CONSTRAINT email_threads_counterparty_check CHECK (length(counterparty) > 0),
    CONSTRAINT email_threads_owner_kind_check
        CHECK (owner_kind = ANY (ARRAY['agent'::text, 'session'::text, 'task'::text])),
    CONSTRAINT email_threads_owner_id_check CHECK (length(owner_id) > 0),
    CONSTRAINT email_threads_turn_check
        CHECK (turn = ANY (ARRAY['them'::text, 'us'::text, 'closed'::text])),
    CONSTRAINT email_threads_outcome_check
        CHECK (outcome IS NULL OR outcome = ANY (ARRAY['quote'::text, 'order'::text,
                                                       'refusal'::text, 'no_answer'::text,
                                                       'other'::text]))
);

CREATE INDEX idx_email_threads_turn ON email_threads(org_id, turn, updated_at);

CREATE TABLE email_thread_replies (
    org_id      text NOT NULL,
    thread_id   text NOT NULL,
    message_id  text NOT NULL,
    sender      text NOT NULL,
    excerpt     text NOT NULL,
    received_at text NOT NULL,
    state       text NOT NULL,
    summary     text,
    recorded_at text,
    recorded_by text,
    CONSTRAINT email_thread_replies_pkey PRIMARY KEY (org_id, thread_id, message_id),
    CONSTRAINT email_thread_replies_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT email_thread_replies_thread_id_check CHECK (length(thread_id) > 0),
    CONSTRAINT email_thread_replies_message_id_check CHECK (length(message_id) > 0),
    CONSTRAINT email_thread_replies_state_check
        CHECK (state = ANY (ARRAY['new'::text, 'recorded'::text]))
);

CREATE INDEX idx_email_thread_replies_state ON email_thread_replies(org_id, thread_id, state);

ALTER TABLE email_outbound_messages ADD COLUMN reply_to_thread_id text;
ALTER TABLE email_outbound_messages ADD COLUMN reply_to_message_id text;
