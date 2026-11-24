-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261121000300_hub_user_login_links.

DROP TABLE IF EXISTS hub_executor_devices;
DROP INDEX IF EXISTS idx_llm_proxy_tokens_org_login;
ALTER TABLE llm_proxy_tokens DROP COLUMN login_id;
