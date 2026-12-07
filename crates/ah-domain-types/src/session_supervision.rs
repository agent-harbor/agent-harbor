// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared vocabulary for durable agent-session supervision.
//!
//! Desired progress and observed execution deliberately remain independent:
//! process disappearance is an observation, never terminal evidence. These
//! types implement the distinctions in Agent Session Supervision §§1–2, 5,
//! 7–8; persistence and reconciliation are introduced by later milestones.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

use crate::AgentSoftware;

mod authorization;
mod recovery_attempt;
mod recovery_evidence;
mod recovery_instruction;
mod runner_report;

pub use authorization::{
    AgentRequestCapability, ApprovalRule, AuthorityDimension, AuthorizationDecision,
    AuthorizationOutcome, AuthorizationRefusal, ContinuationApprovalPolicy,
    ContinuationAuthorizationRequest, ProfileAuthority, RequestAuthority, authorize_continuation,
};
pub use recovery_attempt::{
    DeliveryHistorySource, DeliveryTransitionError, InstructionDeliveryEvidence,
    InstructionDeliveryState, RecoveryAttemptState,
};

pub use recovery_evidence::{
    AmbiguityKind, CrashEvidence, JobObjectMemoryLimit, OomAttributionError, OomEvidenceSource,
    PanicEvidence, ProcessTermination, RecoveryEvidence, RecoveryEvidenceClass,
    RecoveryEvidenceError, RecoveryEvidenceRecord, SYSTEMD_OOM_KILL_RESULT,
    StaleContinuationTarget, TerminalObservation, TerminationObservation, TerminationSignal,
    ZERO_EXIT_WITHOUT_PROOF_REASON, ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST, classify_termination,
};
pub use recovery_instruction::{
    DroppedRecoveryInstruction, InstructionAttribution, InstructionDropReason,
    RECOVERY_INSTRUCTION_TEMPLATE_VERSION, RESTART_CAPTURE_SUMMARY_MAX_BYTES, RecoveryInstruction,
    RecoveryInstructionError, RecoveryInstructionIdentity, RecoveryInstructionTemplate,
    RecoveryInstructionTemplateRef, RestartCaptureSummary, SystemComponent,
};
pub use runner_report::{
    RUNNER_HEARTBEAT_INTERVAL, RUNNER_MISSED_HEARTBEATS_BEFORE_STALE, RUNNER_REPORT_MAX_BYTES,
    RUNNER_REPORT_SCHEMA, RUNNER_STALE_AFTER, RunnerContainmentState, RunnerReport,
    RunnerReportError, RunnerReportKind, runner_is_stale, runner_is_stale_after,
};

/// Derive the stable, collision-resistant live-reference identity for one
/// logical session obligation and activation payload. Execution epochs are
/// deliberately excluded because recovery replaces an execution, not the
/// obligation that owns the payload pin.
pub fn session_obligation_payload_reference_id(
    session_id: &str,
    payload_identity: &str,
) -> Result<String, SupervisionStateError> {
    require_non_empty(session_id, "session_id")?;
    require_non_empty(payload_identity, "payload_identity")?;
    let mut digest = Sha256::new();
    digest.update(b"agent-harbor/session-obligation-payload/v1\0");
    for value in [session_id.as_bytes(), payload_identity.as_bytes()] {
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value);
    }
    Ok(format!("session-obligation-{:x}", digest.finalize()))
}

/// Derive the non-reversible verifier stored beside obligation payload pins.
///
/// The corresponding random authority stays in the obligation ledger. This
/// lets the activation store reject caller-fabricated terminal release
/// requests without persisting the release capability in its public manifest.
pub fn session_obligation_release_authority_digest(
    authority: &str,
) -> Result<String, SupervisionStateError> {
    require_non_empty(authority, "session_obligation_release_authority")?;
    let mut digest = Sha256::new();
    digest.update(b"agent-harbor/session-obligation-release-authority/v1\0");
    digest.update((authority.len() as u64).to_be_bytes());
    digest.update(authority.as_bytes());
    Ok(format!("sha256:{:x}", digest.finalize()))
}

/// Why a supervision record or requested transition is not safe to commit.
///
/// The variants are intentionally protocol-specific: callers can persist a
/// durable blocker without parsing an error string or collapsing missing
/// evidence into a generic invalid-state result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisionStateError {
    EmptyField(&'static str),
    IllegalDesiredTransition {
        from: DesiredProgress,
        to: DesiredProgress,
    },
    IllegalObservedTransition {
        from: ObservedExecution,
        to: ObservedExecution,
    },
    TerminalEvidenceRequired,
    TerminalEvidenceForbidden,
    ConflictingTerminalEvidence,
    CompletionCapabilityRejected,
    CompletionProofSessionMismatch,
    CompletionProofEpochMismatch,
    CompletionCapabilityAcceptanceMismatch,
    CompletionWritesNotDurable,
    CompletionSuperseded,
    TerminalPublishersNotFenced,
    TerminalActionUnauthorized,
    TerminalActionSessionMismatch,
    TerminalActionEpochMismatch,
    TerminalActionAuthorizationMismatch,
    TerminalActionSuperseded,
    IllegalContinuationTransition {
        from: ContinuationOperationState,
        to: ContinuationOperationState,
    },
    ContinuationEvidenceRegressed(&'static str),
    OperationStateNotApplicable,
    InProcessAcknowledgementRequired,
    UnexpectedInProcessAcknowledgement,
    InProcessReplacementEvidenceForbidden,
    TargetExecutorUnresolved,
    TargetAssignmentIntentRequired,
    TargetResourceIntentRequired,
    CheckpointRequired,
    CheckpointOperationMismatch,
    CheckpointSessionMismatch,
    CheckpointEpochMismatch,
    CheckpointInitiatorMismatch,
    SourceEpochFenceRequired,
    TargetExecutionRequired,
    TargetVerificationRequired,
    TargetAdoptionRequired,
    ForkChildObligationRequired,
    ForkChildSessionRequired,
    ForkChildBranchIntentRequired,
    ForkChildAssignmentIntentRequired,
    ForkChildAssignmentIntentMismatch,
    ForkChildResourceIntentRequired,
    ForkParentFenceForbidden,
    ForkParentPreservationRequired,
    ForkParentMutated,
    NonForkChildEvidenceForbidden,
    NonForkParentPreservationEvidenceForbidden,
    IllegalAssignmentTransition {
        from: ExecutorAssignmentState,
        to: ExecutorAssignmentState,
    },
    AssignmentResourceIntentRequired,
    DuplicateActivationPayload,
    AssignmentResourcesNotConfirmedAbsent,
    AssignmentAbsenceContradictsState,
}

impl fmt::Display for SupervisionStateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for SupervisionStateError {}

/// What Agent Harbor is durably required to make true for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DesiredProgress {
    /// Exactly one authoritative execution must be live or recovering.
    Progressing,
    /// The session is intentionally dormant until durable input arrives.
    AwaitingInput,
    /// An authorized actor or policy has parked the open obligation.
    Suspended,
    /// A permitted completion proof or terminal action has been committed.
    Terminal,
}

impl DesiredProgress {
    pub const ALL: [Self; 4] = [
        Self::Progressing,
        Self::AwaitingInput,
        Self::Suspended,
        Self::Terminal,
    ];

    /// Context-free graph adjacency only. Protocol authorization belongs to
    /// [`SessionObligationState::transition_desired_progress`].
    fn structurally_allows(self, next: Self) -> bool {
        self == next || !matches!(self, Self::Terminal)
    }
}

/// What the supervisor currently observes about the execution substrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObservedExecution {
    /// No execution with a valid current-epoch identity is observed.
    Absent,
    /// A bounded attempt is rediscovering or adopting a prior execution.
    Salvaging,
    /// A validated current-epoch execution is attached.
    Live,
    /// A prior or ambiguous execution is being made unable to publish.
    Fencing,
    /// A claimed recovery attempt is restoring or resuming the session.
    Recovering,
    /// A recorded condition currently prevents safe recovery.
    Blocked,
}

impl ObservedExecution {
    pub const ALL: [Self; 6] = [
        Self::Absent,
        Self::Salvaging,
        Self::Live,
        Self::Fencing,
        Self::Recovering,
        Self::Blocked,
    ];

    /// Context-free graph adjacency used only by the aggregate checked API.
    fn structurally_allows(self, next: Self) -> bool {
        self == next
            || match self {
                Self::Absent => matches!(next, Self::Salvaging | Self::Recovering | Self::Blocked),
                Self::Salvaging => matches!(
                    next,
                    Self::Live | Self::Fencing | Self::Recovering | Self::Blocked | Self::Absent
                ),
                Self::Live => matches!(next, Self::Fencing | Self::Absent | Self::Blocked),
                Self::Fencing => matches!(next, Self::Recovering | Self::Blocked | Self::Absent),
                Self::Recovering => {
                    matches!(
                        next,
                        Self::Live | Self::Fencing | Self::Blocked | Self::Absent
                    )
                }
                Self::Blocked => matches!(
                    next,
                    Self::Salvaging | Self::Recovering | Self::Fencing | Self::Absent
                ),
            }
    }
}

/// Conservative, evidence-derived reason for a recovery incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryCause {
    ConfirmedOom,
    AgentCrash,
    UnexpectedTermination,
    RunnerLoss,
    SupervisorRestart,
    SystemRestart,
    ExecutorLoss,
    NetworkPartition,
    ProviderDisconnect,
    PlannedMaintenance,
    HotUpgrade,
}

impl RecoveryCause {
    pub const ALL: [Self; 11] = [
        Self::ConfirmedOom,
        Self::AgentCrash,
        Self::UnexpectedTermination,
        Self::RunnerLoss,
        Self::SupervisorRestart,
        Self::SystemRestart,
        Self::ExecutorLoss,
        Self::NetworkPartition,
        Self::ProviderDisconnect,
        Self::PlannedMaintenance,
        Self::HotUpgrade,
    ];
}

/// How a proven recovery capability wakes the same durable session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WakeBehavior {
    /// Reconnect or poll an already-running local/remote actor; send no input.
    AttachOnly,
    /// Native history continues the unfinished turn; send no input.
    NativeAutoContinue,
    /// Resume the session but preserve its deliberate wait for user input.
    ResumeAwaitingInput,
    /// Resume and deliver at most one attributed recovery instruction.
    ResumeWithPrompt,
}

impl WakeBehavior {
    pub const ALL: [Self; 4] = [
        Self::AttachOnly,
        Self::NativeAutoContinue,
        Self::ResumeAwaitingInput,
        Self::ResumeWithPrompt,
    ];
}

/// Capability-specific evidence that permits a session to become terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompletionProof {
    ProtocolTerminal {
        proof_id: String,
        session_identity: String,
        execution_epoch: u64,
    },
    ProviderTerminalJob {
        proof_id: String,
        job_identity: String,
        execution_epoch: u64,
    },
    NativeFinalResult {
        proof_id: String,
        native_identity: String,
        execution_epoch: u64,
    },
}

impl CompletionProof {
    fn execution_epoch(&self) -> u64 {
        match self {
            Self::ProtocolTerminal {
                execution_epoch, ..
            }
            | Self::ProviderTerminalJob {
                execution_epoch, ..
            }
            | Self::NativeFinalResult {
                execution_epoch, ..
            } => *execution_epoch,
        }
    }

    fn proof_id(&self) -> &str {
        match self {
            Self::ProtocolTerminal { proof_id, .. }
            | Self::ProviderTerminalJob { proof_id, .. }
            | Self::NativeFinalResult { proof_id, .. } => proof_id,
        }
    }
}

/// An authorized actor's decision that closes an obligation (SS-2 items 2
/// and 3), independently of any completion proof the agent integration can
/// produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalActionKind {
    Cancel,
    Abandon,
    Delete,
    /// The session is complete: the task creator's decision, made in advance
    /// by the completion criteria it declared and exercised when they are met
    /// (`specs/Task-Completion-Criteria.md` TCC-AREQ6). The only kind whose
    /// session is published `completed`.
    Complete,
}

impl TerminalActionKind {
    pub const ALL: [Self; 4] = [Self::Cancel, Self::Abandon, Self::Delete, Self::Complete];
}

/// Auditable terminal decision plus the fencing confirmation it relies on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TerminalAction {
    pub kind: TerminalActionKind,
    pub action_id: String,
    /// Stable authorization/audit decision, never a bearer credential.
    pub authorization_id: String,
    pub initiator: Initiator,
    pub source_execution_fenced: bool,
}

/// Complete durable decision record for accepting a capability-defined result.
///
/// Every fact checked at the terminal compare-and-swap boundary is retained so
/// a restored daemon can validate the record without trusting lost process
/// memory or re-running a historical policy decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompletionAcceptance {
    pub ah_session_id: String,
    pub accepted_execution_epoch: u64,
    pub proof: CompletionProof,
    pub capability_revision: String,
    pub capability_acceptance_id: String,
    pub accepted_capability_revision: String,
    pub accepted_proof_id: String,
    pub capability_accepts_proof: bool,
    pub durable_acceptance_event_id: String,
    pub result_history_durability_evidence_id: String,
    pub result_and_history_writes_durable: bool,
    pub staleness_decision_id: String,
    pub no_newer_claim_or_input: bool,
    pub publisher_fencing_decision_id: String,
    pub all_publishers_fenced_or_absent: bool,
}

/// Complete durable decision record for an authorized cancellation,
/// abandonment, or deletion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizedTerminalAcceptance {
    pub ah_session_id: String,
    pub accepted_execution_epoch: u64,
    pub action: TerminalAction,
    pub authorization_acceptance_id: String,
    pub accepted_authorization_id: String,
    pub authorization_confirmed: bool,
    pub durable_acceptance_event_id: String,
    pub staleness_decision_id: String,
    pub no_newer_claim_or_input: bool,
    pub publisher_fencing_decision_id: String,
    pub all_publishers_fenced_or_absent: bool,
}

