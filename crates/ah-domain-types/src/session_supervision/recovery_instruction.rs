// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable recovery instruction of Agent Session Supervision §5 (SS-10).
//!
//! A recovery instruction is the one system-authored message AH may send to
//! a resumed agent for a recovery generation. It is a record of facts, not of
//! text: the template that renders it (an id and a version), the
//! [`RecoveryEvidence`] that proved its cause, the generation it belongs to,
//! the system participant that authored it, and the summary of the restart
//! capture when that capture was not empty. The text an agent receives is
//! rendered from these fields (`ah-session-supervision`'s
//! `render_recovery_instruction`), so agent-specific phrasing may change while
//! the facts and the attribution stay fixed (§5).
//!
//! Three rules of §5 are enforced by construction here, and again when a
//! stored instruction is deserialized:
//!
//! - **The cause comes from the evidence.** An instruction carries a
//!   [`RecoveryEvidence`] whose [`RecoveryEvidence::recovery_cause`] selects its
//!   template, so OOM wording ([`RecoveryInstructionTemplate::ConfirmedOom`])
//!   exists only with confirmed OOM evidence, maintenance wording only with a
//!   committed maintenance intent or checkpoint event, and evidence that proves
//!   no cause (a zero exit, ambiguous liveness, a surviving execution) carries
//!   no instruction at all.
//! - **One instruction per generation.** [`RecoveryInstructionIdentity`] is the
//!   session and the recovery generation, nothing else, so a second instruction
//!   for the same generation has the same identity.
//! - **System attribution.** [`InstructionAttribution`] has no variant for a
//!   person, a manager or anonymous input.
//!
//! Persisting the instruction before delivery, consuming it at most once and
//! reconciling an ambiguous delivery (§5 SS-12) happen in the obligation
//! store; this module defines the record it persists, and
//! [`super::InstructionDeliveryState`] what became of it.

use serde::{Deserialize, Serialize};
use std::fmt;

use super::{RecoveryCause, RecoveryEvidence};

/// The five default semantic templates of §5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryInstructionTemplate {
    /// The host restarted, so the local execution could not survive.
    SystemRestart,
    /// Authoritative evidence proved an OOM kill.
    ConfirmedOom,
    /// A crash signal, panic evidence or an abnormal exit status.
    AgentCrash,
    /// The execution ended and nothing stronger says why.
    UnexpectedTermination,
    /// A committed maintenance intent or checkpoint stopped the execution.
    PlannedMaintenance,
}

impl RecoveryInstructionTemplate {
    pub const ALL: [Self; 5] = [
        Self::SystemRestart,
        Self::ConfirmedOom,
        Self::AgentCrash,
        Self::UnexpectedTermination,
        Self::PlannedMaintenance,
    ];

    /// The stable template id. It never changes; a change of wording is a new
    /// [`RecoveryInstructionTemplateRef::version`].
    pub fn id(self) -> &'static str {
        match self {
            Self::SystemRestart => "ah.recovery.system-restart",
            Self::ConfirmedOom => "ah.recovery.confirmed-oom",
            Self::AgentCrash => "ah.recovery.agent-crash",
            Self::UnexpectedTermination => "ah.recovery.unexpected-termination",
            Self::PlannedMaintenance => "ah.recovery.planned-maintenance",
        }
    }

    /// The template of a recovery cause, for the five causes §5's
    /// classification proves. The other causes of the vocabulary (runner,
    /// supervisor, executor or provider loss, a partition, a hot upgrade) are
    /// not proven by any §5 evidence class and have no template.
    pub fn for_cause(cause: RecoveryCause) -> Option<Self> {
        match cause {
            RecoveryCause::SystemRestart => Some(Self::SystemRestart),
            RecoveryCause::ConfirmedOom => Some(Self::ConfirmedOom),
            RecoveryCause::AgentCrash => Some(Self::AgentCrash),
            RecoveryCause::UnexpectedTermination => Some(Self::UnexpectedTermination),
            RecoveryCause::PlannedMaintenance => Some(Self::PlannedMaintenance),
            RecoveryCause::RunnerLoss
            | RecoveryCause::SupervisorRestart
            | RecoveryCause::ExecutorLoss
            | RecoveryCause::NetworkPartition
            | RecoveryCause::ProviderDisconnect
            | RecoveryCause::HotUpgrade => None,
        }
    }

    /// The cause this template states.
    pub fn cause(self) -> RecoveryCause {
        match self {
            Self::SystemRestart => RecoveryCause::SystemRestart,
            Self::ConfirmedOom => RecoveryCause::ConfirmedOom,
            Self::AgentCrash => RecoveryCause::AgentCrash,
            Self::UnexpectedTermination => RecoveryCause::UnexpectedTermination,
            Self::PlannedMaintenance => RecoveryCause::PlannedMaintenance,
        }
    }
}

