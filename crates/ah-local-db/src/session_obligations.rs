// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable agent-session obligations and continuation admission.
//!
//! This module is the persistence boundary from Agent Session Supervision
//! §§1, 3, and 7. It deliberately does not infer supervision state from the
//! legacy `sessions.status` projection. A managed launch first commits an
//! immutable, redacted capsule and stable effect identities; only then may the
//! caller perform allocation or process side effects through [`StartEffects`].

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;

use ah_activation_store::{
    ActivationStore, AuthorizedSessionObligationPayloadRelease, PinnedPayloadReceipt,
    SessionObligationPayloadPinRequest,
};
use ah_domain_types::session_supervision::{
    CompletionProof, InstructionAttribution, InstructionDeliveryEvidence, InstructionDeliveryState,
    ProfileAuthority, RecoveryAttemptState, RecoveryEvidenceRecord, RecoveryInstruction,
    RunnerReport, RunnerReportKind, StaleContinuationTarget, TerminalObservation,
};
pub use ah_domain_types::{ActivationPayloadIdentity, ActivationPayloadSource};
use ah_domain_types::{
    AgentSoftware, BlockedRecovery, ContinuationOperationKind, ContinuationOperationState,
    DesiredProgress, ExecutorSessionAssignment, InitiatorKind, ObservedExecution, RecoveryCause,
    SessionContinuationOperation, SessionObligationState, TerminalEvidence,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use sqlx::{Any, AnyPool, Row, Transaction};

use crate::db_time::{conn_is_postgres, db_now_conn, db_now_plus_conn};
use crate::dialect::{portable, portable_conn};
use crate::resource_intents::ResourceIntentPlan;
use crate::tenant::TenantContext;
use crate::{Database, Error, Result};

// M3 deliverable 1 (Agent Session Supervision §5 "Persistence" and
// "Transition and fork evidence"): the recovery-evidence ledger and the typed
// records of the continuation races.
mod recovery_evidence;
// M4 deliverable 8 (Agent Session Supervision §3 "Launch capsules"): one
// immutable launch capsule record per profile generation and execution epoch.
mod launch_capsules;
pub use launch_capsules::{LaunchCapsuleKey, LaunchCapsuleRecord};
pub use recovery_evidence::{
    COMMIT_TERMINAL_EVIDENCE_SOURCE, NewRecoveryEvidence, StoredRecoveryEvidence, TerminalCommit,
};

// `sqlx::Any` cannot represent PostgreSQL UUID columns, and SQLite exposes
// BOOLEAN-affinity columns as integers. Project those dialect-specific values
// as text so the same row decoder is genuinely portable.
const SESSION_OBLIGATION_SELECT: &str = "obligation_id, CAST(org_id AS TEXT) AS org_id_text, \
    session_id, task_id, branch_id, owner_id, launch_surface_id, management_mode, \
    desired_progress, observed_execution, terminal_evidence_kind, terminal_evidence_json, \
    legacy_status, profile_generation, execution_epoch, agent_software, integration_kind, \
    agent_version_constraint, capability_revision, native_session_id, acp_session_id, \
    remote_thread_id, conversation_id, provider_job_id, launch_capsule_json, \
    payload_pin_state, start_effect_root_id, effect_identity_version, start_phase, allocation_fence_nonce, \
    allocation_fence_epoch, allocation_fence_consumed_at, allocation_fence_resolved_at, \
    allocation_fence_resolution, launch_fence_nonce, launch_fence_epoch, \
    launch_fence_consumed_at, launch_fence_delegated_at, launch_fence_resolved_at, \
    launch_fence_resolution, \
    execution_id, runner_manifest_id, native_execution_id, process_id, \
    process_birth_identity, unix_process_group_id, unix_cgroup_id, vm_id, container_id, \
    windows_creation_time, windows_job_object_id, executor_id, daemon_boot_id, host_boot_id, \
    execution_started_at, latest_heartbeat_at, claim_owner_id, claim_epoch, \
    claim_lease_deadline, recovery_cause, recovery_attempt, recovery_backoff_exponent, \
    next_recovery_at, recovery_instruction_id, recovery_request_disposition, \
    recovery_provider_response_id, blocked_recovery_kind, blocked_public_reason, \
    CAST(blocked_retryable AS TEXT) AS blocked_retryable_text, \
    CAST(blocked_attempts_exhausted AS TEXT) AS blocked_attempts_exhausted_text, \
    prerequisite_digest, prerequisite_ready_generation, admitted_at, updated_at, \
    last_event_id, revision, current_capsule_generation, current_capsule_epoch";

const RECOVERY_ATTEMPT_SELECT: &str = "recovery_attempt_id, session_id, execution_epoch, \
    attempt_number, cause, state, effect_idempotency_key, instruction_id, request_disposition, \
    provider_response_identity, effect_identity_version, provider_effect_id, instruction_json, \
    instruction_delivery, instruction_delivery_evidence_json, replacement_fence_id, \
    replacement_fenced_at, evidence_record_id, replacement_stop_json, replacement_stopped_at";

const CONTINUATION_SELECT: &str = "operation_json, approval_json, target_profile_generation, effect_identity_version, \
    root_idempotency_key, claim_owner_id, claim_epoch, claim_lease_deadline, attempt, \
    blocker_json, created_at, updated_at, revision";

/// Upper bound for one recovery claim lease. Supervisors renew by winning a
/// fresh compare-and-swap after expiry rather than holding an unbounded lease.
pub const MAX_RECOVERY_LEASE_SECONDS: i64 = 3_600;

/// The session-supervision ledger relations this store owns (Agent Session
/// Supervision §§3, 11). Hosted PostgreSQL forces tenant RLS on each of them.
/// These relations postdate the pinned platform tenant registry, so two product
/// components share this one list: `ah-migrate` converges their forced-RLS
/// posture, and the real-hosted `ah-rest-server` boot refuses to start when
/// that posture drifts.
pub const HOSTED_SESSION_SUPERVISION_LEDGER_TABLES: [&str; 6] = [
    "session_obligations",
    "session_continuation_operations",
    "session_recovery_attempts",
    "executor_session_assignments",
    // M3 deliverable 1: the append-only recovery-evidence ledger (§5).
    "session_recovery_evidence",
    // M4 deliverable 8: the launch capsule records (§3 "Launch capsules").
    "session_launch_capsules",
];

const MAX_REDACTION_DOCUMENT_BYTES: usize = 1_048_576;
const MAX_EMBEDDED_JSON_BYTES: usize = 65_536;
const MAX_TOTAL_EMBEDDED_JSON_BYTES: usize = 262_144;
const MAX_REDACTION_DEPTH: usize = 16;

/// Complete database-owned material needed to bind filesystem pins to one
/// immutable managed launch. The release capability never crosses this module.
struct PersistedPayloadPinPlan {
    obligation_id: String,
    obligation_state: SessionObligationState,
    capsule_revision: String,
    payloads: Vec<ActivationPayloadIdentity>,
    release_authority: String,
    pin_state: PayloadPinState,
}

impl PersistedPayloadPinPlan {
    /// Require the runtime resolver to supply exactly the payload identities
    /// that were durably admitted. This check happens before allocation.
    fn validate_resolved_payloads(&self, resolved: &[ActivationPayloadIdentity]) -> Result<()> {
        validate_payload_identity_set(resolved)?;
        if canonical_payload_identity_set(resolved)
            != canonical_payload_identity_set(&self.payloads)
        {
            return Err(Error::generic(
                "resolved activation payloads do not exactly match the persisted launch capsule",
            ));
        }
        Ok(())
    }
}

/// Secret-free launch material sufficient to reconstruct the exact execution.
///
/// Environment values and bearer credentials are intentionally unrepresentable:
/// only allowlisted key names and stable references to the secret system exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedLaunchCapsule {
    pub revision: String,
    pub executable_identity: String,
    pub runtime_identity: String,
    pub working_directory: String,
    pub arguments: Vec<String>,
    pub policy_settings: BTreeMap<String, String>,
    pub environment_key_allowlist: Vec<String>,
    pub credential_references: Vec<String>,
    pub sandbox_policy_digest: String,
    pub approval_policy_digest: String,
    pub tool_policy_digest: String,
    pub network_policy_digest: String,
    pub filesystem_policy_digest: String,
    pub secret_policy_digest: String,
    pub resource_policy_digest: String,
    pub model: LaunchModelSelection,
    pub provider_account_reference: Option<String>,
    pub import_mode: ah_domain_types::AhrImportMode,
    pub context_policy: String,
    pub workspace_provider: String,
    #[serde(default)]
    pub runtime_payload: RuntimePayloadClassification,
    pub activation_payloads: Vec<ActivationPayloadIdentity>,
}

/// The launcher's model choice, without inventing a vendor default. An omitted
/// model is distinct from an explicitly selected model and cannot satisfy the
/// exact-model requirement of a continuation target profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchModelSelection {
    AgentDefault,
    Explicit { model: String },
}

impl<'de> Deserialize<'de> for LaunchModelSelection {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
        enum TaggedSelection {
            AgentDefault {},
            Explicit { model: String },
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum WireSelection {
            LegacyExplicit(String),
            Tagged(TaggedSelection),
        }

        // Earlier development ledgers stored an explicit model as a bare
        // string. Preserve those obligations without mistaking an empty or
        // corrupt legacy value for intentional native-default selection.
        let selection = match WireSelection::deserialize(deserializer)? {
            WireSelection::LegacyExplicit(model)
            | WireSelection::Tagged(TaggedSelection::Explicit { model }) => {
                Self::Explicit { model }
            }
            WireSelection::Tagged(TaggedSelection::AgentDefault {}) => Self::AgentDefault,
        };
        if let Some(model) = selection.explicit_model() {
            require_non_empty("model", model).map_err(serde::de::Error::custom)?;
        }
        Ok(selection)
    }
}

impl LaunchModelSelection {
    pub fn explicit_model(&self) -> Option<&str> {
        match self {
            Self::AgentDefault => None,
            Self::Explicit { model } => Some(model),
        }
    }
}

impl From<Option<String>> for LaunchModelSelection {
    fn from(model: Option<String>) -> Self {
        match model {
            Some(model) => Self::Explicit { model },
            None => Self::AgentDefault,
        }
    }
}

impl From<String> for LaunchModelSelection {
    fn from(model: String) -> Self {
        Self::Explicit { model }
    }
}

/// How the exact runtime artifact survives for the obligation lifetime.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuntimePayloadClassification {
    /// Installed/activated/package runtime whose complete payload set must be
    /// retained through activation-store live references.
    #[default]
    InstalledManaged,
    /// Source/development executable. No activation reference exists; recovery
    /// must block if the immutable path/digest identity later disappears.
    DevelopmentSource {
        executable_path: String,
        artifact_identity: String,
    },
}

impl RedactedLaunchCapsule {
    fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("revision", self.revision.as_str()),
            ("executable_identity", self.executable_identity.as_str()),
            ("runtime_identity", self.runtime_identity.as_str()),
            ("working_directory", self.working_directory.as_str()),
            ("sandbox_policy_digest", self.sandbox_policy_digest.as_str()),
            (
                "approval_policy_digest",
                self.approval_policy_digest.as_str(),
            ),
            ("tool_policy_digest", self.tool_policy_digest.as_str()),
            ("network_policy_digest", self.network_policy_digest.as_str()),
            (
                "filesystem_policy_digest",
                self.filesystem_policy_digest.as_str(),
            ),
            ("secret_policy_digest", self.secret_policy_digest.as_str()),
            (
                "resource_policy_digest",
                self.resource_policy_digest.as_str(),
            ),
            ("context_policy", self.context_policy.as_str()),
            ("workspace_provider", self.workspace_provider.as_str()),
        ] {
            require_non_empty(name, value)?;
        }
        if let Some(model) = self.model.explicit_model() {
            require_non_empty("model", model)?;
        }
        if let Some(reference) = self.provider_account_reference.as_deref() {
            if !is_secret_reference(reference) {
                return Err(Error::generic(
                    "provider account references must use a secret://, vault://, or credential-ref: identity",
                ));
            }
        }
        for (name, digest) in [
            ("sandbox_policy_digest", self.sandbox_policy_digest.as_str()),
            (
                "approval_policy_digest",
                self.approval_policy_digest.as_str(),
            ),
            ("tool_policy_digest", self.tool_policy_digest.as_str()),
            ("network_policy_digest", self.network_policy_digest.as_str()),
            (
                "filesystem_policy_digest",
                self.filesystem_policy_digest.as_str(),
            ),
            ("secret_policy_digest", self.secret_policy_digest.as_str()),
            (
                "resource_policy_digest",
                self.resource_policy_digest.as_str(),
            ),
        ] {
            validate_digest_reference(digest, name)?;
        }
        match &self.runtime_payload {
            RuntimePayloadClassification::InstalledManaged => {
                if self.activation_payloads.is_empty() {
                    return Err(Error::generic(
                        "an installed managed launch capsule must name at least one activation payload",
                    ));
                }
            }
            RuntimePayloadClassification::DevelopmentSource {
                executable_path,
                artifact_identity,
            } => {
                require_non_empty("runtime_payload.executable_path", executable_path)?;
                if !std::path::Path::new(executable_path).is_absolute() {
                    return Err(Error::generic(
                        "development runtime executable path must be absolute",
                    ));
                }
                validate_digest_reference(
                    artifact_identity,
                    "development runtime artifact identity",
                )?;
                if self.executable_identity != *artifact_identity {
                    return Err(Error::generic(
                        "development runtime artifact identity must match executable identity",
                    ));
                }
                if !self.activation_payloads.is_empty() {
                    return Err(Error::generic(
                        "a development/source runtime cannot name activation payloads",
                    ));
                }
            }
        }
        for key in &self.environment_key_allowlist {
            require_non_empty("environment_key_allowlist", key)?;
            if !is_environment_key(key) {
                return Err(Error::generic(
                    "environment allowlist entries must be canonical key names, not values or shell expressions",
                ));
            }
        }
        if self.environment_key_allowlist.iter().collect::<BTreeSet<_>>().len()
            != self.environment_key_allowlist.len()
        {
            return Err(Error::generic(
                "environment allowlist entries must not be duplicated",
            ));
        }
        for reference in &self.credential_references {
            require_non_empty("credential_references", reference)?;
            if !is_secret_reference(reference) {
                return Err(Error::generic(
                    "credential references must use a secret://, vault://, or credential-ref: identity",
                ));
            }
        }
        validate_launch_arguments(&self.arguments)?;
        reject_inline_secret(&serde_json::to_value(&self.arguments)?, "launch arguments")?;
        for (key, value) in &self.policy_settings {
            require_non_empty("policy_settings key", key)?;
            if normalized_sensitive_name(key).contains("digest") {
                validate_digest_reference(value, "launch policy digest setting")?;
            }
            if is_sensitive_name(key) {
                validate_sensitive_value(value, "sensitive policy setting")?;
            }
            validate_embedded_sensitive_text(value, "launch policy setting")?;
        }
        reject_inline_secret(
            &serde_json::to_value(&self.policy_settings)?,
            "launch policy settings",
        )?;
        validate_payload_identity_set(&self.activation_payloads)?;
        Ok(())
    }
}

/// Durable native/provider identities discovered independently of a PID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSessionIdentities {
    pub native_session_id: Option<String>,
    pub acp_session_id: Option<String>,
    pub remote_thread_id: Option<String>,
    pub conversation_id: Option<String>,
    pub provider_job_id: Option<String>,
}

/// What [`SessionObligationStore::record_native_session_id`] did with an
/// offered native session id (Agent Session Supervision SS-17, "Write-once").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSessionIdRecording {
    /// The obligation named no native session id; it names this one now.
    Recorded,
    /// The obligation already named this very id; nothing changed.
    AlreadyRecorded,
}

/// What [`SessionObligationStore::record_execution_adopted`] records: the
/// execution the adopting daemon validated, that daemon's boot id, and the
/// `execution_adopted` record (Agent Session Supervision §10.1) appended in
/// the same transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionAdoption<'a> {
    pub session_id: &'a str,
    /// The obligation's current execution epoch, which adoption keeps.
    pub execution_epoch: u64,
    /// The published process id and birth identity of the adopted execution.
    pub process_id: i64,
    pub process_birth_identity: &'a str,
    /// The adopting daemon's boot id, the obligation's new `daemon_boot_id`.
    pub adopting_daemon_boot_id: &'a str,
    /// The durable event's kind (`session_supervision`) and JSON payload.
    pub event_kind: &'a str,
    pub event_payload: &'a str,
}

/// Stable process and substrate identity. A PID alone is never authoritative.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionIdentity {
    pub execution_id: String,
    pub runner_manifest_id: String,
    /// Stable execution handle owned by a native substrate whose lifecycle is
    /// not represented by an OS PID, VM id, or container id.
    pub native_execution_id: Option<String>,
    pub process_id: Option<i64>,
    pub process_birth_identity: Option<String>,
    pub unix_process_group_id: Option<i64>,
    pub unix_cgroup_id: Option<String>,
    pub vm_id: Option<String>,
    pub container_id: Option<String>,
    pub windows_creation_time: Option<String>,
    pub windows_job_object_id: Option<String>,
    pub executor_id: String,
    pub daemon_boot_id: String,
    pub host_boot_id: String,
    pub execution_started_at: String,
}

impl ExecutionIdentity {
    fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("execution_id", self.execution_id.as_str()),
            ("runner_manifest_id", self.runner_manifest_id.as_str()),
            ("executor_id", self.executor_id.as_str()),
            ("daemon_boot_id", self.daemon_boot_id.as_str()),
            ("host_boot_id", self.host_boot_id.as_str()),
            ("execution_started_at", self.execution_started_at.as_str()),
        ] {
            require_non_empty(name, value)?;
        }
        for (name, value) in [
            (
                "process_birth_identity",
                self.process_birth_identity.as_deref(),
            ),
            ("unix_cgroup_id", self.unix_cgroup_id.as_deref()),
            ("vm_id", self.vm_id.as_deref()),
            ("container_id", self.container_id.as_deref()),
            ("native_execution_id", self.native_execution_id.as_deref()),
            (
                "windows_creation_time",
                self.windows_creation_time.as_deref(),
            ),
            (
                "windows_job_object_id",
                self.windows_job_object_id.as_deref(),
            ),
        ] {
            if let Some(value) = value {
                require_non_empty(name, value)?;
            }
        }
        if self.process_id.is_some() != self.process_birth_identity.is_some() {
            return Err(Error::generic(
                "a local process identity requires both a PID and birth identity",
            ));
        }
        if self.process_id.is_some_and(|pid| pid <= 0) {
            return Err(Error::generic("a process PID must be positive"));
        }
        if self.unix_process_group_id.is_some_and(|pgid| pgid <= 0) {
            return Err(Error::generic("a Unix process group id must be positive"));
        }
        let has_process = self.process_id.is_some();
        let has_unix_marker = self.unix_process_group_id.is_some() || self.unix_cgroup_id.is_some();
        let has_windows_creation = self.windows_creation_time.is_some();
        let has_windows_job = self.windows_job_object_id.is_some();
        let has_windows_marker = has_windows_creation || has_windows_job;
        if (has_unix_marker || has_windows_marker) && !has_process {
            return Err(Error::generic(
                "process-group, cgroup, creation-time, and Job identities require a PID/birth pair",
            ));
        }
        if has_windows_creation != has_windows_job {
            return Err(Error::generic(
                "a Windows process identity requires both creation time and Job Object identity",
            ));
        }
        if has_unix_marker && has_windows_marker {
            return Err(Error::generic(
                "Unix and Windows process substrate identities cannot be mixed",
            ));
        }
        if self.vm_id.is_some() && self.container_id.is_some() {
            return Err(Error::generic(
                "an execution cannot identify both a VM and a container substrate",
            ));
        }
        if has_process
            && !has_unix_marker
            && !has_windows_marker
            && self.vm_id.is_none()
            && self.container_id.is_none()
        {
            return Err(Error::generic(
                "a local process requires Unix process-group/cgroup, Windows Job Object, VM, or container containment",
            ));
        }
        if !has_process
            && self.vm_id.is_none()
            && self.container_id.is_none()
            && self.native_execution_id.is_none()
        {
            return Err(Error::generic(
                "an execution requires a stable process, VM, or container substrate identity",
            ));
        }
        Ok(())
    }
}

/// Privileged prerequisite proof selected before the process is launched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrerequisiteReadyProof {
    pub command_digest: String,
    pub ready_generation: u64,
}

/// What [`SessionObligationStore::record_runner_report`] did with a report
/// (Agent Session Supervision §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerReportRecording {
    /// It is now the obligation's latest report.
    Stored,
    /// It is the report already stored.
    Unchanged,
    /// It names no execution epoch (a runner not launched under one).
    NoEpoch,
    /// No obligation names its session.
    NoObligation,
    /// The obligation is terminal.
    Terminal,
    /// The obligation's execution epoch is another one.
    OtherEpoch { current: u64 },
    /// An `ended` report of the same epoch is stored and a heartbeat does not
    /// replace it.
    EndAlreadyRecorded,
}

/// Managed launch admission. This is complete before allocation begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionObligation {
    pub obligation_id: String,
    pub session_id: String,
    pub task_id: Option<String>,
    pub branch_id: Option<String>,
    pub owner_id: Option<String>,
    pub launch_surface_id: String,
    pub state: SessionObligationState,
    pub profile_generation: u64,
    pub agent_software: AgentSoftware,
    pub integration_kind: String,
    pub agent_version_constraint: String,
    pub capability_revision: String,
    pub native_identities: NativeSessionIdentities,
    pub launch_capsule: RedactedLaunchCapsule,
    pub start_effect_root_id: String,
    pub prerequisite: Option<PrerequisiteReadyProof>,
    pub last_event_id: Option<String>,
}

impl NewSessionObligation {
    fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("obligation_id", self.obligation_id.as_str()),
            ("session_id", self.session_id.as_str()),
            ("launch_surface_id", self.launch_surface_id.as_str()),
            ("integration_kind", self.integration_kind.as_str()),
            (
                "agent_version_constraint",
                self.agent_version_constraint.as_str(),
            ),
            ("capability_revision", self.capability_revision.as_str()),
            ("start_effect_root_id", self.start_effect_root_id.as_str()),
        ] {
            require_non_empty(name, value)?;
        }
        if self.state.session_id() != self.session_id {
            return Err(Error::generic(
                "obligation state session identity does not match admission",
            ));
        }
        self.state.validate().map_err(|error| Error::generic(error.to_string()))?;
        self.launch_capsule.validate()?;
        if let Some(prerequisite) = &self.prerequisite {
            validate_digest_reference(&prerequisite.command_digest, "prerequisite.command_digest")?;
        }
        Ok(())
    }
}

/// Whether the record is safe for automatic supervision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObligationManagementMode {
    Managed,
    LegacyUnmanaged,
    LegacyTerminal,
}

impl ObligationManagementMode {
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "managed" => Ok(Self::Managed),
            "legacy_unmanaged" => Ok(Self::LegacyUnmanaged),
            "legacy_terminal" => Ok(Self::LegacyTerminal),
            other => Err(Error::generic(format!(
                "unknown obligation management mode '{other}'"
            ))),
        }
    }
}

/// Durable write-ahead phase for the first execution of an obligation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartPhase {
    Planned,
    Allocating,
    Allocated,
    Launching,
    Live,
}

impl StartPhase {
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "planned" => Ok(Self::Planned),
            "allocating" => Ok(Self::Allocating),
            "allocated" => Ok(Self::Allocated),
            "launching" => Ok(Self::Launching),
            "live" => Ok(Self::Live),
            other => Err(Error::generic(format!("unknown start phase '{other}'"))),
        }
    }
}

/// Durable state of the activation payload references owned by an obligation.
///
/// The obligation-row lock serializes filesystem mutation and state transitions
/// only while its server-side transaction remains live. `Unpinned` can mean no
/// references exist yet or publication survived an uncommitted transaction;
/// the next pin attempt adopts matching files. A lost connection does not fence
/// a stale filesystem publisher; terminal-versus-publication fencing is separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadPinState {
    Unpinned,
    Pinned,
    NotRequired,
    Released,
}

impl PayloadPinState {
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "unpinned" => Ok(Self::Unpinned),
            "pinned" => Ok(Self::Pinned),
            "not_required" => Ok(Self::NotRequired),
            "released" => Ok(Self::Released),
            other => Err(Error::generic(format!(
                "unknown activation payload pin state '{other}'"
            ))),
        }
    }
}

/// Canonical row returned by the obligation ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionObligation {
    pub obligation_id: String,
    pub org_id: String,
    pub session_id: String,
    pub task_id: Option<String>,
    pub branch_id: Option<String>,
    pub owner_id: Option<String>,
    pub launch_surface_id: String,
    pub management_mode: ObligationManagementMode,
    pub state: Option<SessionObligationState>,
    pub legacy_desired_progress: DesiredProgress,
    pub legacy_observed_execution: ObservedExecution,
    pub legacy_status: Option<String>,
    pub profile_generation: u64,
    pub execution_epoch: u64,
    pub agent_software: Option<AgentSoftware>,
    pub integration_kind: Option<String>,
    pub agent_version_constraint: Option<String>,
    pub capability_revision: Option<String>,
    pub native_identities: NativeSessionIdentities,
    pub launch_capsule: Option<RedactedLaunchCapsule>,
    pub payload_pin_state: PayloadPinState,
    pub start_effect_root_id: Option<String>,
    /// Persisted derivation contract; existing effects must never be re-keyed on upgrade.
    pub effect_identity_version: u64,
    pub start_phase: StartPhase,
    pub allocation_fence: Option<AllocationFence>,
    pub launch_fence: Option<LaunchFence>,
    pub execution_identity: Option<ExecutionIdentity>,
    pub allocated_execution_id: Option<String>,
    pub executor_id: Option<String>,
    pub allocated_vm_id: Option<String>,
    pub allocated_container_id: Option<String>,
    pub latest_heartbeat_at: Option<String>,
    pub claim_owner_id: Option<String>,
    pub claim_epoch: u64,
    pub claim_lease_deadline: Option<String>,
    pub recovery_cause: Option<RecoveryCause>,
    pub recovery_attempt: u64,
    pub recovery_backoff_exponent: u32,
    pub next_recovery_at: Option<String>,
    pub recovery_instruction_id: Option<String>,
    pub recovery_request_disposition: Option<String>,
    pub recovery_provider_response_id: Option<String>,
    pub blocked_recovery: Option<BlockedRecovery>,
    pub prerequisite: Option<PrerequisiteReadyProof>,
    pub admitted_at: String,
    pub updated_at: String,
    pub last_event_id: Option<String>,
    pub revision: u64,
    /// The launch capsule record the obligation names as its current one
    /// (§3 "Launch capsules"; [`LaunchCapsuleRecord`]). `None` for an
    /// obligation admitted before those records existed or by an older
    /// build: its current capsule is [`Self::launch_capsule`].
    pub current_capsule: Option<LaunchCapsuleKey>,
}

impl SessionObligation {
    pub fn desired_progress(&self) -> DesiredProgress {
        self.state
            .as_ref()
            .map(SessionObligationState::desired_progress)
            .unwrap_or(self.legacy_desired_progress)
    }

    pub fn observed_execution(&self) -> ObservedExecution {
        self.state
            .as_ref()
            .map(SessionObligationState::observed_execution)
            .unwrap_or(self.legacy_observed_execution)
    }

    /// Whether this obligation makes its session a supervised one whose
    /// execution's end is a wait rather than an outcome (Agent Session
    /// Supervision §1, SS-15): it is managed and still open. A
    /// `legacy_unmanaged` or `legacy_terminal` record supervises nothing, and
    /// an obligation already committed terminal (`commit_terminal`, §8) has
    /// nothing left to wait for.
    pub fn is_supervised(&self) -> bool {
        self.management_mode == ObligationManagementMode::Managed
            && self.desired_progress() != DesiredProgress::Terminal
    }

    pub fn is_automatic_recovery_candidate(&self) -> bool {
        self.management_mode == ObligationManagementMode::Managed
            && self.desired_progress() == DesiredProgress::Progressing
            && self.observed_execution() != ObservedExecution::Live
            && self
                .blocked_recovery
                .as_ref()
                .is_none_or(|blocked| blocked.retryable && !blocked.automatic_attempts_exhausted)
    }
}

/// Allocation identity returned before the process is spawned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocatedStart {
    pub execution_id: String,
    pub executor_id: String,
    pub vm_id: Option<String>,
    pub container_id: Option<String>,
}

/// Durable authorization for exactly one first allocation side effect.
///
/// Issuance commits the `allocating` phase before the caller receives this
/// value. Consumption is a separate one-shot compare-and-swap which also
/// commits before the external allocator runs. A crash or ordinary allocator
/// error after consumption therefore remains explicitly ambiguous: no caller
/// may allocate again or publish terminal state until reconciliation records
/// success or independently proves the effect absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocationFence {
    nonce: String,
    execution_epoch: u64,
    allocation_effect_id: String,
    consumed_at: Option<String>,
    resolved_at: Option<String>,
    resolution: Option<String>,
}

/// Independently obtained evidence that an allocation fence did not create a
/// workspace, VM, container, or other durable substrate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocationFenceAbsenceProof {
    pub execution_epoch: u64,
    pub evidence_kind: String,
    pub evidence_identity: String,
}

impl AllocationFenceAbsenceProof {
    pub fn new(
        execution_epoch: u64,
        evidence_kind: impl Into<String>,
        evidence_identity: impl Into<String>,
    ) -> Result<Self> {
        let proof = Self {
            execution_epoch,
            evidence_kind: evidence_kind.into(),
            evidence_identity: evidence_identity.into(),
        };
        require_non_empty(
            "allocation-fence absence evidence kind",
            &proof.evidence_kind,
        )?;
        require_non_empty(
            "allocation-fence absence evidence identity",
            &proof.evidence_identity,
        )?;
        Ok(proof)
    }
}

impl AllocationFence {
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn execution_epoch(&self) -> u64 {
        self.execution_epoch
    }

    pub fn allocation_effect_id(&self) -> &str {
        &self.allocation_effect_id
    }

    pub fn is_consumed(&self) -> bool {
        self.consumed_at.is_some()
    }

    pub fn is_outstanding(&self) -> bool {
        self.resolved_at.is_none()
    }
}

/// Durable authorization for exactly one irreversible process or substrate
/// launch.
///
/// The fence is issued only after allocation and is committed before the
/// caller can spawn. Consumption is a separate compare-and-swap: this lets an
/// exec-replacing caller close the database transaction before `exec`, while a
/// crash in the narrow consumed-before-spawn interval remains an explicit
/// ambiguous launch for recovery rather than permitting a duplicate actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFence {
    nonce: String,
    execution_epoch: u64,
    spawn_effect_id: String,
    consumed_at: Option<String>,
    delegated_at: Option<String>,
    resolved_at: Option<String>,
    resolution: Option<String>,
}

/// Independently obtained evidence that a consumed launch fence has no live
/// process or substrate to adopt. The ledger binds it to the fenced execution
/// epoch before allowing terminal publication or recovery to proceed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchFenceAbsenceProof {
    pub execution_epoch: u64,
    pub evidence_kind: String,
    pub evidence_identity: String,
}

impl LaunchFenceAbsenceProof {
    pub fn new(
        execution_epoch: u64,
        evidence_kind: impl Into<String>,
        evidence_identity: impl Into<String>,
    ) -> Result<Self> {
        let proof = Self {
            execution_epoch,
            evidence_kind: evidence_kind.into(),
            evidence_identity: evidence_identity.into(),
        };
        require_non_empty("launch-fence absence evidence kind", &proof.evidence_kind)?;
        require_non_empty(
            "launch-fence absence evidence identity",
            &proof.evidence_identity,
        )?;
        Ok(proof)
    }
}

impl LaunchFence {
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn execution_epoch(&self) -> u64 {
        self.execution_epoch
    }

    pub fn spawn_effect_id(&self) -> &str {
        &self.spawn_effect_id
    }

    pub fn is_consumed(&self) -> bool {
        self.consumed_at.is_some()
    }

    pub fn is_delegated(&self) -> bool {
        self.delegated_at.is_some()
    }

    pub fn is_outstanding(&self) -> bool {
        self.resolved_at.is_none()
    }
}

impl AllocatedStart {
    fn validate(&self) -> Result<()> {
        require_non_empty("allocation.execution_id", &self.execution_id)?;
        require_non_empty("allocation.executor_id", &self.executor_id)?;
        for (name, value) in [
            ("allocation.vm_id", self.vm_id.as_deref()),
            ("allocation.container_id", self.container_id.as_deref()),
        ] {
            if let Some(value) = value {
                require_non_empty(name, value)?;
            }
        }
        if self.vm_id.is_some() && self.container_id.is_some() {
            return Err(Error::generic(
                "an allocation cannot target both a VM and a container",
            ));
        }
        Ok(())
    }
}

