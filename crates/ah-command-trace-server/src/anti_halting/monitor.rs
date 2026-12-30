// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Anti-halting monitor implementation.
//!
//! This module provides [`AntiHaltingMonitor`], the central orchestration component
//! that coordinates all diagnostic subsystems for process monitoring and hang detection.
//!
//! # Architecture
//!
//! The monitor integrates multiple subsystems:
//!
//! ```text
//! ┌───────────────────────────────────────────────────────────────┐
//! │                    AntiHaltingMonitor                         │
//! │                                                               │
//! │  ┌─────────────┐  ┌─────────────┐  ┌─────────────────────┐  │
//! │  │ OutputGuard │  │LoopDetector │  │   StallDetector     │  │
//! │  │             │  │             │  │                     │  │
//! │  │ - Line cap  │  │ - History   │  │ - Workspace state   │  │
//! │  │ - Byte cap  │  │ - Patterns  │  │ - API calls         │  │
//! │  │ - Head/Tail │  │ - Threshold │  │ - File operations   │  │
//! │  └─────────────┘  └─────────────┘  └─────────────────────┘  │
//! │                                                               │
//! │  ┌─────────────────────────────────────────────────────────┐ │
//! │  │                   Process Monitoring                     │ │
//! │  │                                                          │ │
//! │  │  - PID tracking                                          │ │
//! │  │  - Timeout management                                    │ │
//! │  │  - HangDiagnosticEngine (ah-hang-diag): L0→L3 ladder,    │ │
//! │  │    EWMA progress, evidence bundle — on its own thread    │ │
//! │  │  - Conclusion: redacted bundle + StallConcluded          │ │
//! │  └─────────────────────────────────────────────────────────┘ │
//! │                                                               │
//! │  ┌─────────────────────────────────────────────────────────┐ │
//! │  │                    Event Emission                        │ │
//! │  │                                                          │ │
//! │  │  - SSE events for real-time updates                      │ │
//! │  │  - Agent feedback generation                             │ │
//! │  └─────────────────────────────────────────────────────────┘ │
//! └───────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Usage
//!
//! ```ignore
//! use ah_command_trace_server::anti_halting::{
//!     AntiHaltingConfig, AntiHaltingMonitor, AgentFeedback,
//! };
//!
//! let config = AntiHaltingConfig::default();
//! let mut monitor = AntiHaltingMonitor::new(config);
//!
//! // Start monitoring a command
//! monitor.start_command(pid, "cargo build")?;
//!
//! // Process output as it arrives
//! if let Some(feedback) = monitor.process_output(output_chunk)? {
//!     // Handle the feedback (inject into agent context, etc.)
//! }
//!
//! // Check for hang conditions periodically. Past the deadline this starts
//! // the HangDiagnosticEngine on its own thread and returns at once; a later
//! // check extends the deadline (progress) or concludes the stall.
//! if let Some(check) = monitor.check_hang_conditions()? {
//!     if let Some(conclusion) = check.conclusion {
//!         // The stall was concluded: the redacted bundle is persisted and
//!         // `StallConcluded` was emitted.
//!     }
//! }
//!
//! // Command completed
//! monitor.stop_command(exit_code)?;
//! ```

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::time::{Duration, Instant};

use ah_hang_diag::{
    ArtifactStore, BehaviourConclusion, BehaviourPattern, BlockedCategory, Classification,
    DiagError, DiagnosisOutcome, DiagnosisProgress, DiagnosisRequest, DiagnosticLevel,
    HangDiagnosticEngine, HangEvidenceBundle, OutputSample, StallConclusion, StallDelivery,
    StallReminder, StallSubject, Verdict, redact_evidence_bundle_with,
};
use ah_loop_detector::{AgentAction, LoopDetector, TestResult};
use ah_output_guard::{OutputGuard, OutputSummary};
use ah_stall_detector::{StallDetector, StallType, WorkspaceState};
use thiserror::Error;

use super::config::AntiHaltingConfig;
use super::events::{AntiHaltingEvent, EventEmitter, NoOpEventEmitter, uuid_v4_like};
use super::feedback::{
    AgentFeedback, feedback_from_classification, feedback_from_loop_pattern, feedback_from_stall,
};
use super::process_timeouts::{MonitorClock, ReminderSchedule, SystemClock};

/// The most output kept per command for the evidence bundle's sample and
/// prompt detection.
const OUTPUT_TAIL_BYTES: usize = 16 * 1024;

/// Diagnostic progress events buffered between the engine thread and the
/// monitor. Progress is diagnostic detail: when the buffer is full, further
/// events are dropped rather than ever blocking the diagnosis.
const PROGRESS_BUFFER: usize = 32;

/// How long past the engine's own hard cap (`[anti_halting.diagnostics]
/// budget`) the monitor waits for a diagnosis before abandoning it. The
/// engine bounds every level it runs, so this only fires on a defect (a
/// platform read or helper that never returns); without it such a defect
/// would leave the stall unconcluded forever (`specs/Agent-Anti-Halting.md`
/// § "Safety Invariants" 3).
const DIAGNOSIS_GRACE: Duration = Duration::from_secs(3);

/// A diagnosis running on its own thread for the monitored command.
///
/// The engine shares nothing mutable with the monitor
/// (`specs/Agent-Anti-Halting.md` § "Isolation Between Diagnostic and Control
/// Paths"): it reports through two bounded channels and reads the command's
/// output counter. Dropping this (the command stopped, the monitor went
/// away) cancels the diagnosis; the thread finishes its current step and
/// exits on its own — nothing waits for it.
struct InFlightDiagnosis {
    progress: Receiver<DiagnosisProgress>,
    result: Receiver<Result<DiagnosisOutcome, DiagError>>,
    cancel: Arc<AtomicBool>,
    /// What the diagnosis decides: the command's deadline, or a reminder.
    purpose: DiagnosisPurpose,
    progress_aware: bool,
    started_at: Instant,
    /// When the monitor stops waiting: the engine's hard cap plus
    /// [`DIAGNOSIS_GRACE`].
    abandon_after: Duration,
}

impl Drop for InFlightDiagnosis {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Why a diagnosis was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiagnosisPurpose {
    /// The command passed its deadline: the diagnosis extends it or concludes
    /// the stall.
    Deadline,
    /// The concluded command's next reminder is due: the diagnosis is what the
    /// reminder restates.
    Reminder,
}

/// What polling an in-flight diagnosis found.
enum DiagnosisPoll {
    /// Still running.
    Pending,
    /// Finished (or its thread died without a result). Boxed: the outcome
    /// carries a whole evidence bundle.
    Done(Box<Result<DiagnosisOutcome, DiagError>>),
}

/// Errors that can occur during monitor operations.
#[derive(Debug, Error)]
pub enum MonitorError {
    /// No process is currently being monitored.
    #[error("no process is currently being monitored")]
    NoActiveProcess,

    /// Process monitoring already active.
    #[error("process monitoring already active for pid {0}")]
    AlreadyMonitoring(u32),

    /// Output guard error.
    #[error("output guard error: {0}")]
    OutputGuard(#[from] ah_output_guard::GuardError),

    /// Diagnostic error.
    #[error("diagnostic error: {0}")]
    Diagnostic(String),

    /// Process inspection error.
    #[error("process inspection error: {0}")]
    Inspection(String),

    /// Configuration error.
    #[error("configuration error: {0}")]
    Configuration(String),

    /// A reminder was asked for a command whose stall was not concluded:
    /// there is no standing condition to restate.
    #[error("the monitored command's stall was not concluded; there is nothing to remind about")]
    NotConcluded,
}

/// Result type for monitor operations.
pub type MonitorResult<T> = Result<T, MonitorError>;

/// State of a monitored process.
struct MonitoredProcess {
    /// Process ID.
    pid: u32,

    /// Monitor-assigned identity of this monitored command instance, carried
    /// on every event that a consumer keys a standing condition by. Unlike the
    /// pid it is never reused.
    command_id: String,

    /// The stall already concluded for this command, if any. A command is
    /// concluded at most once: re-running the ladder on a command whose stall
    /// was already reported must not write a second bundle or report it again.
    concluded: Option<StallConclusion>,

    /// When the concluded command's reminders are due
    /// (`[anti_halting.process_timeouts]`); started at the conclusion.
    reminders: Option<ReminderSchedule>,

    /// When the stall was concluded, on the monitor's clock: a reminder's
    /// elapsed time is the conclusion's plus the time since, on that clock.
    concluded_at: Option<Instant>,

    /// Command string.
    command: String,

    /// When monitoring started.
    started_at: Instant,

    /// Current deadline for timeout.
    deadline: Instant,

    /// Number of timeout extensions granted.
    extension_count: u32,

    /// Output guard for this process; `None` once it panicked and was
    /// retired ([`run_output_guard`]). The command stays monitored without
    /// it.
    output_guard: Option<OutputGuard>,

    /// Whether output has been truncated.
    output_truncated: bool,

    /// Total output bytes processed.
    output_bytes: usize,

    /// The same total, shared read-only with the diagnostic engine as a
    /// progress signal.
    output_counter: Arc<AtomicU64>,

    /// Set while the command's output is unknown
    /// ([`AntiHaltingMonitor::set_output_unknown`]), shared read-only with
    /// the diagnostic engine like [`Self::output_counter`].
    output_unknown: Arc<AtomicBool>,

    /// The last [`OUTPUT_TAIL_BYTES`] of output, for the evidence bundle.
    output_tail: VecDeque<u8>,

    /// The diagnosis running for this command, if any.
    diagnosis: Option<InFlightDiagnosis>,

