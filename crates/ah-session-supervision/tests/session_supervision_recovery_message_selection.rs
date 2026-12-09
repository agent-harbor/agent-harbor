// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §5, M3 verification entry
//! `test_session_supervision_recovery_message_selection`: crash, confirmed
//! OOM, host reboot, planned maintenance and generic loss select the right
//! durable system instruction; attach-only and native-auto-continue select
//! none; a non-empty restart capture forces the generation's one instruction
//! and travels in it; OOM wording needs confirmed OOM evidence; a process
//! change alone never causes prompt injection; an exit 0 without a completion
//! proof waits for the manager (SS-15) and an earlier generation's ambiguous
//! delivery blocks the next generation (SS-12), both selecting nothing.
//!
//! Real boundaries: the capabilities are the registry's own entries
//! (`registry()`), unmodified wherever the registry has an entry with the
//! behavior under test: Claude native (`ResumeWithPrompt`, argv), Copilot
//! native (terminal input), the Codex app server (protocol message), Cloud
//! Codex (`AttachOnly`, remote) and Amp (`ResumeWithPrompt` with no declared
//! transport, remote). The terminations are the operating system's reports
//! for processes this test started (a `sleep` it killed with `SIGKILL`, a
//! shell that raised `SIGSEGV`, shells that exited 3 and 0), classified by the
//! production `classify_termination`.
//!
//! Not real, and why: the registry uses only `AttachOnly` and
//! `ResumeWithPrompt` (the test asserts so), so `NativeAutoContinue`,
//! `ResumeAwaitingInput` and a local entry without a prompt transport are the
//! Claude native entry with that one field substituted. Time, boot identity,
//! liveness, the provider's state and the OOM source are injected values, as
//! §13 allows for this kind of test; the OOM source's producers are the
//! production OOM evidence collection, which milestones M4, M4w and M4m own
//! and which does not exist yet. The restart capture summary is a fixed text: its renderer is Live
//! Upgrades' (LU-M6) and does not exist yet.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::session_supervision::{
    AmbiguityKind, DesiredProgress, DroppedRecoveryInstruction, InstructionAttribution,
    InstructionDropReason, OomEvidenceSource, ProcessTermination, RecoveryCause, RecoveryEvidence,
    RecoveryEvidenceRecord, RecoveryInstruction, RecoveryInstructionTemplate,
    RestartCaptureSummary, TerminalObservation, TerminationObservation, WakeBehavior,
    classify_termination,
};
use ah_domain_types::{AgentSoftware, BlockedRecoveryKind};
use ah_recovery_capability::{
    Backend, PromptTransport, RecordedRemoteIdentity, RecoveryCapability, RemoteStateReport,
    registry,
};
use ah_session_supervision::recovery_decision::InstructionDeliveryPoint;
use ah_session_supervision::{
    BlockReason, BootObservation, ContinuationInput, ExecutionLiveness, NoInstructionReason,
    ObligationSnapshot, RecoveryAction, RecoveryDecision, RecoveryDecisionInput,
    SupervisionObservations, decide_recovery, render_recovery_instruction,
};

const SESSION: &str = "session-message-selection";
const EPOCH: u64 = 9;
const GENERATION: u64 = 4;
const REMOTE_ID: &str = "job-1";
const CHECKPOINT: &str = "maintenance-checkpoint-7";
const NOW: u64 = 50_000;
const CAPTURE_TEXT: &str = "[Agent Harbor] Running when it stopped, now gone:\n- watcher \
                            (Monitor): until grep -q done log; do sleep 5; done (started \
                            10:03)\nRe-arm what you still need.";

/// The unique log of one test run (as in the other supervision tests).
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
        self.lines.push(format!("{} {what}", if ok { "ok" } else { "FAIL" }));
        if !ok {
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

fn entry(software: AgentSoftware, backend: Backend) -> &'static RecoveryCapability {
    registry()
        .entries()
        .iter()
        .find(|entry| entry.key.software == software && entry.key.backend == backend)
        .unwrap_or_else(|| panic!("the registry classifies {software:?} {backend:?}"))
}

/// Run `program args`, a child of this test, and return how it ended.
fn terminated(program: &str, args: &[&str]) -> ProcessTermination {
    let status = Command::new(program)
        .args(args)
        .status()
        .unwrap_or_else(|error| panic!("run {program}: {error}"));
    ProcessTermination::from_exit_status(status).expect("a reaped child has a status")
}

/// Start `sleep`, kill exactly that child with `SIGKILL`, and return its pid
/// and how the kernel reported its end.
fn killed_sleep() -> (u32, ProcessTermination) {
    let mut child = Command::new("sleep").arg("30").spawn().expect("start sleep");
    let pid = child.id();
    child.kill().expect("kill the sleep this test started");
    let status = child.wait().expect("reap the killed sleep");
    (
        pid,
        ProcessTermination::from_exit_status(status).expect("a reaped child has a status"),
    )
}

