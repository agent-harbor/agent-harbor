-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the remote proxy's usage bindings, LRC-AREQ1, "A binding
-- outlasts a hub restart"). Times are `bigint`, the type the SQLite INTEGER
-- values decode to through the `Any` driver.
--
-- Hosted posture: like the other remote LLM proxy tables, whose routes the
-- open server alone mounts, no hosted serving path reads or writes it;
-- `ah-migrate` converges it to the forced tenant floor with no serving
-- authority (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE llm_proxy_usage_bindings (
    org_id             text NOT NULL,
    ah_session_id      text NOT NULL,
    user_id            text,
    device_id          text NOT NULL,
    capture_session_id text NOT NULL,
    last_item_at_ms    bigint NOT NULL,
    CONSTRAINT llm_proxy_usage_bindings_pkey PRIMARY KEY (org_id, ah_session_id),
    CONSTRAINT llm_proxy_usage_bindings_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT llm_proxy_usage_bindings_ah_session_id_check
        CHECK (length(ah_session_id) BETWEEN 1 AND 256),
    CONSTRAINT llm_proxy_usage_bindings_device_id_check
        CHECK (length(device_id) BETWEEN 1 AND 256),
    CONSTRAINT llm_proxy_usage_bindings_capture_session_id_check
        CHECK (length(capture_session_id) BETWEEN 1 AND 256)
);

CREATE INDEX llm_proxy_usage_bindings_last_item
    ON llm_proxy_usage_bindings (last_item_at_ms);