    /// The `auto_background` takeover detached this command from the agent
    /// and the session's background manager owns its tree
    /// ([`AntiHaltingMonitor::record_taken_over`]). Carried on every
    /// reminder, which is what decides whether the reminder may name the
    /// commands that drive a background process.
    taken_over: bool,
}

impl MonitoredProcess {
    fn new(pid: u32, command: String, config: &AntiHaltingConfig) -> Self {
        let output_guard = OutputGuard::new(config.to_output_guard_config());
        let now = Instant::now();

        Self {
            pid,
            command_id: format!("cmd-{}", uuid_v4_like()),
            concluded: None,
            reminders: None,
            concluded_at: None,
            command,
            started_at: now,
            deadline: now + config.initial_timeout,
            extension_count: 0,
            output_guard: Some(output_guard),
            output_truncated: false,
            output_bytes: 0,
            output_counter: Arc::new(AtomicU64::new(0)),
            output_unknown: Arc::new(AtomicBool::new(false)),
            output_tail: VecDeque::with_capacity(OUTPUT_TAIL_BYTES),
            diagnosis: None,
            taken_over: false,
        }
    }

    fn record_output(&mut self, chunk: &[u8]) {
        self.output_counter.fetch_add(
            u64::try_from(chunk.len()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        let keep = chunk.len().min(OUTPUT_TAIL_BYTES);
        let excess = (self.output_tail.len() + keep).saturating_sub(OUTPUT_TAIL_BYTES);
        self.output_tail.drain(..excess.min(self.output_tail.len()));
        self.output_tail.extend(&chunk[chunk.len() - keep..]);
    }

    fn recent_output(&self) -> Option<String> {
        if self.output_tail.is_empty() {
            return None;
        }
        let (front, back) = self.output_tail.as_slices();
        let mut bytes = Vec::with_capacity(self.output_tail.len());
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn poll_diagnosis(&mut self) -> Option<DiagnosisPoll> {
        let diagnosis = self.diagnosis.as_ref()?;
        Some(match diagnosis.result.try_recv() {
            Ok(result) => DiagnosisPoll::Done(Box::new(result)),
            Err(TryRecvError::Empty)
                if diagnosis.started_at.elapsed() > diagnosis.abandon_after =>
            {
                DiagnosisPoll::Done(Box::new(Err(DiagError::InspectionError(format!(
                    "the diagnostic engine did not finish within {} ms (its {} ms budget plus \
                     grace) and was abandoned",
                    diagnosis.abandon_after.as_millis(),
                    diagnosis.abandon_after.saturating_sub(DIAGNOSIS_GRACE).as_millis()
                )))))
            }
            Err(TryRecvError::Empty) => DiagnosisPoll::Pending,
            Err(TryRecvError::Disconnected) => {
                DiagnosisPoll::Done(Box::new(Err(DiagError::InspectionError(
                    "the diagnostic engine thread ended without a result".to_string(),
                ))))
            }
        })
    }

    /// Re-arm the deadline without counting an extension.
    fn rearm(&mut self, after: Duration) {
        self.deadline = Instant::now() + after;
    }

    fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    fn is_past_deadline(&self) -> bool {
        Instant::now() > self.deadline
    }

    fn time_until_deadline(&self) -> Option<Duration> {
        self.deadline.checked_duration_since(Instant::now())
    }

    fn extend_deadline(&mut self, duration: Duration) {
        self.deadline = Instant::now() + duration;
        // Unbounded since AAH-AREQ3 (a working command is extended at every
        // deadline), so saturate rather than overflow.
        self.extension_count = self.extension_count.saturating_add(1);
    }
}

/// The main anti-halting monitor that orchestrates all diagnostic subsystems.
///
/// This struct maintains state for:
/// - Currently monitored process (if any)
/// - Loop detector for command patterns
/// - Stall detector for agent activity patterns
/// - Event emitter for real-time updates
pub struct AntiHaltingMonitor {
    /// Configuration.
    config: AntiHaltingConfig,

    /// Currently monitored process, if any.
    active_process: Option<MonitoredProcess>,

    /// Loop detector for command patterns.
    loop_detector: LoopDetector,

    /// Stall detector for agent activity patterns.
    stall_detector: StallDetector,

    /// Event emitter for SSE updates.
    event_emitter: Arc<dyn EventEmitter>,

    /// Accumulated feedback to be returned.
    pending_feedback: Vec<AgentFeedback>,

    /// The diagnostic escalation ladder run when a command passes its
    /// deadline.
    engine: Arc<HangDiagnosticEngine>,

    /// The time the reminder schedule runs on ([`SystemClock`] unless a test
    /// drives it).
    clock: Arc<dyn MonitorClock>,

    /// How the next conclusion reaches the agent, as the monitor's owner
    /// resolved it ([`super::ProcessTimeouts::resolve`]).
    stall_delivery: StallDelivery,

    /// The loop pattern currently **standing** for this monitor, if one is:
    /// what [`Self::check_loop_detection`] last published as a conclusion.
    ///
    /// The detector keeps answering with the same pattern on every check for
    /// as long as its history holds the repeats, so without this a consumer
    /// would get one notification per check. A conclusion is emitted when a
    /// pattern becomes standing (or changes to a different one) and a
    /// clearing when the detector stops seeing one — the exactly-once and
    /// retraction contract of `specs/Agent-Notification-Channel.md` § "1.
    /// Halting and stall detection", enforced here rather than left to each
    /// consumer.
    standing_loop: Option<BehaviourPattern>,

    /// The thinking-stall pattern currently standing, as [`Self::standing_loop`].
    standing_thinking_stall: Option<BehaviourPattern>,

    /// Whether the `[anti_halting.thinking_stall] warning_timeout` advisory
    /// has already been logged for the current baseline, so a check every
    /// sampling interval does not repeat it.
    stall_warning_logged: bool,

    /// When the thinking-stall detector last saw the agent **do** anything
    /// (a model turn or a file read); `None` until it has.
    ///
    /// A thinking stall is the agent still working and getting nowhere. An
    /// agent that has gone quiet altogether is the `complete_stall` case,
    /// which is deliberately not published because it cannot be told from a
    /// session idling between human turns — and the same objection applies
    /// to a session whose agent made ten tool calls and then stopped while
    /// its human went to lunch. So a conclusion needs activity in the last
    /// `[anti_halting.thinking_stall] warning_timeout`: recent enough that
    /// somebody is still working.
    last_activity: Option<Instant>,
}

impl AntiHaltingMonitor {
    /// Creates a new anti-halting monitor with the given configuration and
    /// the diagnostic engine for this platform, configured from
    /// [`AntiHaltingConfig::diagnostics`].
    #[must_use]
    pub fn new(config: AntiHaltingConfig) -> Self {
        let engine = Arc::new(HangDiagnosticEngine::for_current_platform(
            config.to_engine_config(),
        ));
        Self::with_engine(config, engine)
    }

    /// Creates a monitor that runs `engine` — one engine can serve every
    /// monitor of a process; tests substitute a scripted backend.
    #[must_use]
    pub fn with_engine(config: AntiHaltingConfig, engine: Arc<HangDiagnosticEngine>) -> Self {
        let loop_detector = LoopDetector::new(config.to_loop_detector_config());
        let stall_detector = StallDetector::new(config.to_stall_detector_config());

        Self {
            config,
            active_process: None,
            loop_detector,
            stall_detector,
            event_emitter: Arc::new(NoOpEventEmitter),
            pending_feedback: Vec::new(),
            engine,
            clock: Arc::new(SystemClock),
            stall_delivery: StallDelivery::Monitor,
            standing_loop: None,
            standing_thinking_stall: None,
            stall_warning_logged: false,
            last_activity: None,
        }
    }

    /// Run the reminder schedule on `clock` instead of real time.
    pub fn set_clock(&mut self, clock: Arc<dyn MonitorClock>) {
        self.clock = clock;
    }

    /// How a conclusion of the monitored command reaches the agent — the
    /// delivery `[anti_halting.process_timeouts]` resolved for it
    /// ([`super::ProcessTimeouts::resolve`]). The monitor's owner sets it
    /// before each check, since what it rests on (whether the command still
    /// blocks a foreground tool call, what the agent's capability record says)
    /// can change while the command runs; the conclusion records the delivery
    /// in force when it is reached.
    pub fn set_stall_delivery(&mut self, delivery: StallDelivery) {
        self.stall_delivery = delivery;
    }

    /// The delivery the next conclusion records.
    #[must_use]
    pub fn stall_delivery(&self) -> StallDelivery {
        self.stall_delivery
    }

    /// The monitored command's conclusion, once its stall was concluded.
    #[must_use]
    pub fn concluded(&self) -> Option<&StallConclusion> {
        self.active_process.as_ref().and_then(|process| process.concluded.as_ref())
    }

    /// The number of reminders sent for the concluded command, if it was
    /// concluded.
    #[must_use]
    pub fn reminders_sent(&self) -> Option<u32> {
        self.active_process
            .as_ref()
            .and_then(|process| process.reminders.as_ref())
            .map(ReminderSchedule::sent)
    }

    /// When the concluded command's next reminder is due, on the monitor's
    /// clock.
    #[must_use]
    pub fn next_reminder_due(&self) -> Option<Instant> {
        self.active_process
            .as_ref()
            .and_then(|process| process.reminders.as_ref())
            .map(ReminderSchedule::due)
    }

    /// The diagnostic engine.
    #[must_use]
    pub fn engine(&self) -> &Arc<HangDiagnosticEngine> {
        &self.engine
    }

    /// Whether a diagnosis is running for the monitored command.
    #[must_use]
    pub fn diagnosis_in_flight(&self) -> bool {
        self.active_process.as_ref().is_some_and(|process| process.diagnosis.is_some())
    }

    /// Creates a new anti-halting monitor with default configuration.
    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new(AntiHaltingConfig::default())
    }

    /// Sets the event emitter for SSE updates.
    pub fn set_event_emitter(&mut self, emitter: Arc<dyn EventEmitter>) {
        self.event_emitter = emitter;
    }

    /// Returns a reference to the configuration.
    #[must_use]
    pub fn config(&self) -> &AntiHaltingConfig {
        &self.config
    }

    /// Returns true if a process is currently being monitored.
    #[must_use]
    pub fn is_monitoring(&self) -> bool {
        self.active_process.is_some()
    }

    /// Returns the PID of the currently monitored process, if any.
    #[must_use]
    pub fn active_pid(&self) -> Option<u32> {
        self.active_process.as_ref().map(|p| p.pid)
    }

    /// Returns the monitor-assigned identity of the command currently being
    /// monitored, if any.
    #[must_use]
    pub fn active_command_id(&self) -> Option<&str> {
        self.active_process.as_ref().map(|p| p.command_id.as_str())
    }

    /// Record that the monitored command was **taken over**: the
    /// `auto_background` transport detached it from the agent's tool call and
    /// the session's background manager owns its tree.
    ///
    /// The owner of the takeover calls this on success (`ah_agents`'
    /// `LiveCommands::deliver_in_band`), and it is what lets the reminders
    /// that follow name the commands that drive a background process. A
    /// command that merely resolved to `auto_background` and was never
    /// detached — no transport, a manager that refused, a takeover that
    /// failed — is still the agent's, and its reminders say nothing about a
    /// process nothing owns.
    ///
    /// Returns whether a command was being monitored to record it against.
    pub fn record_taken_over(&mut self) -> bool {
        let Some(process) = self.active_process.as_mut() else {
            return false;
        };
        process.taken_over = true;
        true
    }

    /// Record whether the monitored command's output is **unknown**: a
    /// process of its tree stopped reporting while it goes on (the
    /// command-trace `ReportsEnd`), so the output it prints is not counted.
    ///
    /// The owner of the command's reports decides when the state begins and
    /// ends (`ah_agents`' `LiveCommands`). While it holds, the output signal
    /// leaves the progress score of every diagnosis of the command, a running
    /// one included, instead of reading as none, and the output seen before
    /// corroborates no prompt (`specs/Agent-Anti-Halting.md`, "Output
    /// unknown"). When it ends, the output kept from before is dropped: it
    /// is no longer the last thing the command printed, so it can neither
    /// corroborate a prompt nor stand as the bundle's output sample. Call it
    /// before recording the output that ended the state, which is then the
    /// first of the known output. Nothing is concluded or extended because
    /// of the change itself.
    ///
    /// Returns whether a command was being monitored to record it against.
    pub fn set_output_unknown(&mut self, unknown: bool) -> bool {
        let Some(process) = self.active_process.as_mut() else {
            return false;
        };
        let was_unknown = process.output_unknown.swap(unknown, Ordering::Relaxed);
        if was_unknown && !unknown {
            process.output_tail.clear();
        }
        true
    }

    /// How many times the monitored command's deadline was extended because
    /// it was progressing, or `None` while no command is monitored.
    #[must_use]
    pub fn extension_count(&self) -> Option<u32> {
        self.active_process.as_ref().map(|process| process.extension_count)
    }

    /// The last output of the monitored command kept for its evidence
    /// bundle, or `None` while none is kept or no command is monitored.
    #[must_use]
    pub fn recent_output(&self) -> Option<String> {
        self.active_process.as_ref().and_then(MonitoredProcess::recent_output)
    }

    /// Whether the monitored command's output is unknown
    /// ([`Self::set_output_unknown`]).
    #[must_use]
    pub fn output_unknown(&self) -> bool {
        self.active_process
            .as_ref()
            .is_some_and(|process| process.output_unknown.load(Ordering::Relaxed))
    }

    /// Starts monitoring a command execution.
    ///
    /// This initializes the output guard and begins tracking the process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to monitor.
    /// * `command` - The command being executed (for context and logging).
    ///
    /// # Errors
    ///
    /// Returns an error if a process is already being monitored.
    pub fn start_command(&mut self, pid: u32, command: impl Into<String>) -> MonitorResult<()> {
        if let Some(ref proc) = self.active_process {
            return Err(MonitorError::AlreadyMonitoring(proc.pid));
        }

        let command = command.into();

        // Record the command for loop detection
        if self.config.loop_detection {
            self.loop_detector.record_action(AgentAction::command(&command));
        }

        // Create the monitored process
        let process = MonitoredProcess::new(pid, command.clone(), &self.config);
        let command_id = process.command_id.clone();
        self.active_process = Some(process);

        // Emit event
        self.event_emitter.emit(AntiHaltingEvent::ProgressMonitoringStarted {
            pid,
            command_id,
            timeout_secs: self.config.initial_timeout.as_secs(),
            timestamp_secs: current_timestamp(),
        });

        // Check for loop detection immediately
        self.check_loop_detection();

        Ok(())
    }

    /// Re-describe the monitored command — a later report about the same
    /// process (it `exec`ed another program) says better what is running.
    /// The deadline and everything observed so far are kept: it is still the
    /// same command.
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored.
    pub fn update_command(&mut self, command: impl Into<String>) -> MonitorResult<()> {
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;
        process.command = command.into();
        Ok(())
    }

    /// The description of the monitored command, if any.
    #[must_use]
    pub fn active_command(&self) -> Option<&str> {
        self.active_process.as_ref().map(|p| p.command.as_str())
    }

    /// Stops monitoring the current command.
    ///
    /// This finalizes the output guard and returns any final feedback.
    ///
    /// # Arguments
    ///
    /// * `exit_code` - The exit code of the process, if available.
    ///
    /// # Returns
    ///
    /// Returns the output summary from the output guard.
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored.
    pub fn stop_command(&mut self, exit_code: Option<i32>) -> MonitorResult<OutputSummary> {
        let process = self.active_process.take().ok_or(MonitorError::NoActiveProcess)?;

        // Emit event
        let reason = match exit_code {
            Some(0) => "completed successfully".to_string(),
            Some(code) => format!("exited with code {code}"),
            None => "stopped".to_string(),
        };

        // The stop is also what resolves a concluded stall: a command that is
        // no longer running cannot still be stalled, so a consumer retracts
        // the conclusion it published when it sees this.
        self.event_emitter.emit(AntiHaltingEvent::ProgressMonitoringStopped {
            pid: process.pid,
            command_id: process.command_id.clone(),
            reason,
            timestamp_secs: current_timestamp(),
        });

        // Finalize output guard. A guard that was retired, or that panics
        // while summarising (the content analysis runs here), leaves a
        // summary of the byte count alone.
        let pid = process.pid;
        let summary = process
            .output_guard
            .and_then(|guard| run_output_guard(pid, "summarising", move || guard.finish()))
            .unwrap_or_else(|| OutputSummary {
                total_bytes: process.output_bytes,
                ..OutputSummary::empty()
            });

        // Generate feedback for errors
        if let Some(code) = exit_code {
            if code != 0 {
                let feedback = AgentFeedback::process_error(format!(
                    "Command '{}' exited with code {}",
                    process.command, code
                ))
                .with_pid(process.pid)
                .with_command(&process.command);

                self.pending_feedback.push(feedback);
            }
        }

        Ok(summary)
    }

    /// Processes command output.
    ///
    /// This feeds output to the output guard and checks for truncation.
    /// Returns feedback if the output was truncated or if other conditions
    /// are detected.
    ///
    /// # Arguments
    ///
    /// * `chunk` - A chunk of output bytes.
    ///
    /// # Returns
    ///
    /// Returns `Some(feedback)` if the output triggered feedback generation
    /// (e.g., truncation), otherwise `None`.
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored or if the output
    /// guard fails.
    pub fn process_output(&mut self, chunk: &[u8]) -> MonitorResult<Option<AgentFeedback>> {
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;

        process.output_bytes = process.output_bytes.saturating_add(chunk.len());
        process.record_output(chunk);

        // Process through output guard. A panic in it retires the guard for
        // this command: the chunk is already counted above, and everything
        // else the monitor does with the command goes on without the guard.
        let Some(guard) = process.output_guard.as_mut() else {
            return Ok(None);
        };
        let Some(result) = run_output_guard(process.pid, "taking a chunk", || guard.process(chunk))
        else {
            process.output_guard = None;
            return Ok(None);
        };
        let lines_processed = guard.lines_processed();

        // Check if truncation just occurred
        if let ah_output_guard::GuardResult::Redirected {
            redirect_path,
            summary,
        } = result?
        {
            if !process.output_truncated {
                process.output_truncated = true;

                // Emit event
                self.event_emitter.emit(AntiHaltingEvent::output_truncated(
                    process.pid,
                    lines_processed,
                    process.output_bytes,
                    Some(redirect_path.to_string_lossy().to_string()),
                ));

                // Generate feedback
                let feedback = AgentFeedback::output_truncated(&summary)
                    .with_pid(process.pid)
                    .with_evidence(format!("Output redirected to: {}", redirect_path.display()))
                    .with_suggestion(
                        "Review the full output file if you need more context".to_string(),
                    );

                return Ok(Some(feedback));
            }
        }

        Ok(None)
    }

    /// Checks for hang conditions and returns appropriate feedback.
    ///
    /// Call this periodically (e.g. every second) while a command runs. It
    /// never blocks on diagnosis: when the command is past its deadline it
    /// starts the [`HangDiagnosticEngine`] on a thread of its own and returns
    /// at once ([`HangAction::TriggerDiagnosis`]); later calls relay the
    /// engine's per-level progress as escalation events
    /// ([`AntiHaltingEvent::DiagnosticStarted`] /
    /// [`AntiHaltingEvent::DiagnosticComplete`] — diagnostic detail the agent
    /// notification channel publishes nothing for) and, once it finishes, act
    /// on its verdict:
    ///
    /// - **progressing** — the command is doing useful work: the deadline is
    ///   extended ([`HangAction::ExtendDeadline`]), however many extensions
    ///   it has had;
    /// - **stalled** — the evidence bundle goes through
    ///   [`Self::conclude_stall`] (redacted, persisted, one
    ///   [`AntiHaltingEvent::StallConcluded`]) and the check returns the
    ///   conclusion with [`HangAction::Kill`].
    ///
    /// Once the configured extensions are used up, each later deadline asks
    /// the engine for the full ladder ([`DiagnosisRequest::full_ladder`])
    /// instead of stopping at the first sign of progress, and a command the
    /// ladder finds progressing is extended again: a working command is never
    /// concluded stalled (`specs/Agent-Anti-Halting.md` `AAH-AREQ3`). A
    /// stalled one is concluded, and its bundle says how many extensions it
    /// was granted. A command whose process is
    /// gone is not concluded (there is no stall, its end will arrive); a
    /// process the engine cannot inspect at all is concluded with a degraded
    /// bundle that says so (`specs/Agent-Anti-Halting.md` § "Safety
    /// Invariants" 3: diagnostics failing must not suppress the conclusion).
    ///
    /// A concluded command that keeps running is **reminded** about on the
    /// `[anti_halting.process_timeouts]` backoff schedule, read on the
    /// monitor's clock ([`Self::set_clock`]): when a reminder is due the check
    /// starts a full (not progress-aware) re-diagnosis on the engine's thread,
    /// and the check that finds it finished sends the reminder through
    /// [`Self::remind_stall`] and returns it in [`HangCheckResult::reminder`].
    /// A re-diagnosis that finds the process gone sends nothing (its end is on
    /// its way) and tries again one interval later.
    ///
    /// # Returns
    ///
    /// `Some(result)` when the check did something the caller may act on,
    /// `None` while the command is within its deadline or a diagnosis is
    /// still running.
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored.
    pub fn check_hang_conditions(&mut self) -> MonitorResult<Option<HangCheckResult>> {
        let now = self.clock.now();
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;

        // A diagnosis in flight: relay what it did, act on what it decided.
        if let Some(poll) = process.poll_diagnosis() {
            self.relay_diagnosis_progress();
            return match poll {
                DiagnosisPoll::Pending => Ok(None),
                DiagnosisPoll::Done(result) => self.finish_diagnosis(*result),
            };
        }

        // A concluded stall stands until the command stops; while it does, its
        // reminders fall due.
        if let Some(conclusion) = &process.concluded {
            if process.reminders.as_ref().is_some_and(|reminders| reminders.is_due(now)) {
                let request = Self::diagnosis_request(process, false);
                match Self::spawn_diagnosis(
                    Arc::clone(&self.engine),
                    request,
                    false,
                    DiagnosisPurpose::Reminder,
                ) {
                    Ok(diagnosis) => {
                        tracing::debug!(
                            component = "ah-command-trace-server",
                            operation = "anti_halting_remind",
                            pid = process.pid,
                            command_id = %process.command_id,
                            "a concluded command is still running and its reminder is due; \
                             re-diagnosing it"
                        );
                        process.diagnosis = Some(diagnosis);
                    }
                    // No thread for the re-diagnosis: remind on what is known.
                    Err(error) => {
                        return self.finish_reminder(Err(DiagError::InspectionError(format!(
                            "could not start the diagnostic engine thread: {error}"
                        ))));
                    }
                }
            }
            let feedback = AgentFeedback::stuck_process(format!(
                "The command is still running after its stall was concluded ({})",
                conclusion.category.description()
            ))
            .with_pid(process.pid)
            .with_command(&process.command);
            return Ok(Some(HangCheckResult {
                feedback,
                action: HangAction::Kill,
                conclusion: None,
                reminder: None,
            }));
        }

        if !process.is_past_deadline() {
            return Ok(None);
        }

        // Past the deadline: diagnose. While extensions remain, progress ends
        // the diagnosis early with an extension. Once they are used up, the
        // full ladder runs, for the classification a conclusion would carry,
        // but progress it sees still extends the deadline (AAH-AREQ3): only
        // a command the ladder finds stalled is concluded.
        let progress_aware = self.config.progress_aware;
        let full_ladder = process.extension_count >= self.config.max_timeout_extensions;
        let request =
            Self::diagnosis_request(process, progress_aware).with_full_ladder(full_ladder);
        let pid = process.pid;
        let command = process.command.clone();
        let started = Self::spawn_diagnosis(
            Arc::clone(&self.engine),
            request,
            progress_aware,
            DiagnosisPurpose::Deadline,
        );
        match started {
            Ok(diagnosis) => {
                tracing::info!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_diagnose",
                    pid,
                    progress_aware,
                    full_ladder,
                    extension_count = process.extension_count,
                    "command passed its deadline; diagnosing"
                );
                process.diagnosis = Some(diagnosis);
                let feedback = AgentFeedback::stuck_process(format!(
                    "Command has not completed within {:?}; diagnosing why",
                    process.elapsed()
                ))
                .with_pid(pid)
                .with_command(&command);
                Ok(Some(HangCheckResult {
                    feedback,
                    action: HangAction::TriggerDiagnosis,
                    conclusion: None,
                    reminder: None,
                }))
            }
            // No thread for the diagnosis: conclude on what is known rather
            // than not at all.
            Err(error) => self.finish_diagnosis(Err(DiagError::InspectionError(format!(
                "could not start the diagnostic engine thread: {error}"
            )))),
        }
    }

    /// What the engine is asked about `process`.
    fn diagnosis_request(process: &MonitoredProcess, progress_aware: bool) -> DiagnosisRequest {
        let request = DiagnosisRequest::new(process.pid)
            .with_command(process.command.clone())
            .with_running_for(process.elapsed())
            .with_output_bytes(Arc::clone(&process.output_counter))
            .with_output_unknown(Arc::clone(&process.output_unknown))
            .with_progress_aware(progress_aware);
        match process.recent_output() {
            Some(output) => request.with_recent_output(output),
            None => request,
        }
    }

    /// Start `engine` on a thread of its own.
    fn spawn_diagnosis(
        engine: Arc<HangDiagnosticEngine>,
        request: DiagnosisRequest,
        progress_aware: bool,
        purpose: DiagnosisPurpose,
    ) -> std::io::Result<InFlightDiagnosis> {
        let (progress_tx, progress_rx) = sync_channel::<DiagnosisProgress>(PROGRESS_BUFFER);
        let (result_tx, result_rx) = sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let abandon_after = engine.config().total_budget.saturating_add(DIAGNOSIS_GRACE);
        std::thread::Builder::new()
            .name(format!("ah-hang-diag-{}", request.pid))
            .spawn(move || {
                let observer = move |event: DiagnosisProgress| relay_progress(&progress_tx, event);
                let outcome = engine.diagnose(&request, &observer, &thread_cancel);
                // The monitor may be gone (command stopped): nothing to tell.
                let _ = result_tx.send(outcome);
            })?;
        Ok(InFlightDiagnosis {
            progress: progress_rx,
            result: result_rx,
            cancel,
            purpose,
            progress_aware,
            started_at: Instant::now(),
            abandon_after,
        })
    }

    /// Emit the escalation events the engine reported since the last check.
    fn relay_diagnosis_progress(&self) {
        let Some(diagnosis) = self.active_process.as_ref().and_then(|p| p.diagnosis.as_ref())
        else {
            return;
        };
        while let Ok(event) = diagnosis.progress.try_recv() {
            // The process is active (checked by the caller): these cannot fail.
            let _ = match &event {
                DiagnosisProgress::LevelStarted { level, .. } => {
                    self.record_diagnostic_level_started(*level)
                }
                DiagnosisProgress::LevelCompleted { classification, .. } => {
                    self.record_diagnostic_level_completed(classification)
                }
            };
        }
    }

    /// Act on a finished diagnosis.
    fn finish_diagnosis(
        &mut self,
        result: Result<DiagnosisOutcome, DiagError>,
    ) -> MonitorResult<Option<HangCheckResult>> {
        let extension = self.config.extension_duration();
        let initial_timeout = self.config.initial_timeout;
        let max_extensions = self.config.max_timeout_extensions;
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;
        let (progress_aware, took, purpose) = process
            .diagnosis
            .take()
            .map_or((false, Duration::ZERO, DiagnosisPurpose::Deadline), |d| {
                (d.progress_aware, d.started_at.elapsed(), d.purpose)
            });
        if purpose == DiagnosisPurpose::Reminder {
            return self.finish_reminder(result);
        }
        let pid = process.pid;

        let bundle = match result {
            Ok(DiagnosisOutcome {
                verdict: Verdict::Progressing { reason },
                ..
            }) if progress_aware => {
                process.extend_deadline(extension);
                let count = process.extension_count;
                tracing::info!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_diagnose",
                    pid,
                    extension_count = count,
                    elapsed_ms = took.as_millis() as u64,
                    "command is making progress; deadline extended: {reason}"
                );
                self.event_emitter.emit(AntiHaltingEvent::timeout_extended(
                    pid,
                    reason.clone(),
                    current_timestamp() + extension.as_secs(),
                    count,
                ));
                let feedback = AgentFeedback::extending_timeout(format!(
                    "Timeout extended (extension #{count}): {reason}"
                ))
                .with_pid(pid);
                return Ok(Some(HangCheckResult {
                    feedback,
                    action: HangAction::ExtendDeadline(extension),
                    conclusion: None,
                    reminder: None,
                }));
            }
            Ok(outcome) => {
                let mut bundle = outcome.bundle;
                if process.extension_count >= max_extensions && process.extension_count > 0 {
                    bundle.classification.evidence.push(format!(
                        "deadline extended {} time(s) without the command completing \
                         (max_timeout_extensions = {max_extensions})",
                        process.extension_count
                    ));
                }
                bundle
            }
            Err(DiagError::ProcessNotFound(_)) => {
                // The command's process is gone: there is no stall to
                // conclude, and its end is on its way. Look again after a
                // full timeout if it is not.
                tracing::debug!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_diagnose",
                    pid,
                    "the command's process exited before the diagnosis concluded"
                );
                process.rearm(initial_timeout);
                return Ok(None);
            }
            Err(error) => {
                tracing::warn!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_diagnose",
                    pid,
                    "the diagnostic engine could not inspect the command; concluding on degraded \
                     evidence: {error}"
                );
                degraded_bundle(
                    process,
                    &format!(
                        "the command ran past its deadline and the diagnostic engine could not \
                         inspect it: {error}"
                    ),
                    &error,
                )
            }
        };

