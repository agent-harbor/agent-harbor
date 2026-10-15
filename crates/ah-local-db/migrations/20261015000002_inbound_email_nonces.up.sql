-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Replay and retry state of the provider-neutral inbound message API
-- (POST /api/v1/inbound-email/messages, specs/Communication-Channels.md
-- "The inbound message API"). One row per (adapter key, nonce) claimed by a
-- correctly signed request. `request_digest` is the hex SHA-256 of the
-- request's signed content without its timestamp, so a retry of the same
-- delivery is recognised and a reused nonce on different content is refused.
-- `state` is 'pending' while the request is being processed and 'accepted'
-- once it was handed downstream. Rows expire (`expires_at`, Unix seconds)
-- after the signature timestamp window and are pruned on later claims.
-- The table carries no tenant column: adapters authenticate as the
-- deployment, before any organization is known.
CREATE TABLE inbound_email_nonces (
    key_id TEXT NOT NULL,
    nonce TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'accepted')),
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (key_id, nonce)
);

CREATE INDEX idx_inbound_email_nonces_expires_at ON inbound_email_nonces (expires_at);
