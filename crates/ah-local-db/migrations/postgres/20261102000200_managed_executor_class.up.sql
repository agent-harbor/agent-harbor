-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Executor-Enrollment.md §3.1.1 "The phased plan",
-- K2, owner decisions D4 and D6).
--
-- Hosted posture (Hosted-Tenant-Isolation.md, `issued_svids`, class G): the
-- grants are table-level and unchanged. The request login inserts the new
-- columns with the row (SELECT, INSERT) and may still update only
-- `revoked_at`; the gateway login reads them.

ALTER TABLE issued_svids
    ADD COLUMN executor_class text NOT NULL DEFAULT 'standard',
    ADD COLUMN managed_os text,
    ADD COLUMN single_principal bigint NOT NULL DEFAULT 0,
    ADD CONSTRAINT issued_svids_executor_class_check
        CHECK (executor_class IN ('standard', 'managed')
               AND (executor_class = 'standard' OR scope = 'executor')),
    ADD CONSTRAINT issued_svids_managed_os_check
        CHECK ((managed_os IS NULL OR managed_os IN ('linux', 'windows', 'macos'))
               AND ((executor_class = 'managed') = (managed_os IS NOT NULL))),
    ADD CONSTRAINT issued_svids_single_principal_check
        CHECK (single_principal IN (0, 1)
               AND (single_principal = 0
                    OR (executor_class = 'managed' AND owner_user_id IS NOT NULL)));
