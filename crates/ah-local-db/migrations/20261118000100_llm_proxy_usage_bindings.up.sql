-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The remote proxy's usage bindings (specs/LLM-Request-Capture.md LRC-AREQ1,
-- "A binding outlasts a hub restart"; specs/REST-Service/API.md
-- `POST /api/v1/llm-proxy/usage`; operator decision of 2026-11-18, "Persist
-- bindings in the DB").
--
-- One row per (org_id, ah_session_id): the owner a remote proxy's usage items
-- bound the session to, which decides who may read the session's usage stream
-- (a session the hub holds no row for is served to that owner alone). The hub
-- keeps the bindings in memory (`ah_rest_server::proxy_usage::ProxyUsageBus`)
-- and writes them here, so a restarted hub reloads them: the proxy announces a
-- capture session only once, and without the row an idle session stayed
-- unreadable until its agent's next request.
-- * `user_id`: the user who issued the device proxy token the capture session
--   runs on; NULL for a token issued without a user (the open server's
--   anonymous owner). `device_id`: that token's device.
-- * `capture_session_id`: the capture session of the proxy that posted the
--   latest item, which a context-breakdown ask names (LRC-AREQ4).
-- * `last_item_at_ms`: Unix milliseconds of the owner's last item, refreshed at
--   most every ten minutes. A binding lasts a day past it; the hub reloads only
--   rows within that day and deletes the others.
-- No column holds secret material, and no usage record is stored: the records
-- stay in memory, and the device's recording is their durable copy.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE llm_proxy_usage_bindings (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    ah_session_id TEXT NOT NULL CHECK (length(ah_session_id) BETWEEN 1 AND 256),
    user_id TEXT,
    device_id TEXT NOT NULL CHECK (length(device_id) BETWEEN 1 AND 256),
    capture_session_id TEXT NOT NULL CHECK (length(capture_session_id) BETWEEN 1 AND 256),
    last_item_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, ah_session_id)
);

-- The reload reads by time, and the start-up sweep deletes by it.
CREATE INDEX llm_proxy_usage_bindings_last_item
    ON llm_proxy_usage_bindings (last_item_at_ms);
