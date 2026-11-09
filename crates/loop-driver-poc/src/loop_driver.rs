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

use crate::acp_extensions::{AcpExtensionClient, HarborCapabilities};
use crate::coordinator::{self, CoordinatorConfig, CoordinatorOutput};
use crate::evidence::EvidenceCollector;
use crate::review_runner;
use crate::session::{SessionConfig, SessionResult, SessionRunner};
use ah_lib_loader::AhLib;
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

    /// AhLib loader for loading agent prompts and reviewer specs.
    pub ah_lib: AhLib,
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
            ah_lib: AhLib::default(),
        }
    }
}

/// Result of running the full loop.
#[derive(Debug)]
#[allow(dead_code)] // Some variants reserved for future implementation
pub enum LoopResult {
    /// Milestone completed successfully (M4)
    Complete {
        /// Final supervisor output
        supervisor_output: crate::supervisor::SupervisorOutput,
    },

    /// Need another implementation iteration (M4)
    ContinueImplementation {
        /// Feedback for the implementation agent
        feedback: String,
        /// Iteration count
        iteration: usize,
    },

    /// Need another review round (M4)
    ContinueReviews {
        /// Reviewers to invoke
        reviewers: Vec<String>,
        /// Iteration count
        iteration: usize,
    },

    /// Coordinator detected abandonment - needs human intervention
    /// For M2, we just flag this - no research agent yet
    NeedsExpertHelp {
        /// Branch point ID from which to fork
        branch_point: String,
        /// Expert feedback to inject
        feedback: String,
    },

    /// Supervisor flagged for human intervention (M4)
    FlaggedForHuman {
        /// Reason why human is needed
        reason: String,
        /// Iteration count when flagged
        iteration: usize,
    },

    /// Error occurred during loop execution
    Error(String),
}

/// Loop driver that orchestrates the long-horizon execution loop.
pub struct LoopDriver {
    /// Loop configuration
    config: LoopConfig,

    /// Current iteration count
    iteration: usize,

    /// Campaign identity minted at construction, carried on every
    /// `dispatcher_restart` objective event so the prevented-halts metric can
    /// dedup by `(session_id, campaign_id, restart_seq)`
    /// (see `specs/Prevented-Halts-Metric.md`). Consumed by
    /// [`LoopDriver::record_dispatcher_restart`] at the outer-restart site; the
    /// POC's `run()` does not yet reach the outer restart loop.
    #[allow(dead_code)]
    campaign_id: String,