/// External effects used by [`SessionObligationStore::start_managed`].
/// Implementations must honor the supplied stable effect idempotency key.
#[async_trait]
pub trait StartEffects: Send {
    async fn allocate(&mut self, effect_idempotency_key: &str) -> Result<AllocatedStart>;
    async fn spawn(
        &mut self,
        effect_idempotency_key: &str,
        allocation: &AllocatedStart,
        capsule: &RedactedLaunchCapsule,
    ) -> Result<ExecutionIdentity>;
    async fn acknowledge(
        &mut self,
        effect_idempotency_key: &str,
        execution: &ExecutionIdentity,
    ) -> Result<()>;
}

/// Authority returned only to the winner of a recovery claim.
///
/// Recovery publication APIs require this complete fence and revalidate it
/// against the durable row using database time. A losing claimant receives no
/// epochs, row revision, or lease that it could accidentally reuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryClaimAuthority {
    pub execution_epoch: u64,
    pub claim_epoch: u64,
    pub recovery_attempt: u64,
    pub recovery_cause: RecoveryCause,
    pub owner_id: String,
    pub lease_deadline: String,
    pub obligation_revision: u64,
}

/// Outcome of one recovery-claim compare-and-swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryClaim {
    pub authority: Option<RecoveryClaimAuthority>,
}

impl RecoveryClaim {
    pub fn claimed(&self) -> bool {
        self.authority.is_some()
    }
}

/// One durable recovery side-effect attempt.
///
/// `attempt_number` is the recovery generation (Agent Session Supervision
/// §5 SS-12): the obligation's recovery attempt counter, which a won claim
/// advances together with the execution epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryAttempt {
    pub recovery_attempt_id: String,
    pub session_id: String,
    pub execution_epoch: u64,
    pub attempt_number: u64,
    pub cause: RecoveryCause,
    pub state: RecoveryAttemptState,
    pub effect_idempotency_key: String,
    /// Provider-facing identity. The caller key above is only a tenant-local replay key.
    pub provider_effect_id: String,
    pub effect_identity_version: u64,
    pub instruction_id: Option<String>,
    pub request_disposition: Option<String>,
    pub provider_response_identity: Option<String>,
    /// The generation's persisted, system-attributed recovery instruction
    /// (SS-12). `None` for an attempt without one, and for a row an older
    /// build wrote.
    pub instruction: Option<RecoveryInstruction>,
    pub instruction_delivery: Option<InstructionDeliveryState>,
    /// The evidence that resolved a consumed instruction.
    pub delivery_evidence: Option<InstructionDeliveryEvidence>,
    /// The durable stop intent recorded for the replacement this attempt
    /// launched (SS-14).
    pub replacement_fence_id: Option<String>,
    pub replacement_fenced_at: Option<String>,
    /// What confirmed that replacement's runner and exact agent tree gone
    /// after its fence (SS-14, §3.4 rule 3;
    /// [`SessionObligationStore::record_replacement_stop`]). `None` until a
    /// stop is confirmed, and for a row an older build wrote.
    pub replacement_stop: Option<ReplacementStopConfirmation>,
    pub replacement_stopped_at: Option<String>,
    /// The recovery-evidence record the generation's instruction refers to
    /// (§5 "Persistence"; [`SessionObligationStore::record_recovery_evidence`]).
    /// `None` for an attempt without an instruction, and for a row an older
    /// build wrote.
    pub evidence_record_id: Option<String>,
}

/// The earliest recovery generation among `attempts` whose consumed
/// instruction was reconciled as ambiguous, if any.
///
/// While there is one, the next generation is blocked (Agent Session
/// Supervision SS-12, operator decision 2026-11-23): the store refuses to
/// record its attempt, and the supervisor records `recovery_blocked` with the
/// reason `ambiguous_instruction_delivery` (`BlockedRecoveryKind::
/// AmbiguousInstructionDelivery`) through [`SessionObligationStore::
/// update_recovery_status`], until someone resolves the ambiguity.
pub fn ambiguous_instruction_generation(attempts: &[RecoveryAttempt]) -> Option<u64> {
    attempts
        .iter()
        .filter(|attempt| {
            attempt
                .instruction_delivery
                .is_some_and(InstructionDeliveryState::blocks_next_generation)
        })
        .map(|attempt| attempt.attempt_number)
        .min()
}

/// The boundary whose reading proved an agent's tree absent (Agent Session
/// Supervision §3.4 rule 3): the session cgroup, or the root's process group
/// with the remembered members (tier `ProcessGroupOnly`, which cannot see a
/// member that double-forked out of the group between two observations).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplacementAbsenceBoundary {
    SessionCgroup,
    ProcessGroup,
}

/// How a fenced replacement's runner was found gone or retired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "retirement", rename_all = "snake_case")]
pub enum ReplacementRunnerRetirement {
    /// No process with the runner's PID and start time ran when the stop
    /// began; a process holding the PID with another start time was not
    /// signalled.
    AlreadyGone,
    /// The runner's own unit was stopped by its user manager and is inactive.
    UnitStopped { unit: String },
    /// The runner was signalled through a pidfd opened on the process with
    /// its start time, and is gone.
    Signalled,
    /// The runner was recorded in another boot: nothing of it can run, and
    /// nothing was signalled.
    OtherBoot,
}

/// How a fenced replacement's agent tree was confirmed absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "absence", rename_all = "snake_case")]
pub enum ReplacementExecutionAbsence {
    /// The runner's manifest records no agent execution, and the session
    /// cgroup it prepared, when it names one, holds no process or is gone.
    NotStarted,
    /// The recorded execution (session cgroup, root PID and start time) was
    /// fenced and confirmed gone. `signalled` is whether anything of it was
    /// still present when the fence began.
    ConfirmedGone {
        cgroup: String,
        root_pid: u32,
        root_start_ticks: u64,
        signalled: bool,
        proved_by: ReplacementAbsenceBoundary,
    },
    /// The execution was recorded in another boot; nothing was signalled.
    OtherBoot,
}

/// The durable record that a fenced recovery replacement was stopped
/// physically (Agent Session Supervision SS-14 "Fence what may have
/// launched", §3.4 rule 3): its runner and its exact agent tree are
/// confirmed gone after the fence named here was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplacementStopConfirmation {
    /// The durable stop intent the stop acted on
    /// ([`SessionObligationStore::fence_recovery_replacement`]).
    pub fence_id: String,
    /// The epoch the replacement ran under: its attempt's epoch, and the
    /// epoch its runner's manifest names.
    pub execution_epoch: u64,
    /// The runner's PID and start time (`proc(5)` field 22) and the boot its
    /// manifest names.
    pub runner_pid: u32,
    pub runner_start_ticks: u64,
    pub runner_boot_id: String,
    pub runner: ReplacementRunnerRetirement,
    pub execution: ReplacementExecutionAbsence,
}

impl ReplacementStopConfirmation {
    fn validate(&self) -> Result<()> {
        require_non_empty("replacement fence id", &self.fence_id)?;
        require_non_empty("replacement runner boot id", &self.runner_boot_id)?;
        if let ReplacementRunnerRetirement::UnitStopped { unit } = &self.runner {
            require_non_empty("replacement runner unit", unit)?;
        }
        if let ReplacementExecutionAbsence::ConfirmedGone { cgroup, .. } = &self.execution {
            require_non_empty("replacement session cgroup", cgroup)?;
        }
        Ok(())
    }
}

/// The outcome of [`SessionObligationStore::begin_recovery_launch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryLaunch {
    /// This call won the generation's one launch: the caller may spawn.
    Granted(RecoveryAttempt),
    /// The launch was begun before (a retry after a lost reply or a crash):
    /// a replacement may already exist, so the caller must reconcile or
    /// adopt it and must not spawn again.
    AlreadyBegun(RecoveryAttempt),
}

/// The outcome of [`SessionObligationStore::consume_recovery_instruction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstructionConsumption {
    /// This call won the generation's one consumption: the caller may send
    /// this instruction, once.
    Granted(Box<RecoveryInstruction>),
    /// The instruction was consumed, resolved or cancelled before; nothing
    /// may be sent. A consumed instruction whose outcome is unknown is
    /// reconciled through [`SessionObligationStore::record_instruction_delivery`].
    NotGranted { delivery: InstructionDeliveryState },
}

/// Complete mutable recovery bookkeeping written under an obligation revision
/// fence. This is separate from the immutable per-attempt ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryStatusUpdate {
    pub cause: Option<RecoveryCause>,
    pub attempt: u64,
    pub backoff_exponent: u32,
    pub next_recovery_at: Option<String>,
    pub instruction_id: Option<String>,
    pub request_disposition: Option<String>,
    pub provider_response_identity: Option<String>,
    pub blocked: Option<BlockedRecovery>,
}

/// Immutable authorization decision attached to a continuation request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinuationApproval {
    pub approval_id: String,
    pub decision: String,
    pub policy_digest: String,
    pub decided_by_principal_id: String,
    pub decided_at: String,
}

/// Persisted continuation operation and its optimistic-concurrency revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredContinuationOperation {
    pub operation: SessionContinuationOperation,
    pub approval: Option<ContinuationApproval>,
    pub target_profile_generation: u64,
    pub root_idempotency_key: String,
    pub effect_identity_version: u64,
    pub claim_owner_id: Option<String>,
    pub claim_epoch: u64,
    pub claim_lease_deadline: Option<String>,
    pub attempt: u64,
    pub blocker_json: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub revision: u64,
}

/// Deterministic effect identities within one tenant's caller-key namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuationEffectIds {
    pub operation_id: String,
    pub child_session_id: String,
    pub child_obligation_id: String,
    pub child_start_effect_root_id: String,
    pub branch_intent_id: String,
    pub target_assignment_id: String,
    pub resource_intent_ids: Vec<String>,
}

impl ContinuationEffectIds {
    /// Construct identities for a new admission. For a caller key that may
    /// already exist, use [`SessionObligationStore::continuation_effect_ids`]
    /// so a pre-upgrade retry retains its persisted derivation version.
    pub fn derive(
        tenant: &TenantContext,
        root_idempotency_key: &str,
        resource_count: usize,
    ) -> Result<Self> {
        Self::derive_version(tenant, root_idempotency_key, resource_count, 2)
    }

    fn derive_version(
        tenant: &TenantContext,
        root_idempotency_key: &str,
        resource_count: usize,
        version: u64,
    ) -> Result<Self> {
        require_non_empty("root_idempotency_key", root_idempotency_key)?;
        let namespace = EffectNamespace::new(tenant.org_id().as_str())?;
        validate_effect_identity_version(version)?;
        let derive = |label: &str| {
            namespace.derive(version, "continuation", None, root_idempotency_key, label)
        };
        Ok(Self {
            operation_id: derive("operation"),
            child_session_id: derive("child-session"),
            child_obligation_id: derive("child-obligation"),
            child_start_effect_root_id: derive("child-start"),
            branch_intent_id: derive("branch"),
            target_assignment_id: derive("target-assignment"),
            resource_intent_ids: (0..resource_count)
                .map(|index| derive(&format!("resource-{index}")))
                .collect(),
        })
    }
}

/// Fork-specific state that must commit in the operation admission transaction.
#[derive(Debug, Clone)]
pub struct ForkAdmission {
    pub child_obligation: NewSessionObligation,
    pub child_assignment: ExecutorSessionAssignment,
    pub branch_id: String,
    pub resource_plans: Vec<ResourceIntentPlan>,
}

/// One continuation admission transaction.
#[derive(Debug, Clone)]
pub struct ContinuationAdmission {
    pub operation: SessionContinuationOperation,
    pub approval: Option<ContinuationApproval>,
    pub target_profile_generation: u64,
    pub root_idempotency_key: String,
    pub target_assignment: Option<ExecutorSessionAssignment>,
    /// New target resources for a different-executor transition. Same-executor
    /// in-process changes leave this empty; forks use [`ForkAdmission`].
    pub target_resource_plans: Vec<ResourceIntentPlan>,
    pub fork: Option<ForkAdmission>,
}

/// Idempotent result of continuation admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuationAdmissionResult {
    pub effect_ids: ContinuationEffectIds,
    pub operation_id: String,
    pub child_session_id: Option<String>,
    pub assignment_ids: Vec<String>,
    pub resource_intent_ids: Vec<String>,
    pub replayed: bool,
}

struct ContinuationInsertOutcome {
    stored: StoredContinuationOperation,
    inserted: bool,
}

/// The environment variable through which a launch tells the allocator
/// (`ah branch create --branch-id`) which SQLite ledger file holds the
/// obligation that names the branch.
///
/// The obligation is committed to the ledger of the process that launches the
/// session, and that ledger is the daemon's default database only when the
/// launcher is the daemon's own server. The allocator is a separate process,
/// so without this variable it could only look in the daemon's default
/// database and would refuse every launch of a server that keeps its ledger
/// elsewhere (`specs/Agent-Session-Supervision.md` section 3.1, rule 7). The
/// value is a file path, never a credential, and only the `--branch-id` guard
/// reads it, opening the file read-only. A launcher whose ledger is not a
/// SQLite file does not set it.
pub const WORKSPACE_RESERVATION_LEDGER_ENV: &str = "AH_WORKSPACE_RESERVATION_DB_PATH";

/// Tenant-scoped SQLite/PostgreSQL obligation store.
#[derive(Clone)]
pub struct SessionObligationStore {
    pool: AnyPool,
    database: Option<Database>,
    tenant: TenantContext,
    lifecycle_probe: Option<Arc<dyn SessionObligationLifecycleProbe>>,
}

/// Row-locked lifecycle operation exposed to deterministic race tests and
/// operational tracing. A probe can observe or delay an operation but cannot
/// grant authority, mutate the transaction, or fabricate a launch receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionObligationLifecycleOperation {
    AdmitAssignment,
    PinPayloads,
    AuthorizeStart,
    CommitTerminal,
    ReleasePayloads,
}

/// Optional observer around the obligation row-lock acquisition boundary.
///
/// Production stores have no observer. This narrow seam exists so tests can
/// schedule real SQLite/PostgreSQL transactions at precise interleavings
/// without replacing the database or activation-store implementation.
#[async_trait]
pub trait SessionObligationLifecycleProbe: Send + Sync {
    async fn row_lock_requested(
        &self,
        operation: SessionObligationLifecycleOperation,
        session_id: &str,
    );

    async fn row_lock_acquired(
        &self,
        operation: SessionObligationLifecycleOperation,
        session_id: &str,
    );

    /// Observe a failed row lookup, without granting authority to a row that
    /// might subsequently be inserted by another transaction.
    async fn row_lock_missing(
        &self,
        _operation: SessionObligationLifecycleOperation,
        _session_id: &str,
    ) {
    }

    /// Observe a checked assignment source before its assignment is inserted.
    /// The source row remains locked across this observation and commit.
    async fn assignment_validated(&self, _session_id: &str) {}

    /// Observe complete filesystem publication before pin-state SQL is sent.
    /// The local transaction may outlive its server-side lock.
    async fn payloads_published(&self, _session_id: &str) {}

    /// Observe the final validated plan/database-time boundary before the
    /// first filesystem mutation. No filesystem gate is held during this await.
    async fn payloads_prepublication(&self, _session_id: &str) {}

    /// Observe a failed publication after transaction completion/rollback.
    /// This boundary performs no reconciliation reads or filesystem deletion.
    async fn pin_publication_failed(&self, _session_id: &str) {}

    /// Observe [`SessionObligationStore::record_runner_report`] between its
    /// read of the obligation row and its conditional write of the report,
    /// inside its transaction, so a test can commit a concurrent writer at
    /// exactly that point (internal issue record).
    async fn runner_report_read(&self, _session_id: &str) {}
}

impl SessionObligationStore {
    /// Resolve identities for a new request or a persisted pre-upgrade retry.
    /// This grants no admission authority: `admit_continuation` separately
    /// validates the complete immutable source/request binding in its transaction.
    pub async fn continuation_effect_ids(
        &self,
        root: &str,
        resource_count: usize,
    ) -> Result<ContinuationEffectIds> {
        require_non_empty("root_idempotency_key", root)?;
        let (org_id, mut tx) = self.begin_operation().await?;
        let stored = get_continuation_by_root_in_tx(&mut tx, org_id.as_str(), root).await?;
        let version = stored.map_or(2, |stored| stored.effect_identity_version);
        let effects =
            ContinuationEffectIds::derive_version(&self.tenant, root, resource_count, version)?;
        tx.commit().await?;
        Ok(effects)
    }

    pub fn new(pool: &AnyPool, tenant: &TenantContext) -> Self {
        Self {
            pool: pool.clone(),
            database: None,
            tenant: canonical_effect_tenant(tenant),
            lifecycle_probe: None,
        }
    }

    pub fn for_database(database: &Database, tenant: &TenantContext) -> Self {
        Self {
            pool: database.pool().clone(),
            database: Some(database.clone()),
            tenant: canonical_effect_tenant(tenant),
            lifecycle_probe: None,
        }
    }

    /// Install a lifecycle observer for deterministic integration tests or
    /// transaction-boundary telemetry. The observer receives no authority.
    #[doc(hidden)]
    pub fn with_lifecycle_probe(mut self, probe: Arc<dyn SessionObligationLifecycleProbe>) -> Self {
        self.lifecycle_probe = Some(probe);
        self
    }

    /// Resolve a legacy SQLite spelling without rewriting global tenant data.
    /// Discovery precedes the write transaction so it cannot turn SQLite's
    /// first write into a read-snapshot upgrade. Enabling v2 requires old writers
    /// to be drained: new writers always retain this one resolved spelling.
    async fn operation_org_id(&self) -> Result<String> {
        let namespace = EffectNamespace::new(self.tenant.org_id().as_str())?;
        let canonical = namespace.0.hyphenated().to_string();
        let mut connection = self.pool.acquire().await?;
        if conn_is_postgres(&mut connection) {
            return Ok(canonical);
        }
        let forms = [
            canonical.clone(),
            namespace.0.simple().to_string(),
            namespace.0.braced().to_string(),
            namespace.0.urn().to_string(),
        ];
        let mut aliases = BTreeSet::new();
        // Only rows matching this UUID's recognized forms are read, not every
        // organization's identity. A conflicting old alias is a refusal, not
        // permission to merge roots or reinterpret another tenant's effects.
        for (table, column) in [
            // The first session must use the existing org's exact SQLite FK
            // spelling even when no supervision ledger row exists yet.
            ("orgs", "id"),
            ("session_obligations", "org_id"),
            ("session_recovery_attempts", "org_id"),
            ("session_continuation_operations", "org_id"),
            ("executor_session_assignments", "org_id"),
            ("session_recovery_evidence", "org_id"),
            ("session_launch_capsules", "org_id"),
        ] {
            let sql = format!(
                "SELECT DISTINCT {column} AS org_id FROM {table} WHERE lower({column}) IN (?, ?, ?, ?)"
            );
            for row in sqlx::query(&sql)
                .bind(&forms[0])
                .bind(&forms[1])
                .bind(&forms[2])
                .bind(&forms[3])
                .fetch_all(&mut *connection)
                .await?
            {
                let spelling: String = row.try_get("org_id")?;
                if EffectNamespace::new(&spelling)?.0 != namespace.0 {
                    return Err(Error::generic(
                        "ambiguous session supervision tenant UUID alias",
                    ));
                }
                aliases.insert(spelling);
            }
        }
        if aliases.len() > 1 {
            return Err(Error::generic(
                "conflicting session supervision tenant UUID aliases",
            ));
        }
        Ok(aliases.into_iter().next().unwrap_or(canonical))
    }

    async fn begin_operation(&self) -> Result<(String, Transaction<'_, Any>)> {
        // TenantId can arrive through Deserialize, which does not validate it.
        // Refuse malformed identities before opening even an owner transaction.
        let org_id = self.operation_org_id().await?;
        let tx = if let Some(database) = self.database.as_ref() {
            database.begin_tenant_tx(org_id.as_str()).await?
        } else {
            self.pool.begin().await?
        };
        Ok((org_id, tx))
    }

    async fn begin_lifecycle_operation(
        &self,
        session_id: &str,
        operation: SessionObligationLifecycleOperation,
    ) -> Result<(String, Transaction<'_, Any>)> {
        // Report intent before acquiring a pooled connection. SQLite's
        // in-memory test database intentionally has one connection, so a
        // contending lifecycle operation can be serialized at the pool before
        // it reaches the row-lock query. This boundary also makes operational
        // tracing describe the entire lock wait instead of only its final SQL
        // portion.
        if let Some(probe) = self.lifecycle_probe.as_ref() {
            probe.row_lock_requested(operation, session_id).await;
        }
        self.begin_operation().await
    }

    async fn lock_payload_lifecycle(
        &self,
        org_id: &str,
        tx: &mut Transaction<'_, Any>,
        session_id: &str,
        operation: SessionObligationLifecycleOperation,
    ) -> Result<bool> {
        let locked = lock_obligation_in_tx(tx, org_id, session_id).await?;
        if !locked {
            if let Some(probe) = self.lifecycle_probe.as_ref() {
                probe.row_lock_missing(operation, session_id).await;
            }
            // READ COMMITTED can observe a concurrently inserted row in the
            // next SELECT. Such a row was never locked by this transaction.
            // https://www.postgresql.org/docs/current/transaction-iso.html#XACT-READ-COMMITTED
            // Terminal CAS does not read a source; preserve its conditional
            // UPDATE semantics. Assignment explicitly checks the bool below.
            return match operation {
                SessionObligationLifecycleOperation::CommitTerminal
                | SessionObligationLifecycleOperation::AdmitAssignment => Ok(false),
                _ => Err(Error::generic(
                    "checked lifecycle source obligation does not exist",
                )),
            };
        }
        if let Some(probe) = self.lifecycle_probe.as_ref() {
            probe.row_lock_acquired(operation, session_id).await;
        }
        Ok(locked)
    }

    /// Commit the immutable launch capsule and planned effect before returning.
    pub async fn admit_start(&self, admission: &NewSessionObligation) -> Result<SessionObligation> {
        admission.validate()?;
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        insert_managed_obligation(&mut tx, org_id.as_str(), admission, &now).await?;
        let stored = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished during admission"))?;
        ensure_admission_matches(admission, &stored)?;
        tx.commit().await?;
        Ok(stored)
    }