        let classification = bundle.classification.clone();
        // A stall concluded meanwhile through `conclude_stall` stands; this
        // diagnosis does not conclude it a second time.
        let already_concluded = process.concluded.is_some();
        let conclusion = self.conclude_stall(bundle)?;
        let feedback = feedback_from_classification(&classification, pid);
        Ok(Some(HangCheckResult {
            feedback,
            action: HangAction::Kill,
            conclusion: (!already_concluded).then_some(conclusion),
            reminder: None,
        }))
    }

    /// Act on a finished reminder re-diagnosis: send the reminder, or — the
    /// process is gone — nothing, trying again one interval later.
    fn finish_reminder(
        &mut self,
        result: Result<DiagnosisOutcome, DiagError>,
    ) -> MonitorResult<Option<HangCheckResult>> {
        let now = self.clock.now();
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;
        let pid = process.pid;
        let bundle = match result {
            // Whatever the verdict: a reminder restates the standing
            // conclusion with what the command is found doing now.
            Ok(outcome) => outcome.bundle,
            Err(DiagError::ProcessNotFound(_)) => {
                tracing::debug!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_remind",
                    pid,
                    "the concluded command's process is gone; no reminder (its end is on its way)"
                );
                if let Some(reminders) = process.reminders.as_mut() {
                    reminders.defer(now);
                }
                return Ok(None);
            }
            Err(error) => {
                tracing::warn!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_remind",
                    pid,
                    "the diagnostic engine could not re-inspect the concluded command; reminding \
                     on degraded evidence: {error}"
                );
                degraded_bundle(
                    process,
                    &format!(
                        "the command is still running after its stall was concluded and the \
                         diagnostic engine could not inspect it again: {error}"
                    ),
                    &error,
                )
            }
        };
        let reminder = self.remind_stall(bundle)?;
        let feedback = AgentFeedback::stuck_process(format!(
            "The command is still running {:?} after it started; its stall was concluded and \
             reminder #{} was sent ({})",
            reminder.diagnosis.stalled_for,
            reminder.reminder,
            reminder.diagnosis.category.description()
        ))
        .with_pid(pid);
        Ok(Some(HangCheckResult {
            feedback,
            action: HangAction::Kill,
            conclusion: None,
            reminder: Some(reminder),
        }))
    }

    /// **Remind** the agent that the monitored command, whose stall was
    /// concluded, is still running — on the evidence of a fresh `bundle`.
    ///
    /// The `[anti_halting.process_timeouts]` counterpart of
    /// [`Self::conclude_stall`], and handled the same way: the bundle is
    /// redacted, persisted (not when `store_artifacts` is off; a failure to
    /// persist does not suppress the reminder) and turned into a
    /// substrate-only [`StallReminder`], emitted as
    /// [`AntiHaltingEvent::StallReminded`]. The reminder counts as the one
    /// that was due: the schedule moves to the next interval.
    ///
    /// Called by [`Self::check_hang_conditions`] when a reminder's
    /// re-diagnosis finishes; public so the owner of an in-band takeover can
    /// remind about a command it moved to the background with evidence of its
    /// own.
    ///
    /// # Errors
    ///
    /// No process is being monitored, or its stall was not concluded.
    pub fn remind_stall(&mut self, mut bundle: HangEvidenceBundle) -> MonitorResult<StallReminder> {
        let now = self.clock.now();
        let evidence_dir = self.config.evidence_dir.clone();
        let store_artifacts = self.config.diagnostics.store_artifacts;
        let redaction = self.config.redaction.clone();
        let backoff = self.config.process_timeouts.backoff;
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;
        let Some(conclusion) = process.concluded.as_ref() else {
            return Err(MonitorError::NotConcluded);
        };
        let subject = conclusion.subject.clone();
        let stalled_for = conclusion.stalled_for;
        // Whether the command is one Agent Harbor owns, which decides
        // whether this reminder may name the commands that drive a background
        // process or only its evidence bundle.
        let background_managed = process.taken_over;
        let concluded_at = *process.concluded_at.get_or_insert(now);
        let running_for = stalled_for.saturating_add(now.saturating_duration_since(concluded_at));

        redact_evidence_bundle_with(&mut bundle, &redaction);
        let bundle_path = persist_evidence(&evidence_dir, store_artifacts, &bundle, &subject);
        let (number, next_in) = process
            .reminders
            .get_or_insert_with(|| ReminderSchedule::start(backoff, concluded_at))
            .record_sent(now);
        let reminder = StallReminder {
            diagnosis: StallConclusion::from_bundle(
                subject,
                &bundle,
                bundle_path,
                running_for,
                StallDelivery::Monitor,
            ),
            background_managed,
            reminder: number,
            next_in,
        };
        tracing::info!(
            component = "ah-command-trace-server",
            operation = "anti_halting_remind",
            command_id = %reminder.subject().command_id,
            pid = reminder.subject().pid,
            reminder = reminder.reminder,
            diagnosis_id = %reminder.diagnosis.diagnosis_id,
            category = reminder.diagnosis.category.code(),
            running_for_secs = running_for.as_secs(),
            next_in_secs = next_in.as_secs(),
            "a concluded command is still running; reminded"
        );
        self.event_emitter.emit(AntiHaltingEvent::StallReminded {
            reminder: reminder.clone(),
            timestamp_secs: current_timestamp(),
        });
        Ok(reminder)
    }

    /// Report that the diagnostic engine started `level` of the escalation
    /// ladder for the monitored command.
    ///
    /// Diagnostic detail: observers see it as an escalation step, and the
    /// agent notification channel publishes nothing for it.
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored.
    pub fn record_diagnostic_level_started(&self, level: DiagnosticLevel) -> MonitorResult<()> {
        let process = self.active_process.as_ref().ok_or(MonitorError::NoActiveProcess)?;
        self.event_emitter.emit(AntiHaltingEvent::diagnostic_started(
            process.pid,
            level.as_u8(),
        ));
        Ok(())
    }

    /// Report that a diagnostic level finished with an interim
    /// `classification`.
    ///
    /// Still diagnostic detail: an interim classification is not a
    /// conclusion, however confident. Only [`Self::conclude_stall`] concludes.
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored.
    pub fn record_diagnostic_level_completed(
        &self,
        classification: &Classification,
    ) -> MonitorResult<()> {
        let process = self.active_process.as_ref().ok_or(MonitorError::NoActiveProcess)?;
        self.event_emitter.emit(AntiHaltingEvent::diagnostic_complete(
            process.pid,
            classification.category.code(),
            classification.confidence,
            classification.requires_intervention(),
        ));
        Ok(())
    }

    /// **Conclude** that the monitored command is stalled, on the evidence in
    /// `bundle`.
    ///
    /// This is the end of the escalation ladder and the only step an agent is
    /// told about. In order:
    ///
    ///   1. the bundle is redacted (`ah_hang_diag::redact_evidence_bundle_with`
    ///      under [`AntiHaltingConfig::redaction`]), so nothing persisted or
    ///      referenced carries a credential the command printed (nor, with
    ///      `redact_private_ips`, a private network address);
    ///   2. it is persisted under [`AntiHaltingConfig::evidence_dir`] (unless
    ///      `[anti_halting.diagnostics] store_artifacts` is off), and its
    ///      absolute path becomes the conclusion's reference;
    ///   3. [`AntiHaltingEvent::StallConcluded`] is emitted with a
    ///      [`StallConclusion`] — the reference plus the bundle's
    ///      substrate-classified fields, never its prose — recording the
    ///      delivery in force ([`Self::set_stall_delivery`]);
    ///   4. the command's reminder schedule starts
    ///      (`[anti_halting.process_timeouts]`, [`Self::remind_stall`]).
    ///
    /// A failure to persist does **not** suppress the conclusion
    /// (`specs/Agent-Anti-Halting.md` § "Safety Invariants" 3: evidence
    /// collection must not block recovery). The conclusion is still emitted,
    /// with no path, and the failure is logged; a consumer then reports the
    /// stall and says the bundle is unavailable instead of pointing at nothing.
    ///
    /// A command is concluded at most once. Concluding it again returns the
    /// first conclusion's identity without writing or emitting anything, so a
    /// caller that re-runs the ladder on an already-reported stall cannot make
    /// it a second line in the agent's context.
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored.
    pub fn conclude_stall(
        &mut self,
        mut bundle: HangEvidenceBundle,
    ) -> MonitorResult<StallConclusion> {
        let now = self.clock.now();
        let evidence_dir = self.config.evidence_dir.clone();
        let store_artifacts = self.config.diagnostics.store_artifacts;
        let redaction = self.config.redaction.clone();
        let delivery = self.stall_delivery;
        let backoff = self.config.process_timeouts.backoff;
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;
        let subject = StallSubject::new(process.command_id.clone(), process.pid);
        let stalled_for = process.elapsed();

        if let Some(first) = process.concluded.clone() {
            tracing::debug!(
                component = "ah-command-trace-server",
                operation = "anti_halting_conclude",
                command_id = %subject.command_id,
                pid = subject.pid,
                diagnosis_id = %first.diagnosis_id,
                "stall already concluded for this command; not reporting it again"
            );
            return Ok(first);
        }

        redact_evidence_bundle_with(&mut bundle, &redaction);
        let bundle_path = persist_evidence(&evidence_dir, store_artifacts, &bundle, &subject);

        let conclusion =
            StallConclusion::from_bundle(subject, &bundle, bundle_path, stalled_for, delivery);
        process.concluded = Some(conclusion.clone());
        process.concluded_at = Some(now);
        process.reminders = Some(ReminderSchedule::start(backoff, now));
        tracing::info!(
            component = "ah-command-trace-server",
            operation = "anti_halting_conclude",
            command_id = %conclusion.subject.command_id,
            pid = conclusion.subject.pid,
            diagnosis_id = %conclusion.diagnosis_id,
            category = conclusion.category.code(),
            delivery = ?conclusion.delivery,
            "concluded a stall"
        );
        self.event_emitter.emit(AntiHaltingEvent::StallConcluded {
            conclusion: conclusion.clone(),
            timestamp_secs: current_timestamp(),
        });
        Ok(conclusion)
    }

    /// Records a command the agent ran, for loop detection, **without**
    /// starting process monitoring.
    ///
    /// [`Self::start_command`] records the same action for the one command a
    /// monitor watches. A loop, though, is a property of the **session**: a
    /// monitor that watches one command sees one command and can never
    /// detect a repeat. The live monitor therefore keeps one further
    /// monitor for the session's behavioural detectors and feeds it every
    /// command the agent ran through this
    /// (`ah_agents::command_trace_bridge::live_anti_halting`).
    pub fn record_command_action(&mut self, command: impl Into<String>) {
        if self.config.loop_detection {
            self.loop_detector.record_action(AgentAction::command(command.into()));
        }
    }

    /// Records a test execution and its outcome, for loop detection
    /// (`specs/Agent-Anti-Halting.md` § "Agent Loop Detector": "Same test
    /// failures — >2 runs with identical output").
    ///
    /// `test` names the **test command**, not an individual test case: what
    /// the substrate observes is the command the agent ran and the exit code
    /// it ended with, and parsing each runner's output for case names would
    /// be guessing at text the command printed.
    pub fn record_test_run(&mut self, test: impl Into<String>, result: TestResult) {
        if self.config.loop_detection {
            self.loop_detector.record_action(AgentAction::test_run(test.into(), result));
        }
    }

    /// Records a file read operation for loop/stall detection.
    pub fn record_file_read(&mut self, path: impl Into<String>) {
        let path = path.into();

        if self.config.loop_detection {
            self.loop_detector.record_action(AgentAction::file_read(&path));
        }

        if self.config.stall_detection {
            self.stall_detector.record_file_read(&path);
            self.last_activity = Some(Instant::now());
        }
    }

    /// Records an API call for stall detection — one model turn
    /// (`analysis_paralysis` is "API calls but no file changes").
    ///
    /// `[anti_halting.thinking_stall] track_tool_call_rate = false` turns
    /// this into a no-op.
    pub fn record_api_call(&mut self) {
        if self.config.stall_detection && self.config.behaviour.track_tool_call_rate {
            self.stall_detector.record_api_call();
            self.last_activity = Some(Instant::now());
        }
    }

    /// Records a file the agent **changed**: the thrashing tracker's input,
    /// and the boundary every loop pattern is measured against.
    ///
    /// For the loop detector a write is not a pattern of its own — no number
    /// of writes is a loop — it is the evidence that the agent got
    /// somewhere, which ends the run of repeats a loop is counted over
    /// (`ah_loop_detector::ActionHistory::since_last_change`;
    /// `specs/Agent-Anti-Halting.md` § "Agent Loop Detector": a `read_loop`
    /// is the same file read "without edits", and the `command_loop`
    /// evidence reads "No code changes between runs"). Without it
    /// `edit → cargo build` repeated reads as a command loop, which is a
    /// false positive in a class-1 line the agent is made to read.
    ///
    /// `[anti_halting.thinking_stall] track_file_edits = false` withholds it
    /// from the **stall** detector, whose baseline it moves; the loop
    /// detector still sees it, because that key is about what counts as
    /// progress for the stall timeout, not about whether a repeat was
    /// interrupted.
    pub fn record_file_write(&mut self, path: impl Into<String>) {
        let path = path.into();
        if self.config.loop_detection {
            self.loop_detector.record_action(AgentAction::file_write(&path));
        }
        if self.config.stall_detection && self.config.behaviour.track_file_edits {
            self.stall_detector.record_file_write(path);
        }
    }

    /// Updates workspace state for stall detection.
    pub fn update_workspace_state(&mut self, state: WorkspaceState) {
        if self.config.stall_detection {
            self.stall_detector.update(state);
        }
    }

    /// Feed the thinking-stall detector the session's **cumulative** progress
    /// counters, which is how its baseline moves.
    ///
    /// `files_written` is every file the session has written so far,
    /// `output_bytes` every byte of command output it has produced, and
    /// `new_commands` every command it has run that was not a repeat of the
    /// one it ran just before. The detector resets its baseline when any of
    /// the three grows (`WorkspaceState::has_meaningful_change_from`), which
    /// is the whole definition of "meaningful progress" here: something was
    /// written, something was printed, or a new command was run. Deliberation
    /// on its own — model turns and file reads — changes none of them, which
    /// is what lets the timeout run out.
    ///
    /// Commands are a **count**, not the last command's text, because a
    /// session sees its commands from more than one source (the
    /// command-trace shim's reports and the agent's own command tool calls),
    /// each spelling one run differently: the caller decides per source what
    /// a repeat is, and a run either source saw as new is progress.
    ///
    /// The counters are passed rather than a [`WorkspaceState`] so that the
    /// *policy* stays here: `[anti_halting.thinking_stall]
    /// track_file_edits = false` withholds the write counter, so writes stop
    /// resetting the baseline. They deliberately do **not** carry the model
    /// turns or reads the detector counts itself
    /// ([`Self::record_api_call`], [`Self::record_file_read`]): `update`
    /// would accumulate the same cumulative delta again on every call.
    pub fn update_workspace_progress(
        &mut self,
        files_written: usize,
        output_bytes: u64,
        new_commands: u64,
    ) {
        if !self.config.stall_detection {
            return;
        }
        let mut state = WorkspaceState::new()
            .with_output_bytes(output_bytes)
            .with_commands_run(new_commands);
        if self.config.behaviour.track_file_edits {
            state = state.with_files_modified(files_written);
        }
        self.stall_detector.update(state);
    }

    /// Whether the behavioural checks have anything left to decide that only
    /// the passing of time can change. A session whose agent has been quiet
    /// for longer than `stall_warning_timeout`, with no conclusion standing,
    /// is decided: the loop detector reads its history (changed only by the
    /// inputs), and the stall detector publishes only for an agent that is
    /// still working. A caller that ticks the checks can stop ticking until
    /// its next input.
    #[must_use]
    pub fn checks_need_time(&self) -> bool {
        if self.standing_loop.is_some() || self.standing_thinking_stall.is_some() {
            return true;
        }
        self.config.stall_detection
            && self
                .last_activity
                .is_some_and(|at| at.elapsed() < self.config.behaviour.stall_warning_timeout)
    }

    /// How long the thinking-stall detector has seen no meaningful change.
    #[must_use]
    pub fn time_since_meaningful_change(&self) -> Duration {
        self.stall_detector.time_since_meaningful_change()
    }

    /// Checks for loop patterns in command history.
    ///
    /// # Returns
    ///
    /// Returns feedback if a loop is detected.
    pub fn check_loop_detection(&mut self) -> Option<AgentFeedback> {
        if !self.config.loop_detection {
            return None;
        }

        // `specs/Agent-Anti-Halting.md` § "Agent Loop Detector" counts
        // "same test **failures**": a test command run again after it
        // passed is a check, not a loop, and the agent would be told off for
        // the one thing that proves it made progress.
        let detected = self.loop_detector.detect().filter(|pattern| {
            !matches!(
                pattern,
                ah_loop_detector::LoopPattern::TestLoop { last_result, .. }
                    if last_result.is_passed()
            )
        });
        let Some(pattern) = detected else {
            // The agent did something else: whatever stood no longer holds.
            if let Some(standing) = self.standing_loop.take() {
                self.event_emitter.emit(AntiHaltingEvent::LoopCleared {
                    pattern_type: standing.code().to_string(),
                    timestamp_secs: current_timestamp(),
                });
            }
            return None;
        };

        let (behaviour, count, pattern_str) = match &pattern {
            ah_loop_detector::LoopPattern::CommandLoop { command, count } => {
                (BehaviourPattern::CommandLoop, *count, command.clone())
            }
            ah_loop_detector::LoopPattern::ReadLoop { path, count } => (
                BehaviourPattern::ReadLoop,
                *count,
                path.to_string_lossy().to_string(),
            ),
            ah_loop_detector::LoopPattern::TestLoop {
                test_name, count, ..
            } => (BehaviourPattern::TestLoop, *count, test_name.clone()),
            ah_loop_detector::LoopPattern::Oscillation { pattern, cycles } => {
                (BehaviourPattern::Oscillation, *cycles, pattern.join(" -> "))
            }
        };

        // One conclusion per standing pattern. The detector answers with the
        // same pattern on every check while the repeats are in its history;
        // a consumer must not turn that into a line per check.
        if self.standing_loop != Some(behaviour) {
            if self.standing_loop.is_some() {
                // A different pattern now stands: retract the old one before
                // the new conclusion, so no consumer holds two at once.
                if let Some(previous) = self.standing_loop.take() {
                    self.event_emitter.emit(AntiHaltingEvent::LoopCleared {
                        pattern_type: previous.code().to_string(),
                        timestamp_secs: current_timestamp(),
                    });
                }
            }
            self.standing_loop = Some(behaviour);
            self.event_emitter.emit(AntiHaltingEvent::LoopDetected {
                pattern_type: behaviour.code().to_string(),
                repetition_count: count,
                pattern: pattern_str,
                conclusion: Some(BehaviourConclusion::loop_pattern(
                    behaviour,
                    u32::try_from(count).unwrap_or(u32::MAX),
                )),
                timestamp_secs: current_timestamp(),
            });
        }

        let feedback = feedback_from_loop_pattern(&pattern);
        self.emit_feedback_event(&feedback);

        Some(feedback)
    }

    /// Checks for stall patterns in agent activity.
    ///
    /// # Returns
    ///
    /// Returns feedback if a stall is detected.
    pub fn check_stall_detection(&mut self) -> Option<AgentFeedback> {
        if !self.config.stall_detection {
            return None;
        }

        // `[anti_halting.thinking_stall] warning_timeout`: an advisory in the
        // monitor's log, never a notification — the spec's warning threshold
        // "emits an advisory but does not intervene yet".
        let elapsed = self.stall_detector.time_since_meaningful_change();
        if elapsed >= self.config.behaviour.stall_warning_timeout
            && elapsed < self.config.stall_timeout
            && !self.stall_warning_logged
        {
            self.stall_warning_logged = true;
            tracing::warn!(
                component = "ah-command-trace-server",
                operation = "anti_halting_thinking_stall",
                elapsed_secs = elapsed.as_secs(),
                stall_timeout_secs = self.config.stall_timeout.as_secs(),
                "the agent has made no meaningful progress for longer than \
                 [anti_halting.thinking_stall] warning_timeout"
            );
        }
        if elapsed < self.config.behaviour.stall_warning_timeout {
            self.stall_warning_logged = false;
        }

        // A thinking stall is the agent **still working** and getting
        // nowhere. With no activity in the last `warning_timeout` there is
        // nobody to tell off: that is either the `complete_stall` case
        // (never published, see below) or a session waiting on its human,
        // and the two are indistinguishable from here.
        let working = self
            .last_activity
            .is_some_and(|at| at.elapsed() < self.config.behaviour.stall_warning_timeout);
        let Some(stall) = self.stall_detector.detect_stall().filter(|_| working) else {
            // Meaningful progress resumed: whatever stood no longer holds.
            if let Some(standing) = self.standing_thinking_stall.take() {
                self.event_emitter.emit(AntiHaltingEvent::StallCleared {
                    stall_type: standing.code().to_string(),
                    timestamp_secs: current_timestamp(),
                });
            }
            return None;
        };

        let (behaviour, duration) = match &stall {
            StallType::CompleteStall { duration_secs } => {
                (BehaviourPattern::CompleteStall, *duration_secs)
            }
            StallType::AnalysisParalysis { duration_secs, .. } => {
                (BehaviourPattern::AnalysisParalysis, *duration_secs)
            }
            StallType::ResearchLoop { duration_secs, .. } => {
                (BehaviourPattern::ResearchLoop, *duration_secs)
            }
            StallType::Thrashing { duration_secs, .. } => {
                (BehaviourPattern::Thrashing, *duration_secs)
            }
        };

        if self.standing_thinking_stall != Some(behaviour) {
            if let Some(previous) = self.standing_thinking_stall.take() {
                self.event_emitter.emit(AntiHaltingEvent::StallCleared {
                    stall_type: previous.code().to_string(),
                    timestamp_secs: current_timestamp(),
                });
            }
            self.standing_thinking_stall = Some(behaviour);
            // `complete_stall` is detected and logged but **never published**.
            // It means the detector saw no activity at all since its
            // baseline, and that is indistinguishable from a session idling
            // between human turns — the recorder cannot tell a thinking agent
            // that went quiet from a person who has not typed yet. Every
            // other classification rests on activity the detector actually
            // observed (model turns, reads, write/delete cycles), so it says
            // something about the agent rather than about the silence. An
            // agent process that really died ends its recording, which the
            // session's own terminal events report.
            let conclusion = (behaviour != BehaviourPattern::CompleteStall).then(|| {
                BehaviourConclusion::thinking_stall(behaviour, Duration::from_secs(duration))
            });
            self.event_emitter.emit(AntiHaltingEvent::StallDetected {
                stall_type: behaviour.code().to_string(),
                duration_secs: duration,
                conclusion,
                timestamp_secs: current_timestamp(),
            });
        }

        let feedback = feedback_from_stall(&stall);
        self.emit_feedback_event(&feedback);

        Some(feedback)
    }

    /// Takes any pending feedback that should be injected into the agent's context.
    ///
    /// This returns accumulated feedback and clears the internal buffer.
    pub fn take_pending_feedback(&mut self) -> Vec<AgentFeedback> {
        std::mem::take(&mut self.pending_feedback)
    }

    /// Clears the loop detector history.
    ///
    /// This should be called when the agent has acknowledged a loop detection
    /// and is taking corrective action.
    pub fn clear_loop_history(&mut self) {
        self.loop_detector.clear();
        // Nothing stands once the history is gone, and the next check must be
        // able to conclude afresh rather than believe a pattern still holds.
        if let Some(standing) = self.standing_loop.take() {
            self.event_emitter.emit(AntiHaltingEvent::LoopCleared {
                pattern_type: standing.code().to_string(),
                timestamp_secs: current_timestamp(),
            });
        }
    }

    /// Resets the stall detector baseline.
    ///
    /// This should be called when the agent has acknowledged a stall detection
    /// or when external events indicate the agent should get a fresh start.
    pub fn reset_stall_baseline(&mut self) {
        self.stall_detector.reset_baseline();
        self.stall_warning_logged = false;
        self.last_activity = None;
        if let Some(standing) = self.standing_thinking_stall.take() {
            self.event_emitter.emit(AntiHaltingEvent::StallCleared {
                stall_type: standing.code().to_string(),
                timestamp_secs: current_timestamp(),
            });
        }
    }

    /// Pauses the stall watchdog for a planned rate/usage-limit wait-out
    /// ending at `until` (`RAR5`): the agent is waiting on purpose for its
    /// account's limit to reset, which is not an unannounced hang, and the
    /// wait does not count toward the stall timeout afterwards.
    pub fn pause_for_rate_limit_wait(&mut self, until: Instant) {
        self.stall_detector.pause_until(until);
    }

    /// Returns the elapsed time for the current process, if any.
    #[must_use]
    pub fn elapsed(&self) -> Option<Duration> {
        self.active_process.as_ref().map(|p| p.elapsed())
    }

    /// Returns the time until the current deadline, if any.
    #[must_use]
    pub fn time_until_deadline(&self) -> Option<Duration> {
        self.active_process.as_ref().and_then(|p| p.time_until_deadline())
    }

    /// Emits a feedback event.
    fn emit_feedback_event(&self, feedback: &AgentFeedback) {
        self.event_emitter.emit(AntiHaltingEvent::feedback_generated(
            format!("{:?}", feedback.kind),
            &feedback.message,
            feedback.requires_attention(),
        ));
    }
}

