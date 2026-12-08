// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recovery-classification and continuation-input contract of Agent
//! Session Supervision §5, as a pure state machine (milestone M3,
//! deliverables 4 and 5).
//!
//! [`decide_recovery`] reads only its arguments: the durable obligation
//! ([`ObligationSnapshot`]), the classified [`RecoveryEvidence`] of P1, the
//! observations a supervisor injects ([`SupervisionObservations`]: the time,
//! the backoff and salvage deadlines, the boot identity, the execution's
//! liveness, the provider's state of a remote identity, the committed
//! maintenance records, and whether authorized input was accepted after the
//! evidence), the selected [`RecoveryCapability`] and the summary of the
//! restart capture. It reads no clock, inspects no process and writes nothing.
//! It returns exactly one §5 action ([`RecoveryAction`]) and the continuation
//! input ([`ContinuationInput`]) that goes with it.
//!
//! The rules it applies, in order:
//!
//! 1. A terminal obligation is left alone.
//! 2. Only a completion proof the selected revision accepts, or an authorized
//!    terminal action, commits terminal state (SS-2, §8), and only when it is
//!    bound to the current execution epoch and no authorized input was
//!    accepted after it. Nothing else closes the obligation: every other
//!    outcome keeps the desired state open (SS-2, SS-3, SS-6). The races of
//!    a continuation operation are decided here too (§5 "Transition and fork
//!    evidence", §7.8): a source generation an admitted in-place operation
//!    fenced is the operation's, so nothing is recovered for it and the
//!    operation launches its target or rolls back; a stale continuation
//!    proof is refused and closes nothing. Neither sends any input.
//! 3. Awaiting-input and suspended sessions stay dormant and receive no
//!    automatic continuation prompt (§4 step 1). Evidence that is a wait for
//!    the operator keeps the session dormant awaiting input: a turn end
//!    (SS-11) and an exit with status 0 without a completion proof (SS-15,
//!    operator decision 2026-11-23), which is neither completed nor
//!    restarted; the manager or the operator resumes or closes it.
//! 4. A live recovery claim held by another supervisor is respected: this
//!    supervisor preserves and reconciles (§4 step 5).
//! 5. A surviving execution is adopted only when it is the current epoch's and
//!    is not observed gone (§4 step 3); a provider-proven active remote job is
//!    reconnected only by its recorded identity (SS-9).
//! 6. Everything else is classified (a boot change makes a lost local
//!    execution a system restart, never an OOM; a maintenance stop counts only
//!    with a committed intent or checkpoint event) and then
//!    - a remote or attach-only strategy acts only on the provider's state of
//!      its recorded identity (SS-9, through `decide_remote_recovery`);
//!    - an ambiguous liveness or request outcome, or an execution observed
//!      alive against the evidence, is preserved and reconciled; nothing
//!      replaces it before exclusivity is confirmed;
//!    - a local loss is fenced, restored and resumed with its cause, not
//!      before its backoff or (for a vanished process) its salvage window ends;
//!    - but no generation resumes while an earlier generation's instruction
//!      was reconciled as ambiguous: the recovery is blocked
//!      ([`BlockReason::AmbiguousInstructionDelivery`], SS-12, operator
//!      decision 2026-11-23) until someone resolves the ambiguity.
//!
//! The continuation input of a restore-and-resume follows the capability's
//! [`WakeBehavior`] and the restart capture (§5, SS-10): a `ResumeWithPrompt`
//! capability needs the cause's instruction; `NativeAutoContinue` and
//! `AttachOnly` need none; `ResumeAwaitingInput` waits for authorized input;
//! and a non-empty restart capture makes the generation's one instruction be
//! sent whatever the wake behavior, carrying the capture's summary. Two rules
//! of SS-10 (operator decisions of 2026-12-05) complete it:
//!
//! - **Delivery while awaiting input.** An instruction the capture forces
//!   under `ResumeAwaitingInput` is delivered just before the next authorized
//!   input ([`InstructionDeliveryPoint::BeforeNextAuthorizedInput`]), never at
//!   once: it never starts a turn by itself. Every other instruction is
//!   delivered with the resume ([`InstructionDeliveryPoint::WithResume`]).
//! - **No prompt transport.** A required instruction the capability declares
//!   no prompt transport for is dropped and the session is resumed without
//!   it. The decision carries the drop
//!   ([`RecoveryDecision::dropped_instruction`]: the instruction that would
//!   have been selected and the reason), which the caller records as
//!   evidence of the session before it resumes (§5 "Persistence"). This
//!   replaced the provisional block of M3 P2.
//!
//! Adopting or reconnecting a surviving execution is no restart,
//! and never selects an instruction: a process change alone never causes
//! prompt injection.
//!
//! Persisting and delivering the instruction at most once, reconciling an
//! ambiguous delivery (SS-12), and the completion/recovery race (SS-14) are
//! enforced at the durable boundary by `ah-local-db`'s
//! `SessionObligationStore`; this module only decides.

