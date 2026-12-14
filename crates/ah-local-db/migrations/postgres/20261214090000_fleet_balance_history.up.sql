-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Fleet-Balance/Balance-Model.md, Balance history; FBAL-M4).
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class R): every row belongs to
-- one organization. `ah-migrate` converges the three tables to the forced
-- tenant floor on `org_id` (`REQUEST_SIGNED_TENANT_TABLES`), and the
-- real-hosted boot checks the posture
-- (`REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`). The balance aggregator records
-- samples and waste, rolls samples up and prunes them, and the history route
-- reads them, each in the organization's signed tenant transaction:
--
-- * `fleet_balance_samples`: SELECT, INSERT, DELETE (rolled up, then removed).
-- * `fleet_balance_rollups`: SELECT, INSERT, UPDATE (an hour rolled up again
--   is replaced), DELETE (past the retention).
-- * `fleet_balance_waste`: SELECT, INSERT, DELETE (past the retention).
--
-- No text key has a sequence.

CREATE TABLE fleet_balance_samples (
    org_id   text NOT NULL,
    pool     text NOT NULL,
    at       text NOT NULL,
    document text NOT NULL,
    CONSTRAINT fleet_balance_samples_pkey PRIMARY KEY (org_id, pool, at),
    CONSTRAINT fleet_balance_samples_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT fleet_balance_samples_pool_check CHECK (length(pool) > 0),
    CONSTRAINT fleet_balance_samples_at_check CHECK (length(at) > 0)
);

CREATE TABLE fleet_balance_rollups (
    org_id   text NOT NULL,
    pool     text NOT NULL,
    hour     text NOT NULL,
    samples  bigint NOT NULL,
    document text NOT NULL,
    CONSTRAINT fleet_balance_rollups_pkey PRIMARY KEY (org_id, pool, hour),
    CONSTRAINT fleet_balance_rollups_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT fleet_balance_rollups_pool_check CHECK (length(pool) > 0),
    CONSTRAINT fleet_balance_rollups_hour_check CHECK (length(hour) > 0),
    CONSTRAINT fleet_balance_rollups_samples_check CHECK (samples > 0)
);

CREATE TABLE fleet_balance_waste (
    org_id     text NOT NULL,
    kind       text NOT NULL,
    dedupe_key text NOT NULL,
    at         text NOT NULL,
    subject    text NOT NULL,
    amount     double precision NOT NULL,
    tag        text,
    CONSTRAINT fleet_balance_waste_pkey PRIMARY KEY (org_id, kind, dedupe_key),
    CONSTRAINT fleet_balance_waste_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT fleet_balance_waste_kind_check CHECK (length(kind) > 0),
    CONSTRAINT fleet_balance_waste_dedupe_key_check CHECK (length(dedupe_key) > 0),
    CONSTRAINT fleet_balance_waste_at_check CHECK (length(at) > 0),
    CONSTRAINT fleet_balance_waste_subject_check CHECK (length(subject) > 0),
    CONSTRAINT fleet_balance_waste_amount_check CHECK (amount >= 0)
);

CREATE INDEX fleet_balance_waste_org_at ON fleet_balance_waste (org_id, at);
