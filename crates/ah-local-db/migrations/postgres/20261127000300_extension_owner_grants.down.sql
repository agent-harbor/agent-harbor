-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261127000300_extension_owner_grants. Every organization's owner
-- approvals and install records are forgotten; its installed Extensions'
-- parts are then ungranted until approved again.

DROP TABLE IF EXISTS extension_owner_grants;
