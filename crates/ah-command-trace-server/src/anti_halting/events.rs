// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE (Server-Sent Events) for the anti-halting system.
//!
//! This module provides [`AntiHaltingEvent`] and the [`EventEmitter`] trait
//! for emitting real-time updates about anti-halting system activity.
//! These events can be consumed by monitoring dashboards, logging systems,
//! or other interested parties.
//!
//! # Event Types
//!
//! The system emits several types of events:
//!
//! - **DiagnosticStarted**: A diagnostic process has begun for a PID
//! - **DiagnosticComplete**: Diagnosis finished with a classification
//! - **TimeoutExtended**: Process timeout was extended due to progress
//! - **OutputTruncated**: Output exceeded limits and was truncated
//! - **FeedbackGenerated**: Feedback was generated for the agent
//! - **ProcessTerminated**: A monitored process was terminated
//! - **LoopDetected**: A command loop pattern was detected
//! - **StallDetected**: An agent stall pattern was detected
//! - **StallConcluded**: The monitor concluded a command is stalled
//! - **StallReminded**: A concluded command is still running and its periodic
//!   reminder (`[anti_halting.process_timeouts]`) was due
//!
//! # Usage
//!
//! ```ignore
//! use ah_command_trace_server::anti_halting::{AntiHaltingEvent, EventEmitter};
//! use ah_command_trace_server::anti_halting::events::ChannelEventEmitter;
//! use tokio::sync::mpsc;
//!
//! // Create a channel-based emitter
//! let (tx, mut rx) = mpsc::channel(100);
//! let emitter = ChannelEventEmitter::new(tx);
//!
//! // Emit an event using the constructor helper
//! emitter.emit(AntiHaltingEvent::diagnostic_started(12345, 1));
//!
//! // Receive events elsewhere
//! // while let Some(event) = rx.recv().await { ... }
//! ```

