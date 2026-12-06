-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261127000200_vcs_activity_forge_import. The import forgets what
-- it asked and when, so its next run asks again; the features it stored stay
-- in vcs_author_features (source `forge`).

DROP TABLE IF EXISTS vcs_forge_lookups;
