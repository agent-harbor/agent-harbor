// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The default wording of the §5 recovery instruction templates, version 1
//! (`RECOVERY_INSTRUCTION_TEMPLATE_VERSION`).
//!
//! The text is rendered from the typed fields of a [`RecoveryInstruction`]
//! and nothing else, so the facts §5 fixes are the record's, and only the
//! phrasing lives here:
//!
//! - every instruction opens with the `[Agent Harbor]` attribution, its
//!   instruction id, template and recovery generation, so the agent can tell
//!   it from a person's prompt;
//! - **system restart** says the system restarted, asks the agent to inspect
//!   its durable context and continue, and forbids repeating recorded work;
//! - **confirmed OOM** names the confirmed out-of-memory termination and the
//!   kind of source that proved it, and encourages a lower-memory approach;
//! - **agent crash** names the crash (the crash signal, a panic, or the exit
//!   status) and asks the agent to inspect its durable state and continue;
//! - **unexpected termination** states only that the previous execution
//!   ended unexpectedly, and gives no cause;
//! - **planned maintenance** names the maintenance interruption and the
//!   recorded checkpoint or intent to continue from.
//!
//! A non-empty restart capture's summary follows the template's text
//! verbatim (it is already rendered and redacted by Live Upgrades). A panic
//! record's own text, a kernel record and the capture's commands are never
//! copied from the evidence: only the kind of evidence and its typed fields.

use ah_domain_types::session_supervision::{
    CrashEvidence, OomEvidenceSource, RecoveryEvidenceRecord, RecoveryInstruction,
    RecoveryInstructionTemplate, TerminationSignal,
};

/// What proved the OOM, as an agent reads it.
fn oom_source_phrase(source: &OomEvidenceSource) -> &'static str {
    match source {
        OomEvidenceSource::KernelOomKill { .. } => "the kernel's OOM-kill record",
        OomEvidenceSource::CgroupMemoryEvents { .. } => "the session cgroup's memory events",
        OomEvidenceSource::SystemdServiceResult { .. } => "the service manager's oom-kill result",
        OomEvidenceSource::WindowsJobObject { .. } => "the Job Object's memory-limit notification",
        OomEvidenceSource::Provider { .. } => "the provider",
    }
}

fn signal_name(signal: TerminationSignal) -> String {
    match signal {
        TerminationSignal::Kill => "SIGKILL".to_string(),
        TerminationSignal::Term => "SIGTERM".to_string(),
        TerminationSignal::Hup => "SIGHUP".to_string(),
        TerminationSignal::Int => "SIGINT".to_string(),
        TerminationSignal::Quit => "SIGQUIT".to_string(),
        TerminationSignal::Segv => "SIGSEGV".to_string(),
        TerminationSignal::Bus => "SIGBUS".to_string(),
        TerminationSignal::Abrt => "SIGABRT".to_string(),
        TerminationSignal::Ill => "SIGILL".to_string(),
        TerminationSignal::Fpe => "SIGFPE".to_string(),
        TerminationSignal::Trap => "SIGTRAP".to_string(),
        TerminationSignal::Sys => "SIGSYS".to_string(),
        TerminationSignal::Other { number } => format!("signal {number}"),
    }
}

/// The body of one template, from the instruction's evidence.
fn template_body(instruction: &RecoveryInstruction) -> String {
    let record = instruction.evidence().record();
    match instruction.template().template {
        RecoveryInstructionTemplate::SystemRestart => {
            "The system this session runs on restarted, and your previous execution stopped \
             with it. Inspect your durable context (the conversation, the working tree and the \
             results already recorded) and continue the work that is not complete. Do not \
             repeat work whose completion is already recorded."
                .to_string()
        }
        RecoveryInstructionTemplate::ConfirmedOom => {
            let source = match record {
                RecoveryEvidenceRecord::ConfirmedOom { source, .. } => oom_source_phrase(source),
                // The record guarantees ConfirmedOom evidence for this
                // template; say nothing about a source otherwise.
                _ => "authoritative evidence",
            };
            format!(
                "Your previous execution was terminated because it ran out of memory (confirmed \
                 by {source}). Continue from your durable context, and where appropriate choose \
                 an approach that uses less memory."
            )
        }
        RecoveryInstructionTemplate::AgentCrash => {
            let detail = match record {
                RecoveryEvidenceRecord::Crash {
                    crash: CrashEvidence::Signal { signal, .. },
                } => format!("it was ended by {}", signal_name(*signal)),
                RecoveryEvidenceRecord::Crash {
                    crash: CrashEvidence::Panic { .. },
                } => "it reported a panic".to_string(),
                RecoveryEvidenceRecord::Crash {
                    crash: CrashEvidence::AbnormalExit { code },
                } => format!("it exited with status {code}"),
                _ => "no detail was recorded".to_string(),
            };
            format!(
                "Your previous execution crashed ({detail}). Inspect your durable state and \
                 continue."
            )
        }
        RecoveryInstructionTemplate::UnexpectedTermination => {
            "Your previous execution ended unexpectedly. Inspect your durable state and continue."
                .to_string()
        }
        RecoveryInstructionTemplate::PlannedMaintenance => {
            let point = match record {
                RecoveryEvidenceRecord::PlannedMaintenanceCheckpoint {
                    checkpoint_event_id: Some(checkpoint),
                    ..
                } if !checkpoint.trim().is_empty() => format!("checkpoint {checkpoint}"),
                RecoveryEvidenceRecord::PlannedMaintenanceCheckpoint {
                    maintenance_intent_id: Some(intent),
                    ..
                } => format!("the checkpoint of maintenance {intent}"),
                _ => "the recorded checkpoint".to_string(),
            };
            format!(
                "Your previous execution was stopped for planned maintenance. Continue from \
                 {point}."
            )
        }
    }
}

/// The default text of `instruction`.
pub fn render_recovery_instruction(instruction: &RecoveryInstruction) -> String {
    let mut text = format!(
        "[Agent Harbor] Recovery instruction {} (template {}, recovery generation {}).\n{}",
        instruction.identity().instruction_id(),
        instruction.template(),
        instruction.recovery_generation(),
        template_body(instruction)
    );
    if let Some(capture) = instruction.restart_capture() {
        text.push('\n');
        text.push_str(capture.text());
    }
    text
}
