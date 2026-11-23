-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261121000100_repository_fetcher_interests_keeps. Consumers'
-- interests and retained commits are forgotten; the refs the mirrors pin
-- them under stay until the consumers keep them again or the mirrors are
-- retired.

DROP INDEX IF EXISTS idx_repository_fetcher_keeps_commit;

DROP TABLE IF EXISTS repository_fetcher_keeps;

DROP INDEX IF EXISTS idx_repository_fetcher_interests_expiry;

DROP TABLE IF EXISTS repository_fetcher_interests;
