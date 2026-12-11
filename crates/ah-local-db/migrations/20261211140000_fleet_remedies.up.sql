-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Fleet Balance remedies (specs/Fleet-Balance/Remedies.md; FBAL-M4 of
-- milestones/2026-11-18-Fleet-Balance-Feed.milestones.org).
--
-- * `fleet_remedies`: one row per remedy record of an organization. The record
--   itself (Remedies.md § The remedy record, the REST contract's
--   `ah_rest_api_contract::fleet_remedies::Remedy`) is `document`, its JSON;
--   the columns beside it are copies the store filters and orders by: `kind`,
--   `action`, `pool` and `status` for `GET /api/v1/fleet/remedies?status=&kind=`,
--   `offer_rank` for the offered remedies' rank order (§ Ranking; null when
--   not ranked), and `updated_at`, the optimistic-concurrency token of a
--   lifecycle step (`ah_local_db::FleetRemedies::replace`). A record is never
--   deleted: a terminal one is history, and offering the action again makes a
--   new record with a new id.
-- * `fleet_remedy_snoozes`: the snooze a dismissal starts (§ Delivery): the
--   same action is not offered for the same pool until `snoozed_until`. One
--   row per (pool, action); a later dismissal replaces it. `dismissed_by` is
--   the person or policy that dismissed it (§ Delivery: every state change
--   names the person or policy behind it).
-- * `fleet_remedy_rules`: the standing "Don't suggest this again" rules
--   (§ Delivery), one per (pool, action), removable.
--
-- Times are RFC 3339 UTC text, as the store writes them.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): three new tables. A build before this migration does not know them.

CREATE TABLE fleet_remedies (
    org_id     TEXT NOT NULL CHECK (length(org_id) > 0),
    id         TEXT NOT NULL CHECK (length(id) > 0),
    kind       TEXT NOT NULL CHECK (length(kind) > 0),
    action     TEXT NOT NULL CHECK (length(action) > 0),
    pool       TEXT NOT NULL CHECK (length(pool) > 0),
    status     TEXT NOT NULL CHECK (length(status) > 0),
    offer_rank INTEGER,
    document   TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, id)
);

CREATE INDEX fleet_remedies_org_status ON fleet_remedies (org_id, status, offer_rank);

CREATE TABLE fleet_remedy_snoozes (
    org_id        TEXT NOT NULL CHECK (length(org_id) > 0),
    pool          TEXT NOT NULL CHECK (length(pool) > 0),
    action        TEXT NOT NULL CHECK (length(action) > 0),
    snoozed_until TEXT NOT NULL,
    remedy_id     TEXT NOT NULL,
    dismissed_by  TEXT NOT NULL CHECK (length(dismissed_by) > 0),
    PRIMARY KEY (org_id, pool, action)
);

CREATE TABLE fleet_remedy_rules (
    org_id     TEXT NOT NULL CHECK (length(org_id) > 0),
    pool       TEXT NOT NULL CHECK (length(pool) > 0),
    action     TEXT NOT NULL CHECK (length(action) > 0),
    created_by TEXT NOT NULL CHECK (length(created_by) > 0),
    created_at TEXT NOT NULL,
    PRIMARY KEY (org_id, pool, action)
);