fn classified(
    pid: Option<u32>,
    termination: Option<ProcessTermination>,
    oom_evidence: Vec<OomEvidenceSource>,
) -> RecoveryEvidence {
    classify_termination(&TerminationObservation {
        pid,
        termination,
        oom_evidence,
        panic: None,
    })
}

fn obligation(capability: &RecoveryCapability) -> ObligationSnapshot {
    ObligationSnapshot {
        session_id: SESSION.to_string(),
        desired: DesiredProgress::Progressing,
        current_execution_epoch: EPOCH,
        recovery_generation: GENERATION,
        open_claim: None,
        recorded_remote_identity: Some(RecordedRemoteIdentity {
            kind: capability.identity.kind,
            id: REMOTE_ID.to_string(),
        }),
    }
}

fn observations() -> SupervisionObservations {
    SupervisionObservations {
        now_ms: NOW,
        backoff_not_before_ms: None,
        salvage_ends_at_ms: NOW - 1,
        boot: None,
        liveness: ExecutionLiveness::Gone,
        remote_state: None,
        committed_maintenance_ids: vec![CHECKPOINT.to_string()],
        input_accepted_after_evidence: false,
        ambiguous_instruction_generation: None,
    }
}

fn capture() -> RestartCaptureSummary {
    RestartCaptureSummary::new("capture-event-3", CAPTURE_TEXT).expect("valid summary")
}

fn decide(
    capability: &RecoveryCapability,
    evidence: &RecoveryEvidence,
    observations: &SupervisionObservations,
    capture: Option<&RestartCaptureSummary>,
) -> RecoveryDecision {
    decide_recovery(RecoveryDecisionInput {
        obligation: &obligation(capability),
        evidence,
        observations,
        capability,
        restart_capture: capture,
    })
}

/// Words that name a cause; each template may use only its own.
fn names_oom(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("memory") || lower.contains("oom")
}

/// Check one decision that must select `template` for `cause`, and return
/// the instruction's rendered text.
fn expect_instruction(
    log: &mut Log,
    case: &str,
    decision: &RecoveryDecision,
    template: RecoveryInstructionTemplate,
    transport: PromptTransport,
    capture: Option<&RestartCaptureSummary>,
) -> String {
    log.line(format!("{case}: {decision:?}"));
    log.check(
        decision.cause() == Some(template.cause()),
        format!(
            "{case}: cause {:?}, expected {:?}",
            decision.cause(),
            template.cause()
        ),
    );
    let ContinuationInput::SystemInstruction {
        instruction,
        transport: selected,
        ..
    } = &decision.continuation
    else {
        log.check(false, format!("{case}: no system instruction selected"));
        return String::new();
    };
    log.check(
        instruction.template().template == template && instruction.template().version == 1,
        format!("{case}: template {}", instruction.template()),
    );
    log.check(
        *selected == transport,
        format!("{case}: transport {selected:?}"),
    );
    log.check(
        instruction.identity().instruction_id()
            == format!("ah-recovery-instruction:{SESSION}:g{GENERATION}"),
        format!(
            "{case}: identity {}",
            instruction.identity().instruction_id()
        ),
    );
    log.check(
        instruction.attribution() == InstructionAttribution::SUPERVISOR,
        format!("{case}: attributed to the system"),
    );
    log.check(
        instruction.restart_capture() == capture,
        format!("{case}: carries the capture summary exactly when it is not empty"),
    );
    // The durable record survives a round trip and is revalidated.
    let json = serde_json::to_string(instruction.as_ref()).expect("the instruction serializes");
    let back: Result<RecoveryInstruction, _> = serde_json::from_str(&json);
    log.check(
        back.as_ref().ok() == Some(instruction.as_ref()),
        format!("{case}: the stored instruction reads back"),
    );
    let text = render_recovery_instruction(instruction);
    log.line(format!("{case} text: {text:?}"));
    log.check(
        text.starts_with("[Agent Harbor] Recovery instruction "),
        format!("{case}: the text is attributed to Agent Harbor"),
    );
    log.check(
        names_oom(&text) == (template == RecoveryInstructionTemplate::ConfirmedOom),
        format!("{case}: OOM wording exactly for confirmed OOM"),
    );
    if let Some(capture) = capture {
        log.check(
            text.ends_with(capture.text()),
            format!("{case}: the summary follows the template"),
        );
    }
    text
}

fn expect_none(
    log: &mut Log,
    case: &str,
    decision: &RecoveryDecision,
    expected: &ContinuationInput,
) {
    log.line(format!("{case}: {decision:?}"));
    log.check(
        decision.continuation == *expected,
        format!(
            "{case}: input {:?}, expected {expected:?}",
            decision.continuation
        ),
    );
    log.check(
        decision.instruction().is_none(),
        format!("{case}: no instruction"),
    );
}