    /// Replace the provisional launch capsule of an obligation that was
    /// admitted before its workspace existed with the final capsule that names
    /// the realized working directory and the complete launch command
    /// (`specs/Agent-Session-Supervision.md` section 3.1, rule 7).
    ///
    /// A launch whose workspace is allocated by the launch itself cannot know
    /// its working directory, and therefore its capsule, until the workspace
    /// exists; SS-1 still requires the obligation (with the branch it will own)
    /// to be durable *before* that allocation. The obligation is therefore
    /// admitted first with a provisional capsule, and the capsule is replaced
    /// exactly once, here, while nothing that depends on it exists yet: the
    /// phase is still `planned`, no allocation or launch fence has been issued,
    /// and the activation payload set is unchanged (so no pin refers to the
    /// provisional revision). The replacement is a compare-and-swap on
    /// `provisional_revision`; an exact replay of the same final admission
    /// returns the stored row.
    ///
    /// The capability the admission records (`capability_revision`,
    /// `agent_version_constraint`) is part of the replacement: it is decided by
    /// probing the agent binary in the environment the launcher is handed, and
    /// neither exists before the workspace does, so the provisional admission
    /// records only that nothing was probed. Every other field of the admission
    /// must equal the stored obligation: this call changes the capsule, the
    /// capability it carries and nothing else.
    pub async fn bind_launch_capsule(
        &self,
        provisional_revision: &str,
        admission: &NewSessionObligation,
    ) -> Result<SessionObligation> {
        require_non_empty("provisional_revision", provisional_revision)?;
        admission.validate()?;
        let (org_id, mut tx) = self.begin_operation().await?;
        if !lock_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id).await? {
            return Err(Error::generic(
                "launch capsule binding source obligation does not exist",
            ));
        }
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished before capsule binding"))?;
        if ensure_admission_matches(admission, &current).is_ok() {
            // Exact replay of an already bound capsule.
            tx.commit().await?;
            return Ok(current);
        }
        let stored_capsule = current
            .launch_capsule
            .as_ref()
            .ok_or_else(|| Error::generic("managed obligation has no launch capsule to bind"))?;
        // Only the capsule may differ from the stored admission.
        let mut expected = admission.clone();
        expected.launch_capsule = stored_capsule.clone();
        expected.capability_revision = current.capability_revision.clone().unwrap_or_default();
        expected.agent_version_constraint =
            current.agent_version_constraint.clone().unwrap_or_default();
        ensure_admission_matches(&expected, &current)?;
        if current.management_mode != ObligationManagementMode::Managed
            || stored_capsule.revision != provisional_revision
            || current.start_phase != StartPhase::Planned
            || current.allocation_fence.is_some()
            || current.launch_fence.is_some()
            || current.desired_progress() != DesiredProgress::Progressing
            || !matches!(
                current.payload_pin_state,
                PayloadPinState::Unpinned | PayloadPinState::NotRequired
            )
        {
            return Err(Error::generic(
                "only a progressing planned obligation with no fence and no payload pin may \
                 have its provisional launch capsule replaced",
            ));
        }
        if stored_capsule.runtime_payload != admission.launch_capsule.runtime_payload
            || canonical_payload_identity_set(&stored_capsule.activation_payloads)
                != canonical_payload_identity_set(&admission.launch_capsule.activation_payloads)
        {
            return Err(Error::generic(
                "the final launch capsule must name the runtime payload the provisional capsule named",
            ));
        }
        let capsule_json = serde_json::to_string(&admission.launch_capsule)?;
        let activation_payload_identity =
            serde_json::to_string(&admission.launch_capsule.activation_payloads)?;
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET launch_capsule_revision = ?, \
                 launch_capsule_json = ?, activation_payload_identity = ?, \
                 capability_revision = ?, agent_version_constraint = ?, updated_at = ?, \
                 revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
                   AND desired_progress = 'progressing' AND start_phase = 'planned' \
                   AND allocation_fence_nonce IS NULL AND launch_fence_nonce IS NULL \
                   AND launch_capsule_revision = ? AND revision = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&admission.launch_capsule.revision)
            .bind(&capsule_json)
            .bind(&activation_payload_identity)
            .bind(&admission.capability_revision)
            .bind(&admission.agent_version_constraint)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(&admission.session_id)
            .bind(provisional_revision)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("bind launch capsule", &admission.session_id));
        }
        // The capsule record is replaced with the column, once (§3.1 rule 7).
        launch_capsules::bind_launch_capsule_record_in_tx(
            &mut tx,
            org_id.as_str(),
            &current,
            provisional_revision,
            &admission.launch_capsule,
        )
        .await?;
        let bound = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished after capsule binding"))?;
        ensure_admission_matches(admission, &bound)?;
        tx.commit().await?;
        Ok(bound)
    }

    /// The branches (ownership roots) that an *open* managed obligation names.
    ///
    /// This is the retention guard of a launch-allocated workspace: while the
    /// obligation is not terminal the branch it names is not an abandoned
    /// resource, even when the process that created it (the launcher, or the
    /// daemon that ran `ah branch create`) is gone, because supervision may
    /// still recover the session into it (`specs/Agent-Session-Supervision.md`
    /// SS-2 and section 3.1, rule 7). Tenant-independent on purpose: the
    /// resource reapers that consult it know a branch id, not a tenant. The
    /// local daemon ledger is a single-tenant database; the hosted PostgreSQL
    /// path reads it under its own row-level security.
    pub async fn open_obligation_branch_ids(pool: &AnyPool) -> Result<Vec<String>> {
        let sql = portable(
            pool,
            "SELECT DISTINCT branch_id FROM session_obligations \
             WHERE management_mode = 'managed' AND desired_progress <> 'terminal' \
               AND branch_id IS NOT NULL ORDER BY branch_id",
        )
        .await?;
        sqlx::query(&sql)
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|row| row.try_get::<String, _>("branch_id").map_err(Error::from))
            .collect()
    }

    /// Whether an open managed obligation names `branch_id`
    /// ([`Self::open_obligation_branch_ids`]).
    pub async fn open_obligation_names_branch(pool: &AnyPool, branch_id: &str) -> Result<bool> {
        let sql = portable(
            pool,
            "SELECT 1 AS named FROM session_obligations \
             WHERE management_mode = 'managed' AND desired_progress <> 'terminal' \
               AND branch_id = ? LIMIT 1",
        )
        .await?;
        Ok(sqlx::query(&sql).bind(branch_id).fetch_optional(pool).await?.is_some())
    }

    /// Load the complete activation payload set and private release capability
    /// from one immutable persisted capsule. Open managed obligations are the
    /// only records authorized to acquire lifetime pins.
    async fn payload_pin_plan_in_tx(
        &self,
        org_id: &str,
        tx: &mut Transaction<'_, Any>,
        session_id: &str,
    ) -> Result<PersistedPayloadPinPlan> {
        require_non_empty("session_id", session_id)?;
        let obligation = get_obligation_in_tx(tx, org_id, session_id)
            .await?
            .ok_or_else(|| Error::generic("payload pin plan source obligation does not exist"))?;
        let release_authority = get_payload_release_authority_in_tx(tx, org_id, session_id)
            .await?
            .ok_or_else(|| Error::generic("managed obligation has no payload release authority"))?;
        if obligation.management_mode != ObligationManagementMode::Managed {
            return Err(Error::generic(
                "only a managed obligation may issue an activation payload pin plan",
            ));
        }
        let state = obligation
            .state
            .ok_or_else(|| Error::generic("managed obligation has no checked aggregate state"))?;
        state.validate().map_err(|error| Error::generic(error.to_string()))?;
        if state.desired_progress() == DesiredProgress::Terminal {
            return Err(Error::generic(
                "terminal obligations cannot issue activation payload pin plans",
            ));
        }
        if obligation.payload_pin_state == PayloadPinState::Released {
            return Err(Error::generic(
                "released obligations cannot reacquire activation payload pins",
            ));
        }
        if state.current_execution_epoch() != obligation.execution_epoch {
            return Err(Error::generic(
                "persisted obligation aggregate and execution epoch disagree",
            ));
        }
        let capsule = obligation
            .launch_capsule
            .ok_or_else(|| Error::generic("managed obligation has no persisted launch capsule"))?;
        capsule.validate()?;
        if capsule.runtime_payload != RuntimePayloadClassification::InstalledManaged {
            return Err(Error::generic(
                "development/source runtimes do not acquire activation payload pins",
            ));
        }
        validate_payload_identity_set(&capsule.activation_payloads)?;
        Ok(PersistedPayloadPinPlan {
            obligation_id: obligation.obligation_id,
            obligation_state: state,
            capsule_revision: capsule.revision,
            payloads: capsule.activation_payloads,
            release_authority,
            pin_state: obligation.payload_pin_state,
        })
    }

    /// Pin exactly the activation identities in the persisted launch capsule.
    ///
    /// The private release capability is loaded inside this persistence
    /// boundary. The returned receipt is opaque and must be presented back to
    /// [`Self::start_managed`] before the first allocation effect.
    pub async fn pin_persisted_payloads(
        &self,
        activations: &ActivationStore,
        session_id: &str,
        resolved_payloads: &[ActivationPayloadIdentity],
    ) -> Result<PinnedPayloadReceipt> {
        require_non_empty("session_id", session_id)?;
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(session_id, SessionObligationLifecycleOperation::PinPayloads)
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            session_id,
            SessionObligationLifecycleOperation::PinPayloads,
        )
        .await?;
        let plan = self.payload_pin_plan_in_tx(&org_id, &mut tx, session_id).await?;
        plan.validate_resolved_payloads(resolved_payloads)?;
        // Resolve database time before the first filesystem mutation so every
        // later failure retains already-published open-obligation resources.
        let pin_persisted_at = if plan.pin_state == PayloadPinState::Unpinned {
            Some(db_now_conn(&mut tx).await?)
        } else {
            None
        };
        if let Some(probe) = self.lifecycle_probe.as_ref() {
            probe.payloads_prepublication(session_id).await;
        }
        let receipt = match activations.pin_session_obligation_payloads(
            SessionObligationPayloadPinRequest::new(
                &plan.obligation_id,
                &plan.capsule_revision,
                &plan.obligation_state,
                &plan.payloads,
                &plan.release_authority,
            ),
        ) {
            Ok(receipt) => receipt,
            Err(error) => {
                let rollback = tx.rollback().await.err();
                return Err(self
                    .pin_publication_failure(
                        session_id,
                        Error::generic(error.to_string()),
                        rollback,
                    )
                    .await);
            }
        };
        if let Some(probe) = self.lifecycle_probe.as_ref() {
            probe.payloads_published(session_id).await;
        }

        if let Some(now) = pin_persisted_at {
            let org_bind = uuid_bind(tx.as_mut());
            let sql = portable_conn(
                tx.as_mut(),
                &format!(
                    "UPDATE session_obligations SET payload_pin_state = 'pinned', updated_at = ?, \
                     revision = revision + 1 WHERE org_id = {org_bind} AND session_id = ? \
                     AND management_mode = 'managed' AND desired_progress <> 'terminal' \
                     AND payload_pin_state = 'unpinned'"
                ),
            );
            let persist = sqlx::query(&sql)
                .bind(now)
                .bind(org_id.as_str())
                .bind(session_id)
                .execute(&mut *tx)
                .await;
            match persist {
                Ok(result) if result.rows_affected() == 1 => {}
                Ok(_) => {
                    let primary = cas_lost("persist payload pins", session_id);
                    let rollback = tx.rollback().await.err();
                    return Err(self.pin_publication_failure(session_id, primary, rollback).await);
                }
                Err(error) => {
                    let primary = Error::from(error);
                    let rollback = tx.rollback().await.err();
                    return Err(self.pin_publication_failure(session_id, primary, rollback).await);
                }
            }
        }

        match tx.commit().await {
            Ok(()) => Ok(receipt),
            Err(error) => {
                Err(self.pin_publication_failure(session_id, Error::from(error), None).await)
            }
        }
    }

    /// The admitted open obligation owns every published pin even if SQL
    /// publication failed. Neither definite rejection nor a local transaction
    /// object authorizes filesystem deletion: the server can release its lock
    /// independently, and another pinner may already have adopted the files.
    /// Only exact authorized terminal release may reclaim these resources.
    async fn pin_publication_failure(
        &self,
        session_id: &str,
        primary: Error,
        rollback: Option<sqlx::Error>,
    ) -> Error {
        if let Some(probe) = self.lifecycle_probe.as_ref() {
            probe.pin_publication_failed(session_id).await;
        }
        let primary = match rollback {
            Some(rollback) => Error::generic(format!(
                "{primary}; database rollback also failed: {rollback}"
            )),
            None => primary,
        };
        Error::generic(format!(
            "{primary}; published activation payload references retained until authorized terminal release"
        ))
    }

    /// Structurally enforce planned → allocated → launching → live ordering.
    ///
    /// Every external effect receives a deterministic key. A failure leaves the
    /// last committed phase intact for a later reconciler; it never erases the
    /// obligation or manufactures a terminal outcome.
    pub async fn start_managed<E: StartEffects>(
        &self,
        admission: &NewSessionObligation,
        pinned_payloads: Option<&PinnedPayloadReceipt>,
        effects: &mut E,
    ) -> Result<SessionObligation> {
        self.admit_start(admission).await?;
        let mut row = self.authorize_and_allocate(admission, pinned_payloads, effects).await?;
        if row.desired_progress() != DesiredProgress::Progressing {
            return Err(Error::generic(
                "only a progressing managed obligation may enter the start sequence",
            ));
        }
        let allocation = AllocatedStart {
            execution_id: row
                .allocated_execution_id
                .clone()
                .ok_or_else(|| Error::generic("allocated obligation has no execution id"))?,
            executor_id: row
                .executor_id
                .clone()
                .ok_or_else(|| Error::generic("allocated obligation has no executor id"))?,
            vm_id: row.allocated_vm_id.clone(),
            container_id: row.allocated_container_id.clone(),
        };

        if matches!(
            row.start_phase,
            StartPhase::Allocated | StartPhase::Launching
        ) {
            let (launching, execution) = {
                let spawn_effects = &mut *effects;
                self.authorize_spawn(
                    admission,
                    move |effect_id, allocation, capsule| async move {
                        spawn_effects.spawn(&effect_id, &allocation, &capsule).await
                    },
                )
                .await?
            };
            execution.validate()?;
            if execution.execution_id != allocation.execution_id
                || execution.executor_id != allocation.executor_id
                || execution.vm_id != allocation.vm_id
                || execution.container_id != allocation.container_id
            {
                return Err(Error::generic(
                    "spawn acknowledgement identity does not match the durable allocation intent",
                ));
            }
            effects
                .acknowledge(&start_effect_id(&launching, "acknowledge")?, &execution)
                .await?;
            row = self.mark_live(&launching, &execution).await?;
        }
        Ok(row)
    }

    /// Commit a durable one-shot launch fence after allocation and before an
    /// irreversible spawn or exec-replace operation.
    ///
    /// Repeated issuance returns the same unresolved fence. It never creates a
    /// second nonce for the same execution epoch. The separate consumption CAS
    /// is what prevents two processes holding independently reconstructed
    /// admissions from both spawning.
    pub async fn issue_launch_fence(
        &self,
        admission: &NewSessionObligation,
    ) -> Result<(SessionObligation, LaunchFence)> {
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                &admission.session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            &admission.session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        ensure_admission_matches(admission, &current)?;
        if current.desired_progress() != DesiredProgress::Progressing {
            return Err(Error::generic(
                "only a progressing managed obligation may issue a launch fence",
            ));
        }

        let launching = match current.start_phase {
            StartPhase::Allocated => {
                let effect_id = start_effect_id(&current, "spawn")?;
                // The effect identity is deterministic for provider
                // idempotency, while the fence nonce is an unguessable bearer
                // used to authenticate a narrowly delegated child handoff.
                // Retries read this persisted value rather than minting again.
                let nonce = format!("launch-fence:{}", uuid::Uuid::new_v4().simple());
                let now = db_now_conn(&mut tx).await?;
                let org_bind = uuid_bind(tx.as_mut());
                let sql = portable_conn(
                    tx.as_mut(),
                    &format!(
                        "UPDATE session_obligations SET start_phase = 'launching', \
                         launch_fence_nonce = ?, launch_fence_epoch = ?, \
                         launch_fence_consumed_at = NULL, launch_fence_delegated_at = NULL, \
                         launch_fence_resolved_at = NULL, \
                         launch_fence_resolution = NULL, updated_at = ?, revision = revision + 1 \
                         WHERE org_id = {org_bind} AND session_id = ? \
                           AND desired_progress = 'progressing' AND start_phase = 'allocated' \
                           AND execution_epoch = ? AND revision = ?"
                    ),
                );
                let changed = sqlx::query(&sql)
                    .bind(&nonce)
                    .bind(as_i64(current.execution_epoch, "execution_epoch")?)
                    .bind(&now)
                    .bind(org_id.as_str())
                    .bind(&current.session_id)
                    .bind(as_i64(current.execution_epoch, "execution_epoch")?)
                    .bind(as_i64(current.revision, "revision")?)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if changed != 1 {
                    return Err(cas_lost("issue launch fence", &current.session_id));
                }
                let row = get_obligation_in_tx(&mut tx, org_id.as_str(), &current.session_id)
                    .await?
                    .ok_or_else(|| {
                        Error::generic("obligation vanished after launch-fence issue")
                    })?;
                let fence = row
                    .launch_fence
                    .as_ref()
                    .ok_or_else(|| Error::generic("issued launch fence was not persisted"))?;
                if fence.nonce != nonce || fence.spawn_effect_id != effect_id {
                    return Err(Error::generic(
                        "persisted launch fence does not match its deterministic identity",
                    ));
                }
                row
            }
            StartPhase::Launching => current,
            _ => {
                return Err(Error::generic(
                    "managed launch fence requires a durable allocated or launching phase",
                ));
            }
        };
        let fence = launching
            .launch_fence
            .clone()
            .ok_or_else(|| Error::generic("launching obligation has no durable launch fence"))?;
        if fence.execution_epoch != launching.execution_epoch || !fence.is_outstanding() {
            return Err(Error::generic(
                "launching obligation has a stale or already-resolved launch fence",
            ));
        }
        tx.commit().await?;
        Ok((launching, fence))
    }

    /// Consume a launch fence exactly once. This transaction commits before
    /// the external spawn callback runs, so blocking launchers and exec-replace
    /// paths never retain a database lock for the child lifetime.
    pub async fn consume_launch_fence(
        &self,
        admission: &NewSessionObligation,
        fence: &LaunchFence,
    ) -> Result<SessionObligation> {
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                &admission.session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            &admission.session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        ensure_admission_matches(admission, &current)?;
        let persisted = current
            .launch_fence
            .as_ref()
            .ok_or_else(|| Error::generic("managed launch has no durable launch fence"))?;
        if current.start_phase != StartPhase::Launching
            || current.desired_progress() != DesiredProgress::Progressing
            || persisted.nonce != fence.nonce
            || persisted.execution_epoch != fence.execution_epoch
            || persisted.spawn_effect_id != fence.spawn_effect_id
            || !persisted.is_outstanding()
        {
            return Err(Error::generic(
                "launch fence no longer authorizes this managed execution",
            ));
        }
        if persisted.is_consumed() {
            return Err(Error::generic(
                "launch fence was already consumed; reconcile or adopt before retrying",
            ));
        }

        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET launch_fence_consumed_at = ?, \
                 updated_at = ?, revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? \
                   AND desired_progress = 'progressing' AND start_phase = 'launching' \
                   AND launch_fence_nonce = ? AND launch_fence_epoch = ? \
                   AND launch_fence_consumed_at IS NULL AND launch_fence_resolved_at IS NULL \
                   AND revision = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(&current.session_id)
            .bind(&fence.nonce)
            .bind(as_i64(fence.execution_epoch, "launch_fence_epoch")?)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("consume launch fence", &current.session_id));
        }
        let row = get_obligation_in_tx(&mut tx, org_id.as_str(), &current.session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished after launch-fence consumption"))?;
        tx.commit().await?;
        Ok(row)
    }

    /// Atomically claim a bearer handoff at a delegated child entrypoint.
    ///
    /// The nonce is random and only released after consumption commits. The
    /// child must prove the complete session/epoch/effect tuple before it may
    /// treat the parent launch as its supervision boundary.
    pub async fn claim_delegated_launch(
        &self,
        session_id: &str,
        nonce: &str,
        execution_epoch: u64,
        spawn_effect_id: &str,
    ) -> Result<SessionObligation> {
        require_non_empty("delegated launch session id", session_id)?;
        require_non_empty("delegated launch fence nonce", nonce)?;
        require_non_empty("delegated launch spawn effect id", spawn_effect_id)?;
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .ok_or_else(|| Error::generic("delegated managed launch obligation does not exist"))?;
        let persisted = current.launch_fence.as_ref().ok_or_else(|| {
            Error::generic("delegated managed launch has no durable launch fence")
        })?;
        if current.management_mode != ObligationManagementMode::Managed
            || current.start_phase != StartPhase::Launching
            || current.desired_progress() != DesiredProgress::Progressing
            || persisted.nonce != nonce
            || persisted.execution_epoch != execution_epoch
            || persisted.spawn_effect_id != spawn_effect_id
            || !persisted.is_consumed()
            || persisted.is_delegated()
            || !persisted.is_outstanding()
        {
            return Err(Error::generic(
                "delegated launch token does not match an outstanding consumed launch fence",
            ));
        }
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET launch_fence_delegated_at = ?, \
                 updated_at = ?, revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? \
                   AND desired_progress = 'progressing' AND start_phase = 'launching' \
                   AND launch_fence_nonce = ? AND launch_fence_epoch = ? \
                   AND launch_fence_consumed_at IS NOT NULL \
                   AND launch_fence_delegated_at IS NULL \
                   AND launch_fence_resolved_at IS NULL AND revision = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .bind(nonce)
            .bind(as_i64(execution_epoch, "launch_fence_epoch")?)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("claim delegated launch", session_id));
        }
        let claimed = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished after delegated launch claim"))?;
        tx.commit().await?;
        Ok(claimed)
    }

    /// Publish the stable process/substrate identity returned by a spawn seam
    /// and resolve the exact consumed launch fence as live.
    ///
    /// The identity must preserve the durable allocation tuple. A stale,
    /// unconsumed, already-resolved, or differently bound fence fails closed,
    /// so a late spawn acknowledgement cannot revive a terminal or superseded
    /// execution epoch.
    pub async fn acknowledge_launch_live(
        &self,
        admission: &NewSessionObligation,
        fence: &LaunchFence,
        identity: &ExecutionIdentity,
    ) -> Result<SessionObligation> {
        identity.validate()?;
        let current = self
            .get(&admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        ensure_admission_matches(admission, &current)?;
        let persisted = current
            .launch_fence
            .as_ref()
            .ok_or_else(|| Error::generic("managed launch has no durable launch fence"))?;
        if current.start_phase != StartPhase::Launching
            || current.desired_progress() != DesiredProgress::Progressing
            || persisted.nonce != fence.nonce
            || persisted.execution_epoch != fence.execution_epoch
            || persisted.spawn_effect_id != fence.spawn_effect_id
            || !persisted.is_consumed()
            || !persisted.is_outstanding()
        {
            return Err(Error::generic(
                "launch fence no longer accepts this live execution identity",
            ));
        }
        if current.allocated_execution_id.as_deref() != Some(identity.execution_id.as_str())
            || current.executor_id.as_deref() != Some(identity.executor_id.as_str())
            || current.allocated_vm_id != identity.vm_id
            || current.allocated_container_id != identity.container_id
        {
            return Err(Error::generic(
                "spawn acknowledgement identity does not match the durable allocation intent",
            ));
        }
        self.mark_live(&current, identity).await
    }

    /// Resolve an outstanding fence only with evidence bound to its execution
    /// epoch. This does not manufacture terminal state; it merely removes the
    /// ambiguity that otherwise makes terminal publication fail closed.
    pub async fn resolve_launch_fence_absent(
        &self,
        admission: &NewSessionObligation,
        fence: &LaunchFence,
        proof: &LaunchFenceAbsenceProof,
    ) -> Result<SessionObligation> {
        if proof.execution_epoch != fence.execution_epoch {
            return Err(Error::generic(
                "launch-fence absence proof targets a different execution epoch",
            ));
        }
        self.resolve_fence_absent(&admission.session_id, Some((admission, fence)), proof)
            .await?
            .ok_or_else(|| Error::generic("launch fence no longer accepts this absence proof"))
    }

    /// Resolve the session's own outstanding launch fence as absent, for a
    /// caller that observed the fenced execution end but does not hold the
    /// launch's admission record: the REST executor, which reaped the launcher
    /// it spawned under that fence (Task-Completion-Criteria.md TCC-AREQ6).
    /// The proof must name the fence's execution epoch. Returns `None` when
    /// the obligation has no outstanding fence (nothing to resolve).
    ///
    /// On hosts where the launch publishes no live identity (macOS and
    /// Windows until milestones M4m and M4w) a consumed fence stays
    /// outstanding for the whole execution, and `commit_terminal` refuses
    /// every terminal record while it does; this is how such an execution's
    /// observed end clears it.
    pub async fn resolve_current_launch_fence_absent(
        &self,
        session_id: &str,
        proof: &LaunchFenceAbsenceProof,
    ) -> Result<Option<SessionObligation>> {
        self.resolve_fence_absent(session_id, None, proof).await
    }

    /// The shared body of the two fence resolutions: `expected` is the
    /// admission and fence the caller holds, or `None` to resolve whatever
    /// fence the row records. `Ok(None)` when no outstanding fence matches.
    async fn resolve_fence_absent(
        &self,
        session_id: &str,
        expected: Option<(&NewSessionObligation, &LaunchFence)>,
        proof: &LaunchFenceAbsenceProof,
    ) -> Result<Option<SessionObligation>> {
        require_non_empty("launch-fence absence evidence kind", &proof.evidence_kind)?;
        require_non_empty(
            "launch-fence absence evidence identity",
            &proof.evidence_identity,
        )?;
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        if let Some((admission, _)) = expected {
            ensure_admission_matches(admission, &current)?;
        }
        let Some(persisted) = current.launch_fence.clone() else {
            return match expected {
                Some(_) => Err(Error::generic("managed launch has no durable launch fence")),
                None => Ok(None),
            };
        };
        let fence = match expected {
            Some((_, fence)) => fence.clone(),
            None => persisted.clone(),
        };
        if current.start_phase != StartPhase::Launching
            || persisted.nonce != fence.nonce
            || persisted.execution_epoch != fence.execution_epoch
            || persisted.spawn_effect_id != fence.spawn_effect_id
            || !persisted.is_outstanding()
        {
            return match expected {
                Some(_) => Err(Error::generic(
                    "launch fence no longer accepts this absence proof",
                )),
                None => Ok(None),
            };
        }
        if proof.execution_epoch != fence.execution_epoch {
            return Err(Error::generic(
                "launch-fence absence proof targets a different execution epoch",
            ));
        }

        let now = db_now_conn(&mut tx).await?;
        let resolution = serde_json::to_string(proof)?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET launch_fence_resolved_at = ?, \
                 launch_fence_resolution = ?, observed_execution = 'absent', \
                 updated_at = ?, revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? \
                   AND start_phase = 'launching' AND launch_fence_nonce = ? \
                   AND launch_fence_epoch = ? AND launch_fence_resolved_at IS NULL \
                   AND revision = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(&resolution)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(&current.session_id)
            .bind(&fence.nonce)
            .bind(as_i64(fence.execution_epoch, "launch_fence_epoch")?)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("resolve launch fence absent", &current.session_id));
        }
        let row = get_obligation_in_tx(&mut tx, org_id.as_str(), &current.session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished after launch-fence resolution"))?;
        tx.commit().await?;
        Ok(Some(row))
    }

    /// Run a third-party spawn only after a one-shot launch fence is durably
    /// issued and consumed. A callback failure deliberately leaves the row in
    /// `launching` with a consumed outstanding fence for later reconciliation.
    pub async fn authorize_spawn<T, F, Fut>(
        &self,
        admission: &NewSessionObligation,
        spawn: F,
    ) -> Result<(SessionObligation, T)>
    where
        F: FnOnce(String, AllocatedStart, RedactedLaunchCapsule) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let (_, fence) = self.issue_launch_fence(admission).await?;
        let launching = self.consume_launch_fence(admission, &fence).await?;
        let allocation = AllocatedStart {
            execution_id: launching
                .allocated_execution_id
                .clone()
                .ok_or_else(|| Error::generic("allocated obligation has no execution id"))?,
            executor_id: launching
                .executor_id
                .clone()
                .ok_or_else(|| Error::generic("allocated obligation has no executor id"))?,
            vm_id: launching.allocated_vm_id.clone(),
            container_id: launching.allocated_container_id.clone(),
        };
        allocation.validate()?;
        let output = spawn(
            fence.spawn_effect_id,
            allocation,
            admission.launch_capsule.clone(),
        )
        .await?;
        Ok((launching, output))
    }

    /// Run first allocation through the durable one-shot allocation fence.
    async fn authorize_and_allocate<E: StartEffects>(
        &self,
        admission: &NewSessionObligation,
        pinned_payloads: Option<&PinnedPayloadReceipt>,
        effects: &mut E,
    ) -> Result<SessionObligation> {
        let (row, _) = self
            .authorize_first_allocation(admission, pinned_payloads, |effect_id| async move {
                effects.allocate(&effect_id).await.map(|allocation| (allocation, ()))
            })
            .await?;
        Ok(row)
    }

    /// Commit an `allocating` reservation before exposing allocation authority.
    ///
    /// Repeated issuance returns the same unresolved reservation. An already
    /// completed allocation returns `None`, allowing callers to resume the
    /// later launch phases without invoking the allocator again.
    pub async fn issue_allocation_fence(
        &self,
        admission: &NewSessionObligation,
        pinned_payloads: Option<&PinnedPayloadReceipt>,
    ) -> Result<(SessionObligation, Option<AllocationFence>)> {
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                &admission.session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            &admission.session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        ensure_admission_matches(admission, &current)?;
        if current.desired_progress() != DesiredProgress::Progressing {
            return Err(Error::generic(
                "only a progressing managed obligation may authorize allocation",
            ));
        }
        let runtime_payload = &current
            .launch_capsule
            .as_ref()
            .ok_or_else(|| Error::generic("managed obligation has no launch capsule"))?
            .runtime_payload;
        match runtime_payload {
            RuntimePayloadClassification::InstalledManaged => {
                let plan =
                    self.payload_pin_plan_in_tx(&org_id, &mut tx, &admission.session_id).await?;
                if plan.pin_state != PayloadPinState::Pinned {
                    return Err(Error::generic(
                        "activation payload pins are not durably committed for this obligation",
                    ));
                }
                if !pinned_payloads.is_some_and(|receipt| {
                    receipt.validates_persisted_binding(
                        &plan.obligation_id,
                        &plan.obligation_state,
                        &plan.capsule_revision,
                        &plan.payloads,
                        &plan.release_authority,
                    )
                }) {
                    return Err(Error::generic(
                        "activation payload receipt does not match the persisted launch capsule",
                    ));
                }
            }
            RuntimePayloadClassification::DevelopmentSource { .. } => {
                if current.payload_pin_state != PayloadPinState::NotRequired
                    || pinned_payloads.is_some()
                {
                    return Err(Error::generic(
                        "development/source launch must not carry activation payload pins",
                    ));
                }
            }
        }

        let allocating = match current.start_phase {
            StartPhase::Planned => {
                if let Some(previous) = current.allocation_fence.as_ref() {
                    if previous.is_outstanding() {
                        return Err(Error::generic(
                            "planned obligation has an outstanding allocation fence",
                        ));
                    }
                    if previous.execution_epoch >= current.execution_epoch {
                        return Err(Error::generic(
                            "resolved allocation fence requires a newer recovery epoch before retry",
                        ));
                    }
                }
                let nonce = format!("allocation-fence:{}", uuid::Uuid::new_v4().simple());
                let now = db_now_conn(&mut tx).await?;
                let org_bind = uuid_bind(tx.as_mut());
                let sql = portable_conn(
                    tx.as_mut(),
                    &format!(
                        "UPDATE session_obligations SET start_phase = 'allocating', \
                         allocation_fence_nonce = ?, allocation_fence_epoch = ?, \
                         allocation_fence_consumed_at = NULL, \
                         allocation_fence_resolved_at = NULL, allocation_fence_resolution = NULL, \
                         updated_at = ?, revision = revision + 1 \
                         WHERE org_id = {org_bind} AND session_id = ? \
                           AND desired_progress = 'progressing' AND start_phase = 'planned' \
                           AND execution_epoch = ? AND revision = ?"
                    ),
                );
                let changed = sqlx::query(&sql)
                    .bind(&nonce)
                    .bind(as_i64(current.execution_epoch, "allocation_fence_epoch")?)
                    .bind(&now)
                    .bind(org_id.as_str())
                    .bind(&current.session_id)
                    .bind(as_i64(current.execution_epoch, "execution_epoch")?)
                    .bind(as_i64(current.revision, "revision")?)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if changed != 1 {
                    return Err(cas_lost("issue allocation fence", &current.session_id));
                }
                get_obligation_in_tx(&mut tx, org_id.as_str(), &current.session_id)
                    .await?
                    .ok_or_else(|| {
                        Error::generic("obligation vanished after allocation-fence issue")
                    })?
            }
            StartPhase::Allocating => current,
            StartPhase::Allocated | StartPhase::Launching | StartPhase::Live => {
                tx.commit().await?;
                return Ok((current, None));
            }
        };
        let fence = allocating.allocation_fence.clone().ok_or_else(|| {
            Error::generic("allocating obligation has no durable allocation fence")
        })?;
        if fence.execution_epoch != allocating.execution_epoch || !fence.is_outstanding() {
            return Err(Error::generic(
                "allocating obligation has a stale or already-resolved allocation fence",
            ));
        }
        tx.commit().await?;
        Ok((allocating, Some(fence)))
    }

    /// Consume an allocation reservation exactly once. This commit is the last
    /// database action before the caller is allowed to invoke the allocator.
    pub async fn consume_allocation_fence(
        &self,
        admission: &NewSessionObligation,
        fence: &AllocationFence,
    ) -> Result<SessionObligation> {
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                &admission.session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            &admission.session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        ensure_admission_matches(admission, &current)?;
        let persisted = current
            .allocation_fence
            .as_ref()
            .ok_or_else(|| Error::generic("managed launch has no durable allocation fence"))?;
        if current.start_phase != StartPhase::Allocating
            || current.desired_progress() != DesiredProgress::Progressing
            || persisted.nonce != fence.nonce
            || persisted.execution_epoch != fence.execution_epoch
            || persisted.allocation_effect_id != fence.allocation_effect_id
            || !persisted.is_outstanding()
        {
            return Err(Error::generic(
                "allocation fence no longer authorizes this managed execution",
            ));
        }
        if persisted.is_consumed() {
            return Err(Error::generic(
                "allocation fence was already consumed; reconcile before retrying",
            ));
        }

        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET allocation_fence_consumed_at = ?, \
                 updated_at = ?, revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? \
                   AND desired_progress = 'progressing' AND start_phase = 'allocating' \
                   AND allocation_fence_nonce = ? AND allocation_fence_epoch = ? \
                   AND allocation_fence_consumed_at IS NULL \
                   AND allocation_fence_resolved_at IS NULL AND revision = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(&current.session_id)
            .bind(&fence.nonce)
            .bind(as_i64(fence.execution_epoch, "allocation_fence_epoch")?)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("consume allocation fence", &current.session_id));
        }
        let row = get_obligation_in_tx(&mut tx, org_id.as_str(), &current.session_id)
            .await?
            .ok_or_else(|| {
                Error::generic("obligation vanished after allocation-fence consumption")
            })?;
        tx.commit().await?;
        Ok(row)
    }

    /// Persist the allocator's stable identity and resolve its exact fence.
    pub async fn acknowledge_allocation(
        &self,
        admission: &NewSessionObligation,
        fence: &AllocationFence,
        allocation: &AllocatedStart,
    ) -> Result<SessionObligation> {
        allocation.validate()?;
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                &admission.session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            &admission.session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        ensure_admission_matches(admission, &current)?;
        let persisted = current
            .allocation_fence
            .as_ref()
            .ok_or_else(|| Error::generic("managed launch has no durable allocation fence"))?;
        if current.start_phase != StartPhase::Allocating
            || current.desired_progress() != DesiredProgress::Progressing
            || current.execution_epoch != fence.execution_epoch
            || persisted.nonce != fence.nonce
            || persisted.execution_epoch != fence.execution_epoch
            || persisted.allocation_effect_id != fence.allocation_effect_id
            || !persisted.is_consumed()
            || !persisted.is_outstanding()
        {
            return Err(Error::generic(
                "allocation fence no longer accepts this allocation identity",
            ));
        }
        let row =
            mark_allocated_in_tx(&mut tx, org_id.as_str(), &current, fence, allocation).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Resolve an ambiguous allocation only from independently obtained
    /// no-effect evidence. Ordinary callback errors deliberately cannot call
    /// this API because they carry no such proof.
    pub async fn resolve_allocation_fence_absent(
        &self,
        admission: &NewSessionObligation,
        fence: &AllocationFence,
        proof: &AllocationFenceAbsenceProof,
    ) -> Result<SessionObligation> {
        if proof.execution_epoch != fence.execution_epoch {
            return Err(Error::generic(
                "allocation-fence absence proof targets a different execution epoch",
            ));
        }
        require_non_empty(
            "allocation-fence absence evidence kind",
            &proof.evidence_kind,
        )?;
        require_non_empty(
            "allocation-fence absence evidence identity",
            &proof.evidence_identity,
        )?;
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                &admission.session_id,
                SessionObligationLifecycleOperation::AuthorizeStart,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            &admission.session_id,
            SessionObligationLifecycleOperation::AuthorizeStart,
        )
        .await?;
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), &admission.session_id)
            .await?
            .ok_or_else(|| Error::generic("managed launch obligation does not exist"))?;
        ensure_admission_matches(admission, &current)?;
        let persisted = current
            .allocation_fence
            .as_ref()
            .ok_or_else(|| Error::generic("managed launch has no durable allocation fence"))?;
        if current.start_phase != StartPhase::Allocating
            || current.execution_epoch != fence.execution_epoch
            || persisted.nonce != fence.nonce
            || persisted.execution_epoch != fence.execution_epoch
            || persisted.allocation_effect_id != fence.allocation_effect_id
            || !persisted.is_outstanding()
        {
            return Err(Error::generic(
                "allocation fence no longer accepts this absence proof",
            ));
        }
        let now = db_now_conn(&mut tx).await?;
        let resolution = serde_json::to_string(proof)?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET start_phase = 'planned', \
                 allocation_fence_resolved_at = ?, allocation_fence_resolution = ?, \
                 observed_execution = 'absent', updated_at = ?, revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? \
                   AND start_phase = 'allocating' AND execution_epoch = ? \
                   AND allocation_fence_nonce = ? AND allocation_fence_epoch = ? \
                   AND allocation_fence_resolved_at IS NULL AND revision = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(&resolution)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(&current.session_id)
            .bind(as_i64(current.execution_epoch, "execution_epoch")?)
            .bind(&fence.nonce)
            .bind(as_i64(fence.execution_epoch, "allocation_fence_epoch")?)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost(
                "resolve allocation fence absent",
                &current.session_id,
            ));
        }
        let row = get_obligation_in_tx(&mut tx, org_id.as_str(), &current.session_id)
            .await?
            .ok_or_else(|| {
                Error::generic("obligation vanished after allocation-fence resolution")
            })?;
        tx.commit().await?;
        Ok(row)
    }

    /// Invoke the external allocator only after its reservation is durably
    /// issued and consumed. The callback runs without a database transaction.
    /// `None` means a prior attempt already committed the allocation.
    pub async fn authorize_first_allocation<T, F, Fut>(
        &self,
        admission: &NewSessionObligation,
        pinned_payloads: Option<&PinnedPayloadReceipt>,
        allocate: F,
    ) -> Result<(SessionObligation, Option<T>)>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<(AllocatedStart, T)>>,
    {
        let (current, fence) = self.issue_allocation_fence(admission, pinned_payloads).await?;
        let Some(fence) = fence else {
            return Ok((current, None));
        };
        self.consume_allocation_fence(admission, &fence).await?;
        let (allocation, output) = allocate(fence.allocation_effect_id.clone()).await?;
        let row = self.acknowledge_allocation(admission, &fence, &allocation).await?;
        Ok((row, Some(output)))
    }

    /// Release payload pins only after loading an authoritative terminal row.
    ///
    /// No caller-supplied aggregate or terminal proof participates in this
    /// decision. Missing filesystem pins remain an idempotent success so a
    /// freshly opened store can recover a release interrupted by a crash.
    pub async fn release_terminal_payloads(
        &self,
        activations: &ActivationStore,
        session_id: &str,
    ) -> Result<usize> {
        require_non_empty("session_id", session_id)?;
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                session_id,
                SessionObligationLifecycleOperation::ReleasePayloads,
            )
            .await?;
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            session_id,
            SessionObligationLifecycleOperation::ReleasePayloads,
        )
        .await?;
        let obligation = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .ok_or_else(|| Error::generic("payload release source obligation does not exist"))?;
        let release_authority =
            get_payload_release_authority_in_tx(&mut tx, org_id.as_str(), session_id)
                .await?
                .ok_or_else(|| {
                    Error::generic("managed obligation has no payload release authority")
                })?;
        if obligation.management_mode != ObligationManagementMode::Managed {
            return Err(Error::generic(
                "only a managed obligation may release activation payload pins",
            ));
        }
        let state = obligation
            .state
            .ok_or_else(|| Error::generic("managed obligation has no checked aggregate state"))?;
        state.validate().map_err(|error| Error::generic(error.to_string()))?;
        if state.desired_progress() != DesiredProgress::Terminal
            || state.terminal_evidence().is_none()
        {
            return Err(Error::generic(
                "activation payload pins remain held until persisted terminal evidence exists",
            ));
        }
        let capsule = obligation
            .launch_capsule
            .ok_or_else(|| Error::generic("managed obligation has no persisted launch capsule"))?;
        capsule.validate()?;
        if obligation.payload_pin_state == PayloadPinState::NotRequired {
            if !matches!(
                capsule.runtime_payload,
                RuntimePayloadClassification::DevelopmentSource { .. }
            ) {
                return Err(Error::generic(
                    "only a development/source runtime may omit payload pins",
                ));
            }
            tx.commit().await?;
            return Ok(0);
        }
        let removed = activations
            .release_authorized_session_obligation_payloads(
                AuthorizedSessionObligationPayloadRelease::new(
                    &obligation.obligation_id,
                    &obligation.session_id,
                    &capsule.revision,
                    &capsule.activation_payloads,
                    &release_authority,
                ),
            )
            .map_err(|error| Error::generic(error.to_string()))?;
        // Released SQL state does not prove every filesystem effect survived:
        // retries still reconcile the immutable terminal fence and owned pins.
        if obligation.payload_pin_state == PayloadPinState::Released {
            tx.commit().await?;
            return Ok(removed);
        }
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET payload_pin_state = 'released', updated_at = ?, \
                 revision = revision + 1 WHERE org_id = {org_bind} AND session_id = ? \
                 AND management_mode = 'managed' AND desired_progress = 'terminal' \
                 AND payload_pin_state <> 'released'"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("persist payload release", session_id));
        }
        tx.commit().await?;
        Ok(removed)
    }

    async fn mark_live(
        &self,
        current: &SessionObligation,
        identity: &ExecutionIdentity,
    ) -> Result<SessionObligation> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET start_phase = 'live', observed_execution = 'live', \
             execution_id = ?, runner_manifest_id = ?, native_execution_id = ?, process_id = ?, process_birth_identity = ?, \
             unix_process_group_id = ?, unix_cgroup_id = ?, vm_id = ?, container_id = ?, \
             windows_creation_time = ?, windows_job_object_id = ?, executor_id = ?, \
             daemon_boot_id = ?, host_boot_id = ?, execution_started_at = ?, \
             latest_heartbeat_at = ?, launch_fence_resolved_at = ?, \
             launch_fence_resolution = 'live', updated_at = ?, revision = revision + 1 \
             WHERE org_id = {org_bind} AND session_id = ? AND start_phase = 'launching' AND revision = ? \
               AND desired_progress <> 'terminal' AND launch_fence_consumed_at IS NOT NULL \
               AND launch_fence_resolved_at IS NULL"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&identity.execution_id)
            .bind(&identity.runner_manifest_id)
            .bind(&identity.native_execution_id)
            .bind(identity.process_id)
            .bind(&identity.process_birth_identity)
            .bind(identity.unix_process_group_id)
            .bind(&identity.unix_cgroup_id)
            .bind(&identity.vm_id)
            .bind(&identity.container_id)
            .bind(&identity.windows_creation_time)
            .bind(&identity.windows_job_object_id)
            .bind(&identity.executor_id)
            .bind(&identity.daemon_boot_id)
            .bind(&identity.host_boot_id)
            .bind(&identity.execution_started_at)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(&current.session_id)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("mark execution live", &current.session_id));
        }
        let row = get_obligation_in_tx(&mut tx, org_id.as_str(), &current.session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished after live acknowledgement"))?;
        tx.commit().await?;
        Ok(row)
    }

    /// Store a runner's report (a heartbeat or its end record) as the
    /// obligation's latest (Agent Session Supervision §3.3, operator decision
    /// 2026-11-25): `latest_heartbeat_json`, with `latest_heartbeat_at` set to
    /// the database time it arrived.
    ///
    /// Only a report of the obligation's current execution epoch is stored,
    /// for an obligation that is not terminal, and an `ended` report is never
    /// replaced by a heartbeat of its epoch
    /// ([`RunnerReport::may_replace`]). Storing changes neither `revision`
    /// nor the observed state: a report is evidence for reconciliation, not a
    /// transition, and a heartbeat every five seconds must not make a
    /// concurrent claim's compare-and-swap fail. The update is itself
    /// conditioned on the epoch and on the report it replaces, so a claim
    /// that advanced the epoch in between wins. On SQLite the transaction
    /// takes the write lock before it reads, so a concurrent writer is waited
    /// out on the busy timeout rather than failing the store.
    ///
    /// # Errors
    ///
    /// An invalid report, a database error (a busy ledger that outlasted the
    /// busy timeout is [`Error::is_busy`]), or a lost race with another
    /// writer of the same column.
    pub async fn record_runner_report(
        &self,
        report: &RunnerReport,
    ) -> Result<RunnerReportRecording> {
        self.record_runner_report_aged(report, std::time::Duration::ZERO).await
    }

    /// [`Self::record_runner_report`] for a report that arrived `age` ago: the
    /// arrival time stored is the database time `age` before now, so a report
    /// the daemon held in memory and writes later (at its shutdown) is stored
    /// with the time it was seen, not the time it is written
    /// (`specs/Agent-Session-Supervision.md` §3.3 rule 3).
    ///
    /// # Errors
    ///
    /// As [`Self::record_runner_report`].
    pub async fn record_runner_report_aged(
        &self,
        report: &RunnerReport,
        age: std::time::Duration,
    ) -> Result<RunnerReportRecording> {
        let age_secs = age.as_secs() + u64::from(age.subsec_nanos() > 0);
        let json = report.to_json().map_err(|error| Error::generic(error.to_string()))?;
        let Some(epoch) = report.execution_epoch else {
            return Ok(RunnerReportRecording::NoEpoch);
        };
        let epoch = as_i64(epoch, "execution_epoch")?;
        if report.kind == RunnerReportKind::Heartbeat {
            // A stored report that is not valid JSON makes the statement's
            // JSON functions fail: the slow path below replaces it.
            match self.store_heartbeat_in_one_statement(report, &json, epoch, age_secs).await {
                Ok(true) => return Ok(RunnerReportRecording::Stored),
                Ok(false) => {}
                Err(error) => {
                    tracing::debug!(
                        session_id = %report.session_id,
                        %error,
                        "the heartbeat's one-statement store failed; storing it the long way"
                    );
                }
            }
        }
        let (org_id, mut tx) = self.begin_operation().await?;
        // On SQLite, take the write lock before the read. The write below is
        // conditional on what this transaction reads, and a WAL transaction
        // that has read cannot wait for the write lock: when another writer
        // commits between its read and its write, SQLite fails the write at
        // once with SQLITE_BUSY_SNAPSHOT (517), whatever the busy timeout,
        // and the report would be lost. A write as the first statement waits
        // on the busy timeout with a fresh snapshot, as `BEGIN IMMEDIATE`
        // would (<https://www.sqlite.org/rescode.html#busy_snapshot>). The
        // lock is a no-op update of the obligation row
        // (`lock_obligation_in_tx`), which changes neither `revision` nor the
        // observed state, so storing a report still never makes a
        // concurrent claim's compare-and-swap fail. PostgreSQL keeps its
        // behaviour: READ COMMITTED re-reads the row the conditional update
        // targets, so a concurrent commit cannot fail it this way.
        if !conn_is_postgres(tx.as_mut())
            && !lock_obligation_in_tx(&mut tx, org_id.as_str(), &report.session_id).await?
        {
            tx.commit().await?;
            return Ok(RunnerReportRecording::NoObligation);
        }
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT execution_epoch, desired_progress, latest_heartbeat_json \
                 FROM session_obligations WHERE org_id = {org_bind} AND session_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id.as_str())
            .bind(&report.session_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(RunnerReportRecording::NoObligation);
        };
        if let Some(probe) = self.lifecycle_probe.as_ref() {
            probe.runner_report_read(&report.session_id).await;
        }
        let current: i64 = row.try_get("execution_epoch")?;
        let desired: String = row.try_get("desired_progress")?;
        let stored: Option<String> = row.try_get("latest_heartbeat_json")?;
        let verdict = if desired == "terminal" {
            Some(RunnerReportRecording::Terminal)
        } else if current != epoch {
            Some(RunnerReportRecording::OtherEpoch {
                current: as_u64(current, "execution_epoch")?,
            })
        } else if stored.as_deref() == Some(json.as_str()) {
            Some(RunnerReportRecording::Unchanged)
        } else if stored
            .as_deref()
            .and_then(|text| RunnerReport::from_json(text.as_bytes()).ok())
            .is_some_and(|kept| !report.may_replace(&kept))
        {
            Some(RunnerReportRecording::EndAlreadyRecorded)
        } else {
            None
        };
        if let Some(verdict) = verdict {
            tx.commit().await?;
            return Ok(verdict);
        }
        let now = db_now_plus_conn(&mut tx, -i64::try_from(age_secs).unwrap_or(0)).await?;
        let replaced = if stored.is_some() {
            "latest_heartbeat_json = ?"
        } else {
            "latest_heartbeat_json IS NULL"
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET latest_heartbeat_json = ?, \
                 latest_heartbeat_at = ? WHERE org_id = {org_bind} AND session_id = ? \
                 AND execution_epoch = ? AND desired_progress <> 'terminal' AND {replaced}"
            ),
        );
        let mut update = sqlx::query(&sql)
            .bind(&json)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(&report.session_id)
            .bind(epoch);
        if let Some(stored) = &stored {
            update = update.bind(stored);
        }
        let changed = update.execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            return Err(cas_lost("record runner report", &report.session_id));
        }
        tx.commit().await?;
        Ok(RunnerReportRecording::Stored)
    }

    /// Record that the daemon whose boot id is `adoption.adopting_daemon_boot_id`
    /// adopted the surviving execution the obligation published (Agent
    /// Session Supervision §4, operator decision 2026-12-06, requirement 3):
    /// the obligation's `daemon_boot_id` becomes the adopting daemon's and
    /// the `execution_adopted` record (§10.1, `adoption.event_kind` with its
    /// JSON `adoption.event_payload`) is appended to the session's durable
    /// events, in one transaction, so both are present or neither is.
    ///
    /// The update is conditioned on the execution the caller validated: the
    /// obligation's current epoch, its published process id and birth
    /// identity, and an obligation that is not terminal. Neither the epoch
    /// nor the execution identity changes (§5: the same current-epoch
    /// execution is adopted, not replaced); `revision` advances, since the
    /// owning daemon is part of the row's state a compare-and-swap reads.
    /// Returns the appended event's sequence number.
    ///
    /// # Errors
    ///
    /// The obligation no longer names that execution (another claim advanced
    /// it, or it became terminal), or a database error; in both cases nothing
    /// is written.
    pub async fn record_execution_adopted(&self, adoption: &ExecutionAdoption<'_>) -> Result<i64> {
        require_non_empty("adopting_daemon_boot_id", adoption.adopting_daemon_boot_id)?;
        require_non_empty("event_kind", adoption.event_kind)?;
        let epoch = as_i64(adoption.execution_epoch, "execution_epoch")?;
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let update = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET daemon_boot_id = ?, updated_at = ?, \
                 revision = revision + 1 WHERE org_id = {org_bind} AND session_id = ? \
                 AND execution_epoch = ? AND process_id = ? AND process_birth_identity = ? \
                 AND desired_progress <> 'terminal'"
            ),
        );
        let changed = sqlx::query(&update)
            .bind(adoption.adopting_daemon_boot_id)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(adoption.session_id)
            .bind(epoch)
            .bind(adoption.process_id)
            .bind(adoption.process_birth_identity)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "the obligation of session {} no longer names the adopted execution \
                 (epoch {}, process {} {})",
                adoption.session_id,
                adoption.execution_epoch,
                adoption.process_id,
                adoption.process_birth_identity
            )));
        }
        // The next number of the session's durable event stream, in this
        // transaction: on SQLite the update above already holds the write
        // lock; on PostgreSQL a concurrent append that takes the same number
        // fails the `(session_id, seq)` key, and this whole adoption with it.
        let next_sql = portable_conn(
            tx.as_mut(),
            "SELECT COALESCE(MAX(seq), 0) + 1 AS next FROM session_events WHERE session_id = ?",
        );
        let seq: i64 = sqlx::query(&next_sql)
            .bind(adoption.session_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get("next")?;
        let insert = portable_conn(
            tx.as_mut(),
            "INSERT INTO session_events (session_id, seq, kind, payload, created_at) \
             VALUES (?, ?, ?, ?, ?)",
        );
        sqlx::query(&insert)
            .bind(adoption.session_id)
            .bind(seq)
            .bind(adoption.event_kind)
            .bind(adoption.event_payload)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        // The workspace feed's session producer, as every durable append
        // runs it (EP17).
        crate::workspace_feed::mirror_session_event(
            &mut tx,
            adoption.session_id,
            seq,
            adoption.event_kind,
            Some(adoption.event_payload),
            &now,
        )
        .await?;
        tx.commit().await?;
        Ok(seq)
    }

    /// The common case of [`Self::record_runner_report`], at one write
    /// statement (RA-M4 follow-up): a heartbeat of the obligation's current
    /// epoch, for a non-terminal obligation that holds no `ended` report of
    /// that epoch and not this very report, replaces the stored one. Every
    /// condition is in the `UPDATE`, so it is atomic without reading the row
    /// first, and the tenant's spelling is matched by the row's own
    /// (`session_id` is unique) instead of looked up in every table that
    /// holds one. `false`: nothing was updated, and the caller classifies why
    /// (another epoch, a terminal obligation, an end record, a repeat, no
    /// row) as before.
    async fn store_heartbeat_in_one_statement(
        &self,
        report: &RunnerReport,
        json: &str,
        epoch: i64,
        age_secs: u64,
    ) -> Result<bool> {
        let namespace = EffectNamespace::new(self.tenant.org_id().as_str())?;
        let (mut tx, forms) = {
            let canonical = namespace.0.hyphenated().to_string();
            let forms = [
                canonical.clone(),
                namespace.0.simple().to_string(),
                namespace.0.braced().to_string(),
                namespace.0.urn().to_string(),
            ];
            let tx = if let Some(database) = self.database.as_ref() {
                database.begin_tenant_tx(canonical.as_str()).await?
            } else {
                self.pool.begin().await?
            };
            (tx, forms)
        };
        let postgres = conn_is_postgres(tx.as_mut());
        let (now, kind_of_stored, epoch_of_stored) = if postgres {
            (
                format!(
                    "to_char(((transaction_timestamp() - interval '{age_secs} seconds') \
                     AT TIME ZONE 'UTC'), 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')"
                ),
                "(latest_heartbeat_json::json->>'kind')",
                "(latest_heartbeat_json::json->>'execution_epoch')",
            )
        } else {
            (
                format!("strftime('%Y-%m-%dT%H:%M:%fZ','now','-{age_secs} seconds')"),
                "json_extract(latest_heartbeat_json, '$.kind')",
                "json_extract(latest_heartbeat_json, '$.execution_epoch')",
            )
        };
        let org = if postgres {
            "org_id = CAST(? AS UUID)"
        } else {
            "lower(org_id) IN (?, ?, ?, ?)"
        };
        let epoch_text = epoch.to_string();
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET latest_heartbeat_json = ?, \
                 latest_heartbeat_at = {now} \
                 WHERE session_id = ? AND {org} AND execution_epoch = ? \
                 AND desired_progress <> 'terminal' \
                 AND (latest_heartbeat_json IS NULL OR (latest_heartbeat_json <> ? \
                      AND (COALESCE({kind_of_stored}, '') <> 'ended' \
                           OR CAST(COALESCE({epoch_of_stored}, '-1') AS TEXT) <> ?)))"
            ),
        );
        let mut update = sqlx::query(&sql).bind(json).bind(&report.session_id);
        update = if postgres {
            update.bind(forms[0].clone())
        } else {
            update.bind(&forms[0]).bind(&forms[1]).bind(&forms[2]).bind(&forms[3])
        };
        let changed = update
            .bind(epoch)
            .bind(json)
            .bind(&epoch_text)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(changed == 1)
    }

    /// The latest runner report stored for `session_id`
    /// ([`Self::record_runner_report`]) and when it arrived; `None` when there
    /// is no obligation or no report.
    ///
    /// # Errors
    ///
    /// A database error, or a stored report that no longer reads as one.
    pub async fn latest_runner_report(
        &self,
        session_id: &str,
    ) -> Result<Option<(RunnerReport, Option<String>)>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT latest_heartbeat_json, latest_heartbeat_at FROM session_obligations \
                 WHERE org_id = {org_bind} AND session_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id.as_str())
            .bind(session_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let text: Option<String> = row.try_get("latest_heartbeat_json")?;
        let at: Option<String> = row.try_get("latest_heartbeat_at")?;
        text.map(|text| {
            RunnerReport::from_json(text.as_bytes())
                .map(|report| (report, at))
                .map_err(|error| Error::generic(error.to_string()))
        })
        .transpose()
    }

    /// The mechanism that paused `session_id` (`cgroup-freeze` or
    /// `signal-stop`, Agent Session Supervision §4, "Pausing and resuming a
    /// daemon-launched session"), as [`Self::record_pause_mechanism`]
    /// recorded it; `None` when none is recorded or there is no obligation.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn pause_mechanism(&self, session_id: &str) -> Result<Option<String>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT pause_mechanism FROM session_obligations \
                 WHERE org_id = {org_bind} AND session_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id.as_str())
            .bind(session_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        match row {
            Some(row) => Ok(row.try_get("pause_mechanism")?),
            None => Ok(None),
        }
    }

    /// Record the mechanism that paused `session_id` (`Some`, once the pause
    /// was verified) or clear it (`None`, once a resume undid it), so that a
    /// resume, also one by a daemon that restarted since, undoes the
    /// mechanism the pause used (Agent Session Supervision §4, "Pausing and
    /// resuming a daemon-launched session"). Only an open obligation is
    /// written; the pause mechanism is not part of the state a
    /// compare-and-swap reads, so `revision` does not advance.
    ///
    /// # Errors
    ///
    /// An empty mechanism, no open obligation for `session_id`, or a database
    /// error; nothing is written then.
    pub async fn record_pause_mechanism(
        &self,
        session_id: &str,
        mechanism: Option<&str>,
    ) -> Result<()> {
        if let Some(mechanism) = mechanism {
            require_non_empty("pause_mechanism", mechanism)?;
        }
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let update = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET pause_mechanism = ?, updated_at = ? \
                 WHERE org_id = {org_bind} AND session_id = ? \
                 AND desired_progress <> 'terminal'"
            ),
        );
        let changed = sqlx::query(&update)
            .bind(mechanism)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "session {session_id} has no open obligation to record its pause mechanism on"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record `native_session_id` as the native session id of the open
    /// obligation of `session_id`, write-once (Agent Session Supervision
    /// SS-17): an obligation that names no native session id names this one
    /// afterwards; one that already names this very id is left unchanged
    /// ([`NativeSessionIdRecording::AlreadyRecorded`]); one that names a
    /// different id keeps it, and the write is refused. The id is part of
    /// the state a compare-and-swap reads (a terminal proof must name it), so
    /// recording one advances `revision`.
    ///
    /// A first launch records the id it chose in its admission instead; this
    /// is for an obligation that was committed before that id was chosen (a
    /// launch that allocates its own workspace commits its obligation before
    /// the workspace exists, SS-1).
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] when a different id is recorded; an empty id, no
    /// open obligation for `session_id`, or a database error otherwise.
    /// Nothing is written then.
    pub async fn record_native_session_id(
        &self,
        session_id: &str,
        native_session_id: &str,
    ) -> Result<NativeSessionIdRecording> {
        require_non_empty("native_session_id", native_session_id)?;
        let (org_id, mut tx) = self.begin_operation().await?;
        if !lock_obligation_in_tx(&mut tx, org_id.as_str(), session_id).await? {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "session {session_id} has no obligation to record its native session id on"
            )));
        }
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .ok_or_else(|| {
                Error::generic("obligation vanished before its native id was recorded")
            })?;
        match current.native_identities.native_session_id.as_deref() {
            Some(recorded) if recorded == native_session_id => {
                tx.commit().await?;
                return Ok(NativeSessionIdRecording::AlreadyRecorded);
            }
            Some(recorded) => {
                tx.rollback().await?;
                return Err(Error::Conflict(format!(
                    "session {session_id} already records native session id {recorded}; a \
                     recorded native session id is never replaced (refused {native_session_id})"
                )));
            }
            None => {}
        }
        if current.desired_progress() == DesiredProgress::Terminal {
            tx.rollback().await?;
            return Err(Error::generic(format!(
                "session {session_id} has no open obligation to record its native session id on"
            )));
        }
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let update = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET native_session_id = ?, updated_at = ?, \
                 revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? \
                 AND native_session_id IS NULL AND revision = ?"
            ),
        );
        let changed = sqlx::query(&update)
            .bind(native_session_id)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            tx.rollback().await?;
            return Err(cas_lost("record native session id", session_id));
        }
        tx.commit().await?;
        Ok(NativeSessionIdRecording::Recorded)
    }

    pub async fn get(&self, session_id: &str) -> Result<Option<SessionObligation>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let row = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Whether `session_id` is supervised: it has an obligation in this
    /// tenant and that obligation [`SessionObligation::is_supervised`].
    /// `Ok(false)` for a session with no obligation. A failed read is an
    /// error, never an answer: the caller cannot tell.
    pub async fn supervises(&self, session_id: &str) -> Result<bool> {
        Ok(self.get(session_id).await?.is_some_and(|obligation| obligation.is_supervised()))
    }

    /// Select due, unclaimed obligations for startup and periodic recovery.
    ///
    /// Selection and [`Self::claim_recovery`] both use database time. The
    /// returned rows are candidates only: callers must still win the claim CAS
    /// before performing any recovery effect.
    pub async fn list_recovery_candidates(&self, limit: usize) -> Result<Vec<SessionObligation>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SESSION_OBLIGATION_SELECT} \
             FROM session_obligations WHERE org_id = {org_bind} \
               AND management_mode = 'managed' AND desired_progress = 'progressing' \
               AND observed_execution <> 'live' \
               AND (allocation_fence_nonce IS NULL OR allocation_fence_resolved_at IS NOT NULL) \
               AND (launch_fence_nonce IS NULL OR launch_fence_resolved_at IS NOT NULL) \
               AND COALESCE(blocked_attempts_exhausted, FALSE) = FALSE \
               AND COALESCE(blocked_retryable, TRUE) = TRUE \
               AND (next_recovery_at IS NULL OR next_recovery_at <= ?) \
               AND (claim_owner_id IS NULL OR claim_lease_deadline IS NULL \
                    OR claim_lease_deadline < ?) \
             ORDER BY COALESCE(next_recovery_at, admitted_at), admitted_at, session_id LIMIT ?"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(org_id.as_str())
            .bind(&now)
            .bind(&now)
            .bind(as_i64(limit as u64, "recovery candidate limit")?)
            .fetch_all(&mut *tx)
            .await?;
        let obligations = rows.iter().map(row_to_obligation).collect::<Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(obligations)
    }

    /// Claim recovery with one conditional write using database time.
    pub async fn claim_recovery(
        &self,
        session_id: &str,
        expected_execution_epoch: u64,
        owner_id: &str,
        lease_seconds: i64,
        cause: RecoveryCause,
    ) -> Result<RecoveryClaim> {
        require_non_empty("claim owner", owner_id)?;
        if !(1..=MAX_RECOVERY_LEASE_SECONDS).contains(&lease_seconds) {
            return Err(Error::generic(format!(
                "recovery claim lease must be between 1 and {MAX_RECOVERY_LEASE_SECONDS} seconds"
            )));
        }
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        let deadline = db_now_plus_conn(&mut tx, lease_seconds).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET execution_epoch = execution_epoch + 1, \
             claim_owner_id = ?, claim_epoch = claim_epoch + 1, \
             claim_lease_deadline = ?, recovery_cause = ?, recovery_attempt = recovery_attempt + 1, \
             observed_execution = 'recovering', updated_at = ?, revision = revision + 1 \
             WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
               AND desired_progress = 'progressing' AND execution_epoch = ? \
               AND observed_execution <> 'live' \
               AND (allocation_fence_nonce IS NULL OR allocation_fence_resolved_at IS NOT NULL) \
               AND (launch_fence_nonce IS NULL OR launch_fence_resolved_at IS NOT NULL) \
               AND COALESCE(blocked_attempts_exhausted, FALSE) = FALSE \
               AND COALESCE(blocked_retryable, TRUE) = TRUE \
               AND (next_recovery_at IS NULL OR next_recovery_at <= ?) \
               AND (claim_owner_id IS NULL OR claim_lease_deadline IS NULL \
                    OR claim_lease_deadline < ?)"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(owner_id)
            .bind(&deadline)
            .bind(enum_tag(&cause)?)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .bind(as_i64(expected_execution_epoch, "execution_epoch")?)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let authority = if changed == 1 {
            let row = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
                .await?
                .ok_or_else(|| {
                    Error::generic(format!(
                        "session obligation '{session_id}' vanished after claim"
                    ))
                })?;
            if row.claim_owner_id.as_deref() != Some(owner_id)
                || row.claim_lease_deadline.as_deref() != Some(deadline.as_str())
            {
                return Err(Error::generic(
                    "recovery claim writeback did not preserve the winning authority",
                ));
            }
            Some(RecoveryClaimAuthority {
                execution_epoch: row.execution_epoch,
                claim_epoch: row.claim_epoch,
                recovery_attempt: row.recovery_attempt,
                recovery_cause: cause,
                owner_id: owner_id.to_string(),
                lease_deadline: deadline,
                obligation_revision: row.revision,
            })
        } else {
            None
        };
        tx.commit().await?;
        Ok(RecoveryClaim { authority })
    }

    /// Terminal compare-and-swap. A stale recovery owner cannot publish over a
    /// newer claim, and a later claim cannot select the terminal row.
    ///
    /// Before the swap, in the same transaction that holds the obligation's
    /// row lock (Agent Session Supervision §8, SS-14):
    ///
    /// - the terminal evidence is judged again against the capability
    ///   revision the obligation recorded, whatever the caller's
    ///   `capability_accepts_proof` says: a completion proof must be of a kind
    ///   that revision accepts, the acceptance must name that revision, and
    ///   the proof must name one of the identities the obligation recorded
    ///   (so a source session's proof cannot close a fork child); an
    ///   authorized terminal action closes under any revision (SS-2);
    /// - an open in-place continuation operation that has fenced its source
    ///   generation refuses the commit: a completion of that generation is
    ///   stale, and terminal control of a transitioning session goes through
    ///   the operation's own rollback (§7.8);
    /// - every recovery replacement that may have launched must carry a
    ///   recorded fence, and the current epoch's must carry the fence the
    ///   terminal record names as its publisher-fencing decision and be
    ///   recorded stopped ([`Self::record_replacement_stop`]): its runner and
    ///   its exact agent tree confirmed gone (milestone M4).
    ///
    /// A refusal is [`Error::Conflict`]; a lost race is `Ok(false)`. When the
    /// swap wins, the recovery attempts not yet launched (and their unconsumed
    /// instructions) and the in-place continuation operations that have not
    /// fenced their source are cancelled in the same transaction: the
    /// terminal fact won the durable race before they launched.
    ///
    /// A stale continuation proof is refused as [`Error::Conflict`] too, after
    /// it was recorded; [`Self::commit_terminal_judged`] returns its record.
    pub async fn commit_terminal(
        &self,
        terminal_state: &SessionObligationState,
        expected_claim_epoch: u64,
    ) -> Result<bool> {
        match self.commit_terminal_judged(terminal_state, expected_claim_epoch).await? {
            TerminalCommit::Committed => Ok(true),
            TerminalCommit::LostRace => Ok(false),
            TerminalCommit::StaleContinuationProof(stored) => Err(Error::Conflict(
                recovery_evidence::stale_proof_refusal(&stored),
            )),
        }
    }

    /// [`Self::commit_terminal`], with the races of a continuation operation
    /// decided from their typed evidence (§5 "Transition and fork evidence",
    /// §7.8, SS-14 "Stale completion"):
    ///
    /// - a completion proof presented while an open in-place operation has
    ///   fenced the source generation (the operation's
    ///   `ContinuationSourceFenced` record) is a `StaleContinuationProof` of
    ///   that superseded generation;
    /// - a completion proof presented to a fork child that names none of the
    ///   child's identities but one of its parent's is a
    ///   `StaleContinuationProof` of that child.
    ///
    /// Either is refused: no obligation, attempt or operation row changes,
    /// and the stale proof is appended to the session's evidence ledger (§5:
    /// "It is refused and recorded"), which this returns as
    /// [`TerminalCommit::StaleContinuationProof`]. An authorized terminal
    /// action on a session whose source generation is fenced is no proof and
    /// stays an untyped [`Error::Conflict`]: terminal control of a
    /// transitioning session goes through the operation's rollback (§7.8).
    pub async fn commit_terminal_judged(
        &self,
        terminal_state: &SessionObligationState,
        expected_claim_epoch: u64,
    ) -> Result<TerminalCommit> {
        terminal_state.validate().map_err(|error| Error::generic(error.to_string()))?;
        if terminal_state.desired_progress() != DesiredProgress::Terminal {
            return Err(Error::generic(
                "commit_terminal requires terminal desired state",
            ));
        }
        let evidence = terminal_state
            .terminal_evidence()
            .ok_or_else(|| Error::generic("terminal state has no evidence"))?;
        let session_id = terminal_state.session_id();
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                session_id,
                SessionObligationLifecycleOperation::CommitTerminal,
            )
            .await?;
        // This is the same lock used by pin and release. While the pin's
        // server-side transaction remains live, terminal CAS cannot publish
        // between its open-state check and filesystem writes. A lost backend
        // releases that lock without fencing stale local filesystem work.
        self.lock_payload_lifecycle(
            &org_id,
            &mut tx,
            session_id,
            SessionObligationLifecycleOperation::CommitTerminal,
        )
        .await?;
        let Some(current) = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id).await?
        else {
            return Ok(TerminalCommit::LostRace);
        };
        // M3 deliverable 1: a fork child's proof that names its parent's
        // identity is a typed stale continuation proof, recorded and refused.
        if let TerminalEvidence::Completion { acceptance } = evidence {
            let fork_child_target =
                if proof_names_recorded_identity(&acceptance.proof, &current.native_identities) {
                    None
                } else {
                    recovery_evidence::fork_child_stale_target_in_tx(
                        &mut tx,
                        org_id.as_str(),
                        &current,
                        &acceptance.proof,
                    )
                    .await?
                };
            if let Some(target) = fork_child_target {
                let record =
                    recovery_evidence::stale_proof_record(session_id, &acceptance.proof, target)?;
                let stored = recovery_evidence::record_recovery_evidence_in_tx(
                    &mut tx,
                    org_id.as_str(),
                    &record,
                )
                .await?;
                tx.commit().await?;
                return Ok(TerminalCommit::StaleContinuationProof(Box::new(stored)));
            }
        }
        judge_terminal_evidence(&current, evidence)?;
        let swap_may_apply = current.desired_progress() != DesiredProgress::Terminal
            && current.execution_epoch == terminal_state.current_execution_epoch()
            && current.claim_epoch == expected_claim_epoch;
        let mut cancellable_operations = Vec::new();
        if swap_may_apply {
            for stored in
                open_in_place_continuations_in_tx(&mut tx, org_id.as_str(), session_id).await?
            {
                // M3 deliverable 1: the fenced source is judged from its
                // typed `ContinuationSourceFenced` record, and a completion
                // proof of that generation is recorded as a stale proof.
                if let (Some(fenced), TerminalEvidence::Completion { acceptance }) = (
                    recovery_evidence::fenced_source_evidence(&stored)?,
                    evidence,
                ) {
                    let RecoveryEvidenceRecord::ContinuationSourceFenced {
                        operation_id,
                        fenced_execution_epoch,
                    } = fenced.record()
                    else {
                        return Err(Error::generic("a fenced source record of another class"));
                    };
                    let record = recovery_evidence::stale_proof_record(
                        session_id,
                        &acceptance.proof,
                        StaleContinuationTarget::SupersededGeneration {
                            operation_id: operation_id.clone(),
                            superseded_execution_epoch: *fenced_execution_epoch,
                        },
                    )?;
                    let stored = recovery_evidence::record_recovery_evidence_in_tx(
                        &mut tx,
                        org_id.as_str(),
                        &record,
                    )
                    .await?;
                    tx.commit().await?;
                    return Ok(TerminalCommit::StaleContinuationProof(Box::new(stored)));
                }
                if stored.operation.evidence().source_epoch_fenced {
                    return Err(Error::Conflict(format!(
                        "continuation operation '{}' fenced the source generation {}; its \
                         completion is stale and terminal control goes through the operation",
                        stored.operation.operation_id(),
                        stored.operation.source_execution_epoch()
                    )));
                }
                cancellable_operations.push(stored);
            }
            let fence_id = publisher_fencing_decision_id(evidence);
            for attempt in list_recovery_attempts_in_tx(&mut tx, org_id.as_str(), session_id)
                .await?
                .iter()
                .filter(|attempt| attempt.state.may_have_launched())
            {
                let fenced = match attempt.replacement_fence_id.as_deref() {
                    None => false,
                    Some(_) if attempt.execution_epoch != current.execution_epoch => true,
                    Some(recorded) => recorded == fence_id,
                };
                if !fenced {
                    return Err(Error::Conflict(format!(
                        "the replacement of recovery generation {} may still publish: record its \
                         fence as the terminal record's publisher-fencing decision '{fence_id}' \
                         before publishing terminal state",
                        attempt.attempt_number
                    )));
                }
                // M4: the replacement the terminal record's fence names is
                // stopped physically before terminal state is published: its
                // runner and its exact agent tree confirmed gone and recorded
                // (`record_replacement_stop`, SS-14 "Fence what may have
                // launched").
                let names_this_fence = attempt.execution_epoch == current.execution_epoch;
                if names_this_fence && attempt.replacement_stop.is_none() {
                    return Err(Error::Conflict(format!(
                        "the replacement of recovery generation {} is fenced by '{fence_id}' but \
                         not confirmed stopped: stop it and record its confirmation before \
                         publishing terminal state",
                        attempt.attempt_number
                    )));
                }
            }
        }
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET desired_progress = 'terminal', \
             terminal_evidence_kind = ?, terminal_evidence_json = ?, claim_owner_id = NULL, \
             claim_lease_deadline = NULL, updated_at = ?, revision = revision + 1 \
             WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
               AND desired_progress <> 'terminal' AND execution_epoch = ? AND claim_epoch = ? \
               AND (allocation_fence_nonce IS NULL OR allocation_fence_resolved_at IS NOT NULL) \
               AND (launch_fence_nonce IS NULL OR launch_fence_resolved_at IS NOT NULL)"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(terminal_evidence_kind(evidence))
            .bind(serde_json::to_string(evidence)?)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .bind(as_i64(
                terminal_state.current_execution_epoch(),
                "execution_epoch",
            )?)
            .bind(as_i64(expected_claim_epoch, "claim_epoch")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed == 1 {
            cancel_recovery_before_launch_in_tx(&mut tx, org_id.as_str(), session_id, &now).await?;
            for stored in cancellable_operations {
                cancel_continuation_before_launch_in_tx(&mut tx, org_id.as_str(), stored, &now)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(if changed == 1 {
            TerminalCommit::Committed
        } else {
            TerminalCommit::LostRace
        })
    }

    /// Persist a recovery effect, and the generation's recovery instruction
    /// if the decision selected one, before anything is launched or
    /// delivered (Agent Session Supervision §5 SS-12).
    ///
    /// The instruction must be the claimed generation's: its identity is this
    /// session and the claim's recovery attempt number, its cause is the
    /// claimed cause, and it is attributed to the session supervisor. A retry
    /// with the same effect key returns the stored attempt; a second attempt
    /// or a different instruction for the same generation is refused. A new
    /// instruction is refused while an earlier generation's instruction is
    /// consumed and not yet reconciled: AH first reconstructs the earlier
    /// request's outcome and does not send again blindly (§5). An attempt of
    /// any kind, with or without an instruction, is refused while an earlier
    /// generation's instruction is reconciled as ambiguous: that generation
    /// is blocked until someone resolves the ambiguity (SS-12, operator
    /// decision 2026-11-23; [`ambiguous_instruction_generation`]).
    ///
    /// The instruction's evidence must already be a record of the session's
    /// evidence ledger ([`Self::record_recovery_evidence`], §5
    /// "Persistence"); the attempt refers to the newest such record
    /// ([`RecoveryAttempt::evidence_record_id`]), and an instruction whose
    /// evidence was never recorded is refused with [`Error::Conflict`].
    pub async fn record_recovery_attempt(
        &self,
        session_id: &str,
        authority: &RecoveryClaimAuthority,
        cause: RecoveryCause,
        effect_idempotency_key: &str,
        instruction: Option<&RecoveryInstruction>,
    ) -> Result<RecoveryAttempt> {
        require_non_empty("effect_idempotency_key", effect_idempotency_key)?;
        if let Some(instruction) = instruction {
            validate_instruction_for_claim(session_id, authority, cause, instruction)?;
        }
        let instruction_id = instruction.map(|value| value.identity().instruction_id());
        let instruction_json = instruction.map(serde_json::to_string).transpose()?;
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        let obligation = require_current_recovery_claim_in_tx(
            &mut tx,
            org_id.as_str(),
            session_id,
            authority,
            &now,
        )
        .await?;
        if cause != authority.recovery_cause || obligation.recovery_cause != Some(cause) {
            return Err(Error::generic(
                "recovery attempt cause does not match the claimed recovery cause",
            ));
        }
        if obligation.recovery_attempt != authority.recovery_attempt {
            return Err(Error::generic(
                "recovery attempt number does not match the active claim",
            ));
        }
        let attempt_number = authority.recovery_attempt;
        // The obligation row is locked by the claim check above, so no
        // competing attempt of this session can commit in between.
        let earlier_attempts: Vec<RecoveryAttempt> =
            list_recovery_attempts_in_tx(&mut tx, org_id.as_str(), session_id)
                .await?
                .into_iter()
                .filter(|earlier| earlier.effect_idempotency_key != effect_idempotency_key)
                .collect();
        if let Some(generation) = ambiguous_instruction_generation(&earlier_attempts) {
            return Err(Error::Conflict(format!(
                "recovery generation {attempt_number} of session '{session_id}' is blocked \
                 (ambiguous_instruction_delivery): it is not known whether the instruction of \
                 generation {generation} was delivered, and recovery waits until that is resolved"
            )));
        }
        if let Some(instruction_id) = instruction_id.as_deref() {
            for earlier in &earlier_attempts {
                if earlier.instruction_id.as_deref() == Some(instruction_id) {
                    return Err(Error::Conflict(format!(
                        "recovery generation {attempt_number} of session '{session_id}' already \
                         has its instruction"
                    )));
                }
                if let Some(delivery) = earlier
                    .instruction_delivery
                    .filter(|delivery| delivery.holds_later_instructions())
                {
                    return Err(Error::Conflict(format!(
                        "the instruction of recovery generation {} is {}: its delivery is not \
                         proven, and no recovery instruction is sent while a request outcome is \
                         ambiguous",
                        earlier.attempt_number,
                        delivery.as_str()
                    )));
                }
            }
        }
        // M3 deliverable 1 (§5 "Persistence"): the instruction refers to the
        // evidence record its cause came from, which must have been stored
        // before (record_recovery_evidence); the instruction is never the
        // only copy of that evidence. A replay keeps the record the first
        // call linked, and a row an older build wrote keeps none.
        let evidence_record_id = match instruction {
            None => None,
            Some(instruction) => {
                match get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
                    .await?
                {
                    Some(existing) => existing.evidence_record_id,
                    None => Some(
                        recovery_evidence::latest_matching_evidence_in_tx(
                            &mut tx,
                            org_id.as_str(),
                            session_id,
                            instruction.evidence(),
                        )
                        .await?
                        .ok_or_else(|| {
                            Error::Conflict(format!(
                                "the {} evidence of the instruction of recovery generation \
                                 {attempt_number} is not recorded for session '{session_id}': \
                                 record it with record_recovery_evidence before persisting the \
                                 instruction",
                                instruction.evidence().class().as_str()
                            ))
                        })?
                        .evidence_record_id,
                    ),
                }
            }
        };
        let namespace = EffectNamespace::new(org_id.as_str())?;
        let attempt_id = namespace.derive(
            2,
            "recovery",
            None,
            effect_idempotency_key,
            "recovery-attempt",
        );
        let provider_effect_id = namespace.derive(
            2,
            "recovery",
            None,
            effect_idempotency_key,
            "provider-request",
        );
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO session_recovery_attempts (recovery_attempt_id, org_id, session_id, \
             execution_epoch, attempt_number, cause, state, effect_idempotency_key, instruction_id, \
             created_at, updated_at, effect_identity_version, provider_effect_id, \
             instruction_json, instruction_delivery, evidence_record_id) \
             VALUES (?, {org_bind}, ?, ?, ?, ?, 'planned', ?, ?, ?, ?, 2, ?, ?, ?, ?) \
             ON CONFLICT (org_id, effect_idempotency_key) DO NOTHING"
            ),
        );
        sqlx::query(&sql)
            .bind(&attempt_id)
            .bind(org_id.as_str())
            .bind(session_id)
            .bind(as_i64(obligation.execution_epoch, "execution_epoch")?)
            .bind(as_i64(attempt_number, "attempt_number")?)
            .bind(enum_tag(&cause)?)
            .bind(effect_idempotency_key)
            .bind(&instruction_id)
            .bind(&now)
            .bind(&now)
            .bind(&provider_effect_id)
            .bind(&instruction_json)
            .bind(instruction.map(|_| InstructionDeliveryState::Persisted.as_str()))
            .bind(&evidence_record_id)
            .execute(&mut *tx)
            .await?;
        let stored = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .ok_or_else(|| Error::generic("recovery attempt vanished after insert"))?;
        if stored.session_id != session_id
            || stored.execution_epoch != obligation.execution_epoch
            || stored.attempt_number != attempt_number
            || stored.cause != cause
            || stored.instruction_id != instruction_id
            || stored.instruction.as_ref() != instruction
        {
            return Err(Error::generic(
                "recovery effect idempotency key is bound to a different attempt",
            ));
        }
        tx.commit().await?;
        Ok(stored)
    }

    /// Every recovery attempt of `session_id`, oldest generation first, with
    /// its instruction, delivery state and replacement fence.
    pub async fn list_recovery_attempts(&self, session_id: &str) -> Result<Vec<RecoveryAttempt>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let attempts = list_recovery_attempts_in_tx(&mut tx, org_id.as_str(), session_id).await?;
        tx.commit().await?;
        Ok(attempts)
    }

    /// Begin the claimed generation's replacement launch, once (SS-12).
    ///
    /// The compare-and-swap moves the attempt from `planned` to
    /// `requesting` and commits before the caller spawns, so a retry after a
    /// lost reply or a crash finds [`RecoveryLaunch::AlreadyBegun`] and never
    /// spawns a second replacement. It is refused when the claim is no longer
    /// current (a terminal commit clears it, a newer claim supersedes it),
    /// when the attempt was cancelled or fenced, and while an earlier
    /// attempt's replacement may exist without a recorded fence (§4 step 6,
    /// §14 invariant 4).
    pub async fn begin_recovery_launch(
        &self,
        session_id: &str,
        authority: &RecoveryClaimAuthority,
        effect_idempotency_key: &str,
    ) -> Result<RecoveryLaunch> {
        require_non_empty("effect_idempotency_key", effect_idempotency_key)?;
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        require_current_recovery_generation_in_tx(
            &mut tx,
            org_id.as_str(),
            session_id,
            authority,
            &now,
        )
        .await?;
        let attempt = claimed_generation_attempt_in_tx(
            &mut tx,
            &org_id,
            session_id,
            authority,
            effect_idempotency_key,
        )
        .await?;
        match attempt.state {
            RecoveryAttemptState::Planned => {}
            RecoveryAttemptState::Cancelled => {
                return Err(Error::Conflict(format!(
                    "recovery attempt '{effect_idempotency_key}' was cancelled before launch"
                )));
            }
            _ => {
                tx.commit().await?;
                return Ok(RecoveryLaunch::AlreadyBegun(attempt));
            }
        }
        if let Some(unfenced) = list_recovery_attempts_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .iter()
            .find(|other| {
                other.effect_idempotency_key != effect_idempotency_key
                    && other.state.may_have_launched()
                    && other.replacement_fence_id.is_none()
            })
        {
            return Err(Error::Conflict(format!(
                "the replacement of recovery generation {} may still run and has no recorded \
                 fence; fence it before launching another",
                unfenced.attempt_number
            )));
        }
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_recovery_attempts SET state = 'requesting', updated_at = ? \
                 WHERE org_id = {org_bind} AND effect_idempotency_key = ? \
                   AND state = 'planned' AND replacement_fence_id IS NULL"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(effect_idempotency_key)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("begin recovery launch", session_id));
        }
        let stored = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .ok_or_else(|| Error::generic("recovery attempt vanished after launch"))?;
        tx.commit().await?;
        Ok(RecoveryLaunch::Granted(stored))
    }

    /// Consume the claimed generation's recovery instruction, at most once
    /// (SS-12).
    ///
    /// Only the call that moves the instruction from `persisted` to
    /// `consumed` is [`InstructionConsumption::Granted`], and only its caller
    /// sends. The launch must have begun (an argv transport consumes it just
    /// before the spawn), the claim must be current, and the replacement must
    /// not be fenced. Every later call, including one after a crash or a lost
    /// reply, is [`InstructionConsumption::NotGranted`].
    pub async fn consume_recovery_instruction(
        &self,
        session_id: &str,
        authority: &RecoveryClaimAuthority,
        effect_idempotency_key: &str,
    ) -> Result<InstructionConsumption> {
        require_non_empty("effect_idempotency_key", effect_idempotency_key)?;
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        require_current_recovery_generation_in_tx(
            &mut tx,
            org_id.as_str(),
            session_id,
            authority,
            &now,
        )
        .await?;
        let attempt = claimed_generation_attempt_in_tx(
            &mut tx,
            &org_id,
            session_id,
            authority,
            effect_idempotency_key,
        )
        .await?;
        let (Some(instruction), Some(delivery)) =
            (attempt.instruction.clone(), attempt.instruction_delivery)
        else {
            return Err(Error::Conflict(format!(
                "recovery attempt '{effect_idempotency_key}' has no persisted instruction"
            )));
        };
        if attempt.state == RecoveryAttemptState::Planned {
            return Err(Error::Conflict(
                "a recovery instruction is consumed only after its launch has begun".to_string(),
            ));
        }
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_recovery_attempts SET instruction_delivery = 'consumed', \
                 request_disposition = 'consumed', updated_at = ? \
                 WHERE org_id = {org_bind} AND effect_idempotency_key = ? \
                   AND instruction_delivery = 'persisted' AND replacement_fence_id IS NULL \
                   AND state IN ('requesting', 'accepted', 'acknowledged')"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(effect_idempotency_key)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(if changed == 1 {
            InstructionConsumption::Granted(Box::new(instruction))
        } else {
            InstructionConsumption::NotGranted { delivery }
        })
    }

    /// Record what became of a consumed recovery instruction (SS-12): a
    /// transport acceptance or a request-history record proves delivery,
    /// and when nothing can tell, the instruction is recorded ambiguous.
    ///
    /// The caller holds the session's current claim, of this generation or a
    /// later one (a successor reconciles its predecessor's request before it
    /// persists a new instruction). A delivered instruction is never made
    /// ambiguous again, and no evidence re-arms an instruction for a second
    /// consumption.
    pub async fn record_instruction_delivery(
        &self,
        session_id: &str,
        authority: &RecoveryClaimAuthority,
        effect_idempotency_key: &str,
        evidence: &InstructionDeliveryEvidence,
    ) -> Result<RecoveryAttempt> {
        require_non_empty("effect_idempotency_key", effect_idempotency_key)?;
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        require_current_recovery_generation_in_tx(
            &mut tx,
            org_id.as_str(),
            session_id,
            authority,
            &now,
        )
        .await?;
        let attempt = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .filter(|attempt| attempt.session_id == session_id)
            .ok_or_else(|| {
                Error::generic(format!(
                    "recovery attempt '{effect_idempotency_key}' is not an attempt of session \
                     '{session_id}'"
                ))
            })?;
        if attempt.attempt_number > authority.recovery_attempt {
            return Err(Error::generic(
                "an instruction's delivery is recorded under its own or a later claim",
            ));
        }
        let current = attempt.instruction_delivery.ok_or_else(|| {
            Error::Conflict(format!(
                "recovery attempt '{effect_idempotency_key}' has no persisted instruction"
            ))
        })?;
        let next = current
            .resolved_by(evidence)
            .map_err(|error| Error::Conflict(error.to_string()))?;
        if current == InstructionDeliveryState::Delivered {
            // Positive evidence stands; a later report adds nothing.
            tx.commit().await?;
            return Ok(attempt);
        }
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_recovery_attempts SET instruction_delivery = ?, \
                 instruction_delivery_evidence_json = ?, request_disposition = ?, \
                 provider_response_identity = COALESCE(?, provider_response_identity), \
                 updated_at = ? \
                 WHERE org_id = {org_bind} AND effect_idempotency_key = ? \
                   AND instruction_delivery = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(next.as_str())
            .bind(serde_json::to_string(evidence)?)
            .bind(next.as_str())
            .bind(evidence.provider_response_identity())
            .bind(&now)
            .bind(org_id.as_str())
            .bind(effect_idempotency_key)
            .bind(current.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("record instruction delivery", session_id));
        }
        let stored = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .ok_or_else(|| Error::generic("recovery attempt vanished after delivery record"))?;
        tx.commit().await?;
        Ok(stored)
    }

    /// Record the durable stop intent for a recovery attempt's replacement
    /// (SS-14), before a terminal state is published over it.
    ///
    /// An attempt that never launched is cancelled. A launched one keeps its
    /// state and gains the fence; from then on its instruction can no longer
    /// be consumed, and a later launch is no longer held back by it. An
    /// unconsumed instruction is cancelled. Fencing grants no authority, so
    /// it needs no claim; a second fence with another id is refused, so a
    /// terminal record can name the one fence it relied on.
    pub async fn fence_recovery_replacement(
        &self,
        session_id: &str,
        effect_idempotency_key: &str,
        fence_id: &str,
    ) -> Result<RecoveryAttempt> {
        require_non_empty("effect_idempotency_key", effect_idempotency_key)?;
        require_non_empty("replacement fence id", fence_id)?;
        let (org_id, mut tx) = self.begin_operation().await?;
        if !lock_obligation_in_tx(&mut tx, org_id.as_str(), session_id).await? {
            return Err(Error::generic(format!(
                "session obligation '{session_id}' does not exist"
            )));
        }
        let now = db_now_conn(&mut tx).await?;
        let attempt = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .filter(|attempt| attempt.session_id == session_id)
            .ok_or_else(|| {
                Error::generic(format!(
                    "recovery attempt '{effect_idempotency_key}' is not an attempt of session \
                     '{session_id}'"
                ))
            })?;
        match attempt.replacement_fence_id.as_deref() {
            Some(existing) if existing == fence_id => {
                tx.commit().await?;
                return Ok(attempt);
            }
            Some(existing) => {
                return Err(Error::Conflict(format!(
                    "recovery attempt '{effect_idempotency_key}' is already fenced by '{existing}'"
                )));
            }
            None => {}
        }
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_recovery_attempts SET replacement_fence_id = ?, \
                 replacement_fenced_at = ?, \
                 state = CASE WHEN state = 'planned' THEN 'cancelled' ELSE state END, \
                 request_disposition = CASE WHEN state = 'planned' THEN 'fenced_before_launch' \
                     ELSE request_disposition END, \
                 instruction_delivery = CASE WHEN instruction_delivery = 'persisted' \
                     THEN 'cancelled' ELSE instruction_delivery END, \
                 updated_at = ? \
                 WHERE org_id = {org_bind} AND effect_idempotency_key = ? \
                   AND replacement_fence_id IS NULL"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(fence_id)
            .bind(&now)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(effect_idempotency_key)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("fence recovery replacement", session_id));
        }
        let stored = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .ok_or_else(|| Error::generic("recovery attempt vanished after fencing"))?;
        tx.commit().await?;
        Ok(stored)
    }

    /// Record that the fenced replacement of a recovery attempt was stopped
    /// physically (Agent Session Supervision SS-14 "Fence what may have
    /// launched", §3.4 rule 3; milestone M4): its runner and its exact agent
    /// tree are confirmed gone. The confirmation is made by
    /// `ah_session_supervision::replacement_stop`; the store only keeps it,
    /// and a terminal commit whose record names the fence requires it for
    /// every launched replacement of the current epoch.
    ///
    /// The attempt must be `session_id`'s, its launch must have begun, it must
    /// carry the fence the confirmation acted on, and the confirmation must
    /// name the attempt's epoch. Recording grants no authority, so it needs
    /// no claim. A replay of the same confirmation returns the stored
    /// attempt; a different confirmation is refused.
    pub async fn record_replacement_stop(
        &self,
        session_id: &str,
        effect_idempotency_key: &str,
        confirmation: &ReplacementStopConfirmation,
    ) -> Result<RecoveryAttempt> {
        require_non_empty("effect_idempotency_key", effect_idempotency_key)?;
        confirmation.validate()?;
        let (org_id, mut tx) = self.begin_operation().await?;
        if !lock_obligation_in_tx(&mut tx, org_id.as_str(), session_id).await? {
            return Err(Error::generic(format!(
                "session obligation '{session_id}' does not exist"
            )));
        }
        let attempt = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .filter(|attempt| attempt.session_id == session_id)
            .ok_or_else(|| {
                Error::generic(format!(
                    "recovery attempt '{effect_idempotency_key}' is not an attempt of session \
                     '{session_id}'"
                ))
            })?;
        if let Some(stored) = attempt.replacement_stop.as_ref() {
            if stored == confirmation {
                tx.commit().await?;
                return Ok(attempt);
            }
            return Err(Error::Conflict(format!(
                "the replacement of recovery attempt '{effect_idempotency_key}' is already \
                 recorded stopped with another confirmation"
            )));
        }
        if !attempt.state.may_have_launched() {
            return Err(Error::Conflict(format!(
                "recovery attempt '{effect_idempotency_key}' launched no replacement to stop"
            )));
        }
        if attempt.replacement_fence_id.as_deref() != Some(confirmation.fence_id.as_str()) {
            return Err(Error::Conflict(format!(
                "a stop acts on the recorded fence: recovery attempt '{effect_idempotency_key}' \
                 is fenced by {:?}, the confirmation names '{}'",
                attempt.replacement_fence_id, confirmation.fence_id
            )));
        }
        if attempt.execution_epoch != confirmation.execution_epoch {
            return Err(Error::Conflict(format!(
                "the confirmation names epoch {}, the replacement of recovery attempt \
                 '{effect_idempotency_key}' ran under epoch {}",
                confirmation.execution_epoch, attempt.execution_epoch
            )));
        }
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_recovery_attempts SET replacement_stop_json = ?, \
                 replacement_stopped_at = ?, updated_at = ? \
                 WHERE org_id = {org_bind} AND effect_idempotency_key = ? \
                   AND replacement_fence_id = ? AND replacement_stop_json IS NULL"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(serde_json::to_string(confirmation)?)
            .bind(&now)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(effect_idempotency_key)
            .bind(&confirmation.fence_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("record replacement stop", session_id));
        }
        let stored = get_recovery_attempt_in_tx(&mut tx, org_id.as_str(), effect_idempotency_key)
            .await?
            .ok_or_else(|| Error::generic("recovery attempt vanished after its stop record"))?;
        tx.commit().await?;
        Ok(stored)
    }

    /// Persist recovery/backoff/blocker state under the row revision fence.
    pub async fn update_recovery_status(
        &self,
        session_id: &str,
        authority: &RecoveryClaimAuthority,
        expected_revision: u64,
        update: &RecoveryStatusUpdate,
    ) -> Result<SessionObligation> {
        validate_recovery_authority(authority)?;
        if expected_revision != authority.obligation_revision {
            return Err(Error::generic(
                "recovery publication revision does not match the claim-issued revision",
            ));
        }
        if update.cause != Some(authority.recovery_cause) {
            return Err(Error::generic(
                "recovery publication cannot erase or change the claimed recovery cause",
            ));
        }
        if update.attempt != authority.recovery_attempt {
            return Err(Error::generic(
                "recovery publication cannot regress or advance the claimed attempt number",
            ));
        }
        let (org_id, mut tx) = self.begin_operation().await?;
        let now = db_now_conn(&mut tx).await?;
        let observed = if update.blocked.is_some() {
            Some("blocked")
        } else {
            None
        };
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET recovery_backoff_exponent = ?, \
             next_recovery_at = ?, recovery_instruction_id = ?, \
             recovery_request_disposition = ?, recovery_provider_response_id = ?, \
             blocked_recovery_kind = ?, blocked_public_reason = ?, blocked_retryable = ?, \
             blocked_attempts_exhausted = ?, observed_execution = COALESCE(?, observed_execution), \
             updated_at = ?, revision = revision + 1 WHERE org_id = {org_bind} \
             AND session_id = ? AND management_mode = 'managed' AND desired_progress <> 'terminal' \
             AND observed_execution <> 'live' AND execution_epoch = ? AND claim_epoch = ? \
             AND claim_owner_id = ? AND claim_lease_deadline = ? AND claim_lease_deadline > ? \
             AND recovery_cause = ? AND recovery_attempt = ? AND revision = ?"
            ),
        );
        let blocked = update.blocked.as_ref();
        let changed = sqlx::query(&sql)
            .bind(i64::from(update.backoff_exponent))
            .bind(&update.next_recovery_at)
            .bind(&update.instruction_id)
            .bind(&update.request_disposition)
            .bind(&update.provider_response_identity)
            .bind(blocked.map(|value| enum_tag(&value.kind)).transpose()?)
            .bind(blocked.map(|value| value.public_reason.as_str()))
            .bind(blocked.map(|value| value.retryable))
            .bind(blocked.map(|value| value.automatic_attempts_exhausted))
            .bind(observed)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .bind(as_i64(authority.execution_epoch, "execution_epoch")?)
            .bind(as_i64(authority.claim_epoch, "claim_epoch")?)
            .bind(&authority.owner_id)
            .bind(&authority.lease_deadline)
            .bind(&now)
            .bind(enum_tag(&authority.recovery_cause)?)
            .bind(as_i64(authority.recovery_attempt, "recovery_attempt")?)
            .bind(as_i64(expected_revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("update recovery status", session_id));
        }
        let row = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished after recovery update"))?;
        tx.commit().await?;
        Ok(row)
    }

    /// Re-run the conservative legacy classifier. The migration invokes the
    /// same INSERT shape; exposing it makes rolling upgrades and focused tests
    /// able to classify rows created by an old binary during the cutover.
    ///
    /// The terminal set in the `CASE` arms below includes both resource-axis
    /// statuses (`finished`, `reclaimed`). `specs/Agent-Session-Supervision.md`
    /// SS-2 keeps an obligation open until a session is *proven* terminal, so a
    /// status left out of that list is classified `legacy_unmanaged` /
    /// `suspended` with no terminal evidence — and the supervision layer then
    /// never closes it.
    ///
    /// `stopped` and `interrupted` are deliberately NOT in that list. They are
    /// in `SessionStatus::is_terminal`'s set because no further event of that
    /// execution arrives, but they are dormant and resumable: a deliberate stop
    /// or a lost execution "neither ends the session nor closes the obligation"
    /// (`specs/Agent-Session-Supervision.md` §2.1, SS-6, NI-OD5). A
    /// legacy row with either status is therefore labelled `legacy_unmanaged`
    /// like any other row without proven identity: open, never blindly
    /// respawned, and closed only by a completion proof or an authorized
    /// terminal action. A status string is not either of those (SS-2).
    pub async fn classify_legacy_sessions(&self) -> Result<u64> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let selected_org = if conn_is_postgres(tx.as_mut()) {
            "org_id"
        } else {
            "CAST(org_id AS TEXT)"
        };
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO session_obligations (obligation_id, org_id, session_id, task_id, branch_id, \
             launch_surface_id, management_mode, desired_progress, observed_execution, \
             terminal_evidence_kind, terminal_evidence_json, legacy_status, profile_generation, \
             execution_epoch, start_phase, admitted_at, updated_at) \
             SELECT 'legacy:' || id, {selected_org}, id, task_id, agentharborfs_branch_id, \
             'legacy_session_projection', \
             CASE WHEN status IN ('completed','failed','cancelled','finished','reclaimed') \
                  THEN 'legacy_terminal' ELSE 'legacy_unmanaged' END, \
             CASE WHEN status IN ('completed','failed','cancelled','finished','reclaimed') \
                  THEN 'terminal' ELSE 'suspended' END, 'absent', \
             CASE WHEN status IN ('completed','failed','cancelled','finished','reclaimed') \
                  THEN 'legacy_status' ELSE NULL END, \
             CASE WHEN status IN ('completed','failed','cancelled','finished','reclaimed') \
                  THEN '{{\"kind\":\"legacy_status\"}}' ELSE NULL END, \
             status, 0, 0, 'planned', started_at, COALESCE(ended_at, started_at) \
             FROM sessions WHERE org_id = {org_bind} \
             ON CONFLICT (session_id) DO NOTHING"
            ),
        );
        let changed =
            sqlx::query(&sql).bind(org_id.as_str()).execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        Ok(changed)
    }

    pub async fn get_continuation(
        &self,
        operation_id: &str,
    ) -> Result<Option<StoredContinuationOperation>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let result = get_continuation_in_tx(&mut tx, org_id.as_str(), operation_id).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub async fn get_assignment(
        &self,
        assignment_id: &str,
    ) -> Result<Option<ExecutorSessionAssignment>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT assignment_json FROM executor_session_assignments \
             WHERE org_id = {org_bind} AND assignment_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id.as_str())
            .bind(assignment_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        row.map(|row| serde_json::from_str(row.try_get("assignment_json")?).map_err(Error::from))
            .transpose()
    }

    /// Admit an executor assignment only when it is bound to an existing
    /// managed obligation's current generation and durable executor identity.
    /// This is the checked initial-assignment path; continuation replacements
    /// are admitted atomically by [`Self::admit_continuation`].
    pub async fn admit_current_assignment(
        &self,
        assignment: &ExecutorSessionAssignment,
    ) -> Result<()> {
        assignment.validate().map_err(|error| Error::generic(error.to_string()))?;
        let (org_id, mut tx) = self
            .begin_lifecycle_operation(
                assignment.session_id(),
                SessionObligationLifecycleOperation::AdmitAssignment,
            )
            .await?;
        // Serialize the first source read through assignment publication with
        // terminal/claim writes. SQLite must acquire its writer reservation
        // before establishing a read snapshot; PostgreSQL locks the actual row.
        // https://www.sqlite.org/lang_transaction.html
        // https://www.postgresql.org/docs/current/explicit-locking.html#LOCKING-ROWS
        if !self
            .lock_payload_lifecycle(
                &org_id,
                &mut tx,
                assignment.session_id(),
                SessionObligationLifecycleOperation::AdmitAssignment,
            )
            .await?
        {
            return Err(Error::generic(
                "executor assignment source obligation does not exist",
            ));
        }
        let source = get_obligation_in_tx(&mut tx, org_id.as_str(), assignment.session_id())
            .await?
            .ok_or_else(|| {
                Error::generic("executor assignment source obligation does not exist")
            })?;
        if source.management_mode != ObligationManagementMode::Managed
            || source.desired_progress() == DesiredProgress::Terminal
            || source.profile_generation != assignment.profile_generation()
            || source.execution_epoch != assignment.execution_epoch()
            || source.executor_id.as_deref() != Some(assignment.executor_id())
        {
            return Err(Error::generic(
                "executor assignment does not match an open managed obligation's current profile, epoch, and executor",
            ));
        }
        if let Some(probe) = self.lifecycle_probe.as_ref() {
            probe.assignment_validated(assignment.session_id()).await;
        }
        let now = db_now_conn(&mut tx).await?;
        insert_assignment_in_tx(&mut tx, org_id.as_str(), assignment, None, &now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Atomically admit a transition/fork and all supplied executor/resource
    /// obligations. Retrying the root key returns the original identities.
    pub async fn admit_continuation(
        &self,
        admission: &ContinuationAdmission,
    ) -> Result<ContinuationAdmissionResult> {
        admission
            .operation
            .validate()
            .map_err(|error| Error::generic(error.to_string()))?;
        validate_continuation_redaction(&admission.operation, admission.approval.as_ref(), None)?;
        let resource_count = admission.fork.as_ref().map_or_else(
            || admission.target_resource_plans.len(),
            |fork| fork.resource_plans.len(),
        );
        let (org_id, mut tx) = self.begin_operation().await?;
        if !conn_is_postgres(tx.as_mut()) {
            // The version lookup must not establish a DEFERRED SQLite read
            // snapshot before a competing WAL writer commits. Acquire its
            // write serialization first; do not revalidate a legacy retry's
            // current source state here (the immutable replay binding follows).
            lock_obligation_in_tx(&mut tx, &org_id, admission.operation.source_session_id())
                .await?;
        }
        let existing = get_continuation_by_root_in_tx(
            &mut tx,
            org_id.as_str(),
            &admission.root_idempotency_key,
        )
        .await?;
        let effect_identity_version =
            existing.as_ref().map_or(2, |stored| stored.effect_identity_version);
        let effects = ContinuationEffectIds::derive_version(
            &self.tenant,
            &admission.root_idempotency_key,
            resource_count,
            effect_identity_version,
        )?;
        if admission.operation.operation_id() != effects.operation_id {
            return Err(Error::generic(
                "continuation operation id must be derived from the root idempotency key",
            ));
        }
        validate_continuation_admission(admission, &effects)?;

        let now = db_now_conn(&mut tx).await?;
        let initial = StoredContinuationOperation {
            operation: admission.operation.clone(),
            approval: admission.approval.clone(),
            target_profile_generation: admission.target_profile_generation,
            root_idempotency_key: admission.root_idempotency_key.clone(),
            effect_identity_version,
            claim_owner_id: None,
            claim_epoch: 0,
            claim_lease_deadline: None,
            attempt: 0,
            blocker_json: None,
            created_at: now.clone(),
            updated_at: now.clone(),
            revision: 0,
        };
        let operation_insert =
            insert_continuation_in_tx(&mut tx, org_id.as_str(), &initial, &now).await?;
        if !operation_insert.inserted {
            ensure_continuation_replay_matches(
                &mut tx,
                org_id.as_str(),
                admission,
                &effects,
                &operation_insert.stored,
            )
            .await?;
            let result = continuation_admission_result_in_tx(
                &mut tx,
                org_id.as_str(),
                &effects,
                operation_insert.stored.operation.kind() == ContinuationOperationKind::Fork,
                true,
            )
            .await?;
            tx.commit().await?;
            return Ok(result);
        }

        let source = lock_and_validate_continuation_source_in_tx(
            &mut tx,
            org_id.as_str(),
            &admission.operation,
        )
        .await?;
        validate_continuation_source_binding(admission, &source)?;
        validate_agent_request_authority(&admission.operation, &source)?;
        if admission.operation.kind() == ContinuationOperationKind::InProcessModelSwitch {
            ensure_current_assignment_exists_in_tx(&mut tx, org_id.as_str(), &source).await?;
        }
        if admission.operation.kind() != ContinuationOperationKind::Fork {
            ensure_no_competing_in_place_continuation_in_tx(
                &mut tx,
                org_id.as_str(),
                &admission.operation,
            )
            .await?;
        }

        if let Some(assignment) = admission.target_assignment.as_ref() {
            insert_assignment_in_tx(
                &mut tx,
                org_id.as_str(),
                assignment,
                Some(admission.operation.operation_id()),
                &now,
            )
            .await?;
        }

        if !admission.target_resource_plans.is_empty() {
            insert_resource_plans_in_tx(
                &mut tx,
                org_id.as_str(),
                &admission.target_resource_plans,
                &effects.resource_intent_ids,
                &now,
            )
            .await?;
        }

        if let Some(fork) = admission.fork.as_ref() {
            insert_managed_obligation(&mut tx, org_id.as_str(), &fork.child_obligation, &now)
                .await?;
            insert_assignment_in_tx(
                &mut tx,
                org_id.as_str(),
                &fork.child_assignment,
                Some(admission.operation.operation_id()),
                &now,
            )
            .await?;
            insert_resource_plans_in_tx(
                &mut tx,
                org_id.as_str(),
                &fork.resource_plans,
                &effects.resource_intent_ids,
                &now,
            )
            .await?;
        }

        let result = continuation_admission_result_in_tx(
            &mut tx,
            org_id.as_str(),
            &effects,
            admission.operation.kind() == ContinuationOperationKind::Fork,
            false,
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }
}

/// Judge terminal evidence again at the durable boundary, against the
/// obligation as recorded (§8, SS-14): the caller's acceptance flags are
/// not trusted.
fn judge_terminal_evidence(
    obligation: &SessionObligation,
    evidence: &TerminalEvidence,
) -> Result<()> {
    let recorded_revision = obligation.capability_revision.as_deref().unwrap_or_default();
    let observation = match evidence {
        TerminalEvidence::Completion { acceptance } => {
            if acceptance.capability_revision != recorded_revision {
                return Err(Error::Conflict(format!(
                    "the completion acceptance names capability revision '{}', but the \
                     obligation recorded '{recorded_revision}'",
                    acceptance.capability_revision
                )));
            }
            if !proof_names_recorded_identity(&acceptance.proof, &obligation.native_identities) {
                return Err(Error::Conflict(
                    "the completion proof names no identity the obligation recorded".to_string(),
                ));
            }
            TerminalObservation::CompletionProof {
                proof: acceptance.proof.clone(),
            }
        }
        TerminalEvidence::AuthorizedAction { acceptance } => {
            TerminalObservation::AuthorizedTerminalAction {
                action: acceptance.action.clone(),
            }
        }
    };
    let judged = ah_recovery_capability::judge_execution_end(
        ah_recovery_capability::registry(),
        recorded_revision,
        observation,
    );
    if !judged.obligation_may_close() {
        return Err(Error::Conflict(format!(
            "the recorded capability revision refuses the terminal evidence: {:?}",
            judged.verdict
        )));
    }
    Ok(())
}

/// Whether `proof` names one of the identities the obligation recorded
/// (§8: the proof belongs to the same session). A protocol terminal event
/// names the native, ACP, remote-thread or conversation id; a provider job
/// state names the provider job or remote thread; a native final result
/// names the native session or conversation id.
fn proof_names_recorded_identity(
    proof: &CompletionProof,
    identities: &NativeSessionIdentities,
) -> bool {
    let (named, candidates) = match proof {
        CompletionProof::ProtocolTerminal {
            session_identity, ..
        } => (
            session_identity,
            [
                &identities.native_session_id,
                &identities.acp_session_id,
                &identities.remote_thread_id,
                &identities.conversation_id,
            ]
            .to_vec(),
        ),
        CompletionProof::ProviderTerminalJob { job_identity, .. } => (
            job_identity,
            [&identities.provider_job_id, &identities.remote_thread_id].to_vec(),
        ),
        CompletionProof::NativeFinalResult {
            native_identity, ..
        } => (
            native_identity,
            [&identities.native_session_id, &identities.conversation_id].to_vec(),
        ),
    };
    candidates.into_iter().flatten().any(|recorded| recorded == named)
}

fn publisher_fencing_decision_id(evidence: &TerminalEvidence) -> &str {
    match evidence {
        TerminalEvidence::Completion { acceptance } => &acceptance.publisher_fencing_decision_id,
        TerminalEvidence::AuthorizedAction { acceptance } => {
            &acceptance.publisher_fencing_decision_id
        }
    }
}

/// The open in-place (non-fork) continuation operations of a session. A
/// fork's parent is unchanged by the fork, so a fork never races the
/// parent's terminal commit (§7.8).
async fn open_in_place_continuations_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
) -> Result<Vec<StoredContinuationOperation>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {CONTINUATION_SELECT} FROM session_continuation_operations \
             WHERE org_id = {org_bind} AND source_session_id = ? AND operation_kind <> 'fork' \
               AND operation_state NOT IN ('committed', 'cancelled') ORDER BY operation_id"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(row_to_continuation)
        .collect()
}

