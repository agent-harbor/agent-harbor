// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session management for agent execution.
//!
//! This module provides a high-level interface for running agent sessions,
//! handling completion detection, verification, and evidence collection.

use crate::evidence::{CompletionReason, EvidenceCollector, ExitStatus};
use crate::status_file::StatusFile;
use crate::verification::{self, VerificationResults};
use ah_agents::acp_session::{AcpAgentSession, AcpSessionConfig};
use ah_config_types::sandbox::SandboxConfig;
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource, SessionState};
use ah_fs_snapshots_traits::SnapshotProviderKind;
use anyhow::{Context, Result};
use chrono::Utc;
use loop_driver_poc::snapshot_config::{SnapshotConfig, SnapshotManager};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

/// Configuration for a session runner.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Workspace directory for the agent
    pub workspace_dir: PathBuf,

    /// Agent command to launch (e.g., "opencode-local acp")
    pub agent_command: String,

    /// Timeout in seconds
    pub timeout_secs: u64,

    /// Session socket directory
    pub session_socket_dir: PathBuf,

    /// Sandbox configuration for terminal commands (None = no sandbox)
    pub sandbox_config: Option<SandboxConfig>,

    /// Filesystem snapshot provider kind (Disable = no snapshots)
    pub snapshot_provider: SnapshotProviderKind,

    /// Minimum interval between snapshots in milliseconds
    pub snapshot_min_interval_ms: u64,

    /// The session dimensions this driver knows (its campaign, milestone and
    /// the session's role), handed to the agent's launch as
    /// `AH_TELEMETRY_SESSION` so an Agent Harbor recorder in it exports them
    /// on its spans (`specs/OpenTelemetry-Observability-Export.md`).
    pub telemetry: ah_otel::LaunchSessionAttributes,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            workspace_dir: PathBuf::from("."),
            agent_command: "opencode-local acp".to_string(),
            timeout_secs: 600,
            session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
            sandbox_config: None,
            snapshot_provider: SnapshotProviderKind::Disable,
            snapshot_min_interval_ms: 500,
            telemetry: ah_otel::LaunchSessionAttributes::default(),
        }
    }
}

/// Result of a completed session.
#[derive(Debug, Clone)]
pub struct SessionResult {
    /// Exit status (code, reason, timestamp)
    pub exit_status: ExitStatus,

    /// Verification results (if verification was run)
    pub verification: Option<VerificationResults>,

    /// Whether the status file was updated during the session
    pub status_file_updated: bool,

    /// Whether the milestone was marked as completed
    pub milestone_completed: bool,
}

/// Session runner that manages agent execution and monitoring.
pub struct SessionRunner {
    /// Session configuration
    config: SessionConfig,

    /// Evidence collector
    evidence: EvidenceCollector,

    /// Status file before session (for change detection)
    status_file_before: Option<StatusFile>,

    /// Snapshot manager for creating snapshots at tool boundaries
    snapshot_manager: Option<Arc<SnapshotManager>>,
}

impl SessionRunner {
    /// Create a new session runner.
    ///
    /// # Arguments
    ///
    /// * `config` - Session configuration
    /// * `evidence` - Evidence collector for capturing session artifacts
    ///
    /// # Returns
    ///
    /// A new session runner ready to execute agent sessions.
    pub fn new(config: SessionConfig, evidence: EvidenceCollector) -> Self {
        // Initialize snapshot manager if snapshots are enabled
        let snapshot_manager = if !matches!(config.snapshot_provider, SnapshotProviderKind::Disable)
        {
            let snapshot_config = SnapshotConfig::new(
                config.snapshot_provider.clone(),
                config.workspace_dir.clone(),
            )
            .with_min_interval_ms(config.snapshot_min_interval_ms);

            match SnapshotManager::new(snapshot_config) {
                Ok(manager) => {
                    info!(
                        provider = ?config.snapshot_provider,
                        "Snapshot manager initialized for session"
                    );
                    Some(Arc::new(manager))
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        provider = ?config.snapshot_provider,
                        "Failed to initialize snapshot manager, continuing without snapshots"
                    );
                    None
                }
            }
        } else {
            debug!("Snapshots disabled for session");
            None
        };