#[test]
fn test_session_supervision_recovery_message_selection() {
    let mut log = Log::new("test_session_supervision_recovery_message_selection");
    let mut selected: BTreeMap<RecoveryInstructionTemplate, usize> = BTreeMap::new();
    let mut count = |instruction: Option<&RecoveryInstruction>| {
        if let Some(instruction) = instruction {
            *selected.entry(instruction.template().template).or_default() += 1;
        }
    };

    // The wake behaviors the registry uses, and a real entry for each.
    let used: BTreeSet<String> =
        registry().entries().iter().map(|entry| format!("{:?}", entry.wake)).collect();
    log.line(format!("registry wake behaviors: {used:?}"));
    log.check(
        used == BTreeSet::from(["AttachOnly".to_string(), "ResumeWithPrompt".to_string()]),
        "the registry uses AttachOnly and ResumeWithPrompt (the others are substituted below)",
    );
    let claude = entry(AgentSoftware::Claude, Backend::NativeCli);
    let copilot = entry(AgentSoftware::Copilot, Backend::NativeCli);
    let codex_app = entry(AgentSoftware::Codex, Backend::AppServer);
    let cloud = entry(AgentSoftware::CloudCodex, Backend::Cloud);
    let amp = entry(AgentSoftware::Amp, Backend::NativeCli);
    log.check(
        claude.wake == WakeBehavior::ResumeWithPrompt
            && claude.prompt_transport == PromptTransport::Argv
            && claude.supervision_promised(),
        "Claude native is a supported ResumeWithPrompt entry with an argv prompt",
    );
    log.check(
        copilot.prompt_transport == PromptTransport::TerminalInput
            && codex_app.prompt_transport == PromptTransport::ProtocolMessage,
        "Copilot types the prompt, the Codex app server sends a protocol message",
    );
    log.check(
        cloud.wake == WakeBehavior::AttachOnly,
        "Cloud Codex is attach-only",
    );
    log.check(
        amp.wake == WakeBehavior::ResumeWithPrompt
            && amp.prompt_transport == PromptTransport::Undeclared,
        "Amp declares no prompt transport",
    );

    // The real terminations of this test's own children.
    let (pid, sigkill) = killed_sleep();
    let segv = terminated("sh", &["-c", "kill -SEGV $$"]);
    let exit_3 = terminated("sh", &["-c", "exit 3"]);
    let exit_0 = terminated("sh", &["-c", "exit 0"]);
    log.line(format!(
        "terminations: sigkill={sigkill:?} segv={segv:?} exit3={exit_3:?} exit0={exit_0:?}"
    ));
    let oom_source = OomEvidenceSource::SystemdServiceResult {
        unit: "ah-session-1.scope".to_string(),
        result: "oom-kill".to_string(),
    };

    let crash = classified(Some(pid), Some(segv), vec![]);
    let abnormal = classified(Some(pid), Some(exit_3), vec![]);
    let oom = classified(Some(pid), Some(sigkill), vec![oom_source.clone()]);
    let sigkill_without_evidence = classified(Some(pid), Some(sigkill), vec![]);
    let vanished = classified(None, None, vec![]);
    let zero = classified(Some(pid), Some(exit_0), vec![]);
    let lost_recorder = TerminalObservation::RecorderDisconnected
        .recovery_evidence()
        .expect("a lost recorder is ambiguous evidence");
    let maintenance = RecoveryEvidence::new(RecoveryEvidenceRecord::PlannedMaintenanceCheckpoint {
        maintenance_intent_id: None,
        checkpoint_event_id: Some(CHECKPOINT.to_string()),
    })
    .expect("committed maintenance evidence");
    let rebooted = SupervisionObservations {
        boot: Some(BootObservation {
            recorded_boot_id: "boot-before".to_string(),
            current_boot_id: "boot-after".to_string(),
        }),
        liveness: ExecutionLiveness::Unknown,
        ..observations()
    };

    // --- ResumeWithPrompt (Claude native, real): each cause's template -------
    let cases: [(
        &str,
        &RecoveryEvidence,
        &SupervisionObservations,
        RecoveryInstructionTemplate,
    ); 7] = [
        (
            "crash (SIGSEGV)",
            &crash,
            &observations(),
            RecoveryInstructionTemplate::AgentCrash,
        ),
        (
            "crash (exit 3)",
            &abnormal,
            &observations(),
            RecoveryInstructionTemplate::AgentCrash,
        ),
        (
            "confirmed OOM",
            &oom,
            &observations(),
            RecoveryInstructionTemplate::ConfirmedOom,
        ),
        (
            "host reboot (lost recorder, boot changed)",
            &lost_recorder,
            &rebooted,
            RecoveryInstructionTemplate::SystemRestart,
        ),
        (
            "planned maintenance",
            &maintenance,
            &observations(),
            RecoveryInstructionTemplate::PlannedMaintenance,
        ),
        (
            "generic loss (vanished)",
            &vanished,
            &observations(),
            RecoveryInstructionTemplate::UnexpectedTermination,
        ),
        (
            "SIGKILL without OOM evidence",
            &sigkill_without_evidence,
            &observations(),
            RecoveryInstructionTemplate::UnexpectedTermination,
        ),
    ];
    let observations = observations();
    for (case, evidence, observed, template) in cases {
        let decision = decide(claude, evidence, observed, None);
        count(decision.instruction());
        let text = expect_instruction(
            &mut log,
            case,
            &decision,
            template,
            PromptTransport::Argv,
            None,
        );
        log.check(
            matches!(decision.action, RecoveryAction::FenceRestoreResume { .. }),
            format!("{case}: fence, restore and resume"),
        );
        match template {
            RecoveryInstructionTemplate::AgentCrash => log.check(
                text.contains("crashed") && (text.contains("SIGSEGV") || text.contains("status 3")),
                format!("{case}: names the crash"),
            ),
            RecoveryInstructionTemplate::ConfirmedOom => log.check(
                text.contains("ran out of memory")
                    && text.contains("the service manager's oom-kill result")
                    && text.contains("uses less memory"),
                format!("{case}: names the confirmed OOM, its source and a lower-memory approach"),
            ),
            RecoveryInstructionTemplate::SystemRestart => log.check(
                text.contains("restarted") && text.contains("Do not repeat work"),
                format!("{case}: names the restart and forbids repeating recorded work"),
            ),
            RecoveryInstructionTemplate::PlannedMaintenance => log.check(
                text.contains("planned maintenance") && text.contains(CHECKPOINT),
                format!("{case}: names the maintenance and its checkpoint"),
            ),
            RecoveryInstructionTemplate::UnexpectedTermination => {
                let lower = text.to_lowercase();
                log.check(
                    text.contains("ended unexpectedly")
                        && [
                            "memory",
                            "oom",
                            "crash",
                            "signal",
                            "kill",
                            "maintenance",
                            "restarted",
                        ]
                        .iter()
                        .all(|word| !lower.contains(word)),
                    format!("{case}: states only that the execution ended unexpectedly"),
                );
            }
        }
    }
    // The OOM row applies its resource policy; a vanished process waits for
    // the end of salvage.
    let oom_decision = decide(claude, &oom, &observations, None);
    log.check(
        matches!(
            oom_decision.action,
            RecoveryAction::FenceRestoreResume {
                apply_resource_policy: true,
                ..
            }
        ),
        "confirmed OOM applies the resource/backoff policy",
    );
    let in_salvage = SupervisionObservations {
        salvage_ends_at_ms: NOW + 500,
        ..observations.clone()
    };
    log.check(
        matches!(
            decide(claude, &vanished, &in_salvage, None).action,
            RecoveryAction::FenceRestoreResume { not_before_ms: Some(at), .. } if at == NOW + 500
        ),
        "a vanished process is recovered only after salvage",
    );
    // A boot change is a restart, not an OOM, and authoritative OOM evidence
    // keeps its own cause.
    let rebooted_kill = decide(claude, &sigkill_without_evidence, &rebooted, None);
    log.check(
        rebooted_kill.cause() == Some(RecoveryCause::SystemRestart),
        format!(
            "SIGKILL across a boot change is a system restart: {:?}",
            rebooted_kill.cause()
        ),
    );
    log.check(
        decide(claude, &oom, &rebooted, None).cause() == Some(RecoveryCause::ConfirmedOom),
        "confirmed OOM evidence stays OOM across a boot change",
    );
    // Maintenance needs a committed intent or checkpoint.
    let uncommitted = SupervisionObservations {
        committed_maintenance_ids: vec![],
        ..observations.clone()
    };
    let uncommitted_decision = decide(claude, &maintenance, &uncommitted, None);
    count(uncommitted_decision.instruction());
    expect_instruction(
        &mut log,
        "maintenance without a committed checkpoint",
        &uncommitted_decision,
        RecoveryInstructionTemplate::UnexpectedTermination,
        PromptTransport::Argv,
        None,
    );

    // --- Every transport a real entry declares --------------------------------
    for (case, capability, transport) in [
        ("Copilot crash", copilot, PromptTransport::TerminalInput),
        (
            "Codex app server crash",
            codex_app,
            PromptTransport::ProtocolMessage,
        ),
    ] {
        let decision = decide(capability, &crash, &observations, None);
        count(decision.instruction());
        expect_instruction(
            &mut log,
            case,
            &decision,
            RecoveryInstructionTemplate::AgentCrash,
            transport,
            None,
        );
    }

    // --- The restart capture forces the instruction and travels in it ---------
    let summary = capture();
    let decision = decide(claude, &crash, &observations, Some(&summary));
    count(decision.instruction());
    expect_instruction(
        &mut log,
        "ResumeWithPrompt crash with a capture",
        &decision,
        RecoveryInstructionTemplate::AgentCrash,
        PromptTransport::Argv,
        Some(&summary),
    );

    // --- Substituted wake behaviors (the registry has none) -------------------
    let with_wake = |wake: WakeBehavior| {
        let mut capability = claude.clone();
        capability.wake = wake;
        capability
    };
    let auto = with_wake(WakeBehavior::NativeAutoContinue);
    let awaiting = with_wake(WakeBehavior::ResumeAwaitingInput);
    for (case, capability, expected) in [
        (
            "NativeAutoContinue crash, empty capture",
            &auto,
            ContinuationInput::None {
                reason: NoInstructionReason::WakeBehaviorSendsNone {
                    wake: WakeBehavior::NativeAutoContinue,
                },
            },
        ),
        (
            "ResumeAwaitingInput crash, empty capture",
            &awaiting,
            ContinuationInput::AwaitAuthorizedInput,
        ),
    ] {
        let decision = decide(capability, &crash, &observations, None);
        expect_none(&mut log, case, &decision, &expected);
        log.check(
            decision.resumes(),
            format!("{case}: the session is still resumed"),
        );
    }
    for (case, capability) in [
        ("NativeAutoContinue crash with a capture", &auto),
        ("ResumeAwaitingInput crash with a capture", &awaiting),
    ] {
        let decision = decide(capability, &crash, &observations, Some(&summary));
        count(decision.instruction());
        expect_instruction(
            &mut log,
            case,
            &decision,
            RecoveryInstructionTemplate::AgentCrash,
            PromptTransport::Argv,
            Some(&summary),
        );
    }

    // --- AttachOnly (Cloud Codex, real) ----------------------------------------
    let active = SupervisionObservations {
        remote_state: Some(RemoteStateReport::Active {
            id: REMOTE_ID.to_string(),
        }),
        ..observations.clone()
    };
    for capture in [None, Some(&summary)] {
        let decision = decide(cloud, &vanished, &active, capture);
        expect_none(
            &mut log,
            &format!("attach-only active job, capture={}", capture.is_some()),
            &decision,
            &ContinuationInput::None {
                reason: NoInstructionReason::SurvivingExecution,
            },
        );
        log.check(
            decision.action
                == RecoveryAction::ReconnectRemote {
                    remote_identity: REMOTE_ID.to_string(),
                },
            "attach-only reconnects to the recorded job",
        );
    }
    let idle = SupervisionObservations {
        remote_state: Some(RemoteStateReport::AwaitingInput {
            id: REMOTE_ID.to_string(),
        }),
        ..observations.clone()
    };
    let decision = decide(cloud, &crash, &idle, Some(&summary));
    expect_none(
        &mut log,
        "attach-only idle job",
        &decision,
        &ContinuationInput::None {
            reason: NoInstructionReason::NothingResumed,
        },
    );
    log.check(
        matches!(
            decision.action,
            RecoveryAction::Blocked {
                reason: BlockReason::RemoteRecoveryRefused { .. }
            }
        ),
        "attach-only never continues a job (SS-9)",
    );

    // --- No prompt transport: the drop is recorded, never silent ---------------
    // (SS-10 "No prompt transport", operator decision 2026-12-05; the full
    // rule is `test_session_supervision_recovery_instruction_dropped_without_prompt_transport`.)
    let mut silent = claude.clone();
    silent.prompt_transport = PromptTransport::Undeclared;
    let decision = decide(&silent, &crash, &observations, None);
    expect_none(
        &mut log,
        "ResumeWithPrompt without a transport",
        &decision,
        &ContinuationInput::None {
            reason: NoInstructionReason::NoPromptTransport,
        },
    );
    log.check(
        decision.resumes()
            && decision.dropped_instruction.as_ref().is_some_and(|dropped| {
                dropped.instruction.template().template == RecoveryInstructionTemplate::AgentCrash
            }),
        "a required instruction without a transport is dropped, recorded, and the session resumed",
    );
    let mut silent_auto = auto.clone();
    silent_auto.prompt_transport = PromptTransport::Undeclared;
    let decision = decide(&silent_auto, &crash, &observations, None);
    log.check(
        decision.resumes() && decision.dropped_instruction.is_none(),
        "a capability that needs no instruction resumes without a transport, dropping nothing",
    );
    let decision = decide(&silent_auto, &crash, &observations, Some(&summary));
    log.check(
        decision.resumes()
            && decision
                .dropped_instruction
                .as_ref()
                .is_some_and(|dropped| dropped.instruction.restart_capture() == Some(&summary)),
        "a capture it cannot deliver is dropped with its summary recorded",
    );
    // Amp (real) declares no transport; as a remote strategy it acts on the
    // provider's state, and an active thread is reconnected without input.
    let amp_active = decide(amp, &crash, &active, Some(&summary));
    expect_none(
        &mut log,
        "Amp active thread",
        &amp_active,
        &ContinuationInput::None {
            reason: NoInstructionReason::SurvivingExecution,
        },
    );

    // --- A process change alone never prompts ---------------------------------
    let reconnect = RecoveryEvidence::new(RecoveryEvidenceRecord::SameEpochReconnect {
        execution_epoch: EPOCH,
        execution_identity: "runner-9".to_string(),
    })
    .expect("reconnect evidence");
    let handoff = RecoveryEvidence::new(RecoveryEvidenceRecord::PlannedUpgradeSurvivingExecution {
        handoff_id: "handoff-2".to_string(),
        upgrade_generation: 3,
        execution_epoch: EPOCH,
        execution_identity: "runner-9".to_string(),
    })
    .expect("handoff evidence");
    let alive = SupervisionObservations {
        liveness: ExecutionLiveness::Alive,
        ..observations.clone()
    };
    for (case, evidence) in [
        ("same-epoch reconnect", &reconnect),
        ("upgrade handoff", &handoff),
    ] {
        expect_none(
            &mut log,
            &format!("{case} with a capture"),
            &decide(claude, evidence, &alive, Some(&summary)),
            &ContinuationInput::None {
                reason: NoInstructionReason::SurvivingExecution,
            },
        );
    }
    // A crash report against an execution observed alive replaces nothing.
    expect_none(
        &mut log,
        "crash evidence while the execution is alive",
        &decide(claude, &crash, &alive, Some(&summary)),
        &ContinuationInput::None {
            reason: NoInstructionReason::NothingResumed,
        },
    );

    // --- Negative controls: what selects nothing --------------------------------
    let ambiguous = RecoveryEvidence::new(RecoveryEvidenceRecord::Ambiguous {
        ambiguity: AmbiguityKind::ExecutionLiveness,
        detail: "the daemon restarted".to_string(),
    })
    .expect("ambiguous evidence");
    let unknown = SupervisionObservations {
        liveness: ExecutionLiveness::Unknown,
        ..observations.clone()
    };
    expect_none(
        &mut log,
        "ambiguous liveness",
        &decide(claude, &ambiguous, &unknown, Some(&summary)),
        &ContinuationInput::None {
            reason: NoInstructionReason::NothingResumed,
        },
    );
    // SS-15 (operator decision 2026-11-23): an exit 0 without a completion
    // proof (a real shell's exit 0, classified by the production classifier)
    // is a wait for the manager. It keeps the session dormant awaiting
    // input, restarts nothing, selects no instruction even with a capture,
    // and leaves the obligation open: through the Claude native entry and
    // the Claude ACP entry alike.
    for (capability, name) in [
        (claude, "Claude native"),
        (
            entry(AgentSoftware::Claude, Backend::AcpAdapter),
            "Claude ACP",
        ),
    ] {
        for capture in [None, Some(&summary)] {
            let case = format!(
                "{name} zero exit without proof, capture={}",
                capture.is_some()
            );
            let decision = decide(capability, &zero, &observations, capture);
            expect_none(
                &mut log,
                &case,
                &decision,
                &ContinuationInput::AwaitAuthorizedInput,
            );
            log.check(
                decision.action
                    == RecoveryAction::KeepDormant {
                        desired: DesiredProgress::AwaitingInput,
                    }
                    && decision.next_desired == DesiredProgress::AwaitingInput
                    && !decision.closes_obligation()
                    && !decision.resumes()
                    && decision.cause().is_none(),
                format!("{case}: dormant awaiting input, open, not restarted, not completed"),
            );
        }
    }
    // SS-12 (operator decision 2026-11-23): while an earlier generation's
    // instruction was reconciled as ambiguous, the next generation is
    // blocked with the reason `ambiguous_instruction_delivery`, which is
    // shown to the user and is not retried automatically; the same evidence
    // resumes once nothing is ambiguous.
    let held_back = SupervisionObservations {
        ambiguous_instruction_generation: Some(GENERATION - 1),
        ..observations.clone()
    };
    for (evidence, name) in [
        (&crash, "crash"),
        (&sigkill_without_evidence, "unexpected termination"),
    ] {
        for capture in [None, Some(&summary)] {
            let case = format!(
                "{name} after an ambiguous delivery, capture={}",
                capture.is_some()
            );
            let decision = decide(claude, evidence, &held_back, capture);
            expect_none(
                &mut log,
                &case,
                &decision,
                &ContinuationInput::None {
                    reason: NoInstructionReason::NothingResumed,
                },
            );
            let blocked = match &decision.action {
                RecoveryAction::Blocked { reason } => Some(reason.blocked_recovery()),
                _ => None,
            };
            log.check(
                decision.action
                    == RecoveryAction::Blocked {
                        reason: BlockReason::AmbiguousInstructionDelivery {
                            generation: GENERATION - 1,
                        },
                    }
                    && !decision.resumes()
                    && decision.next_desired == DesiredProgress::Progressing
                    && blocked.as_ref().is_some_and(|blocked| {
                        blocked.kind == BlockedRecoveryKind::AmbiguousInstructionDelivery
                            && serde_json::to_value(blocked.kind).ok()
                                == Some(serde_json::json!("ambiguous_instruction_delivery"))
                            && blocked
                                .public_reason
                                .contains(&format!("generation {}", GENERATION - 1))
                            && !blocked.retryable
                    }),
                format!("{case}: recovery_blocked / ambiguous_instruction_delivery ({blocked:?})"),
            );
            log.check(
                decide(claude, evidence, &observations, capture).resumes(),
                format!("{case}: control, the same evidence resumes without the ambiguity"),
            );
        }
    }
    for desired in [DesiredProgress::AwaitingInput, DesiredProgress::Suspended] {
        let mut dormant = obligation(claude);
        dormant.desired = desired;
        let decision = decide_recovery(RecoveryDecisionInput {
            obligation: &dormant,
            evidence: &crash,
            observations: &observations,
            capability: claude,
            restart_capture: Some(&summary),
        });
        expect_none(
            &mut log,
            &format!("{desired:?} crash"),
            &decision,
            &ContinuationInput::AwaitAuthorizedInput,
        );
    }
    // SS-11 (operator decision 2026-11-21): a turn end, an ACP prompt
    // turn's included, is a wait for the operator. Through the real Claude
    // ACP entry it keeps the session dormant awaiting input, recovers
    // nothing, selects no instruction even with a capture, and leaves the
    // obligation open.
    let acp = entry(AgentSoftware::Claude, Backend::AcpAdapter);
    let turn_end = TerminalObservation::TurnEnded {
        signal: "acp:session/prompt stopReason=end_turn".to_string(),
    }
    .recovery_evidence()
    .expect("a turn end is awaiting-input evidence");
    for capture in [None, Some(&summary)] {
        let case = format!("ACP turn end, capture={}", capture.is_some());
        let decision = decide(acp, &turn_end, &observations, capture);
        expect_none(
            &mut log,
            &case,
            &decision,
            &ContinuationInput::AwaitAuthorizedInput,
        );
        log.check(
            decision.action
                == RecoveryAction::KeepDormant {
                    desired: DesiredProgress::AwaitingInput,
                }
                && decision.next_desired == DesiredProgress::AwaitingInput
                && !decision.closes_obligation()
                && !decision.resumes(),
            format!("{case}: dormant awaiting input, open, not recovered"),
        );
    }

    // OOM wording cannot be recorded over evidence that is not a confirmed
    // OOM: a stored instruction relabelled as OOM is refused.
    let crash_instruction = decide(claude, &crash, &observations, None)
        .instruction()
        .cloned()
        .expect("a crash instruction");
    let mut relabelled = serde_json::to_value(&crash_instruction).expect("serialize");
    relabelled["template"]["template"] = serde_json::json!("confirmed_oom");
    log.check(
        serde_json::from_value::<RecoveryInstruction>(relabelled).is_err(),
        "an OOM template over crash evidence is refused when read back",
    );

    // Vacuity guard: all five templates were selected and rendered.
    log.line(format!("selected templates: {selected:?}"));
    for template in RecoveryInstructionTemplate::ALL {
        log.check(
            selected.get(&template).copied().unwrap_or(0) > 0,
            format!("template {} was selected", template.id()),
        );
    }
    log.finish();
}