use ah_hang_diag::{
    BehaviourConclusion, BehaviourEvent, BlockedCategory, DiagnosticLevel, EscalationStep,
    LadderEvent, StallConclusion, StallReminder, StallSubject,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Events emitted by the anti-halting system.
///
/// These events provide real-time visibility into the system's activity
/// and can be used for monitoring, logging, or triggering external actions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AntiHaltingEvent {
    /// A diagnostic process has started for a PID.
    ///
    /// This event is emitted when the system begins investigating
    /// a potentially stuck process.
    DiagnosticStarted {
        /// Process ID being diagnosed.
        pid: u32,
        /// Diagnostic level (0 = quick, 1 = detailed, 2 = stack, 3 = network).
        level: u8,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// Diagnostic analysis completed with a classification.
    ///
    /// This event is emitted when diagnosis finishes, providing
    /// the determined category and confidence level.
    DiagnosticComplete {
        /// Process ID that was diagnosed.
        pid: u32,
        /// Classification category (e.g., "Interactive", "Network", "BusyLoop").
        category: String,
        /// Confidence level (0.0 to 1.0).
        confidence: f32,
        /// Whether intervention is required.
        requires_intervention: bool,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// Process timeout was extended due to detected progress.
    ///
    /// This event indicates that the system detected forward progress
    /// (CPU usage, I/O, output) and extended the timeout accordingly.
    TimeoutExtended {
        /// Process ID whose timeout was extended.
        pid: u32,
        /// Reason for the extension.
        reason: String,
        /// New deadline (Unix timestamp in seconds).
        new_deadline_secs: u64,
        /// Number of times timeout has been extended for this process.
        extension_count: u32,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// Output was truncated due to exceeding limits.
    ///
    /// This event is emitted when command output exceeds the configured
    /// limits and is being truncated.
    OutputTruncated {
        /// Process ID whose output was truncated.
        pid: u32,
        /// Number of lines dropped.
        lines_dropped: usize,
        /// Total bytes processed.
        total_bytes: usize,
        /// Path to the file containing full output, if any.
        redirect_path: Option<String>,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// Agent feedback was generated.
    ///
    /// This event is emitted whenever feedback is generated for
    /// injection into the agent's context.
    FeedbackGenerated {
        /// The feedback kind (e.g., "stuck_process", "loop_detected").
        feedback_kind: String,
        /// Summary of the feedback message.
        summary: String,
        /// Whether the feedback requires agent action.
        requires_action: bool,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// A monitored process was terminated.
    ///
    /// This event is emitted when the anti-halting system terminates
    /// a process due to a detected hang or other issue.
    ProcessTerminated {
        /// Process ID that was terminated.
        pid: u32,
        /// Reason for termination.
        reason: String,
        /// Signal used (e.g., 9 for SIGKILL, 15 for SIGTERM).
        signal: Option<i32>,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// A command loop pattern was detected.
    ///
    /// This event is emitted when the loop detector identifies
    /// a repetitive command pattern.
    LoopDetected {
        /// The detected pattern type (e.g., "command_loop", "oscillation").
        pattern_type: String,
        /// Number of repetitions detected.
        repetition_count: usize,
        /// The repeated command or pattern. **Text the agent assembled** —
        /// it is in the event for the monitor's log and the in-band
        /// feedback, and the notification channel deliberately never quotes
        /// it (see [`BehaviourConclusion`]).
        pattern: String,
        /// The substrate-only conclusion the notification channel publishes,
        /// present when the monitor reached this as a **conclusion**: the
        /// pattern became standing. `None` on an event constructed by
        /// [`Self::loop_detected`] (the monitor's log and SSE stream), which
        /// publishes nothing.
        #[serde(default)]
        conclusion: Option<BehaviourConclusion>,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// A standing loop pattern stopped: the agent did something else.
    ///
    /// The retraction half of [`Self::LoopDetected`]: a consumer that
    /// published the conclusion withdraws it.
    LoopCleared {
        /// The pattern that no longer holds.
        pattern_type: String,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// An agent stall pattern was detected.
    ///
    /// This event is emitted when the stall detector identifies
    /// a problematic thinking pattern.
    StallDetected {
        /// The detected stall type (e.g., "analysis_paralysis", "research_loop").
        stall_type: String,
        /// Duration of the stall in seconds.
        duration_secs: u64,
        /// The substrate-only conclusion the notification channel publishes;
        /// `None` on an event constructed by [`Self::stall_detected`], which
        /// publishes nothing. See [`Self::LoopDetected`].
        #[serde(default)]
        conclusion: Option<BehaviourConclusion>,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// A standing thinking stall stopped: the agent made meaningful progress.
    StallCleared {
        /// The stall type that no longer holds.
        stall_type: String,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// Progress monitoring started for a process.
    ProgressMonitoringStarted {
        /// Process ID being monitored.
        pid: u32,
        /// Monitor-assigned identity of this monitored command instance. A
        /// pid is recycled by the OS; this is not, so a consumer that keys a
        /// standing condition by it cannot confuse two commands that happened
        /// to receive the same pid. Empty only in events serialized before the
        /// field existed.
        #[serde(default)]
        command_id: String,
        /// Configured timeout in seconds.
        timeout_secs: u64,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// Progress monitoring stopped for a process.
    ProgressMonitoringStopped {
        /// Process ID that was being monitored.
        pid: u32,
        /// The identity the matching `ProgressMonitoringStarted` carried.
        #[serde(default)]
        command_id: String,
        /// Reason monitoring stopped.
        reason: String,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// The monitor **concluded** that the monitored command is stalled, and
    /// persisted the evidence bundle the conclusion rests on.
    ///
    /// This is the end of the escalation ladder, and the one anti-halting
    /// detection an agent is told about (`specs/Agent-Notification-Channel.md`
    /// § "1. Halting and stall detection": "delivered at the point the monitor
    /// concludes a stall, not while it escalates"). Everything before it —
    /// [`Self::TimeoutExtended`], [`Self::DiagnosticStarted`],
    /// [`Self::DiagnosticComplete`] — is diagnostic detail.
    ///
    /// The payload is a [`StallConclusion`]: a **reference** to the bundle and
    /// the substrate-classified facts about it, never the bundle's prose.
    StallConcluded {
        /// The conclusion and the reference to its evidence bundle.
        conclusion: StallConclusion,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// A **concluded** command is still running, and the next reminder of the
    /// `[anti_halting.process_timeouts]` backoff schedule was due: the monitor
    /// re-diagnosed it and persisted a fresh bundle
    /// (`specs/Agent-Anti-Halting.md` § "Process Timeout Delivery and Periodic
    /// Backoff").
    ///
    /// Not a second conclusion: it restates the standing one with the updated
    /// elapsed time and diagnostics, so a stream reader whose cursor moved past
    /// the conclusion is not left silent while the command stays stuck.
    StallReminded {
        /// The reminder, the fresh diagnosis it rests on and the reference to
        /// its bundle.
        reminder: StallReminder,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },

    /// An anti-halting intervention **resumed forward progress** after a
    /// detected stall — a recovery, not a detection.
    ///
    /// This is the event the prevented-halts metric counts (see
    /// `specs/Prevented-Halts-Metric.md`). Unlike the detection events
    /// above (which carry only a `pid`), it carries an **incident identity**:
    /// the `session_id` it kept alive and the `intervention_id` opened at
    /// stall-detection ([`StallIncident`]). The metric dedups by
    /// `(session_id, intervention_id)` — one count per stall incident, not per
    /// internal retry inside the recovery.
    ResumeConfirmed {
        /// The session the intervention kept progressing.
        session_id: String,
        /// The incident/intervention identity opened at stall-detection.
        intervention_id: String,
        /// The stall category that was recovered (e.g. `interactive`,
        /// `deadlock`, `busy_loop`, `progress_timeout`).
        stall_type: String,
        /// Unix timestamp of the event.
        #[serde(default = "current_timestamp")]
        timestamp_secs: u64,
    },
}

/// A stall incident identity: opened when a stall is detected, closed by a
/// [`AntiHaltingEvent::ResumeConfirmed`] when the intervention resumes progress.
///
/// The anti-halting subsystem historically emitted detections with only a `pid`
/// and no session/incident id, so a recovery could not be attributed to the
/// session it kept alive. This is the minimal identity the prevented-halts
/// metric needs to count one prevented halt per stall incident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StallIncident {
    /// The session the stalled process belongs to.
    pub session_id: String,
    /// The unique intervention identity for this incident.
    pub intervention_id: String,
    /// The stall category detected.
    pub stall_type: String,
}

/// Something the session did after a stall was concluded, offered to
/// [`StallIncident::try_confirm`] as evidence that forward progress resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction<'a> {
    /// A command ended, with its exit code (`None` when it was killed by a
    /// signal or its status is unknown) and signal.
    CommandEnded {
        /// The exit code, when the command exited.
        exit_code: Option<i32>,
        /// The terminating signal, when a signal ended it.
        signal: Option<i32>,
    },
    /// A file was written.
    FileWritten {
        /// The file.
        path: &'a str,
        /// How many bytes were written (0 when the source does not say).
        bytes_written: u64,
    },
}

impl RecoveryAction<'_> {
    /// Whether this action shows forward progress: a command that **exited
    /// successfully** (exit code 0, no signal), or a file written. A command
    /// that failed or was killed — the usual end of a stalled command an
    /// agent gave up on — resumes nothing.
    #[must_use]
    pub fn shows_progress(&self) -> bool {
        match self {
            Self::CommandEnded { exit_code, signal } => *exit_code == Some(0) && signal.is_none(),
            Self::FileWritten { .. } => true,
        }
    }
}

/// The `stall_type` an incident records for a concluded stall's category —
/// the per-category label the prevented-halts metric's breakdown uses
/// (`specs/Prevented-Halts-Metric.md`).
#[must_use]
pub fn stall_type_for(category: BlockedCategory) -> &'static str {
    match category {
        BlockedCategory::Interactive => "interactive",
        BlockedCategory::DeadlockOrContention => "deadlock",
        BlockedCategory::Network => "network",
        BlockedCategory::WaitingForEvent => "waiting_for_event",
        BlockedCategory::FileIO => "file_io",
        BlockedCategory::ResourceWait => "resource_wait",
        BlockedCategory::BusyLoop => "busy_loop",
        BlockedCategory::Unknown => "unknown",
    }
}

impl StallIncident {
    /// Open a new incident with a freshly-minted `intervention_id`.
    #[must_use]
    pub fn open(session_id: impl Into<String>, stall_type: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            intervention_id: format!("intervention-{}", uuid_v4_like()),
            stall_type: stall_type.into(),
        }
    }

    /// Open the incident a concluded stall starts: the conclusion **is** the
    /// intervention (the agent is told, with the evidence), so its incident
    /// is opened when it is concluded, typed by what the command was found
    /// blocked on.
    #[must_use]
    pub fn open_for(session_id: impl Into<String>, conclusion: &StallConclusion) -> Self {
        Self::open(session_id, stall_type_for(conclusion.category))
    }

    /// Close the incident if `action` shows forward progress resumed,
    /// returning the [`AntiHaltingEvent::ResumeConfirmed`] the prevented-halts
    /// metric counts; `None` (and the incident stays open) otherwise.
    ///
    /// Which actions are attributable to the incident at all — the stalled
    /// command itself, or work the session started after the conclusion — is
    /// the caller's to decide; this decides whether the action is progress.
    #[must_use]
    pub fn try_confirm(&self, action: &RecoveryAction<'_>) -> Option<AntiHaltingEvent> {
        action.shows_progress().then(|| self.resume_confirmed())
    }

    /// Close the incident with a resume-confirmed event: the intervention
    /// resumed forward progress. This is the objective event the prevented-halts
    /// metric counts.
    #[must_use]
    pub fn resume_confirmed(&self) -> AntiHaltingEvent {
        AntiHaltingEvent::ResumeConfirmed {
            session_id: self.session_id.clone(),
            intervention_id: self.intervention_id.clone(),
            stall_type: self.stall_type.clone(),
            timestamp_secs: current_timestamp(),
        }
    }
}

/// Minimal, dependency-free unique-id source for an intervention identity.
///
/// The anti-halting crate deliberately avoids a `uuid` dependency; a monotonic
/// counter mixed with the current nanosecond clock is sufficient to make each
/// opened incident distinct within a process.
pub(crate) fn uuid_v4_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}-{seq:x}")
}

impl AntiHaltingEvent {
    /// Returns the event type as a string.
    #[must_use]
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::DiagnosticStarted { .. } => "diagnostic_started",
            Self::DiagnosticComplete { .. } => "diagnostic_complete",
            Self::TimeoutExtended { .. } => "timeout_extended",
            Self::OutputTruncated { .. } => "output_truncated",
            Self::FeedbackGenerated { .. } => "feedback_generated",
            Self::ProcessTerminated { .. } => "process_terminated",
            Self::LoopDetected { .. } => "loop_detected",
            Self::LoopCleared { .. } => "loop_cleared",
            Self::StallDetected { .. } => "stall_detected",
            Self::StallCleared { .. } => "stall_cleared",
            Self::ProgressMonitoringStarted { .. } => "progress_monitoring_started",
            Self::ProgressMonitoringStopped { .. } => "progress_monitoring_stopped",
            Self::StallConcluded { .. } => "stall_concluded",
            Self::StallReminded { .. } => "stall_reminded",
            Self::ResumeConfirmed { .. } => "resume_confirmed",
        }
    }

    /// Returns the PID associated with this event, if any.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::DiagnosticStarted { pid, .. }
            | Self::DiagnosticComplete { pid, .. }
            | Self::TimeoutExtended { pid, .. }
            | Self::OutputTruncated { pid, .. }
            | Self::ProcessTerminated { pid, .. }
            | Self::ProgressMonitoringStarted { pid, .. }
            | Self::ProgressMonitoringStopped { pid, .. } => Some(*pid),
            Self::StallConcluded { conclusion, .. } => Some(conclusion.subject.pid),
            Self::StallReminded { reminder, .. } => Some(reminder.subject().pid),
            Self::FeedbackGenerated { .. }
            | Self::LoopDetected { .. }
            | Self::LoopCleared { .. }
            | Self::StallDetected { .. }
            | Self::StallCleared { .. }
            | Self::ResumeConfirmed { .. } => None,
        }
    }

    /// Returns the timestamp of this event.
    #[must_use]
    pub fn timestamp(&self) -> u64 {
        match self {
            Self::DiagnosticStarted { timestamp_secs, .. }
            | Self::DiagnosticComplete { timestamp_secs, .. }
            | Self::TimeoutExtended { timestamp_secs, .. }
            | Self::OutputTruncated { timestamp_secs, .. }
            | Self::FeedbackGenerated { timestamp_secs, .. }
            | Self::ProcessTerminated { timestamp_secs, .. }
            | Self::LoopDetected { timestamp_secs, .. }
            | Self::LoopCleared { timestamp_secs, .. }
            | Self::StallDetected { timestamp_secs, .. }
            | Self::StallCleared { timestamp_secs, .. }
            | Self::ProgressMonitoringStarted { timestamp_secs, .. }
            | Self::ProgressMonitoringStopped { timestamp_secs, .. }
            | Self::StallConcluded { timestamp_secs, .. }
            | Self::StallReminded { timestamp_secs, .. }
            | Self::ResumeConfirmed { timestamp_secs, .. } => *timestamp_secs,
        }
    }

    /// What this event means for the escalation ladder, or `None` when it is
    /// not part of the ladder at all.
    ///
    /// This is the one place that decides which monitor events can ever reach
    /// an agent as a class-1 notification, and it is an **exhaustive** match on
    /// purpose: a new variant does not compile until somebody decides whether
    /// it is an escalation step (published as nothing), a conclusion (the only
    /// new condition published), a reminder (restates a standing conclusion), a
    /// resolution (retracts a standing conclusion), or not a ladder event. Defaulting the new variant into any of those silently is
    /// how a default-deny channel would start leaking diagnostic detail.
    ///
    /// Not ladder events, deliberately:
    ///
    /// * `OutputTruncated` and `FeedbackGenerated` are reported in the
    ///   command's own output, not on the channel.
    /// * `LoopDetected`, `LoopCleared`, `StallDetected` and `StallCleared`
    ///   come from the loop and thinking-stall detectors, not the hang
    ///   ladder: [`Self::behaviour_event`] is their classifier, and
    ///   [`BehaviourEventForwarder`] the emitter that carries them to the
    ///   channel's `loop.detected` / `thinking.stall` producer.
    /// * `ProcessTerminated` carries no command identity; the monitor's own
    ///   `ProgressMonitoringStopped` for the same command is what resolves it.
    /// * `ResumeConfirmed` is a session-level recovery counted by the
    ///   prevented-halts metric, not a fact about one monitored command.
    #[must_use]
    pub fn ladder_event(&self) -> Option<LadderEvent> {
        match self {
            Self::DiagnosticStarted { pid, level, .. } => Some(LadderEvent::Escalating {
                pid: *pid,
                step: EscalationStep::DiagnosisStarted {
                    level: DiagnosticLevel::from_u8(*level),
                },
            }),
            Self::DiagnosticComplete { pid, .. } => Some(LadderEvent::Escalating {
                pid: *pid,
                step: EscalationStep::DiagnosisCompleted,
            }),
            Self::TimeoutExtended {
                pid,
                extension_count,
                ..
            } => Some(LadderEvent::Escalating {
                pid: *pid,
                step: EscalationStep::DeadlineExtended {
                    extension_count: *extension_count,
                },
            }),
            Self::StallConcluded { conclusion, .. } => {
                Some(LadderEvent::Concluded(conclusion.clone()))
            }
            Self::StallReminded { reminder, .. } => Some(LadderEvent::Reminded(reminder.clone())),
            // A stop without a command identity (an event serialized before
            // the field existed) cannot name the conclusion it would resolve,
            // so it resolves nothing rather than a guessed one.
            Self::ProgressMonitoringStopped {
                pid, command_id, ..
            } if !command_id.is_empty() => Some(LadderEvent::Resolved {
                subject: StallSubject::new(command_id.clone(), *pid),
            }),
            Self::ProgressMonitoringStopped { .. }
            | Self::ProgressMonitoringStarted { .. }
            | Self::OutputTruncated { .. }
            | Self::FeedbackGenerated { .. }
            | Self::ProcessTerminated { .. }
            | Self::LoopDetected { .. }
            | Self::LoopCleared { .. }
            | Self::StallDetected { .. }
            | Self::StallCleared { .. }
            | Self::ResumeConfirmed { .. } => None,
        }
    }

    /// What this event means for the **behavioural** detectors — the agent
    /// loop detector and the thinking-stall detector — or `None` when it is
    /// not one of their events.
    ///
    /// The second half of the decision [`Self::ladder_event`] makes for the
    /// hang ladder, and exhaustive for the same reason: a new variant does
    /// not compile until somebody decides whether it is a behavioural
    /// conclusion (published as one class-1 line), a clearing (which
    /// retracts the standing one), or neither.
    ///
    /// Only an event the monitor reached as a **conclusion** carries one
    /// (`conclusion: Some`). An event built by [`Self::loop_detected`] /
    /// [`Self::stall_detected`] — the SSE stream's and the log's shape —
    /// publishes nothing, so a caller that merely wants to report a
    /// detection cannot accidentally notify an agent.
    #[must_use]
    pub fn behaviour_event(&self) -> Option<BehaviourEvent> {
        match self {
            Self::LoopDetected { conclusion, .. } => {
                conclusion.clone().map(BehaviourEvent::LoopConcluded)
            }
            Self::LoopCleared { .. } => Some(BehaviourEvent::LoopResolved),
            Self::StallDetected { conclusion, .. } => {
                conclusion.clone().map(BehaviourEvent::StallConcluded)
            }
            Self::StallCleared { .. } => Some(BehaviourEvent::StallResolved),
            Self::DiagnosticStarted { .. }
            | Self::DiagnosticComplete { .. }
            | Self::TimeoutExtended { .. }
            | Self::OutputTruncated { .. }
            | Self::FeedbackGenerated { .. }
            | Self::ProcessTerminated { .. }
            | Self::ProgressMonitoringStarted { .. }
            | Self::ProgressMonitoringStopped { .. }
            | Self::StallConcluded { .. }
            | Self::StallReminded { .. }
            | Self::ResumeConfirmed { .. } => None,
        }
    }

    /// If this is a `ResumeConfirmed` recovery, project it onto the recorded
    /// [`ah_rest_api_contract::SessionEvent`] the prevented-halts metric counts.
    /// Detection events return `None` — the metric counts recoveries, not
    /// detections.
    #[must_use]
    pub fn to_session_event(&self) -> Option<ah_rest_api_contract::SessionEvent> {
        match self {
            Self::ResumeConfirmed {
                intervention_id,
                stall_type,
                timestamp_secs,
                ..
            } => Some(
                ah_rest_api_contract::SessionEvent::anti_halting_resume_confirmed(
                    intervention_id.clone(),
                    stall_type.clone(),
                    *timestamp_secs,
                ),
            ),
            _ => None,
        }
    }

    /// Project this anti-halting event onto a structured
    /// [`ah_rest_api_contract::SessionEvent::AntiHalting`] timeline record for
    /// the Task Details session feed (`specs/Agent-Anti-Halting.md`).
    ///
    /// Lifecycle bookkeeping events (`ProgressMonitoringStarted` /
    /// `ProgressMonitoringStopped`) return `None` so routine command starts
    /// and stops do not clutter the session feed.
    #[must_use]
    pub fn to_timeline_session_event(
        &self,
        ctx: &AntiHaltingTimelineContext,
    ) -> Option<ah_rest_api_contract::SessionEvent> {
        let ts_ms = self.timestamp().saturating_mul(1000);
        let command_bytes = ctx.command.as_bytes().to_vec();
        let command_id_bytes = |fallback: &str| -> Vec<u8> {
            if !fallback.is_empty() {
                fallback.as_bytes().to_vec()
            } else {
                ctx.command_id.as_bytes().to_vec()
            }
        };
        let evidence_or = |generated: serde_json::Value| -> Vec<u8> {
            if !ctx.evidence_json.is_empty() {
                ctx.evidence_json.as_bytes().to_vec()
            } else {
                serde_json::to_vec(&generated).unwrap_or_default()
            }
        };
        let event = match self {
            Self::DiagnosticStarted { pid, level, .. } => {
                ah_rest_api_contract::SessionAntiHaltingEvent {
                    kind: b"diagnostic_started".to_vec(),
                    command_id: command_id_bytes(""),
                    pid: *pid,
                    command: command_bytes,
                    classification: Vec::new(),
                    confidence_bps: 0,
                    diagnostic_level: format!("L{level}").into_bytes(),
                    summary: format!("Started L{level} hang diagnosis for PID {pid}").into_bytes(),
                    evidence_json: evidence_or(serde_json::json!({ "level": level })),
                    recovery_action: ctx.recovery_action.as_bytes().to_vec(),
                    feedback: ctx.feedback.as_bytes().to_vec(),
                    pty_attachable: ctx.pty_attachable,
                    timestamp: ts_ms,
                }
            }
            Self::DiagnosticComplete {
                pid,
                category,
                confidence,
                requires_intervention,
                ..
            } => {
                let bps = ((*confidence).clamp(0.0, 1.0) * 10_000.0).round() as u16;
                let normalized = normalize_classification(category);
                let action = if !ctx.recovery_action.is_empty() {
                    ctx.recovery_action.clone()
                } else if *requires_intervention {
                    "intervention_required".to_string()
                } else {
                    "monitoring".to_string()
                };
                ah_rest_api_contract::SessionAntiHaltingEvent {
                    kind: b"diagnostic_complete".to_vec(),
                    command_id: command_id_bytes(""),
                    pid: *pid,
                    command: command_bytes,
                    classification: normalized.as_bytes().to_vec(),
                    confidence_bps: bps,
                    diagnostic_level: ctx.diagnostic_level.as_bytes().to_vec(),
                    summary: format!(
                        "Diagnosed {} ({:.0}% confidence)",
                        category,
                        (*confidence).clamp(0.0, 1.0) * 100.0
                    )
                    .into_bytes(),
                    evidence_json: evidence_or(serde_json::json!({
                        "requiresIntervention": requires_intervention,
                    })),
                    recovery_action: action.into_bytes(),
                    feedback: ctx.feedback.as_bytes().to_vec(),
                    pty_attachable: ctx.pty_attachable,
                    timestamp: ts_ms,
                }
            }
            Self::TimeoutExtended {
                pid,
                reason,
                new_deadline_secs,
                extension_count,
                ..
            } => ah_rest_api_contract::SessionAntiHaltingEvent {
                kind: b"timeout_extended".to_vec(),
                command_id: command_id_bytes(""),
                pid: *pid,
                command: command_bytes,
                classification: b"legitimate_progress".to_vec(),
                confidence_bps: 0,
                diagnostic_level: ctx.diagnostic_level.as_bytes().to_vec(),
                summary: format!("Extended timeout (#{extension_count}): {reason}").into_bytes(),
                evidence_json: evidence_or(serde_json::json!({
                    "extensionCount": extension_count,
                    "newDeadlineSecs": new_deadline_secs,
                    "reason": reason,
                })),
                recovery_action: if ctx.recovery_action.is_empty() {
                    b"timeout_extended".to_vec()
                } else {
                    ctx.recovery_action.as_bytes().to_vec()
                },
                feedback: ctx.feedback.as_bytes().to_vec(),
                pty_attachable: false,
                timestamp: ts_ms,
            },
            Self::OutputTruncated {
                pid,
                lines_dropped,
                total_bytes,
                redirect_path,
                ..
            } => ah_rest_api_contract::SessionAntiHaltingEvent {
                kind: b"output_truncated".to_vec(),
                command_id: command_id_bytes(""),
                pid: *pid,
                command: command_bytes,
                classification: b"output_flood".to_vec(),
                confidence_bps: 0,
                diagnostic_level: Vec::new(),
                summary: format!(
                    "Truncated verbose output ({lines_dropped} lines dropped, {total_bytes} bytes)"
                )
                .into_bytes(),
                evidence_json: evidence_or(serde_json::json!({
                    "linesDropped": lines_dropped,
                    "totalBytes": total_bytes,
                    "redirectPath": redirect_path,
                })),
                recovery_action: b"output_truncated".to_vec(),
                feedback: ctx.feedback.as_bytes().to_vec(),
                pty_attachable: false,
                timestamp: ts_ms,
            },
            Self::FeedbackGenerated {
                feedback_kind,
                summary,
                requires_action,
                ..
            } => ah_rest_api_contract::SessionAntiHaltingEvent {
                kind: b"feedback_generated".to_vec(),
                command_id: command_id_bytes(""),
                pid: 0,
                command: command_bytes,
                classification: feedback_kind.as_bytes().to_vec(),
                confidence_bps: 0,
                diagnostic_level: Vec::new(),
                summary: summary.as_bytes().to_vec(),
                evidence_json: evidence_or(serde_json::json!({
                    "requiresAction": requires_action,
                })),
                recovery_action: b"feedback_injected".to_vec(),
                feedback: if ctx.feedback.is_empty() {
                    summary.as_bytes().to_vec()
                } else {
                    ctx.feedback.as_bytes().to_vec()
                },
                pty_attachable: false,
                timestamp: ts_ms,
            },
            Self::ProcessTerminated {
                pid,
                reason,
                signal,
                ..
            } => ah_rest_api_contract::SessionAntiHaltingEvent {
                kind: b"process_terminated".to_vec(),
                command_id: command_id_bytes(""),
                pid: *pid,
                command: command_bytes,
                classification: ctx.classification.as_bytes().to_vec(),
                confidence_bps: ctx.confidence_bps,
                diagnostic_level: ctx.diagnostic_level.as_bytes().to_vec(),
                summary: format!("Terminated stuck process (PID {pid}): {reason}").into_bytes(),
                evidence_json: evidence_or(serde_json::json!({
                    "reason": reason,
                    "signal": signal,
                })),
                recovery_action: b"process_terminated".to_vec(),
                feedback: ctx.feedback.as_bytes().to_vec(),
                pty_attachable: false,
                timestamp: ts_ms,
            },
            Self::LoopDetected {
                pattern_type,
                repetition_count,
                pattern,
                ..
            } => ah_rest_api_contract::SessionAntiHaltingEvent {
                kind: b"loop_detected".to_vec(),
                command_id: command_id_bytes(""),
                pid: 0,
                command: if ctx.command.is_empty() {
                    pattern.as_bytes().to_vec()
                } else {
                    command_bytes
                },
                classification: pattern_type.as_bytes().to_vec(),
                confidence_bps: ctx.confidence_bps,
                diagnostic_level: Vec::new(),
                summary: format!("Detected {pattern_type} ({repetition_count} repetitions)")
                    .into_bytes(),
                evidence_json: evidence_or(serde_json::json!({
                    "patternType": pattern_type,
                    "repetitionCount": repetition_count,
                })),
                recovery_action: if ctx.recovery_action.is_empty() {
                    b"notified_monitor".to_vec()
                } else {
                    ctx.recovery_action.as_bytes().to_vec()
                },
                feedback: ctx.feedback.as_bytes().to_vec(),
                pty_attachable: false,
                timestamp: ts_ms,
            },
            Self::LoopCleared { pattern_type, .. } => {
                ah_rest_api_contract::SessionAntiHaltingEvent {
                    kind: b"loop_cleared".to_vec(),
                    command_id: Vec::new(),
                    pid: 0,
                    command: Vec::new(),
                    classification: pattern_type.as_bytes().to_vec(),
                    confidence_bps: 0,
                    diagnostic_level: Vec::new(),
                    summary: format!("Loop pattern cleared ({pattern_type})").into_bytes(),
                    evidence_json: Vec::new(),
                    recovery_action: b"cleared".to_vec(),
                    feedback: Vec::new(),
                    pty_attachable: false,
                    timestamp: ts_ms,
                }
            }
            Self::StallDetected {
                stall_type,
                duration_secs,
                ..
            } => ah_rest_api_contract::SessionAntiHaltingEvent {
                kind: b"stall_detected".to_vec(),
                command_id: Vec::new(),
                pid: 0,
                command: command_bytes,
                classification: stall_type.as_bytes().to_vec(),
                confidence_bps: ctx.confidence_bps,
                diagnostic_level: Vec::new(),
                summary: format!("Detected {stall_type} after {duration_secs}s").into_bytes(),
                evidence_json: evidence_or(serde_json::json!({
                    "stallType": stall_type,
                    "stalledForSecs": duration_secs,
                })),
                recovery_action: if ctx.recovery_action.is_empty() {
                    b"notified_monitor".to_vec()
                } else {
                    ctx.recovery_action.as_bytes().to_vec()
                },
                feedback: ctx.feedback.as_bytes().to_vec(),
                pty_attachable: false,
                timestamp: ts_ms,
            },
            Self::StallCleared { stall_type, .. } => {
                ah_rest_api_contract::SessionAntiHaltingEvent {
                    kind: b"stall_cleared".to_vec(),
                    command_id: Vec::new(),
                    pid: 0,
                    command: Vec::new(),
                    classification: stall_type.as_bytes().to_vec(),
                    confidence_bps: 0,
                    diagnostic_level: Vec::new(),
                    summary: format!("Thinking stall cleared ({stall_type})").into_bytes(),
                    evidence_json: Vec::new(),
                    recovery_action: b"cleared".to_vec(),
                    feedback: Vec::new(),
                    pty_attachable: false,
                    timestamp: ts_ms,
                }
            }
            Self::StallConcluded { conclusion, .. } => {
                let class = stall_type_for(conclusion.category);
                let level = format!("{:?}", conclusion.diagnostic_level);
                let action = if !ctx.recovery_action.is_empty() {
                    ctx.recovery_action.clone()
                } else {
                    match conclusion.delivery {
                        ah_hang_diag::StallDelivery::InBand => {
                            "backgrounded_interactive_pty".to_string()
                        }
                        ah_hang_diag::StallDelivery::Monitor => "notified_monitor".to_string(),
                    }
                };
                ah_rest_api_contract::SessionAntiHaltingEvent {
                    kind: b"stall_concluded".to_vec(),
                    command_id: command_id_bytes(&conclusion.subject.command_id),
                    pid: conclusion.subject.pid,
                    command: command_bytes,
                    classification: class.as_bytes().to_vec(),
                    confidence_bps: ctx.confidence_bps,
                    diagnostic_level: level.as_bytes().to_vec(),
                    summary: format!(
                        "Concluded {class} stall after {}s ({level})",
                        conclusion.stalled_for.as_secs()
                    )
                    .into_bytes(),
                    evidence_json: evidence_or(serde_json::json!({
                        "diagnosisId": conclusion.diagnosis_id,
                        "bundlePath": conclusion.bundle_path.as_ref().map(|p| p.display().to_string()),
                        "stalledForSecs": conclusion.stalled_for.as_secs(),
                        "degraded": conclusion.degraded,
                    })),
                    recovery_action: action.into_bytes(),
                    feedback: ctx.feedback.as_bytes().to_vec(),
                    pty_attachable: ctx.pty_attachable,
                    timestamp: ts_ms,
                }
            }
            Self::StallReminded { reminder, .. } => {
                let conclusion = &reminder.diagnosis;
                let class = stall_type_for(conclusion.category);
                let level = format!("{:?}", conclusion.diagnostic_level);
                ah_rest_api_contract::SessionAntiHaltingEvent {
                    kind: b"stall_reminded".to_vec(),
                    command_id: command_id_bytes(&conclusion.subject.command_id),
                    pid: conclusion.subject.pid,
                    command: command_bytes,
                    classification: class.as_bytes().to_vec(),
                    confidence_bps: ctx.confidence_bps,
                    diagnostic_level: level.as_bytes().to_vec(),
                    summary: format!(
                        "Stall reminder #{}: {class} still blocked after {}s",
                        reminder.reminder,
                        conclusion.stalled_for.as_secs()
                    )
                    .into_bytes(),
                    evidence_json: evidence_or(serde_json::json!({
                        "diagnosisId": conclusion.diagnosis_id,
                        "bundlePath": conclusion.bundle_path.as_ref().map(|p| p.display().to_string()),
                        "stalledForSecs": conclusion.stalled_for.as_secs(),
                        "reminder": reminder.reminder,
                        "backgroundManaged": reminder.background_managed,
                    })),
                    recovery_action: if reminder.background_managed {
                        b"backgrounded_interactive_pty".to_vec()
                    } else {
                        b"notified_monitor".to_vec()
                    },
                    feedback: ctx.feedback.as_bytes().to_vec(),
                    pty_attachable: ctx.pty_attachable || reminder.background_managed,
                    timestamp: ts_ms,
                }
            }
            Self::ResumeConfirmed {
                intervention_id,
                stall_type,
                ..
            } => ah_rest_api_contract::SessionAntiHaltingEvent {
                kind: b"resume_confirmed".to_vec(),
                command_id: command_id_bytes(""),
                pid: 0,
                command: command_bytes,
                classification: stall_type.as_bytes().to_vec(),
                confidence_bps: 0,
                diagnostic_level: Vec::new(),
                summary: format!("Forward progress resumed after {stall_type} intervention")
                    .into_bytes(),
                evidence_json: evidence_or(serde_json::json!({
                    "interventionId": intervention_id,
                })),
                recovery_action: b"resumed".to_vec(),
                feedback: Vec::new(),
                pty_attachable: false,
                timestamp: ts_ms,
            },
            Self::ProgressMonitoringStarted { .. } | Self::ProgressMonitoringStopped { .. } => {
                return None;
            }
        };
        Some(ah_rest_api_contract::SessionEvent::anti_halting(event))
    }

    /// Formats this event as a Server-Sent Event (SSE) message.
    ///
    /// The format follows the SSE specification:
    /// ```text
    /// event: <event_type>
    /// data: <json_payload>
    ///
    /// ```
    #[must_use]
    pub fn to_sse_message(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        format!("event: {}\ndata: {}\n\n", self.event_type(), json)
    }
}

/// Additional session-scoped context supplied when projecting an
/// [`AntiHaltingEvent`] onto a [`ah_rest_api_contract::SessionEvent::AntiHalting`]
/// timeline record.
#[derive(Debug, Clone, Default)]
pub struct AntiHaltingTimelineContext {
    /// Monitor-assigned command identifier (e.g. `cmd-...`).
    pub command_id: String,
    /// Human-readable command line.
    pub command: String,
    /// Override classification when the event itself omits it.
    pub classification: String,
    /// Confidence in basis points (`0..=10000`).
    pub confidence_bps: u16,
    /// Diagnostic level (`L0`..`L3`).
    pub diagnostic_level: String,
    /// Pre-serialized structured evidence JSON; empty to derive from the event.
    pub evidence_json: String,
    /// Override recovery action label.
    pub recovery_action: String,
    /// Feedback delivered to the agent.
    pub feedback: String,
    /// Whether an interactive subprocess PTY can be attached right now.
    pub pty_attachable: bool,
}

fn normalize_classification(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "interactive" => "interactive".to_string(),
        "deadlock" | "deadlockorcontention" | "deadlock_or_contention" => "deadlock".to_string(),
        "waitingforevent" | "waiting_for_event" => "waiting_for_event".to_string(),
        "busyloop" | "busy_loop" => "busy_loop".to_string(),
        "network" => "network".to_string(),
        "fileio" | "file_io" => "file_io".to_string(),
        "resourcewait" | "resource_wait" => "resource_wait".to_string(),
        other => other.to_string(),
    }
}

/// Trait for emitting anti-halting events.
///
/// Implementations of this trait can send events to various destinations
/// (channels, logging systems, external APIs, etc.).
pub trait EventEmitter: Send + Sync {
    /// Emits an event.
    ///
    /// This method should be non-blocking. If the destination is full
    /// or unavailable, the event may be dropped.
    fn emit(&self, event: AntiHaltingEvent);

    /// Returns true if the emitter is still active.
    ///
    /// Returns false if the receiver has been dropped or the emitter
    /// has been shut down.
    fn is_active(&self) -> bool;
}

/// A no-op event emitter that discards all events.
///
/// Useful for testing or when event emission is disabled.
#[derive(Debug, Clone, Default)]
pub struct NoOpEventEmitter;

impl EventEmitter for NoOpEventEmitter {
    fn emit(&self, _event: AntiHaltingEvent) {
        // Intentionally do nothing
    }

    fn is_active(&self) -> bool {
        true
    }
}

/// An event emitter that sends events to a tokio mpsc channel.
///
/// This is the primary production implementation for async event handling.
#[derive(Debug, Clone)]
pub struct ChannelEventEmitter {
    sender: mpsc::Sender<AntiHaltingEvent>,
}

impl ChannelEventEmitter {
    /// Creates a new channel-based event emitter.
    #[must_use]
    pub fn new(sender: mpsc::Sender<AntiHaltingEvent>) -> Self {
        Self { sender }
    }

    /// Creates a new channel-based event emitter wrapped in an Arc.
    #[must_use]
    pub fn new_arc(sender: mpsc::Sender<AntiHaltingEvent>) -> Arc<Self> {
        Arc::new(Self::new(sender))
    }
}

impl EventEmitter for ChannelEventEmitter {
    fn emit(&self, event: AntiHaltingEvent) {
        // Use try_send to avoid blocking
        let _ = self.sender.try_send(event);
    }

    fn is_active(&self) -> bool {
        !self.sender.is_closed()
    }
}

/// An event emitter that forwards the **escalation ladder** to the agent
/// notification channel.
///
/// Every event is passed through [`AntiHaltingEvent::ladder_event`] and only
/// ladder events are forwarded, so the receiving side never sees the monitor's
/// other traffic (output truncation, feedback, loop detection). The receiver is
/// the class-1 consumer in `ah-notification-routing`
/// (`AntiHaltingChannel::run`), which publishes a conclusion and nothing else.
///
/// The channel is **unbounded** on purpose. Ladder events are a handful per
/// stalled command, so memory is not the risk; dropping one is. A bounded
/// channel with `try_send` — what [`ChannelEventEmitter`] does for the SSE
/// stream, where a dropped update is cosmetic — would drop a conclusion under
/// back-pressure, which is the silence this channel exists to remove.
///
/// Install it next to any other emitter with [`BroadcastEventEmitter`].
#[derive(Debug, Clone)]
pub struct LadderEventForwarder {
    sender: mpsc::UnboundedSender<LadderEvent>,
}

impl LadderEventForwarder {
    /// Forward into `sender`.
    #[must_use]
    pub fn new(sender: mpsc::UnboundedSender<LadderEvent>) -> Self {
        Self { sender }
    }

    /// A forwarder and the receiver its ladder events arrive on.
    #[must_use]
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<LadderEvent>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self::new(sender), receiver)
    }
}