        Self {
            config,
            evidence,
            status_file_before: None,
            snapshot_manager,
        }
    }

    /// Get the snapshot manager, if available.
    #[allow(dead_code)] // Public API for snapshot management access
    pub fn snapshot_manager(&self) -> Option<&Arc<SnapshotManager>> {
        self.snapshot_manager.as_ref()
    }

    /// Get reference to the evidence collector.
    pub fn evidence(&self) -> &EvidenceCollector {
        &self.evidence
    }

    /// Get mutable reference to the evidence collector.
    pub fn evidence_mut(&mut self) -> &mut EvidenceCollector {
        &mut self.evidence
    }

    /// Run a session from a status file.
    ///
    /// This:
    /// 1. Parses the status file
    /// 2. Generates the implementation prompt
    /// 3. Runs the agent session
    /// 4. Detects status file changes
    /// 5. Runs verification
    ///
    /// # Arguments
    ///
    /// * `status_path` - Path to the status file
    ///
    /// # Returns
    ///
    /// Session result with exit status, verification, and change detection.
    pub async fn run_from_status_file(&mut self, status_path: &Path) -> Result<SessionResult> {
        info!(
            status_file = %status_path.display(),
            "Running session from status file"
        );

        // Parse status file (before session)
        let status_file = StatusFile::parse(status_path)
            .with_context(|| format!("Failed to parse status file: {}", status_path.display()))?;

        // Store for later comparison
        self.status_file_before = Some(status_file.clone());

        // Capture status file before session
        self.evidence
            .write_status_file_before(status_path)
            .context("Failed to capture status file before session")?;

        // Generate implementation prompt
        let prompt = crate::prompt::generate_implementation_prompt(&status_file, status_path);

        // Write prompt to evidence
        self.evidence
            .write_task_prompt(&prompt)
            .context("Failed to write task prompt")?;

        info!(
            milestone = %status_file.current_milestone,
            "Generated implementation prompt for milestone"
        );

        // Run the session
        let (exit_status, verification) = self.run_with_prompt(&prompt).await?;

        // Capture status file after session
        self.evidence
            .write_status_file_after(status_path)
            .context("Failed to capture status file after session")?;

        // Detect status file changes
        let (status_file_updated, milestone_completed) =
            self.detect_status_file_changes(status_path)?;

        Ok(SessionResult {
            exit_status,
            verification,
            status_file_updated,
            milestone_completed,
        })
    }

    /// Run a session with a specific prompt.
    ///
    /// This is the core session execution logic, extracted from main.rs.
    ///
    /// # Arguments
    ///
    /// * `prompt` - The prompt to send to the agent
    ///
    /// # Returns
    ///
    /// Tuple of (exit status, optional verification results).
    pub async fn run_with_prompt(
        &mut self,
        prompt: &str,
    ) -> Result<(ExitStatus, Option<VerificationResults>)> {
        // Parse agent command
        let agent_command = AcpLaunchCommand::from_command_string(&self.config.agent_command)
            .map_err(|e| anyhow::anyhow!("Failed to parse agent command: {}", e))?;

        // Create session configuration
        let session_id = format!("loop-driver-{}", uuid::Uuid::new_v4());
        let acp_config = AcpSessionConfig {
            agent_command,
            workspace_dir: Some(self.config.workspace_dir.clone()),
            initial_prompt: Some(prompt.to_string()),
            session_socket_dir: self.config.session_socket_dir.clone(),
            protocol_version: 1,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,
            event_cache_size: 0,
            sandbox_config: self.config.sandbox_config.clone(),
            task_manager_socket: None,
            agent_env_vars: self.config.telemetry.env_pair().into_iter().collect(),
        };

        // Capture the test command before the agent is launched: the agent can
        // edit AGENTS.md, and verification runs the command it named at the start.
        let test_command = verification::read_test_command(&self.config.workspace_dir)
            .context("Failed to read the test command from AGENTS.md")?;

        info!(session_id = %session_id, "Creating ACP agent session");

        // Create and start session
        let mut session = AcpAgentSession::new(session_id.clone(), acp_config)
            .context("Failed to create ACP session")?;

        session.start().await.context("Failed to start ACP session")?;

        info!(session_id = %session_id, "Agent session started, monitoring for completion");

        // Monitor session with timeout
        let timeout_duration = Duration::from_secs(self.config.timeout_secs);
        let completion_reason =
            match timeout(timeout_duration, self.monitor_session(&mut session)).await {
                Ok(Ok(reason)) => reason,
                Ok(Err(e)) => {
                    error!(error = %e, "Session monitoring failed");
                    CompletionReason::Error
                }
                Err(_) => {
                    warn!(timeout_secs = self.config.timeout_secs, "Session timed out");
                    session.stop().await.ok();
                    CompletionReason::Timeout
                }
            };

        // Get final state
        let final_state = session.state();
        let exit_code = match final_state {
            SessionState::Completed => Some(0),
            SessionState::Failed => Some(1),
            _ => None,
        };

        let exit_status = ExitStatus {
            exit_code,
            completion_reason: completion_reason.clone(),
            ended_at: Utc::now(),
        };

        info!(
            exit_code = ?exit_status.exit_code,
            reason = ?exit_status.completion_reason,
            "Session ended"
        );

        // Run verification
        let verification_results = if matches!(completion_reason, CompletionReason::Normal) {
            info!("Running automatic verification");
            match self.run_verification(test_command) {
                Ok(results) => {
                    info!(
                        tests_passed = results.tests_passed,
                        files_exist = results.expected_files_exist,
                        status_valid = results.status_file_valid,
                        "Verification complete"
                    );
                    Some(results)
                }
                Err(e) => {
                    error!(error = %e, "Verification failed");
                    None
                }
            }
        } else {
            info!("Skipping verification due to abnormal completion");
            None
        };

        Ok((exit_status, verification_results))
    }

    /// Monitor session for completion, capturing events as evidence.
    async fn monitor_session(&mut self, session: &mut AcpAgentSession) -> Result<CompletionReason> {
        loop {
            // Wait for events
            if !session.wait_for_events().await {
                // Session ended
                debug!("Session ended normally");
                return Ok(CompletionReason::Normal);
            }

            // Poll all available events
            while let Some(event) = session.poll_event() {
                if self.process_event(&event).await {
                    // Completion detected via stopReason in ACP message
                    debug!("Session completion detected via stopReason");
                    return Ok(CompletionReason::Normal);
                }
            }

            // Check if session is in a terminal state
            match session.state() {
                SessionState::Completed => {
                    debug!("Session reached Completed state");
                    return Ok(CompletionReason::Normal);
                }
                SessionState::Failed => {
                    warn!("Session reached Failed state");
                    return Ok(CompletionReason::Error);
                }
                _ => {
                    // Continue monitoring
                }
            }
        }
    }

    /// Process a single event and record it in evidence.
    ///
    /// This method also creates filesystem snapshots at tool boundaries when
    /// snapshots are enabled. Snapshots are created before each terminal command
    /// execution (SandboxCommandStarted event) to enable time-travel debugging.
    ///
    /// Returns true if session completion was detected (stopReason in ACP message).
    async fn process_event(&mut self, event: &SessionEvent) -> bool {
        match event {
            SessionEvent::RawAcpMessage { raw_json, .. } => {
                // Record all ACP messages
                self.evidence.record_acp_message(raw_json);
                // Check for completion response (stopReason: "end_turn")
                if let Ok(json) = serde_json::from_str::<Value>(raw_json) {
                    if let Some(stop_reason) = json.get("result").and_then(|r| r.get("stopReason"))
                    {
                        info!(stop_reason = %stop_reason, "Detected session completion via stopReason");
                        return true;
                    }
                }
                false
            }
            SessionEvent::Log { message, .. } => {
                // Record as stdout
                self.evidence.record_stdout(message);
                false
            }
            SessionEvent::SandboxCommandStarted {
                execution_id,
                command,
                ..
            } => {
                debug!(execution_id = %execution_id, command = %command, "Command started");

                // Create a snapshot before the command executes (at tool boundary)
                // This enables time-travel to the state before each command
                if let Some(snapshot_manager) = &self.snapshot_manager {
                    let label = format!("before-cmd-{}", execution_id);
                    match snapshot_manager.create_snapshot(&label, Some(command)).await {
                        Ok(Some(record)) => {
                            debug!(
                                snapshot_id = %record.id,
                                execution_id = %execution_id,
                                "Created snapshot at command boundary"
                            );
                            // Record snapshot in evidence
                            self.evidence.record_snapshot(&record);
                        }
                        Ok(None) => {
                            // Rate limited, no snapshot created
                            debug!(
                                execution_id = %execution_id,
                                "Snapshot creation rate-limited"
                            );
                        }
                        Err(e) => {
                            warn!(
                                error = %e,
                                execution_id = %execution_id,
                                "Failed to create snapshot at command boundary"
                            );
                        }
                    }
                }

                self.evidence.record_stdout(&format!(">>> Command started: {}\n", command));
                false
            }
            SessionEvent::SandboxCommandCompleted {
                execution_id,
                exit_code,
                ..
            } => {
                debug!(execution_id = %execution_id, exit_code = ?exit_code, "Command completed");
                self.evidence.record_stdout(&format!(
                    ">>> Command completed: {} (exit code: {:?})\n",
                    execution_id, exit_code
                ));
                false
            }
            SessionEvent::Status { status, .. } => {
                debug!(status = ?status, "Status update");
                false
            }
            _ => {
                // Ignore other event types for now
                false
            }
        }
    }

    /// Run verification on the workspace with the test command captured
    /// before the agent was launched.
    fn run_verification(&self, test_command: Option<String>) -> Result<VerificationResults> {
        let verifier = verification::Verifier::new(&self.config.workspace_dir, test_command);
        verifier.verify()
    }

    /// Detect changes in the status file.
    ///
    /// Compares the status file before and after the session to detect:
    /// - Whether the file was modified at all
    /// - Whether the current milestone was marked as completed
    ///
    /// # Arguments
    ///
    /// * `status_path` - Path to the status file
    ///
    /// # Returns
    ///
    /// Tuple of (file_updated, milestone_completed).
    fn detect_status_file_changes(&self, status_path: &Path) -> Result<(bool, bool)> {
        // Parse status file after session
        let status_file_after = match StatusFile::parse(status_path) {
            Ok(sf) => sf,
            Err(e) => {
                warn!(error = %e, "Failed to parse status file after session");
                return Ok((false, false));
            }
        };

        let status_file_before = match &self.status_file_before {
            Some(sf) => sf,
            None => {
                // No before snapshot, can't detect changes
                return Ok((false, false));
            }
        };

        // Check if current milestone changed to completed
        let milestone_completed = if let (Some(before_milestone), Some(after_milestone)) = (
            status_file_before.get_current_milestone(),
            status_file_after.get_current_milestone(),
        ) {
            before_milestone.status != crate::status_file::MilestoneStatus::Completed
                && after_milestone.status == crate::status_file::MilestoneStatus::Completed
        } else {
            false
        };

        // Check if any deliverables were modified
        let deliverables_changed = if let (Some(before_milestone), Some(after_milestone)) = (
            status_file_before.get_current_milestone(),
            status_file_after.get_current_milestone(),
        ) {
            before_milestone.deliverables != after_milestone.deliverables
        } else {
            false
        };

        // File is considered updated if deliverables changed or milestone completed
        let file_updated = deliverables_changed || milestone_completed;

        info!(
            file_updated = file_updated,
            milestone_completed = milestone_completed,
            "Status file change detection complete"
        );

        Ok((file_updated, milestone_completed))
    }

    /// Finalize the session and write all evidence.
    ///
    /// # Arguments
    ///
    /// * `result` - The session result
    ///
    /// # Returns
    ///
    /// Result indicating success or failure.
    pub fn finalize(&self, result: &SessionResult) -> Result<()> {
        self.evidence
            .finalize(&result.exit_status, result.verification.as_ref())
            .context("Failed to finalize evidence collection")
    }
}