/// A terminal commit won: the session's recovery attempts not yet launched are
/// cancelled, with their unconsumed instructions (SS-14).
async fn cancel_recovery_before_launch_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
    now: &str,
) -> Result<()> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_recovery_attempts SET state = 'cancelled', \
             request_disposition = 'superseded_by_terminal', \
             instruction_delivery = CASE WHEN instruction_delivery = 'persisted' \
                 THEN 'cancelled' ELSE instruction_delivery END, \
             updated_at = ? \
             WHERE org_id = {org_bind} AND session_id = ? AND state = 'planned'"
        ),
    );
    sqlx::query(&sql)
        .bind(now)
        .bind(org_id)
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A terminal commit won before an in-place continuation fenced its
/// source: the operation is cancelled through its checked state machine
/// (`cancelling`, then `cancelled`). Its committed assignment and resource
/// intents stay, as cleanup obligations (§7.8).
async fn cancel_continuation_before_launch_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    stored: StoredContinuationOperation,
    now: &str,
) -> Result<()> {
    let mut operation = stored.operation;
    let evidence = operation.evidence().clone();
    for next in [
        ContinuationOperationState::Cancelling,
        ContinuationOperationState::Cancelled,
    ] {
        operation
            .transition_to(next, evidence.clone())
            .map_err(|error| Error::generic(error.to_string()))?;
    }
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_continuation_operations SET operation_state = ?, operation_json = ?, \
             updated_at = ?, revision = revision + 1 \
             WHERE org_id = {org_bind} AND operation_id = ? AND revision = ?"
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(enum_tag(&operation.state())?)
        .bind(serde_json::to_string(&operation)?)
        .bind(now)
        .bind(org_id)
        .bind(operation.operation_id())
        .bind(as_i64(stored.revision, "revision")?)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(cas_lost(
            "cancel continuation",
            operation.source_session_id(),
        ));
    }
    Ok(())
}

