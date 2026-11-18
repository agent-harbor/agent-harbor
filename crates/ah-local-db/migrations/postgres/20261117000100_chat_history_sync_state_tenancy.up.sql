-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Encrypted-Chat-History-Database.md, Planned
-- Changes "Tenant-scoped history (FSA12)", "Sync state"). On PostgreSQL the
-- seven sync-state tables never existed: the store's `ensure_schema` speaks
-- SQLite. Here they are created with their tenant and their owner from the
-- start, as the first two columns of every key, so that a member's state is
-- keyed within the member's tenant and the rows of a tenant can be copied out
-- of the shared database into a tenant's own database unchanged
-- (Hosted-Tenant-Isolation.md, "Planned: one PostgreSQL database per
-- tenant"). Integers are `bigint`, the type the SQLite INTEGER values decode
-- to through the `Any` driver; blobs are `bytea`.
--
-- Every row is one member's: `owner_user_id` is the member's platform user
-- id and is never `''` (a CHECK), so a member's row can never become
-- tenant-wide. A single-user server's one user, which has no platform user
-- id, is written as `''` on SQLite only.
--
-- Hosted posture (Hosted-Tenant-Isolation.md, "Planned: tenant-scoped
-- history (FSA12)"): `ah-migrate` converges each table to the forced tenant
-- floor on `org_id` with the request privileges SELECT, INSERT, UPDATE and
-- DELETE (`REQUEST_SIGNED_TENANT_TABLES`), plus the RESTRICTIVE owner policy
-- `owner_user_id = current_user_id()` for the request role, so a transaction
-- signed for the organization and the member reaches only that member's
-- rows.
--
-- No hosted path writes these tables yet: the backfill needs the member's
-- browser profiles and does not run on a multi-tenant server, and the tenant
-- data move that will import them is a draft (Tenant-Data-Moves.md).

CREATE TABLE chat_backfill_cursors (
    provider                    text NOT NULL,
    profile_name                text NOT NULL,
    high_watermark_conv_id      text,
    oldest_backfilled_conv_id   text,
    backfill_complete           bigint NOT NULL DEFAULT 0,
    total_synced_conversations  bigint NOT NULL DEFAULT 0,
    consecutive_failures        bigint NOT NULL DEFAULT 0,
    last_error                  text,
    last_sync_started_at        text,
    last_sync_completed_at      text,
    next_eligible_sync_at       text,
    throttled_until             text,
    last_outcome                text,
    deferred_count              bigint NOT NULL DEFAULT 0,
    last_outcome_at             text,
    last_reason                 text,
    last_timeout_secs           bigint,
    last_error_detail           text,
    last_success_at             text,
    last_account_key            text,
    org_id                      text NOT NULL,
    owner_user_id               text NOT NULL,
    CONSTRAINT chat_backfill_cursors_pkey
        PRIMARY KEY (org_id, owner_user_id, provider, profile_name),
    CONSTRAINT chat_backfill_cursors_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT chat_backfill_cursors_owner_user_id_check CHECK (owner_user_id <> '')
);

CREATE TABLE chat_sync_conversations (
    provider                   text NOT NULL,
    account_key                text NOT NULL,
    provider_conversation_id   text NOT NULL,
    remote_created_at          text,
    remote_updated_at          text,
    remote_archived            bigint NOT NULL DEFAULT 0,
    encrypted_envelope_blob    bytea,
    first_listed_at            text,
    last_listed_at             text,
    body_state                 text NOT NULL,
    fetched_remote_updated_at  text,
    fetched_at                 text,
    fetched_turn_count         bigint,
    session_id                 text,
    attempts                   bigint NOT NULL DEFAULT 0,
    last_error_status          bigint,
    last_error_kind            text,
    next_attempt_at            text,
    gone_at                    text,
    org_id                     text NOT NULL,
    owner_user_id              text NOT NULL,
    CONSTRAINT chat_sync_conversations_pkey
        PRIMARY KEY (org_id, owner_user_id, provider, account_key, provider_conversation_id),
    CONSTRAINT chat_sync_conversations_session_id_key
        UNIQUE (org_id, owner_user_id, session_id),
    CONSTRAINT chat_sync_conversations_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT chat_sync_conversations_owner_user_id_check CHECK (owner_user_id <> '')
);

CREATE INDEX idx_chat_sync_queue
    ON chat_sync_conversations USING btree
    (org_id, owner_user_id, provider, account_key, body_state, remote_updated_at DESC);

CREATE TABLE chat_sync_listings (
    provider                   text NOT NULL,
    account_key                text NOT NULL,
    provider_conversation_id   text NOT NULL,
    profile_name               text NOT NULL,
    account_context            text NOT NULL,
    context_rank               bigint NOT NULL,
    last_listed_at             text NOT NULL,
    org_id                     text NOT NULL,
    owner_user_id              text NOT NULL,
    CONSTRAINT chat_sync_listings_pkey PRIMARY KEY
        (org_id, owner_user_id, provider, account_key, provider_conversation_id,
         profile_name, account_context),
    CONSTRAINT chat_sync_listings_conversation_fkey
        FOREIGN KEY (org_id, owner_user_id, provider, account_key, provider_conversation_id)
        REFERENCES chat_sync_conversations
            (org_id, owner_user_id, provider, account_key, provider_conversation_id)
        ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT chat_sync_listings_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT chat_sync_listings_owner_user_id_check CHECK (owner_user_id <> '')
);

CREATE TABLE chat_sync_accounts (
    provider                    text NOT NULL,
    account_key                 text NOT NULL,
    account_context             text NOT NULL,
    watermark                   text,
    archived_watermark          text,
    last_listing_started_at     text,
    last_listing_completed_at   text,
    last_complete_listing_count bigint,
    listing_trusted             bigint NOT NULL DEFAULT 1,
    org_id                      text NOT NULL,
    owner_user_id               text NOT NULL,
    CONSTRAINT chat_sync_accounts_pkey
        PRIMARY KEY (org_id, owner_user_id, provider, account_key, account_context),
    CONSTRAINT chat_sync_accounts_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT chat_sync_accounts_owner_user_id_check CHECK (owner_user_id <> '')
);

CREATE TABLE chat_sync_account_throttle (
    provider                    text NOT NULL,
    account_key                 text NOT NULL,
    throttled_until             text,
    last_outcome                text,
    deferred_count              bigint NOT NULL DEFAULT 0,
    updated_at                  text NOT NULL,
    org_id                      text NOT NULL,
    owner_user_id               text NOT NULL,
    CONSTRAINT chat_sync_account_throttle_pkey
        PRIMARY KEY (org_id, owner_user_id, provider, account_key),
    CONSTRAINT chat_sync_account_throttle_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT chat_sync_account_throttle_owner_user_id_check CHECK (owner_user_id <> '')
);

-- The account CHECK is SQLite's, with its `GLOB 'archived:[1-9]*'` written as
-- the equivalent anchored regular expression.
CREATE TABLE chat_accounts (
    provider             text NOT NULL,
    account_key          text NOT NULL,
    provider_account_id  text,
    email                text,
    email_reported_at    text,
    first_seen_at        text NOT NULL,
    archived_at          text,
    org_id               text NOT NULL,
    owner_user_id        text NOT NULL,
    CONSTRAINT chat_accounts_pkey PRIMARY KEY (org_id, owner_user_id, provider, account_key),
    CONSTRAINT chat_accounts_key_check CHECK (
        (archived_at IS NULL AND provider_account_id IS NOT NULL
            AND account_key = 'id:' || provider_account_id)
        OR (archived_at IS NOT NULL AND provider_account_id IS NULL
            AND account_key ~ '^archived:[1-9]')),
    CONSTRAINT chat_accounts_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT chat_accounts_owner_user_id_check CHECK (owner_user_id <> '')
);

CREATE TABLE chat_session_aliases (
    old_session_id  text NOT NULL,
    session_id      text NOT NULL,
    merged_at       text NOT NULL,
    org_id          text NOT NULL,
    owner_user_id   text NOT NULL,
    CONSTRAINT chat_session_aliases_pkey PRIMARY KEY (org_id, owner_user_id, old_session_id),
    CONSTRAINT chat_session_aliases_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT chat_session_aliases_owner_user_id_check CHECK (owner_user_id <> '')
);
