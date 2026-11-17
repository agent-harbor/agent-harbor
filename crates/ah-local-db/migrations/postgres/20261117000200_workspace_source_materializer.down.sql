-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261117000200_workspace_source_materializer.

ALTER TABLE workspaces DROP COLUMN source_materializer;
