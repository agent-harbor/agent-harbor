// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §5, M3 verification entry
//! `test_session_supervision_decision_table_exhaustive`: the recovery
//! classification and continuation-input contract, decided by the pure state
//! machine `decide_recovery`, never closes an open obligation without a
//! completion proof or an authorized terminal action, and selects its action
//! and input as §5 requires.
//!
//! The test runs the full product of every desired state, every evidence
//! class, every wake behavior, every prompt transport, a local and a remote
//! strategy, every provider state (and none), every liveness observation and
//! an empty and a non-empty restart capture, and then a property test over the
//! injected observations the product holds fixed (time, backoff and salvage
//! deadlines, boot identity, recovery claims, stale epochs, maintenance
//! records, accepted input, recorded remote identities, request ambiguity).
//! Every decision is checked against invariants stated independently of the
//! implementation; the canonical cell of each §5 row is checked exactly. The
//! evidence classes include the two that record the races of a continuation
//! operation (§5 "Transition and fork evidence"): a fenced source generation
//! is deferred to its operation, and a stale continuation proof (built as a
//! proof the revision would accept, for the current epoch) is refused.
//!
//! Not real, and why: §13 allows unit and property tests to inject time, boot
//! identity, process observations and provider responses, which is what this
//! test does; it is a pure function and has no boundary to make real. The
//! capabilities are the registry's own Claude native and Claude ACP entries,
//! cloned with each wake behavior and prompt transport substituted, because
//! the registry uses only `AttachOnly` and `ResumeWithPrompt` and no entry
//! combines every transport with every wake behavior; the ACP clone is also
//! marked `Supported` so that SS-9's continuation of a remote session is
//! reachable (no ACP entry is `Supported` today), and its completion
//! predicate is the cloud entries' (a provider terminal job), because no ACP
//! entry accepts a completion proof since 2026-11-23 (SS-16: an ACP session
//! ends only by an authorized terminal action) and the table must still reach
//! a proof the revision accepts. The real entries unmodified are exercised by
//! `test_session_supervision_recovery_message_selection`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::AgentSoftware;
use ah_domain_types::session_supervision::{
    AmbiguityKind, CompletionProof, CrashEvidence, DesiredProgress, Initiator, InitiatorKind,
    InstructionAttribution, InstructionDropReason, OomEvidenceSource, ProcessTermination,
    RecoveryCause, RecoveryEvidence, RecoveryEvidenceClass, RecoveryEvidenceRecord,
    RecoveryInstructionTemplate, RestartCaptureSummary, StaleContinuationTarget, TerminalAction,
    TerminalActionKind, TerminalObservation, TerminationSignal, WakeBehavior,
};
use ah_recovery_capability::{
    Backend, CompletionProofKind, PromptTransport, RecordedRemoteIdentity, RecoveryCapability,
    RemoteStateReport, TestDisposition, registry,
};
use ah_session_supervision::recovery_decision::InstructionDeliveryPoint;
use ah_session_supervision::{
    BlockReason, BootObservation, ContinuationInput, ExecutionLiveness, NoInstructionReason,
    ObligationSnapshot, OpenRecoveryClaim, RecoveryAction, RecoveryDecision, RecoveryDecisionInput,
    SupervisionObservations, decide_recovery, render_recovery_instruction,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRng, TestRunner};

const SESSION: &str = "session-decision-table";
const EPOCH: u64 = 5;
const GENERATION: u64 = 7;
const REMOTE_ID: &str = "remote-1";
const MAINTENANCE_ID: &str = "maintenance-checkpoint-1";
const OPERATION_ID: &str = "continuation-operation-1";
const NOW: u64 = 10_000;
const CAPTURE_TEXT: &str = "[Agent Harbor] Running when it stopped, now gone:\n- background \
                            shell: just test-rust-package-focused ah-cli (started 10:01)\nRe-arm \
                            what you still need.";

/// The unique log of one test run; failures are collected and reported with
/// the log's path and size rather than inline.
struct Log {
    path: PathBuf,
    lines: Vec<String>,
    failures: Vec<String>,
}

impl Log {
    fn new(test_name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision");
        fs::create_dir_all(&root).expect("create the test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after the epoch")
            .as_nanos();
        Self {
            path: root.join(format!("{test_name}-{}-{nonce}.log", std::process::id())),
            lines: vec![format!("test={test_name}")],
            failures: Vec::new(),
        }
    }

    fn line(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
    }

    fn check(&mut self, ok: bool, what: impl Into<String>) {
        let what = what.into();
        if !ok {
            self.lines.push(format!("FAIL {what}"));
            self.failures.push(what);
        }
    }

