-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Email-Login-Link-Forwarding.md § 5, "Activation" and
-- "Arrival record"; Credential-Automation M23 part T2A).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the new columns of
-- inbound_login_mailbox_owners stay under that table's forced tenant floor,
-- with the request privileges it already has (an activation is an UPDATE).
-- inbound_login_arrivals is tenant-less, like inbound_login_requests: mail is
-- routed before any organization is known, and the owner route reads it only
-- by the mailbox id of the caller's own owner row.

ALTER TABLE inbound_login_mailbox_owners
    ADD COLUMN channel_state text NOT NULL DEFAULT 'active',
    ADD COLUMN pending_purpose text,
    ADD COLUMN probe_taken_nonce text,
    ADD COLUMN verification_record text,
    ADD COLUMN activated_at bigint,
    ADD CONSTRAINT inbound_login_mailbox_owners_channel_state_check
        CHECK (channel_state IN ('active', 'pending-verification')),
    ADD CONSTRAINT inbound_login_mailbox_owners_pending_purpose_check
        CHECK (pending_purpose IS NULL OR pending_purpose IN ('login', 'probe'));

CREATE TABLE inbound_login_arrivals (
    id            text NOT NULL,
    mailbox_id    text NOT NULL,
    arrived_at    bigint NOT NULL,
    sender_domain text NOT NULL,
    authenticated integer NOT NULL,
    outcome       text NOT NULL,
    CONSTRAINT inbound_login_arrivals_pkey PRIMARY KEY (id),
    CONSTRAINT inbound_login_arrivals_id_check CHECK (length(id) = 36),
    CONSTRAINT inbound_login_arrivals_mailbox_id_check CHECK (length(mailbox_id) = 36),
    CONSTRAINT inbound_login_arrivals_sender_domain_check
        CHECK (length(sender_domain) >= 1 AND length(sender_domain) <= 253),
    CONSTRAINT inbound_login_arrivals_authenticated_check CHECK (authenticated IN (0, 1)),
    CONSTRAINT inbound_login_arrivals_outcome_check
        CHECK (length(outcome) >= 1 AND length(outcome) <= 64)
);

CREATE INDEX idx_inbound_login_arrivals_mailbox
    ON inbound_login_arrivals USING btree (mailbox_id, arrived_at);
CREATE INDEX idx_inbound_login_arrivals_arrived_at
    ON inbound_login_arrivals USING btree (arrived_at);