use ah_domain_types::session_supervision::{
    AmbiguityKind, BlockedRecovery, BlockedRecoveryKind, CompletionProof, DesiredProgress,
    DroppedRecoveryInstruction, InstructionDropReason, RecoveryCause, RecoveryEvidence,
    RecoveryEvidenceClass, RecoveryEvidenceRecord, RecoveryInstruction,
    RecoveryInstructionIdentity, RestartCaptureSummary, StaleContinuationTarget,
    TerminalActionKind, TerminalObservation, WakeBehavior,
};
use ah_recovery_capability::{
    CompletionVerdict, PromptTransport, RecordedRemoteIdentity, RecoveryCapability, Refusal,
    RemoteAction, RemoteStateReport, decide_remote_recovery, is_remote_strategy,
};
use serde::Serialize;

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// The durable obligation state the decision reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObligationSnapshot {
    pub session_id: String,
    pub desired: DesiredProgress,
    pub current_execution_epoch: u64,
    /// The recovery generation reserved for this attempt. The recovery
    /// instruction of the attempt is identified by it (one per generation).
    pub recovery_generation: u64,
    /// A recovery claim that is open on the obligation, if any.
    pub open_claim: Option<OpenRecoveryClaim>,
    /// The remote thread, session or job the launch recorded, for a remote
    /// or attach-only strategy (SS-9).
    pub recorded_remote_identity: Option<RecordedRemoteIdentity>,
}

/// An open recovery claim (§4 step 5: the supervision lease and the epoch it
/// advanced to).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OpenRecoveryClaim {
    pub claim_epoch: u64,
    pub lease_expires_at_ms: u64,
    /// Whether the supervisor deciding holds the claim.
    pub held_by_this_supervisor: bool,
}

/// What process or substrate inspection observed of the execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLiveness {
    /// The recorded execution was observed running, with its identity
    /// validated.
    Alive,
    /// The recorded execution was observed gone.
    Gone,
    /// Nothing about the execution itself was observed.
    Unknown,
}

impl ExecutionLiveness {
    pub const ALL: [Self; 3] = [Self::Alive, Self::Gone, Self::Unknown];
}

/// The host boot identity the execution was recorded under, and the current
/// one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BootObservation {
    pub recorded_boot_id: String,
    pub current_boot_id: String,
}

impl BootObservation {
    /// Whether the host booted since the execution was recorded. An empty id
    /// proves nothing.
    pub fn changed(&self) -> bool {
        !self.recorded_boot_id.trim().is_empty()
            && !self.current_boot_id.trim().is_empty()
            && self.recorded_boot_id != self.current_boot_id
    }
}

/// The observations a supervisor injects. Time is a value here, never a
/// clock read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SupervisionObservations {
    pub now_ms: u64,
    /// The backoff policy's earliest next attempt (§10), if one is pending.
    pub backoff_not_before_ms: Option<u64>,
    /// The end of the bounded salvage window (§4 step 3). A process that
    /// vanished without stronger evidence is recovered only after it.
    pub salvage_ends_at_ms: u64,
    pub boot: Option<BootObservation>,
    pub liveness: ExecutionLiveness,
    /// The provider's state of the recorded remote identity, when queried.
    pub remote_state: Option<RemoteStateReport>,
    /// Ids of the maintenance intents and checkpoint events committed for
    /// this session.
    pub committed_maintenance_ids: Vec<String>,
    /// Whether authorized input was durably accepted after the evidence was
    /// recorded (§8: newer accepted input makes a terminal proof stale).
    pub input_accepted_after_evidence: bool,
    /// The earliest earlier recovery generation whose consumed instruction
    /// was reconciled as ambiguous, if any (the session's attempt ledger,
    /// `InstructionDeliveryState::blocks_next_generation`). While one is,
    /// the next generation is blocked (SS-12).
    pub ambiguous_instruction_generation: Option<u64>,
}

/// Everything [`decide_recovery`] reads.
#[derive(Debug, Clone, Copy)]
pub struct RecoveryDecisionInput<'a> {
    pub obligation: &'a ObligationSnapshot,
    pub evidence: &'a RecoveryEvidence,
    pub observations: &'a SupervisionObservations,
    /// The capability revision recovery re-resolved (SS-8).
    pub capability: &'a RecoveryCapability,
    /// The summary of the restart capture; `None` when the capture is empty.
    pub restart_capture: Option<&'a RestartCaptureSummary>,
}

// ---------------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------------

/// What made a terminal commit permissible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "basis", rename_all = "snake_case")]
pub enum TerminalBasis {
    CompletionProof,
    AuthorizedAction { kind: TerminalActionKind },
}