/// An event emitter that forwards the **behavioural** detectors' conclusions
/// to the agent notification channel.
///
/// [`LadderEventForwarder`]'s counterpart for the loop detector and the
/// thinking-stall detector: every event is passed through
/// [`AntiHaltingEvent::behaviour_event`] and only a conclusion or its
/// clearing is forwarded, so the receiving side never sees the monitor's
/// other traffic. The receiver is the class-1 consumer in
/// `ah-notification-routing` (`AntiHaltingChannel::run_behaviour`), which
/// publishes `loop.detected` / `thinking.stall` and retracts them.
///
/// Unbounded for the same reason as the ladder's: a handful of events per
/// session, and dropping one would drop a conclusion or — worse — a
/// retraction, leaving a line standing about a loop that has stopped.
#[derive(Debug, Clone)]
pub struct BehaviourEventForwarder {
    sender: mpsc::UnboundedSender<BehaviourEvent>,
}

impl BehaviourEventForwarder {
    /// Forward into `sender`.
    #[must_use]
    pub fn new(sender: mpsc::UnboundedSender<BehaviourEvent>) -> Self {
        Self { sender }
    }

    /// A forwarder and the receiver its behavioural events arrive on.
    #[must_use]
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<BehaviourEvent>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self::new(sender), receiver)
    }
}

