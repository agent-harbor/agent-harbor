-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- What ends a user login of an OSS single-user hub ends with it
-- (specs/Hub-User-Login.md HUL-AREQ4 and decision Q2).
--
-- `llm_proxy_tokens.login_id`: the user login whose access token issued a
-- device proxy token (`ahpx_`). Revoking that login revokes the tokens it
-- issued (decision Q2). NULL for a token issued with any other credential
-- (the owner key, a per-user key, a hosted session) and for every token
-- issued before this column: those are revoked as before, by token or by
-- device.
--
-- `hub_executor_devices`: which device key enrolled which executor. A host
-- enrols with its device credential (HUL-AREQ1), and the hub records here the
-- key name that self-enrolled the executor `executor_id`. Revoking the
-- executor revokes the user logins granted to that device key (HUL-AREQ4).
-- Times are Unix seconds.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column and one new table. A build before this
-- migration issues tokens without the column and records no enrolment.
ALTER TABLE llm_proxy_tokens ADD COLUMN login_id TEXT;

CREATE INDEX idx_llm_proxy_tokens_org_login ON llm_proxy_tokens (org_id, login_id);

CREATE TABLE hub_executor_devices (
    org_id      TEXT NOT NULL,
    executor_id TEXT NOT NULL CHECK (length(executor_id) > 0),
    key_name    TEXT NOT NULL CHECK (length(key_name) > 0),
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (org_id, executor_id, key_name)
);
