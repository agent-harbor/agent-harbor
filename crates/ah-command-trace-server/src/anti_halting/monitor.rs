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
//! │  │  - Progress sampling (via ah-hang-diag)                  │ │
//! │  │  - Diagnostic escalation                                 │ │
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
//! // Check for hang conditions
//! if let Some(diagnosis) = monitor.check_hang_conditions()? {
//!     // Take appropriate action
//! }
//!
//! // Command completed
//! monitor.stop_command(exit_code)?;
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_hang_diag::{
    ArtifactStore, BlockedCategory, Classification, DiagnosticLevel, HangEvidenceBundle,
    StallConclusion, StallDelivery, StallSubject, redact_evidence_bundle,
};
use ah_loop_detector::{AgentAction, LoopDetector};
use ah_output_guard::{OutputGuard, OutputSummary};
use ah_stall_detector::{StallDetector, StallType, WorkspaceState};
use thiserror::Error;

use super::config::AntiHaltingConfig;
use super::events::{AntiHaltingEvent, EventEmitter, NoOpEventEmitter, uuid_v4_like};
use super::feedback::{AgentFeedback, feedback_from_loop_pattern, feedback_from_stall};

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

    /// Command string.
    command: String,

    /// When monitoring started.
    started_at: Instant,

    /// Current deadline for timeout.
    deadline: Instant,

    /// Number of timeout extensions granted.
    extension_count: u32,

    /// Output guard for this process.
    output_guard: OutputGuard,

    /// Whether output has been truncated.
    output_truncated: bool,

    /// Total output bytes processed.
    output_bytes: usize,
}

