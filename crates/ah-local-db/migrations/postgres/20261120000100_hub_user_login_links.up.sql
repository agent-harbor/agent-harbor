-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Hub-User-Login.md HUL-AREQ4, decision Q2).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): `llm_proxy_tokens` is not
-- served on the hosted backend, and only a single-user OSS hub records
-- `hub_executor_devices`, so no hosted serving path reads or writes either;
-- `ah-migrate` converges the new table to the forced tenant floor on
-- `org_id` with no serving principal holding any authority on it.
ALTER TABLE llm_proxy_tokens ADD COLUMN login_id text;

CREATE INDEX idx_llm_proxy_tokens_org_login
    ON llm_proxy_tokens USING btree (org_id, login_id);

CREATE TABLE hub_executor_devices (
    org_id      text NOT NULL,
    executor_id text NOT NULL,
    key_name    text NOT NULL,
    recorded_at bigint NOT NULL,
    CONSTRAINT hub_executor_devices_pkey PRIMARY KEY (org_id, executor_id, key_name),
    CONSTRAINT hub_executor_devices_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT hub_executor_devices_executor_id_check CHECK (length(executor_id) > 0),
    CONSTRAINT hub_executor_devices_key_name_check CHECK (length(key_name) > 0)
);
