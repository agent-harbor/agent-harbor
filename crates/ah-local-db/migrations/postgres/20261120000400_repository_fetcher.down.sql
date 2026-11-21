-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261120000400_repository_fetcher. The fetcher's model is lost; its
-- next rounds rebuild it from the remotes (the mirrors on disk are kept and
-- reused).

DROP INDEX IF EXISTS idx_repository_checkout_remotes_remote;

DROP TABLE IF EXISTS repository_checkout_remotes;

DROP TABLE IF EXISTS repository_remote_branches;

DROP INDEX IF EXISTS idx_repository_remotes_due;

DROP INDEX IF EXISTS idx_repository_remotes_canonical;

DROP TABLE IF EXISTS repository_remotes;
