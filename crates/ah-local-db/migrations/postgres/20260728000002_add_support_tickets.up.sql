-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- M31 support ticket storage (PostgreSQL twin). See the SQLite sibling in
-- `migrations/` for the full rationale: `org_id` always comes from the
-- authenticated tenant, and `ticket_number` is random rather than sequential so
-- it cannot be used to infer another tenant's existence or ticket volume.
--
-- Type mapping vs the SQLite source (matching the api_keys twin): `orgs.id` is
-- UUID, so the `org_id` FK is UUID; timestamps stay TEXT (ISO-8601) because the
-- handlers format them in Rust and compare them as strings.

CREATE TABLE IF NOT EXISTS support_tickets (
    id            TEXT PRIMARY KEY,
    org_id        UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    ticket_number TEXT NOT NULL UNIQUE,
    subject       TEXT NOT NULL,
    description   TEXT NOT NULL,
    priority      TEXT NOT NULL,
    category      TEXT NOT NULL,
    contact_email TEXT,
    status        TEXT NOT NULL DEFAULT 'open',
    created_at    TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    updated_at    TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_support_tickets_org_created
    ON support_tickets(org_id, created_at DESC);
