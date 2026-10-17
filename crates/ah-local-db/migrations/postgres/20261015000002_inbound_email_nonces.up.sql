-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model. Replicas sharing this database share the replay state,
-- so a nonce accepted by one replica is refused or deduplicated by every other.

CREATE TABLE inbound_email_nonces (
    key_id         text NOT NULL,
    nonce          text NOT NULL,
    request_digest text NOT NULL,
    state          text NOT NULL,
    expires_at     bigint NOT NULL,
    CONSTRAINT inbound_email_nonces_pkey PRIMARY KEY (key_id, nonce),
    CONSTRAINT inbound_email_nonces_state_check CHECK (state = ANY (ARRAY[
        'pending'::text, 'accepted'::text]))
);

CREATE INDEX idx_inbound_email_nonces_expires_at
    ON inbound_email_nonces USING btree (expires_at);
