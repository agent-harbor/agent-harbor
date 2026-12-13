-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The voice endpoint registry (specs/Voice-Apps.md § "Pairing and signed
-- requests"; milestone VA-I1): one row per paired endpoint, holding the
-- Ed25519 public key the hub pinned when the user confirmed the pairing on a
-- trusted device, with the endpoint's device name, surface (JSON), room and
-- the times it was paired and last seen.
--
-- Unpairing deletes the row: the pinned key is gone at once and the
-- endpoint's next signed request is refused. A key is pinned at most once
-- (UNIQUE), so a paired key cannot start a second pairing.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new table. A build before this migration pairs nothing.

CREATE TABLE voice_endpoints (
    endpoint_id  TEXT PRIMARY KEY NOT NULL,
    org_id       TEXT NOT NULL,
    device_name  TEXT NOT NULL,
    public_key   TEXT NOT NULL UNIQUE,
    surface      TEXT NOT NULL,
    room         TEXT NOT NULL,
    paired_at    TEXT NOT NULL,
    last_seen_at TEXT
);

CREATE INDEX voice_endpoints_org_id ON voice_endpoints (org_id);
