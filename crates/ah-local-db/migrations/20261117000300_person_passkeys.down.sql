-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261117000300_person_passkeys.

DROP INDEX IF EXISTS idx_person_passkeys_person;
DROP TABLE IF EXISTS person_passkeys;