fn validate_recovery_authority(authority: &RecoveryClaimAuthority) -> Result<()> {
    require_non_empty("recovery claim owner", &authority.owner_id)?;
    require_non_empty("recovery claim lease deadline", &authority.lease_deadline)?;
    if authority.claim_epoch == 0 {
        return Err(Error::generic(
            "recovery publication requires a nonzero claim fencing epoch",
        ));
    }
    if authority.recovery_attempt == 0 {
        return Err(Error::generic(
            "recovery publication requires a nonzero claimed attempt number",
        ));
    }
    Ok(())
}

/// Lock and revalidate the current recovery claim before inserting a related
/// durable effect. The no-op update is portable across SQLite/PostgreSQL and
/// serializes a competing terminal transition with the subsequent insert.
async fn require_current_recovery_claim_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
    authority: &RecoveryClaimAuthority,
    now: &str,
) -> Result<SessionObligation> {
    validate_recovery_authority(authority)?;
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_obligations SET claim_owner_id = claim_owner_id \
             WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
               AND desired_progress = 'progressing' AND observed_execution <> 'live' \
               AND execution_epoch = ? AND claim_epoch = ? AND claim_owner_id = ? \
               AND claim_lease_deadline = ? AND claim_lease_deadline > ? \
               AND recovery_cause = ? AND recovery_attempt = ? AND revision = ?"
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .bind(as_i64(authority.execution_epoch, "execution_epoch")?)
        .bind(as_i64(authority.claim_epoch, "claim_epoch")?)
        .bind(&authority.owner_id)
        .bind(&authority.lease_deadline)
        .bind(now)
        .bind(enum_tag(&authority.recovery_cause)?)
        .bind(as_i64(authority.recovery_attempt, "recovery_attempt")?)
        .bind(as_i64(authority.obligation_revision, "revision")?)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(cas_lost("publish recovery state", session_id));
    }
    get_obligation_in_tx(tx, org_id, session_id)
        .await?
        .ok_or_else(|| Error::generic("claimed obligation vanished during recovery publication"))
}