impl EventEmitter for BehaviourEventForwarder {
    fn emit(&self, event: AntiHaltingEvent) {
        if let Some(behaviour) = event.behaviour_event() {
            if self.sender.send(behaviour).is_err() {
                tracing::warn!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_behaviour",
                    event_type = event.event_type(),
                    "the notification channel's behavioural receiver is gone; this detector \
                     conclusion reaches no agent"
                );
            }
        }
    }

    fn is_active(&self) -> bool {
        !self.sender.is_closed()
    }
}

impl EventEmitter for LadderEventForwarder {
    fn emit(&self, event: AntiHaltingEvent) {
        if let Some(ladder) = event.ladder_event() {
            if self.sender.send(ladder).is_err() {
                tracing::warn!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_ladder",
                    event_type = event.event_type(),
                    "the notification channel's ladder receiver is gone; this ladder event \
                     reaches no agent"
                );
            }
        }
    }

    fn is_active(&self) -> bool {
        !self.sender.is_closed()
    }
}

/// An event emitter that logs events using tracing.
///
/// Useful for debugging or when a simple logging destination is desired.
#[derive(Debug, Clone, Default)]
pub struct LoggingEventEmitter;

impl EventEmitter for LoggingEventEmitter {
    fn emit(&self, event: AntiHaltingEvent) {
        tracing::info!(
            event_type = event.event_type(),
            pid = ?event.pid(),
            "Anti-halting event: {:?}",
            event
        );
    }

