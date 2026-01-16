// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loop driver orchestration for long-horizon task execution.
//!
//! This module implements the main loop for M2:
//! 1. Implementation agent execution (from session.rs)
//! 2. Coordinator agent execution (detects abandonment or selects reviewers)
//!
//! Future milestones will add:
//! 3. Review agents execution
//! 4. Supervisor agent execution

use crate::coordinator::{self, CoordinatorConfig, CoordinatorOutput};
use crate::evidence::EvidenceCollector;
use crate::review_runner::{self, ReviewConfig, ReviewResults};
use crate::session::{SessionConfig, SessionResult, SessionRunner};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tracing::info;

/// Configuration for the loop driver.
#[derive(Debug, Clone)]
pub struct LoopConfig {
    /// Workspace directory
    pub workspace_dir: PathBuf,

    /// Status file path
    #[allow(dead_code)] // Used for validation, may be used in future milestones
    pub status_file_path: PathBuf,

    /// Agent command for implementation (e.g., "opencode-local acp")
    pub implementation_agent_command: String,

    /// Agent command for coordinator (e.g., "opencode-local acp")
    pub coordinator_agent_command: String,

    /// Timeout for implementation agent in seconds
    pub implementation_timeout_secs: u64,

    /// Timeout for coordinator agent in seconds
    pub coordinator_timeout_secs: u64,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            workspace_dir: PathBuf::from("."),
            status_file_path: PathBuf::from(".status.org"),
            implementation_agent_command: "opencode-local acp".to_string(),
            coordinator_agent_command: "opencode-local acp".to_string(),
            implementation_timeout_secs: 600,
            coordinator_timeout_secs: 600,
        }
    }
}

/// Result of running the full loop.
#[derive(Debug)]
#[allow(dead_code)] // Complete and Error variants reserved for future milestones
pub enum LoopResult {
    /// Reviews completed - ready for supervisor (M3)
    ReviewsComplete {
        /// Results from all reviewers
        review_results: ReviewResults,
    },

    /// Coordinator detected abandonment - needs human intervention
    /// For M2, we just flag this - no research agent yet
    NeedsExpertHelp {
        /// Branch point ID from which to fork
        branch_point: String,
        /// Expert feedback to inject
        feedback: String,
    },

    /// Implementation completed without needing review (shouldn't happen in normal flow)
    Complete,

    /// Error occurred during loop execution
    Error(String),
}

/// Loop driver that orchestrates the long-horizon execution loop.
pub struct LoopDriver {
    /// Loop configuration
    config: LoopConfig,
}

impl LoopDriver {
    /// Create a new loop driver.
    ///
    /// # Arguments
    ///
    /// * `config` - Loop configuration
    ///
    /// # Returns
    ///
    /// A new loop driver instance.
    pub fn new(config: LoopConfig) -> Self {
        Self { config }
    }