impl Default for AntiHaltingMonitor {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl std::fmt::Debug for AntiHaltingMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AntiHaltingMonitor")
            .field("config", &self.config)
            .field("is_monitoring", &self.is_monitoring())
            .field("active_pid", &self.active_pid())
            .finish()
    }
}

/// Result of a hang condition check.
#[derive(Debug)]
pub struct HangCheckResult {
    /// Feedback to provide to the agent.
    pub feedback: AgentFeedback,

    /// Recommended action.
    pub action: HangAction,

    /// The stall this check concluded, when it concluded one — the ladder
    /// exhausted its extensions. `None` while the ladder is still working,
    /// and on a command whose stall was already concluded.
    pub conclusion: Option<StallConclusion>,
    /// The reminder this check sent about an already concluded command, when
    /// one was due (`[anti_halting.process_timeouts]`).
    pub reminder: Option<StallReminder>,
}

/// Hand one engine progress event to the monitor without ever blocking the
/// diagnosis: a full buffer drops the event (it is diagnostic detail) and a
/// gone monitor is ignored.
fn relay_progress(sender: &SyncSender<DiagnosisProgress>, event: DiagnosisProgress) {
    match sender.try_send(event) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => {}
        Err(TrySendError::Full(event)) => tracing::debug!(
            component = "ah-command-trace-server",
            operation = "anti_halting_diagnose",
            level = %event.level(),
            "diagnostic progress buffer full; dropping an escalation event"
        ),
    }
}