/// The instruction a claim may persist (SS-10, SS-12): this session's, of
/// the claimed generation, stating the claimed cause, attributed to the
/// session supervisor.
fn validate_instruction_for_claim(
    session_id: &str,
    authority: &RecoveryClaimAuthority,
    cause: RecoveryCause,
    instruction: &RecoveryInstruction,
) -> Result<()> {
    if instruction.identity().session_id != session_id {
        return Err(Error::generic(
            "the recovery instruction belongs to another session",
        ));
    }
    if instruction.recovery_generation() != authority.recovery_attempt {
        return Err(Error::generic(
            "the recovery instruction is not the claimed generation's",
        ));
    }
    if instruction.cause() != cause {
        return Err(Error::generic(
            "the recovery instruction does not state the claimed recovery cause",
        ));
    }
    if instruction.attribution() != InstructionAttribution::SUPERVISOR {
        return Err(Error::generic(
            "a recovery instruction is attributed to the session supervisor",
        ));
    }
    Ok(())
}

/// Lock the obligation row and check that `authority` is the session's
/// current recovery generation: the obligation is open and progressing, and
/// its epoch, claim epoch, owner, attempt number and unexpired lease are the
/// claim's. Unlike [`require_current_recovery_claim_in_tx`], it admits a
/// row whose revision moved on or whose replacement is already live, because
/// launching and delivering happen after the claim's own status updates.
async fn require_current_recovery_generation_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
    authority: &RecoveryClaimAuthority,
    now: &str,
) -> Result<()> {
    validate_recovery_authority(authority)?;
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_obligations SET claim_owner_id = claim_owner_id \
             WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
               AND desired_progress = 'progressing' \
               AND execution_epoch = ? AND claim_epoch = ? AND claim_owner_id = ? \
               AND claim_lease_deadline = ? AND claim_lease_deadline > ? \
               AND recovery_attempt = ?"
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .bind(as_i64(authority.execution_epoch, "execution_epoch")?)
        .bind(as_i64(authority.claim_epoch, "claim_epoch")?)
        .bind(&authority.owner_id)
        .bind(&authority.lease_deadline)
        .bind(now)
        .bind(as_i64(authority.recovery_attempt, "recovery_attempt")?)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(cas_lost(
            "act for the current recovery generation",
            session_id,
        ));
    }
    Ok(())
}

/// The attempt `effect_key` names, which must be the claimed generation's.
async fn claimed_generation_attempt_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
    authority: &RecoveryClaimAuthority,
    effect_key: &str,
) -> Result<RecoveryAttempt> {
    get_recovery_attempt_in_tx(tx, org_id, effect_key)
        .await?
        .filter(|attempt| {
            attempt.session_id == session_id
                && attempt.attempt_number == authority.recovery_attempt
                && attempt.execution_epoch == authority.execution_epoch
        })
        .ok_or_else(|| {
            Error::generic(format!(
                "recovery attempt '{effect_key}' is not the claimed generation's attempt"
            ))
        })
}

fn require_non_empty(name: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        Err(Error::generic(format!("{name} must not be empty")))
    } else {
        Ok(())
    }
}

fn validate_payload_identity_set(payloads: &[ActivationPayloadIdentity]) -> Result<()> {
    // Cardinality belongs to the runtime classification: installed-managed
    // capsules require at least one payload, while development/source
    // capsules require exactly zero. `RedactedLaunchCapsule::validate`
    // enforces that split before calling this shape/uniqueness validator.
    let mut components = BTreeSet::new();
    for payload in payloads {
        require_non_empty("activation_payload.component", &payload.component)?;
        require_non_empty("activation_payload.version", &payload.version)?;
        require_non_empty("activation_payload.root", &payload.root)?;
        if let ActivationPayloadSource::ImmutablePackageRoot { channel, gc_root } = &payload.source
        {
            require_non_empty("activation_payload.source.channel", channel)?;
            if let Some(gc_root) = gc_root {
                require_non_empty("activation_payload.source.gc_root", gc_root)?;
            }
        }
        if !components.insert(payload.component.as_str()) {
            return Err(Error::generic(
                "activation payload components must be unique within a launch capsule",
            ));
        }
    }
    Ok(())
}

fn canonical_payload_identity_set(
    payloads: &[ActivationPayloadIdentity],
) -> BTreeSet<(String, String, String, ActivationPayloadSource)> {
    payloads
        .iter()
        .map(|payload| {
            (
                payload.component.clone(),
                payload.version.clone(),
                payload.root.clone(),
                payload.source.clone(),
            )
        })
        .collect()
}

fn is_secret_reference(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.len() == value.len()
        && ["secret://", "vault://", "credential-ref:"].iter().any(|prefix| {
            trimmed.strip_prefix(prefix).is_some_and(|suffix| {
                !suffix.is_empty() && !suffix.chars().any(char::is_whitespace)
            })
        })
}

fn is_digest_reference(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn validate_digest_reference(value: &str, context: &str) -> Result<()> {
    if is_digest_reference(value) {
        Ok(())
    } else {
        Err(Error::generic(format!(
            "{context} must use canonical sha256:<64 lowercase hex> form"
        )))
    }
}

fn is_environment_key(value: &str) -> bool {
    let mut characters = value.chars();
    characters
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn is_environment_reference(value: &str) -> bool {
    value.strip_prefix("env://").is_some_and(is_environment_key)
}

fn is_safe_sensitive_value(value: &str) -> bool {
    let value = value.trim();
    let lowered = value.to_ascii_lowercase();
    let material = ["bearer ", "basic "]
        .iter()
        .find_map(|prefix| lowered.strip_prefix(prefix).map(|_| &value[prefix.len()..]))
        .unwrap_or(value)
        .trim();
    is_secret_reference(material)
        || is_digest_reference(material)
        || is_environment_reference(material)
}

fn normalized_sensitive_name(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_sensitive_name(value: &str) -> bool {
    let normalized = normalized_sensitive_name(value);
    if matches!(normalized.as_str(), "auth" | "authentication") {
        return true;
    }
    [
        "apikey",
        "accesstoken",
        "authtoken",
        "bearertoken",
        "clientsecret",
        "credential",
        "password",
        "passwd",
        "proxyauthorization",
        "authorization",
        "secret",
        "token",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
}

fn is_sensitive_option(value: &str) -> bool {
    if value == "-u" {
        return true;
    }
    matches!(
        normalized_sensitive_name(value).as_str(),
        "apikey"
            | "apitoken"
            | "token"
            | "accesstoken"
            | "authtoken"
            | "password"
            | "passwd"
            | "secret"
            | "clientsecret"
            | "credential"
            | "credentials"
            | "authorization"
            | "proxyauthorization"
            | "user"
            | "proxyuser"
    )
}

/// Whether the option at `value`, followed by `next`, is an option *named for*
/// a credential that takes one as its value, whatever its prefix:
/// `--llm-api-key`, `--auth-token`, `--db-password`.
///
/// Two shapes of name are not credentials and stay out of the rule, so a
/// legitimate argument is never refused or swallowed with its neighbour: a
/// quantity (`--max-token 4096`; plural names such as `--max-tokens` never end
/// in the suffix), and a boolean flag (`--show-token --model x`), recognised
/// by being followed by another long option or by nothing. A credential value
/// that itself begins with `--` is not a realistic secret; one that begins
/// with a single `-` is still validated as a value.
fn is_credential_named_option(value: &str, next: Option<&str>) -> bool {
    if !value.starts_with('-') {
        return false;
    }
    let normalized = normalized_sensitive_name(value);
    let quantity = ["max", "min", "num", "limit", "total", "budget", "count"]
        .iter()
        .any(|prefix| normalized.starts_with(prefix));
    !quantity
        && ["apikey", "token", "password", "passwd", "secret"]
            .iter()
            .any(|suffix| normalized.ends_with(suffix))
        && next.is_some_and(|next| !next.starts_with("--"))
}

fn validate_sensitive_value(value: &str, context: &str) -> Result<()> {
    if is_safe_sensitive_value(value) {
        Ok(())
    } else {
        Err(Error::generic(format!(
            "{context} must contain only a secret, environment, credential reference, or digest"
        )))
    }
}

fn validate_header_argument(value: &str) -> Result<()> {
    require_non_empty("launch header argument", value)?;
    if let Some((name, header_value)) = value.split_once(':') {
        if is_sensitive_name(name) {
            return validate_sensitive_value(header_value, "sensitive launch header");
        }
    }
    validate_embedded_sensitive_text(value, "launch header argument")
}

fn validate_environment_argument(value: &str) -> Result<()> {
    let (key, configured) = value
        .split_once('=')
        .map_or((value, None), |(key, configured)| (key, Some(configured)));
    if !is_environment_key(key) {
        return Err(Error::generic(
            "launch environment arguments must name a canonical environment key",
        ));
    }
    if let Some(configured) = configured {
        validate_sensitive_value(configured, "launch environment argument")?;
    }
    Ok(())
}

fn validate_embedded_sensitive_text(value: &str, context: &str) -> Result<()> {
    let value = value.trim();
    if value.is_empty()
        || is_secret_reference(value)
        || is_digest_reference(value)
        || is_environment_reference(value)
        || value.strip_prefix("-u").is_some_and(is_safe_sensitive_value)
    {
        return Ok(());
    }
    // Structured and string-encoded JSON is handled by the bounded recursive
    // walker. Applying delimiter heuristics first would reject safe values
    // such as {"apiKey":"secret://..."} because of their JSON punctuation.
    if looks_like_json(value) {
        return Ok(());
    }
    if value.contains('%') {
        let decoded = percent_decode(value, context)?;
        if decoded != value {
            if looks_like_json(decoded.trim()) {
                reject_inline_secret(&serde_json::Value::String(decoded), context)?;
            } else {
                validate_embedded_sensitive_text(&decoded, context)?;
            }
        }
    }
    let lowered = value.to_ascii_lowercase();
    if lowered.starts_with("capability-token:") {
        return Err(Error::generic(format!(
            "{context} contains an inline capability token"
        )));
    }
    for scheme in ["bearer ", "basic "] {
        if let Some(offset) = lowered.find(scheme) {
            validate_sensitive_value(&value[offset..], context)?;
        }
    }
    if let Some((name, configured)) = value.split_once(':') {
        if !name.contains('=') && is_sensitive_name(name) {
            validate_sensitive_value(configured, context)?;
        }
    }
    if let Some(scheme_end) = value.find("://") {
        let authority = &value[scheme_end + 3..];
        let authority = authority.split(['/', '?', '#']).next().unwrap_or(authority);
        if authority.split_once('@').is_some_and(|(userinfo, _)| userinfo.contains(':')) {
            return Err(Error::generic(format!(
                "{context} contains URL user-info credentials"
            )));
        }
    }
    for segment in value.split(['?', '&', ';', ' ']) {
        if let Some((name, configured)) = segment.split_once('=') {
            if is_sensitive_name(name.trim_start_matches('-')) {
                validate_sensitive_value(configured, context)?;
            }
        }
    }
    Ok(())
}

fn validate_launch_arguments(arguments: &[String]) -> Result<()> {
    let mut index = 0;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        require_non_empty("launch argument", argument)?;
        let lowered = argument.to_ascii_lowercase();
        if lowered == "--header" || argument == "-H" {
            let header = arguments
                .get(index + 1)
                .ok_or_else(|| Error::generic("launch header option is missing its value"))?;
            validate_header_argument(header)?;
            index += 2;
            continue;
        }
        if let Some(header) = argument
            .strip_prefix("--header=")
            .or_else(|| argument.strip_prefix("--HEADER="))
        {
            validate_header_argument(header)?;
            index += 1;
            continue;
        }
        if argument.starts_with("-H") && argument.len() > 2 {
            validate_header_argument(&argument[2..])?;
            index += 1;
            continue;
        }
        if matches!(lowered.as_str(), "--env" | "-e") {
            let environment = arguments
                .get(index + 1)
                .ok_or_else(|| Error::generic("launch environment option is missing its value"))?;
            validate_environment_argument(environment)?;
            index += 2;
            continue;
        }
        if matches!(lowered.as_str(), "basic" | "bearer") {
            let credential = arguments.get(index + 1).ok_or_else(|| {
                Error::generic("positional authorization scheme is missing its reference")
            })?;
            validate_sensitive_value(credential, "positional authorization credential")?;
            index += 2;
            continue;
        }
        if lowered.starts_with("-u") && argument.len() > 2 {
            validate_sensitive_value(&argument[2..], "compact user credential option")?;
            index += 1;
            continue;
        }
        if let Some(environment) =
            lowered.strip_prefix("--env=").map(|_| &argument["--env=".len()..])
        {
            validate_environment_argument(environment)?;
            index += 1;
            continue;
        }
        if is_sensitive_option(argument)
            || is_credential_named_option(argument, arguments.get(index + 1).map(String::as_str))
        {
            let configured = arguments.get(index + 1).ok_or_else(|| {
                Error::generic("sensitive launch option is missing its reference")
            })?;
            validate_sensitive_value(configured, "sensitive launch option")?;
            index += 2;
            continue;
        }
        if let Some((name, configured)) = argument.split_once('=') {
            if is_sensitive_name(name.trim_start_matches('-')) {
                validate_sensitive_value(configured, "sensitive launch option")?;
                index += 1;
                continue;
            }
        }
        validate_embedded_sensitive_text(argument, "launch argument")?;
        index += 1;
    }
    Ok(())
}

/// Project a launch command line onto the form a [`RedactedLaunchCapsule`]
/// may store: every construct [`validate_launch_arguments`] would refuse as an
/// inline secret is removed, so the projection is accepted by admission by
/// construction and is returned unchanged when the input was already safe.
///
/// A sensitive option (`--llm-api-key`, `--token`, a `bearer` scheme, an
/// `Authorization` header, `-u` credentials, ...) is dropped together with its
/// value unless that value is a credential reference, a digest or an
/// `env://` reference. An `--env NAME=value` whose value is inline keeps only
/// `NAME`: the name is recorded, the value never. Any other argument the
/// embedded-secret scan refuses (URL user-info, capability tokens, ...) is
/// dropped. This is the one redaction every production launch adapter uses;
/// secrets must stay out of the capsule by being absent, not by being masked,
/// because a masked value would fail the validator that guards the ledger.
pub fn redact_launch_arguments(arguments: &[String]) -> Vec<String> {
    let mut redacted = Vec::with_capacity(arguments.len());
    let mut index = 0;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        let lowered = argument.to_ascii_lowercase();
        let next = arguments.get(index + 1).map(String::as_str);
        // Options whose following argument is their value.
        let separate_value: Option<fn(&str) -> Result<()>> =
            if lowered == "--header" || argument == "-H" {
                Some(validate_header_argument)
            } else if matches!(lowered.as_str(), "--env" | "-e") {
                Some(validate_environment_argument)
            } else if matches!(lowered.as_str(), "basic" | "bearer") {
                Some(|value| validate_sensitive_value(value, "positional authorization credential"))
            } else if is_sensitive_option(argument) || is_credential_named_option(argument, next) {
                Some(|value| validate_sensitive_value(value, "sensitive launch option"))
            } else {
                None
            };
        if let Some(validate) = separate_value {
            if let Some(value) = next {
                if validate(value).is_ok() {
                    redacted.push(argument.to_string());
                    redacted.push(value.to_string());
                } else if matches!(lowered.as_str(), "--env" | "-e") {
                    // Keep the variable's name, never its value.
                    let name = value.split_once('=').map_or(value, |(name, _)| name);
                    if is_environment_key(name) {
                        redacted.push(argument.to_string());
                        redacted.push(name.to_string());
                    }
                }
            }
            index += 2;
            continue;
        }
        let compact_ok = if let Some(header) = argument
            .strip_prefix("--header=")
            .or_else(|| argument.strip_prefix("--HEADER="))
        {
            validate_header_argument(header).is_ok()
        } else if argument.starts_with("-H") && argument.len() > 2 {
            validate_header_argument(&argument[2..]).is_ok()
        } else if lowered.starts_with("-u") && argument.len() > 2 {
            validate_sensitive_value(&argument[2..], "compact user credential option").is_ok()
        } else if lowered.starts_with("--env=") {
            let value = &argument["--env=".len()..];
            if validate_environment_argument(value).is_ok() {
                true
            } else {
                let name = value.split_once('=').map_or(value, |(name, _)| name);
                if is_environment_key(name) {
                    redacted.push(format!("--env={name}"));
                }
                index += 1;
                continue;
            }
        } else if let Some((name, configured)) = argument
            .split_once('=')
            .filter(|(name, _)| is_sensitive_name(name.trim_start_matches('-')))
        {
            let _ = name;
            validate_sensitive_value(configured, "sensitive launch option").is_ok()
        } else {
            validate_embedded_sensitive_text(argument, "launch argument").is_ok()
        };
        if compact_ok {
            redacted.push(argument.to_string());
        }
        index += 1;
    }
    redacted
}

fn validate_continuation_redaction(
    operation: &SessionContinuationOperation,
    approval: Option<&ContinuationApproval>,
    blocker_json: Option<&str>,
) -> Result<()> {
    if let Some(reference) = operation.target_profile().provider_account_reference.as_deref() {
        if !is_secret_reference(reference) {
            return Err(Error::generic(
                "provider account references must use a secret://, vault://, or credential-ref: identity",
            ));
        }
    }
    if let Some(approval) = approval {
        for (name, value) in [
            ("approval.approval_id", approval.approval_id.as_str()),
            ("approval.decision", approval.decision.as_str()),
            ("approval.policy_digest", approval.policy_digest.as_str()),
            (
                "approval.decided_by_principal_id",
                approval.decided_by_principal_id.as_str(),
            ),
            ("approval.decided_at", approval.decided_at.as_str()),
        ] {
            require_non_empty(name, value)?;
        }
    }
    reject_inline_secret(&serde_json::to_value(operation)?, "continuation operation")?;
    if let Some(approval) = approval {
        reject_inline_secret(&serde_json::to_value(approval)?, "continuation approval")?;
    }
    if let Some(blocker_json) = blocker_json {
        let blocker: serde_json::Value = serde_json::from_str(blocker_json)
            .map_err(|error| Error::generic(format!("blocker_json must be valid JSON: {error}")))?;
        reject_inline_secret(&blocker, "continuation blocker")?;
    }
    Ok(())
}

fn reject_inline_secret(value: &serde_json::Value, context: &str) -> Result<()> {
    let document_bytes = serde_json::to_vec(value)?.len();
    if document_bytes > MAX_REDACTION_DOCUMENT_BYTES {
        return Err(Error::generic(format!(
            "{context} exceeds the bounded redaction document size",
        )));
    }
    let mut budget = RedactionBudget::default();
    reject_inline_secret_bounded(value, context, 0, &mut budget)
}

#[derive(Default)]
struct RedactionBudget {
    embedded_json_bytes: usize,
}

fn reject_inline_secret_bounded(
    value: &serde_json::Value,
    context: &str,
    depth: usize,
    budget: &mut RedactionBudget,
) -> Result<()> {
    if depth > MAX_REDACTION_DEPTH {
        return Err(Error::generic(format!(
            "{context} exceeds the bounded redaction nesting depth",
        )));
    }
    match value {
        serde_json::Value::Array(values) => {
            for value in values {
                reject_inline_secret_bounded(value, context, depth + 1, budget)?;
            }
        }
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                if normalized_sensitive_name(key).contains("digest") {
                    let digest = value.as_str().ok_or_else(|| {
                        Error::generic(format!(
                            "{context} digest field '{key}' must be a canonical string",
                        ))
                    })?;
                    validate_digest_reference(digest, &format!("{context} digest field '{key}'"))?;
                }
                if is_sensitive_name(key) {
                    if let Some(raw) = value.as_str() {
                        validate_sensitive_value(
                            raw,
                            &format!("{context} credential field '{key}'"),
                        )?;
                    } else if !value.is_null() {
                        return Err(Error::generic(format!(
                            "{context} contains a non-reference credential value in '{key}'",
                        )));
                    }
                }
                reject_inline_secret_bounded(value, context, depth + 1, budget)?;
            }
        }
        serde_json::Value::String(raw) => {
            validate_embedded_sensitive_text(raw, context)?;
            reject_embedded_json(raw, context, depth + 1, budget)?;
        }
        _ => {}
    }
    Ok(())
}

fn reject_embedded_json(
    raw: &str,
    context: &str,
    depth: usize,
    budget: &mut RedactionBudget,
) -> Result<()> {
    let candidate = raw.trim();
    if !looks_like_json(candidate) {
        return Ok(());
    }
    if candidate.len() > MAX_EMBEDDED_JSON_BYTES {
        return Err(Error::generic(format!(
            "{context} contains an oversized embedded JSON value",
        )));
    }
    budget.embedded_json_bytes = budget
        .embedded_json_bytes
        .checked_add(candidate.len())
        .ok_or_else(|| Error::generic(format!("{context} redaction size overflow")))?;
    if budget.embedded_json_bytes > MAX_TOTAL_EMBEDDED_JSON_BYTES {
        return Err(Error::generic(format!(
            "{context} exceeds the cumulative embedded JSON redaction budget",
        )));
    }
    let parsed = serde_json::from_str::<serde_json::Value>(candidate).map_err(|error| {
        Error::generic(format!(
            "{context} contains malformed JSON-like credential material: {error}",
        ))
    })?;
    reject_inline_secret_bounded(&parsed, context, depth, budget)
}

fn looks_like_json(value: &str) -> bool {
    value.starts_with('{') || value.starts_with('[') || value.starts_with('"')
}

fn percent_decode(value: &str, context: &str) -> Result<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = bytes.get(index + 1).and_then(|byte| hex_value(*byte));
        let low = bytes.get(index + 2).and_then(|byte| hex_value(*byte));
        let (Some(high), Some(low)) = (high, low) else {
            return Err(Error::generic(format!(
                "{context} contains malformed percent encoding"
            )));
        };
        decoded.push((high << 4) | low);
        index += 3;
    }
    String::from_utf8(decoded)
        .map_err(|_| Error::generic(format!("{context} contains non-UTF-8 percent encoding")))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn uuid_bind(conn: &mut sqlx::AnyConnection) -> &'static str {
    if conn_is_postgres(conn) {
        "CAST(? AS UUID)"
    } else {
        "?"
    }
}

fn as_i64(value: u64, name: &str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::generic(format!("{name} exceeds database range")))
}

fn as_u64(value: i64, name: &str) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::generic(format!("negative {name} in database")))
}

fn as_u32(value: i64, name: &str) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::generic(format!("invalid {name} in database")))
}

fn parse_optional_db_bool(value: Option<String>, name: &str) -> Result<Option<bool>> {
    value
        .map(|value| match value.as_str() {
            "1" | "true" | "TRUE" | "t" => Ok(true),
            "0" | "false" | "FALSE" | "f" => Ok(false),
            other => Err(Error::generic(format!(
                "invalid {name} boolean '{other}' in database"
            ))),
        })
        .transpose()
}

fn enum_tag<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_value(value)?
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| Error::generic("enum did not serialize to a string tag"))
}

fn enum_from_tag<T: DeserializeOwned>(value: &str) -> Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(
        value.to_string(),
    ))?)
}

fn terminal_evidence_kind(evidence: &TerminalEvidence) -> &'static str {
    match evidence {
        TerminalEvidence::Completion { .. } => "completion",
        TerminalEvidence::AuthorizedAction { .. } => "authorized_action",
    }
}

fn legacy_effect_id(root: &str, label: &str) -> String {
    let digest = Sha256::digest(format!(
        "agent-harbor/session-supervision/v1\0{root}\0{label}"
    ));
    format!("ss-{}", &format!("{digest:x}")[..32])
}

/// V2 uses UUID bytes rather than spelling, length-framed components rather
/// than separators, and distinct domains for start, continuation and recovery.
/// V1 is only for already-persisted work: changing a provider key on reopen
/// could repeat an irreversible effect whose acknowledgement was lost.
struct EffectNamespace(uuid::Uuid);

impl EffectNamespace {
    fn new(org_id: &str) -> Result<Self> {
        uuid::Uuid::parse_str(org_id)
            .map(Self)
            .map_err(|_| Error::generic("invalid session supervision tenant UUID"))
    }

    fn derive(
        &self,
        version: u64,
        domain: &str,
        session: Option<&str>,
        root: &str,
        label: &str,
    ) -> String {
        if version == 1 {
            return legacy_effect_id(root, label);
        }
        let mut digest = Sha256::new();
        digest.update(b"agent-harbor/session-supervision/v2\0");
        digest.update(self.0.as_bytes());
        for value in [domain, session.unwrap_or(""), root, label] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value.as_bytes());
        }
        format!("ss2-{:x}", digest.finalize())
    }
}