/// The evidence of a real crash: a shell this test started that exited 3,
/// classified by the production classifier.
fn real_crash() -> RecoveryEvidence {
    let exit_3 = terminated("sh", &["-c", "exit 3"]);
    let evidence = classified(None, Some(exit_3), vec![]);
    assert_eq!(evidence.recovery_cause(), Some(RecoveryCause::AgentCrash));
    evidence
}

/// SS-10 "No prompt transport" (operator decision 2026-12-05): when the
/// instruction is required (`ResumeWithPrompt`, or a non-empty capture under
/// any wake behavior) but the capability declares no prompt transport, the
/// session is resumed without the instruction, and the decision returns the
/// drop for recording before the resume: the instruction that would have
/// been selected (template, cause, capture summary) and the reason. The drop
/// record survives a round trip. Locally and through a remote continuation
/// alike; a capability with a transport drops nothing.
#[test]
fn test_session_supervision_recovery_instruction_dropped_without_prompt_transport() {
    let mut log =
        Log::new("test_session_supervision_recovery_instruction_dropped_without_prompt_transport");
    let crash = real_crash();
    let summary = capture();
    let observations = observations();
    let claude = entry(AgentSoftware::Claude, Backend::NativeCli);
    let mut checks = 0usize;
    for wake in [
        WakeBehavior::ResumeWithPrompt,
        WakeBehavior::NativeAutoContinue,
        WakeBehavior::ResumeAwaitingInput,
    ] {
        for capture in [None, Some(&summary)] {
            let required = wake == WakeBehavior::ResumeWithPrompt || capture.is_some();
            for transport in [PromptTransport::Undeclared, PromptTransport::Argv] {
                let mut capability = claude.clone();
                capability.wake = wake;
                capability.prompt_transport = transport;
                let case = format!("{wake:?} capture={} {transport:?}", capture.is_some());
                let decision = decide(&capability, &crash, &observations, capture);
                log.line(format!("{case}: {decision:?}"));
                log.check(
                    decision.resumes(),
                    format!("{case}: the session is resumed"),
                );
                let undeclared = transport == PromptTransport::Undeclared;
                match &decision.dropped_instruction {
                    Some(dropped) => {
                        log.check(
                            required && undeclared,
                            format!("{case}: only a required, undeliverable instruction drops"),
                        );
                        log.check(
                            dropped.reason == InstructionDropReason::NoPromptTransport
                                && dropped.instruction.template().template
                                    == RecoveryInstructionTemplate::AgentCrash
                                && dropped.instruction.template().version == 1
                                && dropped.instruction.cause() == RecoveryCause::AgentCrash
                                && dropped.instruction.restart_capture() == capture
                                && dropped.instruction.identity().instruction_id()
                                    == format!("ah-recovery-instruction:{SESSION}:g{GENERATION}"),
                            format!("{case}: the drop records the instruction and the reason"),
                        );
                        log.check(
                            decision.instruction().is_none(),
                            format!("{case}: nothing is sent"),
                        );
                        let expected = if wake == WakeBehavior::ResumeAwaitingInput {
                            ContinuationInput::AwaitAuthorizedInput
                        } else {
                            ContinuationInput::None {
                                reason: NoInstructionReason::NoPromptTransport,
                            }
                        };
                        log.check(
                            decision.continuation == expected,
                            format!("{case}: input {:?}", decision.continuation),
                        );
                        let json = serde_json::to_string(dropped).expect("the drop serializes");
                        log.check(
                            serde_json::from_str::<DroppedRecoveryInstruction>(&json).ok()
                                == Some(dropped.clone()),
                            format!("{case}: the drop record reads back"),
                        );
                        checks += 5;
                    }
                    None => {
                        log.check(
                            !(required && undeclared),
                            format!("{case}: a required instruction is never dropped silently"),
                        );
                        log.check(
                            decision.instruction().is_some() == required,
                            format!("{case}: a deliverable required instruction is sent"),
                        );
                        checks += 2;
                    }
                }
            }
        }
    }
    // A remote continuation (the Claude ACP entry, marked supported as the
    // decision table does, with no transport) drops and records the same way.
    let mut remote = entry(AgentSoftware::Claude, Backend::AcpAdapter).clone();
    remote.disposition = ah_recovery_capability::TestDisposition::Supported {
        evidence_test: "synthetic: no prompt transport".to_string(),
    };
    remote.wake = WakeBehavior::ResumeWithPrompt;
    remote.prompt_transport = PromptTransport::Undeclared;
    let idle = SupervisionObservations {
        remote_state: Some(RemoteStateReport::AwaitingInput {
            id: REMOTE_ID.to_string(),
        }),
        ..observations.clone()
    };
    let decision = decide(&remote, &crash, &idle, Some(&summary));
    log.line(format!("remote: {decision:?}"));
    log.check(
        matches!(decision.action, RecoveryAction::ContinueRemote { .. })
            && decision.instruction().is_none()
            && decision
                .dropped_instruction
                .as_ref()
                .is_some_and(|dropped| dropped.instruction.restart_capture() == Some(&summary)),
        "a remote continuation without a transport resumes and records the drop",
    );
    checks += 1;
    log.line(format!("{checks} checks"));
    log.check(checks >= 24, format!("{checks} checks ran"));
    log.finish();
}