    /// Run the full loop: Implementation → Coordinator → Reviews
    ///
    /// For M3, this implements steps 1-3 of the long-horizon loop:
    /// 1. Launch implementation agent
    /// 2. Launch coordinator agent to detect abandonment or select reviewers
    /// 3. Launch review agents sequentially (NEW in M3)
    ///
    /// Future milestones will add:
    /// 4. Launch supervisor agent
    ///
    /// # Arguments
    ///
    /// * `status_file_path` - Path to the status file
    ///
    /// # Returns
    ///
    /// The loop result indicating the next action to take.
    pub async fn run(&mut self, status_file_path: &Path) -> Result<LoopResult> {
        info!(
            status_file = %status_file_path.display(),
            workspace = %self.config.workspace_dir.display(),
            "Starting long-horizon loop (M3: Implementation + Coordinator + Reviews)"
        );

        // Parse status file to get task description for evidence directory
        let status_file = crate::status_file::StatusFile::parse(status_file_path)
            .context("Failed to parse status file")?;

        let task_description = format!(
            "{} - {}",
            status_file.current_milestone,
            status_file
                .get_current_milestone()
                .map(|m| m.title.as_str())
                .unwrap_or("Unknown")
        );

        // Create evidence collector
        let mut evidence = EvidenceCollector::new(&self.config.workspace_dir, &task_description)
            .context("Failed to create evidence collector")?;

        info!(
            evidence_dir = %evidence.output_dir().display(),
            "Evidence collection initialized for loop run"
        );

        // STEP 1: Run implementation agent
        info!("STEP 1: Launching implementation agent");

        let session_config = SessionConfig {
            workspace_dir: self.config.workspace_dir.clone(),
            agent_command: self.config.implementation_agent_command.clone(),
            timeout_secs: self.config.implementation_timeout_secs,
            session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
        };

        let mut session_runner = SessionRunner::new(session_config, evidence);

        let session_result = session_runner
            .run_from_status_file(status_file_path)
            .await
            .context("Implementation agent session failed")?;

        info!(
            exit_code = ?session_result.exit_status.exit_code,
            "Implementation agent completed"
        );

        // Reclaim evidence from session runner
        evidence = session_runner.evidence_mut().clone();

        // STEP 2: Run coordinator agent
        info!("STEP 2: Launching coordinator agent");

        let coordinator_result = self
            .run_coordinator_step(&session_result, &mut evidence)
            .await
            .context("Coordinator agent failed")?;

        // STEP 3: Run review agents (M3)
        let final_result = match coordinator_result {
            CoordinatorOutput::RequestReviews {
                reviewers,
                reasoning,
            } => {
                info!(
                    reviewers = ?reviewers,
                    reasoning = %reasoning,
                    "STEP 3: Launching review agents sequentially"
                );

                // Get diff summary for reviewers
                let diff_summary_path = evidence.output_dir().join("05_workspace_diff.patch");
                let diff_summary =
                    std::fs::read_to_string(&diff_summary_path).with_context(|| {
                        format!(
                            "Failed to read diff summary: {}",
                            diff_summary_path.display()
                        )
                    })?;

                // Create review configuration
                let review_config = ReviewConfig {
                    agent_command: self.config.coordinator_agent_command.clone(),
                    timeout: std::time::Duration::from_secs(self.config.coordinator_timeout_secs),
                };

                // Get available reviewers
                let available_reviewers = coordinator::get_default_reviewers();

                // Run reviews sequentially
                let review_results = review_runner::run_reviews_sequential(
                    &self.config.workspace_dir,
                    &reviewers,
                    &available_reviewers,
                    &diff_summary,
                    &review_config,
                    &mut evidence,
                )
                .await
                .context("Review execution failed")?;

                info!(
                    all_passed = review_results.all_passed,
                    reviewer_count = review_results.reviewer_outputs.len(),
                    "Review agents completed"
                );

                LoopResult::ReviewsComplete { review_results }
            }
            CoordinatorOutput::DeliverExpertHelp {
                branch_point_id,
                expert_feedback,
            } => {
                info!(
                    branch_point = %branch_point_id,
                    "Coordinator detected abandonment - needs expert help"
                );
                LoopResult::NeedsExpertHelp {
                    branch_point: branch_point_id,
                    feedback: expert_feedback,
                }
            }
        };

        // Finalize evidence
        session_runner
            .finalize(&session_result)
            .context("Failed to finalize evidence")?;

        info!(
            evidence_dir = %session_runner.evidence().output_dir().display(),
            "Loop execution complete - review evidence"
        );

        Ok(final_result)
    }

    /// Run the coordinator step.
    ///
    /// This analyzes the implementation agent's output and decides whether
    /// abandonment occurred or which reviewers to invoke.
    ///
    /// # Arguments
    ///
    /// * `_session_result` - Result from the implementation agent session (unused for now)
    /// * `evidence` - Evidence collector to capture coordinator artifacts
    ///
    /// # Returns
    ///
    /// The coordinator's decision (abandonment or reviewer selection).
    async fn run_coordinator_step(
        &self,
        _session_result: &SessionResult,
        evidence: &mut EvidenceCollector,
    ) -> Result<CoordinatorOutput> {
        // Read status file content (before session)
        let status_file_before_path = evidence.output_dir().join("08_status_file_before.org");
        let status_file_content =
            std::fs::read_to_string(&status_file_before_path).with_context(|| {
                format!(
                    "Failed to read status file before: {}",
                    status_file_before_path.display()
                )
            })?;

        // Read implementation logs (ACP transcript)
        let implementation_logs_path = evidence.output_dir().join("02_acp_transcript.jsonl");
        let implementation_logs =
            std::fs::read_to_string(&implementation_logs_path).with_context(|| {
                format!(
                    "Failed to read implementation logs: {}",
                    implementation_logs_path.display()
                )
            })?;

        // Read diff summary
        let diff_summary_path = evidence.output_dir().join("05_workspace_diff.patch");
        let diff_summary = std::fs::read_to_string(&diff_summary_path).with_context(|| {
            format!(
                "Failed to read diff summary: {}",
                diff_summary_path.display()
            )
        })?;

        // Create coordinator configuration
        let coordinator_config = CoordinatorConfig {
            agent_command: self.config.coordinator_agent_command.clone(),
            timeout: std::time::Duration::from_secs(self.config.coordinator_timeout_secs),
            available_reviewers: coordinator::get_default_reviewers(),
        };

        // Run coordinator
        let coordinator_output = coordinator::run_coordinator(
            &self.config.workspace_dir,
            &implementation_logs,
            &diff_summary,
            &status_file_content,
            &coordinator_config,
            evidence,
        )
        .await
        .context("Coordinator execution failed")?;

        Ok(coordinator_output)
    }
}
