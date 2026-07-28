-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback M31 support ticket storage (PostgreSQL twin). Destructive /
-- development-only: dropping the table discards every submitted ticket.

DROP INDEX IF EXISTS idx_support_tickets_org_created;
DROP TABLE IF EXISTS support_tickets;
