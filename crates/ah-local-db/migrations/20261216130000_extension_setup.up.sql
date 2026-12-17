-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Extension setup plans and their operation records (specs/Extensions.md
-- § "`[setup]`: adapting an Extension after installation" and § "The setup
-- plan and its operations"; milestone VA-I4).
--
-- extension_setup_plans: one row per plan a setup session submitted, with its
-- typed operations (JSON), the hash its approval request is bound to, that
-- request's id and the plan's state (pending → approved → applied, or
-- rejected, failed, reverted, replaced).
--
-- extension_setup_records: one row per applied operation, in plan order: its
-- target, the before-value (absent when `before_present` is 0) and the
-- after-value it wrote, when it was applied and when it was reverted, or why
-- it was left (its target changed since). Reverting walks them in reverse.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new tables. A build before this migration runs no setup.

CREATE TABLE extension_setup_plans (
    plan_id             TEXT PRIMARY KEY NOT NULL,
    org_id              TEXT NOT NULL,
    extension           TEXT NOT NULL,
    operations          TEXT NOT NULL,
    plan_hash           TEXT NOT NULL,
    approval_request_id TEXT,
    state               TEXT NOT NULL
        CHECK (state IN ('pending', 'approved', 'rejected', 'applied', 'failed', 'reverted', 'replaced')),
    requested_by        TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX extension_setup_plans_org_extension ON extension_setup_plans (org_id, extension);

CREATE TABLE extension_setup_records (
    plan_id        TEXT NOT NULL REFERENCES extension_setup_plans (plan_id),
    org_id         TEXT NOT NULL,
    op_index       INTEGER NOT NULL,
    operation      TEXT NOT NULL,
    target         TEXT NOT NULL,
    before_present INTEGER NOT NULL CHECK (before_present IN (0, 1)),
    before_value   TEXT,
    after_value    TEXT NOT NULL,
    applied_at     TEXT NOT NULL,
    reverted_at    TEXT,
    left_reason    TEXT,
    PRIMARY KEY (plan_id, op_index)
);
