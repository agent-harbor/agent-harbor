-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Learned prompt-cache lifetimes (specs/Inbox-Prioritization.md § "Sources,
-- in order of precedence", item 4 "Learned"; milestone M2 of
-- milestones/2026-10-14-Inbox-Prioritization.milestones.org).
--
-- One row per observed (idle gap before a session-tied request, whether that
-- request read the cache) pair on a `learned` surface of the surface catalog
-- (crates/ah-llm-cost/data/cache-surfaces.toml). The REST server records them
-- as captured requests arrive and fits a surface's lifetime from every
-- session of the installation once 20 pairs of one surface and model exist
-- (`ah_llm_cost::fit_learned_lifetime`).
--
-- The key is the request that produced the sample (its session and start
-- time), so replaying a session's history records nothing twice. No prompt,
-- response or credential is stored: a surface id, a model id, two numbers.
CREATE TABLE cache_gap_samples (
    org_id         TEXT NOT NULL,
    session_id     TEXT NOT NULL,
    request_at_ms  INTEGER NOT NULL,
    surface        TEXT NOT NULL CHECK (length(surface) >= 1),
    model          TEXT NOT NULL CHECK (length(model) >= 1),
    gap_secs       INTEGER NOT NULL CHECK (gap_secs >= 0),
    hit            INTEGER NOT NULL CHECK (hit IN (0, 1)),
    PRIMARY KEY (org_id, session_id, request_at_ms)
);

CREATE INDEX idx_cache_gap_samples_org_request_at
    ON cache_gap_samples (org_id, request_at_ms);
