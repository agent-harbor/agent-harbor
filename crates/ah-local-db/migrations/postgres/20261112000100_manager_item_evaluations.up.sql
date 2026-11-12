-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Manager-Agent.md § The evaluation scheduler, "Across a
-- restart"). Integers are `bigint`, the type the SQLite INTEGER values decode
-- to through the `Any` driver.
--
-- No foreign key to `sessions`: an item of a recording-only session has no
-- store row.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the evaluation scheduler runs
-- only where a Manager is installed, which no real-hosted server does yet, so
-- no hosted serving path reads or writes this table; `ah-migrate` converges
-- it to the forced tenant floor on `org_id` with no serving principal holding
-- any authority on it.

CREATE TABLE manager_item_evaluations (
    item_id               text NOT NULL,
    org_id                text NOT NULL,
    session_id            text NOT NULL,
    held_total_ms         bigint DEFAULT 0 NOT NULL,
    held_since_ms         bigint,
    evaluated_position_ms bigint,
    evaluated_deadlines   text DEFAULT '[]' NOT NULL,
    delivered             bigint DEFAULT 0 NOT NULL,
    updated_at            text NOT NULL,
    CONSTRAINT manager_item_evaluations_pkey PRIMARY KEY (item_id),
    CONSTRAINT manager_item_evaluations_org_id_check CHECK (length(org_id) > 0)
);
