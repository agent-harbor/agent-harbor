-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260928000001_executor_gateways_control_plane: restores the two
-- nullable genesis columns and the tenant index. The dropped values are not
-- recoverable: a reverted binary's gateways stamp `org_id` again the next
-- time they claim a connection, and placement sees no executor until then.
--
-- The row-level security policies and the presence resolver that
-- `ah-migrate` converges on this relation reference neither column, so the
-- statements succeed on a converged database. They restore only the shape:
-- a binary from before this migration also needs its own grants (its
-- placement read the relation directly as the request role), which only its
-- own migrator converges.

ALTER TABLE executor_gateways ADD COLUMN org_id text;

ALTER TABLE executor_gateways ADD COLUMN team_id text;

CREATE INDEX idx_executor_gateways_tenant ON executor_gateways USING btree (org_id, executor_id);
