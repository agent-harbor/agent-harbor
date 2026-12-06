-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The remote proxy's usage records, kept when the hub's
-- `llm-proxy.persist-usage` is on (specs/LLM-Request-Capture.md LRC-AREQ7;
-- specs/REST-Service/API.md `POST /api/v1/llm-proxy/usage`, "Stored records";
-- operator decision of 2026-12-01: "persistence should be optional and
-- disabled by default").
--
-- One row per request (org_id, ah_session_id, request_id): the hub writes a
-- post's records with one batched INSERT ... ON CONFLICT DO NOTHING in one
-- transaction and answers only after it commits, so a hub restart, or a
-- session no recorder reads, loses no record it answered for. A record whose
-- row exists is a re-post: taken, not stored or forwarded again. With the
-- setting off, nothing is written here and the records stay in memory
-- (`ah_rest_server::proxy_usage::ProxyUsageBus`), as LRC-AREQ1 says.
-- * `seq`: the proxy's number of the record within its capture session
--   (LRC-AREQ1, "Record numbers"); NULL from a proxy that numbers none.
-- * `capture_session_id`: the capture session that served the request.
-- * `user_id`, `device_id`: the owner the item was bound to (the user and
--   device of its device token; `user_id` NULL for the open server's
--   anonymous owner), who alone may read a session the hub holds no row for.
-- * `record_json`: the record as the hub forwards it (the contract's JSON form
--   of `SessionLlmUsageEvent`, with its `seq` and `captureSessionId`).
-- * `written_at_ms`: Unix milliseconds of the commit; the retention sweep
--   deletes a row `llm-proxy.usage-retention-days` days after it.
-- No column holds secret material: a usage record carries token counts,
-- model, timing and the request id, never a prompt or a credential.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE llm_proxy_usage_records (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    ah_session_id TEXT NOT NULL CHECK (length(ah_session_id) BETWEEN 1 AND 256),
    request_id TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 256),
    seq INTEGER CHECK (seq IS NULL OR seq >= 1),
    capture_session_id TEXT NOT NULL CHECK (length(capture_session_id) BETWEEN 1 AND 256),
    user_id TEXT,
    device_id TEXT NOT NULL CHECK (length(device_id) BETWEEN 1 AND 256),
    record_json TEXT NOT NULL,
    written_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, ah_session_id, request_id)
);

-- A session's rows in the order a resuming reader receives them.
CREATE INDEX llm_proxy_usage_records_session_order
    ON llm_proxy_usage_records (org_id, ah_session_id, capture_session_id, seq);

-- The retention sweep deletes by write time.
CREATE INDEX llm_proxy_usage_records_written
    ON llm_proxy_usage_records (written_at_ms);