/// SS-10 "Delivery while awaiting input" (operator decision 2026-12-05): an
/// instruction a non-empty capture forces under `ResumeAwaitingInput` is
/// delivered just before the next authorized input, never at once, so it
/// never starts a turn by itself; every other instruction keeps its delivery
/// with the resume. Without a capture, `ResumeAwaitingInput` selects nothing.
#[test]
fn test_session_supervision_capture_instruction_waits_for_next_input() {
    let mut log = Log::new("test_session_supervision_capture_instruction_waits_for_next_input");
    let crash = real_crash();
    let summary = capture();
    let observations = observations();
    let claude = entry(AgentSoftware::Claude, Backend::NativeCli);
    for (wake, capture, expected) in [
        (
            WakeBehavior::ResumeAwaitingInput,
            Some(&summary),
            Some(InstructionDeliveryPoint::BeforeNextAuthorizedInput),
        ),
        (WakeBehavior::ResumeAwaitingInput, None, None),
        (
            WakeBehavior::ResumeWithPrompt,
            Some(&summary),
            Some(InstructionDeliveryPoint::WithResume),
        ),
        (
            WakeBehavior::ResumeWithPrompt,
            None,
            Some(InstructionDeliveryPoint::WithResume),
        ),
        (
            WakeBehavior::NativeAutoContinue,
            Some(&summary),
            Some(InstructionDeliveryPoint::WithResume),
        ),
    ] {
        let mut capability = claude.clone();
        capability.wake = wake;
        let case = format!("{wake:?} capture={}", capture.is_some());
        let decision = decide(&capability, &crash, &observations, capture);
        log.line(format!("{case}: {decision:?}"));
        log.check(decision.resumes(), format!("{case}: resumed"));
        let delivery = match &decision.continuation {
            ContinuationInput::SystemInstruction {
                instruction,
                delivery,
                ..
            } => {
                log.check(
                    instruction.restart_capture() == capture,
                    format!("{case}: the instruction carries the capture"),
                );
                Some(*delivery)
            }
            ContinuationInput::AwaitAuthorizedInput => None,
            other => {
                log.check(false, format!("{case}: unexpected input {other:?}"));
                None
            }
        };
        log.check(
            delivery == expected,
            format!("{case}: delivery {delivery:?}, expected {expected:?}"),
        );
    }
    log.finish();
}
