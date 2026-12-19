-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Extension setup plans and their operation records).
-- Integers are `bigint`, the type the SQLite INTEGER values decode to through
-- the `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class U): an Extension's setup
-- runs on a single-operator hub; a multi-tenant server answers 404 on every
-- setup route, so no hosted serving path reads or writes these tables;
-- `ah-migrate` converges them to the forced tenant floor on `org_id` (the
-- records through their plan) with no serving principal holding any
-- authority on them.

CREATE TABLE extension_setup_plans (
    plan_id             text NOT NULL,
    org_id              text NOT NULL,
    extension           text NOT NULL,
    operations          text NOT NULL,
    plan_hash           text NOT NULL,
    approval_request_id text,
    state               text NOT NULL,
    requested_by        text NOT NULL,
    created_at          text NOT NULL,
    updated_at          text NOT NULL,
    CONSTRAINT extension_setup_plans_pkey PRIMARY KEY (plan_id),
    CONSTRAINT extension_setup_plans_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT extension_setup_plans_state_check
        CHECK (state IN ('pending', 'approved', 'rejected', 'applied', 'failed', 'reverted', 'replaced'))
);

CREATE INDEX extension_setup_plans_org_extension ON extension_setup_plans (org_id, extension);

CREATE TABLE extension_setup_records (
    plan_id        text NOT NULL,
    org_id         text NOT NULL,
    op_index       bigint NOT NULL,
    operation      text NOT NULL,
    target         text NOT NULL,
    before_present bigint NOT NULL,
    before_value   text,
    after_value    text NOT NULL,
    applied_at     text NOT NULL,
    reverted_at    text,
    left_reason    text,
    CONSTRAINT extension_setup_records_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT extension_setup_records_pkey PRIMARY KEY (plan_id, op_index),
    CONSTRAINT extension_setup_records_plan_fkey FOREIGN KEY (plan_id) REFERENCES extension_setup_plans (plan_id),
    CONSTRAINT extension_setup_records_before_present_check CHECK (before_present IN (0, 1))
);