impl MonitoredProcess {
    fn new(pid: u32, command: String, config: &AntiHaltingConfig) -> Self {
        let output_guard = OutputGuard::new(config.to_output_guard_config());
        let now = Instant::now();

        Self {
            pid,
            command_id: format!("cmd-{}", uuid_v4_like()),
            concluded: None,
            command,
            started_at: now,
            deadline: now + config.initial_timeout,
            extension_count: 0,
            output_guard,
            output_truncated: false,
            output_bytes: 0,
        }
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
        self.extension_count += 1;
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
}

impl AntiHaltingMonitor {
    /// Creates a new anti-halting monitor with the given configuration.
    #[must_use]
    pub fn new(config: AntiHaltingConfig) -> Self {
        let loop_detector = LoopDetector::new(config.to_loop_detector_config());
        let stall_detector = StallDetector::new(config.to_stall_detector_config());

        Self {
            config,
            active_process: None,
            loop_detector,
            stall_detector,
            event_emitter: Arc::new(NoOpEventEmitter),
            pending_feedback: Vec::new(),
        }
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

        // Finalize output guard
        let summary = process.output_guard.finish();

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

        // Process through output guard
        let result = process.output_guard.process(chunk)?;

        // Check if truncation just occurred
        if let ah_output_guard::GuardResult::Redirected {
            redirect_path,
            summary,
        } = result
        {
            if !process.output_truncated {
                process.output_truncated = true;

                // Emit event
                self.event_emitter.emit(AntiHaltingEvent::output_truncated(
                    process.pid,
                    process.output_guard.lines_processed(),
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
    /// This should be called periodically (e.g., every second) to check
    /// if the monitored process appears to be stuck.
    ///
    /// # Returns
    ///
    /// Returns `Some(feedback)` if a hang condition is detected, along with
    /// the recommended action (extend, diagnose, or kill).
    ///
    /// # Errors
    ///
    /// Returns an error if no process is being monitored.
    pub fn check_hang_conditions(&mut self) -> MonitorResult<Option<HangCheckResult>> {
        let process = self.active_process.as_mut().ok_or(MonitorError::NoActiveProcess)?;

        // Not past deadline yet
        if !process.is_past_deadline() {
            return Ok(None);
        }

        // Check if we've exceeded max extensions
        if process.extension_count >= self.config.max_timeout_extensions {
            let feedback =
                AgentFeedback::stuck_process("Maximum timeout extensions exceeded".to_string())
                    .with_pid(process.pid)
                    .with_command(&process.command)
                    .with_suggestion("The process has not completed within the allowed time".into())
                    .with_suggestion("Consider terminating the process".into());

            // The ladder is exhausted: every extension it may grant has been
            // granted and the command still has not completed. That is the
            // monitor's conclusion, so it is reported — once — with a bundle
            // that says honestly how little the conclusion rests on. No
            // diagnostic engine ran on this path, which is what `degraded`
            // and the L0 level state; a richer bundle replaces it when the
            // L0-L3 engine concludes first.
            let conclusion = if process.concluded.is_none() {
                let extensions = process.extension_count;
                let bundle = HangEvidenceBundle::new(
                    process.pid,
                    Classification::new(BlockedCategory::Unknown, 0.0).with_evidence(format!(
                        "deadline extended {extensions} time(s), the configured maximum, \
                         without the command completing"
                    )),
                )
                .with_command(process.command.clone())
                .with_diagnostic_level(DiagnosticLevel::L0)
                .with_degradation(
                    "no diagnostic engine ran: the ladder was exhausted by timeout extensions",
                );
                Some(self.conclude_stall(bundle)?)
            } else {
                None
            };

            return Ok(Some(HangCheckResult {
                feedback,
                action: HangAction::Kill,
                conclusion,
            }));
        }

        // In a real implementation, we would use ah-hang-diag to sample progress
        // and determine if the process is making forward progress.
        // For now, we provide a simplified check based on output activity.

        let has_recent_output = process.output_guard.elapsed() < Duration::from_secs(5);

        if has_recent_output && self.config.progress_aware {
            // Extend deadline due to output activity
            let extension = self.config.initial_timeout / 2;
            process.extend_deadline(extension);

            let new_deadline = current_timestamp() + extension.as_secs();

            self.event_emitter.emit(AntiHaltingEvent::timeout_extended(
                process.pid,
                "Output activity detected",
                new_deadline,
                process.extension_count,
            ));

            let feedback = AgentFeedback::extending_timeout(format!(
                "Timeout extended due to output activity (extension #{})",
                process.extension_count
            ))
            .with_pid(process.pid);

            return Ok(Some(HangCheckResult {
                feedback,
                action: HangAction::ExtendDeadline(extension),
                conclusion: None,
            }));
        }

        // No progress detected - trigger diagnosis
        self.event_emitter.emit(AntiHaltingEvent::diagnostic_started(process.pid, 0));

        let feedback = AgentFeedback::stuck_process(format!(
            "Process has not produced output for {:?}",
            process.output_guard.elapsed()
        ))
        .with_pid(process.pid)
        .with_command(&process.command)
        .with_suggestion("The process may be waiting for input".into())
        .with_suggestion("Consider checking if the command requires interaction".into())
        .with_suggestion("Press Ctrl-C to cancel if the command is stuck".into());

        Ok(Some(HangCheckResult {
            feedback,
            action: HangAction::TriggerDiagnosis,
            conclusion: None,
        }))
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
    ///   1. the bundle is redacted (`ah_hang_diag::redact_evidence_bundle`), so
    ///      nothing persisted or referenced carries a credential the command
    ///      printed;
    ///   2. it is persisted under [`AntiHaltingConfig::evidence_dir`], and its
    ///      absolute path becomes the conclusion's reference;
    ///   3. [`AntiHaltingEvent::StallConcluded`] is emitted with a
    ///      [`StallConclusion`] — the reference plus the bundle's
    ///      substrate-classified fields, never its prose.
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
        let evidence_dir = self.config.evidence_dir.clone();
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

        redact_evidence_bundle(&mut bundle);
        let bundle_path = match persist_bundle(&evidence_dir, &bundle) {
            Ok(path) => Some(path),
            Err(error) => {
                tracing::warn!(
                    component = "ah-command-trace-server",
                    operation = "anti_halting_conclude",
                    command_id = %subject.command_id,
                    diagnosis_id = %bundle.diagnosis_id,
                    evidence_dir = %evidence_dir.display(),
                    "could not persist the evidence bundle; the stall is still concluded and \
                     reported without a reference: {error}"
                );
                None
            }
        };

        let conclusion = StallConclusion::from_bundle(
            subject,
            &bundle,
            bundle_path,
            stalled_for,
            StallDelivery::Monitor,
        );
        process.concluded = Some(conclusion.clone());
        tracing::info!(
            component = "ah-command-trace-server",
            operation = "anti_halting_conclude",
            command_id = %conclusion.subject.command_id,
            pid = conclusion.subject.pid,
            diagnosis_id = %conclusion.diagnosis_id,
            category = conclusion.category.code(),
            "concluded a stall"
        );
        self.event_emitter.emit(AntiHaltingEvent::StallConcluded {
            conclusion: conclusion.clone(),
            timestamp_secs: current_timestamp(),
        });
        Ok(conclusion)
    }

    /// Records a file read operation for loop/stall detection.
    pub fn record_file_read(&mut self, path: impl Into<String>) {
        let path = path.into();

        if self.config.loop_detection {
            self.loop_detector.record_action(AgentAction::file_read(&path));
        }

        if self.config.stall_detection {
            self.stall_detector.record_file_read(&path);
        }
    }

    /// Records an API call for stall detection.
    pub fn record_api_call(&mut self) {
        if self.config.stall_detection {
            self.stall_detector.record_api_call();
        }
    }

    /// Records a file write operation for stall detection.
    pub fn record_file_write(&mut self, path: impl Into<String>) {
        if self.config.stall_detection {
            self.stall_detector.record_file_write(path);
        }
    }

    /// Updates workspace state for stall detection.
    pub fn update_workspace_state(&mut self, state: WorkspaceState) {
        if self.config.stall_detection {
            self.stall_detector.update(state);
        }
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

        if let Some(pattern) = self.loop_detector.detect() {
            // Emit event
            let (pattern_type, count, pattern_str) = match &pattern {
                ah_loop_detector::LoopPattern::CommandLoop { command, count } => {
                    ("command_loop", *count, command.clone())
                }
                ah_loop_detector::LoopPattern::ReadLoop { path, count } => {
                    ("read_loop", *count, path.to_string_lossy().to_string())
                }
                ah_loop_detector::LoopPattern::TestLoop {
                    test_name, count, ..
                } => ("test_loop", *count, test_name.clone()),
                ah_loop_detector::LoopPattern::Oscillation { pattern, cycles } => {
                    ("oscillation", *cycles, pattern.join(" -> "))
                }
            };

            self.event_emitter.emit(AntiHaltingEvent::loop_detected(
                pattern_type,
                count,
                &pattern_str,
            ));

            let feedback = feedback_from_loop_pattern(&pattern);
            self.emit_feedback_event(&feedback);

            return Some(feedback);
        }

        None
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

        if let Some(stall) = self.stall_detector.detect_stall() {
            // Emit event
            let (stall_type, duration) = match &stall {
                StallType::CompleteStall { duration_secs } => ("complete_stall", *duration_secs),
                StallType::AnalysisParalysis { duration_secs, .. } => {
                    ("analysis_paralysis", *duration_secs)
                }
                StallType::ResearchLoop { duration_secs, .. } => ("research_loop", *duration_secs),
                StallType::Thrashing { duration_secs, .. } => ("thrashing", *duration_secs),
            };

            self.event_emitter.emit(AntiHaltingEvent::stall_detected(stall_type, duration));

            let feedback = feedback_from_stall(&stall);
            self.emit_feedback_event(&feedback);

            return Some(feedback);
        }

        None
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
    }

    /// Resets the stall detector baseline.
    ///
    /// This should be called when the agent has acknowledged a stall detection
    /// or when external events indicate the agent should get a fresh start.
    pub fn reset_stall_baseline(&mut self) {
        self.stall_detector.reset_baseline();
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
}

/// Persist `bundle` under `evidence_dir` and return its absolute path.
///
/// Absolute because the path is the reference a notification carries, and a
/// reader runs the follow-up command from its own working directory.
fn persist_bundle(
    evidence_dir: &std::path::Path,
    bundle: &HangEvidenceBundle,
) -> std::io::Result<PathBuf> {
    let base = if evidence_dir.is_absolute() {
        evidence_dir.to_path_buf()
    } else {
        std::env::current_dir()?.join(evidence_dir)
    };
    ArtifactStore::new(base).store_bundle(bundle)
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
