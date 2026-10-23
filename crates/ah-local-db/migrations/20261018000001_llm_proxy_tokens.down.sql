-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP TABLE IF EXISTS llm_proxy_registrations;
DROP TABLE IF EXISTS llm_proxy_revoked_devices;
DROP INDEX IF EXISTS idx_llm_proxy_tokens_org_kind;
DROP INDEX IF EXISTS idx_llm_proxy_tokens_org_device;
DROP TABLE IF EXISTS llm_proxy_tokens;