/// Why the supervisor preserves state and reconciles instead of acting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ReconcileReason {
    /// §5 last row: liveness or a request outcome is ambiguous.
    Ambiguous { ambiguity: AmbiguityKind },
    /// A terminal fact for another execution epoch, or one that authorized
    /// input accepted after it supersedes (§8).
    StaleTerminalEvidence,
    /// The selected revision does not accept the proof (§8).
    CompletionProofNotAccepted { verdict: CompletionVerdict },
    /// A surviving execution reported an epoch that is not current.
    StaleEpochExecution {
        reported_epoch: u64,
        current_epoch: u64,
    },
    /// Inspection contradicts the evidence (a lost execution observed alive,
    /// a reconnecting one observed gone).
    LivenessContradictsEvidence,
    /// Another supervisor holds a live recovery claim.
    RecoveryClaimHeld { claim_epoch: u64 },
    /// A remote strategy must read the provider's state before it acts.
    RemoteStateNotQueried,
    /// Provider evidence names another identity than the recorded one, or
    /// the strategy is not remote.
    RemoteIdentityMismatch,
}

/// Why recovery is blocked (non-terminal, SS-3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "block", rename_all = "snake_case")]
pub enum BlockReason {
    /// SS-9 refused to act on the provider's state of the recorded identity.
    RemoteRecoveryRefused { refusal: Refusal },
    /// A remote strategy whose launch recorded no remote identity.
    RemoteIdentityNotRecorded,
    /// An attach-only capability cannot restore and resume a lost execution
    /// (§4 step 10: never a blind fresh start).
    AttachOnlyCannotRestart,
    /// The instruction could not be built from the evidence.
    InstructionInvalid { reason: String },
    /// An earlier generation's instruction was consumed and its delivery
    /// reconciled as ambiguous: the agent may or may not have received it.
    /// The next generation is blocked until someone resolves the ambiguity
    /// (SS-12, operator decision 2026-11-23); no automatic retry resolves it.
    AmbiguousInstructionDelivery { generation: u64 },
}

impl BlockReason {
    /// The durable, visible blocker this reason is recorded as.
    pub fn blocked_recovery(&self) -> BlockedRecovery {
        let (kind, public_reason) = match self {
            Self::RemoteRecoveryRefused { refusal } => (
                match refusal {
                    Refusal::RemoteStateAmbiguous { .. } => BlockedRecoveryKind::AmbiguousExecution,
                    Refusal::RemoteQueryFailed { .. }
                    | Refusal::RemoteQueryUnsupported { .. }
                    | Refusal::RemoteIdentityNotFound { .. }
                    | Refusal::RemoteStateTerminal { .. } => {
                        BlockedRecoveryKind::ProviderUnavailable
                    }
                    _ => BlockedRecoveryKind::CapabilityUnproven,
                },
                format!("remote recovery refused: {refusal}"),
            ),
            Self::RemoteIdentityNotRecorded => (
                BlockedRecoveryKind::CorruptNativeState,
                "the launch recorded no remote identity to recover".to_string(),
            ),
            Self::AttachOnlyCannotRestart => (
                BlockedRecoveryKind::CapabilityUnproven,
                "the capability is attach-only and cannot resume a lost execution".to_string(),
            ),
            Self::InstructionInvalid { reason } => (
                BlockedRecoveryKind::CorruptNativeState,
                format!("the recovery instruction could not be built: {reason}"),
            ),
            Self::AmbiguousInstructionDelivery { generation } => (
                BlockedRecoveryKind::AmbiguousInstructionDelivery,
                format!(
                    "it is not known whether the agent received the recovery instruction of \
                     generation {generation}; recovery waits until someone resolves that"
                ),
            ),
        };
        BlockedRecovery {
            kind,
            public_reason,
            // Only a resolution of the ambiguity releases the block, never an
            // automatic retry (SS-12), so the obligation is no automatic
            // recovery candidate while it holds.
            retryable: !matches!(self, Self::AmbiguousInstructionDelivery { .. }),
            automatic_attempts_exhausted: false,
        }
    }
}

/// A question the specification leaves open, on which the supervisor holds
/// the obligation (open, not recovered, no input) until it is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenSpecDecision {
    /// A remote session continued without a proven recovery cause, while the
    /// restart capture is not empty: §5 requires the generation's one
    /// instruction, and no §5 template states no cause.
    CaptureSummaryWithoutRecoveryCause,
}

impl OpenSpecDecision {
    /// The open question, as the operator reads it.
    pub fn question(self) -> &'static str {
        match self {
            Self::CaptureSummaryWithoutRecoveryCause => {
                "which instruction carries a non-empty restart capture when a remote session \
                 is continued without a proven recovery cause?"
            }
        }
    }
}

