-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback M27 API key storage. Destructive / development-only: dropping the
-- table discards every issued key's hash and lifecycle state. There is no
-- back-migration into `kv` because the plaintext keys cannot be reconstructed.

DROP INDEX IF EXISTS idx_api_keys_org_live;
DROP INDEX IF EXISTS idx_api_keys_prefix;
DROP INDEX IF EXISTS idx_api_keys_org_created;
DROP TABLE IF EXISTS api_keys;
