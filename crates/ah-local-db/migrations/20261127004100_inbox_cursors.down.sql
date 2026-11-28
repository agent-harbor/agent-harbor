-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261127004100_inbox_cursors. Every walk through the inbox is
-- forgotten; the next Next starts at the top of the order.

DROP TABLE IF EXISTS inbox_cursors;
