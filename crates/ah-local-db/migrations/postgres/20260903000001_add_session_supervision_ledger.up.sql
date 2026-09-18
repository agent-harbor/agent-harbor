-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- PostgreSQL counterpart of the Agent Session Supervision M1 ledger.

CREATE TABLE IF NOT EXISTS session_obligations (
    obligation_id TEXT NOT NULL PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL UNIQUE,
    task_id TEXT,
    branch_id TEXT,
    owner_id TEXT,
    launch_surface_id TEXT NOT NULL,
    management_mode TEXT NOT NULL DEFAULT 'managed'
        CHECK (management_mode IN ('managed', 'legacy_unmanaged', 'legacy_terminal')),
    desired_progress TEXT NOT NULL
        CHECK (desired_progress IN ('progressing', 'awaiting_input', 'suspended', 'terminal')),
    observed_execution TEXT NOT NULL
        CHECK (observed_execution IN ('absent', 'salvaging', 'live', 'fencing', 'recovering', 'blocked')),
    terminal_evidence_kind TEXT,
    terminal_evidence_json TEXT,
    legacy_status TEXT,
    profile_generation BIGINT NOT NULL DEFAULT 0 CHECK (profile_generation >= 0),
    execution_epoch BIGINT NOT NULL DEFAULT 0 CHECK (execution_epoch >= 0),
    agent_software TEXT,
    integration_kind TEXT,
    agent_version_constraint TEXT,
    capability_revision TEXT,
    native_session_id TEXT,
    acp_session_id TEXT,
    remote_thread_id TEXT,
    conversation_id TEXT,
    provider_job_id TEXT,
    launch_capsule_revision TEXT,
    launch_capsule_json TEXT,
    activation_payload_identity TEXT,
    payload_release_authority TEXT,
    payload_pin_state TEXT NOT NULL DEFAULT 'unpinned'
        CHECK (payload_pin_state IN ('unpinned', 'pinned', 'not_required', 'released')),
    start_effect_root_id TEXT,
    start_phase TEXT NOT NULL DEFAULT 'planned'
        CHECK (start_phase IN ('planned', 'allocating', 'allocated', 'launching', 'live')),
    allocation_fence_nonce TEXT,
    allocation_fence_epoch BIGINT CHECK (allocation_fence_epoch >= 0),
    allocation_fence_consumed_at TEXT,
    allocation_fence_resolved_at TEXT,
    allocation_fence_resolution TEXT,
    launch_fence_nonce TEXT,
    launch_fence_epoch BIGINT CHECK (launch_fence_epoch >= 0),
    launch_fence_consumed_at TEXT,
    launch_fence_delegated_at TEXT,
    launch_fence_resolved_at TEXT,
    launch_fence_resolution TEXT,
    execution_id TEXT,
    runner_manifest_id TEXT,
    native_execution_id TEXT,
    process_id BIGINT,
    process_birth_identity TEXT,
    unix_process_group_id BIGINT,
    unix_cgroup_id TEXT,
    vm_id TEXT,
    container_id TEXT,
    windows_creation_time TEXT,
    windows_job_object_id TEXT,
    executor_id TEXT,
    daemon_boot_id TEXT,
    host_boot_id TEXT,
    execution_started_at TEXT,
    latest_heartbeat_at TEXT,
    claim_owner_id TEXT,
    claim_epoch BIGINT NOT NULL DEFAULT 0 CHECK (claim_epoch >= 0),
    claim_lease_deadline TEXT,
    recovery_cause TEXT,
    recovery_attempt BIGINT NOT NULL DEFAULT 0 CHECK (recovery_attempt >= 0),
    recovery_backoff_exponent BIGINT NOT NULL DEFAULT 0 CHECK (recovery_backoff_exponent >= 0),
    next_recovery_at TEXT,
    recovery_instruction_id TEXT,
    recovery_request_disposition TEXT,
    recovery_provider_response_id TEXT,
    blocked_recovery_kind TEXT,
    blocked_public_reason TEXT,
    blocked_retryable BOOLEAN,
    blocked_attempts_exhausted BOOLEAN,
    prerequisite_digest TEXT,
    prerequisite_ready_generation BIGINT,
    admitted_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_event_id TEXT,
    revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    CHECK ((desired_progress = 'terminal') = (terminal_evidence_kind IS NOT NULL)),
    CHECK (management_mode <> 'managed' OR launch_capsule_json IS NOT NULL),
    CHECK (management_mode <> 'managed' OR launch_capsule_revision IS NOT NULL),
    CHECK (management_mode <> 'managed' OR payload_release_authority IS NOT NULL),
    CHECK (management_mode = 'managed' OR payload_pin_state = 'unpinned'),
    CHECK (management_mode <> 'managed' OR start_effect_root_id IS NOT NULL),
    CHECK ((allocation_fence_nonce IS NULL) = (allocation_fence_epoch IS NULL)),
    CHECK (allocation_fence_consumed_at IS NULL OR allocation_fence_nonce IS NOT NULL),
    CHECK ((allocation_fence_resolved_at IS NULL) = (allocation_fence_resolution IS NULL)),
    CHECK ((launch_fence_nonce IS NULL) = (launch_fence_epoch IS NULL)),
    CHECK (launch_fence_consumed_at IS NULL OR launch_fence_nonce IS NOT NULL),
    CHECK (launch_fence_delegated_at IS NULL OR launch_fence_consumed_at IS NOT NULL),
    CHECK ((launch_fence_resolved_at IS NULL) = (launch_fence_resolution IS NULL))
);