/// The one §5 action the supervisor takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RecoveryAction {
    /// The obligation is already terminal; nothing is done.
    AlreadyTerminal,
    /// §5 row 1: commit terminal state, confirming the execution stopped
    /// first when it was not observed gone.
    CommitTerminal {
        basis: TerminalBasis,
        confirm_execution_stopped: bool,
    },
    /// §5 row 2: keep the session dormant and addressable.
    KeepDormant { desired: DesiredProgress },
    /// §5 row 3: validate and adopt the current-epoch execution.
    AdoptSameEpoch {
        execution_epoch: u64,
        execution_identity: String,
    },
    /// §5 row 4: adopt through the handoff/reconnect protocol.
    AdoptThroughUpgradeHandoff {
        handoff_id: String,
        upgrade_generation: u64,
        execution_epoch: u64,
        execution_identity: String,
    },
    /// §5 row 5, SS-9: reconnect to or poll the recorded remote identity.
    ReconnectRemote { remote_identity: String },
    /// SS-9: continue the same remote thread or session, which awaits input.
    ContinueRemote {
        remote_identity: String,
        cause: Option<RecoveryCause>,
    },
    /// §5 rows 6–10: fence the old execution, restore and resume.
    FenceRestoreResume {
        cause: RecoveryCause,
        /// The OOM row's resource/backoff policy applies.
        apply_resource_policy: bool,
        /// Not before this time: the backoff deadline, or the end of salvage
        /// for a vanished process. `None` when neither is pending.
        not_before_ms: Option<u64>,
    },
    /// §5 last row: preserve state, reconcile, fence and confirm exclusivity
    /// before any replacement.
    PreserveAndReconcile { reason: ReconcileReason },
    /// §5 "Transition and fork evidence": an admitted in-place continuation
    /// operation fenced the source generation. Nothing is recovered for that
    /// generation; the operation owns the session until it commits its
    /// target or rolls back durably (§7.8), and its target consumes the
    /// operation's launch spec.
    DeferToContinuationOperation {
        operation_id: String,
        fenced_execution_epoch: u64,
    },
    /// §5 "Transition and fork evidence": a completion proof or terminal end
    /// presented for a generation a transition superseded, or for a fork
    /// child. It is refused and recorded, and closes nothing.
    RefuseStaleContinuationProof { target: StaleContinuationTarget },
    /// Recovery cannot proceed safely; the obligation stays open (SS-3).
    Blocked { reason: BlockReason },
    /// The specification leaves the decision open; the obligation stays open
    /// and nothing is recovered.
    Held { open_decision: OpenSpecDecision },
}

/// Why no system instruction is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum NoInstructionReason {
    /// The obligation is or becomes terminal.
    ObligationTerminal,
    /// A surviving execution is adopted or reconnected: nothing restarted,
    /// and a process change alone never causes prompt injection.
    SurvivingExecution,
    /// Nothing is resumed yet (preserve/reconcile, blocked, held).
    NothingResumed,
    /// The capability's wake behavior sends no input and the restart capture
    /// is empty.
    WakeBehaviorSendsNone { wake: WakeBehavior },
    /// An admitted continuation operation owns the session: its target
    /// consumes the operation's launch spec, and the supervisor sends nothing
    /// (§5 "Transition and fork evidence").
    ContinuationOperationOwnsSession,
    /// The instruction was required, but the capability declares no prompt
    /// transport: it is dropped and recorded
    /// ([`RecoveryDecision::dropped_instruction`], SS-10 "No prompt
    /// transport").
    NoPromptTransport,
}

/// When the selected instruction is delivered (§5 SS-10, SS-12). The
/// delivery itself is the production caller's (milestone M5); the decision
/// names the point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionDeliveryPoint {
    /// With the resume, under SS-12: an argv transport consumes it just
    /// before the spawn, any other once the replacement's launch began.
    WithResume,
    /// Just before the next authorized input, and never at once: the
    /// instruction never starts a turn by itself (SS-10 "Delivery while
    /// awaiting input", operator decision 2026-12-05). The point of an
    /// instruction a non-empty capture forces under `ResumeAwaitingInput`.
    BeforeNextAuthorizedInput,
}

/// The continuation input of the decision (§5 third column).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "input", rename_all = "snake_case")]
pub enum ContinuationInput {
    None {
        reason: NoInstructionReason,
    },
    /// Nothing is sent until authorized input arrives.
    AwaitAuthorizedInput,
    /// The generation's one system-authored instruction, the transport the
    /// capability declares for it, and when it is delivered.
    SystemInstruction {
        instruction: Box<RecoveryInstruction>,
        transport: PromptTransport,
        delivery: InstructionDeliveryPoint,
    },
}

/// The decision: one action, its continuation input, and the desired state
/// it leaves the obligation in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryDecision {
    pub action: RecoveryAction,
    pub continuation: ContinuationInput,
    pub next_desired: DesiredProgress,
    /// A required instruction dropped because the capability declares no
    /// prompt transport (SS-10 "No prompt transport"): the instruction that
    /// would have been selected and the reason. Only a resume carries one.
    /// The caller records it as evidence of the session before it resumes
    /// (§5 "Persistence"); the record type is `ah-domain-types`'
    /// [`DroppedRecoveryInstruction`], so it can be stored.
    pub dropped_instruction: Option<DroppedRecoveryInstruction>,
}

impl RecoveryDecision {
    /// Whether the decision closes the obligation. Only
    /// [`RecoveryAction::CommitTerminal`] does.
    pub fn closes_obligation(&self) -> bool {
        matches!(self.action, RecoveryAction::CommitTerminal { .. })
    }