/// Run one output-guard operation for the command `pid` (`doing` names it in
/// the log), containing a panic in it: the panic is logged and `None`
/// returned, and the caller retires the guard, so each command logs at most
/// one such panic (`specs/Agent-Anti-Halting.md` § "Safety Invariants" 1).
///
/// The guard analyses arbitrary agent output on the live terminal path, so a
/// defect in it must cost the guard's report, never `ah` and the agent it
/// hosts. Containment works only where panics unwind: a build with
/// `panic = "abort"` (the workspace's release profile) aborts before
/// `catch_unwind` sees anything, which is why the guard crate itself must
/// stay panic-free.
fn run_output_guard<T>(pid: u32, doing: &str, operation: impl FnOnce() -> T) -> Option<T> {
    let operation = std::panic::AssertUnwindSafe(|| {
        #[cfg(test)]
        guard_panic_injection::fire(doing);
        operation()
    });
    // `AssertUnwindSafe`: whatever state the operation touched is the guard's,
    // and a guard that panicked is never used again.
    match std::panic::catch_unwind(operation) {
        Ok(value) => Some(value),
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("a non-string panic payload");
            tracing::warn!(
                component = "ah-command-trace-server",
                operation = "anti_halting_output_guard",
                pid,
                "the output guard panicked while {doing}; it is retired for this command, which \
                 stays monitored without it: {message}"
            );
            None
        }
    }
}

