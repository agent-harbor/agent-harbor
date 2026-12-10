-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the remote proxy's usage records, kept when
-- `llm-proxy.persist-usage` is on, LRC-AREQ7). Times and numbers are
-- `bigint`, the type the SQLite INTEGER values decode to through the `Any`
-- driver.
--
-- Hosted posture: like the other remote LLM proxy tables, whose routes the
-- open server alone mounts, no hosted serving path reads or writes it;
-- `ah-migrate` converges it to the forced tenant floor with no serving
-- authority (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE llm_proxy_usage_records (
    org_id             text NOT NULL,
    ah_session_id      text NOT NULL,
    request_id         text NOT NULL,
    seq                bigint,
    capture_session_id text NOT NULL,
    user_id            text,
    device_id          text NOT NULL,
    record_json        text NOT NULL,
    written_at_ms      bigint NOT NULL,
    CONSTRAINT llm_proxy_usage_records_pkey PRIMARY KEY (org_id, ah_session_id, request_id),
    CONSTRAINT llm_proxy_usage_records_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT llm_proxy_usage_records_ah_session_id_check
        CHECK (length(ah_session_id) BETWEEN 1 AND 256),
    CONSTRAINT llm_proxy_usage_records_request_id_check
        CHECK (length(request_id) BETWEEN 1 AND 256),
    CONSTRAINT llm_proxy_usage_records_seq_check CHECK (seq IS NULL OR seq >= 1),
    CONSTRAINT llm_proxy_usage_records_capture_session_id_check
        CHECK (length(capture_session_id) BETWEEN 1 AND 256),
    CONSTRAINT llm_proxy_usage_records_device_id_check
        CHECK (length(device_id) BETWEEN 1 AND 256)
);

CREATE INDEX llm_proxy_usage_records_session_order
    ON llm_proxy_usage_records (org_id, ah_session_id, capture_session_id, seq);

CREATE INDEX llm_proxy_usage_records_written
    ON llm_proxy_usage_records (written_at_ms);