/// The template version this build renders. Every template is at this
/// version; a stored instruction of another version is refused rather than
/// rendered with wording it was not recorded with.
pub const RECOVERY_INSTRUCTION_TEMPLATE_VERSION: u32 = 1;

/// A template and the version of its wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryInstructionTemplateRef {
    pub template: RecoveryInstructionTemplate,
    pub version: u32,
}

impl fmt::Display for RecoveryInstructionTemplateRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/v{}", self.template.id(), self.version)
    }
}

/// The stable identity of the one recovery instruction of a recovery
/// generation (§5: "at most one AH recovery instruction per generation").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryInstructionIdentity {
    pub session_id: String,
    pub recovery_generation: u64,
}

impl RecoveryInstructionIdentity {
    /// `ah-recovery-instruction:<session id>:g<generation>`: the id under
    /// which the instruction is persisted, delivered and reconciled.
    pub fn instruction_id(&self) -> String {
        format!(
            "ah-recovery-instruction:{}:g{}",
            self.session_id, self.recovery_generation
        )
    }
}

/// The part of the system that authored an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemComponent {
    /// The session supervisor's recovery (§4, §5).
    SessionSupervisor,
}

/// Who an instruction is attributed to. There is deliberately no variant for
/// a person, a manager or anonymous input: a recovery instruction is never
/// presented as user input (§5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "participant", rename_all = "snake_case")]
pub enum InstructionAttribution {
    AgentHarborSystem { component: SystemComponent },
}

impl InstructionAttribution {
    /// The supervisor's attribution.
    pub const SUPERVISOR: Self = Self::AgentHarborSystem {
        component: SystemComponent::SessionSupervisor,
    };
}

/// The resume summary's size cap (Live-Upgrades.md § The resume summary).
pub const RESTART_CAPTURE_SUMMARY_MAX_BYTES: usize = 2048;

/// The short, machine-generated summary of a non-empty restart capture
/// (Live-Upgrades.md § The restart capture, § The resume summary; LU-AREQ9),
/// as the recovery instruction carries it. The capture itself is the
/// `session.restart.capture` event of `ah-agent-activity`, and the summary is
/// rendered from the redacted capture by Live Upgrades; this record only
/// names the capture event and holds the rendered text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "UncheckedRestartCaptureSummary")]
#[serde(rename_all = "camelCase")]
pub struct RestartCaptureSummary {
    capture_event_id: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UncheckedRestartCaptureSummary {
    capture_event_id: String,
    text: String,
}

impl TryFrom<UncheckedRestartCaptureSummary> for RestartCaptureSummary {
    type Error = RecoveryInstructionError;