fn validate_effect_identity_version(version: u64) -> Result<()> {
    if matches!(version, 1 | 2) {
        Ok(())
    } else {
        Err(Error::generic(format!(
            "unsupported session effect identity version {version}"
        )))
    }
}

fn canonical_effect_tenant(tenant: &TenantContext) -> TenantContext {
    // Keep malformed input so the fallible operation boundary can reject it.
    // This deliberately does not change TenantId semantics for unrelated stores.
    uuid::Uuid::parse_str(tenant.org_id().as_str())
        .ok()
        .and_then(|id| crate::TenantId::new(id.hyphenated().to_string()).ok())
        .map(TenantContext::new)
        .unwrap_or_else(|| tenant.clone())
}

fn start_effect_id(obligation: &SessionObligation, label: &str) -> Result<String> {
    validate_effect_identity_version(obligation.effect_identity_version)?;
    let root = obligation
        .start_effect_root_id
        .as_deref()
        .ok_or_else(|| Error::generic("managed start has no effect root identity"))?;
    Ok(EffectNamespace::new(&obligation.org_id)?.derive(
        obligation.effect_identity_version,
        "start",
        Some(&obligation.session_id),
        root,
        label,
    ))
}

fn row_effect_identity_version(row: &sqlx::any::AnyRow) -> Result<u64> {
    let version = as_u64(
        row.try_get("effect_identity_version")?,
        "effect_identity_version",
    )?;
    validate_effect_identity_version(version)?;
    Ok(version)
}

fn row_start_effect_id(row: &sqlx::any::AnyRow, root: &str, label: &str) -> Result<String> {
    Ok(EffectNamespace::new(row.try_get("org_id_text")?)?.derive(
        row_effect_identity_version(row)?,
        "start",
        Some(row.try_get("session_id")?),
        root,
        label,
    ))
}

fn cas_lost(action: &str, session_id: &str) -> Error {
    Error::generic(format!(
        "{action} compare-and-swap lost for session obligation '{session_id}'"
    ))
}

async fn mark_allocated_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    current: &SessionObligation,
    fence: &AllocationFence,
    allocation: &AllocatedStart,
) -> Result<SessionObligation> {
    allocation.validate()?;
    let now = db_now_conn(tx).await?;
    let resolution = serde_json::to_string(allocation)?;
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_obligations SET start_phase = 'allocated', execution_id = ?, \
             executor_id = ?, vm_id = ?, container_id = ?, \
             allocation_fence_resolved_at = ?, allocation_fence_resolution = ?, \
             updated_at = ?, revision = revision + 1 \
             WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
               AND desired_progress = 'progressing' \
               AND payload_pin_state IN ('pinned', 'not_required') \
               AND start_phase = 'allocating' AND execution_epoch = ? \
               AND allocation_fence_nonce = ? AND allocation_fence_epoch = ? \
               AND allocation_fence_consumed_at IS NOT NULL \
               AND allocation_fence_resolved_at IS NULL AND revision = ?"
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(&allocation.execution_id)
        .bind(&allocation.executor_id)
        .bind(&allocation.vm_id)
        .bind(&allocation.container_id)
        .bind(&now)
        .bind(&resolution)
        .bind(&now)
        .bind(org_id)
        .bind(&current.session_id)
        .bind(as_i64(current.execution_epoch, "execution_epoch")?)
        .bind(&fence.nonce)
        .bind(as_i64(fence.execution_epoch, "allocation_fence_epoch")?)
        .bind(as_i64(current.revision, "revision")?)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(cas_lost("mark allocation", &current.session_id));
    }
    get_obligation_in_tx(tx, org_id, &current.session_id)
        .await?
        .ok_or_else(|| Error::generic("obligation vanished after allocation writeback"))
}

/// Serialize every filesystem payload transition with terminal publication on
/// the same obligation row. PostgreSQL has an explicit row lock; SQLite takes
/// its database writer reservation with a semantic no-op update before any
/// read, so a later terminal or pin operation cannot observe a stale snapshot.
async fn lock_obligation_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
) -> Result<bool> {
    let org_bind = uuid_bind(tx.as_mut());
    if conn_is_postgres(tx.as_mut()) {
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT 1 AS locked FROM session_obligations \
                 WHERE org_id = {org_bind} AND session_id = ? FOR UPDATE"
            ),
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(&mut **tx)
            .await?
            .is_some())
    } else {
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET payload_pin_state = payload_pin_state \
                 WHERE org_id = {org_bind} AND session_id = ?"
            ),
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .execute(&mut **tx)
            .await?
            .rows_affected()
            == 1)
    }
}

async fn insert_managed_obligation(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    admission: &NewSessionObligation,
    now: &str,
) -> Result<()> {
    admission.validate()?;
    let evidence = admission.state.terminal_evidence();
    let capsule_json = serde_json::to_string(&admission.launch_capsule)?;
    let activation_payload_identity =
        serde_json::to_string(&admission.launch_capsule.activation_payloads)?;
    let payload_pin_state = match &admission.launch_capsule.runtime_payload {
        RuntimePayloadClassification::InstalledManaged => "unpinned",
        RuntimePayloadClassification::DevelopmentSource { .. } => "not_required",
    };
    // This random capability is intentionally persisted only in the ledger.
    // Live-reference manifests contain its domain-separated digest, and a
    // replayed admission retains the original value through ON CONFLICT.
    let payload_release_authority = uuid::Uuid::new_v4().simple().to_string();
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "INSERT INTO session_obligations (obligation_id, org_id, session_id, task_id, branch_id, \
         owner_id, launch_surface_id, management_mode, desired_progress, observed_execution, \
         terminal_evidence_kind, terminal_evidence_json, profile_generation, execution_epoch, \
         agent_software, integration_kind, agent_version_constraint, capability_revision, \
         native_session_id, acp_session_id, remote_thread_id, conversation_id, provider_job_id, \
         launch_capsule_revision, launch_capsule_json, activation_payload_identity, \
         payload_release_authority, payload_pin_state, start_effect_root_id, start_phase, prerequisite_digest, prerequisite_ready_generation, \
         admitted_at, updated_at, last_event_id, revision, effect_identity_version) \
         VALUES (?, {org_bind}, ?, ?, ?, ?, ?, 'managed', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                 ?, ?, ?, ?, ?, ?, 'planned', ?, ?, ?, ?, ?, 0, 2) \
         ON CONFLICT (session_id) DO NOTHING"
        ),
    );
    sqlx::query(&sql)
        .bind(&admission.obligation_id)
        .bind(org_id)
        .bind(&admission.session_id)
        .bind(&admission.task_id)
        .bind(&admission.branch_id)
        .bind(&admission.owner_id)
        .bind(&admission.launch_surface_id)
        .bind(enum_tag(&admission.state.desired_progress())?)
        .bind(enum_tag(&admission.state.observed_execution())?)
        .bind(evidence.map(terminal_evidence_kind))
        .bind(evidence.map(serde_json::to_string).transpose()?)
        .bind(as_i64(admission.profile_generation, "profile_generation")?)
        .bind(as_i64(
            admission.state.current_execution_epoch(),
            "execution_epoch",
        )?)
        .bind(enum_tag(&admission.agent_software)?)
        .bind(&admission.integration_kind)
        .bind(&admission.agent_version_constraint)
        .bind(&admission.capability_revision)
        .bind(&admission.native_identities.native_session_id)
        .bind(&admission.native_identities.acp_session_id)
        .bind(&admission.native_identities.remote_thread_id)
        .bind(&admission.native_identities.conversation_id)
        .bind(&admission.native_identities.provider_job_id)
        .bind(&admission.launch_capsule.revision)
        .bind(&capsule_json)
        .bind(&activation_payload_identity)
        .bind(&payload_release_authority)
        .bind(payload_pin_state)
        .bind(&admission.start_effect_root_id)
        .bind(admission.prerequisite.as_ref().map(|proof| proof.command_digest.as_str()))
        .bind(
            admission
                .prerequisite
                .as_ref()
                .map(|proof| as_i64(proof.ready_generation, "prerequisite_ready_generation"))
                .transpose()?,
        )
        .bind(now)
        .bind(now)
        .bind(&admission.last_event_id)
        .execute(&mut **tx)
        .await?;
    // The first launchs capsule is its own record of the admissions
    // generation and epoch, named current (§3 "Launch capsules").
    launch_capsules::record_admission_capsule_in_tx(tx, org_id, &admission.session_id).await
}

async fn get_payload_release_authority_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
) -> Result<Option<String>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT payload_release_authority FROM session_obligations \
             WHERE org_id = {org_bind} AND session_id = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| row.try_get("payload_release_authority").map_err(Error::from))
        .transpose()
}

fn ensure_admission_matches(
    admission: &NewSessionObligation,
    stored: &SessionObligation,
) -> Result<()> {
    let matches = stored.management_mode == ObligationManagementMode::Managed
        && stored.obligation_id == admission.obligation_id
        && stored.session_id == admission.session_id
        && stored.task_id == admission.task_id
        && stored.branch_id == admission.branch_id
        && stored.owner_id == admission.owner_id
        && stored.launch_surface_id == admission.launch_surface_id
        && stored.profile_generation == admission.profile_generation
        && stored.agent_software == Some(admission.agent_software)
        && stored.integration_kind.as_deref() == Some(admission.integration_kind.as_str())
        && stored.agent_version_constraint.as_deref()
            == Some(admission.agent_version_constraint.as_str())
        && stored.capability_revision.as_deref() == Some(admission.capability_revision.as_str())
        && stored.native_identities == admission.native_identities
        && stored.launch_capsule.as_ref() == Some(&admission.launch_capsule)
        && stored.start_effect_root_id.as_deref() == Some(admission.start_effect_root_id.as_str())
        && stored.prerequisite == admission.prerequisite;
    if matches {
        Ok(())
    } else {
        Err(Error::generic(
            "session id is already bound to a different immutable obligation admission",
        ))
    }
}

async fn get_obligation_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
) -> Result<Option<SessionObligation>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {SESSION_OBLIGATION_SELECT} \
         FROM session_obligations WHERE org_id = {org_bind} AND session_id = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| row_to_obligation(&row))
        .transpose()
}

fn row_to_obligation(row: &sqlx::any::AnyRow) -> Result<SessionObligation> {
    let management_mode = ObligationManagementMode::from_str(row.try_get("management_mode")?)?;
    let desired: DesiredProgress = enum_from_tag(row.try_get("desired_progress")?)?;
    let observed: ObservedExecution = enum_from_tag(row.try_get("observed_execution")?)?;
    let session_id: String = row.try_get("session_id")?;
    let execution_epoch_i64: i64 = row.try_get("execution_epoch")?;
    let execution_epoch = as_u64(execution_epoch_i64, "execution_epoch")?;
    let terminal_json: Option<String> = row.try_get("terminal_evidence_json")?;
    let state = if management_mode == ObligationManagementMode::Managed {
        let raw = serde_json::json!({
            "sessionId": session_id,
            "currentExecutionEpoch": execution_epoch,
            "desiredProgress": desired,
            "observedExecution": observed,
            "terminalEvidence": terminal_json
                .as_deref()
                .map(serde_json::from_str::<TerminalEvidence>)
                .transpose()?,
        });
        Some(serde_json::from_value(raw)?)
    } else {
        None
    };
    let execution_id: Option<String> = row.try_get("execution_id")?;
    let executor_id: Option<String> = row.try_get("executor_id")?;
    let execution_identity = match (execution_id.clone(), executor_id.clone()) {
        (Some(execution_id), Some(executor_id))
            if row.try_get::<Option<String>, _>("runner_manifest_id")?.is_some() =>
        {
            Some(ExecutionIdentity {
                execution_id,
                runner_manifest_id: row.try_get("runner_manifest_id")?,
                native_execution_id: row.try_get("native_execution_id")?,
                process_id: row.try_get("process_id")?,
                process_birth_identity: row.try_get("process_birth_identity")?,
                unix_process_group_id: row.try_get("unix_process_group_id")?,
                unix_cgroup_id: row.try_get("unix_cgroup_id")?,
                vm_id: row.try_get("vm_id")?,
                container_id: row.try_get("container_id")?,
                windows_creation_time: row.try_get("windows_creation_time")?,
                windows_job_object_id: row.try_get("windows_job_object_id")?,
                executor_id,
                daemon_boot_id: row.try_get("daemon_boot_id")?,
                host_boot_id: row.try_get("host_boot_id")?,
                execution_started_at: row.try_get("execution_started_at")?,
            })
        }
        _ => None,
    };
    if let Some(identity) = execution_identity.as_ref() {
        identity.validate()?;
    }
    let blocked_kind: Option<String> = row.try_get("blocked_recovery_kind")?;
    let blocked_recovery = blocked_kind
        .map(|kind| {
            Ok::<BlockedRecovery, Error>(BlockedRecovery {
                kind: enum_from_tag(&kind)?,
                public_reason: row.try_get("blocked_public_reason")?,
                retryable: parse_optional_db_bool(
                    row.try_get("blocked_retryable_text")?,
                    "blocked_retryable",
                )?
                .unwrap_or(false),
                automatic_attempts_exhausted: parse_optional_db_bool(
                    row.try_get("blocked_attempts_exhausted_text")?,
                    "blocked_attempts_exhausted",
                )?
                .unwrap_or(false),
            })
        })
        .transpose()?;
    let prerequisite_digest: Option<String> = row.try_get("prerequisite_digest")?;
    let prerequisite = prerequisite_digest
        .map(|command_digest| {
            let generation: i64 = row.try_get("prerequisite_ready_generation")?;
            Ok::<PrerequisiteReadyProof, Error>(PrerequisiteReadyProof {
                command_digest,
                ready_generation: as_u64(generation, "prerequisite_ready_generation")?,
            })
        })
        .transpose()?;
    let allocation_fence_nonce: Option<String> = row.try_get("allocation_fence_nonce")?;
    let allocation_fence = allocation_fence_nonce
        .map(|nonce| {
            let execution_epoch: i64 = row.try_get("allocation_fence_epoch")?;
            let start_effect_root_id: Option<String> = row.try_get("start_effect_root_id")?;
            let start_effect_root_id = start_effect_root_id.ok_or_else(|| {
                Error::generic("allocation fence has no managed start effect root identity")
            })?;
            Ok::<AllocationFence, Error>(AllocationFence {
                nonce,
                execution_epoch: as_u64(execution_epoch, "allocation_fence_epoch")?,
                allocation_effect_id: row_start_effect_id(row, &start_effect_root_id, "allocate")?,
                consumed_at: row.try_get("allocation_fence_consumed_at")?,
                resolved_at: row.try_get("allocation_fence_resolved_at")?,
                resolution: row.try_get("allocation_fence_resolution")?,
            })
        })
        .transpose()?;
    if let Some(fence) = allocation_fence.as_ref() {
        if fence.resolved_at.is_some() != fence.resolution.is_some() {
            return Err(Error::generic(
                "allocation fence resolution timestamp and evidence must appear together",
            ));
        }
    }
    let launch_fence_nonce: Option<String> = row.try_get("launch_fence_nonce")?;
    let launch_fence = launch_fence_nonce
        .map(|nonce| {
            let execution_epoch: i64 = row.try_get("launch_fence_epoch")?;
            let start_effect_root_id: Option<String> = row.try_get("start_effect_root_id")?;
            let start_effect_root_id = start_effect_root_id.ok_or_else(|| {
                Error::generic("launch fence has no managed start effect root identity")
            })?;
            Ok::<LaunchFence, Error>(LaunchFence {
                nonce,
                execution_epoch: as_u64(execution_epoch, "launch_fence_epoch")?,
                spawn_effect_id: row_start_effect_id(row, &start_effect_root_id, "spawn")?,
                consumed_at: row.try_get("launch_fence_consumed_at")?,
                delegated_at: row.try_get("launch_fence_delegated_at")?,
                resolved_at: row.try_get("launch_fence_resolved_at")?,
                resolution: row.try_get("launch_fence_resolution")?,
            })
        })
        .transpose()?;
    if let Some(fence) = launch_fence.as_ref() {
        if fence.resolved_at.is_some() != fence.resolution.is_some() {
            return Err(Error::generic(
                "launch fence resolution timestamp and evidence must appear together",
            ));
        }
    }
    let current_capsule = match (
        row.try_get::<Option<i64>, _>("current_capsule_generation")?,
        row.try_get::<Option<i64>, _>("current_capsule_epoch")?,
    ) {
        (Some(generation), Some(epoch)) => Some(LaunchCapsuleKey {
            profile_generation: as_u64(generation, "current_capsule_generation")?,
            execution_epoch: as_u64(epoch, "current_capsule_epoch")?,
        }),
        (None, None) => None,
        _ => {
            return Err(Error::generic(
                "the current launch capsule generation and epoch must appear together",
            ));
        }
    };
    Ok(SessionObligation {
        obligation_id: row.try_get("obligation_id")?,
        org_id: row.try_get("org_id_text")?,
        session_id: row.try_get("session_id")?,
        task_id: row.try_get("task_id")?,
        branch_id: row.try_get("branch_id")?,
        owner_id: row.try_get("owner_id")?,
        launch_surface_id: row.try_get("launch_surface_id")?,
        management_mode,
        state,
        legacy_desired_progress: desired,
        legacy_observed_execution: observed,
        legacy_status: row.try_get("legacy_status")?,
        profile_generation: as_u64(row.try_get("profile_generation")?, "profile_generation")?,
        execution_epoch,
        agent_software: row
            .try_get::<Option<String>, _>("agent_software")?
            .map(|tag| enum_from_tag(&tag))
            .transpose()?,
        integration_kind: row.try_get("integration_kind")?,
        agent_version_constraint: row.try_get("agent_version_constraint")?,
        capability_revision: row.try_get("capability_revision")?,
        native_identities: NativeSessionIdentities {
            native_session_id: row.try_get("native_session_id")?,
            acp_session_id: row.try_get("acp_session_id")?,
            remote_thread_id: row.try_get("remote_thread_id")?,
            conversation_id: row.try_get("conversation_id")?,
            provider_job_id: row.try_get("provider_job_id")?,
        },
        launch_capsule: row
            .try_get::<Option<String>, _>("launch_capsule_json")?
            .map(|json| serde_json::from_str(&json))
            .transpose()?,
        payload_pin_state: PayloadPinState::from_str(row.try_get("payload_pin_state")?)?,
        start_effect_root_id: row.try_get("start_effect_root_id")?,
        effect_identity_version: row_effect_identity_version(row)?,
        start_phase: StartPhase::from_str(row.try_get("start_phase")?)?,
        allocation_fence,
        launch_fence,
        execution_identity,
        allocated_execution_id: execution_id,
        executor_id,
        allocated_vm_id: row.try_get("vm_id")?,
        allocated_container_id: row.try_get("container_id")?,
        latest_heartbeat_at: row.try_get("latest_heartbeat_at")?,
        claim_owner_id: row.try_get("claim_owner_id")?,
        claim_epoch: as_u64(row.try_get("claim_epoch")?, "claim_epoch")?,
        claim_lease_deadline: row.try_get("claim_lease_deadline")?,
        recovery_cause: row
            .try_get::<Option<String>, _>("recovery_cause")?
            .map(|tag| enum_from_tag(&tag))
            .transpose()?,
        recovery_attempt: as_u64(row.try_get("recovery_attempt")?, "recovery_attempt")?,
        recovery_backoff_exponent: as_u32(
            row.try_get("recovery_backoff_exponent")?,
            "recovery_backoff_exponent",
        )?,
        next_recovery_at: row.try_get("next_recovery_at")?,
        recovery_instruction_id: row.try_get("recovery_instruction_id")?,
        recovery_request_disposition: row.try_get("recovery_request_disposition")?,
        recovery_provider_response_id: row.try_get("recovery_provider_response_id")?,
        blocked_recovery,
        prerequisite,
        admitted_at: row.try_get("admitted_at")?,
        updated_at: row.try_get("updated_at")?,
        last_event_id: row.try_get("last_event_id")?,
        revision: as_u64(row.try_get("revision")?, "revision")?,
        current_capsule,
    })
}

async fn get_recovery_attempt_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    effect_key: &str,
) -> Result<Option<RecoveryAttempt>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {RECOVERY_ATTEMPT_SELECT} FROM session_recovery_attempts \
         WHERE org_id = {org_bind} AND effect_idempotency_key = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(effect_key)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| row_to_recovery_attempt(&row))
        .transpose()
}

/// Every recovery attempt of `session_id`, oldest generation first.
async fn list_recovery_attempts_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
) -> Result<Vec<RecoveryAttempt>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {RECOVERY_ATTEMPT_SELECT} FROM session_recovery_attempts \
             WHERE org_id = {org_bind} AND session_id = ? \
             ORDER BY attempt_number, execution_epoch, recovery_attempt_id"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(row_to_recovery_attempt)
        .collect()
}

fn row_to_recovery_attempt(row: &sqlx::any::AnyRow) -> Result<RecoveryAttempt> {
    let state: String = row.try_get("state")?;
    let delivery = row
        .try_get::<Option<String>, _>("instruction_delivery")?
        .map(|value| {
            InstructionDeliveryState::parse(&value).ok_or_else(|| {
                Error::generic(format!("unknown instruction delivery state '{value}'"))
            })
        })
        .transpose()?;
    // A stored instruction is validated again when it is read
    // (`RecoveryInstruction`'s deserializer): a relabelled cause, an unknown
    // template version or a foreign attribution is refused here.
    let instruction = row
        .try_get::<Option<String>, _>("instruction_json")?
        .map(|json| serde_json::from_str::<RecoveryInstruction>(&json))
        .transpose()?;
    Ok(RecoveryAttempt {
        recovery_attempt_id: row.try_get("recovery_attempt_id")?,
        session_id: row.try_get("session_id")?,
        execution_epoch: as_u64(row.try_get("execution_epoch")?, "execution_epoch")?,
        attempt_number: as_u64(row.try_get("attempt_number")?, "attempt_number")?,
        cause: enum_from_tag(row.try_get("cause")?)?,
        state: RecoveryAttemptState::parse(&state)
            .ok_or_else(|| Error::generic(format!("unknown recovery attempt state '{state}'")))?,
        effect_idempotency_key: row.try_get("effect_idempotency_key")?,
        provider_effect_id: match row_effect_identity_version(row)? {
            1 => row.try_get("effect_idempotency_key")?,
            _ => row
                .try_get::<Option<String>, _>("provider_effect_id")?
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    Error::generic("v2 recovery attempt lacks provider effect identity")
                })?,
        },
        effect_identity_version: row_effect_identity_version(row)?,
        instruction_id: row.try_get("instruction_id")?,
        request_disposition: row.try_get("request_disposition")?,
        provider_response_identity: row.try_get("provider_response_identity")?,
        instruction,
        instruction_delivery: delivery,
        delivery_evidence: row
            .try_get::<Option<String>, _>("instruction_delivery_evidence_json")?
            .map(|json| serde_json::from_str(&json))
            .transpose()?,
        replacement_fence_id: row.try_get("replacement_fence_id")?,
        replacement_fenced_at: row.try_get("replacement_fenced_at")?,
        replacement_stop: row
            .try_get::<Option<String>, _>("replacement_stop_json")?
            .map(|json| serde_json::from_str::<ReplacementStopConfirmation>(&json))
            .transpose()?,
        replacement_stopped_at: row.try_get("replacement_stopped_at")?,
        evidence_record_id: row.try_get("evidence_record_id")?,
    })
}

async fn insert_continuation_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    stored: &StoredContinuationOperation,
    now: &str,
) -> Result<ContinuationInsertOutcome> {
    let evidence = stored.operation.evidence();
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            // Either the operation identity or its root key can be the first
            // unique constraint observed under a concurrent admission. A
            // targetless conflict clause keeps both dialects in a usable
            // transaction so the winner can be loaded and compared below.
            "INSERT INTO session_continuation_operations (operation_id, org_id, source_session_id, \
         source_execution_epoch, operation_kind, operation_state, initiator_json, approval_json, \
         target_profile_generation, target_profile_json, checkpoint_json, \
         resolved_target_executor_id, child_session_id, operation_json, root_idempotency_key, \
         claim_owner_id, claim_epoch, claim_lease_deadline, attempt, blocker_json, created_at, \
         updated_at, revision, effect_identity_version) VALUES (?, {org_bind}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
         ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(stored.operation.operation_id())
        .bind(org_id)
        .bind(stored.operation.source_session_id())
        .bind(as_i64(
            stored.operation.source_execution_epoch(),
            "source_execution_epoch",
        )?)
        .bind(enum_tag(&stored.operation.kind())?)
        .bind(enum_tag(&stored.operation.state())?)
        .bind(serde_json::to_string(stored.operation.initiator())?)
        .bind(stored.approval.as_ref().map(serde_json::to_string).transpose()?)
        .bind(as_i64(
            stored.target_profile_generation,
            "target_profile_generation",
        )?)
        .bind(serde_json::to_string(stored.operation.target_profile())?)
        .bind(evidence.checkpoint.as_ref().map(serde_json::to_string).transpose()?)
        .bind(&evidence.resolved_target_executor_id)
        .bind(&evidence.child_session_id)
        .bind(serde_json::to_string(&stored.operation)?)
        .bind(&stored.root_idempotency_key)
        .bind(&stored.claim_owner_id)
        .bind(as_i64(stored.claim_epoch, "claim_epoch")?)
        .bind(&stored.claim_lease_deadline)
        .bind(as_i64(stored.attempt, "attempt")?)
        .bind(&stored.blocker_json)
        .bind(now)
        .bind(now)
        .bind(as_i64(stored.revision, "revision")?)
        .bind(as_i64(
            stored.effect_identity_version,
            "effect_identity_version",
        )?)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed > 1 {
        return Err(Error::generic(
            "continuation insert affected more than one durable operation",
        ));
    }
    let actual = match get_continuation_in_tx(tx, org_id, stored.operation.operation_id()).await? {
        Some(actual) => actual,
        None => get_continuation_by_root_in_tx(tx, org_id, &stored.root_idempotency_key)
            .await?
            .ok_or_else(|| {
                Error::generic("continuation vanished after insert conflict resolution")
            })?,
    };
    ensure_continuation_insert_binding_matches(stored, &actual)?;
    Ok(ContinuationInsertOutcome {
        stored: actual,
        inserted: changed == 1,
    })
}

fn ensure_continuation_insert_binding_matches(
    expected: &StoredContinuationOperation,
    actual: &StoredContinuationOperation,
) -> Result<()> {
    if !continuation_immutable_binding_matches(expected, actual)
        || !admitted_operation_matches(&expected.operation, &actual.operation)
        || expected.approval != actual.approval
    {
        return Err(Error::generic(
            "continuation insert conflict is bound to a different immutable operation admission",
        ));
    }
    Ok(())
}

/// Whether a stored operation is the admitted one: equal, or the same
/// operation that a winning terminal commit has since cancelled before it
/// launched (SS-14), so a replay of the admission returns it.
fn admitted_operation_matches(
    admitted: &SessionContinuationOperation,
    stored: &SessionContinuationOperation,
) -> bool {
    admitted == stored
        || (stored.state() == ContinuationOperationState::Cancelled
            && admitted.operation_id() == stored.operation_id()
            && admitted.source_session_id() == stored.source_session_id()
            && admitted.source_execution_epoch() == stored.source_execution_epoch()
            && admitted.kind() == stored.kind()
            && admitted.initiator() == stored.initiator()
            && admitted.target_profile() == stored.target_profile()
            && admitted.evidence() == stored.evidence())
}

fn continuation_immutable_binding_matches(
    left: &StoredContinuationOperation,
    right: &StoredContinuationOperation,
) -> bool {
    left.operation.operation_id() == right.operation.operation_id()
        && left.operation.source_session_id() == right.operation.source_session_id()
        && left.operation.source_execution_epoch() == right.operation.source_execution_epoch()
        && left.operation.kind() == right.operation.kind()
        && left.operation.initiator() == right.operation.initiator()
        && left.operation.target_profile() == right.operation.target_profile()
        && left.target_profile_generation == right.target_profile_generation
        && left.root_idempotency_key == right.root_idempotency_key
        && left.effect_identity_version == right.effect_identity_version
}

async fn get_continuation_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    operation_id: &str,
) -> Result<Option<StoredContinuationOperation>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {CONTINUATION_SELECT} FROM session_continuation_operations \
         WHERE org_id = {org_bind} AND operation_id = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(operation_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| row_to_continuation(&row))
        .transpose()
}

async fn get_continuation_by_root_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    root_idempotency_key: &str,
) -> Result<Option<StoredContinuationOperation>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {CONTINUATION_SELECT} FROM session_continuation_operations \
             WHERE org_id = {org_bind} AND root_idempotency_key = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(root_idempotency_key)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| row_to_continuation(&row))
        .transpose()
}

fn row_to_continuation(row: &sqlx::any::AnyRow) -> Result<StoredContinuationOperation> {
    Ok(StoredContinuationOperation {
        operation: serde_json::from_str(row.try_get("operation_json")?)?,
        approval: row
            .try_get::<Option<String>, _>("approval_json")?
            .map(|json| serde_json::from_str(&json))
            .transpose()?,
        target_profile_generation: as_u64(
            row.try_get("target_profile_generation")?,
            "target_profile_generation",
        )?,
        root_idempotency_key: row.try_get("root_idempotency_key")?,
        effect_identity_version: row_effect_identity_version(row)?,
        claim_owner_id: row.try_get("claim_owner_id")?,
        claim_epoch: as_u64(row.try_get("claim_epoch")?, "claim_epoch")?,
        claim_lease_deadline: row.try_get("claim_lease_deadline")?,
        attempt: as_u64(row.try_get("attempt")?, "attempt")?,
        blocker_json: row.try_get("blocker_json")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        revision: as_u64(row.try_get("revision")?, "revision")?,
    })
}

async fn insert_assignment_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    assignment: &ExecutorSessionAssignment,
    operation_id: Option<&str>,
    now: &str,
) -> Result<()> {
    assignment.validate().map_err(|error| Error::generic(error.to_string()))?;
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "INSERT INTO executor_session_assignments (assignment_id, org_id, operation_id, session_id, \
         executor_id, profile_generation, execution_epoch, assignment_state, \
         resource_intent_ids_json, resources_confirmed_absent, assignment_json, created_at, \
         updated_at, revision) VALUES (?, {org_bind}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0) \
         ON CONFLICT (assignment_id) DO NOTHING"
        ),
    );
    sqlx::query(&sql)
        .bind(assignment.assignment_id())
        .bind(org_id)
        .bind(operation_id)
        .bind(assignment.session_id())
        .bind(assignment.executor_id())
        .bind(as_i64(
            assignment.profile_generation(),
            "profile_generation",
        )?)
        .bind(as_i64(assignment.execution_epoch(), "execution_epoch")?)
        .bind(enum_tag(&assignment.state())?)
        .bind(serde_json::to_string(assignment.resource_intent_ids())?)
        .bind(assignment.resources_confirmed_absent())
        .bind(serde_json::to_string(assignment)?)
        .bind(now)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    let stored_sql = portable_conn(
        tx.as_mut(),
        "SELECT assignment_json, operation_id, CAST(org_id AS TEXT) AS org_id_text \
         FROM executor_session_assignments WHERE assignment_id = ?",
    );
    let stored = sqlx::query(&stored_sql)
        .bind(assignment.assignment_id())
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| {
            Error::generic("assignment id conflict is not visible in the selected tenant")
        })?;
    let stored_assignment: ExecutorSessionAssignment =
        serde_json::from_str(stored.try_get("assignment_json")?)?;
    let stored_operation_id: Option<String> = stored.try_get("operation_id")?;
    let stored_org_id: String = stored.try_get("org_id_text")?;
    if stored_org_id != org_id
        || stored_operation_id.as_deref() != operation_id
        || stored_assignment != *assignment
    {
        return Err(Error::generic(
            "assignment id is already bound to a different durable assignment",
        ));
    }
    Ok(())
}

async fn ensure_current_assignment_exists_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    source: &SessionObligation,
) -> Result<()> {
    let executor_id = source
        .executor_id
        .as_deref()
        .ok_or_else(|| Error::generic("source obligation has no resolved current executor"))?;
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT COUNT(*) AS assignment_count FROM executor_session_assignments \
             WHERE org_id = {org_bind} AND session_id = ? AND executor_id = ? \
               AND profile_generation = ? AND execution_epoch = ? \
               AND assignment_state NOT IN ('release_pending', 'retired')"
        ),
    );
    let count: i64 = sqlx::query(&sql)
        .bind(org_id)
        .bind(&source.session_id)
        .bind(executor_id)
        .bind(as_i64(source.profile_generation, "profile_generation")?)
        .bind(as_i64(source.execution_epoch, "execution_epoch")?)
        .fetch_one(&mut **tx)
        .await?
        .try_get("assignment_count")?;
    if count != 1 {
        return Err(Error::generic(
            "in-process model switch requires exactly one durable current executor assignment",
        ));
    }
    Ok(())
}