/// The one and only durable reason a session entered terminal desired state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalEvidence {
    Completion {
        acceptance: CompletionAcceptance,
    },
    AuthorizedAction {
        acceptance: AuthorizedTerminalAcceptance,
    },
}

/// Evidence supplied while atomically committing terminal desired state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalTransitionEvidence {
    Completion {
        acceptance: CompletionAcceptance,
    },
    AuthorizedAction {
        acceptance: AuthorizedTerminalAcceptance,
    },
}

/// Aggregate desired/observed state whose transitions cannot bypass evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionObligationState {
    session_id: String,
    current_execution_epoch: u64,
    desired_progress: DesiredProgress,
    observed_execution: ObservedExecution,
    terminal_evidence: Option<TerminalEvidence>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UncheckedSessionObligationState {
    session_id: String,
    current_execution_epoch: u64,
    desired_progress: DesiredProgress,
    observed_execution: ObservedExecution,
    terminal_evidence: Option<TerminalEvidence>,
}

impl TryFrom<UncheckedSessionObligationState> for SessionObligationState {
    type Error = SupervisionStateError;

    fn try_from(value: UncheckedSessionObligationState) -> Result<Self, Self::Error> {
        let state = Self {
            session_id: value.session_id,
            current_execution_epoch: value.current_execution_epoch,
            desired_progress: value.desired_progress,
            observed_execution: value.observed_execution,
            terminal_evidence: value.terminal_evidence,
        };
        state.validate()?;
        Ok(state)
    }
}

impl<'de> Deserialize<'de> for SessionObligationState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        UncheckedSessionObligationState::deserialize(deserializer)?
            .try_into()
            .map_err(serde::de::Error::custom)
    }
}

impl SessionObligationState {
    pub fn new(
        session_id: impl Into<String>,
        current_execution_epoch: u64,
        desired_progress: DesiredProgress,
        observed_execution: ObservedExecution,
    ) -> Result<Self, SupervisionStateError> {
        let state = Self {
            session_id: session_id.into(),
            current_execution_epoch,
            desired_progress,
            observed_execution,
            terminal_evidence: None,
        };
        state.validate()?;
        Ok(state)
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn current_execution_epoch(&self) -> u64 {
        self.current_execution_epoch
    }

    pub fn desired_progress(&self) -> DesiredProgress {
        self.desired_progress
    }

    pub fn observed_execution(&self) -> ObservedExecution {
        self.observed_execution
    }

    pub fn terminal_evidence(&self) -> Option<&TerminalEvidence> {
        self.terminal_evidence.as_ref()
    }

    pub fn validate(&self) -> Result<(), SupervisionStateError> {
        require_non_empty(&self.session_id, "session_id")?;
        match (self.desired_progress, &self.terminal_evidence) {
            (DesiredProgress::Terminal, Some(evidence)) => {
                validate_terminal_evidence(&self.session_id, self.current_execution_epoch, evidence)
            }
            (DesiredProgress::Terminal, None) => {
                Err(SupervisionStateError::TerminalEvidenceRequired)
            }
            (_, Some(_)) => Err(SupervisionStateError::TerminalEvidenceForbidden),
            (_, None) => Ok(()),
        }
    }

    pub fn transition_observed_execution(
        &mut self,
        next: ObservedExecution,
    ) -> Result<(), SupervisionStateError> {
        if !self.observed_execution.structurally_allows(next) {
            return Err(SupervisionStateError::IllegalObservedTransition {
                from: self.observed_execution,
                to: next,
            });
        }
        self.observed_execution = next;
        Ok(())
    }

    pub fn transition_desired_progress(
        &mut self,
        next: DesiredProgress,
        evidence: Option<TerminalTransitionEvidence>,
    ) -> Result<(), SupervisionStateError> {
        if !self.desired_progress.structurally_allows(next) {
            return Err(SupervisionStateError::IllegalDesiredTransition {
                from: self.desired_progress,
                to: next,
            });
        }
        if next != DesiredProgress::Terminal {
            if evidence.is_some() {
                return Err(SupervisionStateError::TerminalEvidenceForbidden);
            }
            self.desired_progress = next;
            return Ok(());
        }
        if self.desired_progress == DesiredProgress::Terminal {
            return if evidence.is_none() {
                Ok(())
            } else {
                Err(SupervisionStateError::ConflictingTerminalEvidence)
            };
        }
        let committed = match evidence.ok_or(SupervisionStateError::TerminalEvidenceRequired)? {
            TerminalTransitionEvidence::Completion { acceptance } => {
                TerminalEvidence::Completion { acceptance }
            }
            TerminalTransitionEvidence::AuthorizedAction { acceptance } => {
                TerminalEvidence::AuthorizedAction { acceptance }
            }
        };
        let candidate = Self {
            desired_progress: next,
            terminal_evidence: Some(committed),
            ..self.clone()
        };
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
}

/// A durable reason why safe recovery cannot currently advance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockedRecoveryKind {
    CapabilityUnproven,
    VersionMismatch,
    MissingApproval,
    PrerequisiteUnavailable,
    PrivilegeDropUnproven,
    CredentialUnavailable,
    CorruptNativeState,
    AmbiguousExecution,
    ExecutorUnavailable,
    ProviderUnavailable,
    PolicyDenied,
    /// An earlier recovery generation's instruction was consumed and its
    /// delivery reconciled as ambiguous: whether the agent received it is not
    /// known. The next generation is blocked until someone resolves the
    /// ambiguity (Agent Session Supervision SS-12, operator decision
    /// 2026-11-23); no automatic retry resolves it.
    AmbiguousInstructionDelivery,
}

impl BlockedRecoveryKind {
    pub const ALL: [Self; 12] = [
        Self::CapabilityUnproven,
        Self::VersionMismatch,
        Self::MissingApproval,
        Self::PrerequisiteUnavailable,
        Self::PrivilegeDropUnproven,
        Self::CredentialUnavailable,
        Self::CorruptNativeState,
        Self::AmbiguousExecution,
        Self::ExecutorUnavailable,
        Self::ProviderUnavailable,
        Self::PolicyDenied,
        Self::AmbiguousInstructionDelivery,
    ];
}

/// Durable, visible recovery blocker. Retry exhaustion is represented here,
/// not by converting the session to a terminal state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlockedRecovery {
    pub kind: BlockedRecoveryKind,
    pub public_reason: String,
    pub retryable: bool,
    pub automatic_attempts_exhausted: bool,
}

/// Authenticated source of a continuation or terminal-control operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InitiatorKind {
    Developer,
    Agent,
    Manager,
    Policy,
}

impl InitiatorKind {
    pub const ALL: [Self; 4] = [Self::Developer, Self::Agent, Self::Manager, Self::Policy];
}

/// Stable attribution and authorization context. Bearer credentials are never
/// stored in this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Initiator {
    pub kind: InitiatorKind,
    pub principal_id: String,
    pub session_id: Option<String>,
    pub granted_scope: String,
    pub request_channel: String,
    pub causation_event_id: String,
}

/// Mutating operation admitted through the shared continuation coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationOperationKind {
    InProcessModelSwitch,
    ProfileTransition,
    Fork,
    ExecutorMigration,
}

impl ContinuationOperationKind {
    pub const ALL: [Self; 4] = [
        Self::InProcessModelSwitch,
        Self::ProfileTransition,
        Self::Fork,
        Self::ExecutorMigration,
    ];
}

/// Durable coordinator state from request through commit or cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationOperationState {
    Requested,
    ApprovalRequired,
    Preflight,
    Checkpointing,
    SourceFencing,
    TargetPreparing,
    TargetLaunching,
    Verifying,
    Committed,
    Blocked,
    Cancelling,
    Cancelled,
}

impl ContinuationOperationState {
    pub const ALL: [Self; 12] = [
        Self::Requested,
        Self::ApprovalRequired,
        Self::Preflight,
        Self::Checkpointing,
        Self::SourceFencing,
        Self::TargetPreparing,
        Self::TargetLaunching,
        Self::Verifying,
        Self::Committed,
        Self::Blocked,
        Self::Cancelling,
        Self::Cancelled,
    ];

    /// Context-free graph adjacency used only by the aggregate checked API.
    fn structurally_allows(self, next: Self) -> bool {
        self == next
            || match self {
                Self::Requested => matches!(
                    next,
                    Self::ApprovalRequired | Self::Preflight | Self::Blocked | Self::Cancelling
                ),
                Self::ApprovalRequired => {
                    matches!(next, Self::Preflight | Self::Blocked | Self::Cancelling)
                }
                Self::Preflight => matches!(
                    next,
                    Self::Checkpointing | Self::Committed | Self::Blocked | Self::Cancelling
                ),
                Self::Checkpointing => {
                    matches!(next, Self::SourceFencing | Self::Blocked | Self::Cancelling)
                }
                Self::SourceFencing => {
                    matches!(
                        next,
                        Self::TargetPreparing | Self::Blocked | Self::Cancelling
                    )
                }
                Self::TargetPreparing => {
                    matches!(
                        next,
                        Self::TargetLaunching | Self::Blocked | Self::Cancelling
                    )
                }
                Self::TargetLaunching => {
                    matches!(next, Self::Verifying | Self::Blocked | Self::Cancelling)
                }
                Self::Verifying => {
                    matches!(next, Self::Committed | Self::Blocked | Self::Cancelling)
                }
                Self::Blocked => matches!(
                    next,
                    Self::ApprovalRequired
                        | Self::Preflight
                        | Self::Checkpointing
                        | Self::SourceFencing
                        | Self::TargetPreparing
                        | Self::TargetLaunching
                        | Self::Verifying
                        | Self::Cancelling
                ),
                Self::Cancelling => matches!(next, Self::Cancelled | Self::Blocked),
                Self::Committed | Self::Cancelled => false,
            }
    }
}

/// How target placement is requested before it resolves to a durable executor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", content = "executorId", rename_all = "snake_case")]
pub enum ExecutorSelector {
    Current,
    Specific(String),
    Schedule,
}

/// How canonical AHR history is materialized for a target agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AhrImportMode {
    Native,
    StructuredContext,
    Replay,
}

impl AhrImportMode {
    pub const ALL: [Self; 3] = [Self::Native, Self::StructuredContext, Self::Replay];
}

/// Origin of an exact runtime payload retained by a session obligation.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ActivationPayloadSource {
    /// A version directory owned directly by the activation store.
    #[default]
    ActivationStoreVersion,
    /// An immutable package-manager root whose channel and optional GC root
    /// must survive for the full obligation lifetime.
    ImmutablePackageRoot {
        channel: String,
        gc_root: Option<String>,
    },
}

/// Exact runtime payload retained for the full obligation lifetime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActivationPayloadIdentity {
    pub component: String,
    pub version: String,
    pub root: String,
    #[serde(default)]
    pub source: ActivationPayloadSource,
}

/// Exact execution profile requested for a transition or fork.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TargetExecutionProfile {
    pub agent_software: AgentSoftware,
    pub version_constraint: String,
    pub integration: String,
    pub recovery_capability_revision: String,
    pub model: String,
    pub provider_account_reference: Option<String>,
    pub sandbox_policy_digest: String,
    pub approval_policy_digest: String,
    pub tool_policy_digest: String,
    pub network_policy_digest: String,
    pub filesystem_policy_digest: String,
    pub secret_policy_digest: String,
    pub resource_policy_digest: String,
    pub activation_payloads: Vec<ActivationPayloadIdentity>,
    pub executor: ExecutorSelector,
    pub import_mode: AhrImportMode,
    pub context_policy: String,
}

/// Immutable, content-addressed AHR prefix and matching filesystem fence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AhrContinuationCheckpoint {
    pub checkpoint_id: String,
    pub content_digest: String,
    pub source_session_id: String,
    pub recording_id: String,
    pub acknowledged_event_sequence: u64,
    pub session_moment_id: String,
    pub filesystem_content_id: String,
    pub source_profile_generation: u64,
    pub source_native_identity: Option<String>,
    pub source_executor_id: String,
    pub source_execution_epoch: u64,
    pub launch_capsule_revision: String,
    pub coverage_manifest_digest: String,
    pub operation_id: String,
    pub initiator: Initiator,
}

/// Durable proof that a fork left the parent obligation, execution epoch, and
/// executor assignment unchanged while creating the child from a consistent
/// AHR cut.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForkParentPreservationEvidence {
    pub evidence_id: String,
    pub before_obligation_digest: String,
    pub after_obligation_digest: String,
    pub before_execution_epoch: u64,
    pub after_execution_epoch: u64,
    pub before_assignment_digest: String,
    pub after_assignment_digest: String,
}

/// Durable evidence accumulated by one continuation operation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContinuationOperationEvidence {
    pub in_process_model_acknowledged: bool,
    pub checkpoint: Option<AhrContinuationCheckpoint>,
    pub resolved_target_executor_id: Option<String>,
    pub target_assignment_intent_id: Option<String>,
    pub target_resource_intent_ids: Vec<String>,
    pub source_epoch_fenced: bool,
    pub target_execution_id: Option<String>,
    pub target_identity_verified: bool,
    pub target_adopted: bool,
    pub child_session_id: Option<String>,
    pub child_obligation_committed: bool,
    pub child_branch_intent_id: Option<String>,
    pub child_assignment_intent_id: Option<String>,
    pub child_resource_intent_ids: Vec<String>,
    pub parent_preservation: Option<ForkParentPreservationEvidence>,
}

/// Aggregate continuation record. All state changes are checked against the
/// durable evidence supplied for the new state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionContinuationOperation {
    operation_id: String,
    source_session_id: String,
    source_execution_epoch: u64,
    kind: ContinuationOperationKind,
    state: ContinuationOperationState,
    initiator: Initiator,
    target_profile: TargetExecutionProfile,
    evidence: ContinuationOperationEvidence,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UncheckedSessionContinuationOperation {
    operation_id: String,
    source_session_id: String,
    source_execution_epoch: u64,
    kind: ContinuationOperationKind,
    state: ContinuationOperationState,
    initiator: Initiator,
    target_profile: TargetExecutionProfile,
    evidence: ContinuationOperationEvidence,
}