/// Test-only fault injection: makes the next output-guard operation of a
/// given kind on this thread panic, standing in for a defect in the guard's
/// analysis.
#[cfg(test)]
pub(super) mod guard_panic_injection {
    use std::cell::Cell;

    thread_local! {
        static ARMED: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    /// Panic in the next guard operation on this thread whose description
    /// is `doing` (`"taking a chunk"`, `"summarising"`).
    pub(in super::super) fn arm(doing: &'static str) {
        ARMED.with(|armed| armed.set(Some(doing)));
    }

    pub(super) fn fire(doing: &str) {
        if ARMED.with(|armed| armed.get()) == Some(doing) {
            ARMED.with(|armed| armed.set(None));
            panic!("injected output-guard panic while {doing}");
        }
    }
}

/// Persist the redacted `bundle` about `subject` — unless `store_artifacts` is
/// off — and return its absolute path, or `None` (logged) when it was not
/// persisted: evidence collection must not suppress the conclusion or reminder
/// it supports (`specs/Agent-Anti-Halting.md` § "Safety Invariants" 3).
fn persist_evidence(
    evidence_dir: &std::path::Path,
    store_artifacts: bool,
    bundle: &HangEvidenceBundle,
    subject: &StallSubject,
) -> Option<PathBuf> {
    let persisted = if store_artifacts {
        persist_bundle(evidence_dir, bundle)
    } else {
        Err(std::io::Error::other(
            "[anti_halting.diagnostics] store_artifacts is disabled",
        ))
    };
    match persisted {
        Ok(path) => Some(path),
        Err(error) => {
            tracing::warn!(
                component = "ah-command-trace-server",
                operation = "anti_halting_conclude",
                command_id = %subject.command_id,
                diagnosis_id = %bundle.diagnosis_id,
                evidence_dir = %evidence_dir.display(),
                "could not persist the evidence bundle; the stall is still reported, without a \
                 reference: {error}"
            );
            None
        }
    }
}

/// The bundle of a command the engine could not inspect: an `Unknown`
/// classification saying `why`, at L0, degraded by `error`, with the output
/// the monitor saw.
fn degraded_bundle(process: &MonitoredProcess, why: &str, error: &DiagError) -> HangEvidenceBundle {
    let mut bundle = HangEvidenceBundle::new(
        process.pid,
        Classification::new(BlockedCategory::Unknown, 0.0).with_evidence(why.to_string()),
    )
    .with_command(process.command.clone())
    .with_diagnostic_level(DiagnosticLevel::L0)
    .with_degradation(format!("no diagnosis: {error}"));
    if let Some(output) = process.recent_output() {
        bundle = bundle.with_output(OutputSample::from_output(&output, 10, 20));
    }
    if process.output_unknown.load(Ordering::Relaxed) {
        bundle = bundle.with_degradation(
            "output unknown: a process of the command's tree stopped reporting while it goes on; \
             the output sample may not be the last thing the command printed",
        );
    }
    bundle
}

/// Persist `bundle` under `evidence_dir` and return its absolute path.
///
/// Absolute because the path is the reference a notification carries, and a
/// reader runs the follow-up command from its own working directory.
///
/// The evidence directory is usually in the session's working tree, so it is
/// made to ignore itself in Git before the bundle is written
/// ([`ArtifactStore::keep_out_of_git`]). Failing to do so is logged and does
/// not stop the bundle from being persisted: evidence collection must not
/// suppress the conclusion it supports.
fn persist_bundle(
    evidence_dir: &std::path::Path,
    bundle: &HangEvidenceBundle,
) -> std::io::Result<PathBuf> {
    let base = if evidence_dir.is_absolute() {
        evidence_dir.to_path_buf()
    } else {
        std::env::current_dir()?.join(evidence_dir)
    };
    let store = ArtifactStore::new(base);
    if let Err(error) = store.keep_out_of_git() {
        tracing::warn!(
            component = "ah-command-trace-server",
            operation = "anti_halting_persist_evidence",
            diagnosis_id = %bundle.diagnosis_id,
            evidence_dir = %store.base_path().display(),
            "could not keep the evidence directory out of Git; the bundle is persisted \
             anyway and may show in `git status`: {error}"
        );
    }
    store.store_bundle(bundle)
}

/// Action recommended based on hang detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HangAction {
    /// Extend the deadline by the specified duration.
    ExtendDeadline(Duration),

