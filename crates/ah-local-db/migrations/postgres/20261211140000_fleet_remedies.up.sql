-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Fleet-Balance/Remedies.md; FBAL-M4).
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class R): every row of the
-- three tables belongs to one organization. `ah-migrate` converges each to the
-- forced tenant floor on `org_id` (`REQUEST_SIGNED_TENANT_TABLES`), and the
-- real-hosted boot checks the posture
-- (`REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`):
--
-- * `fleet_remedies`: SELECT, INSERT, UPDATE. The remedies routes and the
--   server's remedy lifecycle insert a record, read and list them, and
--   advance one (an UPDATE), each in the organization's signed tenant
--   transaction. Nothing deletes a record, so the request role gets no DELETE.
-- * `fleet_remedy_snoozes`: SELECT, INSERT, UPDATE. A dismissal writes or
--   replaces the snooze of its (pool, action); nothing deletes one (an expired
--   snooze is read as over).
-- * `fleet_remedy_rules`: SELECT, INSERT, DELETE. A dismissal with "Don't
--   suggest this again" records a rule; removing the rule deletes it.
--
-- No text key has a sequence.

CREATE TABLE fleet_remedies (
    org_id     text NOT NULL,
    id         text NOT NULL,
    kind       text NOT NULL,
    action     text NOT NULL,
    pool       text NOT NULL,
    status     text NOT NULL,
    offer_rank bigint,
    document   text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    CONSTRAINT fleet_remedies_pkey PRIMARY KEY (org_id, id),
    CONSTRAINT fleet_remedies_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT fleet_remedies_id_check CHECK (length(id) > 0),
    CONSTRAINT fleet_remedies_kind_check CHECK (length(kind) > 0),
    CONSTRAINT fleet_remedies_action_check CHECK (length(action) > 0),
    CONSTRAINT fleet_remedies_pool_check CHECK (length(pool) > 0),
    CONSTRAINT fleet_remedies_status_check CHECK (length(status) > 0)
);

CREATE INDEX fleet_remedies_org_status ON fleet_remedies (org_id, status, offer_rank);

CREATE TABLE fleet_remedy_snoozes (
    org_id        text NOT NULL,
    pool          text NOT NULL,
    action        text NOT NULL,
    snoozed_until text NOT NULL,
    remedy_id     text NOT NULL,
    dismissed_by  text NOT NULL,
    CONSTRAINT fleet_remedy_snoozes_pkey PRIMARY KEY (org_id, pool, action),
    CONSTRAINT fleet_remedy_snoozes_dismissed_by_check CHECK (length(dismissed_by) > 0),
    CONSTRAINT fleet_remedy_snoozes_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT fleet_remedy_snoozes_pool_check CHECK (length(pool) > 0),
    CONSTRAINT fleet_remedy_snoozes_action_check CHECK (length(action) > 0)
);

CREATE TABLE fleet_remedy_rules (
    org_id     text NOT NULL,
    pool       text NOT NULL,
    action     text NOT NULL,
    created_by text NOT NULL,
    created_at text NOT NULL,
    CONSTRAINT fleet_remedy_rules_pkey PRIMARY KEY (org_id, pool, action),
    CONSTRAINT fleet_remedy_rules_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT fleet_remedy_rules_pool_check CHECK (length(pool) > 0),
    CONSTRAINT fleet_remedy_rules_action_check CHECK (length(action) > 0),
    CONSTRAINT fleet_remedy_rules_created_by_check CHECK (length(created_by) > 0)
);
