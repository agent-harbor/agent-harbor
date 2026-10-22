-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The channel state of a login mailbox and its arrival record: the Tier-2
-- scope and delivery verification gate (specs/Email-Login-Link-Forwarding.md
-- § 5, "Tier-2 scope and delivery verification gate", "Activation" and
-- "Arrival record"; Credential-Automation M23 part T2A).
--
-- inbound_login_mailbox_owners gains:
-- * `channel_state`: `active` (login mail is consumed) or
--   `pending-verification` (a Tier-2 registration that has not passed the
--   gate: only probes and forwarding confirmations are opened). Every
--   existing row stays `active`, as M3B registered it (decision 3).
-- * `pending_purpose`: why the mailbox's open pending login was opened,
--   `login` or `probe` (a probe's link or code is wiped at the take). NULL
--   for a login opened before this migration, which is a `login`.
-- * `probe_taken_nonce`: the nonce of the last probe login taken, which an
--   activation's verification record must name.
-- * `verification_record`: the activation's verification record (JSON: the
--   mode, a digest of the harness-read rule text, the probes' nonces and
--   outcomes, times; no address or secret), and `activated_at` (Unix
--   milliseconds), both NULL until a Tier-2 mailbox is activated.
--
-- inbound_login_arrivals: one row per message dispatched to a registered
-- login mailbox, taken or dropped, keyed by a UUID.
-- * `mailbox_id` is the owner row's mailbox id (the tenant-less account key,
--   as in inbound_login_requests).
-- * `arrived_at` is Unix milliseconds of the server clock.
-- * `sender_domain` is the DKIM-authenticated sender domain, or the From:
--   domain when the message did not authenticate (`authenticated` = 0).
-- * `outcome` is the dispatch outcome: `delivered` or the drop reason.
-- No subject, body, address, link or code is stored. Rows older than 24 hours
-- are deleted whenever an arrival is recorded or read.
--
-- The table carries no tenant column: mail is routed before any organization
-- is known, and the owner route reads it only by the mailbox id of the
-- caller's own owner row.
ALTER TABLE inbound_login_mailbox_owners
    ADD COLUMN channel_state TEXT NOT NULL DEFAULT 'active'
    CHECK (channel_state IN ('active', 'pending-verification'));
ALTER TABLE inbound_login_mailbox_owners
    ADD COLUMN pending_purpose TEXT
    CHECK (pending_purpose IS NULL OR pending_purpose IN ('login', 'probe'));
ALTER TABLE inbound_login_mailbox_owners ADD COLUMN probe_taken_nonce TEXT;
ALTER TABLE inbound_login_mailbox_owners ADD COLUMN verification_record TEXT;
ALTER TABLE inbound_login_mailbox_owners ADD COLUMN activated_at INTEGER;

CREATE TABLE inbound_login_arrivals (
    id TEXT PRIMARY KEY CHECK (length(id) = 36),
    mailbox_id TEXT NOT NULL CHECK (length(mailbox_id) = 36),
    arrived_at INTEGER NOT NULL,
    sender_domain TEXT NOT NULL CHECK (length(sender_domain) BETWEEN 1 AND 253),
    authenticated INTEGER NOT NULL CHECK (authenticated IN (0, 1)),
    outcome TEXT NOT NULL CHECK (length(outcome) BETWEEN 1 AND 64)
);

CREATE INDEX idx_inbound_login_arrivals_mailbox
    ON inbound_login_arrivals (mailbox_id, arrived_at);
CREATE INDEX idx_inbound_login_arrivals_arrived_at ON inbound_login_arrivals (arrived_at);