    fn is_active(&self) -> bool {
        true
    }
}

/// An event emitter that broadcasts to multiple underlying emitters.
///
/// Useful when events need to be sent to multiple destinations.
pub struct BroadcastEventEmitter {
    emitters: Vec<Arc<dyn EventEmitter>>,
}

impl BroadcastEventEmitter {
    /// Creates a new broadcast emitter with the given underlying emitters.
    #[must_use]
    pub fn new(emitters: Vec<Arc<dyn EventEmitter>>) -> Self {
        Self { emitters }
    }

    /// Adds an emitter to the broadcast list.
    pub fn add_emitter(&mut self, emitter: Arc<dyn EventEmitter>) {
        self.emitters.push(emitter);
    }
}

impl EventEmitter for BroadcastEventEmitter {
    fn emit(&self, event: AntiHaltingEvent) {
        for emitter in &self.emitters {
            emitter.emit(event.clone());
        }
    }

    fn is_active(&self) -> bool {
        self.emitters.iter().any(|e| e.is_active())
    }
}

impl std::fmt::Debug for BroadcastEventEmitter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BroadcastEventEmitter")
            .field("emitter_count", &self.emitters.len())
            .finish()
    }
}

/// Returns the current Unix timestamp in seconds.
fn current_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Helper functions for creating events with current timestamp.
impl AntiHaltingEvent {
    /// Creates a DiagnosticStarted event.
    #[must_use]
    pub fn diagnostic_started(pid: u32, level: u8) -> Self {
        Self::DiagnosticStarted {
            pid,
            level,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates a DiagnosticComplete event.
    #[must_use]
    pub fn diagnostic_complete(
        pid: u32,
        category: impl Into<String>,
        confidence: f32,
        requires_intervention: bool,
    ) -> Self {
        Self::DiagnosticComplete {
            pid,
            category: category.into(),
            confidence,
            requires_intervention,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates a TimeoutExtended event.
    #[must_use]
    pub fn timeout_extended(
        pid: u32,
        reason: impl Into<String>,
        new_deadline_secs: u64,
        extension_count: u32,
    ) -> Self {
        Self::TimeoutExtended {
            pid,
            reason: reason.into(),
            new_deadline_secs,
            extension_count,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates an OutputTruncated event.
    #[must_use]
    pub fn output_truncated(
        pid: u32,
        lines_dropped: usize,
        total_bytes: usize,
        redirect_path: Option<String>,
    ) -> Self {
        Self::OutputTruncated {
            pid,
            lines_dropped,
            total_bytes,
            redirect_path,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates a FeedbackGenerated event.
    #[must_use]
    pub fn feedback_generated(
        feedback_kind: impl Into<String>,
        summary: impl Into<String>,
        requires_action: bool,
    ) -> Self {
        Self::FeedbackGenerated {
            feedback_kind: feedback_kind.into(),
            summary: summary.into(),
            requires_action,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates a ProcessTerminated event.
    #[must_use]
    pub fn process_terminated(pid: u32, reason: impl Into<String>, signal: Option<i32>) -> Self {
        Self::ProcessTerminated {
            pid,
            reason: reason.into(),
            signal,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates a LoopDetected event.
    #[must_use]
    pub fn loop_detected(
        pattern_type: impl Into<String>,
        repetition_count: usize,
        pattern: impl Into<String>,
    ) -> Self {
        Self::LoopDetected {
            pattern_type: pattern_type.into(),
            repetition_count,
            pattern: pattern.into(),
            conclusion: None,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates a StallDetected event.
    #[must_use]
    pub fn stall_detected(stall_type: impl Into<String>, duration_secs: u64) -> Self {
        Self::StallDetected {
            stall_type: stall_type.into(),
            duration_secs,
            conclusion: None,
            timestamp_secs: current_timestamp(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_event_type() {
        let event = AntiHaltingEvent::diagnostic_started(123, 1);
        assert_eq!(event.event_type(), "diagnostic_started");

        let event = AntiHaltingEvent::timeout_extended(123, "progress detected", 1000, 1);
        assert_eq!(event.event_type(), "timeout_extended");
    }

    #[test]
    fn test_event_pid() {
        let event = AntiHaltingEvent::diagnostic_started(123, 1);
        assert_eq!(event.pid(), Some(123));

        let event = AntiHaltingEvent::loop_detected("command_loop", 5, "git status");
        assert_eq!(event.pid(), None);
    }

    #[test]
    fn test_event_timestamp() {
        let before = current_timestamp();
        let event = AntiHaltingEvent::diagnostic_started(123, 1);
        let after = current_timestamp();

        assert!(event.timestamp() >= before);
        assert!(event.timestamp() <= after);
    }

    #[test]
    fn test_event_serialization() {
        let event = AntiHaltingEvent::diagnostic_complete(123, "Interactive", 0.95, true);

        let json = serde_json::to_string(&event);
        assert!(json.is_ok());

        let json_str = json.unwrap_or_default();
        assert!(json_str.contains("\"type\":\"diagnostic_complete\""));
        assert!(json_str.contains("\"pid\":123"));
        assert!(json_str.contains("\"category\":\"Interactive\""));
    }

    #[test]
    fn test_sse_message_format() {
        let event = AntiHaltingEvent::feedback_generated("stuck_process", "Process stuck", true);

        let sse = event.to_sse_message();

        assert!(sse.starts_with("event: feedback_generated\ndata: "));
        assert!(sse.ends_with("\n\n"));
    }

    #[test]
    fn test_noop_emitter() {
        let emitter = NoOpEventEmitter;
        assert!(emitter.is_active());
        emitter.emit(AntiHaltingEvent::diagnostic_started(123, 1));
        // Should not panic or do anything
    }

    #[test]
    fn test_channel_emitter() {
        let (tx, mut rx) = mpsc::channel(10);
        let emitter = ChannelEventEmitter::new(tx);

        assert!(emitter.is_active());

        emitter.emit(AntiHaltingEvent::diagnostic_started(123, 1));

        let received = rx.try_recv();
        assert!(received.is_ok());
        assert_eq!(received.map(|e| e.pid()), Ok(Some(123)));
    }

    #[test]
    fn test_channel_emitter_inactive_when_closed() {
        let (tx, rx) = mpsc::channel::<AntiHaltingEvent>(10);
        let emitter = ChannelEventEmitter::new(tx);

        drop(rx);

        assert!(!emitter.is_active());
    }

    #[test]
    fn test_broadcast_emitter() {
        let (tx1, mut rx1) = mpsc::channel(10);
        let (tx2, mut rx2) = mpsc::channel(10);

        let emitter1: Arc<dyn EventEmitter> = Arc::new(ChannelEventEmitter::new(tx1));
        let emitter2: Arc<dyn EventEmitter> = Arc::new(ChannelEventEmitter::new(tx2));

        let broadcast = BroadcastEventEmitter::new(vec![emitter1, emitter2]);
        assert!(broadcast.is_active());

        broadcast.emit(AntiHaltingEvent::diagnostic_started(123, 1));

        assert!(rx1.try_recv().is_ok());
        assert!(rx2.try_recv().is_ok());
    }

    #[test]
    fn test_event_creation_helpers() {
        let _ = AntiHaltingEvent::diagnostic_started(123, 0);
        let _ = AntiHaltingEvent::diagnostic_complete(123, "Network", 0.8, false);
        let _ = AntiHaltingEvent::timeout_extended(123, "I/O activity detected", 2000, 3);
        let _ = AntiHaltingEvent::output_truncated(123, 5000, 1000000, Some("/tmp/out.log".into()));
        let _ = AntiHaltingEvent::feedback_generated("loop_detected", "Detected loop", true);
        let _ = AntiHaltingEvent::process_terminated(123, "No progress", Some(9));
        let _ = AntiHaltingEvent::loop_detected("command_loop", 5, "git status");
        let _ = AntiHaltingEvent::stall_detected("analysis_paralysis", 300);
    }

    #[test]
    fn test_logging_emitter() {
        let emitter = LoggingEventEmitter;
        assert!(emitter.is_active());
        emitter.emit(AntiHaltingEvent::diagnostic_started(123, 1));
        // Should not panic, just logs
    }

    // A stall incident carries a session/intervention identity and its
    // resume-confirmed recovery projects onto the objective SessionEvent the
    // prevented-halts metric counts; detections do NOT project (the metric
    // counts recoveries, not detections). Session-Analytics M1;
    // specs/Prevented-Halts-Metric.md.
    #[test]
    fn resume_confirmed_incident_projects_onto_session_event() {
        let incident = StallIncident::open("sess-x", "interactive");
        assert!(incident.intervention_id.starts_with("intervention-"));
        assert_eq!(incident.session_id, "sess-x");

        let resume = incident.resume_confirmed();
        assert_eq!(resume.event_type(), "resume_confirmed");
        assert_eq!(resume.pid(), None);

        let session_event = resume
            .to_session_event()
            .expect("resume-confirmed projects onto a SessionEvent");
        match session_event {
            ah_rest_api_contract::SessionEvent::AntiHaltingResumeConfirmed(ev) => {
                assert_eq!(
                    String::from_utf8_lossy(&ev.intervention_id),
                    incident.intervention_id
                );
                assert_eq!(String::from_utf8_lossy(&ev.stall_type), "interactive");
            }
            other => panic!("expected AntiHaltingResumeConfirmed, got {other:?}"),
        }

        // A detection event does NOT project — the metric counts recoveries.
        assert!(
            AntiHaltingEvent::stall_detected("analysis_paralysis", 300)
                .to_session_event()
                .is_none()
        );
    }

    /// `try_confirm` closes an incident only on an action that shows
    /// progress: a successful exit or a file write — not a failed or killed
    /// command, which is how an abandoned stall usually ends.
    #[test]
    fn try_confirm_requires_forward_progress() {
        let incident = StallIncident::open("sess-y", stall_type_for(BlockedCategory::Interactive));
        assert_eq!(incident.stall_type, "interactive");
        for (action, progress) in [
            (
                RecoveryAction::CommandEnded {
                    exit_code: Some(0),
                    signal: None,
                },
                true,
            ),
            (
                RecoveryAction::CommandEnded {
                    exit_code: Some(1),
                    signal: None,
                },
                false,
            ),
            (
                RecoveryAction::CommandEnded {
                    exit_code: None,
                    signal: Some(9),
                },
                false,
            ),
            (
                RecoveryAction::CommandEnded {
                    exit_code: None,
                    signal: None,
                },
                false,
            ),
            (
                RecoveryAction::FileWritten {
                    path: "/repo/src/lib.rs",
                    bytes_written: 12,
                },
                true,
            ),
        ] {
            let confirmed = incident.try_confirm(&action);
            assert_eq!(confirmed.is_some(), progress, "{action:?}");
            if let Some(AntiHaltingEvent::ResumeConfirmed {
                intervention_id, ..
            }) = confirmed
            {
                assert_eq!(intervention_id, incident.intervention_id);
            }
        }
    }

    #[test]
    fn stall_incidents_get_distinct_intervention_ids() {
        let a = StallIncident::open("s", "deadlock");
        let b = StallIncident::open("s", "deadlock");
        assert_ne!(a.intervention_id, b.intervention_id);
    }

    #[test]
    fn to_timeline_session_event_projects_anti_halting_events_with_context() {
        let ctx = AntiHaltingTimelineContext {
            command_id: "cmd-77".to_string(),
            command: "cargo test --workspace".to_string(),
            confidence_bps: 9400,
            diagnostic_level: "L2".to_string(),
            evidence_json: serde_json::json!({
                "stdoutTail": ["running 12 tests", "test db::pool_lock ..."],
                "blockedState": "futex_wait_queue (2 threads)",
            })
            .to_string(),
            recovery_action: "backgrounded_interactive_pty".to_string(),
            feedback: "Command moved to interactive PTY".to_string(),
            pty_attachable: true,
            ..Default::default()
        };

        let conclusion = StallConclusion {
            subject: StallSubject::new("cmd-77", 4242),
            diagnosis_id: "diag-77".to_string(),
            bundle_path: Some(std::path::PathBuf::from("/tmp/bundle-77.json")),
            category: BlockedCategory::Interactive,
            diagnostic_level: DiagnosticLevel::L2,
            degraded: false,
            stalled_for: std::time::Duration::from_secs(45),
            delivery: ah_hang_diag::StallDelivery::InBand,
        };
        let event = AntiHaltingEvent::StallConcluded {
            conclusion,
            timestamp_secs: 1_700_000_000,
        };
        let projected =
            event.to_timeline_session_event(&ctx).expect("StallConcluded should project");
        match projected {
            ah_rest_api_contract::SessionEvent::AntiHalting(ev) => {
                assert_eq!(ev.kind, b"stall_concluded");
                assert_eq!(ev.command_id, b"cmd-77");
                assert_eq!(ev.pid, 4242);
                assert_eq!(ev.command, b"cargo test --workspace");
                assert_eq!(ev.classification, b"interactive");
                assert_eq!(ev.confidence_bps, 9400);
                assert_eq!(ev.diagnostic_level, b"L2");
                assert_eq!(ev.recovery_action, b"backgrounded_interactive_pty");
                assert!(ev.pty_attachable);
                assert_eq!(ev.timestamp, 1_700_000_000_000);
            }
            other => panic!("expected AntiHalting, got {other:?}"),
        }

        // Lifecycle start/stop stay out of the session feed.
        let started = AntiHaltingEvent::ProgressMonitoringStarted {
            pid: 4242,
            command_id: "cmd-77".to_string(),
            timeout_secs: 30,
            timestamp_secs: 1_700_000_000,
        };
        assert!(started.to_timeline_session_event(&ctx).is_none());

        // TimeoutExtended projects with legitimate_progress.
        let extended = AntiHaltingEvent::TimeoutExtended {
            pid: 4242,
            reason: "CPU + file I/O progressing".to_string(),
            new_deadline_secs: 1_700_000_120,
            extension_count: 2,
            timestamp_secs: 1_700_000_060,
        };
        match extended
            .to_timeline_session_event(&AntiHaltingTimelineContext::default())
            .expect("TimeoutExtended should project")
        {
            ah_rest_api_contract::SessionEvent::AntiHalting(ev) => {
                assert_eq!(ev.kind, b"timeout_extended");
                assert_eq!(ev.classification, b"legitimate_progress");
                assert_eq!(ev.recovery_action, b"timeout_extended");
                assert!(!ev.pty_attachable);
            }
            other => panic!("expected AntiHalting, got {other:?}"),
        }

        // Existing to_session_event stays strictly ResumeConfirmed-only.
        assert!(event.to_session_event().is_none());
    }
}
