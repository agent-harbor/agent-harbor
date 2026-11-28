-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261127000100_vcs_activity_authors. The authors and features the
-- CLI stored are forgotten, and the commit cache loses its signing-key
-- feature.

DROP INDEX IF EXISTS idx_vcs_author_features_author;

DROP TABLE IF EXISTS vcs_author_features;

DROP TABLE IF EXISTS vcs_authors;

ALTER TABLE vcs_activity_commits DROP COLUMN IF EXISTS signing_key;

ALTER TABLE vcs_activity_commits DROP COLUMN IF EXISTS signing_key_kind;
