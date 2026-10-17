-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Login mailboxes of the inbound email bridge (specs/Communication-Channels.md
-- "Inbound email: agent mailboxes", "Shared login state";
-- specs/Email-Login-Link-Forwarding.md). Kept in the server database so every
-- replica sharing it sees the same registry, pending logins and held mail, and
-- a restart loses none of them.
--
-- inbound_login_addresses: one row per registered login-<token> address.
-- * `token_sha256` is the lowercase hex SHA-256 of the canonical (lowercase)
--   login token. The token is 128 random bits, so the unsalted hash cannot be
--   inverted; neither the token nor the address is stored.
-- * `slug` is the user slug of the address, NULL under a slug-less template.
-- * `created_at` is the registration time, Unix milliseconds. A registration
--   has no expiry: the address sits in the user's forwarding filter until it
--   is rotated or the account opts out, which unregisters it.
--
-- inbound_login_requests: one row per pending login, keyed by its nonce.
-- * `allowed_sender_domains` is a JSON array of the lowercase sender domains
--   the login accepts; `subject_contains` the optional subject shape.
-- * `issued_at` / `expires_at` are Unix milliseconds of the server clock.
-- * `sealed_mail` is the one login mail held for the login, sealed under the
--   deployment's login mail key (AH_INBOUND_LOGIN_MAIL_KEY, held by no
--   database) with the nonce and account as associated data, base64; NULL
--   while nothing is held. `held_at` is when it was held.
-- A login is consumed, closed or pruned by deleting its row, which deletes its
-- held mail with it. Rows past `expires_at` are deleted by later operations.
--
-- Neither table carries a tenant column: mail is routed before any
-- organization is known (adapters authenticate as the deployment), like
-- inbound_email_nonces.
CREATE TABLE inbound_login_addresses (
    token_sha256 TEXT PRIMARY KEY CHECK (length(token_sha256) = 64),
    account TEXT NOT NULL,
    slug TEXT,
    created_at INTEGER NOT NULL
);

CREATE TABLE inbound_login_requests (
    nonce TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    allowed_sender_domains TEXT NOT NULL,
    subject_contains TEXT,
    issued_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    sealed_mail TEXT,
    held_at INTEGER,
    CHECK ((sealed_mail IS NULL) = (held_at IS NULL))
);

CREATE INDEX idx_inbound_login_requests_account ON inbound_login_requests (account);
CREATE INDEX idx_inbound_login_requests_expires_at ON inbound_login_requests (expires_at);