CREATE INDEX IF NOT EXISTS idx_session_obligations_recovery_scan
    ON session_obligations(org_id, management_mode, desired_progress,
                           observed_execution, blocked_attempts_exhausted,
                           blocked_retryable, next_recovery_at,
                           claim_lease_deadline, session_id);
CREATE INDEX IF NOT EXISTS idx_session_obligations_claim_lease
    ON session_obligations(org_id, session_id, execution_epoch,
                           claim_lease_deadline, claim_owner_id);
CREATE INDEX IF NOT EXISTS idx_session_obligations_executor
    ON session_obligations(executor_id, desired_progress);

CREATE OR REPLACE FUNCTION reject_session_obligation_capsule_mutation()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.launch_capsule_revision IS DISTINCT FROM NEW.launch_capsule_revision
       OR OLD.launch_capsule_json IS DISTINCT FROM NEW.launch_capsule_json
       OR OLD.activation_payload_identity IS DISTINCT FROM NEW.activation_payload_identity
       OR OLD.payload_release_authority IS DISTINCT FROM NEW.payload_release_authority
       OR OLD.start_effect_root_id IS DISTINCT FROM NEW.start_effect_root_id THEN
        RAISE EXCEPTION 'session obligation launch capsule is immutable';
    END IF;
    RETURN NEW;
END
$$;

DROP TRIGGER IF EXISTS trg_session_obligation_capsule_immutable ON session_obligations;
CREATE TRIGGER trg_session_obligation_capsule_immutable
BEFORE UPDATE OF launch_capsule_revision, launch_capsule_json,
                 activation_payload_identity, payload_release_authority,
                 start_effect_root_id
ON session_obligations
FOR EACH ROW EXECUTE FUNCTION reject_session_obligation_capsule_mutation();

CREATE TABLE IF NOT EXISTS session_recovery_attempts (
    recovery_attempt_id TEXT NOT NULL PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL,
    execution_epoch BIGINT NOT NULL CHECK (execution_epoch >= 0),
    attempt_number BIGINT NOT NULL CHECK (attempt_number > 0),
    cause TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('planned', 'requesting', 'accepted', 'acknowledged', 'blocked', 'cancelled')),
    effect_idempotency_key TEXT NOT NULL,
    instruction_id TEXT,
    request_disposition TEXT,
    provider_response_identity TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (org_id, session_id, execution_epoch, attempt_number),
    UNIQUE (org_id, effect_idempotency_key)
);

