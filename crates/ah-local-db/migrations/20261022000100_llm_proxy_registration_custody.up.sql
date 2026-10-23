-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Custody of rotating logins by the remote LLM proxy
-- (specs/Remote-LLM-Proxy-Held-Login-Custody.md § Sync of held logins; specs/REST-Service/API.md
-- `PUT /api/v1/llm-proxy/registration`).
--
-- The proxy's registration gains the credential store it serves and the
-- rotating logins it holds there: `vault_device`, `vault_fingerprint` and
-- `held_accounts`. They are stored together as one JSON object in `custody`,
-- or NULL when the proxy reported none. Names, device ids, a public-key
-- fingerprint and states only; never a token or a token hash.
ALTER TABLE llm_proxy_registrations ADD COLUMN custody TEXT;
