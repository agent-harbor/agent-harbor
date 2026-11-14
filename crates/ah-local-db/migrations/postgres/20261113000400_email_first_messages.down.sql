-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261113000400_email_first_messages.

DROP TABLE IF EXISTS email_suppressions;
DROP TABLE IF EXISTS email_outbound_messages;
