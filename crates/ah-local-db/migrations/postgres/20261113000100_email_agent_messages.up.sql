-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Communication-Channels.md EML-AREQ1).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization. No real-hosted serving path reads or writes this table yet
-- (the Email Channel's mailbox polling is a single-user server's), so
-- `ah-migrate` converges it to the forced tenant floor on `org_id` with no
-- serving principal holding any authority on it.

CREATE TABLE email_agent_messages (
    org_id     text NOT NULL,
    message_id text NOT NULL,
    channel_id text NOT NULL,
    thread_id  text NOT NULL,
    recipients text NOT NULL,
    subject    text NOT NULL,
    owner_kind text NOT NULL,
    owner_id   text NOT NULL,
    sent_at    text NOT NULL,
    CONSTRAINT email_agent_messages_pkey PRIMARY KEY (org_id, channel_id, message_id),
    CONSTRAINT email_agent_messages_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT email_agent_messages_message_id_check CHECK (length(message_id) > 0),
    CONSTRAINT email_agent_messages_channel_id_check CHECK (length(channel_id) > 0),
    CONSTRAINT email_agent_messages_thread_id_check CHECK (length(thread_id) > 0),
    CONSTRAINT email_agent_messages_owner_kind_check
        CHECK (owner_kind = ANY (ARRAY['agent'::text, 'session'::text, 'task'::text])),
    CONSTRAINT email_agent_messages_owner_id_check CHECK (length(owner_id) > 0)
);

CREATE INDEX idx_email_agent_messages_thread
    ON email_agent_messages USING btree (org_id, channel_id, thread_id);
