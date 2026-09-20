-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- M31 (Tenant Self-Service Portal): durable storage for tenant-submitted
-- support tickets. See specs/Public/Multi-Tenant-Access-Point.plan.org
-- (M31 → Deliverables → "Add support ticket submission interface").
--
-- `POST /portal/support/tickets` is the only writer and it is authenticated as
-- a tenant, so `org_id` is always taken from the authenticated identity and
-- never from the request body. Without this table the endpoint would have to
-- fabricate a ticket number and drop the ticket on the floor, which is exactly
-- the kind of "looks implemented" stub the milestone is meant to avoid.
--
-- Columns:
--   * `ticket_number` is the human-readable handle shown to the tenant
--     ("AH-20260728-3F9A2C71"). It is deliberately random, NOT derived from
--     `org_id` or a global sequence: a guessable/sequential number would let one
--     tenant infer another tenant's existence or ticket volume. UNIQUE so a
--     collision surfaces as an insert error rather than a silent merge.
--   * `priority` / `category` mirror the portal client's string unions
--     (low|medium|high|urgent, general|billing|technical|security|
--     feature_request|other) and are validated in Rust before insert.
--   * `contact_email` is optional; NULL ⇒ "use the account's own address".
--   * `status` tracks the ticket workflow; the portal only ever creates 'open'
--     tickets, support tooling owns the transitions.

PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS support_tickets (
    id            TEXT PRIMARY KEY,                                   -- UUID
    -- Owning org. Org is the isolation boundary for every portal query.
    org_id        TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    -- Human-readable, non-guessable handle returned to the tenant.
    ticket_number TEXT NOT NULL UNIQUE,
    subject       TEXT NOT NULL,
    description   TEXT NOT NULL,
    priority      TEXT NOT NULL,
    category      TEXT NOT NULL,
    -- NULL ⇒ fall back to the account's own contact address.
    contact_email TEXT,
    status        TEXT NOT NULL DEFAULT 'open',
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Ticket history for one org, newest first: the only read pattern the portal
-- has, and the shape any future `GET /portal/support/tickets` will need.
CREATE INDEX IF NOT EXISTS idx_support_tickets_org_created
    ON support_tickets(org_id, created_at DESC);