async fn ensure_continuation_replay_matches(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    admission: &ContinuationAdmission,
    effects: &ContinuationEffectIds,
    existing: &StoredContinuationOperation,
) -> Result<()> {
    if !admitted_operation_matches(&admission.operation, &existing.operation)
        || existing.approval != admission.approval
        || existing.target_profile_generation != admission.target_profile_generation
    {
        return Err(Error::generic(
            "continuation root idempotency key is bound to a different immutable admission",
        ));
    }

    let expected_assignment = admission
        .fork
        .as_ref()
        .map(|fork| &fork.child_assignment)
        .or(admission.target_assignment.as_ref());
    if let Some(assignment) = expected_assignment {
        ensure_assignment_intent_matches_in_tx(
            tx,
            org_id,
            assignment,
            admission.operation.operation_id(),
        )
        .await?;
    }

    let expected_resources = admission.fork.as_ref().map_or_else(
        || admission.target_resource_plans.as_slice(),
        |fork| fork.resource_plans.as_slice(),
    );
    ensure_resource_intents_match_in_tx(
        tx,
        org_id,
        expected_resources,
        &effects.resource_intent_ids,
    )
    .await?;

    if let Some(fork) = admission.fork.as_ref() {
        let child = get_obligation_in_tx(tx, org_id, &effects.child_session_id)
            .await?
            .ok_or_else(|| Error::generic("fork replay is missing its durable child obligation"))?;
        ensure_admission_matches(&fork.child_obligation, &child)?;
    }
    Ok(())
}

async fn ensure_assignment_intent_matches_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    expected: &ExecutorSessionAssignment,
    operation_id: &str,
) -> Result<()> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT assignment_json, operation_id FROM executor_session_assignments \
         WHERE org_id = {org_bind} AND assignment_id = ?"
        ),
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(expected.assignment_id())
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| Error::generic("continuation replay is missing its assignment intent"))?;
    let actual: ExecutorSessionAssignment = serde_json::from_str(row.try_get("assignment_json")?)?;
    let actual_operation_id: Option<String> = row.try_get("operation_id")?;
    let immutable_matches = actual.assignment_id() == expected.assignment_id()
        && actual.session_id() == expected.session_id()
        && actual.executor_id() == expected.executor_id()
        && actual.profile_generation() == expected.profile_generation()
        && actual.execution_epoch() == expected.execution_epoch()
        && actual.resource_intent_ids() == expected.resource_intent_ids()
        && actual_operation_id.as_deref() == Some(operation_id);
    if !immutable_matches {
        return Err(Error::generic(
            "continuation replay assignment intent does not match its original admission",
        ));
    }
    Ok(())
}

/// Serialize first admission with terminal/source-epoch changes and return the
/// exact managed source generation that authorizes the operation. Immutable
/// forks may use a terminal historical parent; in-place operations require an
/// open source obligation.
async fn lock_and_validate_continuation_source_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    operation: &SessionContinuationOperation,
) -> Result<SessionObligation> {
    let org_bind = uuid_bind(tx.as_mut());
    let terminal_predicate = if operation.kind() == ContinuationOperationKind::Fork {
        ""
    } else {
        " AND desired_progress <> 'terminal'"
    };
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_obligations SET session_id = session_id \
             WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
             AND execution_epoch = ?{terminal_predicate}"
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(org_id)
        .bind(operation.source_session_id())
        .bind(as_i64(
            operation.source_execution_epoch(),
            "source_execution_epoch",
        )?)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        let source = get_obligation_in_tx(tx, org_id, operation.source_session_id()).await?;
        return match source {
            None => Err(Error::generic(
                "continuation source obligation does not exist in the selected tenant",
            )),
            Some(source) if source.management_mode != ObligationManagementMode::Managed => Err(
                Error::generic("continuation source obligation is not managed"),
            ),
            Some(source) if source.execution_epoch != operation.source_execution_epoch() => Err(
                Error::generic("continuation source execution epoch is stale"),
            ),
            Some(source) if source.desired_progress() == DesiredProgress::Terminal => Err(
                Error::generic("an in-place continuation cannot target a terminal obligation"),
            ),
            Some(_) => Err(Error::generic(
                "continuation source obligation could not be locked",
            )),
        };
    }
    get_obligation_in_tx(tx, org_id, operation.source_session_id())
        .await?
        .ok_or_else(|| Error::generic("continuation source vanished after locking"))
}

/// A source-row write lock serializes competing mutating admissions. Querying
/// after that lock makes a distinct active operation visible on both supported
/// databases without relying on process-local coordination.
async fn ensure_no_competing_in_place_continuation_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    operation: &SessionContinuationOperation,
) -> Result<()> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT operation_id FROM session_continuation_operations \
             WHERE org_id = {org_bind} AND source_session_id = ? AND operation_id <> ? \
             AND operation_kind <> 'fork' AND operation_state NOT IN ('committed', 'cancelled') \
             LIMIT 1"
        ),
    );
    if sqlx::query(&sql)
        .bind(org_id)
        .bind(operation.source_session_id())
        .bind(operation.operation_id())
        .fetch_optional(&mut **tx)
        .await?
        .is_some()
    {
        return Err(Error::generic(
            "another in-place continuation operation already owns this source session",
        ));
    }
    Ok(())
}

fn validate_resolved_executor_binding(
    source: &SessionObligation,
    operation: &SessionContinuationOperation,
    resolved_executor_id: &str,
) -> Result<()> {
    require_non_empty("resolved target executor id", resolved_executor_id)?;
    match &operation.target_profile().executor {
        ah_domain_types::ExecutorSelector::Current => {
            if source.executor_id.as_deref() != Some(resolved_executor_id) {
                return Err(Error::generic(
                    "resolved current executor does not match the source obligation",
                ));
            }
        }
        ah_domain_types::ExecutorSelector::Specific(expected)
            if expected != resolved_executor_id =>
        {
            return Err(Error::generic(
                "resolved target executor does not match the specific selector",
            ));
        }
        ah_domain_types::ExecutorSelector::Specific(_)
        | ah_domain_types::ExecutorSelector::Schedule => {}
    }
    Ok(())
}

fn validate_continuation_source_binding(
    admission: &ContinuationAdmission,
    source: &SessionObligation,
) -> Result<()> {
    let operation = &admission.operation;
    if source.session_id != operation.source_session_id()
        || source.execution_epoch != operation.source_execution_epoch()
    {
        return Err(Error::generic(
            "continuation operation is not bound to the current source generation",
        ));
    }
    if let Some(checkpoint) = operation.evidence().checkpoint.as_ref() {
        if checkpoint.source_profile_generation != source.profile_generation
            || source
                .executor_id
                .as_deref()
                .is_some_and(|executor| checkpoint.source_executor_id != executor)
            || source
                .launch_capsule
                .as_ref()
                .is_some_and(|capsule| checkpoint.launch_capsule_revision != capsule.revision)
        {
            return Err(Error::generic(
                "continuation checkpoint does not match the current source profile, executor, or launch capsule",
            ));
        }
    }
    if let Some(resolved) = operation.evidence().resolved_target_executor_id.as_deref() {
        validate_resolved_executor_binding(source, operation, resolved)?;
    }

    if operation.kind() == ContinuationOperationKind::InProcessModelSwitch {
        validate_in_process_model_switch_profile(source, operation)?;
    }
    if operation.kind() == ContinuationOperationKind::ExecutorMigration {
        validate_executor_migration_profile(source, operation)?;
        let resolved = operation
            .evidence()
            .resolved_target_executor_id
            .as_deref()
            .ok_or_else(|| Error::generic("executor migration target is unresolved"))?;
        if source.executor_id.as_deref() == Some(resolved) {
            return Err(Error::generic(
                "executor migration must resolve to a different executor",
            ));
        }
    }

    if operation.kind() == ContinuationOperationKind::Fork {
        let fork = admission
            .fork
            .as_ref()
            .ok_or_else(|| Error::generic("fork admission is incomplete"))?;
        if admission.target_profile_generation != fork.child_obligation.profile_generation
            || fork.child_assignment.profile_generation()
                != fork.child_obligation.profile_generation
            || fork.child_assignment.execution_epoch()
                != fork.child_obligation.state.current_execution_epoch()
            || fork.child_obligation.state.desired_progress() == DesiredProgress::Terminal
            || fork.child_obligation.agent_software != operation.target_profile().agent_software
            || fork.child_obligation.agent_version_constraint
                != operation.target_profile().version_constraint
            || fork.child_obligation.integration_kind != operation.target_profile().integration
            || fork.child_obligation.capability_revision
                != operation.target_profile().recovery_capability_revision
            || fork.child_obligation.launch_capsule.model.explicit_model()
                != Some(operation.target_profile().model.as_str())
            || fork.child_obligation.launch_capsule.provider_account_reference
                != operation.target_profile().provider_account_reference
            || fork.child_obligation.launch_capsule.sandbox_policy_digest
                != operation.target_profile().sandbox_policy_digest
            || fork.child_obligation.launch_capsule.approval_policy_digest
                != operation.target_profile().approval_policy_digest
            || fork.child_obligation.launch_capsule.tool_policy_digest
                != operation.target_profile().tool_policy_digest
            || fork.child_obligation.launch_capsule.network_policy_digest
                != operation.target_profile().network_policy_digest
            || fork.child_obligation.launch_capsule.filesystem_policy_digest
                != operation.target_profile().filesystem_policy_digest
            || fork.child_obligation.launch_capsule.secret_policy_digest
                != operation.target_profile().secret_policy_digest
            || fork.child_obligation.launch_capsule.resource_policy_digest
                != operation.target_profile().resource_policy_digest
            || fork.child_obligation.launch_capsule.import_mode
                != operation.target_profile().import_mode
            || fork.child_obligation.launch_capsule.context_policy
                != operation.target_profile().context_policy
            || fork.child_obligation.launch_capsule.activation_payloads
                != operation.target_profile().activation_payloads
        {
            return Err(Error::generic(
                "fork child obligation must exactly match the target execution profile, capsule payloads, generation, and epoch",
            ));
        }
        let resolved = operation
            .evidence()
            .resolved_target_executor_id
            .as_deref()
            .ok_or_else(|| Error::generic("fork target executor is unresolved"))?;
        if fork.child_assignment.executor_id() != resolved {
            return Err(Error::generic(
                "fork child assignment executor does not match the resolved target",
            ));
        }
        return Ok(());
    }

    let expected_profile_generation = source
        .profile_generation
        .checked_add(1)
        .ok_or_else(|| Error::generic("source profile generation overflow"))?;
    if admission.target_profile_generation != expected_profile_generation {
        return Err(Error::generic(
            "in-place continuation target profile generation is not the next source generation",
        ));
    }
    if operation.kind() == ContinuationOperationKind::InProcessModelSwitch
        && (admission.target_assignment.is_some() || !admission.target_resource_plans.is_empty())
    {
        return Err(Error::generic(
            "an in-process model switch cannot create a replacement assignment or resource intent",
        ));
    }
    if matches!(
        operation.kind(),
        ContinuationOperationKind::ProfileTransition | ContinuationOperationKind::ExecutorMigration
    ) && admission.target_assignment.is_none()
    {
        return Err(Error::generic(
            "a profile transition or executor migration requires a durable next-epoch target executor assignment",
        ));
    }
    match admission.target_assignment.as_ref() {
        Some(assignment) => {
            assignment.validate().map_err(|error| Error::generic(error.to_string()))?;
            let resolved =
                operation.evidence().resolved_target_executor_id.as_deref().ok_or_else(|| {
                    Error::generic("target assignment requires a resolved executor")
                })?;
            let expected_execution_epoch = source
                .execution_epoch
                .checked_add(1)
                .ok_or_else(|| Error::generic("source execution epoch overflow"))?;
            if assignment.session_id() != operation.source_session_id()
                || assignment.executor_id() != resolved
                || assignment.profile_generation() != admission.target_profile_generation
                || assignment.execution_epoch() != expected_execution_epoch
                || operation.evidence().target_assignment_intent_id.as_deref()
                    != Some(assignment.assignment_id())
            {
                return Err(Error::generic(
                    "target assignment does not match the source session, resolved executor, target profile generation, or next execution epoch",
                ));
            }
        }
        None if operation.evidence().target_assignment_intent_id.is_some() => {
            return Err(Error::generic(
                "continuation evidence names a target assignment that was not supplied",
            ));
        }
        None => {}
    }
    Ok(())
}

/// §7.2, SS-13 at the durable boundary: an agent-originated operation
/// continues only the agent's own session, and its target changes no
/// authority the source session's launch capsule granted. Whatever decided
/// to admit the request, the store refuses an expansion.
fn validate_agent_request_authority(
    operation: &SessionContinuationOperation,
    source: &SessionObligation,
) -> Result<()> {
    if operation.initiator().kind != InitiatorKind::Agent {
        return Ok(());
    }
    if operation.initiator().session_id.as_deref() != Some(source.session_id.as_str()) {
        return Err(Error::Conflict(
            "an agent may request a continuation only of its own session".to_string(),
        ));
    }
    let capsule = source.launch_capsule.as_ref().ok_or_else(|| {
        Error::Conflict(
            "the source session has no launch capsule, so an agent's granted authority is unknown"
                .to_string(),
        )
    })?;
    let granted = ProfileAuthority {
        sandbox_policy_digest: capsule.sandbox_policy_digest.clone(),
        approval_policy_digest: capsule.approval_policy_digest.clone(),
        tool_policy_digest: capsule.tool_policy_digest.clone(),
        network_policy_digest: capsule.network_policy_digest.clone(),
        filesystem_policy_digest: capsule.filesystem_policy_digest.clone(),
        secret_policy_digest: capsule.secret_policy_digest.clone(),
        resource_policy_digest: capsule.resource_policy_digest.clone(),
        provider_account_reference: capsule.provider_account_reference.clone(),
    };
    let changes = ProfileAuthority::of_target(operation.target_profile()).changes_from(&granted);
    if !changes.is_empty() {
        return Err(Error::Conflict(format!(
            "an agent-originated continuation cannot expand its session's authority: {changes:?}"
        )));
    }
    Ok(())
}

fn validate_in_process_model_switch_profile(
    source: &SessionObligation,
    operation: &SessionContinuationOperation,
) -> Result<()> {
    let capsule = source
        .launch_capsule
        .as_ref()
        .ok_or_else(|| Error::generic("in-process model switch source has no launch capsule"))?;
    let target = operation.target_profile();
    if source.agent_software != Some(target.agent_software)
        || source.agent_version_constraint.as_deref() != Some(target.version_constraint.as_str())
        || source.integration_kind.as_deref() != Some(target.integration.as_str())
        || source.capability_revision.as_deref()
            != Some(target.recovery_capability_revision.as_str())
        || capsule.provider_account_reference != target.provider_account_reference
        || capsule.sandbox_policy_digest != target.sandbox_policy_digest
        || capsule.approval_policy_digest != target.approval_policy_digest
        || capsule.tool_policy_digest != target.tool_policy_digest
        || capsule.network_policy_digest != target.network_policy_digest
        || capsule.filesystem_policy_digest != target.filesystem_policy_digest
        || capsule.secret_policy_digest != target.secret_policy_digest
        || capsule.resource_policy_digest != target.resource_policy_digest
        || capsule.import_mode != target.import_mode
        || capsule.context_policy != target.context_policy
        || capsule.activation_payloads != target.activation_payloads
        || !matches!(target.executor, ah_domain_types::ExecutorSelector::Current)
    {
        return Err(Error::generic(
            "an in-process model switch may change only the model on the current execution profile",
        ));
    }
    Ok(())
}

fn validate_executor_migration_profile(
    source: &SessionObligation,
    operation: &SessionContinuationOperation,
) -> Result<()> {
    let capsule = source
        .launch_capsule
        .as_ref()
        .ok_or_else(|| Error::generic("executor migration source has no launch capsule"))?;
    let target = operation.target_profile();
    if source.agent_software != Some(target.agent_software)
        || source.agent_version_constraint.as_deref() != Some(target.version_constraint.as_str())
        || source.integration_kind.as_deref() != Some(target.integration.as_str())
        || source.capability_revision.as_deref()
            != Some(target.recovery_capability_revision.as_str())
        || capsule.model.explicit_model() != Some(target.model.as_str())
        || capsule.provider_account_reference != target.provider_account_reference
        || capsule.sandbox_policy_digest != target.sandbox_policy_digest
        || capsule.approval_policy_digest != target.approval_policy_digest
        || capsule.tool_policy_digest != target.tool_policy_digest
        || capsule.network_policy_digest != target.network_policy_digest
        || capsule.filesystem_policy_digest != target.filesystem_policy_digest
        || capsule.secret_policy_digest != target.secret_policy_digest
        || capsule.resource_policy_digest != target.resource_policy_digest
        || capsule.import_mode != target.import_mode
        || capsule.context_policy != target.context_policy
        || capsule.activation_payloads != target.activation_payloads
    {
        return Err(Error::generic(
            "an executor migration must preserve the complete execution profile except executor placement",
        ));
    }
    Ok(())
}

fn validate_continuation_admission(
    admission: &ContinuationAdmission,
    effects: &ContinuationEffectIds,
) -> Result<()> {
    match (admission.operation.kind(), admission.fork.as_ref()) {
        (ContinuationOperationKind::Fork, None) => {
            return Err(Error::generic(
                "fork admission requires child obligation, assignment, branch, and resource intents",
            ));
        }
        (kind, Some(_)) if kind != ContinuationOperationKind::Fork => {
            return Err(Error::generic(
                "only a fork may create a child obligation during admission",
            ));
        }
        _ => {}
    }
    if let Some(assignment) = admission.target_assignment.as_ref() {
        if assignment.assignment_id() != effects.target_assignment_id {
            return Err(Error::generic(
                "target assignment id must be derived from the root idempotency key",
            ));
        }
        if admission.fork.is_none()
            && assignment.resource_intent_ids() != effects.resource_intent_ids
        {
            return Err(Error::generic(
                "target assignment resource intents must derive from the root idempotency key",
            ));
        }
    } else if !admission.target_resource_plans.is_empty() {
        return Err(Error::generic(
            "target resource intents require a target executor assignment",
        ));
    }
    if admission.fork.is_some() && !admission.target_resource_plans.is_empty() {
        return Err(Error::generic(
            "fork resource intents belong in the fork admission, not the transition target",
        ));
    }
    if admission
        .target_resource_plans
        .iter()
        .zip(&effects.resource_intent_ids)
        .any(|(plan, id)| plan.idempotency_token != *id)
    {
        return Err(Error::generic(
            "target resource idempotency tokens must derive from the root key",
        ));
    }
    if let Some(fork) = admission.fork.as_ref() {
        fork.child_obligation.validate()?;
        let evidence = admission.operation.evidence();
        if fork.child_obligation.session_id != effects.child_session_id
            || fork.child_obligation.obligation_id != effects.child_obligation_id
            || fork.child_obligation.start_effect_root_id != effects.child_start_effect_root_id
            || fork.branch_id != effects.branch_intent_id
            || fork.child_obligation.branch_id.as_deref() != Some(fork.branch_id.as_str())
            || fork.child_assignment.assignment_id() != effects.target_assignment_id
            || fork.child_assignment.session_id() != effects.child_session_id
            || fork.resource_plans.len() != effects.resource_intent_ids.len()
            || fork.resource_plans.iter().any(|plan| plan.branch_id != fork.branch_id)
            || fork
                .resource_plans
                .iter()
                .zip(&effects.resource_intent_ids)
                .any(|(plan, id)| plan.idempotency_token != *id)
            || fork.child_assignment.resource_intent_ids() != effects.resource_intent_ids
            || admission.operation.state() != ContinuationOperationState::TargetPreparing
            || evidence.checkpoint.is_none()
            || evidence.resolved_target_executor_id.as_deref()
                != Some(fork.child_assignment.executor_id())
            || evidence.target_assignment_intent_id.as_deref()
                != Some(effects.target_assignment_id.as_str())
            || evidence.target_resource_intent_ids != effects.resource_intent_ids
            || evidence.child_session_id.as_deref() != Some(effects.child_session_id.as_str())
            || !evidence.child_obligation_committed
            || evidence.child_branch_intent_id.as_deref() != Some(effects.branch_intent_id.as_str())
            || evidence.child_assignment_intent_id.as_deref()
                != Some(effects.target_assignment_id.as_str())
            || evidence.child_resource_intent_ids != effects.resource_intent_ids
        {
            return Err(Error::generic(
                "fork checkpoint provenance and child/branch/assignment/resource identities must all be committed from one root key before allocation",
            ));
        }
    }
    Ok(())
}

async fn insert_resource_plans_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    plans: &[ResourceIntentPlan],
    effect_ids: &[String],
    now: &str,
) -> Result<()> {
    if plans.len() != effect_ids.len() {
        return Err(Error::generic(
            "resource plan/effect identity cardinality mismatch",
        ));
    }
    for (index, plan) in plans.iter().enumerate() {
        // The branch (ownership root) belongs to the admitting organization,
        // the column hosted PostgreSQL's forced row security on
        // `resource_branches` is keyed by. A replay finds its own row; an id
        // another organization (or the local daemon, NULL owner) already
        // committed is never adopted, and the admission is refused rather
        // than attach this organization's intent to a branch it does not own.
        // The ownership read follows this transaction's writes, so SQLite
        // already holds the writer lock.
        let org_bind = uuid_bind(tx.as_mut());
        let branch_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO resource_branches (id, created_at, last_seen, owner_org_id) \
                 VALUES (?, ?, ?, {org_bind}) ON CONFLICT (id) DO NOTHING"
            ),
        );
        sqlx::query(&branch_sql)
            .bind(&plan.branch_id)
            .bind(now)
            .bind(now)
            .bind(org_id)
            .execute(&mut **tx)
            .await?;
        let owned_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT 1 FROM resource_branches WHERE id = ? AND owner_org_id = {org_bind} \
                 LIMIT 1"
            ),
        );
        if sqlx::query(&owned_sql)
            .bind(&plan.branch_id)
            .bind(org_id)
            .fetch_optional(&mut **tx)
            .await?
            .is_none()
        {
            return Err(Error::generic(format!(
                "resource branch '{}' already exists and belongs to another owner",
                plan.branch_id
            )));
        }
        let resource_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO resource_intents (id, branch_id, provider, resource_kind, \
                 planned_name, idempotency_token, state, resource_identity, created_at, \
                 last_seen, owner_org_id) VALUES (?, ?, ?, ?, ?, ?, 'creating', NULL, ?, ?, \
                 {org_bind}) ON CONFLICT (idempotency_token) DO NOTHING"
            ),
        );
        sqlx::query(&resource_sql)
            .bind(&effect_ids[index])
            .bind(&plan.branch_id)
            .bind(plan.provider.as_db_str())
            .bind(&plan.resource_kind)
            .bind(&plan.planned_name)
            .bind(&plan.idempotency_token)
            .bind(now)
            .bind(now)
            .bind(org_id)
            .execute(&mut **tx)
            .await?;
    }
    ensure_resource_intents_match_in_tx(tx, org_id, plans, effect_ids).await
}

async fn ensure_resource_intents_match_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    plans: &[ResourceIntentPlan],
    effect_ids: &[String],
) -> Result<()> {
    if plans.len() != effect_ids.len() {
        return Err(Error::generic(
            "resource plan/effect identity cardinality mismatch",
        ));
    }
    for (plan, effect_id) in plans.iter().zip(effect_ids) {
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT id, branch_id, provider, resource_kind, planned_name, \
             idempotency_token, CAST(owner_org_id AS TEXT) AS owner_org_id_text \
             FROM resource_intents WHERE idempotency_token = ?",
        );
        let row = sqlx::query(&sql)
            .bind(&plan.idempotency_token)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| Error::generic("resource intent vanished after durable admission"))?;
        let matches = row.try_get::<String, _>("id")? == *effect_id
            && row.try_get::<String, _>("branch_id")? == plan.branch_id
            && row.try_get::<String, _>("provider")? == plan.provider.as_db_str()
            && row.try_get::<String, _>("resource_kind")? == plan.resource_kind
            && row.try_get::<String, _>("planned_name")? == plan.planned_name
            && row.try_get::<String, _>("idempotency_token")? == plan.idempotency_token
            && row.try_get::<Option<String>, _>("owner_org_id_text")?.as_deref() == Some(org_id);
        if !matches {
            return Err(Error::generic(
                "resource idempotency token is already bound to a different durable intent",
            ));
        }
    }
    Ok(())
}

async fn continuation_admission_result_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    effects: &ContinuationEffectIds,
    is_fork: bool,
    replayed: bool,
) -> Result<ContinuationAdmissionResult> {
    let org_bind = uuid_bind(tx.as_mut());
    let assignment_sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT assignment_id FROM executor_session_assignments WHERE org_id = {org_bind} \
         AND operation_id = ? ORDER BY assignment_id"
        ),
    );
    let assignment_ids = sqlx::query(&assignment_sql)
        .bind(org_id)
        .bind(&effects.operation_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|row| row.try_get("assignment_id"))
        .collect::<std::result::Result<Vec<String>, _>>()?;
    let owner_org_bind = uuid_bind(tx.as_mut());
    let resource_sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT id FROM resource_intents WHERE owner_org_id = {owner_org_bind} ORDER BY id"
        ),
    );
    let all_resources = sqlx::query(&resource_sql)
        .bind(org_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|row| row.try_get::<String, _>("id"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let resource_intent_ids = effects
        .resource_intent_ids
        .iter()
        .filter(|id| all_resources.contains(id))
        .cloned()
        .collect();
    Ok(ContinuationAdmissionResult {
        effect_ids: effects.clone(),
        operation_id: effects.operation_id.clone(),
        child_session_id: is_fork.then(|| effects.child_session_id.clone()),
        assignment_ids,
        resource_intent_ids,
        replayed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_intents::{ResourceProvider, TenantResourceIntentStore};
    use crate::tenant::TenantId;

    fn plan(branch_id: &str, token: &str) -> ResourceIntentPlan {
        ResourceIntentPlan {
            branch_id: branch_id.to_string(),
            provider: ResourceProvider::Devcontainer,
            resource_kind: "target-runtime".to_string(),
            planned_name: format!("planned-{token}"),
            idempotency_token: token.to_string(),
        }
    }

    /// `insert_resource_plans_in_tx` inside one admission transaction, as
    /// the continuation admission runs it.
    async fn admit_plan(db: &Database, org_id: &str, branch_id: &str, token: &str) -> Result<()> {
        let mut tx = db.pool().begin().await?;
        let now = db_now_conn(&mut tx).await?;
        let result = insert_resource_plans_in_tx(
            &mut tx,
            org_id,
            &[plan(branch_id, token)],
            &[format!("effect-{token}")],
            &now,
        )
        .await;
        match result {
            Ok(()) => tx.commit().await?,
            Err(_) => tx.rollback().await?,
        }
        result
    }

    async fn branch_owners(db: &Database) -> Vec<(String, Option<String>)> {
        sqlx::query_as("SELECT id, owner_org_id FROM resource_branches ORDER BY id")
            .fetch_all(db.pool())
            .await
            .expect("read branch owners")
    }

    /// The continuation admission's resource plans commit their ownership
    /// root owned by the admitting organization (the column hosted forced row
    /// security on `resource_branches` is keyed by), replay idempotently, and
    /// refuse a branch id another organization or the local daemon already
    /// committed instead of attaching an intent to it. SQLite has no row
    /// security, so the store's own ownership check is the isolation here.
    #[tokio::test]
    async fn resource_plan_branches_are_owned_by_the_admitting_org_and_never_adopted() {
        let db = Database::open_in_memory().await.expect("open db");
        let org_b = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO orgs (id, name, slug, status) VALUES (?, 'b', ?, 'active')")
            .bind(&org_b)
            .bind(format!("org-b-{org_b}"))
            .execute(db.pool())
            .await
            .expect("seed org B");
        let tenant_a = TenantContext::default();
        let org_a = tenant_a.org_id().as_str().to_string();
        TenantResourceIntentStore::new(
            &db,
            &TenantContext::new(TenantId::new(org_b.clone()).expect("org B id")),
        )
        .ensure_branch("branch-of-b")
        .await
        .expect("org B commits its branch");
        crate::ResourceIntentStore::new(db.pool())
            .ensure_branch("branch-local")
            .await
            .expect("the local daemon commits a NULL-owner branch");

        let admitted = admit_plan(&db, &org_a, "branch-a", "token-a").await;
        let replayed = admit_plan(&db, &org_a, "branch-a", "token-a").await;
        let foreign = admit_plan(&db, &org_a, "branch-of-b", "token-foreign").await;
        let local = admit_plan(&db, &org_a, "branch-local", "token-local").await;
        let intents: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT idempotency_token, branch_id, owner_org_id FROM resource_intents \
             ORDER BY idempotency_token",
        )
        .fetch_all(db.pool())
        .await
        .expect("read intents");

        assert!(admitted.is_ok(), "{admitted:?}");
        assert!(
            replayed.is_ok(),
            "a replay must find its own branch: {replayed:?}"
        );
        for refused in [&foreign, &local] {
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|error| error.to_string().contains("belongs to another owner")),
                "a foreign or NULL-owner branch must be refused: {refused:?}"
            );
        }
        assert_eq!(
            branch_owners(&db).await,
            vec![
                ("branch-a".to_string(), Some(org_a.clone())),
                ("branch-local".to_string(), None),
                ("branch-of-b".to_string(), Some(org_b.clone())),
            ],
            "the admitted branch carries its org; no existing branch changes owner"
        );
        assert_eq!(
            intents,
            vec![(
                "token-a".to_string(),
                "branch-a".to_string(),
                Some(org_a.clone())
            )],
            "no intent may be attached to another owner's branch"
        );
    }
}

/// `redact_launch_arguments` and the capsule validator are one contract: what
/// the redactor emits, admission accepts; what admission already accepts, the
/// redactor returns unchanged; and no inline secret survives it.
#[cfg(test)]
mod launch_argument_redaction_tests {
    use super::*;

    const SECRET: &str = "sk-live-planted-4f3e2d1c0b9a8f7e";

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn test_session_supervision_launch_arguments_redaction_is_admissible() {
        let corpus = [
            args(&["claude", "--llm-api-key", SECRET, "--model", "sonnet"]),
            args(&["claude", &format!("--api-key={SECRET}"), "--no-sandbox"]),
            args(&["tool", "--token", SECRET]),
            args(&[
                "curl",
                "--header",
                &format!("Authorization: Bearer {SECRET}"),
            ]),
            args(&["curl", &format!("-HAuthorization: Bearer {SECRET}")]),
            args(&["curl", "bearer", SECRET]),
            args(&[
                "tool",
                "--env",
                &format!("API_TOKEN={SECRET}"),
                "--env",
                "PLAIN=1",
            ]),
            args(&["tool", &format!("--env=API_TOKEN={SECRET}")]),
            args(&["tool", &format!("-u{SECRET}")]),
            args(&["tool", &format!("https://user:{SECRET}@example.com/x")]),
            args(&["tool", "--llm-api-key"]),
        ];
        for input in corpus {
            let output = redact_launch_arguments(&input);
            assert!(
                !output.join(" ").contains(SECRET),
                "a secret survived redaction of {input:?}: {output:?}"
            );
            validate_launch_arguments(&output).unwrap_or_else(|error| {
                panic!("redacted {input:?} -> {output:?} is not admissible: {error}")
            });
        }
    }

    #[test]
    fn test_session_supervision_launch_non_credential_options_are_kept() {
        // Quantities and boolean flags that merely end like a credential name
        // are legitimate launch arguments: kept, and not swallowing the
        // argument that follows them.
        let legitimate = args(&[
            "agent",
            "--max-tokens",
            "4096",
            "--max-token",
            "4096",
            "--show-token",
            "--model",
            "sonnet",
            "--secret-shielding",
            "--require-password",
        ]);
        validate_launch_arguments(&legitimate).expect("legitimate arguments are admissible");
        assert_eq!(redact_launch_arguments(&legitimate), legitimate);
        // A credential-named option followed by an option is a flag, not a
        // credential carrier; followed by a value it still is one.
        let flag_then_secret = args(&[
            "agent",
            "--show-token",
            "--model",
            "m",
            "--db-password",
            SECRET,
        ]);
        assert_eq!(
            redact_launch_arguments(&flag_then_secret),
            args(&["agent", "--show-token", "--model", "m"])
        );
    }

    #[test]
    fn test_session_supervision_launch_env_option_keeps_name_only() {
        let output = redact_launch_arguments(&args(&["tool", "--env", "API_TOKEN=abc123xyz"]));
        assert_eq!(output, args(&["tool", "--env", "API_TOKEN"]));
    }

    #[test]
    fn test_session_supervision_launch_safe_arguments_unchanged() {
        let safe = args(&[
            "codex",
            "--model",
            "gpt-5",
            "--llm-api-key",
            "secret://provider/account",
            "--prompt-snapshot",
            "/tmp/prompt.json",
            "prompt:sha256:0123",
        ]);
        validate_launch_arguments(&safe).expect("the fixture is admissible");
        assert_eq!(redact_launch_arguments(&safe), safe);
    }
}
