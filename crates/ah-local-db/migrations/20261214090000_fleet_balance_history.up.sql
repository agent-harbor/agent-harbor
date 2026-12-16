-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The fleet balance history (specs/Fleet-Balance/Balance-Model.md, Balance
-- history; FBAL-M4 of milestones/2026-11-18-Fleet-Balance-Feed.milestones.org).
--
-- * `fleet_balance_samples`: one sample of one pool, kept raw for 7 days.
--   `document` is the sample as `GET /api/v1/fleet/balance/history` serves it
--   (specs/Schemas/fleet-balance-history.v1.schema.json, `$defs/sample`).
-- * `fleet_balance_rollups`: one hour of one pool's samples, after 7 days,
--   kept for `fleet.balance.retention` (400 days); `samples` is how many raw
--   samples the hour rolled up.
-- * `fleet_balance_waste`: one waste event (`$defs/waste`). `dedupe_key`
--   makes a re-detected event a no-op: for `quota_expired` the account, the
--   window kind and the window's reset; for the hour kinds the pool and the
--   hour.
--
-- Times are RFC 3339 UTC text with microseconds, as the store writes them,
-- so they sort as text.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): three new tables. A build before this migration does not know them.

CREATE TABLE fleet_balance_samples (
    org_id   TEXT NOT NULL CHECK (length(org_id) > 0),
    pool     TEXT NOT NULL CHECK (length(pool) > 0),
    at       TEXT NOT NULL CHECK (length(at) > 0),
    document TEXT NOT NULL,
    PRIMARY KEY (org_id, pool, at)
);

CREATE TABLE fleet_balance_rollups (
    org_id   TEXT NOT NULL CHECK (length(org_id) > 0),
    pool     TEXT NOT NULL CHECK (length(pool) > 0),
    hour     TEXT NOT NULL CHECK (length(hour) > 0),
    samples  INTEGER NOT NULL CHECK (samples > 0),
    document TEXT NOT NULL,
    PRIMARY KEY (org_id, pool, hour)
);

CREATE TABLE fleet_balance_waste (
    org_id     TEXT NOT NULL CHECK (length(org_id) > 0),
    kind       TEXT NOT NULL CHECK (length(kind) > 0),
    dedupe_key TEXT NOT NULL CHECK (length(dedupe_key) > 0),
    at         TEXT NOT NULL CHECK (length(at) > 0),
    subject    TEXT NOT NULL CHECK (length(subject) > 0),
    amount     REAL NOT NULL CHECK (amount >= 0),
    tag        TEXT,
    PRIMARY KEY (org_id, kind, dedupe_key)
);

CREATE INDEX fleet_balance_waste_org_at ON fleet_balance_waste (org_id, at);
