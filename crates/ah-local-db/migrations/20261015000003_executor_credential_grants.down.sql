-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261015000003_executor_credential_grants. A command still in
-- flight then carries a reference nothing can redeem, so its run fails closed
-- rather than starting without its credentials.

DROP INDEX IF EXISTS idx_executor_credential_grants_expires;

DROP TABLE IF EXISTS executor_credential_grants;
