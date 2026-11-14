-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Communication-Channels.md EML-AREQ2).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization. No real-hosted serving path reads or writes these tables yet
-- (the Email Channel's mailbox polling is a single-user server's), so
-- `ah-migrate` converges them to the forced tenant floor on `org_id` with no
-- serving principal holding any authority on them.

CREATE TABLE email_outbound_messages (
    org_id     text NOT NULL,
    request_id text NOT NULL,
    channel_id text NOT NULL,
    to_address text NOT NULL,
    subject    text NOT NULL,
    owner_kind text NOT NULL,
    owner_id   text NOT NULL,
    state      text NOT NULL,
    message_id text,
    thread_id  text,
    refusal    text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    CONSTRAINT email_outbound_messages_pkey PRIMARY KEY (org_id, request_id),
    CONSTRAINT email_outbound_messages_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT email_outbound_messages_request_id_check CHECK (length(request_id) > 0),
    CONSTRAINT email_outbound_messages_channel_id_check CHECK (length(channel_id) > 0),
    CONSTRAINT email_outbound_messages_to_address_check CHECK (length(to_address) > 0),
    CONSTRAINT email_outbound_messages_owner_kind_check
        CHECK (owner_kind = ANY (ARRAY['agent'::text, 'session'::text, 'task'::text])),
    CONSTRAINT email_outbound_messages_owner_id_check CHECK (length(owner_id) > 0),
    CONSTRAINT email_outbound_messages_state_check
        CHECK (state = ANY (ARRAY['awaiting'::text, 'sending'::text, 'sent'::text, 'refused'::text]))
);

CREATE TABLE email_suppressions (
    org_id        text NOT NULL,
    address       text NOT NULL,
    reason        text NOT NULL,
    code          text NOT NULL,
    channel_id    text NOT NULL,
    suppressed_at text NOT NULL,
    CONSTRAINT email_suppressions_pkey PRIMARY KEY (org_id, address),
    CONSTRAINT email_suppressions_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT email_suppressions_address_check CHECK (length(address) > 0),
    CONSTRAINT email_suppressions_reason_check
        CHECK (reason = ANY (ARRAY['hard_bounce'::text, 'complaint'::text]))
);