    fn try_from(value: UncheckedRestartCaptureSummary) -> Result<Self, Self::Error> {
        Self::new(value.capture_event_id, value.text)
    }
}

impl RestartCaptureSummary {
    /// A summary of the capture event `capture_event_id`. The text must not be
    /// empty (an empty capture sends no instruction and has no summary) and
    /// must respect the 2 KiB cap.
    pub fn new(
        capture_event_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<Self, RecoveryInstructionError> {
        let summary = Self {
            capture_event_id: capture_event_id.into(),
            text: text.into(),
        };
        if summary.capture_event_id.trim().is_empty() {
            return Err(RecoveryInstructionError::EmptyField("capture_event_id"));
        }
        if summary.text.trim().is_empty() {
            return Err(RecoveryInstructionError::EmptyField("restart_capture.text"));
        }
        if summary.text.len() > RESTART_CAPTURE_SUMMARY_MAX_BYTES {
            return Err(RecoveryInstructionError::CaptureSummaryTooLong(
                summary.text.len(),
            ));
        }
        Ok(summary)
    }

    pub fn capture_event_id(&self) -> &str {
        &self.capture_event_id
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// A recovery instruction that does not satisfy §5.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryInstructionError {
    #[error("recovery instruction field `{0}` must not be empty")]
    EmptyField(&'static str),
    #[error("the evidence ({0:?}) proves no recovery cause, so it carries no instruction")]
    NoRecoveryCause(super::RecoveryEvidenceClass),
    #[error("the cause {0:?} has no recovery instruction template")]
    NoTemplate(RecoveryCause),
    #[error("template {recorded} does not state the evidence's cause {cause:?}")]
    TemplateCauseMismatch {
        recorded: RecoveryInstructionTemplateRef,
        cause: RecoveryCause,
    },
    #[error("template version {0} is not the version this build renders")]
    UnknownTemplateVersion(u32),
    #[error("the restart capture summary is {0} bytes, over the 2 KiB cap")]
    CaptureSummaryTooLong(usize),
}

/// One durable recovery instruction (§5, SS-10). Validated when built and
/// when deserialized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedRecoveryInstruction")]
#[serde(rename_all = "camelCase")]
pub struct RecoveryInstruction {
    identity: RecoveryInstructionIdentity,
    template: RecoveryInstructionTemplateRef,
    evidence: RecoveryEvidence,
    attribution: InstructionAttribution,
    restart_capture: Option<RestartCaptureSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UncheckedRecoveryInstruction {
    identity: RecoveryInstructionIdentity,
    template: RecoveryInstructionTemplateRef,
    evidence: RecoveryEvidence,
    attribution: InstructionAttribution,
    restart_capture: Option<RestartCaptureSummary>,
}

impl TryFrom<UncheckedRecoveryInstruction> for RecoveryInstruction {
    type Error = RecoveryInstructionError;

    fn try_from(value: UncheckedRecoveryInstruction) -> Result<Self, Self::Error> {
        let instruction = Self {
            identity: value.identity,
            template: value.template,
            evidence: value.evidence,
            attribution: value.attribution,
            restart_capture: value.restart_capture,
        };
        instruction.validate()?;
        Ok(instruction)
    }
}

impl RecoveryInstruction {
    /// The instruction of `identity`'s generation for `evidence`, at the
    /// current template version, attributed to the session supervisor. The
    /// template is the one of the evidence's cause; evidence that proves no
    /// cause is refused.
    pub fn new(
        identity: RecoveryInstructionIdentity,
        evidence: RecoveryEvidence,
        restart_capture: Option<RestartCaptureSummary>,
    ) -> Result<Self, RecoveryInstructionError> {
        let cause = evidence
            .recovery_cause()
            .ok_or(RecoveryInstructionError::NoRecoveryCause(evidence.class()))?;
        let template = RecoveryInstructionTemplate::for_cause(cause)
            .ok_or(RecoveryInstructionError::NoTemplate(cause))?;
        let instruction = Self {
            identity,
            template: RecoveryInstructionTemplateRef {
                template,
                version: RECOVERY_INSTRUCTION_TEMPLATE_VERSION,
            },
            evidence,
            attribution: InstructionAttribution::SUPERVISOR,
            restart_capture,
        };
        instruction.validate()?;
        Ok(instruction)
    }

    fn validate(&self) -> Result<(), RecoveryInstructionError> {
        if self.identity.session_id.trim().is_empty() {
            return Err(RecoveryInstructionError::EmptyField("identity.session_id"));
        }
        if self.template.version != RECOVERY_INSTRUCTION_TEMPLATE_VERSION {
            return Err(RecoveryInstructionError::UnknownTemplateVersion(
                self.template.version,
            ));
        }
        let cause = self.evidence.recovery_cause().ok_or(
            RecoveryInstructionError::NoRecoveryCause(self.evidence.class()),
        )?;
        if RecoveryInstructionTemplate::for_cause(cause) != Some(self.template.template) {
            return Err(RecoveryInstructionError::TemplateCauseMismatch {
                recorded: self.template,
                cause,
            });
        }
        Ok(())
    }

    pub fn identity(&self) -> &RecoveryInstructionIdentity {
        &self.identity
    }

    pub fn template(&self) -> RecoveryInstructionTemplateRef {
        self.template
    }

    /// The cause the instruction states: always the evidence's.
    pub fn cause(&self) -> RecoveryCause {
        self.template.template.cause()
    }

    pub fn recovery_generation(&self) -> u64 {
        self.identity.recovery_generation
    }

    pub fn evidence(&self) -> &RecoveryEvidence {
        &self.evidence
    }

    pub fn attribution(&self) -> InstructionAttribution {
        self.attribution
    }

    pub fn restart_capture(&self) -> Option<&RestartCaptureSummary> {
        self.restart_capture.as_ref()
    }
}

/// Why a required recovery instruction was not sent (§5 SS-10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionDropReason {
    /// The capability declares no prompt transport, so the instruction has
    /// no way to reach the agent (SS-10 "No prompt transport", operator
    /// decision 2026-12-05).
    NoPromptTransport,
}

/// A required recovery instruction the supervisor did not send, and why
/// (§5 SS-10 "No prompt transport"). The session is resumed without it, and
/// this record (the instruction that would have been selected: its template,
/// cause and capture summary, and the reason) is recorded as evidence of the
/// session before the resume (§5 "Persistence"), so the missing instruction
/// stays visible. Its instruction is validated when built and when read, as
/// every instruction is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DroppedRecoveryInstruction {
    pub instruction: RecoveryInstruction,
    pub reason: InstructionDropReason,
}

#[cfg(test)]
mod tests {
    use super::super::{
        CrashEvidence, OomEvidenceSource, ProcessTermination, RecoveryEvidenceRecord,
        TerminationSignal,
    };
    use super::*;

    fn identity() -> RecoveryInstructionIdentity {
        RecoveryInstructionIdentity {
            session_id: "session-1".to_string(),
            recovery_generation: 3,
        }
    }

    fn evidence(record: RecoveryEvidenceRecord) -> RecoveryEvidence {
        RecoveryEvidence::new(record).expect("valid evidence")
    }

    #[test]
    fn the_template_is_the_evidence_cause_and_survives_a_round_trip() {
        let oom = evidence(RecoveryEvidenceRecord::ConfirmedOom {
            source: OomEvidenceSource::SystemdServiceResult {
                unit: "ah-session.scope".to_string(),
                result: "oom-kill".to_string(),
            },
            pid: Some(7),
            termination: Some(ProcessTermination::Signaled {
                signal: TerminationSignal::Kill,
                core_dumped: false,
            }),
        });
        let instruction = RecoveryInstruction::new(identity(), oom, None).expect("instruction");
        assert_eq!(
            instruction.template().template,
            RecoveryInstructionTemplate::ConfirmedOom
        );
        assert_eq!(instruction.cause(), RecoveryCause::ConfirmedOom);
        assert_eq!(
            instruction.attribution(),
            InstructionAttribution::SUPERVISOR
        );
        assert_eq!(
            instruction.identity().instruction_id(),
            "ah-recovery-instruction:session-1:g3"
        );
        let json = serde_json::to_string(&instruction).expect("serialize");
        let back: RecoveryInstruction = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, instruction);
    }

    #[test]
    fn a_stored_instruction_whose_template_disagrees_with_its_evidence_is_refused() {
        let crash = evidence(RecoveryEvidenceRecord::Crash {
            crash: CrashEvidence::AbnormalExit { code: 2 },
        });
        let instruction = RecoveryInstruction::new(identity(), crash, None).expect("instruction");
        let mut value = serde_json::to_value(&instruction).expect("serialize");
        value["template"]["template"] = serde_json::json!("confirmed_oom");
        let error = serde_json::from_value::<RecoveryInstruction>(value.clone())
            .expect_err("an OOM template over crash evidence is refused");
        assert!(error.to_string().contains("does not state the evidence's cause"));
        value["template"]["template"] = serde_json::json!("agent_crash");
        value["template"]["version"] = serde_json::json!(2);
        assert!(serde_json::from_value::<RecoveryInstruction>(value).is_err());
    }

    #[test]
    fn evidence_without_a_cause_carries_no_instruction() {
        let zero = evidence(RecoveryEvidenceRecord::ZeroExitWithoutProof {
            termination: ProcessTermination::Exited { code: 0 },
        });
        assert_eq!(
            RecoveryInstruction::new(identity(), zero, None),
            Err(RecoveryInstructionError::NoRecoveryCause(
                super::super::RecoveryEvidenceClass::ZeroExitWithoutProof
            ))
        );
    }

    #[test]
    fn a_capture_summary_is_non_empty_and_capped() {
        assert!(RestartCaptureSummary::new("event-1", " ").is_err());
        assert!(RestartCaptureSummary::new("", "x").is_err());
        assert!(RestartCaptureSummary::new("event-1", "x".repeat(2049)).is_err());
        let summary = RestartCaptureSummary::new("event-1", "x".repeat(2048)).expect("at the cap");
        let json = serde_json::to_string(&summary).expect("serialize");
        assert_eq!(
            serde_json::from_str::<RestartCaptureSummary>(&json).expect("deserialize"),
            summary
        );
        let too_long = serde_json::json!({"captureEventId": "e", "text": "y".repeat(3000)});
        assert!(serde_json::from_value::<RestartCaptureSummary>(too_long).is_err());
    }
}