    /// Whether the decision resumes a session (a local restore-and-resume or
    /// the continuation of a remote one).
    pub fn resumes(&self) -> bool {
        matches!(
            self.action,
            RecoveryAction::FenceRestoreResume { .. } | RecoveryAction::ContinueRemote { .. }
        )
    }

    /// The recovery cause the decision acts on, if any.
    pub fn cause(&self) -> Option<RecoveryCause> {
        match &self.action {
            RecoveryAction::FenceRestoreResume { cause, .. } => Some(*cause),
            RecoveryAction::ContinueRemote { cause, .. } => *cause,
            _ => None,
        }
    }

    /// The selected system instruction, if any.
    pub fn instruction(&self) -> Option<&RecoveryInstruction> {
        match &self.continuation {
            ContinuationInput::SystemInstruction { instruction, .. } => Some(instruction),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// The decision
// ---------------------------------------------------------------------------

fn decision(
    action: RecoveryAction,
    continuation: ContinuationInput,
    next_desired: DesiredProgress,
) -> RecoveryDecision {
    RecoveryDecision {
        action,
        continuation,
        next_desired,
        dropped_instruction: None,
    }
}

/// An action that resumes nothing and keeps the desired state.
fn unresolved(action: RecoveryAction, desired: DesiredProgress) -> RecoveryDecision {
    decision(
        action,
        ContinuationInput::None {
            reason: NoInstructionReason::NothingResumed,
        },
        desired,
    )
}

fn reconcile(reason: ReconcileReason, desired: DesiredProgress) -> RecoveryDecision {
    unresolved(RecoveryAction::PreserveAndReconcile { reason }, desired)
}

fn blocked(reason: BlockReason, desired: DesiredProgress) -> RecoveryDecision {
    unresolved(RecoveryAction::Blocked { reason }, desired)
}

fn proof_epoch(proof: &CompletionProof) -> u64 {
    match proof {
        CompletionProof::ProtocolTerminal {
            execution_epoch, ..
        }
        | CompletionProof::ProviderTerminalJob {
            execution_epoch, ..
        }
        | CompletionProof::NativeFinalResult {
            execution_epoch, ..
        } => *execution_epoch,
    }
}

/// Decide the §5 action and continuation input (module documentation).
pub fn decide_recovery(input: RecoveryDecisionInput<'_>) -> RecoveryDecision {
    let RecoveryDecisionInput {
        obligation,
        evidence,
        observations,
        capability,
        restart_capture,
    } = input;
    let desired = obligation.desired;
    // A claim atomically advances the epoch (§4 step 5), so the newest epoch
    // the obligation knows is the larger of the two.
    let effective_epoch =
        obligation.open_claim.map_or(obligation.current_execution_epoch, |claim| {
            claim.claim_epoch.max(obligation.current_execution_epoch)
        });

    // 1. A terminal obligation is not open: nothing to supervise.
    if desired == DesiredProgress::Terminal {
        return decision(
            RecoveryAction::AlreadyTerminal,
            ContinuationInput::None {
                reason: NoInstructionReason::ObligationTerminal,
            },
            DesiredProgress::Terminal,
        );
    }

    // 2. Terminal facts (§5 row 1). They may close any open obligation, and
    //    nothing else may.
    let confirm_execution_stopped = observations.liveness != ExecutionLiveness::Gone;
    let commit = |basis| {
        decision(
            RecoveryAction::CommitTerminal {
                basis,
                confirm_execution_stopped,
            },
            ContinuationInput::None {
                reason: NoInstructionReason::ObligationTerminal,
            },
            DesiredProgress::Terminal,
        )
    };
    match evidence.record() {
        RecoveryEvidenceRecord::CompletionProof { proof } => {
            if proof_epoch(proof) != effective_epoch || observations.input_accepted_after_evidence {
                return reconcile(ReconcileReason::StaleTerminalEvidence, desired);
            }
            let verdict = capability.evaluate_completion(&TerminalObservation::CompletionProof {
                proof: proof.clone(),
            });
            if !verdict.is_accepted() {
                return reconcile(
                    ReconcileReason::CompletionProofNotAccepted { verdict },
                    desired,
                );
            }
            return commit(TerminalBasis::CompletionProof);
        }
        RecoveryEvidenceRecord::AuthorizedTerminalAction { action } => {
            // An authorized action closes whatever the capability can prove
            // (SS-2 items 2 and 3), subject to the same staleness decision.
            if observations.input_accepted_after_evidence {
                return reconcile(ReconcileReason::StaleTerminalEvidence, desired);
            }
            return commit(TerminalBasis::AuthorizedAction { kind: action.kind });
        }
        // The races of a continuation operation (§5 "Transition and fork
        // evidence", §7.8). They are decided before dormancy, claims and
        // survivors: whatever the desired state, a fenced source generation is
        // the operation's and a stale proof is refused, and neither starts a
        // recovery or sends input.
        RecoveryEvidenceRecord::ContinuationSourceFenced {
            operation_id,
            fenced_execution_epoch,
        } => {
            return decision(
                RecoveryAction::DeferToContinuationOperation {
                    operation_id: operation_id.clone(),
                    fenced_execution_epoch: *fenced_execution_epoch,
                },
                ContinuationInput::None {
                    reason: NoInstructionReason::ContinuationOperationOwnsSession,
                },
                desired,
            );
        }
        RecoveryEvidenceRecord::StaleContinuationProof { presented_for, .. } => {
            return unresolved(
                RecoveryAction::RefuseStaleContinuationProof {
                    target: presented_for.clone(),
                },
                desired,
            );
        }
        _ => {}
    }

    // 3. Dormant sessions receive no automatic continuation (§4 step 1).
    if matches!(
        desired,
        DesiredProgress::AwaitingInput | DesiredProgress::Suspended
    ) {
        return dormant(desired);
    }
    // A turn end (SS-11) and an exit 0 without a completion proof (SS-15)
    // are waits for the operator or the main manager: dormant awaiting
    // input, never completed and never restarted automatically.
    if evidence.class().waits_for_operator() {
        return dormant(DesiredProgress::AwaitingInput);
    }
    if evidence.class() == RecoveryEvidenceClass::Suspended {
        return dormant(DesiredProgress::Suspended);
    }

    // 4. Exclusive recovery: a live claim of another supervisor wins.
    if let Some(claim) = obligation.open_claim.filter(|claim| {
        !claim.held_by_this_supervisor && observations.now_ms < claim.lease_expires_at_ms
    }) {
        return reconcile(
            ReconcileReason::RecoveryClaimHeld {
                claim_epoch: claim.claim_epoch,
            },
            desired,
        );
    }

    let remote = is_remote_strategy(capability);

    // 5. A surviving execution (§5 rows 3 to 5).
    let survivor = |action: RecoveryAction, epoch: u64| {
        if epoch != effective_epoch {
            return reconcile(
                ReconcileReason::StaleEpochExecution {
                    reported_epoch: epoch,
                    current_epoch: effective_epoch,
                },
                desired,
            );
        }
        if observations.liveness == ExecutionLiveness::Gone {
            return reconcile(ReconcileReason::LivenessContradictsEvidence, desired);
        }
        decision(
            action,
            ContinuationInput::None {
                reason: NoInstructionReason::SurvivingExecution,
            },
            desired,
        )
    };
    match evidence.record() {
        RecoveryEvidenceRecord::SameEpochReconnect {
            execution_epoch,
            execution_identity,
        } => {
            return survivor(
                RecoveryAction::AdoptSameEpoch {
                    execution_epoch: *execution_epoch,
                    execution_identity: execution_identity.clone(),
                },
                *execution_epoch,
            );
        }
        RecoveryEvidenceRecord::PlannedUpgradeSurvivingExecution {
            handoff_id,
            upgrade_generation,
            execution_epoch,
            execution_identity,
        } => {
            return survivor(
                RecoveryAction::AdoptThroughUpgradeHandoff {
                    handoff_id: handoff_id.clone(),
                    upgrade_generation: *upgrade_generation,
                    execution_epoch: *execution_epoch,
                    execution_identity: execution_identity.clone(),
                },
                *execution_epoch,
            );
        }
        RecoveryEvidenceRecord::ProviderActiveRemoteIdentity { .. } if !remote => {
            // Provider evidence about a strategy that has no remote identity.
            return reconcile(ReconcileReason::RemoteIdentityMismatch, desired);
        }
        RecoveryEvidenceRecord::ProviderActiveRemoteIdentity {
            remote_identity, ..
        } if observations.remote_state.is_none() => {
            // The evidence is the provider's own report; it must be about the
            // recorded identity (SS-9). A fresher report, when one was
            // queried, is decided by SS-9 below instead.
            let recorded = obligation.recorded_remote_identity.as_ref();
            if recorded.is_none_or(|recorded| recorded.id != *remote_identity) {
                return reconcile(ReconcileReason::RemoteIdentityMismatch, desired);
            }
            return decision(
                RecoveryAction::ReconnectRemote {
                    remote_identity: remote_identity.clone(),
                },
                ContinuationInput::None {
                    reason: NoInstructionReason::SurvivingExecution,
                },
                desired,
            );
        }
        _ => {}
    }

    // 6. Classify a loss, then act on it.
    let classified = classify_with_observations(evidence, observations, remote);
    if remote {
        return decide_remote(
            obligation,
            &classified,
            observations,
            capability,
            restart_capture,
        );
    }
    if let RecoveryEvidenceRecord::Ambiguous { ambiguity, .. } = classified.record() {
        return reconcile(
            ReconcileReason::Ambiguous {
                ambiguity: *ambiguity,
            },
            desired,
        );
    }
    let Some(cause) = classified.recovery_cause() else {
        // Every class without a cause was decided above; reaching here would
        // be a defect, and an unclassified loss is never resumed.
        return reconcile(
            ReconcileReason::Ambiguous {
                ambiguity: AmbiguityKind::ExecutionLiveness,
            },
            desired,
        );
    };
    if observations.liveness == ExecutionLiveness::Alive {
        return reconcile(ReconcileReason::LivenessContradictsEvidence, desired);
    }
    if let Some(reason) = ambiguous_predecessor(observations) {
        return blocked(reason, desired);
    }
    if capability.wake == WakeBehavior::AttachOnly {
        return blocked(BlockReason::AttachOnlyCannotRestart, desired);
    }
    let Selection {
        continuation,
        dropped,
    } = match select_instruction(obligation, capability, &classified, restart_capture) {
        Ok(selection) => selection,
        Err(reason) => return blocked(reason, desired),
    };
    let deadlines = [
        observations.backoff_not_before_ms,
        (classified.class() == RecoveryEvidenceClass::VanishedProcess)
            .then_some(observations.salvage_ends_at_ms),
    ];
    let not_before_ms = deadlines
        .into_iter()
        .flatten()
        .filter(|deadline| *deadline > observations.now_ms)
        .max();
    RecoveryDecision {
        dropped_instruction: dropped,
        ..decision(
            RecoveryAction::FenceRestoreResume {
                cause,
                apply_resource_policy: cause == RecoveryCause::ConfirmedOom,
                not_before_ms,
            },
            continuation,
            desired,
        )
    }
}

/// The block of a new generation while an earlier generation's instruction
/// was reconciled as ambiguous (SS-12, operator decision 2026-11-23).
fn ambiguous_predecessor(observations: &SupervisionObservations) -> Option<BlockReason> {
    observations
        .ambiguous_instruction_generation
        .map(|generation| BlockReason::AmbiguousInstructionDelivery { generation })
}

fn dormant(desired: DesiredProgress) -> RecoveryDecision {
    decision(
        RecoveryAction::KeepDormant { desired },
        ContinuationInput::AwaitAuthorizedInput,
        desired,
    )
}

/// The evidence the observations make of `evidence` (§4 step 4, §5):
///
/// - a maintenance stop whose intent and checkpoint event are not committed
///   is no maintenance: nothing stronger than a vanished process is known;
/// - a local execution whose loss is ambiguous and whose process is observed
///   gone vanished;
/// - a local execution lost (vanished, or of ambiguous liveness) across a
///   change of the host's boot identity could not survive it: a system
///   restart. Authoritative OOM or crash evidence keeps its own cause; a boot
///   change never makes an OOM.
pub fn classify_with_observations(
    evidence: &RecoveryEvidence,
    observations: &SupervisionObservations,
    remote: bool,
) -> RecoveryEvidence {
    let vanished = || {
        RecoveryEvidence::new(RecoveryEvidenceRecord::VanishedProcess { termination: None })
            .expect("a vanished process without a status is always valid evidence")
    };
    let mut classified = evidence.clone();
    if let RecoveryEvidenceRecord::PlannedMaintenanceCheckpoint {
        maintenance_intent_id,
        checkpoint_event_id,
    } = classified.record()
    {
        let committed = |id: &Option<String>| {
            id.as_ref()
                .is_some_and(|id| observations.committed_maintenance_ids.contains(id))
        };
        if !committed(maintenance_intent_id) && !committed(checkpoint_event_id) {
            classified = vanished();
        }
    }
    if remote {
        return classified;
    }
    let liveness_ambiguous = matches!(
        classified.record(),
        RecoveryEvidenceRecord::Ambiguous {
            ambiguity: AmbiguityKind::ExecutionLiveness,
            ..
        }
    );
    if liveness_ambiguous && observations.liveness == ExecutionLiveness::Gone {
        classified = vanished();
    }
    let lost = liveness_ambiguous || classified.class() == RecoveryEvidenceClass::VanishedProcess;
    let boot_changed = observations.boot.as_ref().filter(|boot| boot.changed());
    if let (true, Some(boot)) = (
        lost && observations.liveness != ExecutionLiveness::Alive,
        boot_changed,
    ) {
        if let Ok(restart) =
            RecoveryEvidence::new(RecoveryEvidenceRecord::HostBootIdentityChanged {
                recorded_boot_id: boot.recorded_boot_id.clone(),
                current_boot_id: boot.current_boot_id.clone(),
            })
        {
            classified = restart;
        }
    }
    classified
}

/// SS-9: a remote or attach-only strategy acts only on the provider's state
/// of its recorded identity.
fn decide_remote(
    obligation: &ObligationSnapshot,
    classified: &RecoveryEvidence,
    observations: &SupervisionObservations,
    capability: &RecoveryCapability,
    restart_capture: Option<&RestartCaptureSummary>,
) -> RecoveryDecision {
    let desired = obligation.desired;
    let Some(identity) = obligation.recorded_remote_identity.as_ref() else {
        return blocked(BlockReason::RemoteIdentityNotRecorded, desired);
    };
    let Some(report) = observations.remote_state.as_ref() else {
        return reconcile(ReconcileReason::RemoteStateNotQueried, desired);
    };
    let recovery = match decide_remote_recovery(capability, identity, report) {
        Ok(recovery) => recovery,
        Err(refusal) => return blocked(BlockReason::RemoteRecoveryRefused { refusal }, desired),
    };
    let remote_identity = recovery.id().to_string();
    match recovery.action() {
        RemoteAction::Attach => decision(
            RecoveryAction::ReconnectRemote { remote_identity },
            ContinuationInput::None {
                reason: NoInstructionReason::SurvivingExecution,
            },
            desired,
        ),
        RemoteAction::ContinueSame => {
            // Continuing the session starts a new generation, which an
            // ambiguous predecessor blocks (SS-12).
            if let Some(reason) = ambiguous_predecessor(observations) {
                return blocked(reason, desired);
            }
            let cause = classified.recovery_cause();
            let Selection {
                continuation,
                dropped,
            } = match cause {
                Some(_) => {
                    match select_instruction(obligation, capability, classified, restart_capture) {
                        Ok(selection) => selection,
                        Err(reason) => return blocked(reason, desired),
                    }
                }
                // The session awaits input and no cause is proven: nothing is
                // said, unless a capture must be reported, which no template
                // without a cause can carry (an open question).
                None if restart_capture.is_some() => {
                    return unresolved(
                        RecoveryAction::Held {
                            open_decision: OpenSpecDecision::CaptureSummaryWithoutRecoveryCause,
                        },
                        desired,
                    );
                }
                None => Selection {
                    continuation: ContinuationInput::AwaitAuthorizedInput,
                    dropped: None,
                },
            };
            RecoveryDecision {
                dropped_instruction: dropped,
                ..decision(
                    RecoveryAction::ContinueRemote {
                        remote_identity,
                        cause,
                    },
                    continuation,
                    desired,
                )
            }
        }
    }
}

/// What [`select_instruction`] selected: the continuation input, and a
/// required instruction it had to drop.
struct Selection {
    continuation: ContinuationInput,
    dropped: Option<DroppedRecoveryInstruction>,
}

/// The input a resume sends when it carries no instruction: none, or (for
/// `ResumeAwaitingInput`) nothing until authorized input arrives.
fn input_without_instruction(wake: WakeBehavior) -> ContinuationInput {
    match wake {
        WakeBehavior::ResumeAwaitingInput => ContinuationInput::AwaitAuthorizedInput,
        wake => ContinuationInput::None {
            reason: NoInstructionReason::WakeBehaviorSendsNone { wake },
        },
    }
}

/// The continuation input of a resume with a proven cause (§5, SS-10).
///
/// The instruction is needed when the capability resumes with a prompt, and
/// is always sent when the restart capture is not empty. Under
/// `ResumeAwaitingInput` it is delivered just before the next authorized
/// input; otherwise with the resume. A required instruction the capability
/// has no prompt transport for is dropped and returned for recording, and
/// the session resumes without it (module documentation).
fn select_instruction(
    obligation: &ObligationSnapshot,
    capability: &RecoveryCapability,
    classified: &RecoveryEvidence,
    restart_capture: Option<&RestartCaptureSummary>,
) -> Result<Selection, BlockReason> {
    let needed = capability.wake == WakeBehavior::ResumeWithPrompt;
    let forced = restart_capture.is_some();
    if !needed && !forced {
        return Ok(Selection {
            continuation: input_without_instruction(capability.wake),
            dropped: None,
        });
    }
    if capability.wake == WakeBehavior::AttachOnly {
        return Err(BlockReason::AttachOnlyCannotRestart);
    }
    let instruction = RecoveryInstruction::new(
        RecoveryInstructionIdentity {
            session_id: obligation.session_id.clone(),
            recovery_generation: obligation.recovery_generation,
        },
        classified.clone(),
        restart_capture.cloned(),
    )
    .map_err(|error| BlockReason::InstructionInvalid {
        reason: error.to_string(),
    })?;
    if capability.prompt_transport == PromptTransport::Undeclared {
        let continuation = match capability.wake {
            WakeBehavior::ResumeAwaitingInput => ContinuationInput::AwaitAuthorizedInput,
            _ => ContinuationInput::None {
                reason: NoInstructionReason::NoPromptTransport,
            },
        };
        return Ok(Selection {
            continuation,
            dropped: Some(DroppedRecoveryInstruction {
                instruction,
                reason: InstructionDropReason::NoPromptTransport,
            }),
        });
    }
    let delivery = if capability.wake == WakeBehavior::ResumeAwaitingInput {
        InstructionDeliveryPoint::BeforeNextAuthorizedInput
    } else {
        InstructionDeliveryPoint::WithResume
    };
    Ok(Selection {
        continuation: ContinuationInput::SystemInstruction {
            instruction: Box::new(instruction),
            transport: capability.prompt_transport,
            delivery,
        },
        dropped: None,
    })
}
