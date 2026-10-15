-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Executor credential grants (specs/Durable-Execution-State-and-HA.md §4, "No
-- long-lived secrets in durable payloads").
--
-- A durable `ExecuteAgent` command never carries a credential value. The
-- server seals the run's credentials (`credential_env`, `credential_files`)
-- into one grant per command, bound to the command, the target executor and
-- its organization, and the command carries only an opaque single-use
-- reference to it. When the executor starts the run it redeems the reference
-- over its own SVID-authenticated connection; the gateway that terminates the
-- connection checks the binding and burns the grant in the same transaction
-- that reads it.
--
-- * `command_id` is the grant's key and the command it belongs to. A command
--   has at most one live grant; a dispatch that rebuilds the command while it
--   is still `queued` (a recovery after a restart) replaces both together.
--   Deleting the command deletes its grant.
-- * `secret_sha256` is the SHA-256 (hex) of the reference. The reference
--   itself is stored nowhere but in the command it was minted for.
-- * `sealed_bundle` is the credential bundle sealed with the deployment's
--   executor credential key (`AH_EXECUTOR_CREDENTIAL_KEY`), which no database
--   holds, with the binding as associated data. It is NULL once redeemed.
-- * `expires_at` is the command's own expiry: a grant never outlives the
--   command TTL. All times are the DB-time ISO strings `commands` uses.

CREATE TABLE executor_credential_grants (
    command_id TEXT PRIMARY KEY
        REFERENCES commands (command_id) ON DELETE CASCADE,
    org_id TEXT NOT NULL,
    executor_id TEXT NOT NULL,
    secret_sha256 TEXT NOT NULL CHECK (length(secret_sha256) = 64),
    sealed_bundle TEXT,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    redeemed_at TEXT,
    CHECK (redeemed_at IS NULL OR sealed_bundle IS NULL)
);

CREATE INDEX idx_executor_credential_grants_expires
    ON executor_credential_grants (expires_at);