impl TryFrom<UncheckedSessionContinuationOperation> for SessionContinuationOperation {
    type Error = SupervisionStateError;

    fn try_from(value: UncheckedSessionContinuationOperation) -> Result<Self, Self::Error> {
        let operation = Self {
            operation_id: value.operation_id,
            source_session_id: value.source_session_id,
            source_execution_epoch: value.source_execution_epoch,
            kind: value.kind,
            state: value.state,
            initiator: value.initiator,
            target_profile: value.target_profile,
            evidence: value.evidence,
        };
        operation.validate()?;
        Ok(operation)
    }
}

impl<'de> Deserialize<'de> for SessionContinuationOperation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        UncheckedSessionContinuationOperation::deserialize(deserializer)?
            .try_into()
            .map_err(serde::de::Error::custom)
    }
}

impl SessionContinuationOperation {
    pub fn new(
        operation_id: impl Into<String>,
        source_session_id: impl Into<String>,
        source_execution_epoch: u64,
        kind: ContinuationOperationKind,
        initiator: Initiator,
        target_profile: TargetExecutionProfile,
    ) -> Result<Self, SupervisionStateError> {
        let operation = Self {
            operation_id: operation_id.into(),
            source_session_id: source_session_id.into(),
            source_execution_epoch,
            kind,
            state: ContinuationOperationState::Requested,
            initiator,
            target_profile,
            evidence: ContinuationOperationEvidence::default(),
        };
        operation.validate()?;
        Ok(operation)
    }

    pub fn kind(&self) -> ContinuationOperationKind {
        self.kind
    }

    /// Stable operation identity used by persistence and effect idempotency.
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    /// Logical session whose execution profile or placement is being continued.
    pub fn source_session_id(&self) -> &str {
        &self.source_session_id
    }

    /// Source epoch against which checkpoint, completion, and fencing race.
    pub fn source_execution_epoch(&self) -> u64 {
        self.source_execution_epoch
    }

    pub fn state(&self) -> ContinuationOperationState {
        self.state
    }

    pub fn evidence(&self) -> &ContinuationOperationEvidence {
        &self.evidence
    }

    /// Authenticated request attribution. This contains stable references, not
    /// the bearer capability used to authenticate the request.
    pub fn initiator(&self) -> &Initiator {
        &self.initiator
    }

    /// Exact target software/model/policy profile selected at admission.
    pub fn target_profile(&self) -> &TargetExecutionProfile {
        &self.target_profile
    }

    pub fn validate(&self) -> Result<(), SupervisionStateError> {
        require_non_empty(&self.operation_id, "operation_id")?;
        require_non_empty(&self.source_session_id, "source_session_id")?;
        validate_initiator(&self.initiator)?;
        validate_target_profile(&self.target_profile)?;
        validate_continuation_evidence(self)
    }

    pub fn transition_to(
        &mut self,
        next: ContinuationOperationState,
        evidence: ContinuationOperationEvidence,
    ) -> Result<(), SupervisionStateError> {
        self.validate()?;
        if !self.operation_allows_transition(next) {
            return Err(SupervisionStateError::IllegalContinuationTransition {
                from: self.state,
                to: next,
            });
        }
        if self.state == ContinuationOperationState::Preflight
            && next == ContinuationOperationState::Committed
            && self.kind != ContinuationOperationKind::InProcessModelSwitch
        {
            return Err(SupervisionStateError::OperationStateNotApplicable);
        }
        validate_evidence_monotonic(&self.evidence, &evidence)?;
        let candidate = Self {
            state: next,
            evidence,
            ..self.clone()
        };
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    fn operation_allows_transition(&self, next: ContinuationOperationState) -> bool {
        if self.state == next {
            return true;
        }
        if self.kind != ContinuationOperationKind::Fork {
            return self.state.structurally_allows(next);
        }
        match self.state {
            ContinuationOperationState::Checkpointing => matches!(
                next,
                ContinuationOperationState::TargetPreparing
                    | ContinuationOperationState::Blocked
                    | ContinuationOperationState::Cancelling
            ),
            ContinuationOperationState::SourceFencing => false,
            ContinuationOperationState::Blocked => matches!(
                next,
                ContinuationOperationState::ApprovalRequired
                    | ContinuationOperationState::Preflight
                    | ContinuationOperationState::Checkpointing
                    | ContinuationOperationState::TargetPreparing
                    | ContinuationOperationState::TargetLaunching
                    | ContinuationOperationState::Verifying
                    | ContinuationOperationState::Cancelling
            ),
            _ => {
                self.state.structurally_allows(next)
                    && next != ContinuationOperationState::SourceFencing
            }
        }
    }
}

/// Lifecycle of executor-local resources owned by a session generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorAssignmentState {
    IntentCommitted,
    Preparing,
    Authoritative,
    ReleasePending,
    Retired,
    Blocked,
}

impl ExecutorAssignmentState {
    pub const ALL: [Self; 6] = [
        Self::IntentCommitted,
        Self::Preparing,
        Self::Authoritative,
        Self::ReleasePending,
        Self::Retired,
        Self::Blocked,
    ];

    /// Context-free graph adjacency used only by the aggregate checked API.
    fn structurally_allows(self, next: Self) -> bool {
        self == next
            || match self {
                Self::IntentCommitted => {
                    matches!(next, Self::Preparing | Self::Blocked | Self::ReleasePending)
                }
                Self::Preparing => matches!(
                    next,
                    Self::Authoritative | Self::Blocked | Self::ReleasePending
                ),
                Self::Authoritative => matches!(next, Self::ReleasePending | Self::Blocked),
                Self::Blocked => {
                    matches!(
                        next,
                        Self::Preparing | Self::Authoritative | Self::ReleasePending
                    )
                }
                Self::ReleasePending => matches!(next, Self::Retired | Self::Blocked),
                Self::Retired => false,
            }
    }
}

/// Durable obligation for executor-local preparation, pins, fencing, and
/// confirmed cleanup. Removing a route cannot retire this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExecutorSessionAssignment {
    assignment_id: String,
    session_id: String,
    executor_id: String,
    profile_generation: u64,
    execution_epoch: u64,
    state: ExecutorAssignmentState,
    resource_intent_ids: Vec<String>,
    resources_confirmed_absent: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UncheckedExecutorSessionAssignment {
    assignment_id: String,
    session_id: String,
    executor_id: String,
    profile_generation: u64,
    execution_epoch: u64,
    state: ExecutorAssignmentState,
    resource_intent_ids: Vec<String>,
    resources_confirmed_absent: bool,
}

impl TryFrom<UncheckedExecutorSessionAssignment> for ExecutorSessionAssignment {
    type Error = SupervisionStateError;

    fn try_from(value: UncheckedExecutorSessionAssignment) -> Result<Self, Self::Error> {
        let assignment = Self {
            assignment_id: value.assignment_id,
            session_id: value.session_id,
            executor_id: value.executor_id,
            profile_generation: value.profile_generation,
            execution_epoch: value.execution_epoch,
            state: value.state,
            resource_intent_ids: value.resource_intent_ids,
            resources_confirmed_absent: value.resources_confirmed_absent,
        };
        assignment.validate()?;
        Ok(assignment)
    }
}

impl<'de> Deserialize<'de> for ExecutorSessionAssignment {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        UncheckedExecutorSessionAssignment::deserialize(deserializer)?
            .try_into()
            .map_err(serde::de::Error::custom)
    }
}

impl ExecutorSessionAssignment {
    pub fn new(
        assignment_id: impl Into<String>,
        session_id: impl Into<String>,
        executor_id: impl Into<String>,
        profile_generation: u64,
        execution_epoch: u64,
        resource_intent_ids: Vec<String>,
    ) -> Result<Self, SupervisionStateError> {
        let assignment = Self {
            assignment_id: assignment_id.into(),
            session_id: session_id.into(),
            executor_id: executor_id.into(),
            profile_generation,
            execution_epoch,
            state: ExecutorAssignmentState::IntentCommitted,
            resource_intent_ids,
            resources_confirmed_absent: false,
        };
        assignment.validate()?;
        Ok(assignment)
    }

    pub fn state(&self) -> ExecutorAssignmentState {
        self.state
    }

