-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Email-Login-Link-Forwarding.md "Production Login-Mailbox
-- Entry Point"; Inbound Email M3B).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every owner row belongs to one
-- organization, so `ah-migrate` converges `inbound_login_mailbox_owners` to
-- the forced tenant floor on `org_id`, with request SELECT, INSERT, UPDATE and
-- DELETE (a mailbox is set up, rotated, has its pending login recorded, and is
-- revoked). The two tenant-less tables of 20261016000001 stay tenant-less:
-- mail is routed before any organization is known.

CREATE TABLE inbound_login_mailbox_owners (
    mailbox_id      text NOT NULL,
    org_id          text NOT NULL,
    user_id         text NOT NULL,
    account         text NOT NULL,
    slug            text,
    created_at      bigint NOT NULL,
    rotated_at      bigint,
    pending_profile text,
    CONSTRAINT inbound_login_mailbox_owners_pkey PRIMARY KEY (mailbox_id),
    CONSTRAINT inbound_login_mailbox_owners_owner_account
        UNIQUE (org_id, user_id, account),
    CONSTRAINT inbound_login_mailbox_owners_mailbox_id_check
        CHECK (length(mailbox_id) = 36),
    CONSTRAINT inbound_login_mailbox_owners_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT inbound_login_mailbox_owners_user_id_check CHECK (length(user_id) > 0),
    CONSTRAINT inbound_login_mailbox_owners_account_check
        CHECK (length(account) >= 1 AND length(account) <= 64),
    CONSTRAINT inbound_login_mailbox_owners_slug_check
        CHECK (slug IS NULL OR length(slug) > 0),
    CONSTRAINT inbound_login_mailbox_owners_pending_profile_check
        CHECK (pending_profile IS NULL OR length(pending_profile) > 0)
);

CREATE INDEX idx_inbound_login_addresses_account
    ON inbound_login_addresses USING btree (account);
