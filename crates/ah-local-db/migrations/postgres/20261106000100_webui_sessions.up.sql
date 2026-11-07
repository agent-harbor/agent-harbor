-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model.

CREATE TABLE webui_sessions (
    secret_digest  text NOT NULL,
    method         text NOT NULL,
    keep_signed_in integer NOT NULL,
    created_at     bigint NOT NULL,
    last_used_at   bigint NOT NULL,
    expires_at     bigint NOT NULL,
    revoked_at     bigint,
    CONSTRAINT webui_sessions_pkey PRIMARY KEY (secret_digest),
    CONSTRAINT webui_sessions_method_check CHECK (method = ANY (ARRAY[
        'password'::text, 'passkey'::text, 'login-link'::text])),
    CONSTRAINT webui_sessions_keep_signed_in_check CHECK (keep_signed_in = ANY (ARRAY[0, 1]))
);

CREATE INDEX idx_webui_sessions_expires_at
    ON webui_sessions USING btree (expires_at);