    /// Trigger detailed diagnosis.
    TriggerDiagnosis,

    /// Kill the process.
    Kill,
}

/// Returns the current Unix timestamp in seconds.
fn current_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_monitor_creation() {
        let monitor = AntiHaltingMonitor::with_defaults();
        assert!(!monitor.is_monitoring());
        assert!(monitor.active_pid().is_none());
    }

    #[test]
    fn test_start_command() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        let result = monitor.start_command(12345, "cargo build");
        assert!(result.is_ok());
        assert!(monitor.is_monitoring());
        assert_eq!(monitor.active_pid(), Some(12345));
    }

    #[test]
    fn test_start_command_already_monitoring() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        monitor.start_command(12345, "cmd1").ok();
        let result = monitor.start_command(67890, "cmd2");

        assert!(matches!(
            result,
            Err(MonitorError::AlreadyMonitoring(12345))
        ));
    }

    #[test]
    fn test_stop_command() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        monitor.start_command(12345, "cargo build").ok();
        let result = monitor.stop_command(Some(0));

        assert!(result.is_ok());
        assert!(!monitor.is_monitoring());
        assert!(monitor.active_pid().is_none());
    }

    #[test]
    fn test_stop_command_no_active() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        let result = monitor.stop_command(Some(0));
        assert!(matches!(result, Err(MonitorError::NoActiveProcess)));
    }

    #[test]
    fn test_process_output() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        monitor.start_command(12345, "echo hello").ok();
        let result = monitor.process_output(b"Hello, world!\n");

        assert!(result.is_ok());
        assert!(result.unwrap_or(Some(AgentFeedback::stuck_process("err"))).is_none());
    }

    /// The output seen before the output became unknown is dropped when it
    /// is known again: it would otherwise read as the last thing printed and
    /// corroborate a prompt. Output after that is kept, and saying "known"
    /// while it is known drops nothing.
    #[test]
    fn output_from_before_the_unknown_state_is_dropped_when_it_ends() {
        let tail = AntiHaltingMonitor::recent_output;
        let mut monitor = AntiHaltingMonitor::with_defaults();
        monitor.start_command(12345, "sshd").ok();
        monitor.process_output(b"Password: ").ok();
        assert!(monitor.set_output_unknown(false));
        assert_eq!(tail(&monitor).as_deref(), Some("Password: "));
        monitor.set_output_unknown(true);
        assert_eq!(
            tail(&monitor).as_deref(),
            Some("Password: "),
            "kept while unknown, for the bundle, which says it may not be the last"
        );
        monitor.set_output_unknown(false);
        assert_eq!(tail(&monitor), None);
        monitor.process_output(b"done\n").ok();
        assert_eq!(tail(&monitor).as_deref(), Some("done\n"));
    }

    #[test]
    fn test_process_output_no_active() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        let result = monitor.process_output(b"test");
        assert!(matches!(result, Err(MonitorError::NoActiveProcess)));
    }

    #[test]
    fn test_check_hang_conditions_no_active() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        let result = monitor.check_hang_conditions();
        assert!(matches!(result, Err(MonitorError::NoActiveProcess)));
    }

    #[test]
    fn test_elapsed_time() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        assert!(monitor.elapsed().is_none());

        monitor.start_command(12345, "sleep 10").ok();

        let elapsed = monitor.elapsed();
        assert!(elapsed.is_some());
        assert!(elapsed.unwrap_or_default() < Duration::from_secs(1));
    }

    #[test]
    fn test_time_until_deadline() {
        let config = AntiHaltingConfig::default().with_initial_timeout(Duration::from_secs(60));
        let mut monitor = AntiHaltingMonitor::new(config);

        assert!(monitor.time_until_deadline().is_none());

        monitor.start_command(12345, "test").ok();

        let remaining = monitor.time_until_deadline();
        assert!(remaining.is_some());
        // Should be close to 60 seconds (accounting for test execution time)
        assert!(remaining.unwrap_or_default() > Duration::from_secs(55));
    }

    #[test]
    fn test_record_file_read() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        // Should not panic
        monitor.record_file_read("/path/to/file.rs");
    }

    #[test]
    fn test_record_api_call() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        // Should not panic
        monitor.record_api_call();
    }

    #[test]
    fn test_record_file_write() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        // Should not panic
        monitor.record_file_write("/path/to/file.rs");
    }

    #[test]
    fn test_clear_loop_history() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        // Record some actions
        monitor.start_command(1, "cmd1").ok();
        monitor.stop_command(Some(0)).ok();
        monitor.start_command(2, "cmd2").ok();
        monitor.stop_command(Some(0)).ok();

        // Clear should not panic
        monitor.clear_loop_history();
    }

    #[test]
    fn test_reset_stall_baseline() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        monitor.record_api_call();
        monitor.record_file_read("/test");

        // Reset should not panic
        monitor.reset_stall_baseline();
    }

    #[test]
    fn test_take_pending_feedback() {
        let mut monitor = AntiHaltingMonitor::with_defaults();

        // Initially empty
        let feedback = monitor.take_pending_feedback();
        assert!(feedback.is_empty());

        // After stop with error
        monitor.start_command(12345, "failing_command").ok();
        monitor.stop_command(Some(1)).ok();

        let feedback = monitor.take_pending_feedback();
        assert!(!feedback.is_empty());

        // Should be empty again after taking
        let feedback = monitor.take_pending_feedback();
        assert!(feedback.is_empty());
    }

    #[test]
    fn test_check_loop_detection_disabled() {
        let config = AntiHaltingConfig::default().with_loop_detection(false);
        let mut monitor = AntiHaltingMonitor::new(config);

        // Record many identical commands
        for _ in 0..10 {
            monitor.start_command(1, "git status").ok();
            monitor.stop_command(Some(0)).ok();
        }

        // Should not detect anything with loop detection disabled
        assert!(monitor.check_loop_detection().is_none());
    }

    #[test]
    fn test_check_stall_detection_disabled() {
        let config = AntiHaltingConfig::default().with_stall_detection(false);
        let mut monitor = AntiHaltingMonitor::new(config);

        // Record many API calls
        for _ in 0..100 {
            monitor.record_api_call();
        }

        // Should not detect anything with stall detection disabled
        assert!(monitor.check_stall_detection().is_none());
    }

    #[test]
    fn test_hang_action_equality() {
        assert_eq!(HangAction::Kill, HangAction::Kill);
        assert_eq!(HangAction::TriggerDiagnosis, HangAction::TriggerDiagnosis);
        assert_ne!(HangAction::Kill, HangAction::TriggerDiagnosis);

        let d1 = HangAction::ExtendDeadline(Duration::from_secs(30));
        let d2 = HangAction::ExtendDeadline(Duration::from_secs(30));
        let d3 = HangAction::ExtendDeadline(Duration::from_secs(60));

        assert_eq!(d1, d2);
        assert_ne!(d1, d3);
    }

    #[test]
    fn test_debug_impl() {
        let monitor = AntiHaltingMonitor::with_defaults();
        let debug_str = format!("{:?}", monitor);

        assert!(debug_str.contains("AntiHaltingMonitor"));
        assert!(debug_str.contains("is_monitoring"));
    }
}
