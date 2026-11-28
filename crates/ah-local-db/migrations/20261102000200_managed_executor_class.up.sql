-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- "Managed" is a platform claim, not an executor's (specs/Executor-Enrollment.md
-- §3.1.1 "The phased plan", K2, owner decisions D4 and D6; Batch K2b).
--
-- The platform mints a managed-class claim into the enrollment token of a host
-- it provisions, and the issuance records it here. `executor_class` is
-- `standard` for every existing row (an operator, cloud-VM, BYO, self-enrolled
-- or per-session identity, all of which keep today's behaviour) and `managed`
-- for a platform-provisioned host, which also records the host's operating
-- system and whether the platform bound it to a single principal (its
-- `owner_user_id`). A managed identity is always executor-scoped.
ALTER TABLE issued_svids ADD COLUMN executor_class TEXT NOT NULL DEFAULT 'standard'
    CHECK (executor_class IN ('standard', 'managed')
           AND (executor_class = 'standard' OR scope = 'executor'));
ALTER TABLE issued_svids ADD COLUMN managed_os TEXT
    CHECK ((managed_os IS NULL OR managed_os IN ('linux', 'windows', 'macos'))
           AND ((executor_class = 'managed') = (managed_os IS NOT NULL)));
ALTER TABLE issued_svids ADD COLUMN single_principal INTEGER NOT NULL DEFAULT 0
    CHECK (single_principal IN (0, 1)
           AND (single_principal = 0
                OR (executor_class = 'managed' AND owner_user_id IS NOT NULL)));