CREATE INDEX IF NOT EXISTS idx_session_recovery_attempts_session
    ON session_recovery_attempts(org_id, session_id, execution_epoch, attempt_number);

CREATE TABLE IF NOT EXISTS session_continuation_operations (
    operation_id TEXT NOT NULL PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    source_session_id TEXT NOT NULL,
    source_execution_epoch BIGINT NOT NULL CHECK (source_execution_epoch >= 0),
    operation_kind TEXT NOT NULL,
    operation_state TEXT NOT NULL,
    initiator_json TEXT NOT NULL,
    approval_json TEXT,
    target_profile_generation BIGINT NOT NULL CHECK (target_profile_generation >= 0),
    target_profile_json TEXT NOT NULL,
    checkpoint_json TEXT,
    resolved_target_executor_id TEXT,
    child_session_id TEXT,
    operation_json TEXT NOT NULL,
    root_idempotency_key TEXT NOT NULL,
    claim_owner_id TEXT,
    claim_epoch BIGINT NOT NULL DEFAULT 0 CHECK (claim_epoch >= 0),
    claim_lease_deadline TEXT,
    attempt BIGINT NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    blocker_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    UNIQUE (org_id, root_idempotency_key)
);

CREATE INDEX IF NOT EXISTS idx_session_continuations_source
    ON session_continuation_operations(org_id, source_session_id, operation_state);
CREATE INDEX IF NOT EXISTS idx_session_continuations_claim
    ON session_continuation_operations(claim_lease_deadline, claim_owner_id);

CREATE TABLE IF NOT EXISTS executor_session_assignments (
    assignment_id TEXT NOT NULL PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    operation_id TEXT,
    session_id TEXT NOT NULL,
    executor_id TEXT NOT NULL,
    profile_generation BIGINT NOT NULL CHECK (profile_generation >= 0),
    execution_epoch BIGINT NOT NULL CHECK (execution_epoch >= 0),
    assignment_state TEXT NOT NULL,
    resource_intent_ids_json TEXT NOT NULL,
    resources_confirmed_absent BOOLEAN NOT NULL DEFAULT FALSE,
    assignment_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    UNIQUE (org_id, session_id, executor_id, profile_generation, execution_epoch)
);

CREATE INDEX IF NOT EXISTS idx_executor_session_assignments_session
    ON executor_session_assignments(org_id, session_id, assignment_state);
CREATE INDEX IF NOT EXISTS idx_executor_session_assignments_operation
    ON executor_session_assignments(operation_id);

-- The legacy-session backfill that used to live here has moved to
-- 20260919000001_backfill_legacy_session_obligations.
--
-- WHY (migration history, do not "restore" this):
-- This file carries a BACK-DATED version. It was added to the tree on
-- 2026-09-18 (commit 2680732463) but numbered 20260903000001, which sorts
-- BEFORE 20260914000001_rename_session_agentharborfs_branch (added 2026-09-14,
-- commit 942626f6c6). The backfill read `sessions.agentfs_branch_id`, the
-- pre-rebrand column name.
--
-- Any installation that upgraded between 2026-09-14 and 2026-09-18 had already
-- applied the rename and had never applied this file. On the next upgrade SQLx
-- applies this still-pending lower version against the renamed schema, and the
-- backfill aborted with `no such column: agentfs_branch_id`, which left the
-- local state database unopenable.
--
-- SQLite migrations cannot branch on a column name, so the fix is structural:
-- this version now only creates the supervision ledger (nothing here reads a
-- column that the rename touches), and the backfill runs from a version that
-- sorts strictly AFTER the rename, where the column is unambiguously
-- `agentharborfs_branch_id`. The backfill is `ON CONFLICT (session_id) DO
-- NOTHING`, so databases that already ran the old in-file backfill are
-- unaffected when the moved copy runs.
--
-- Databases that already recorded this file's original SHA-384 keep validating
-- through the SESSION_SUPERVISION_LEDGER_REWRITE entry in
-- `KNOWN_MIGRATION_CHECKSUM_REWRITES` (src/connection.rs).
