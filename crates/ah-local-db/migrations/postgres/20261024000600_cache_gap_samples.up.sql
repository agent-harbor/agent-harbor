-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Inbox-Prioritization.md § "Sources, in order of
-- precedence", item 4 "Learned"). `request_at_ms`, `gap_secs` and `hit` are
-- `bigint`, the type the SQLite INTEGER values decode to through the `Any`
-- driver.
--
-- Hosted posture: no hosted serving path reads or writes this table; the
-- cache-warmth estimate persists samples in the local daemon and on the open
-- server only. `ah-migrate` converges it to the forced tenant floor with no
-- serving authority (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE cache_gap_samples (
    org_id        text NOT NULL,
    session_id    text NOT NULL,
    request_at_ms bigint NOT NULL,
    surface       text NOT NULL,
    model         text NOT NULL,
    gap_secs      bigint NOT NULL,
    hit           bigint NOT NULL,
    CONSTRAINT cache_gap_samples_pkey PRIMARY KEY (org_id, session_id, request_at_ms),
    CONSTRAINT cache_gap_samples_surface_check CHECK (length(surface) >= 1),
    CONSTRAINT cache_gap_samples_model_check CHECK (length(model) >= 1),
    CONSTRAINT cache_gap_samples_gap_secs_check CHECK (gap_secs >= 0),
    CONSTRAINT cache_gap_samples_hit_check CHECK (hit IN (0, 1))
);

CREATE INDEX idx_cache_gap_samples_org_request_at
    ON cache_gap_samples USING btree (org_id, request_at_ms);
