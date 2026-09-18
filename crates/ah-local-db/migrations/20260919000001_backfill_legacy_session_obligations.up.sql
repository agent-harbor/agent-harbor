-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Legacy-session backfill for the supervision ledger, relocated out of the
-- back-dated 20260903000001_add_session_supervision_ledger.
--
-- WHY this lives here instead of with the CREATE TABLEs it populates:
-- 20260903000001 sorts BEFORE
-- 20260914000001_rename_session_agentharborfs_branch even though it reached the
-- tree four days later, so it could be applied either before or after the
-- branch-column rename depending on when an installation last upgraded. A
-- statement that names the branch column can therefore only be correct from a
-- version that sorts strictly after the rename. From 20260919000001 the column
-- is unambiguously `agentharborfs_branch_id` on every database that reaches
-- this point, because SQLx has necessarily applied 20260914000001 first.
--
-- Re-running is safe: `ON CONFLICT (session_id) DO NOTHING` leaves both the
-- rows that the original in-file backfill wrote on databases that applied
-- 20260903000001 before the rename, and any obligation the running daemon has
-- admitted since, exactly as they are.
--
-- Existing projections lack the immutable capsule, capability revision, and
-- stable process identity required for safe recovery. Keep terminal rows
-- terminal for compatibility, but fail closed for every other legacy row.
INSERT INTO session_obligations (
    obligation_id, org_id, session_id, task_id, branch_id, launch_surface_id,
    management_mode, desired_progress, observed_execution,
    terminal_evidence_kind, terminal_evidence_json, legacy_status,
    profile_generation, execution_epoch, start_phase, admitted_at, updated_at
)
SELECT
    'legacy:' || id, CAST(org_id AS TEXT), id, task_id, agentharborfs_branch_id,
    'legacy_session_projection',
    CASE WHEN status IN ('completed', 'failed', 'cancelled', 'stopped')
         THEN 'legacy_terminal' ELSE 'legacy_unmanaged' END,
    CASE WHEN status IN ('completed', 'failed', 'cancelled', 'stopped')
         THEN 'terminal' ELSE 'suspended' END,
    'absent',
    CASE WHEN status IN ('completed', 'failed', 'cancelled', 'stopped')
         THEN 'legacy_status' ELSE NULL END,
    CASE WHEN status IN ('completed', 'failed', 'cancelled', 'stopped')
         THEN '{"kind":"legacy_status"}' ELSE NULL END,
    status, 0, 0, 'planned', started_at, COALESCE(ended_at, started_at)
FROM sessions
WHERE TRUE
ON CONFLICT (session_id) DO NOTHING;