    /// The outer-restart counter. `0` means no dispatcher has been respawned
    /// yet; each transparent respawn increments it and is used as the
    /// `restart_seq` of the emitted objective event.
    #[allow(dead_code)]
    restart_seq: u32,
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
        Self {
            config,
            iteration: 0,
            campaign_id: format!("campaign-{}", uuid::Uuid::new_v4()),
            restart_seq: 0,
        }
    }

    /// The campaign identity minted for this driver (dedup-key component of the
    /// `dispatcher_restart` prevented-halts source).
    #[allow(dead_code)] // consumed at the outer-restart site + verification tests
    pub fn campaign_id(&self) -> &str {
        &self.campaign_id
    }

    /// Record a transparent dispatcher restart: the loop driver respawned a
    /// fresh dispatcher session to continue the campaign that would otherwise
    /// have ended (the "outer restart loop" of
    /// `specs/Long-Horizon-Task-Execution.md`).
    ///
    /// Mints the next `restart_seq` and returns the objective
    /// [`ah_rest_api_contract::SessionEvent::DispatcherRestarted`] event the
    /// prevented-halts metric counts. A controlled `# Stop` halt does NOT call
    /// this (the driver stops instead of respawning), so it is never counted.
    #[allow(dead_code)] // wired at the outer-restart site; exercised by tests
    pub fn record_dispatcher_restart(
        &mut self,
        timestamp: u64,
    ) -> ah_rest_api_contract::SessionEvent {
        self.restart_seq = self.restart_seq.saturating_add(1);
        ah_rest_api_contract::SessionEvent::dispatcher_restarted(
            self.campaign_id.clone(),
            self.restart_seq,
            timestamp,
        )
    }

    /// Run the full loop: Implementation → Coordinator → Reviews → Supervisor
    ///
    /// For M4, this implements the complete long-horizon loop:
    /// 1. Launch implementation agent
    /// 2. Launch coordinator agent to detect abandonment or select reviewers
    /// 3. Launch review agents sequentially
    /// 4. Launch supervisor agent to make decision (NEW in M4)
    /// 5. Execute decision: loop back, complete, or flag for human
    ///
    /// # Arguments
    ///
    /// * `status_file_path` - Path to the status file
    ///
    /// # Returns
    ///
    /// The loop result indicating the final outcome.
    pub async fn run(&mut self, status_file_path: &Path) -> Result<LoopResult> {
        info!(
            status_file = %status_file_path.display(),
            workspace = %self.config.workspace_dir.display(),
            "Starting long-horizon loop (M4: Full loop with supervisor)"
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

        // Main decision loop
        loop {
            self.iteration += 1;

            info!(iteration = self.iteration, "Starting iteration");

            // STEP 1: Run implementation agent
            info!("STEP 1: Launching implementation agent");

            let session_config = SessionConfig {
                workspace_dir: self.config.workspace_dir.clone(),
                agent_command: self.config.implementation_agent_command.clone(),
                timeout_secs: self.config.implementation_timeout_secs,
                session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
                // Sandbox configuration is passed via CLI to session.rs;
                // loop_driver.rs doesn't currently propagate sandbox config
                // (could be added via LoopConfig in future if needed)
                sandbox_config: None,
                // Snapshot configuration - disabled by default in loop_driver
                // Could be extended via LoopConfig in future if needed
                snapshot_provider: ah_fs_snapshots_traits::SnapshotProviderKind::Disable,
                snapshot_min_interval_ms: 500,
                // OpenTelemetry: the campaign this driver minted, the milestone
                // it is working on, and the session's role.
                telemetry: ah_otel::LaunchSessionAttributes {
                    campaign_id: Some(self.campaign_id.clone()),
                    milestone_id: Some(status_file.current_milestone.clone())
                        .filter(|milestone| !milestone.trim().is_empty()),
                    role: Some("implementer".to_string()),
                    ..Default::default()
                },
            };

            let mut session_runner = SessionRunner::new(session_config, evidence.clone());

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

            // Flush implementation evidence to disk so coordinator can read it
            evidence
                .flush_implementation_evidence()
                .context("Failed to flush implementation evidence")?;

            // STEP 2: Run coordinator agent
            info!("STEP 2: Launching coordinator agent");

            let coordinator_result = self
                .run_coordinator_step(&session_result, &mut evidence)
                .await
                .context("Coordinator agent failed")?;

            // Check coordinator decision
            match coordinator_result {
                CoordinatorOutput::DeliverExpertHelp {
                    branch_point_id,
                    expert_feedback,
                } => {
                    info!(
                        branch_point = %branch_point_id,
                        "Coordinator detected abandonment - needs expert help"
                    );

                    // Finalize evidence before returning
                    session_runner
                        .finalize(&session_result)
                        .context("Failed to finalize evidence")?;

                    return Ok(LoopResult::NeedsExpertHelp {
                        branch_point: branch_point_id,
                        feedback: expert_feedback,
                    });
                }
                CoordinatorOutput::RequestReviews {
                    reviewers,
                    reasoning,
                } => {
                    info!(
                        reviewers = ?reviewers,
                        reasoning = %reasoning,
                        "STEP 3: Launching review agents"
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

                    // Get available reviewers
                    let available_reviewers = coordinator::get_default_reviewers();

                    // Attempt to create extension client for parallel execution
                    // For M6, we don't have a way to get the extension client from the session yet
                    // so we'll default to sequential execution
                    // In a full implementation, we would:
                    // 1. Create AcpExtensionClient from session
                    // 2. Detect capabilities during session initialization
                    // 3. Pass to parallel runner
                    // For now, extension_client is None, which means parallel_reviews will
                    // automatically fall back to sequential execution
                    let extension_client: Option<&crate::acp_extensions::AcpExtensionClient> = None;

                    // Create parallel review configuration
                    // The parallel runner will check if extension_client supports parallel
                    // and fall back to sequential if not
                    let parallel_config = crate::parallel_reviews::ParallelReviewConfig {
                        workspace_dir: self.config.workspace_dir.clone(),
                        agent_command: self.config.coordinator_agent_command.clone(),
                        timeout: std::time::Duration::from_secs(
                            self.config.coordinator_timeout_secs,
                        ),
                        max_parallel: 4,
                    };

                    // Run reviews (parallel if extension_client available, sequential otherwise)
                    let parallel_results = crate::parallel_reviews::run_reviews_parallel(
                        &reviewers,
                        &available_reviewers,
                        &self.config.workspace_dir,
                        &diff_summary,
                        &parallel_config,
                        &mut evidence,
                        extension_client,
                        &self.config.ah_lib,
                    )
                    .await
                    .context("Review execution failed")?;

                    // Convert to standard review results format for supervisor
                    let review_results = review_runner::ReviewResults {
                        reviewer_outputs: parallel_results
                            .reviewer_outputs
                            .iter()
                            .map(|ro| ro.output.clone())
                            .collect(),
                        all_passed: parallel_results
                            .reviewer_outputs
                            .iter()
                            .all(|ro| ro.output.verdict == review_runner::ReviewVerdict::Pass),
                    };

                    info!(
                        all_passed = review_results.all_passed,
                        reviewer_count = review_results.reviewer_outputs.len(),
                        "Review agents completed"
                    );

                    // STEP 4: Run supervisor agent (M4)
                    info!("STEP 4: Launching supervisor agent");

                    let supervisor_config = crate::supervisor::SupervisorConfig {
                        agent_command: self.config.coordinator_agent_command.clone(),
                        timeout: std::time::Duration::from_secs(
                            self.config.coordinator_timeout_secs,
                        ),
                        ah_lib: self.config.ah_lib.clone(),
                    };

                    let supervisor_output = crate::supervisor::run_supervisor(
                        &self.config.workspace_dir,
                        status_file_path,
                        &review_results,
                        &supervisor_config,
                        &mut evidence,
                        self.iteration,
                    )
                    .await
                    .context("Supervisor agent failed")?;

                    info!(
                        decision = ?supervisor_output.decision,
                        reasoning = %supervisor_output.reasoning,
                        "Supervisor decision received"
                    );

                    // STEP 5: Execute supervisor decision
                    match supervisor_output.decision {
                        crate::supervisor::SupervisorDecision::Complete => {
                            info!("Supervisor decided milestone is COMPLETE");

                            // Finalize evidence before returning
                            session_runner
                                .finalize(&session_result)
                                .context("Failed to finalize evidence")?;

                            return Ok(LoopResult::Complete { supervisor_output });
                        }
                        crate::supervisor::SupervisorDecision::Continue { feedback } => {
                            info!(
                                feedback = %feedback,
                                "Supervisor decided to CONTINUE - looping back to implementation"
                            );

                            // Loop back to Step 1 (implementation agent)
                            // The loop will continue with the next iteration
                        }
                        crate::supervisor::SupervisorDecision::NewReviewRound { reviewers } => {
                            info!(
                                reviewers = ?reviewers,
                                "Supervisor decided NEW_REVIEW_ROUND - looping back to reviews"
                            );

                            // For now, we'll return this as a result
                            // In a more sophisticated implementation, we could loop back to Step 3
                            // Finalize evidence before returning
                            session_runner
                                .finalize(&session_result)
                                .context("Failed to finalize evidence")?;

                            return Ok(LoopResult::ContinueReviews {
                                reviewers,
                                iteration: self.iteration,
                            });
                        }
                        crate::supervisor::SupervisorDecision::FlagHuman { reason } => {
                            info!(
                                reason = %reason,
                                "Supervisor flagged for human intervention"
                            );

                            // Finalize evidence before returning
                            session_runner
                                .finalize(&session_result)
                                .context("Failed to finalize evidence")?;

                            return Ok(LoopResult::FlaggedForHuman {
                                reason,
                                iteration: self.iteration,
                            });
                        }
                    }
                }
            }
        }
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
            available_reviewers: coordinator::get_reviewers_from_ahlib(&self.config.ah_lib),
            ah_lib: self.config.ah_lib.clone(),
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

    /// Check if an extension client has Harbor extension support.
    ///
    /// This is a convenience method for checking if the ACP server supports
    /// Harbor-specific extensions like snapshots, branching, and multi-agent sessions.
    ///
    /// # Arguments
    ///
    /// * `client` - The ACP extension client to check
    ///
    /// # Returns
    ///
    /// `true` if Harbor extensions are supported, `false` otherwise.
    #[allow(dead_code)] // Reserved for future M6 implementation
    pub fn has_extension_support(client: &AcpExtensionClient) -> bool {
        client.has_harbor_extensions()
    }

    /// Get Harbor capabilities from an extension client.
    ///
    /// # Arguments
    ///
    /// * `client` - The ACP extension client
    ///
    /// # Returns
    ///
    /// The Harbor capabilities if available, None otherwise.
    #[allow(dead_code)] // Reserved for future M6 implementation
    pub fn get_capabilities(client: &AcpExtensionClient) -> Option<&HarborCapabilities> {
        client.capabilities()
    }

    /// Create a snapshot before launching parallel reviewers.
    ///
    /// This method will be used in M6 to create filesystem snapshots before
    /// launching parallel review agents. Each reviewer can then branch from
    /// this snapshot to work in isolation.
    ///
    /// # Arguments
    ///
    /// * `client` - The ACP extension client
    /// * `label` - Human-readable label for the snapshot
    ///
    /// # Returns
    ///
    /// The snapshot ID on success, or an error if snapshots are not supported.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let snapshot_id = driver.create_snapshot_for_reviews(&client, "before-reviews").await?;
    /// // Later: branch from snapshot for each reviewer
    /// ```
    #[allow(dead_code)] // Reserved for future M6 implementation
    pub async fn create_snapshot_for_reviews(
        &self,
        client: &AcpExtensionClient,
        label: &str,
    ) -> Result<String> {
        if !client.has_snapshot_support() {
            anyhow::bail!(
                "Cannot create snapshot: Harbor snapshot extensions not available on ACP server"
            );
        }

        let snapshot = client
            .snapshot_create(label)
            .await
            .context("Failed to create snapshot for reviews")?;

        info!(
            snapshot_id = %snapshot.id,
            label = %label,
            provider = %snapshot.provider,
            "Created snapshot for parallel reviews"
        );

        Ok(snapshot.id)
    }

    /// Create a branch from a snapshot for isolated review work.
    ///
    /// This method will be used in M6 to create isolated workspaces for
    /// parallel review agents. Each reviewer gets their own branch from
    /// the snapshot.
    ///
    /// # Arguments
    ///
    /// * `client` - The ACP extension client
    /// * `snapshot_id` - ID of the snapshot to branch from
    /// * `reviewer_name` - Name of the reviewer (used for branch naming)
    /// * `prompt` - Initial prompt for the review session
    ///
    /// # Returns
    ///
    /// A tuple of (branch ID, list of session IDs) on success.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let (branch_id, sessions) = driver.create_review_branch(
    ///     &client,
    ///     "snap-123",
    ///     "security-reviewer",
    ///     "Review for security vulnerabilities",
    /// ).await?;
    /// ```
    #[allow(dead_code)] // Reserved for future M6 implementation
    pub async fn create_review_branch(
        &self,
        client: &AcpExtensionClient,
        snapshot_id: &str,
        reviewer_name: &str,
        prompt: &str,
    ) -> Result<(String, Vec<String>)> {
        if !client.has_snapshot_support() {
            anyhow::bail!(
                "Cannot create branch: Harbor snapshot extensions not available on ACP server"
            );
        }

        let branch_name = format!("review-{}", reviewer_name);

        let (branch, session_ids) = client
            .branch_create(snapshot_id, &branch_name, prompt)
            .await
            .context("Failed to create review branch")?;

        info!(
            branch_id = %branch.branch_id,
            snapshot_id = %snapshot_id,
            reviewer = %reviewer_name,
            sessions = session_ids.len(),
            "Created review branch with isolated workspace"
        );

        Ok((branch.branch_id, session_ids))
    }
}

#[cfg(test)]
mod prevented_halts_tests {
    use super::*;
    use ah_rest_api_contract::SessionEvent;

    // Verifies the loop-driver outer-restart site records a `dispatcher_restart`
    // objective event with a minted `campaign_id` and the restart counter used as
    // `restart_seq` (Session-Analytics M1; specs/Prevented-Halts-Metric.md).
    #[test]
    fn record_dispatcher_restart_mints_campaign_and_increments_seq() {
        let mut driver = LoopDriver::new(LoopConfig::default());
        let campaign = driver.campaign_id().to_string();
        assert!(campaign.starts_with("campaign-"));

        let first = driver.record_dispatcher_restart(1_000);
        let second = driver.record_dispatcher_restart(2_000);

        match (first, second) {
            (SessionEvent::DispatcherRestarted(a), SessionEvent::DispatcherRestarted(b)) => {
                assert_eq!(String::from_utf8_lossy(&a.campaign_id), campaign);
                assert_eq!(String::from_utf8_lossy(&b.campaign_id), campaign);
                assert_eq!(a.restart_seq, 1);
                assert_eq!(b.restart_seq, 2);
                assert_eq!(a.timestamp, 1_000);
                assert_eq!(b.timestamp, 2_000);
            }
            _ => panic!("expected DispatcherRestarted events"),
        }
    }
}
