-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261113000200_approval_requests. Approval rows are deleted first:
-- without their `kind` they would read as login requests.

DROP INDEX IF EXISTS idx_login_requests_kind;
DELETE FROM login_requests WHERE kind <> 'login';
ALTER TABLE login_requests DROP COLUMN approval;
ALTER TABLE login_requests DROP COLUMN kind;
