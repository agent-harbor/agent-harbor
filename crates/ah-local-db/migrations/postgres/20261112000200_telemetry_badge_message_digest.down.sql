-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261112000200_telemetry_badge_message_digest.

ALTER TABLE badge_attributed_commits DROP COLUMN message_digest_sha256;
