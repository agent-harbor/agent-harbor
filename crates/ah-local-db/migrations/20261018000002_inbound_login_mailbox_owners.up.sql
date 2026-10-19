-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Owners of the inbound email bridge's login mailboxes: the production
-- login-mailbox entry point (specs/Email-Login-Link-Forwarding.md
-- "Production Login-Mailbox Entry Point"; Inbound Email M3B).
--
-- inbound_login_mailbox_owners: one row per login mailbox, which is one
-- credential account of one owner, (org_id, user_id, account).
-- * `mailbox_id` is a UUIDv7 minted when the mailbox is set up. It is the
--   deployment-unique account key of the two tenant-less tables of
--   20261016000001_inbound_login_mailboxes: `inbound_login_addresses.account`
--   and `inbound_login_requests.account` carry the mailbox id, never the
--   account name, so correlation and consumption cannot cross accounts, users
--   or organizations even when two owners name an account alike.
-- * `account` is the registry account name (1-64 characters, validated by
--   the server before it is stored).
-- * `slug` is the user slug rendered into the address, NULL under a
--   slug-less address template. Routing is by token, so slugs need not be
--   unique.
-- * `created_at` / `rotated_at` are Unix milliseconds of the server clock;
--   `rotated_at` is NULL until the first rotation.
-- * `pending_profile` is the sender profile of the mailbox's open pending
--   login (at most one is open per mailbox; opening another supersedes it).
--   It describes the `inbound_login_requests` row of this mailbox, when one
--   exists, and is meaningless otherwise.
--
-- The table carries `org_id` and is tenant-scoped (Hosted-Tenant-Isolation.md:
-- the request role reaches it only in the owner organization's signed tenant
-- transaction). Every route reads this row under the request's tenant first,
-- and only then touches the tenant-less tables by `mailbox_id`. Rotation and
-- revocation change this row and the tenant-less rows in one transaction.
--
-- The migration only adds a table and an index; it rewrites no existing row.
CREATE TABLE inbound_login_mailbox_owners (
    mailbox_id TEXT PRIMARY KEY CHECK (length(mailbox_id) = 36),
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    user_id TEXT NOT NULL CHECK (length(user_id) > 0),
    account TEXT NOT NULL CHECK (length(account) BETWEEN 1 AND 64),
    slug TEXT CHECK (slug IS NULL OR length(slug) > 0),
    created_at INTEGER NOT NULL,
    rotated_at INTEGER,
    pending_profile TEXT CHECK (pending_profile IS NULL OR length(pending_profile) > 0),
    UNIQUE (org_id, user_id, account)
);

-- Rotation and revocation find a mailbox's registered address by its account
-- key (the mailbox id), not by the token hash the table is keyed by.
CREATE INDEX idx_inbound_login_addresses_account ON inbound_login_addresses (account);
