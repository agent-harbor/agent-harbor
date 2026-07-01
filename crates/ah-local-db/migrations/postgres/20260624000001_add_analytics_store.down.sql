-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverses `20260624000001_add_analytics_store.up.sql`.

DROP INDEX IF EXISTS idx_analytics_samples_session;
DROP TABLE IF EXISTS analytics_samples;
DROP INDEX IF EXISTS idx_analytics_counters_session;
DROP TABLE IF EXISTS analytics_counters;