    pub fn assignment_id(&self) -> &str {
        &self.assignment_id
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn executor_id(&self) -> &str {
        &self.executor_id
    }

    pub fn profile_generation(&self) -> u64 {
        self.profile_generation
    }

    pub fn execution_epoch(&self) -> u64 {
        self.execution_epoch
    }

    pub fn resource_intent_ids(&self) -> &[String] {
        &self.resource_intent_ids
    }

    pub fn resources_confirmed_absent(&self) -> bool {
        self.resources_confirmed_absent
    }

    pub fn validate(&self) -> Result<(), SupervisionStateError> {
        require_non_empty(&self.assignment_id, "assignment_id")?;
        require_non_empty(&self.session_id, "session_id")?;
        require_non_empty(&self.executor_id, "executor_id")?;
        if self.resource_intent_ids.is_empty() {
            return Err(SupervisionStateError::AssignmentResourceIntentRequired);
        }
        if self.resources_confirmed_absent
            && !matches!(
                self.state,
                ExecutorAssignmentState::ReleasePending | ExecutorAssignmentState::Retired
            )
        {
            return Err(SupervisionStateError::AssignmentAbsenceContradictsState);
        }
        if self.state == ExecutorAssignmentState::Retired && !self.resources_confirmed_absent {
            return Err(SupervisionStateError::AssignmentResourcesNotConfirmedAbsent);
        }
        Ok(())
    }

    pub fn confirm_resources_absent(&mut self) -> Result<(), SupervisionStateError> {
        if self.state != ExecutorAssignmentState::ReleasePending {
            return Err(SupervisionStateError::AssignmentAbsenceContradictsState);
        }
        self.resources_confirmed_absent = true;
        Ok(())
    }

    pub fn transition_to(
        &mut self,
        next: ExecutorAssignmentState,
    ) -> Result<(), SupervisionStateError> {
        self.validate()?;
        if !self.state.structurally_allows(next) {
            return Err(SupervisionStateError::IllegalAssignmentTransition {
                from: self.state,
                to: next,
            });
        }
        let candidate = Self {
            state: next,
            ..self.clone()
        };
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
}

fn require_non_empty(value: &str, field: &'static str) -> Result<(), SupervisionStateError> {
    if value.trim().is_empty() {
        Err(SupervisionStateError::EmptyField(field))
    } else {
        Ok(())
    }
}

fn validate_initiator(initiator: &Initiator) -> Result<(), SupervisionStateError> {
    require_non_empty(&initiator.principal_id, "initiator.principal_id")?;
    require_non_empty(&initiator.granted_scope, "initiator.granted_scope")?;
    require_non_empty(&initiator.request_channel, "initiator.request_channel")?;
    require_non_empty(
        &initiator.causation_event_id,
        "initiator.causation_event_id",
    )?;
    if let Some(session_id) = &initiator.session_id {
        require_non_empty(session_id, "initiator.session_id")?;
    } else if initiator.kind == InitiatorKind::Agent {
        return Err(SupervisionStateError::EmptyField("initiator.session_id"));
    }
    Ok(())
}

fn validate_completion_proof(proof: &CompletionProof) -> Result<(), SupervisionStateError> {
    match proof {
        CompletionProof::ProtocolTerminal {
            proof_id,
            session_identity,
            ..
        } => {
            require_non_empty(proof_id, "completion_proof.proof_id")?;
            require_non_empty(session_identity, "completion_proof.session_identity")
        }
        CompletionProof::ProviderTerminalJob {
            proof_id,
            job_identity,
            ..
        } => {
            require_non_empty(proof_id, "completion_proof.proof_id")?;
            require_non_empty(job_identity, "completion_proof.job_identity")
        }
        CompletionProof::NativeFinalResult {
            proof_id,
            native_identity,
            ..
        } => {
            require_non_empty(proof_id, "completion_proof.proof_id")?;
            require_non_empty(native_identity, "completion_proof.native_identity")
        }
    }
}

fn validate_terminal_action(action: &TerminalAction) -> Result<(), SupervisionStateError> {
    require_non_empty(&action.action_id, "terminal_action.action_id")?;
    require_non_empty(&action.authorization_id, "terminal_action.authorization_id")?;
    validate_initiator(&action.initiator)?;
    if !action.source_execution_fenced {
        return Err(SupervisionStateError::TerminalPublishersNotFenced);
    }
    Ok(())
}

fn validate_completion_acceptance(
    session_id: &str,
    current_execution_epoch: u64,
    acceptance: &CompletionAcceptance,
) -> Result<(), SupervisionStateError> {
    validate_completion_proof(&acceptance.proof)?;
    for (value, field) in [
        (
            &acceptance.ah_session_id,
            "completion_acceptance.ah_session_id",
        ),
        (
            &acceptance.capability_revision,
            "completion_acceptance.capability_revision",
        ),
        (
            &acceptance.capability_acceptance_id,
            "completion_acceptance.capability_acceptance_id",
        ),
        (
            &acceptance.accepted_capability_revision,
            "completion_acceptance.accepted_capability_revision",
        ),
        (
            &acceptance.accepted_proof_id,
            "completion_acceptance.accepted_proof_id",
        ),
        (
            &acceptance.durable_acceptance_event_id,
            "completion_acceptance.durable_acceptance_event_id",
        ),
        (
            &acceptance.result_history_durability_evidence_id,
            "completion_acceptance.result_history_durability_evidence_id",
        ),
        (
            &acceptance.staleness_decision_id,
            "completion_acceptance.staleness_decision_id",
        ),
        (
            &acceptance.publisher_fencing_decision_id,
            "completion_acceptance.publisher_fencing_decision_id",
        ),
    ] {
        require_non_empty(value, field)?;
    }
    if acceptance.ah_session_id != session_id {
        return Err(SupervisionStateError::CompletionProofSessionMismatch);
    }
    if acceptance.accepted_execution_epoch != current_execution_epoch
        || acceptance.proof.execution_epoch() != acceptance.accepted_execution_epoch
    {
        return Err(SupervisionStateError::CompletionProofEpochMismatch);
    }
    if !acceptance.capability_accepts_proof {
        return Err(SupervisionStateError::CompletionCapabilityRejected);
    }
    if acceptance.accepted_capability_revision != acceptance.capability_revision
        || acceptance.accepted_proof_id != acceptance.proof.proof_id()
    {
        return Err(SupervisionStateError::CompletionCapabilityAcceptanceMismatch);
    }
    if !acceptance.result_and_history_writes_durable {
        return Err(SupervisionStateError::CompletionWritesNotDurable);
    }
    if !acceptance.no_newer_claim_or_input {
        return Err(SupervisionStateError::CompletionSuperseded);
    }
    if !acceptance.all_publishers_fenced_or_absent {
        return Err(SupervisionStateError::TerminalPublishersNotFenced);
    }
    Ok(())
}

fn validate_authorized_terminal_acceptance(
    session_id: &str,
    current_execution_epoch: u64,
    acceptance: &AuthorizedTerminalAcceptance,
) -> Result<(), SupervisionStateError> {
    validate_terminal_action(&acceptance.action)?;
    for (value, field) in [
        (
            &acceptance.ah_session_id,
            "authorized_terminal_acceptance.ah_session_id",
        ),
        (
            &acceptance.authorization_acceptance_id,
            "authorized_terminal_acceptance.authorization_acceptance_id",
        ),
        (
            &acceptance.accepted_authorization_id,
            "authorized_terminal_acceptance.accepted_authorization_id",
        ),
        (
            &acceptance.durable_acceptance_event_id,
            "authorized_terminal_acceptance.durable_acceptance_event_id",
        ),
        (
            &acceptance.staleness_decision_id,
            "authorized_terminal_acceptance.staleness_decision_id",
        ),
        (
            &acceptance.publisher_fencing_decision_id,
            "authorized_terminal_acceptance.publisher_fencing_decision_id",
        ),
    ] {
        require_non_empty(value, field)?;
    }
    if acceptance.ah_session_id != session_id {
        return Err(SupervisionStateError::TerminalActionSessionMismatch);
    }
    if acceptance.accepted_execution_epoch != current_execution_epoch {
        return Err(SupervisionStateError::TerminalActionEpochMismatch);
    }
    if !acceptance.authorization_confirmed {
        return Err(SupervisionStateError::TerminalActionUnauthorized);
    }
    if acceptance.accepted_authorization_id != acceptance.action.authorization_id {
        return Err(SupervisionStateError::TerminalActionAuthorizationMismatch);
    }
    if !acceptance.no_newer_claim_or_input {
        return Err(SupervisionStateError::TerminalActionSuperseded);
    }
    if !acceptance.all_publishers_fenced_or_absent {
        return Err(SupervisionStateError::TerminalPublishersNotFenced);
    }
    Ok(())
}

fn validate_terminal_evidence(
    session_id: &str,
    current_execution_epoch: u64,
    evidence: &TerminalEvidence,
) -> Result<(), SupervisionStateError> {
    match evidence {
        TerminalEvidence::Completion { acceptance } => {
            validate_completion_acceptance(session_id, current_execution_epoch, acceptance)
        }
        TerminalEvidence::AuthorizedAction { acceptance } => {
            validate_authorized_terminal_acceptance(session_id, current_execution_epoch, acceptance)
        }
    }
}

fn validate_target_profile(profile: &TargetExecutionProfile) -> Result<(), SupervisionStateError> {
    for (value, field) in [
        (
            &profile.version_constraint,
            "target_profile.version_constraint",
        ),
        (&profile.integration, "target_profile.integration"),
        (
            &profile.recovery_capability_revision,
            "target_profile.recovery_capability_revision",
        ),
        (&profile.model, "target_profile.model"),
        (
            &profile.sandbox_policy_digest,
            "target_profile.sandbox_policy_digest",
        ),
        (
            &profile.approval_policy_digest,
            "target_profile.approval_policy_digest",
        ),
        (
            &profile.tool_policy_digest,
            "target_profile.tool_policy_digest",
        ),
        (
            &profile.network_policy_digest,
            "target_profile.network_policy_digest",
        ),
        (
            &profile.filesystem_policy_digest,
            "target_profile.filesystem_policy_digest",
        ),
        (
            &profile.secret_policy_digest,
            "target_profile.secret_policy_digest",
        ),
        (
            &profile.resource_policy_digest,
            "target_profile.resource_policy_digest",
        ),
        (&profile.context_policy, "target_profile.context_policy"),
    ] {
        require_non_empty(value, field)?;
    }
    if let Some(account) = &profile.provider_account_reference {
        require_non_empty(account, "target_profile.provider_account_reference")?;
    }
    if let ExecutorSelector::Specific(executor_id) = &profile.executor {
        require_non_empty(executor_id, "target_profile.executor")?;
    }
    if profile.activation_payloads.is_empty() {
        return Err(SupervisionStateError::EmptyField(
            "target_profile.activation_payloads",
        ));
    }
    let mut payload_components = std::collections::BTreeSet::new();
    for payload in &profile.activation_payloads {
        require_non_empty(
            &payload.component,
            "target_profile.activation_payload.component",
        )?;
        require_non_empty(
            &payload.version,
            "target_profile.activation_payload.version",
        )?;
        require_non_empty(&payload.root, "target_profile.activation_payload.root")?;
        if let ActivationPayloadSource::ImmutablePackageRoot { channel, gc_root } = &payload.source
        {
            require_non_empty(
                channel,
                "target_profile.activation_payload.source.immutable_package_root.channel",
            )?;
            if let Some(gc_root) = gc_root {
                require_non_empty(
                    gc_root,
                    "target_profile.activation_payload.source.immutable_package_root.gc_root",
                )?;
            }
        }
        if !payload_components.insert(payload.component.as_str()) {
            return Err(SupervisionStateError::DuplicateActivationPayload);
        }
    }
    Ok(())
}

fn validate_checkpoint(
    operation: &SessionContinuationOperation,
    checkpoint: &AhrContinuationCheckpoint,
) -> Result<(), SupervisionStateError> {
    for (value, field) in [
        (&checkpoint.checkpoint_id, "checkpoint.checkpoint_id"),
        (&checkpoint.content_digest, "checkpoint.content_digest"),
        (
            &checkpoint.source_session_id,
            "checkpoint.source_session_id",
        ),
        (&checkpoint.recording_id, "checkpoint.recording_id"),
        (
            &checkpoint.session_moment_id,
            "checkpoint.session_moment_id",
        ),
        (
            &checkpoint.filesystem_content_id,
            "checkpoint.filesystem_content_id",
        ),
        (
            &checkpoint.source_executor_id,
            "checkpoint.source_executor_id",
        ),
        (
            &checkpoint.launch_capsule_revision,
            "checkpoint.launch_capsule_revision",
        ),
        (
            &checkpoint.coverage_manifest_digest,
            "checkpoint.coverage_manifest_digest",
        ),
        (&checkpoint.operation_id, "checkpoint.operation_id"),
    ] {
        require_non_empty(value, field)?;
    }
    if checkpoint.operation_id != operation.operation_id {
        return Err(SupervisionStateError::CheckpointOperationMismatch);
    }
    if checkpoint.source_session_id != operation.source_session_id {
        return Err(SupervisionStateError::CheckpointSessionMismatch);
    }
    if checkpoint.source_execution_epoch != operation.source_execution_epoch {
        return Err(SupervisionStateError::CheckpointEpochMismatch);
    }
    if checkpoint.initiator != operation.initiator {
        return Err(SupervisionStateError::CheckpointInitiatorMismatch);
    }
    validate_initiator(&checkpoint.initiator)
}

fn continuation_replacement_evidence_present(evidence: &ContinuationOperationEvidence) -> bool {
    evidence.checkpoint.is_some()
        || evidence.resolved_target_executor_id.is_some()
        || evidence.target_assignment_intent_id.is_some()
        || !evidence.target_resource_intent_ids.is_empty()
        || evidence.source_epoch_fenced
        || evidence.target_execution_id.is_some()
        || evidence.target_identity_verified
        || evidence.target_adopted
        || evidence.child_session_id.is_some()
        || evidence.child_obligation_committed
        || evidence.child_branch_intent_id.is_some()
        || evidence.child_assignment_intent_id.is_some()
        || !evidence.child_resource_intent_ids.is_empty()
        || evidence.parent_preservation.is_some()
}

fn validate_fork_parent_preservation(
    operation: &SessionContinuationOperation,
    preservation: &ForkParentPreservationEvidence,
) -> Result<(), SupervisionStateError> {
    for (value, field) in [
        (&preservation.evidence_id, "parent_preservation.evidence_id"),
        (
            &preservation.before_obligation_digest,
            "parent_preservation.before_obligation_digest",
        ),
        (
            &preservation.after_obligation_digest,
            "parent_preservation.after_obligation_digest",
        ),
        (
            &preservation.before_assignment_digest,
            "parent_preservation.before_assignment_digest",
        ),
        (
            &preservation.after_assignment_digest,
            "parent_preservation.after_assignment_digest",
        ),
    ] {
        require_non_empty(value, field)?;
    }
    if preservation.before_obligation_digest != preservation.after_obligation_digest
        || preservation.before_execution_epoch != preservation.after_execution_epoch
        || preservation.before_execution_epoch != operation.source_execution_epoch
        || preservation.before_assignment_digest != preservation.after_assignment_digest
    {
        return Err(SupervisionStateError::ForkParentMutated);
    }
    Ok(())
}

fn validate_continuation_evidence(
    operation: &SessionContinuationOperation,
) -> Result<(), SupervisionStateError> {
    let evidence = &operation.evidence;
    for (value, field) in [
        (
            evidence.resolved_target_executor_id.as_deref(),
            "evidence.resolved_target_executor_id",
        ),
        (
            evidence.target_assignment_intent_id.as_deref(),
            "evidence.target_assignment_intent_id",
        ),
        (
            evidence.target_execution_id.as_deref(),
            "evidence.target_execution_id",
        ),
        (
            evidence.child_session_id.as_deref(),
            "evidence.child_session_id",
        ),
        (
            evidence.child_branch_intent_id.as_deref(),
            "evidence.child_branch_intent_id",
        ),
        (
            evidence.child_assignment_intent_id.as_deref(),
            "evidence.child_assignment_intent_id",
        ),
    ] {
        if let Some(value) = value {
            require_non_empty(value, field)?;
        }
    }
    if evidence.target_identity_verified && evidence.target_execution_id.is_none() {
        return Err(SupervisionStateError::TargetExecutionRequired);
    }
    if evidence.target_adopted && !evidence.target_identity_verified {
        return Err(SupervisionStateError::TargetVerificationRequired);
    }
    if let Some(checkpoint) = &evidence.checkpoint {
        validate_checkpoint(operation, checkpoint)?;
    }

    if operation.kind == ContinuationOperationKind::InProcessModelSwitch {
        if continuation_replacement_evidence_present(evidence) {
            return Err(SupervisionStateError::InProcessReplacementEvidenceForbidden);
        }
        if matches!(
            operation.state,
            ContinuationOperationState::Checkpointing
                | ContinuationOperationState::SourceFencing
                | ContinuationOperationState::TargetPreparing
                | ContinuationOperationState::TargetLaunching
                | ContinuationOperationState::Verifying
        ) {
            return Err(SupervisionStateError::OperationStateNotApplicable);
        }
        if operation.state == ContinuationOperationState::Committed
            && !evidence.in_process_model_acknowledged
        {
            return Err(SupervisionStateError::InProcessAcknowledgementRequired);
        }
        return Ok(());
    }

    if evidence.in_process_model_acknowledged {
        return Err(SupervisionStateError::UnexpectedInProcessAcknowledgement);
    }
    if operation.kind != ContinuationOperationKind::Fork
        && (evidence.child_session_id.is_some()
            || evidence.child_obligation_committed
            || evidence.child_branch_intent_id.is_some()
            || evidence.child_assignment_intent_id.is_some()
            || !evidence.child_resource_intent_ids.is_empty())
    {
        return Err(SupervisionStateError::NonForkChildEvidenceForbidden);
    }
    if operation.kind != ContinuationOperationKind::Fork && evidence.parent_preservation.is_some() {
        return Err(SupervisionStateError::NonForkParentPreservationEvidenceForbidden);
    }
    if operation.kind == ContinuationOperationKind::Fork {
        if operation.state == ContinuationOperationState::SourceFencing {
            return Err(SupervisionStateError::OperationStateNotApplicable);
        }
        if evidence.source_epoch_fenced {
            return Err(SupervisionStateError::ForkParentFenceForbidden);
        }
    }

    let requires_intents = matches!(
        operation.state,
        ContinuationOperationState::Checkpointing
            | ContinuationOperationState::SourceFencing
            | ContinuationOperationState::TargetPreparing
            | ContinuationOperationState::TargetLaunching
            | ContinuationOperationState::Verifying
            | ContinuationOperationState::Committed
    );
    if requires_intents {
        if evidence.resolved_target_executor_id.is_none() {
            return Err(SupervisionStateError::TargetExecutorUnresolved);
        }
        if evidence.target_assignment_intent_id.is_none() {
            return Err(SupervisionStateError::TargetAssignmentIntentRequired);
        }
        if evidence.target_resource_intent_ids.is_empty() {
            return Err(SupervisionStateError::TargetResourceIntentRequired);
        }
        if operation.kind == ContinuationOperationKind::Fork {
            if !evidence.child_obligation_committed {
                return Err(SupervisionStateError::ForkChildObligationRequired);
            }
            if evidence.child_session_id.is_none() {
                return Err(SupervisionStateError::ForkChildSessionRequired);
            }
            if evidence.child_branch_intent_id.is_none() {
                return Err(SupervisionStateError::ForkChildBranchIntentRequired);
            }
            if evidence.child_assignment_intent_id.is_none() {
                return Err(SupervisionStateError::ForkChildAssignmentIntentRequired);
            }
            if evidence.child_assignment_intent_id != evidence.target_assignment_intent_id {
                return Err(SupervisionStateError::ForkChildAssignmentIntentMismatch);
            }
            if evidence.child_resource_intent_ids.is_empty() {
                return Err(SupervisionStateError::ForkChildResourceIntentRequired);
            }
        }
    }

    let requires_checkpoint = matches!(
        operation.state,
        ContinuationOperationState::SourceFencing
            | ContinuationOperationState::TargetPreparing
            | ContinuationOperationState::TargetLaunching
            | ContinuationOperationState::Verifying
            | ContinuationOperationState::Committed
    );
    if requires_checkpoint && evidence.checkpoint.is_none() {
        return Err(SupervisionStateError::CheckpointRequired);
    }
    let requires_fence = matches!(
        operation.state,
        ContinuationOperationState::TargetPreparing
            | ContinuationOperationState::TargetLaunching
            | ContinuationOperationState::Verifying
            | ContinuationOperationState::Committed
    );
    if requires_fence
        && operation.kind != ContinuationOperationKind::Fork
        && !evidence.source_epoch_fenced
    {
        return Err(SupervisionStateError::SourceEpochFenceRequired);
    }
    if matches!(
        operation.state,
        ContinuationOperationState::Verifying | ContinuationOperationState::Committed
    ) && evidence.target_execution_id.is_none()
    {
        return Err(SupervisionStateError::TargetExecutionRequired);
    }
    if operation.state == ContinuationOperationState::Committed {
        if !evidence.target_identity_verified {
            return Err(SupervisionStateError::TargetVerificationRequired);
        }
        if !evidence.target_adopted {
            return Err(SupervisionStateError::TargetAdoptionRequired);
        }
        if operation.kind == ContinuationOperationKind::Fork {
            let preservation = evidence
                .parent_preservation
                .as_ref()
                .ok_or(SupervisionStateError::ForkParentPreservationRequired)?;
            validate_fork_parent_preservation(operation, preservation)?;
        }
    }
    Ok(())
}

fn validate_evidence_monotonic(
    previous: &ContinuationOperationEvidence,
    next: &ContinuationOperationEvidence,
) -> Result<(), SupervisionStateError> {
    macro_rules! preserve_bool {
        ($field:ident) => {
            if previous.$field && !next.$field {
                return Err(SupervisionStateError::ContinuationEvidenceRegressed(
                    stringify!($field),
                ));
            }
        };
    }
    macro_rules! preserve_value {
        ($field:ident) => {
            if previous.$field.is_some() && previous.$field != next.$field {
                return Err(SupervisionStateError::ContinuationEvidenceRegressed(
                    stringify!($field),
                ));
            }
        };
    }
    macro_rules! preserve_vec {
        ($field:ident) => {
            if !previous.$field.is_empty() && previous.$field != next.$field {
                return Err(SupervisionStateError::ContinuationEvidenceRegressed(
                    stringify!($field),
                ));
            }
        };
    }
    preserve_bool!(in_process_model_acknowledged);
    preserve_value!(checkpoint);
    preserve_value!(resolved_target_executor_id);
    preserve_value!(target_assignment_intent_id);
    preserve_vec!(target_resource_intent_ids);
    preserve_bool!(source_epoch_fenced);
    preserve_value!(target_execution_id);
    preserve_bool!(target_identity_verified);
    preserve_bool!(target_adopted);
    preserve_value!(child_session_id);
    preserve_bool!(child_obligation_committed);
    preserve_value!(child_branch_intent_id);
    preserve_value!(child_assignment_intent_id);
    preserve_vec!(child_resource_intent_ids);
    preserve_value!(parent_preservation);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Serialize, de::DeserializeOwned};
    use std::fmt::Debug;
    use std::io::Write;

    // Capture a failing assertion in a retained file even when it happens before
    // the existing successful-summary log. These pure tests have no subprocess
    // output or external fixtures; do not install a process-global panic hook.
    fn logged_test(name: &str, test: impl FnOnce()) {
        let path = test_log(name, &format!("test={name}\n"));
        let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test));
        if let Err(panic) = result {
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("non-string panic payload");
            let _ = writeln!(log, "failure={message}");
            let _ = log.flush();
            let size = log.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "full test log: {} ({size} bytes)",
                path.display()
            );
            std::panic::resume_unwind(panic);
        }
        writeln!(log, "result=passed").unwrap();
    }

    fn test_log(name: &str, body: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-domain-types/session-supervision");
        std::fs::create_dir_all(&dir).expect("create supervision test-log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        let mut log = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique supervision test log");
        log.write_all(body.as_bytes()).expect("write supervision test log");
        path
    }

    /// The persisted continuation boundary rejects incomplete/ambiguous payload
    /// profiles, including deserialization; required payloads have no empty
    /// compatibility default. Filesystem binding is the activation store's job.
    #[test]
    fn test_session_supervision_target_profile_payload_validation() {
        logged_test(
            "test_session_supervision_target_profile_payload_validation",
            || {
                let create = |profile| {
                    SessionContinuationOperation::new(
                        "operation-profile",
                        "session-a",
                        7,
                        ContinuationOperationKind::ProfileTransition,
                        initiator(InitiatorKind::Developer, false),
                        profile,
                    )
                };
                let mut valid = target_profile(None);
                let mut package = valid.activation_payloads[0].clone();
                package.component = "daemon".into();
                package.source = ActivationPayloadSource::ImmutablePackageRoot {
                    channel: "nix".into(),
                    gc_root: Some("/gc/daemon".into()),
                };
                valid.activation_payloads.push(package);
                let operation =
                    create(valid.clone()).expect("distinct managed and immutable components");
                assert_json_round_trip(&operation);
                assert_eq!(operation.target_profile(), &valid);
                let mut without_root = valid.clone();
                without_root.activation_payloads[1].source =
                    ActivationPayloadSource::ImmutablePackageRoot {
                        channel: "nix".into(),
                        gc_root: None,
                    };
                assert_json_round_trip(&create(without_root).expect("optional external GC link"));

                let baseline = serde_json::to_value(&operation).unwrap();
                // Removing the required field cannot silently deserialize to an
                // empty launch closure. Test the aggregate and raw profile shape.
                let mut missing = baseline.clone();
                assert!(
                    missing["targetProfile"]
                        .as_object_mut()
                        .unwrap()
                        .remove("activationPayloads")
                        .is_some()
                );
                assert!(serde_json::from_value::<SessionContinuationOperation>(missing).is_err());
                let mut missing_profile = serde_json::to_value(&valid).unwrap();
                assert!(
                    missing_profile.as_object_mut().unwrap().remove("activationPayloads").is_some()
                );
                assert!(serde_json::from_value::<TargetExecutionProfile>(missing_profile).is_err());

                let mut invalid = vec![];
                let mut empty = valid.clone();
                empty.activation_payloads.clear();
                invalid.push((
                    empty,
                    SupervisionStateError::EmptyField("target_profile.activation_payloads"),
                ));
                for component in ["", " \t\n"] {
                    for field in ["component", "version", "root", "channel", "gc_root"] {
                        let mut changed = valid.clone();
                        let payload = &mut changed.activation_payloads[1];
                        let expected = match field {
                            "component" => {
                                payload.component = component.into();
                                "target_profile.activation_payload.component"
                            }
                            "version" => {
                                payload.version = component.into();
                                "target_profile.activation_payload.version"
                            }
                            "root" => {
                                payload.root = component.into();
                                "target_profile.activation_payload.root"
                            }
                            "channel" => {
                                payload.source = ActivationPayloadSource::ImmutablePackageRoot {
                                    channel: component.into(),
                                    gc_root: None,
                                };
                                "target_profile.activation_payload.source.immutable_package_root.channel"
                            }
                            "gc_root" => {
                                payload.source = ActivationPayloadSource::ImmutablePackageRoot {
                                    channel: "nix".into(),
                                    gc_root: Some(component.into()),
                                };
                                "target_profile.activation_payload.source.immutable_package_root.gc_root"
                            }
                            _ => unreachable!(),
                        };
                        invalid.push((changed, SupervisionStateError::EmptyField(expected)));
                    }
                }
                // Same component is ambiguous even when all the other payload
                // fields differ; exact duplicate values are ambiguous too.
                let mut duplicate = valid.clone();
                duplicate.activation_payloads[1].component = "agent".into();
                invalid.push((duplicate, SupervisionStateError::DuplicateActivationPayload));
                let mut duplicate = valid.clone();
                duplicate.activation_payloads.push(valid.activation_payloads[0].clone());
                invalid.push((duplicate, SupervisionStateError::DuplicateActivationPayload));
                for (profile, expected) in invalid {
                    assert_eq!(
                        create(profile.clone()).unwrap_err(),
                        expected,
                        "profile={profile:?}"
                    );
                    let mut tampered = baseline.clone();
                    tampered["targetProfile"] = serde_json::to_value(profile).unwrap();
                    assert!(
                        serde_json::from_value::<SessionContinuationOperation>(tampered).is_err(),
                        "expected={expected:?}"
                    );
                }
            },
        );
    }

    fn assert_json_round_trip<T>(value: &T)
    where
        T: Clone + Debug + Eq + Serialize + DeserializeOwned,
    {
        let encoded = serde_json::to_vec(value).expect("serialize supervision value");
        let decoded = serde_json::from_slice::<T>(&encoded).expect("deserialize supervision value");
        assert_eq!(&decoded, value);
    }

    fn initiator(kind: InitiatorKind, with_session: bool) -> Initiator {
        Initiator {
            kind,
            principal_id: "principal-a".into(),
            session_id: with_session.then(|| "session-a".into()),
            granted_scope: "session.continue:self".into(),
            request_channel: "agent-command".into(),
            causation_event_id: "event-9".into(),
        }
    }

    fn target_profile(provider_account_reference: Option<String>) -> TargetExecutionProfile {
        TargetExecutionProfile {
            agent_software: AgentSoftware::Codex,
            version_constraint: "=fixture".into(),
            integration: "fixture".into(),
            recovery_capability_revision: "fixture-r1".into(),
            model: "fixture-model".into(),
            provider_account_reference,
            sandbox_policy_digest: "sha256:sandbox".into(),
            approval_policy_digest: "sha256:approval".into(),
            tool_policy_digest: "sha256:tool".into(),
            network_policy_digest: "sha256:network".into(),
            filesystem_policy_digest: "sha256:filesystem".into(),
            secret_policy_digest: "sha256:secret".into(),
            resource_policy_digest: "sha256:resource".into(),
            activation_payloads: vec![ActivationPayloadIdentity {
                component: "agent".into(),
                version: "fixture-v2".into(),
                root: "/activation/fixture-v2".into(),
                source: ActivationPayloadSource::ActivationStoreVersion,
            }],
            executor: ExecutorSelector::Current,
            import_mode: AhrImportMode::Native,
            context_policy: "complete-ahr-prefix".into(),
        }
    }

    fn completion_proof(epoch: u64) -> CompletionProof {
        CompletionProof::ProtocolTerminal {
            proof_id: "proof-a".into(),
            session_identity: "native-session-a".into(),
            execution_epoch: epoch,
        }
    }

    fn terminal_action(fenced: bool) -> TerminalAction {
        TerminalAction {
            kind: TerminalActionKind::Cancel,
            action_id: "action-a".into(),
            authorization_id: "authorization-a".into(),
            initiator: initiator(InitiatorKind::Developer, false),
            source_execution_fenced: fenced,
        }
    }

    fn valid_completion_acceptance(epoch: u64) -> CompletionAcceptance {
        CompletionAcceptance {
            ah_session_id: "session-a".into(),
            accepted_execution_epoch: epoch,
            proof: completion_proof(epoch),
            capability_revision: "capability-r1".into(),
            capability_acceptance_id: "capability-acceptance-a".into(),
            accepted_capability_revision: "capability-r1".into(),
            accepted_proof_id: "proof-a".into(),
            capability_accepts_proof: true,
            durable_acceptance_event_id: "event-terminal-a".into(),
            result_history_durability_evidence_id: "durability-a".into(),
            result_and_history_writes_durable: true,
            staleness_decision_id: "staleness-a".into(),
            no_newer_claim_or_input: true,
            publisher_fencing_decision_id: "publisher-fence-a".into(),
            all_publishers_fenced_or_absent: true,
        }
    }

    fn valid_completion_context(epoch: u64) -> TerminalTransitionEvidence {
        TerminalTransitionEvidence::Completion {
            acceptance: valid_completion_acceptance(epoch),
        }
    }

    fn valid_authorized_acceptance(epoch: u64) -> AuthorizedTerminalAcceptance {
        AuthorizedTerminalAcceptance {
            ah_session_id: "session-a".into(),
            accepted_execution_epoch: epoch,
            action: terminal_action(true),
            authorization_acceptance_id: "authorization-acceptance-a".into(),
            accepted_authorization_id: "authorization-a".into(),
            authorization_confirmed: true,
            durable_acceptance_event_id: "event-authorized-terminal-a".into(),
            staleness_decision_id: "authorized-staleness-a".into(),
            no_newer_claim_or_input: true,
            publisher_fencing_decision_id: "authorized-publisher-fence-a".into(),
            all_publishers_fenced_or_absent: true,
        }
    }

    fn checkpoint(operation: &SessionContinuationOperation) -> AhrContinuationCheckpoint {
        AhrContinuationCheckpoint {
            checkpoint_id: "ahr:sha256:checkpoint".into(),
            content_digest: "sha256:content".into(),
            source_session_id: operation.source_session_id.clone(),
            recording_id: "recording-a".into(),
            acknowledged_event_sequence: 42,
            session_moment_id: "moment-42".into(),
            filesystem_content_id: "fs:sha256:snapshot".into(),
            source_profile_generation: 3,
            source_native_identity: Some("thread-a".into()),
            source_executor_id: "executor-a".into(),
            source_execution_epoch: operation.source_execution_epoch,
            launch_capsule_revision: "capsule:3".into(),
            coverage_manifest_digest: "sha256:coverage".into(),
            operation_id: operation.operation_id.clone(),
            initiator: operation.initiator.clone(),
        }
    }

    fn continuation_state_supported(
        kind: ContinuationOperationKind,
        state: ContinuationOperationState,
    ) -> bool {
        match kind {
            ContinuationOperationKind::InProcessModelSwitch => !matches!(
                state,
                ContinuationOperationState::Checkpointing
                    | ContinuationOperationState::SourceFencing
                    | ContinuationOperationState::TargetPreparing
                    | ContinuationOperationState::TargetLaunching
                    | ContinuationOperationState::Verifying
            ),
            ContinuationOperationKind::Fork => state != ContinuationOperationState::SourceFencing,
            ContinuationOperationKind::ProfileTransition
            | ContinuationOperationKind::ExecutorMigration => true,
        }
    }

    fn evidence_for_state(
        operation: &SessionContinuationOperation,
        state: ContinuationOperationState,
    ) -> ContinuationOperationEvidence {
        let mut evidence = ContinuationOperationEvidence::default();
        if operation.kind == ContinuationOperationKind::InProcessModelSwitch {
            evidence.in_process_model_acknowledged = state == ContinuationOperationState::Committed;
            return evidence;
        }
        if matches!(
            state,
            ContinuationOperationState::Checkpointing
                | ContinuationOperationState::SourceFencing
                | ContinuationOperationState::TargetPreparing
                | ContinuationOperationState::TargetLaunching
                | ContinuationOperationState::Verifying
                | ContinuationOperationState::Committed
        ) {
            evidence.resolved_target_executor_id = Some("executor-b".into());
            evidence.target_assignment_intent_id = Some("assignment-b".into());
            evidence.target_resource_intent_ids = vec!["resource-target-b".into()];
            if operation.kind == ContinuationOperationKind::Fork {
                evidence.child_session_id = Some("session-child".into());
                evidence.child_obligation_committed = true;
                evidence.child_branch_intent_id = Some("branch-child".into());
                evidence.child_assignment_intent_id = Some("assignment-b".into());
                evidence.child_resource_intent_ids = vec!["resource-child".into()];
            }
        }
        if matches!(
            state,
            ContinuationOperationState::SourceFencing
                | ContinuationOperationState::TargetPreparing
                | ContinuationOperationState::TargetLaunching
                | ContinuationOperationState::Verifying
                | ContinuationOperationState::Committed
        ) {
            evidence.checkpoint = Some(checkpoint(operation));
        }
        if matches!(
            state,
            ContinuationOperationState::TargetPreparing
                | ContinuationOperationState::TargetLaunching
                | ContinuationOperationState::Verifying
                | ContinuationOperationState::Committed
        ) {
            evidence.source_epoch_fenced = operation.kind != ContinuationOperationKind::Fork;
        }
        if matches!(
            state,
            ContinuationOperationState::Verifying | ContinuationOperationState::Committed
        ) {
            evidence.target_execution_id = Some("execution-b".into());
        }
        if state == ContinuationOperationState::Committed {
            evidence.target_identity_verified = true;
            evidence.target_adopted = true;
            if operation.kind == ContinuationOperationKind::Fork {
                evidence.parent_preservation = Some(ForkParentPreservationEvidence {
                    evidence_id: "parent-preservation-a".into(),
                    before_obligation_digest: "sha256:parent-obligation".into(),
                    after_obligation_digest: "sha256:parent-obligation".into(),
                    before_execution_epoch: operation.source_execution_epoch,
                    after_execution_epoch: operation.source_execution_epoch,
                    before_assignment_digest: "sha256:parent-assignment".into(),
                    after_assignment_digest: "sha256:parent-assignment".into(),
                });
            }
        }
        evidence
    }

    fn operation_at(
        kind: ContinuationOperationKind,
        state: ContinuationOperationState,
    ) -> Option<SessionContinuationOperation> {
        if !continuation_state_supported(kind, state) {
            return None;
        }
        let mut operation = SessionContinuationOperation::new(
            "operation-a",
            "session-a",
            7,
            kind,
            initiator(InitiatorKind::Developer, false),
            target_profile(None),
        )
        .expect("valid requested operation");
        operation.state = state;
        operation.evidence = evidence_for_state(&operation, state);
        operation.validate().ok().map(|()| operation)
    }

    fn merge_evidence(
        previous: &ContinuationOperationEvidence,
        mut required: ContinuationOperationEvidence,
    ) -> ContinuationOperationEvidence {
        required.in_process_model_acknowledged |= previous.in_process_model_acknowledged;
        if required.checkpoint.is_none() {
            required.checkpoint.clone_from(&previous.checkpoint);
        }
        if required.resolved_target_executor_id.is_none() {
            required
                .resolved_target_executor_id
                .clone_from(&previous.resolved_target_executor_id);
        }
        if required.target_assignment_intent_id.is_none() {
            required
                .target_assignment_intent_id
                .clone_from(&previous.target_assignment_intent_id);
        }
        if required.target_resource_intent_ids.is_empty() {
            required
                .target_resource_intent_ids
                .clone_from(&previous.target_resource_intent_ids);
        }
        required.source_epoch_fenced |= previous.source_epoch_fenced;
        if required.target_execution_id.is_none() {
            required.target_execution_id.clone_from(&previous.target_execution_id);
        }
        required.target_identity_verified |= previous.target_identity_verified;
        required.target_adopted |= previous.target_adopted;
        if required.child_session_id.is_none() {
            required.child_session_id.clone_from(&previous.child_session_id);
        }
        required.child_obligation_committed |= previous.child_obligation_committed;
        if required.child_branch_intent_id.is_none() {
            required.child_branch_intent_id.clone_from(&previous.child_branch_intent_id);
        }
        if required.child_assignment_intent_id.is_none() {
            required
                .child_assignment_intent_id
                .clone_from(&previous.child_assignment_intent_id);
        }
        if required.child_resource_intent_ids.is_empty() {
            required
                .child_resource_intent_ids
                .clone_from(&previous.child_resource_intent_ids);
        }
        if required.parent_preservation.is_none() {
            required.parent_preservation.clone_from(&previous.parent_preservation);
        }
        required
    }

    /// Verifies every legal and illegal edge in the four durable state
    /// machines required by Agent Session Supervision §§2, 7, and 8.
    ///
    /// @tag session-supervision
    /// @spec specs/Public/Agent-Session-Supervision.md#2-state-model
    #[test]
    fn test_session_supervision_domain_transition_matrices() {
        logged_test(
            "test_session_supervision_domain_transition_matrices",
            domain_transition_matrices,
        );
    }

    fn domain_transition_matrices() {
        for &from in &DesiredProgress::ALL {
            for &to in &DesiredProgress::ALL {
                let expected = from == to || from != DesiredProgress::Terminal;
                assert_eq!(from.structurally_allows(to), expected, "{from:?} -> {to:?}");
            }
        }

        for &from in &ObservedExecution::ALL {
            for &to in &ObservedExecution::ALL {
                let expected = from == to
                    || match from {
                        ObservedExecution::Absent => matches!(
                            to,
                            ObservedExecution::Salvaging
                                | ObservedExecution::Recovering
                                | ObservedExecution::Blocked
                        ),
                        ObservedExecution::Salvaging => !matches!(to, ObservedExecution::Salvaging),
                        ObservedExecution::Live => matches!(
                            to,
                            ObservedExecution::Fencing
                                | ObservedExecution::Absent
                                | ObservedExecution::Blocked
                        ),
                        ObservedExecution::Fencing => matches!(
                            to,
                            ObservedExecution::Recovering
                                | ObservedExecution::Blocked
                                | ObservedExecution::Absent
                        ),
                        ObservedExecution::Recovering => matches!(
                            to,
                            ObservedExecution::Live
                                | ObservedExecution::Fencing
                                | ObservedExecution::Blocked
                                | ObservedExecution::Absent
                        ),
                        ObservedExecution::Blocked => matches!(
                            to,
                            ObservedExecution::Salvaging
                                | ObservedExecution::Recovering
                                | ObservedExecution::Fencing
                                | ObservedExecution::Absent
                        ),
                    };
                assert_eq!(from.structurally_allows(to), expected, "{from:?} -> {to:?}");
            }
        }

        for &from in &ContinuationOperationState::ALL {
            for &to in &ContinuationOperationState::ALL {
                let expected = from == to
                    || match from {
                        ContinuationOperationState::Requested => matches!(
                            to,
                            ContinuationOperationState::ApprovalRequired
                                | ContinuationOperationState::Preflight
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::ApprovalRequired => matches!(
                            to,
                            ContinuationOperationState::Preflight
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::Preflight => matches!(
                            to,
                            ContinuationOperationState::Checkpointing
                                | ContinuationOperationState::Committed
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::Checkpointing => matches!(
                            to,
                            ContinuationOperationState::SourceFencing
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::SourceFencing => matches!(
                            to,
                            ContinuationOperationState::TargetPreparing
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::TargetPreparing => matches!(
                            to,
                            ContinuationOperationState::TargetLaunching
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::TargetLaunching => matches!(
                            to,
                            ContinuationOperationState::Verifying
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::Verifying => matches!(
                            to,
                            ContinuationOperationState::Committed
                                | ContinuationOperationState::Blocked
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::Blocked => matches!(
                            to,
                            ContinuationOperationState::ApprovalRequired
                                | ContinuationOperationState::Preflight
                                | ContinuationOperationState::Checkpointing
                                | ContinuationOperationState::SourceFencing
                                | ContinuationOperationState::TargetPreparing
                                | ContinuationOperationState::TargetLaunching
                                | ContinuationOperationState::Verifying
                                | ContinuationOperationState::Cancelling
                        ),
                        ContinuationOperationState::Cancelling => matches!(
                            to,
                            ContinuationOperationState::Cancelled
                                | ContinuationOperationState::Blocked
                        ),
                        ContinuationOperationState::Committed
                        | ContinuationOperationState::Cancelled => false,
                    };
                assert_eq!(from.structurally_allows(to), expected, "{from:?} -> {to:?}");
            }
        }

        for &from in &ExecutorAssignmentState::ALL {
            for &to in &ExecutorAssignmentState::ALL {
                let expected = from == to
                    || match from {
                        ExecutorAssignmentState::IntentCommitted => matches!(
                            to,
                            ExecutorAssignmentState::Preparing
                                | ExecutorAssignmentState::Blocked
                                | ExecutorAssignmentState::ReleasePending
                        ),
                        ExecutorAssignmentState::Preparing => matches!(
                            to,
                            ExecutorAssignmentState::Authoritative
                                | ExecutorAssignmentState::Blocked
                                | ExecutorAssignmentState::ReleasePending
                        ),
                        ExecutorAssignmentState::Authoritative => matches!(
                            to,
                            ExecutorAssignmentState::ReleasePending
                                | ExecutorAssignmentState::Blocked
                        ),
                        ExecutorAssignmentState::Blocked => matches!(
                            to,
                            ExecutorAssignmentState::Preparing
                                | ExecutorAssignmentState::Authoritative
                                | ExecutorAssignmentState::ReleasePending
                        ),
                        ExecutorAssignmentState::ReleasePending => matches!(
                            to,
                            ExecutorAssignmentState::Retired | ExecutorAssignmentState::Blocked
                        ),
                        ExecutorAssignmentState::Retired => false,
                    };
                assert_eq!(from.structurally_allows(to), expected, "{from:?} -> {to:?}");
            }
        }

        let log = test_log(
            "test_session_supervision_domain_transition_matrices",
            "status=passed desired=16 observed=36 continuation=144 assignment=36\n",
        );
        assert!(log.is_file());
    }

    /// Exhausts aggregate transition edges against valid and invalid durable
    /// evidence, including boundary deserialization of contradictory records.
    ///
    /// @tag session-supervision
    /// @spec specs/Public/Agent-Session-Supervision.md#7-session-transitions-migrations-and-forks
    #[test]
    fn test_session_supervision_aggregate_transition_evidence_exhaustive() {
        logged_test(
            "test_session_supervision_aggregate_transition_evidence_exhaustive",
            aggregate_transition_evidence_exhaustive,
        );
    }

    fn aggregate_transition_evidence_exhaustive() {
        #[derive(Clone, Copy)]
        enum TerminalCase {
            None,
            ValidCompletion,
            CapabilityRejected,
            WrongSession,
            WrongEpoch,
            WritesNotDurable,
            Superseded,
            PublishersNotFenced,
            ValidAction,
            UnauthorizedAction,
            UnfencedAction,
        }

        fn terminal_context(case: TerminalCase) -> Option<TerminalTransitionEvidence> {
            match case {
                TerminalCase::None => None,
                TerminalCase::ValidCompletion => Some(valid_completion_context(7)),
                TerminalCase::CapabilityRejected => {
                    Some(valid_completion_context(7)).map(|mut evidence| {
                        let TerminalTransitionEvidence::Completion { acceptance } = &mut evidence
                        else {
                            unreachable!()
                        };
                        acceptance.capability_accepts_proof = false;
                        evidence
                    })
                }
                TerminalCase::WrongSession => {
                    Some(valid_completion_context(7)).map(|mut evidence| {
                        let TerminalTransitionEvidence::Completion { acceptance } = &mut evidence
                        else {
                            unreachable!()
                        };
                        acceptance.ah_session_id = "session-other".into();
                        evidence
                    })
                }
                TerminalCase::WrongEpoch => Some(valid_completion_context(8)),
                TerminalCase::WritesNotDurable => {
                    Some(valid_completion_context(7)).map(|mut evidence| {
                        let TerminalTransitionEvidence::Completion { acceptance } = &mut evidence
                        else {
                            unreachable!()
                        };
                        acceptance.result_and_history_writes_durable = false;
                        evidence
                    })
                }
                TerminalCase::Superseded => {
                    Some(valid_completion_context(7)).map(|mut evidence| {
                        let TerminalTransitionEvidence::Completion { acceptance } = &mut evidence
                        else {
                            unreachable!()
                        };
                        acceptance.no_newer_claim_or_input = false;
                        evidence
                    })
                }
                TerminalCase::PublishersNotFenced => {
                    Some(valid_completion_context(7)).map(|mut evidence| {
                        let TerminalTransitionEvidence::Completion { acceptance } = &mut evidence
                        else {
                            unreachable!()
                        };
                        acceptance.all_publishers_fenced_or_absent = false;
                        evidence
                    })
                }
                TerminalCase::ValidAction => Some(TerminalTransitionEvidence::AuthorizedAction {
                    acceptance: valid_authorized_acceptance(7),
                }),
                TerminalCase::UnauthorizedAction => {
                    let mut acceptance = valid_authorized_acceptance(7);
                    acceptance.authorization_confirmed = false;
                    Some(TerminalTransitionEvidence::AuthorizedAction { acceptance })
                }
                TerminalCase::UnfencedAction => {
                    let mut acceptance = valid_authorized_acceptance(7);
                    acceptance.action.source_execution_fenced = false;
                    Some(TerminalTransitionEvidence::AuthorizedAction { acceptance })
                }
            }
        }

        fn obligation_at(desired: DesiredProgress) -> SessionObligationState {
            let mut obligation = SessionObligationState::new(
                "session-a",
                7,
                if desired == DesiredProgress::Terminal {
                    DesiredProgress::Progressing
                } else {
                    desired
                },
                ObservedExecution::Live,
            )
            .expect("valid open obligation");
            if desired == DesiredProgress::Terminal {
                obligation
                    .transition_desired_progress(
                        DesiredProgress::Terminal,
                        Some(valid_completion_context(7)),
                    )
                    .expect("valid terminal fixture");
            }
            obligation
        }

        let terminal_cases = [
            TerminalCase::None,
            TerminalCase::ValidCompletion,
            TerminalCase::CapabilityRejected,
            TerminalCase::WrongSession,
            TerminalCase::WrongEpoch,
            TerminalCase::WritesNotDurable,
            TerminalCase::Superseded,
            TerminalCase::PublishersNotFenced,
            TerminalCase::ValidAction,
            TerminalCase::UnauthorizedAction,
            TerminalCase::UnfencedAction,
        ];
        let mut desired_cases = 0;
        for from in DesiredProgress::ALL {
            for to in DesiredProgress::ALL {
                for case in terminal_cases {
                    desired_cases += 1;
                    let mut obligation = obligation_at(from);
                    let succeeds =
                        obligation.transition_desired_progress(to, terminal_context(case)).is_ok();
                    let context_valid = matches!(
                        case,
                        TerminalCase::ValidCompletion | TerminalCase::ValidAction
                    );
                    let expected = from.structurally_allows(to)
                        && if to != DesiredProgress::Terminal || from == DesiredProgress::Terminal {
                            matches!(case, TerminalCase::None)
                        } else {
                            context_valid
                        };
                    assert_eq!(
                        succeeds, expected,
                        "desired aggregate {from:?} -> {to:?}, case={}",
                        case as u8
                    );
                    if succeeds {
                        obligation.validate().expect("post-transition obligation");
                    }
                }
            }
        }

        let mut observed_cases = 0;
        for from in ObservedExecution::ALL {
            for to in ObservedExecution::ALL {
                observed_cases += 1;
                let mut obligation =
                    SessionObligationState::new("session-a", 7, DesiredProgress::Progressing, from)
                        .expect("valid observed fixture");
                assert_eq!(
                    obligation.transition_observed_execution(to).is_ok(),
                    from.structurally_allows(to),
                    "observed aggregate {from:?} -> {to:?}"
                );
            }
        }

        let mut continuation_cases = 0;
        for kind in ContinuationOperationKind::ALL {
            for from in ContinuationOperationState::ALL {
                let Some(source) = operation_at(kind, from) else {
                    continue;
                };
                for to in ContinuationOperationState::ALL {
                    continuation_cases += 1;
                    let required = evidence_for_state(&source, to);
                    let evidence = merge_evidence(source.evidence(), required);
                    let mut operation = source.clone();
                    let succeeds = operation.transition_to(to, evidence).is_ok();
                    let expected = source.operation_allows_transition(to)
                        && continuation_state_supported(kind, to)
                        && !(from == ContinuationOperationState::Preflight
                            && to == ContinuationOperationState::Committed
                            && kind != ContinuationOperationKind::InProcessModelSwitch);
                    assert_eq!(
                        succeeds, expected,
                        "continuation aggregate {kind:?} {from:?} -> {to:?}"
                    );
                    if succeeds {
                        operation.validate().expect("post-transition operation");
                    }
                }
            }
        }

        let mut in_process = operation_at(
            ContinuationOperationKind::InProcessModelSwitch,
            ContinuationOperationState::Preflight,
        )
        .expect("in-process preflight");
        assert_eq!(
            in_process
                .transition_to(
                    ContinuationOperationState::Committed,
                    ContinuationOperationEvidence::default(),
                )
                .unwrap_err(),
            SupervisionStateError::InProcessAcknowledgementRequired
        );
        let mut invalid_replacement = ContinuationOperationEvidence {
            in_process_model_acknowledged: true,
            target_assignment_intent_id: Some("assignment-b".into()),
            ..ContinuationOperationEvidence::default()
        };
        assert_eq!(
            in_process
                .transition_to(
                    ContinuationOperationState::Committed,
                    invalid_replacement.clone(),
                )
                .unwrap_err(),
            SupervisionStateError::InProcessReplacementEvidenceForbidden
        );
        invalid_replacement.target_assignment_intent_id = None;
        in_process
            .transition_to(ContinuationOperationState::Committed, invalid_replacement)
            .expect("acknowledged in-process commit");

        for kind in [
            ContinuationOperationKind::ProfileTransition,
            ContinuationOperationKind::Fork,
            ContinuationOperationKind::ExecutorMigration,
        ] {
            let mut direct = operation_at(kind, ContinuationOperationState::Preflight)
                .expect("replacement preflight");
            let committed = evidence_for_state(&direct, ContinuationOperationState::Committed);
            assert_eq!(
                direct
                    .transition_to(ContinuationOperationState::Committed, committed)
                    .unwrap_err(),
                SupervisionStateError::OperationStateNotApplicable
            );

            let committed = operation_at(kind, ContinuationOperationState::Committed)
                .expect("valid committed replacement");
            let mut invalid = committed.clone();
            invalid.evidence.target_assignment_intent_id = None;
            assert_eq!(
                invalid.validate().unwrap_err(),
                SupervisionStateError::TargetAssignmentIntentRequired
            );
            let mut invalid = committed.clone();
            invalid.evidence.target_resource_intent_ids.clear();
            assert_eq!(
                invalid.validate().unwrap_err(),
                SupervisionStateError::TargetResourceIntentRequired
            );
            let mut invalid = committed.clone();
            invalid.evidence.checkpoint = None;
            assert_eq!(
                invalid.validate().unwrap_err(),
                SupervisionStateError::CheckpointRequired
            );
            let mut invalid = committed.clone();
            invalid.evidence.source_epoch_fenced = kind == ContinuationOperationKind::Fork;
            assert_eq!(
                invalid.validate().unwrap_err(),
                if kind == ContinuationOperationKind::Fork {
                    SupervisionStateError::ForkParentFenceForbidden
                } else {
                    SupervisionStateError::SourceEpochFenceRequired
                }
            );
            let mut invalid = committed.clone();
            invalid.evidence.target_identity_verified = false;
            invalid.evidence.target_adopted = false;
            assert_eq!(
                invalid.validate().unwrap_err(),
                SupervisionStateError::TargetVerificationRequired
            );
            let mut invalid = committed.clone();
            invalid.evidence.target_adopted = false;
            assert_eq!(
                invalid.validate().unwrap_err(),
                SupervisionStateError::TargetAdoptionRequired
            );

            let encoded = serde_json::to_vec(&invalid).expect("serialize invalid operation");
            assert!(serde_json::from_slice::<SessionContinuationOperation>(&encoded).is_err());
        }

        let fork = operation_at(
            ContinuationOperationKind::Fork,
            ContinuationOperationState::Committed,
        )
        .expect("valid committed fork");
        assert!(!fork.evidence.source_epoch_fenced);
        let preservation = fork
            .evidence
            .parent_preservation
            .as_ref()
            .expect("committed fork preserves parent");
        assert_eq!(
            preservation.before_obligation_digest,
            preservation.after_obligation_digest
        );
        assert_eq!(
            preservation.before_execution_epoch,
            preservation.after_execution_epoch
        );
        assert_eq!(
            preservation.before_assignment_digest,
            preservation.after_assignment_digest
        );
        assert_eq!(
            fork.evidence.child_assignment_intent_id,
            fork.evidence.target_assignment_intent_id
        );
        let mut invalid = fork.clone();
        invalid.evidence.child_obligation_committed = false;
        assert_eq!(
            invalid.validate().unwrap_err(),
            SupervisionStateError::ForkChildObligationRequired
        );
        let mut invalid = fork.clone();
        invalid.evidence.child_session_id = None;
        assert_eq!(
            invalid.validate().unwrap_err(),
            SupervisionStateError::ForkChildSessionRequired
        );
        let mut invalid = fork.clone();
        invalid.evidence.child_branch_intent_id = None;
        assert_eq!(
            invalid.validate().unwrap_err(),
            SupervisionStateError::ForkChildBranchIntentRequired
        );
        let mut invalid = fork.clone();
        invalid.evidence.child_assignment_intent_id = None;
        assert_eq!(
            invalid.validate().unwrap_err(),
            SupervisionStateError::ForkChildAssignmentIntentRequired
        );
        let mut invalid = fork.clone();
        invalid.evidence.child_assignment_intent_id = Some("assignment-other".into());
        assert_eq!(
            invalid.validate().unwrap_err(),
            SupervisionStateError::ForkChildAssignmentIntentMismatch
        );
        let mut invalid = fork.clone();
        invalid.evidence.child_resource_intent_ids.clear();
        assert_eq!(
            invalid.validate().unwrap_err(),
            SupervisionStateError::ForkChildResourceIntentRequired
        );
        let mut invalid = fork.clone();
        invalid.evidence.parent_preservation = None;
        assert_eq!(
            invalid.validate().unwrap_err(),
            SupervisionStateError::ForkParentPreservationRequired
        );
        for mutate in ["obligation", "epoch", "assignment"] {
            let mut invalid = fork.clone();
            let preservation = invalid
                .evidence
                .parent_preservation
                .as_mut()
                .expect("parent preservation fixture");
            match mutate {
                "obligation" => preservation.after_obligation_digest.push_str("-changed"),
                "epoch" => preservation.after_execution_epoch += 1,
                "assignment" => preservation.after_assignment_digest.push_str("-changed"),
                _ => unreachable!(),
            }
            assert_eq!(
                invalid.validate().unwrap_err(),
                SupervisionStateError::ForkParentMutated
            );
            let encoded = serde_json::to_vec(&invalid).expect("serialize mutated fork");
            assert!(serde_json::from_slice::<SessionContinuationOperation>(&encoded).is_err());
        }

        let mut assignment_cases = 0;
        for from in ExecutorAssignmentState::ALL {
            for absent in [false, true] {
                let source = ExecutorSessionAssignment {
                    assignment_id: "assignment-a".into(),
                    session_id: "session-a".into(),
                    executor_id: "executor-a".into(),
                    profile_generation: 1,
                    execution_epoch: 7,
                    state: from,
                    resource_intent_ids: vec!["resource-a".into()],
                    resources_confirmed_absent: absent,
                };
                if source.validate().is_err() {
                    continue;
                }
                for to in ExecutorAssignmentState::ALL {
                    assignment_cases += 1;
                    let mut assignment = source.clone();
                    let succeeds = assignment.transition_to(to).is_ok();
                    let target_valid = !absent
                        || matches!(
                            to,
                            ExecutorAssignmentState::ReleasePending
                                | ExecutorAssignmentState::Retired
                        );
                    let retirement_valid = to != ExecutorAssignmentState::Retired || absent;
                    assert_eq!(
                        succeeds,
                        from.structurally_allows(to) && target_valid && retirement_valid,
                        "assignment aggregate {from:?}/{absent} -> {to:?}"
                    );
                }
            }
        }
        let mut assignment = ExecutorSessionAssignment::new(
            "assignment-a",
            "session-a",
            "executor-a",
            1,
            7,
            vec!["resource-a".into()],
        )
        .expect("assignment intent");
        assignment
            .transition_to(ExecutorAssignmentState::ReleasePending)
            .expect("release pending");
        assert_eq!(
            assignment.transition_to(ExecutorAssignmentState::Retired).unwrap_err(),
            SupervisionStateError::AssignmentResourcesNotConfirmedAbsent
        );
        assignment.confirm_resources_absent().expect("absence confirmation");
        assignment
            .transition_to(ExecutorAssignmentState::Retired)
            .expect("retire after absence");

        let invalid_obligation = SessionObligationState {
            session_id: "session-a".into(),
            current_execution_epoch: 7,
            desired_progress: DesiredProgress::Terminal,
            observed_execution: ObservedExecution::Absent,
            terminal_evidence: None,
        };
        assert!(
            serde_json::from_slice::<SessionObligationState>(
                &serde_json::to_vec(&invalid_obligation).expect("serialize invalid obligation")
            )
            .is_err()
        );
        let invalid_assignment = ExecutorSessionAssignment {
            assignment_id: "assignment-a".into(),
            session_id: "session-a".into(),
            executor_id: "executor-a".into(),
            profile_generation: 1,
            execution_epoch: 7,
            state: ExecutorAssignmentState::Retired,
            resource_intent_ids: vec!["resource-a".into()],
            resources_confirmed_absent: false,
        };
        assert!(
            serde_json::from_slice::<ExecutorSessionAssignment>(
                &serde_json::to_vec(&invalid_assignment).expect("serialize invalid assignment")
            )
            .is_err()
        );

        let log = test_log(
            "test_session_supervision_aggregate_transition_evidence_exhaustive",
            &format!(
                "status=passed desired_contexts={desired_cases} observed_edges={observed_cases} continuation_edges={continuation_cases} assignment_edges={assignment_cases}\n"
            ),
        );
        assert!(log.is_file());
    }

    /// Persists every §8 terminal decision fact and rejects records whose JSON
    /// was made stale, cross-session, non-durable, unauthorized, or unfenced.
    ///
    /// @tag session-supervision
    /// @spec specs/Public/Agent-Session-Supervision.md#8-completion-proof
    #[test]
    fn test_session_supervision_terminal_acceptance_roundtrip_and_tamper_rejection() {
        logged_test(
            "test_session_supervision_terminal_acceptance_roundtrip_and_tamper_rejection",
            terminal_acceptance_roundtrip_and_tamper_rejection,
        );
    }

    fn terminal_acceptance_roundtrip_and_tamper_rejection() {
        fn terminal_obligation(evidence: TerminalTransitionEvidence) -> SessionObligationState {
            let mut obligation = SessionObligationState::new(
                "session-a",
                7,
                DesiredProgress::Progressing,
                ObservedExecution::Live,
            )
            .expect("open obligation");
            obligation
                .transition_desired_progress(DesiredProgress::Terminal, Some(evidence))
                .expect("valid terminal acceptance");
            obligation
        }

        fn assert_tamper_rejected(
            baseline: &SessionObligationState,
            pointer: &str,
            replacement: serde_json::Value,
        ) {
            let mut value = serde_json::to_value(baseline).expect("serialize terminal aggregate");
            *value
                .pointer_mut(pointer)
                .unwrap_or_else(|| panic!("missing fixture pointer {pointer}")) = replacement;
            assert!(
                serde_json::from_value::<SessionObligationState>(value).is_err(),
                "tampered terminal record unexpectedly accepted at {pointer}"
            );
        }

        let completion = terminal_obligation(valid_completion_context(7));
        assert_json_round_trip(&completion);
        let TerminalEvidence::Completion { acceptance } =
            completion.terminal_evidence().expect("completion evidence")
        else {
            panic!("wrong terminal evidence variant")
        };
        assert_eq!(acceptance.ah_session_id, "session-a");
        assert_eq!(acceptance.accepted_execution_epoch, 7);
        assert_eq!(acceptance.capability_revision, "capability-r1");
        assert_eq!(acceptance.accepted_capability_revision, "capability-r1");
        assert_eq!(acceptance.accepted_proof_id, "proof-a");
        assert_eq!(&acceptance.proof, &completion_proof(7));

        for (pointer, replacement) in [
            (
                "/terminalEvidence/acceptance/ahSessionId",
                serde_json::json!("session-other"),
            ),
            (
                "/terminalEvidence/acceptance/acceptedExecutionEpoch",
                serde_json::json!(8),
            ),
            (
                "/terminalEvidence/acceptance/proof/execution_epoch",
                serde_json::json!(8),
            ),
            (
                "/terminalEvidence/acceptance/capabilityAcceptsProof",
                serde_json::json!(false),
            ),
            (
                "/terminalEvidence/acceptance/capabilityAcceptanceId",
                serde_json::json!(""),
            ),
            (
                "/terminalEvidence/acceptance/acceptedCapabilityRevision",
                serde_json::json!("capability-r0"),
            ),
            (
                "/terminalEvidence/acceptance/acceptedProofId",
                serde_json::json!("proof-other"),
            ),
            (
                "/terminalEvidence/acceptance/durableAcceptanceEventId",
                serde_json::json!(""),
            ),
            (
                "/terminalEvidence/acceptance/resultHistoryDurabilityEvidenceId",
                serde_json::json!(""),
            ),
            (
                "/terminalEvidence/acceptance/resultAndHistoryWritesDurable",
                serde_json::json!(false),
            ),
            (
                "/terminalEvidence/acceptance/stalenessDecisionId",
                serde_json::json!(""),
            ),
            (
                "/terminalEvidence/acceptance/noNewerClaimOrInput",
                serde_json::json!(false),
            ),
            (
                "/terminalEvidence/acceptance/publisherFencingDecisionId",
                serde_json::json!(""),
            ),
            (
                "/terminalEvidence/acceptance/allPublishersFencedOrAbsent",
                serde_json::json!(false),
            ),
        ] {
            assert_tamper_rejected(&completion, pointer, replacement);
        }
        let mut missing_durability =
            serde_json::to_value(&completion).expect("serialize completion aggregate");
        missing_durability
            .pointer_mut("/terminalEvidence/acceptance")
            .expect("completion acceptance object")
            .as_object_mut()
            .expect("completion acceptance map")
            .remove("resultHistoryDurabilityEvidenceId");
        assert!(serde_json::from_value::<SessionObligationState>(missing_durability).is_err());

        let authorized = terminal_obligation(TerminalTransitionEvidence::AuthorizedAction {
            acceptance: valid_authorized_acceptance(7),
        });
        assert_json_round_trip(&authorized);
        for (pointer, replacement) in [
            (
                "/terminalEvidence/acceptance/ahSessionId",
                serde_json::json!("session-other"),
            ),
            (
                "/terminalEvidence/acceptance/acceptedExecutionEpoch",
                serde_json::json!(8),
            ),
            (
                "/terminalEvidence/acceptance/authorizationConfirmed",
                serde_json::json!(false),
            ),
            (
                "/terminalEvidence/acceptance/acceptedAuthorizationId",
                serde_json::json!("authorization-other"),
            ),
            (
                "/terminalEvidence/acceptance/durableAcceptanceEventId",
                serde_json::json!(""),
            ),
            (
                "/terminalEvidence/acceptance/noNewerClaimOrInput",
                serde_json::json!(false),
            ),
            (
                "/terminalEvidence/acceptance/publisherFencingDecisionId",
                serde_json::json!(""),
            ),
            (
                "/terminalEvidence/acceptance/allPublishersFencedOrAbsent",
                serde_json::json!(false),
            ),
            (
                "/terminalEvidence/acceptance/action/sourceExecutionFenced",
                serde_json::json!(false),
            ),
        ] {
            assert_tamper_rejected(&authorized, pointer, replacement);
        }

        let log = test_log(
            "test_session_supervision_terminal_acceptance_roundtrip_and_tamper_rejection",
            "status=passed completion_tampers=15 authorization_tampers=9\n",
        );
        assert!(log.is_file());
    }

    /// Guards exhaustive serialization coverage for every enum variant and
    /// every meaningful payload shape in the public supervision vocabulary.
    ///
    /// @tag session-supervision
    /// @spec specs/Public/Agent-Session-Supervision.md#2-state-model
    #[test]
    fn test_session_supervision_domain_serde_roundtrip_exhaustive() {
        logged_test(
            "test_session_supervision_domain_serde_roundtrip_exhaustive",
            domain_serde_roundtrip_exhaustive,
        );
    }

    fn domain_serde_roundtrip_exhaustive() {
        for value in DesiredProgress::ALL {
            assert_json_round_trip(&value);
        }
        for value in ObservedExecution::ALL {
            assert_json_round_trip(&value);
        }
        for value in RecoveryCause::ALL {
            assert_json_round_trip(&value);
        }
        for value in WakeBehavior::ALL {
            assert_json_round_trip(&value);
        }
        for value in TerminalActionKind::ALL {
            assert_json_round_trip(&value);
        }
        for value in BlockedRecoveryKind::ALL {
            assert_json_round_trip(&value);
        }
        for value in InitiatorKind::ALL {
            assert_json_round_trip(&value);
        }
        for value in ContinuationOperationKind::ALL {
            assert_json_round_trip(&value);
        }
        for value in ContinuationOperationState::ALL {
            assert_json_round_trip(&value);
        }
        for value in AhrImportMode::ALL {
            assert_json_round_trip(&value);
        }
        for value in ExecutorAssignmentState::ALL {
            assert_json_round_trip(&value);
        }

        let proofs = [
            CompletionProof::ProtocolTerminal {
                proof_id: "proof-protocol".into(),
                session_identity: "session-native".into(),
                execution_epoch: 7,
            },
            CompletionProof::ProviderTerminalJob {
                proof_id: "proof-provider".into(),
                job_identity: "job-native".into(),
                execution_epoch: 7,
            },
            CompletionProof::NativeFinalResult {
                proof_id: "proof-native".into(),
                native_identity: "thread-native".into(),
                execution_epoch: 7,
            },
        ];
        for value in &proofs {
            assert_json_round_trip(value);
            let mut acceptance = valid_completion_acceptance(value.execution_epoch());
            acceptance.proof = value.clone();
            acceptance.accepted_proof_id = value.proof_id().to_owned();
            let mut obligation = SessionObligationState::new(
                "session-a",
                value.execution_epoch(),
                DesiredProgress::Progressing,
                ObservedExecution::Live,
            )
            .expect("completion proof obligation");
            obligation
                .transition_desired_progress(
                    DesiredProgress::Terminal,
                    Some(TerminalTransitionEvidence::Completion { acceptance }),
                )
                .expect("accepted completion proof variant");
            assert_json_round_trip(&obligation);
        }

        let selectors = [
            ExecutorSelector::Current,
            ExecutorSelector::Specific("executor-b".into()),
            ExecutorSelector::Schedule,
        ];
        for value in &selectors {
            assert_json_round_trip(value);
        }

        for kind in InitiatorKind::ALL {
            for with_session in [false, true] {
                let actor = initiator(kind, with_session);
                assert_json_round_trip(&actor);
            }
            let actor = initiator(kind, true);
            for action_kind in TerminalActionKind::ALL {
                for source_execution_fenced in [false, true] {
                    assert_json_round_trip(&TerminalAction {
                        kind: action_kind,
                        action_id: "action-a".into(),
                        authorization_id: "authorization-a".into(),
                        initiator: actor.clone(),
                        source_execution_fenced,
                    });
                }
                let mut acceptance = valid_authorized_acceptance(7);
                acceptance.action.kind = action_kind;
                acceptance.action.initiator = actor.clone();
                let mut obligation = SessionObligationState::new(
                    "session-a",
                    7,
                    DesiredProgress::Progressing,
                    ObservedExecution::Live,
                )
                .expect("authorized terminal obligation");
                obligation
                    .transition_desired_progress(
                        DesiredProgress::Terminal,
                        Some(TerminalTransitionEvidence::AuthorizedAction { acceptance }),
                    )
                    .expect("authorized terminal variant");
                assert_json_round_trip(&obligation);
            }
            for source_native_identity in [None, Some("thread-a".to_string())] {
                assert_json_round_trip(&AhrContinuationCheckpoint {
                    checkpoint_id: "ahr:sha256:checkpoint".into(),
                    content_digest: "sha256:content".into(),
                    source_session_id: "session-a".into(),
                    recording_id: "recording-a".into(),
                    acknowledged_event_sequence: 42,
                    session_moment_id: "moment-42".into(),
                    filesystem_content_id: "fs:sha256:snapshot".into(),
                    source_profile_generation: 3,
                    source_native_identity,
                    source_executor_id: "executor-a".into(),
                    source_execution_epoch: 7,
                    launch_capsule_revision: "capsule:3".into(),
                    coverage_manifest_digest: "sha256:coverage".into(),
                    operation_id: "operation-a".into(),
                    initiator: actor.clone(),
                });
            }
        }

        let committed_fork = operation_at(
            ContinuationOperationKind::Fork,
            ContinuationOperationState::Committed,
        )
        .expect("committed fork serialization fixture");
        assert_json_round_trip(&committed_fork);

        for kind in BlockedRecoveryKind::ALL {
            for retryable in [false, true] {
                for automatic_attempts_exhausted in [false, true] {
                    assert_json_round_trip(&BlockedRecovery {
                        kind,
                        public_reason: "fixture blocker".into(),
                        retryable,
                        automatic_attempts_exhausted,
                    });
                }
            }
        }

        for &software in AgentSoftware::all() {
            for selector in &selectors {
                for import_mode in AhrImportMode::ALL {
                    for provider_account_reference in [None, Some("fixture-account".into())] {
                        assert_json_round_trip(&TargetExecutionProfile {
                            agent_software: software,
                            version_constraint: "=fixture".into(),
                            integration: "fixture".into(),
                            recovery_capability_revision: "fixture-r1".into(),
                            model: "fixture-model".into(),
                            provider_account_reference,
                            sandbox_policy_digest: "sha256:sandbox".into(),
                            approval_policy_digest: "sha256:approval".into(),
                            tool_policy_digest: "sha256:tool".into(),
                            network_policy_digest: "sha256:network".into(),
                            filesystem_policy_digest: "sha256:filesystem".into(),
                            secret_policy_digest: "sha256:secret".into(),
                            resource_policy_digest: "sha256:resource".into(),
                            activation_payloads: vec![ActivationPayloadIdentity {
                                component: "agent".into(),
                                version: "fixture-v2".into(),
                                root: "/activation/fixture-v2".into(),
                                source: ActivationPayloadSource::ActivationStoreVersion,
                            }],
                            executor: selector.clone(),
                            import_mode,
                            context_policy: "complete-ahr-prefix".into(),
                        });
                    }
                }
            }
        }

        for state in ExecutorAssignmentState::ALL {
            for resources_confirmed_absent in [false, true] {
                let assignment = ExecutorSessionAssignment {
                    assignment_id: "assignment-b".into(),
                    session_id: "session-a".into(),
                    executor_id: "executor-b".into(),
                    profile_generation: 4,
                    execution_epoch: 8,
                    state,
                    resource_intent_ids: vec!["resource-b".into()],
                    resources_confirmed_absent,
                };
                if assignment.validate().is_ok() {
                    assert_json_round_trip(&assignment);
                } else {
                    let encoded =
                        serde_json::to_vec(&assignment).expect("serialize invalid fixture");
                    assert!(serde_json::from_slice::<ExecutorSessionAssignment>(&encoded).is_err());
                }
            }
        }

        let log = test_log(
            "test_session_supervision_domain_serde_roundtrip_exhaustive",
            "status=passed variant_families=11 completion_proofs=3 selectors=3\n",
        );
        assert!(log.is_file());
    }
}