    fn finish(self) {
        let mut body = self.lines.join("\n");
        body.push('\n');
        fs::write(&self.path, &body).expect("write the test log");
        if !self.failures.is_empty() {
            panic!(
                "{} check(s) failed, first: {}; log {} ({} bytes)",
                self.failures.len(),
                self.failures[0],
                self.path.display(),
                body.len()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn initiator() -> Initiator {
    Initiator {
        kind: InitiatorKind::Developer,
        principal_id: "developer-1".to_string(),
        session_id: None,
        granted_scope: "session-control".to_string(),
        request_channel: "rest".to_string(),
        causation_event_id: "event-1".to_string(),
    }
}

/// The parameters of one evidence record.
#[derive(Debug, Clone, Copy)]
struct EvidenceShape {
    class: RecoveryEvidenceClass,
    epoch: u64,
    ambiguity: AmbiguityKind,
    /// Whether provider evidence names the recorded remote identity.
    remote_id_matches: bool,
}

fn evidence(shape: EvidenceShape) -> RecoveryEvidence {
    let record = match shape.class {
        RecoveryEvidenceClass::CompletionProof => RecoveryEvidenceRecord::CompletionProof {
            proof: CompletionProof::ProviderTerminalJob {
                proof_id: "proof-1".to_string(),
                job_identity: REMOTE_ID.to_string(),
                execution_epoch: shape.epoch,
            },
        },
        RecoveryEvidenceClass::AuthorizedTerminalAction => {
            RecoveryEvidenceRecord::AuthorizedTerminalAction {
                action: TerminalAction {
                    kind: TerminalActionKind::Cancel,
                    action_id: "cancel-1".to_string(),
                    authorization_id: "authorization-1".to_string(),
                    initiator: initiator(),
                    source_execution_fenced: true,
                },
            }
        }
        RecoveryEvidenceClass::AwaitingInput => RecoveryEvidenceRecord::AwaitingInput {
            turn_end_event_id: "turn-end-1".to_string(),
        },
        RecoveryEvidenceClass::Suspended => RecoveryEvidenceRecord::Suspended {
            suspension_id: "suspension-1".to_string(),
            initiator: initiator(),
        },
        RecoveryEvidenceClass::SameEpochReconnect => RecoveryEvidenceRecord::SameEpochReconnect {
            execution_epoch: shape.epoch,
            execution_identity: "runner-1".to_string(),
        },
        RecoveryEvidenceClass::PlannedUpgradeSurvivingExecution => {
            RecoveryEvidenceRecord::PlannedUpgradeSurvivingExecution {
                handoff_id: "handoff-1".to_string(),
                upgrade_generation: 2,
                execution_epoch: shape.epoch,
                execution_identity: "runner-1".to_string(),
            }
        }
        RecoveryEvidenceClass::ProviderActiveRemoteIdentity => {
            RecoveryEvidenceRecord::ProviderActiveRemoteIdentity {
                remote_identity: if shape.remote_id_matches {
                    REMOTE_ID.to_string()
                } else {
                    "remote-other".to_string()
                },
                provider_state: "running".to_string(),
            }
        }
        RecoveryEvidenceClass::HostBootIdentityChanged => {
            RecoveryEvidenceRecord::HostBootIdentityChanged {
                recorded_boot_id: "boot-a".to_string(),
                current_boot_id: "boot-b".to_string(),
            }
        }
        RecoveryEvidenceClass::ConfirmedOom => RecoveryEvidenceRecord::ConfirmedOom {
            source: OomEvidenceSource::SystemdServiceResult {
                unit: "ah-session.scope".to_string(),
                result: "oom-kill".to_string(),
            },
            pid: Some(4242),
            termination: Some(ProcessTermination::Signaled {
                signal: TerminationSignal::Kill,
                core_dumped: false,
            }),
        },
        RecoveryEvidenceClass::Crash => RecoveryEvidenceRecord::Crash {
            crash: CrashEvidence::Signal {
                signal: TerminationSignal::Segv,
                termination: ProcessTermination::Signaled {
                    signal: TerminationSignal::Segv,
                    core_dumped: true,
                },
            },
        },
        RecoveryEvidenceClass::VanishedProcess => RecoveryEvidenceRecord::VanishedProcess {
            termination: Some(ProcessTermination::Signaled {
                signal: TerminationSignal::Kill,
                core_dumped: false,
            }),
        },
        RecoveryEvidenceClass::ZeroExitWithoutProof => {
            RecoveryEvidenceRecord::ZeroExitWithoutProof {
                termination: ProcessTermination::Exited { code: 0 },
            }
        }
        RecoveryEvidenceClass::PlannedMaintenanceCheckpoint => {
            RecoveryEvidenceRecord::PlannedMaintenanceCheckpoint {
                maintenance_intent_id: None,
                checkpoint_event_id: Some(MAINTENANCE_ID.to_string()),
            }
        }
        RecoveryEvidenceClass::Ambiguous => RecoveryEvidenceRecord::Ambiguous {
            ambiguity: shape.ambiguity,
            detail: "the recorder's connection was lost".to_string(),
        },
        // The fenced source generation is the evidence epoch: a continuation
        // operation fenced the generation whose execution then ended.
        RecoveryEvidenceClass::ContinuationSourceFenced => {
            RecoveryEvidenceRecord::ContinuationSourceFenced {
                operation_id: OPERATION_ID.to_string(),
                fenced_execution_epoch: shape.epoch,
            }
        }
        // A proof the revision would accept, for the current epoch, so that
        // only its staleness refuses it: the strongest proof that must still
        // close nothing.
        RecoveryEvidenceClass::StaleContinuationProof => {
            RecoveryEvidenceRecord::StaleContinuationProof {
                presented: TerminalObservation::CompletionProof {
                    proof: CompletionProof::ProviderTerminalJob {
                        proof_id: "stale-proof-1".to_string(),
                        job_identity: REMOTE_ID.to_string(),
                        execution_epoch: shape.epoch,
                    },
                },
                presented_for: StaleContinuationTarget::SupersededGeneration {
                    operation_id: OPERATION_ID.to_string(),
                    superseded_execution_epoch: shape.epoch,
                },
            }
        }
    };
    RecoveryEvidence::new(record).expect("fixture evidence is valid")
}

fn entry(software: AgentSoftware, backend: Backend) -> &'static RecoveryCapability {
    registry()
        .entries()
        .iter()
        .find(|entry| entry.key.software == software && entry.key.backend == backend)
        .unwrap_or_else(|| panic!("the registry classifies {software:?} {backend:?}"))
}

const TRANSPORTS: [PromptTransport; 4] = [
    PromptTransport::Argv,
    PromptTransport::TerminalInput,
    PromptTransport::ProtocolMessage,
    PromptTransport::Undeclared,
];

/// The registry's Claude native entry (local) or Claude ACP entry (remote),
/// with `wake` and `transport` substituted (module documentation).
fn capability(remote: bool, wake: WakeBehavior, transport: PromptTransport) -> RecoveryCapability {
    let mut capability = if remote {
        let mut acp = entry(AgentSoftware::Claude, Backend::AcpAdapter).clone();
        acp.disposition = TestDisposition::Supported {
            evidence_test: "synthetic: decision table".to_string(),
        };
        acp.completion = entry(AgentSoftware::CloudCodex, Backend::Cloud).completion.clone();
        acp
    } else {
        entry(AgentSoftware::Claude, Backend::NativeCli).clone()
    };
    capability.wake = wake;
    capability.prompt_transport = transport;
    capability
}

fn remote_reports() -> Vec<Option<RemoteStateReport>> {
    let id = REMOTE_ID.to_string();
    vec![
        None,
        Some(RemoteStateReport::Active { id: id.clone() }),
        Some(RemoteStateReport::AwaitingInput { id: id.clone() }),
        Some(RemoteStateReport::Terminal { id }),
        Some(RemoteStateReport::NotFound),
        Some(RemoteStateReport::Ambiguous {
            candidates: vec![REMOTE_ID.to_string(), "remote-2".to_string()],
        }),
        Some(RemoteStateReport::Unsupported {
            reason: "no status endpoint".to_string(),
        }),
        Some(RemoteStateReport::QueryFailed {
            reason: "timeout".to_string(),
        }),
    ]
}

fn capture() -> RestartCaptureSummary {
    RestartCaptureSummary::new("capture-event-1", CAPTURE_TEXT).expect("valid summary")
}

/// One decision's inputs.
#[derive(Debug, Clone)]
struct Case<'a> {
    shape: EvidenceShape,
    evidence: RecoveryEvidence,
    capability: &'a RecoveryCapability,
    remote: bool,
    obligation: ObligationSnapshot,
    observations: SupervisionObservations,
    capture: Option<RestartCaptureSummary>,
}

impl Case<'_> {
    fn decide(&self) -> RecoveryDecision {
        decide_recovery(RecoveryDecisionInput {
            obligation: &self.obligation,
            evidence: &self.evidence,
            observations: &self.observations,
            capability: self.capability,
            restart_capture: self.capture.as_ref(),
        })
    }

    fn label(&self) -> String {
        format!(
            "desired={:?} class={:?}/{:?} epoch={} wake={:?} transport={:?} remote={} \
             report={:?} identity={:?} liveness={:?} capture={} boot={:?} claim={:?} \
             now={} backoff={:?} salvage={} committed={:?} input_after={} \
             ambiguous_generation={:?}",
            self.obligation.desired,
            self.shape.class,
            self.shape.ambiguity,
            self.shape.epoch,
            self.capability.wake,
            self.capability.prompt_transport,
            self.remote,
            self.observations.remote_state,
            self.obligation.recorded_remote_identity.as_ref().map(|id| &id.id),
            self.observations.liveness,
            self.capture.is_some(),
            self.observations.boot,
            self.obligation.open_claim,
            self.observations.now_ms,
            self.observations.backoff_not_before_ms,
            self.observations.salvage_ends_at_ms,
            self.observations.committed_maintenance_ids,
            self.observations.input_accepted_after_evidence,
            self.observations.ambiguous_instruction_generation,
        )
    }
}

fn base_obligation(
    desired: DesiredProgress,
    capability: &RecoveryCapability,
) -> ObligationSnapshot {
    ObligationSnapshot {
        session_id: SESSION.to_string(),
        desired,
        current_execution_epoch: EPOCH,
        recovery_generation: GENERATION,
        open_claim: None,
        recorded_remote_identity: Some(RecordedRemoteIdentity {
            kind: capability.identity.kind,
            id: REMOTE_ID.to_string(),
        }),
    }
}

fn base_observations(
    liveness: ExecutionLiveness,
    remote_state: Option<RemoteStateReport>,
) -> SupervisionObservations {
    SupervisionObservations {
        now_ms: NOW,
        backoff_not_before_ms: None,
        salvage_ends_at_ms: NOW - 1,
        boot: None,
        liveness,
        remote_state,
        committed_maintenance_ids: vec![MAINTENANCE_ID.to_string()],
        input_accepted_after_evidence: false,
        ambiguous_instruction_generation: None,
    }
}

// ---------------------------------------------------------------------------
// The oracle: invariants stated independently of the implementation
// ---------------------------------------------------------------------------

fn action_name(action: &RecoveryAction) -> String {
    let value = serde_json::to_value(action).expect("actions serialize");
    let mut name = value["action"].as_str().unwrap_or("?").to_string();
    for detail in ["reason", "open_decision"] {
        if let Some(inner) = value.get(detail) {
            let tag = inner
                .get("reason")
                .or_else(|| inner.get("block"))
                .and_then(|tag| tag.as_str())
                .or_else(|| inner.as_str());
            if let Some(tag) = tag {
                name.push(':');
                name.push_str(tag);
            }
        }
    }
    name
}

fn effective_epoch(case: &Case<'_>) -> u64 {
    case.obligation.open_claim.map_or(EPOCH, |claim| claim.claim_epoch.max(EPOCH))
}

fn foreign_live_claim(case: &Case<'_>) -> bool {
    case.obligation.open_claim.is_some_and(|claim| {
        !claim.held_by_this_supervisor && case.observations.now_ms < claim.lease_expires_at_ms
    })
}

fn boot_changed(case: &Case<'_>) -> bool {
    case.observations.boot.as_ref().is_some_and(|boot| {
        !boot.recorded_boot_id.is_empty()
            && !boot.current_boot_id.is_empty()
            && boot.recorded_boot_id != boot.current_boot_id
    })
}

fn maintenance_committed(case: &Case<'_>) -> bool {
    case.observations
        .committed_maintenance_ids
        .iter()
        .any(|id| id == MAINTENANCE_ID)
}

/// The words §5 reserves for causes other than a generic unexpected
/// termination.
const CAUSE_WORDS: [&str; 8] = [
    "memory",
    "oom",
    "crash",
    "signal",
    "maintenance",
    "restarted",
    "panic",
    "killed",
];

/// Every invariant `decision` violates for `case`.
fn violations(case: &Case<'_>, decision: &RecoveryDecision) -> Vec<String> {
    let mut out = Vec::new();
    let mut require = |ok: bool, what: &str| {
        if !ok {
            out.push(what.to_string());
        }
    };
    let desired = case.obligation.desired;
    let class = case.shape.class;
    let instruction = decision.instruction();
    let open = desired != DesiredProgress::Terminal;

    // Terminal only from a proof or an authorized action (SS-2, §8).
    if !open {
        require(
            decision.action == RecoveryAction::AlreadyTerminal,
            "a terminal obligation is left alone",
        );
    }
    if open && (decision.closes_obligation() || decision.next_desired == DesiredProgress::Terminal)
    {
        require(
            decision.closes_obligation() && decision.next_desired == DesiredProgress::Terminal,
            "terminal desired state only through CommitTerminal",
        );
        require(
            !case.observations.input_accepted_after_evidence,
            "input accepted after the evidence makes it stale",
        );
        match class {
            RecoveryEvidenceClass::AuthorizedTerminalAction => {}
            RecoveryEvidenceClass::CompletionProof => {
                require(
                    case.shape.epoch == effective_epoch(case),
                    "a completion proof closes only for the current epoch",
                );
                require(
                    case.capability.completion.accepts(CompletionProofKind::ProviderTerminalJob),
                    "a completion proof closes only when the revision accepts its kind",
                );
            }
            _ => require(
                false,
                "only a proof or an authorized action closes an obligation",
            ),
        }
    }
    // Every other outcome leaves an open obligation open.
    if open && !decision.closes_obligation() {
        require(
            decision.next_desired != DesiredProgress::Terminal,
            "an open obligation stays open",
        );
    }
    if matches!(
        decision.action,
        RecoveryAction::Blocked { .. }
            | RecoveryAction::Held { .. }
            | RecoveryAction::PreserveAndReconcile { .. }
            | RecoveryAction::DeferToContinuationOperation { .. }
            | RecoveryAction::RefuseStaleContinuationProof { .. }
    ) {
        require(
            decision.next_desired == desired && open,
            "blocked, held, reconcile, a deferral to a continuation operation and a refused \
             stale proof keep the desired state open and unchanged",
        );
        require(
            instruction.is_none() && !decision.resumes(),
            "blocked, held, reconcile, a deferral to a continuation operation and a refused \
             stale proof resume nothing and send nothing",
        );
    }

    // The races of a continuation operation (§5 "Transition and fork
    // evidence", §7.8). A fenced source generation is the operation's, whatever
    // the desired state, claim, liveness or provider state: nothing is
    // recovered for it and nothing is sent. A stale proof is refused and
    // closes nothing, although the revision would accept its kind for the
    // current epoch. Each outcome comes only from its own class.
    if open && class == RecoveryEvidenceClass::ContinuationSourceFenced {
        require(
            decision.action
                == RecoveryAction::DeferToContinuationOperation {
                    operation_id: OPERATION_ID.to_string(),
                    fenced_execution_epoch: case.shape.epoch,
                }
                && decision.continuation
                    == ContinuationInput::None {
                        reason: NoInstructionReason::ContinuationOperationOwnsSession,
                    },
            "a fenced source generation is deferred to its operation, with no input",
        );
    }
    if open && class == RecoveryEvidenceClass::StaleContinuationProof {
        require(
            matches!(
                &decision.action,
                RecoveryAction::RefuseStaleContinuationProof {
                    target: StaleContinuationTarget::SupersededGeneration { operation_id, .. }
                } if operation_id == OPERATION_ID
            ) && !decision.closes_obligation(),
            "a stale continuation proof is refused and closes nothing",
        );
    }
    if matches!(
        decision.action,
        RecoveryAction::DeferToContinuationOperation { .. }
    ) {
        require(
            class == RecoveryEvidenceClass::ContinuationSourceFenced,
            "only a fenced source generation defers to a continuation operation",
        );
    }
    if matches!(
        decision.action,
        RecoveryAction::RefuseStaleContinuationProof { .. }
    ) {
        require(
            class == RecoveryEvidenceClass::StaleContinuationProof,
            "only a stale continuation proof is refused as one",
        );
    }

    // Dormant sessions get no automatic continuation (§4 step 1).
    if matches!(
        desired,
        DesiredProgress::AwaitingInput | DesiredProgress::Suspended
    ) {
        require(
            decision.closes_obligation()
                || matches!(
                    decision.action,
                    RecoveryAction::KeepDormant { .. }
                        | RecoveryAction::PreserveAndReconcile { .. }
                        | RecoveryAction::DeferToContinuationOperation { .. }
                        | RecoveryAction::RefuseStaleContinuationProof { .. }
                ),
            "a dormant obligation stays dormant unless it closes",
        );
    }

    // Nothing replaces an execution before exclusivity is confirmed.
    if decision.resumes() {
        require(
            desired == DesiredProgress::Progressing,
            "only progressing obligations resume",
        );
        require(
            !foreign_live_claim(case),
            "no resume under another supervisor's live claim",
        );
        if case.remote {
            require(
                case.observations.remote_state
                    == Some(RemoteStateReport::AwaitingInput {
                        id: REMOTE_ID.to_string(),
                    })
                    && case.obligation.recorded_remote_identity.is_some(),
                "a remote session is continued only on the provider's state of its recorded id",
            );
        } else {
            require(
                case.observations.liveness != ExecutionLiveness::Alive,
                "an execution observed alive is never replaced",
            );
            if class == RecoveryEvidenceClass::Ambiguous {
                require(
                    case.shape.ambiguity == AmbiguityKind::ExecutionLiveness
                        && (case.observations.liveness == ExecutionLiveness::Gone
                            || boot_changed(case)),
                    "ambiguous liveness is resumed only once inspection or a boot change \
                     resolves it",
                );
            }
        }
    }
    if matches!(
        decision.action,
        RecoveryAction::AdoptSameEpoch { .. } | RecoveryAction::AdoptThroughUpgradeHandoff { .. }
    ) {
        require(
            case.shape.epoch == effective_epoch(case)
                && case.observations.liveness != ExecutionLiveness::Gone,
            "only a current-epoch execution not observed gone is adopted",
        );
    }

    // OOM only from confirmed OOM evidence; a boot change is a restart.
    let cause = decision.cause();
    let oom_claimed = cause == Some(RecoveryCause::ConfirmedOom)
        || instruction.is_some_and(|instruction| {
            instruction.template().template == RecoveryInstructionTemplate::ConfirmedOom
        });
    if oom_claimed {
        require(
            class == RecoveryEvidenceClass::ConfirmedOom,
            "OOM is claimed only from confirmed OOM evidence",
        );
    }
    if let RecoveryAction::FenceRestoreResume {
        cause,
        apply_resource_policy,
        not_before_ms,
    } = &decision.action
    {
        require(
            *apply_resource_policy == (*cause == RecoveryCause::ConfirmedOom),
            "the resource policy applies exactly to an OOM",
        );
        require(
            not_before_ms.is_none_or(|deadline| deadline > case.observations.now_ms),
            "a deferral is in the future",
        );
    }
    if boot_changed(case) && class != RecoveryEvidenceClass::ConfirmedOom {
        require(
            cause != Some(RecoveryCause::ConfirmedOom),
            "a boot change is never an OOM",
        );
    }
    let lost_locally = class == RecoveryEvidenceClass::VanishedProcess
        || (class == RecoveryEvidenceClass::Ambiguous
            && case.shape.ambiguity == AmbiguityKind::ExecutionLiveness);
    if boot_changed(case) && !case.remote && lost_locally && decision.resumes() {
        require(
            cause == Some(RecoveryCause::SystemRestart),
            "a local loss across a boot change is a system restart",
        );
    }
    if cause == Some(RecoveryCause::PlannedMaintenance) {
        require(
            class == RecoveryEvidenceClass::PlannedMaintenanceCheckpoint
                && maintenance_committed(case),
            "maintenance only with a committed intent or checkpoint",
        );
    }

    // An exit 0 without a completion proof is a wait for the manager
    // (SS-15): dormant awaiting input (or still suspended), never completed,
    // never restarted, with no instruction.
    if class == RecoveryEvidenceClass::ZeroExitWithoutProof && open {
        let waits = if desired == DesiredProgress::Suspended {
            DesiredProgress::Suspended
        } else {
            DesiredProgress::AwaitingInput
        };
        require(
            decision.action == RecoveryAction::KeepDormant { desired: waits }
                && decision.next_desired == waits
                && decision.continuation == ContinuationInput::AwaitAuthorizedInput,
            "a zero exit without proof waits for the manager, dormant and open",
        );
    }

    // No generation resumes while an earlier generation's instruction was
    // reconciled as ambiguous (SS-12), and the block names that generation.
    if let Some(generation) = case.observations.ambiguous_instruction_generation {
        require(
            !decision.resumes(),
            "no generation resumes after an ambiguous delivery",
        );
        if let RecoveryAction::Blocked {
            reason: BlockReason::AmbiguousInstructionDelivery { generation: named },
        } = &decision.action
        {
            require(
                *named == generation,
                "the block names the ambiguous generation",
            );
        }
    } else {
        require(
            !matches!(
                decision.action,
                RecoveryAction::Blocked {
                    reason: BlockReason::AmbiguousInstructionDelivery { .. }
                }
            ),
            "nothing is blocked on an ambiguous delivery that is not there",
        );
    }

    // Continuation input (§5, SS-10).
    if let Some(instruction) = instruction {
        require(
            decision.resumes(),
            "an instruction only accompanies a resume",
        );
        require(
            instruction.identity().session_id == SESSION
                && instruction.recovery_generation() == GENERATION,
            "the instruction identity is the session and the generation",
        );
        require(
            instruction.attribution() == InstructionAttribution::SUPERVISOR,
            "the instruction is attributed to the system",
        );
        require(
            Some(instruction.cause()) == cause,
            "the instruction states the decision's cause",
        );
        require(
            instruction.restart_capture() == case.capture.as_ref(),
            "the instruction carries the capture summary exactly when the capture is not empty",
        );
        require(
            case.capability.wake == WakeBehavior::ResumeWithPrompt || case.capture.is_some(),
            "an instruction is sent only when the wake behavior needs one or the capture forces it",
        );
        require(
            case.capability.wake != WakeBehavior::AttachOnly,
            "an attach-only capability receives no instruction",
        );
        require(
            case.capability.prompt_transport != PromptTransport::Undeclared,
            "an instruction is selected only with a declared transport",
        );
        let text = render_recovery_instruction(instruction);
        let lower = text.to_lowercase();
        if instruction.template().template != RecoveryInstructionTemplate::ConfirmedOom {
            require(
                !lower.contains("memory") && !lower.contains("oom"),
                "no OOM wording without confirmed OOM evidence",
            );
        }
        if instruction.template().template == RecoveryInstructionTemplate::UnexpectedTermination {
            let body = text.replace(CAPTURE_TEXT, "").to_lowercase();
            require(
                CAUSE_WORDS.iter().all(|word| !body.contains(word)),
                "an unexpected termination names no cause",
            );
        }
        if let Some(capture) = &case.capture {
            require(
                text.contains(capture.text()),
                "the rendered text carries the summary",
            );
        }
    }
    if matches!(
        decision.action,
        RecoveryAction::AdoptSameEpoch { .. }
            | RecoveryAction::AdoptThroughUpgradeHandoff { .. }
            | RecoveryAction::ReconnectRemote { .. }
    ) {
        require(
            decision.continuation
                == ContinuationInput::None {
                    reason: NoInstructionReason::SurvivingExecution,
                },
            "a surviving execution is never prompted",
        );
    }
    // A required instruction is sent when the capability has a prompt
    // transport, and otherwise dropped and recorded while the session resumes
    // without it (SS-10 "No prompt transport", operator decision
    // 2026-12-05); it is never dropped silently.
    let dropped = decision.dropped_instruction.as_ref();
    let deliverable = case.capability.prompt_transport != PromptTransport::Undeclared;
    if decision.resumes() && cause.is_some() {
        let required =
            case.capability.wake == WakeBehavior::ResumeWithPrompt || case.capture.is_some();
        require(
            instruction.is_some() == (required && deliverable),
            "a resume carries the instruction exactly when it is required and has a transport",
        );
        require(
            dropped.is_some() == (required && !deliverable),
            "a required instruction without a transport is dropped and recorded",
        );
    }
    if let Some(dropped) = dropped {
        require(
            decision.resumes() && instruction.is_none(),
            "a drop accompanies a resume that sends nothing",
        );
        require(
            dropped.reason == InstructionDropReason::NoPromptTransport && !deliverable,
            "the drop's reason is the missing prompt transport",
        );
        require(
            Some(dropped.instruction.cause()) == cause
                && dropped.instruction.recovery_generation() == GENERATION
                && dropped.instruction.identity().session_id == SESSION
                && dropped.instruction.restart_capture() == case.capture.as_ref(),
            "the drop records the instruction that would have been selected",
        );
        let expected = if case.capability.wake == WakeBehavior::ResumeAwaitingInput {
            ContinuationInput::AwaitAuthorizedInput
        } else {
            ContinuationInput::None {
                reason: NoInstructionReason::NoPromptTransport,
            }
        };
        require(
            decision.continuation == expected,
            "a dropped instruction leaves the input the wake behavior sends without one",
        );
    }
    if decision.resumes() && case.capture.is_some() {
        require(
            instruction.is_some() || dropped.is_some(),
            "a non-empty capture is never silently dropped on a resume",
        );
    }
    // Delivery point (SS-10 "Delivery while awaiting input", operator
    // decision 2026-12-05): under ResumeAwaitingInput just before the next
    // authorized input, never at once; with the resume otherwise.
    if let ContinuationInput::SystemInstruction { delivery, .. } = &decision.continuation {
        let expected = if case.capability.wake == WakeBehavior::ResumeAwaitingInput {
            InstructionDeliveryPoint::BeforeNextAuthorizedInput
        } else {
            InstructionDeliveryPoint::WithResume
        };
        require(
            *delivery == expected,
            "an instruction is delivered at its wake behavior's point",
        );
    }
    out
}

/// The canonical cell of each §5 row: progressing, no claim, liveness
/// unknown, no capture, `ResumeWithPrompt`. A local strategy has no provider
/// report; a remote one reports its recorded session awaiting input.
fn expected_row(
    class: RecoveryEvidenceClass,
    remote: bool,
) -> (&'static str, Option<RecoveryCause>) {
    use RecoveryEvidenceClass as C;
    match (class, remote) {
        (C::CompletionProof, false) => {
            ("preserve_and_reconcile:completion_proof_not_accepted", None)
        }
        (C::CompletionProof, true) | (C::AuthorizedTerminalAction, _) => ("commit_terminal", None),
        (C::AwaitingInput | C::Suspended | C::ZeroExitWithoutProof, _) => ("keep_dormant", None),
        (C::SameEpochReconnect, _) => ("adopt_same_epoch", None),
        (C::PlannedUpgradeSurvivingExecution, _) => ("adopt_through_upgrade_handoff", None),
        (C::ProviderActiveRemoteIdentity, false) => {
            ("preserve_and_reconcile:remote_identity_mismatch", None)
        }
        (C::ProviderActiveRemoteIdentity | C::Ambiguous, true) => ("continue_remote", None),
        (C::Ambiguous, false) => ("preserve_and_reconcile:ambiguous", None),
        (C::HostBootIdentityChanged, r) => (resume(r), Some(RecoveryCause::SystemRestart)),
        (C::ConfirmedOom, r) => (resume(r), Some(RecoveryCause::ConfirmedOom)),
        (C::Crash, r) => (resume(r), Some(RecoveryCause::AgentCrash)),
        (C::VanishedProcess, r) => (resume(r), Some(RecoveryCause::UnexpectedTermination)),
        (C::PlannedMaintenanceCheckpoint, r) => {
            (resume(r), Some(RecoveryCause::PlannedMaintenance))
        }
        (C::ContinuationSourceFenced, _) => ("defer_to_continuation_operation", None),
        (C::StaleContinuationProof, _) => ("refuse_stale_continuation_proof", None),
    }
}

fn resume(remote: bool) -> &'static str {
    if remote {
        "continue_remote"
    } else {
        "fence_restore_resume"
    }
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[test]
fn test_session_supervision_decision_table_exhaustive() {
    let mut log = Log::new("test_session_supervision_decision_table_exhaustive");

    // Every capability the product varies: 2 strategies x 4 wakes x 4 transports.
    let capabilities: Vec<(bool, RecoveryCapability)> = [false, true]
        .into_iter()
        .flat_map(|remote| {
            WakeBehavior::ALL.into_iter().flat_map(move |wake| {
                TRANSPORTS
                    .into_iter()
                    .map(move |transport| (remote, capability(remote, wake, transport)))
            })
        })
        .collect();
    let reports = remote_reports();
    let mut actions: BTreeMap<String, usize> = BTreeMap::new();
    let mut templates: BTreeMap<String, usize> = BTreeMap::new();
    let mut inputs: BTreeMap<String, usize> = BTreeMap::new();
    let mut decisions = 0usize;
    let mut violation_count = 0usize;

    // --- 1. The full product --------------------------------------------
    for desired in DesiredProgress::ALL {
        for class in RecoveryEvidenceClass::ALL {
            let shape = EvidenceShape {
                class,
                epoch: EPOCH,
                ambiguity: AmbiguityKind::ExecutionLiveness,
                remote_id_matches: true,
            };
            let evidence = evidence(shape);
            for (remote, capability) in &capabilities {
                for report in &reports {
                    for liveness in ExecutionLiveness::ALL {
                        for capture in [None, Some(capture())] {
                            let case = Case {
                                shape,
                                evidence: evidence.clone(),
                                capability,
                                remote: *remote,
                                obligation: base_obligation(desired, capability),
                                observations: base_observations(liveness, report.clone()),
                                capture,
                            };
                            let decision = case.decide();
                            decisions += 1;
                            *actions.entry(action_name(&decision.action)).or_default() += 1;
                            let input = serde_json::to_value(&decision.continuation)
                                .expect("inputs serialize")["input"]
                                .as_str()
                                .unwrap_or("?")
                                .to_string();
                            *inputs.entry(input).or_default() += 1;
                            if let Some(instruction) = decision.instruction() {
                                *templates
                                    .entry(instruction.template().to_string())
                                    .or_default() += 1;
                            }
                            if decision.dropped_instruction.is_some() {
                                *inputs.entry("dropped_instruction".to_string()).or_default() += 1;
                            }
                            if let ContinuationInput::SystemInstruction { delivery, .. } =
                                &decision.continuation
                            {
                                *inputs.entry(format!("delivery:{delivery:?}")).or_default() += 1;
                            }
                            let found = violations(&case, &decision);
                            if !found.is_empty() {
                                violation_count += 1;
                                if violation_count <= 20 {
                                    log.line(format!(
                                        "violation {found:?} for {} -> {:?}",
                                        case.label(),
                                        decision
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let product = DesiredProgress::ALL.len()
        * RecoveryEvidenceClass::ALL.len()
        * capabilities.len()
        * reports.len()
        * ExecutionLiveness::ALL.len()
        * 2;
    log.line(format!(
        "product decisions={decisions} (expected {product})"
    ));
    log.line(format!("actions={actions:?}"));
    log.line(format!("inputs={inputs:?}"));
    log.line(format!("templates={templates:?}"));
    log.check(decisions == product, "the product decided every cell");
    log.check(
        violation_count == 0,
        format!("{violation_count} product cells violate an invariant"),
    );

    // Vacuity guard: every §5 action, every input kind and every template is
    // reached, so no invariant above held only because its premise never did.
    for action in [
        "already_terminal",
        "commit_terminal",
        "keep_dormant",
        "adopt_same_epoch",
        "adopt_through_upgrade_handoff",
        "reconnect_remote",
        "continue_remote",
        "fence_restore_resume",
        "preserve_and_reconcile:ambiguous",
        "preserve_and_reconcile:completion_proof_not_accepted",
        "preserve_and_reconcile:liveness_contradicts_evidence",
        "preserve_and_reconcile:remote_state_not_queried",
        "preserve_and_reconcile:remote_identity_mismatch",
        "blocked:remote_recovery_refused",
        "blocked:attach_only_cannot_restart",
        "held:capture_summary_without_recovery_cause",
        "defer_to_continuation_operation",
        "refuse_stale_continuation_proof",
    ] {
        log.check(
            actions.get(action).copied().unwrap_or(0) > 0,
            format!("the product reaches {action}"),
        );
    }
    for input in [
        "none",
        "await_authorized_input",
        "system_instruction",
        "dropped_instruction",
        "delivery:WithResume",
        "delivery:BeforeNextAuthorizedInput",
    ] {
        log.check(
            inputs.get(input).copied().unwrap_or(0) > 0,
            format!("the product selects input {input}"),
        );
    }
    for template in RecoveryInstructionTemplate::ALL {
        log.check(
            templates.keys().any(|key| key.starts_with(template.id())),
            format!("the product selects template {}", template.id()),
        );
    }

    // --- 2. The canonical cell of every §5 row, exactly ----------------------
    for remote in [false, true] {
        let transport = if remote {
            PromptTransport::ProtocolMessage
        } else {
            PromptTransport::Argv
        };
        let capability = capability(remote, WakeBehavior::ResumeWithPrompt, transport);
        for class in RecoveryEvidenceClass::ALL {
            let shape = EvidenceShape {
                class,
                epoch: EPOCH,
                ambiguity: AmbiguityKind::ExecutionLiveness,
                remote_id_matches: true,
            };
            let report = remote.then(|| RemoteStateReport::AwaitingInput {
                id: REMOTE_ID.to_string(),
            });
            let case = Case {
                shape,
                evidence: evidence(shape),
                capability: &capability,
                remote,
                obligation: base_obligation(DesiredProgress::Progressing, &capability),
                observations: base_observations(ExecutionLiveness::Unknown, report),
                capture: None,
            };
            let decision = case.decide();
            let (action, cause) = expected_row(class, remote);
            let row = format!("row {class:?} remote={remote}");
            log.line(format!("{row}: {:?}", decision));
            log.check(
                action_name(&decision.action) == action,
                format!(
                    "{row}: action {}, expected {action}",
                    action_name(&decision.action)
                ),
            );
            log.check(
                decision.cause() == cause,
                format!("{row}: cause {:?}, expected {cause:?}", decision.cause()),
            );
            // ResumeWithPrompt needs the cause's instruction on a resume, and
            // nothing else carries one.
            let template = cause.and_then(RecoveryInstructionTemplate::for_cause);
            log.check(
                decision.instruction().map(|instruction| instruction.template().template)
                    == template,
                format!(
                    "{row}: template {:?}",
                    decision.instruction().map(|i| i.template())
                ),
            );
        }
    }

    // --- 3. Negative control: the oracle rejects wrong decisions ------------
    // If the oracle accepted these, the product run above could not have
    // failed, whatever the machine decided.
    let local = capability(false, WakeBehavior::ResumeWithPrompt, PromptTransport::Argv);
    let crash_case = Case {
        shape: EvidenceShape {
            class: RecoveryEvidenceClass::Crash,
            epoch: EPOCH,
            ambiguity: AmbiguityKind::ExecutionLiveness,
            remote_id_matches: true,
        },
        evidence: evidence(EvidenceShape {
            class: RecoveryEvidenceClass::Crash,
            epoch: EPOCH,
            ambiguity: AmbiguityKind::ExecutionLiveness,
            remote_id_matches: true,
        }),
        capability: &local,
        remote: false,
        obligation: base_obligation(DesiredProgress::Progressing, &local),
        observations: base_observations(ExecutionLiveness::Gone, None),
        capture: Some(capture()),
    };
    let right = crash_case.decide();
    log.check(
        violations(&crash_case, &right).is_empty(),
        "the real crash decision passes",
    );
    let tampered: Vec<(&str, RecoveryDecision)> = vec![
        (
            "a crash committed as terminal",
            RecoveryDecision {
                action: RecoveryAction::CommitTerminal {
                    basis: ah_session_supervision::TerminalBasis::CompletionProof,
                    confirm_execution_stopped: false,
                },
                continuation: ContinuationInput::None {
                    reason: NoInstructionReason::ObligationTerminal,
                },
                next_desired: DesiredProgress::Terminal,
                dropped_instruction: None,
            },
        ),
        (
            "a crash resumed without the capture's instruction",
            RecoveryDecision {
                continuation: ContinuationInput::None {
                    reason: NoInstructionReason::WakeBehaviorSendsNone {
                        wake: WakeBehavior::ResumeWithPrompt,
                    },
                },
                ..right.clone()
            },
        ),
        (
            "a crash recovered as an OOM",
            RecoveryDecision {
                action: RecoveryAction::FenceRestoreResume {
                    cause: RecoveryCause::ConfirmedOom,
                    apply_resource_policy: true,
                    not_before_ms: None,
                },
                ..right.clone()
            },
        ),
        (
            "a blocked crash that closes the obligation",
            RecoveryDecision {
                action: RecoveryAction::Blocked {
                    reason: ah_session_supervision::BlockReason::AttachOnlyCannotRestart,
                },
                continuation: ContinuationInput::None {
                    reason: NoInstructionReason::NothingResumed,
                },
                next_desired: DesiredProgress::Terminal,
                dropped_instruction: None,
            },
        ),
    ];
    for (what, decision) in &tampered {
        let found = violations(&crash_case, decision);
        log.line(format!("negative control {what}: {found:?}"));
        log.check(!found.is_empty(), format!("the oracle rejects {what}"));
    }
    let mut ambiguous_case = crash_case.clone();
    ambiguous_case.shape.class = RecoveryEvidenceClass::Ambiguous;
    ambiguous_case.evidence = evidence(ambiguous_case.shape);
    ambiguous_case.observations.liveness = ExecutionLiveness::Unknown;
    log.check(
        !violations(&ambiguous_case, &right).is_empty(),
        "the oracle rejects a replacement of an execution of ambiguous liveness",
    );
    let mut dormant_case = crash_case.clone();
    dormant_case.obligation.desired = DesiredProgress::AwaitingInput;
    log.check(
        !violations(&dormant_case, &right).is_empty(),
        "the oracle rejects a recovery prompt to a session awaiting input",
    );
    // The races of a continuation operation (§5 "Transition and fork
    // evidence"): the oracle rejects recovering a fenced source generation
    // (the crash decision, with its instruction), committing a stale proof,
    // and deferring a crash to an operation that does not own the session.
    let mut fenced_case = crash_case.clone();
    fenced_case.shape.class = RecoveryEvidenceClass::ContinuationSourceFenced;
    fenced_case.evidence = evidence(fenced_case.shape);
    log.check(
        !violations(&fenced_case, &right).is_empty(),
        "the oracle rejects recovering a fenced source generation",
    );
    let mut stale_case = crash_case.clone();
    stale_case.shape.class = RecoveryEvidenceClass::StaleContinuationProof;
    stale_case.evidence = evidence(stale_case.shape);
    log.check(
        !violations(&stale_case, &tampered[0].1).is_empty(),
        "the oracle rejects committing a stale continuation proof",
    );
    let deferred_crash = RecoveryDecision {
        action: RecoveryAction::DeferToContinuationOperation {
            operation_id: OPERATION_ID.to_string(),
            fenced_execution_epoch: EPOCH,
        },
        continuation: ContinuationInput::None {
            reason: NoInstructionReason::ContinuationOperationOwnsSession,
        },
        next_desired: DesiredProgress::Progressing,
        dropped_instruction: None,
    };
    log.check(
        !violations(&crash_case, &deferred_crash).is_empty(),
        "the oracle rejects deferring a crash to a continuation operation",
    );
    // SS-10 (operator decisions 2026-12-05): the oracle rejects a resume that
    // drops a required instruction without recording it, and a
    // capture-forced instruction under ResumeAwaitingInput delivered with the
    // resume instead of before the next authorized input.
    let undeclared = capability(
        false,
        WakeBehavior::ResumeWithPrompt,
        PromptTransport::Undeclared,
    );
    let mut undeclared_case = crash_case.clone();
    undeclared_case.capability = &undeclared;
    let silent_drop = RecoveryDecision {
        continuation: ContinuationInput::None {
            reason: NoInstructionReason::NoPromptTransport,
        },
        dropped_instruction: None,
        ..right.clone()
    };
    log.check(
        violations(&undeclared_case, &undeclared_case.decide()).is_empty()
            && !violations(&undeclared_case, &silent_drop).is_empty(),
        "the oracle rejects a silent drop of a required instruction",
    );
    let awaiting = capability(
        false,
        WakeBehavior::ResumeAwaitingInput,
        PromptTransport::Argv,
    );
    let mut awaiting_case = crash_case.clone();
    awaiting_case.capability = &awaiting;
    let mut delivered_at_once = awaiting_case.decide();
    if let ContinuationInput::SystemInstruction { delivery, .. } =
        &mut delivered_at_once.continuation
    {
        *delivery = InstructionDeliveryPoint::WithResume;
    }
    log.check(
        violations(&awaiting_case, &awaiting_case.decide()).is_empty()
            && !violations(&awaiting_case, &delivered_at_once).is_empty(),
        "the oracle rejects delivering a capture-forced instruction at once while awaiting input",
    );

    // --- 4. Property test over the injected observations -------------------
    let strategy = (
        (
            0..DesiredProgress::ALL.len(),
            0..RecoveryEvidenceClass::ALL.len(),
            any::<bool>(),
            0..WakeBehavior::ALL.len(),
            0..TRANSPORTS.len(),
            any::<bool>(),
            0..8usize,
            0..3usize,
        ),
        (
            0..ExecutionLiveness::ALL.len(),
            any::<bool>(),
            0..20_000u64,
            proptest::option::of(0..20_000u64),
            0..20_000u64,
            0..4usize,
            0..4usize,
            0..3u64,
        ),
        (
            0..3u64,
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            0..4u64,
        ),
    );
    // A deterministic generator: the vacuity guard below names outcomes some
    // of which only a few percent of the cases reach, and a random seed would
    // make it flaky. Failures are not persisted into the source tree.
    let config = Config {
        cases: 4096,
        failure_persistence: None,
        ..Config::default()
    };
    let rng = TestRng::deterministic_rng(config.rng_algorithm);
    let mut runner = TestRunner::new_with_rng(config, rng);
    let proptest_cases = std::cell::Cell::new(0usize);
    let proptest_outcomes: std::cell::RefCell<BTreeMap<String, usize>> =
        std::cell::RefCell::new(BTreeMap::new());
    let outcome = runner.run(
        &strategy,
        |(
            (desired, class, request_ambiguity, wake, transport, remote, report, identity),
            (liveness, with_capture, now, backoff, salvage, boot, claim, claim_delta),
            (epoch_delta, committed, input_after, remote_id_matches, ambiguous),
        )| {
            proptest_cases.set(proptest_cases.get() + 1);
            let capability = capability(remote, WakeBehavior::ALL[wake], TRANSPORTS[transport]);
            let shape = EvidenceShape {
                class: RecoveryEvidenceClass::ALL[class],
                epoch: EPOCH + epoch_delta - 1,
                ambiguity: if request_ambiguity {
                    AmbiguityKind::RequestOutcome
                } else {
                    AmbiguityKind::ExecutionLiveness
                },
                remote_id_matches,
            };
            let mut obligation = base_obligation(DesiredProgress::ALL[desired], &capability);
            obligation.recorded_remote_identity = match identity {
                0 => obligation.recorded_remote_identity,
                1 => None,
                _ => Some(RecordedRemoteIdentity {
                    kind: capability.identity.kind,
                    id: "remote-other".to_string(),
                }),
            };
            obligation.open_claim = match claim {
                0 => None,
                held => Some(OpenRecoveryClaim {
                    claim_epoch: EPOCH + claim_delta,
                    lease_expires_at_ms: if held == 3 { now } else { now + 1 },
                    held_by_this_supervisor: held == 1,
                }),
            };
            let mut observations = base_observations(
                ExecutionLiveness::ALL[liveness],
                remote_reports()[report].clone(),
            );
            observations.now_ms = now;
            observations.backoff_not_before_ms = backoff;
            observations.salvage_ends_at_ms = salvage;
            observations.boot = match boot {
                0 => None,
                1 => Some(BootObservation {
                    recorded_boot_id: "boot-a".to_string(),
                    current_boot_id: "boot-a".to_string(),
                }),
                2 => Some(BootObservation {
                    recorded_boot_id: "boot-a".to_string(),
                    current_boot_id: "boot-b".to_string(),
                }),
                _ => Some(BootObservation {
                    recorded_boot_id: "boot-a".to_string(),
                    current_boot_id: String::new(),
                }),
            };
            if !committed {
                observations.committed_maintenance_ids.clear();
            }
            observations.input_accepted_after_evidence = input_after;
            // One case in four has an earlier generation whose instruction
            // was reconciled as ambiguous (SS-12).
            observations.ambiguous_instruction_generation =
                (ambiguous == 3).then_some(GENERATION - 1);
            let case = Case {
                shape,
                evidence: evidence(shape),
                capability: &capability,
                remote,
                obligation,
                observations,
                capture: with_capture.then(capture),
            };
            let decision = case.decide();
            prop_assert_eq!(&decision, &case.decide(), "the decision is deterministic");
            let mut outcome = action_name(&decision.action);
            if let RecoveryAction::FenceRestoreResume {
                cause,
                not_before_ms,
                ..
            } = &decision.action
            {
                outcome.push_str(&format!(
                    ":{cause:?}:{}",
                    if not_before_ms.is_some() {
                        "deferred"
                    } else {
                        "now"
                    }
                ));
            }
            *proptest_outcomes.borrow_mut().entry(outcome).or_default() += 1;
            let found = violations(&case, &decision);
            prop_assert!(
                found.is_empty(),
                "{:?} for {} -> {:?}",
                found,
                case.label(),
                decision
            );
            Ok(())
        },
    );
    log.line(format!("property cases={}", proptest_cases.get()));
    let proptest_outcomes = proptest_outcomes.into_inner();
    log.line(format!("property outcomes={proptest_outcomes:?}"));
    // Vacuity guard of the property test: the observations it varies reach
    // the outcomes only they can produce.
    for outcome in [
        "preserve_and_reconcile:stale_terminal_evidence",
        "preserve_and_reconcile:stale_epoch_execution",
        "preserve_and_reconcile:recovery_claim_held",
        "fence_restore_resume:SystemRestart:now",
        "fence_restore_resume:UnexpectedTermination:deferred",
        "fence_restore_resume:AgentCrash:deferred",
        "commit_terminal",
        "blocked:ambiguous_instruction_delivery",
    ] {
        log.check(
            proptest_outcomes
                .iter()
                .any(|(name, count)| name.starts_with(outcome) && *count > 0),
            format!("the property test reaches {outcome}"),
        );
    }
    match outcome {
        Ok(()) => log.check(
            proptest_cases.get() >= 4096,
            format!("the property test ran {} cases", proptest_cases.get()),
        ),
        Err(error) => log.check(false, format!("property test: {error}")),
    }
    log.finish();
}
