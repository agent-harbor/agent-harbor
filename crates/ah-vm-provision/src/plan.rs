// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provisioning plan execution.
//!
//! This module provides the `ProvisionPlan` struct, which orchestrates the
//! execution of multiple provisioning steps in order. It handles:
//!
//! - Step ordering and dependency management
//! - Progress event emission
//! - OS context propagation between steps
//! - Verify mode for checking without executing
//!
//! # Execution Model
//!
//! Steps are executed sequentially in the order they were added. Each step:
//!
//! 1. Checks its precondition via `is_satisfied()`
//! 2. If satisfied, reports `Skipped` status
//! 3. If not satisfied, executes and verifies its effect
//!
//! The plan continues executing subsequent steps even if earlier steps
//! are skipped (idempotent behavior).

use crate::config::{
    EnrollmentConfig, FollowerConfig, FollowerInstallModeConfig, ZfsSetupConfig,
};
use crate::error::{ProvisionError, Result};
use crate::step::{ProvisionStep, StepResult, StepStatus};
use crate::steps::{
    BuildPrerequisitesStep, DetectedOs, FleetEnrollStep, FollowerInstallMode, FollowerInstallStep,
    NixInstallStep, OsDetectionStep, SshKeySetupStep, WorkspaceSetupStep, ZfsSetupStep,
};
use ah_remote_exec::RemoteExecutor;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

/// A provisioning plan containing ordered steps.
///
/// The plan is responsible for executing steps in the correct order and
/// propagating context (like detected OS) between steps.
pub struct ProvisionPlan {
    /// Ordered list of steps to execute.
    steps: Vec<Arc<dyn ProvisionStep>>,
    /// OS detection step (stored separately for context propagation).
    os_detection: Option<Arc<OsDetectionStep>>,
    /// Nix install step (for tracking Nix availability).
    nix_install: Option<Arc<NixInstallStep>>,
    /// Build prerequisites step (needs OS and Nix info).
    build_prereqs: Option<Arc<BuildPrerequisitesStep>>,
    /// SSH key setup step (needs OS info).
    ssh_key_setup: Option<Arc<SshKeySetupStep>>,
    /// Workspace setup step (needs OS info).
    workspace_setup: Option<Arc<WorkspaceSetupStep>>,
    /// Optional ZFS / Btrfs workspace pool guard step (step 5b).
    zfs_setup: Option<Arc<ZfsSetupStep>>,
    /// Follower install step (needs OS and Nix info).
    follower_install: Option<Arc<FollowerInstallStep>>,
    /// Fleet enrollment step (needs OS info).
    fleet_enroll: Option<Arc<FleetEnrollStep>>,
}

impl ProvisionPlan {
    /// Create a new empty provisioning plan.
    pub fn new() -> Self {
        Self {
            steps: Vec::new(),
            os_detection: None,
            nix_install: None,
            build_prereqs: None,
            ssh_key_setup: None,
            workspace_setup: None,
            zfs_setup: None,
            follower_install: None,
            fleet_enroll: None,
        }
    }

    /// Create a standard provisioning plan with all default steps.
    ///
    /// This creates a plan with:
    /// 1. OS detection
    /// 2. Nix installation
    /// 3. Build prerequisites (git, curl, rsync)
    /// 4. SSH key setup (using the provided public key)
    /// 5. Workspace directory setup
    ///
    /// Note: This does not include follower install and fleet enrollment steps.
    /// Use [`Self::full`] for a plan that includes those steps.
    pub fn standard(ssh_public_key: impl Into<String>) -> Self {
        Self::standard_with_options(ssh_public_key, None)
    }

    /// Create a standard plan with optional extras (e.g. the ZFS setup step).
    ///
    /// When `zfs_setup` is `Some`, a `ZfsSetupStep` (step 5b) is inserted
    /// between workspace setup and where the follower install step would
    /// be in [`Self::full`]. This is wired up from the CLI via the
    /// `--setup-zfs` flag and from a config file via
    /// `options.setup_zfs = true` (plus `provisioning.zfs.*`).
    pub fn standard_with_options(
        ssh_public_key: impl Into<String>,
        zfs_setup: Option<ZfsSetupConfig>,
    ) -> Self {
        let mut plan = Self::new();

        // OS detection step.
        let os_detect = Arc::new(OsDetectionStep::new());
        plan.os_detection = Some(Arc::clone(&os_detect));
        plan.steps.push(os_detect);

        // Nix install step.
        let nix_install = Arc::new(NixInstallStep::new());
        plan.nix_install = Some(Arc::clone(&nix_install));
        plan.steps.push(nix_install);

        // Build prerequisites step.
        let build_prereqs = Arc::new(BuildPrerequisitesStep::new());
        plan.build_prereqs = Some(Arc::clone(&build_prereqs));
        plan.steps.push(build_prereqs);

        // SSH key setup step.
        let ssh_key = Arc::new(SshKeySetupStep::new(ssh_public_key));
        plan.ssh_key_setup = Some(Arc::clone(&ssh_key));
        plan.steps.push(ssh_key);

        // Workspace setup step.
        let workspace = Arc::new(WorkspaceSetupStep::new());
        plan.workspace_setup = Some(Arc::clone(&workspace));
        plan.steps.push(workspace);

        // Optional step 5b: ZFS / Btrfs workspace pool guard.
        if let Some(cfg) = zfs_setup {
            let zfs = Arc::new(ZfsSetupStep::new(cfg));
            plan.zfs_setup = Some(Arc::clone(&zfs));
            plan.steps.push(zfs);
        }

        plan
    }

    /// Create a full provisioning plan including follower install and fleet enrollment.
    ///
    /// This creates a plan with:
    /// 1. OS detection
    /// 2. Nix installation
    /// 3. Build prerequisites (git, curl, rsync)
    /// 4. SSH key setup (using the provided public key)
    /// 5. Workspace directory setup
    /// 6. Follower daemon installation
    /// 7. Fleet enrollment
    pub fn full(
        ssh_public_key: impl Into<String>,
        follower_config: &FollowerConfig,
        enrollment_config: &EnrollmentConfig,
        target_hostname: &str,
    ) -> Self {
        Self::full_with_options(
            ssh_public_key,
            follower_config,
            enrollment_config,
            target_hostname,
            None,
        )
    }

    /// Full plan variant that also accepts an optional `ZfsSetupConfig`.
    ///
    /// When supplied, the ZFS guard step (5b) is inserted between
    /// workspace setup and follower install.
    pub fn full_with_options(
        ssh_public_key: impl Into<String>,
        follower_config: &FollowerConfig,
        enrollment_config: &EnrollmentConfig,
        target_hostname: &str,
        zfs_setup: Option<ZfsSetupConfig>,
    ) -> Self {
        let mut plan = Self::standard_with_options(ssh_public_key, zfs_setup);

        // Follower install step.
        let follower_mode = match follower_config.mode {
            FollowerInstallModeConfig::Nix => FollowerInstallMode::Nix {
                flake_ref: follower_config.flake_ref.clone(),
            },
            FollowerInstallModeConfig::BinaryCopy => FollowerInstallMode::BinaryCopy {
                local_path: follower_config.local_binary_path.clone().unwrap_or_default(),
                remote_path: follower_config
                    .remote_binary_path
                    .clone()
                    .unwrap_or_else(|| "/usr/local/bin/ah-followerd".to_string()),
            },
        };
        let mut follower_step = FollowerInstallStep::with_mode(follower_mode);
        if let Some(ref version) = follower_config.expected_version {
            follower_step = follower_step.with_expected_version(version);
        }
        let follower = Arc::new(follower_step);
        plan.follower_install = Some(Arc::clone(&follower));
        plan.steps.push(follower);

        // Fleet enrollment step.
        let host_name = enrollment_config.expand_host_name(target_hostname);
        let enroll = Arc::new(
            FleetEnrollStep::new(
                &enrollment_config.fleet_name,
                host_name,
                enrollment_config.tags.clone(),
            )
            .with_enrollment_dir(&enrollment_config.enrollment_records_dir),
        );
        plan.fleet_enroll = Some(Arc::clone(&enroll));
        plan.steps.push(enroll);

        plan
    }

    /// Add a step to the plan.
    ///
    /// Steps are executed in the order they are added.
    pub fn add_step(&mut self, step: Arc<dyn ProvisionStep>) {
        self.steps.push(step);
    }

    /// Get the number of steps in the plan.
    pub fn step_count(&self) -> usize {
        self.steps.len()
    }

    /// Get step names in order.
    pub fn step_names(&self) -> Vec<&str> {
        self.steps.iter().map(|s| s.name()).collect()
    }

    /// Get the detected OS after plan execution.
    ///
    /// Returns `None` if the plan hasn't been executed or OS detection failed.
    pub async fn detected_os(&self) -> Option<DetectedOs> {
        if let Some(ref os_detect) = self.os_detection {
            os_detect.detected_os().await
        } else {
            None
        }
    }

    /// Propagate detected OS to subsequent steps.
    async fn propagate_os_context(&self, detected: &DetectedOs) {
        let os = detected.os;

        // Propagate to Nix install step.
        if let Some(ref nix) = self.nix_install {
            nix.set_os(os).await;
        }

        // Propagate to build prerequisites step.
        if let Some(ref prereqs) = self.build_prereqs {
            prereqs.set_os(os).await;
        }

        // Propagate to SSH key setup step.
        if let Some(ref ssh) = self.ssh_key_setup {
            ssh.set_os(os).await;
        }

        // Propagate to workspace setup step.
        if let Some(ref workspace) = self.workspace_setup {
            workspace.set_os(os).await;
        }

        // Propagate to ZFS setup step (skipped silently on non-Linux).
        if let Some(ref zfs) = self.zfs_setup {
            zfs.set_os(os).await;
        }

        // Propagate to follower install step.
        if let Some(ref follower) = self.follower_install {
            follower.set_os(os).await;
        }

        // Propagate to fleet enrollment step.
        if let Some(ref enroll) = self.fleet_enroll {
            enroll.set_os(os).await;
        }
    }

    /// Update Nix availability after Nix install step.
    async fn update_nix_availability(&self, nix_result: &StepResult) {
        let nix_available = matches!(
            nix_result.status,
            StepStatus::Completed | StepStatus::Skipped
        );

        if let Some(ref prereqs) = self.build_prereqs {
            prereqs.set_nix_available(nix_available).await;
        }

        // Propagate to follower install step.
        if let Some(ref follower) = self.follower_install {
            follower.set_nix_available(nix_available).await;
        }
    }

    /// Set the remote host address on the fleet enrollment step.
    pub async fn set_remote_host(&self, host: &str) {
        if let Some(ref enroll) = self.fleet_enroll {
            enroll.set_remote_host(host).await;
        }
    }

    /// Get the enrollment record after successful enrollment.
    pub async fn enrollment_record(&self) -> Option<crate::steps::EnrollmentRecord> {
        if let Some(ref enroll) = self.fleet_enroll {
            enroll.enrollment_record().await
        } else {
            None
        }
    }

    /// Execute all steps in order.
    ///
    /// Returns a vector of results for each step. Execution continues even
    /// if individual steps fail, unless a critical step (like OS detection)
    /// fails.
    pub async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<Vec<StepResult>> {
        if self.steps.is_empty() {
            return Err(ProvisionError::EmptyPlan);
        }

        let total_start = Instant::now();
        let mut results = Vec::with_capacity(self.steps.len());

        // Emit plan start event.
        let event = PlanProgressEvent::starting(self.steps.len());
        event.emit();

        for (index, step) in self.steps.iter().enumerate() {
            let step_name = step.name();
            tracing::info!(
                "Executing step {}/{}: {}",
                index + 1,
                self.steps.len(),
                step_name
            );

            // Execute the step.
            let result = step.execute(executor).await?;

            // Handle special steps for context propagation.
            if step_name == "OsDetection" {
                if result.status == StepStatus::Completed {
                    if let Some(detected) = self.detected_os().await {
                        self.propagate_os_context(&detected).await;
                    }
                } else if result.status == StepStatus::Failed {
                    // OS detection failure is critical - we can't continue.
                    results.push(result);
                    let event = PlanProgressEvent::completed(
                        self.steps.len(),
                        results.len(),
                        total_start.elapsed(),
                        false,
                    );
                    event.emit();
                    return Ok(results);
                }
            }

            // Update Nix availability after Nix install.
            if step_name == "NixInstall" {
                self.update_nix_availability(&result).await;
            }

            let is_failure = result.is_failure();
            results.push(result);

            // Continue to next step unless this was a critical failure.
            if is_failure && step_name == "OsDetection" {
                break;
            }
        }

        let all_success = results.iter().all(|r| !r.is_failure());
        let event = PlanProgressEvent::completed(
            self.steps.len(),
            results.len(),
            total_start.elapsed(),
            all_success,
        );
        event.emit();

        Ok(results)
    }

    /// Verify all steps without executing (dry run).
    ///
    /// Checks the precondition of each step and reports whether it would
    /// be executed or skipped. No actual changes are made.
    pub async fn verify(&self, executor: &dyn RemoteExecutor) -> Result<Vec<StepResult>> {
        if self.steps.is_empty() {
            return Err(ProvisionError::EmptyPlan);
        }

        let total_start = Instant::now();
        let mut results = Vec::with_capacity(self.steps.len());

        // Emit verify start event.
        let event = PlanProgressEvent::verifying(self.steps.len());
        event.emit();

        // For verify mode, we need to run OS detection first to get context.
        if let Some(ref os_detect) = self.os_detection {
            let os_result = os_detect.execute(executor).await?;
            if os_result.status == StepStatus::Completed {
                if let Some(detected) = self.detected_os().await {
                    self.propagate_os_context(&detected).await;
                }
            }
            results.push(os_result);
        }

        // Check remaining steps.
        for step in self.steps.iter().skip(if self.os_detection.is_some() { 1 } else { 0 }) {
            let step_name = step.name();
            let start = Instant::now();

            // Check if step is satisfied.
            match step.is_satisfied(executor).await {
                Ok(true) => {
                    results.push(StepResult::skipped(
                        step_name,
                        "Precondition already satisfied",
                        start.elapsed(),
                    ));
                }
                Ok(false) => {
                    results.push(StepResult::new(
                        step_name,
                        StepStatus::Completed, // Would be executed.
                        "Would be executed (precondition not satisfied)",
                        start.elapsed(),
                    ));
                }
                Err(e) => {
                    results.push(StepResult::failed(
                        step_name,
                        format!("Precondition check failed: {}", e),
                        start.elapsed(),
                    ));
                }
            }
        }

        let event = PlanProgressEvent::verify_completed(
            self.steps.len(),
            results.len(),
            total_start.elapsed(),
        );
        event.emit();

        Ok(results)
    }
}

impl Default for ProvisionPlan {
    fn default() -> Self {
        Self::new()
    }
}

/// JSON event emitted for plan-level progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanProgressEvent {
    /// Type of event.
    #[serde(rename = "type")]
    pub event_type: String,
    /// Phase of the plan.
    pub phase: PlanPhase,
    /// Total number of steps in the plan.
    pub total_steps: usize,
    /// Number of steps completed.
    pub completed_steps: usize,
    /// Duration in milliseconds (for completed events).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Whether all steps succeeded (for completed events).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
    /// Timestamp in milliseconds.
    pub timestamp_ms: u64,
}

/// Phase of the provisioning plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPhase {
    /// Plan is starting execution.
    Starting,
    /// Plan is running in verify mode.
    Verifying,
    /// Plan execution completed.
    Completed,
    /// Plan verification completed.
    VerifyCompleted,
}

impl PlanProgressEvent {
    /// Create a starting event.
    pub fn starting(total_steps: usize) -> Self {
        Self {
            event_type: "provision_plan".to_string(),
            phase: PlanPhase::Starting,
            total_steps,
            completed_steps: 0,
            duration_ms: None,
            success: None,
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }

    /// Create a verifying event.
    pub fn verifying(total_steps: usize) -> Self {
        Self {
            event_type: "provision_plan".to_string(),
            phase: PlanPhase::Verifying,
            total_steps,
            completed_steps: 0,
            duration_ms: None,
            success: None,
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }

    /// Create a completed event.
    pub fn completed(
        total_steps: usize,
        completed_steps: usize,
        duration: std::time::Duration,
        success: bool,
    ) -> Self {
        Self {
            event_type: "provision_plan".to_string(),
            phase: PlanPhase::Completed,
            total_steps,
            completed_steps,
            duration_ms: Some(duration.as_millis() as u64),
            success: Some(success),
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }

    /// Create a verify completed event.
    pub fn verify_completed(
        total_steps: usize,
        completed_steps: usize,
        duration: std::time::Duration,
    ) -> Self {
        Self {
            event_type: "provision_plan".to_string(),
            phase: PlanPhase::VerifyCompleted,
            total_steps,
            completed_steps,
            duration_ms: Some(duration.as_millis() as u64),
            success: None,
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }

    /// Emit this event as a JSON tracing event.
    pub fn emit(&self) {
        if let Ok(json) = serde_json::to_string(self) {
            tracing::info!(target: "provision_progress", event = %json, "plan progress");
        }
    }
}

/// Summary of a provisioning plan execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanSummary {
    /// Total number of steps.
    pub total_steps: usize,
    /// Number of completed steps.
    pub completed: usize,
    /// Number of skipped steps.
    pub skipped: usize,
    /// Number of failed steps.
    pub failed: usize,
    /// Number of unsupported steps.
    pub unsupported: usize,
    /// Overall success (no failures).
    pub success: bool,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// Individual step results.
    pub steps: Vec<StepResult>,
}

impl PlanSummary {
    /// Create a summary from step results.
    pub fn from_results(results: Vec<StepResult>, duration: std::time::Duration) -> Self {
        let total_steps = results.len();
        let completed = results.iter().filter(|r| r.status == StepStatus::Completed).count();
        let skipped = results.iter().filter(|r| r.status == StepStatus::Skipped).count();
        let failed = results.iter().filter(|r| r.status == StepStatus::Failed).count();
        let unsupported = results.iter().filter(|r| r.status == StepStatus::Unsupported).count();

        Self {
            total_steps,
            completed,
            skipped,
            failed,
            unsupported,
            success: failed == 0,
            duration_ms: duration.as_millis() as u64,
            steps: results,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};

    #[test]
    fn test_empty_plan() {
        let plan = ProvisionPlan::new();
        assert_eq!(plan.step_count(), 0);
        assert!(plan.step_names().is_empty());
    }

    #[test]
    fn test_standard_plan_steps() {
        let plan = ProvisionPlan::standard("ssh-ed25519 AAAA... test@example.com");
        assert_eq!(plan.step_count(), 5);

        let names = plan.step_names();
        assert_eq!(names[0], "OsDetection");
        assert_eq!(names[1], "NixInstall");
        assert_eq!(names[2], "BuildPrerequisites");
        assert_eq!(names[3], "SshKeySetup");
        assert_eq!(names[4], "WorkspaceSetup");
    }

    #[tokio::test]
    async fn test_execute_empty_plan_error() {
        let plan = ProvisionPlan::new();
        let mock = MockRemoteExecutor::new("test-host", "testuser");

        let result = plan.execute(&mock).await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ProvisionError::EmptyPlan));
    }

    #[tokio::test]
    async fn test_execute_os_detection_only() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
        mock.script_response("uname -r", ScriptedResponse::success("5.15.0\n"));

        let mut plan = ProvisionPlan::new();
        let os_detect = Arc::new(OsDetectionStep::new());
        plan.os_detection = Some(Arc::clone(&os_detect));
        plan.add_step(os_detect);

        let results = plan.execute(&mock).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, StepStatus::Completed);
        assert!(results[0].message.contains("Linux"));
    }

    #[tokio::test]
    async fn test_verify_empty_plan_error() {
        let plan = ProvisionPlan::new();
        let mock = MockRemoteExecutor::new("test-host", "testuser");

        let result = plan.verify(&mock).await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ProvisionError::EmptyPlan));
    }

    #[test]
    fn test_plan_summary_from_results() {
        let results = vec![
            StepResult::completed("Step1", "Done", std::time::Duration::from_secs(1)),
            StepResult::skipped(
                "Step2",
                "Already done",
                std::time::Duration::from_millis(50),
            ),
            StepResult::failed("Step3", "Error", std::time::Duration::from_secs(2)),
            StepResult::unsupported(
                "Step4",
                "Not supported",
                std::time::Duration::from_millis(10),
            ),
        ];

        let summary = PlanSummary::from_results(results, std::time::Duration::from_secs(5));

        assert_eq!(summary.total_steps, 4);
        assert_eq!(summary.completed, 1);
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.unsupported, 1);
        assert!(!summary.success);
        assert_eq!(summary.duration_ms, 5000);
    }

    #[test]
    fn test_plan_progress_event_serialization() {
        let event = PlanProgressEvent::starting(5);
        let json = serde_json::to_string(&event).unwrap();

        assert!(json.contains("\"type\":\"provision_plan\""));
        assert!(json.contains("\"phase\":\"starting\""));
        assert!(json.contains("\"total_steps\":5"));
    }

    #[test]
    fn test_standard_with_zfs_inserts_step_5b() {
        let plan = ProvisionPlan::standard_with_options(
            "ssh-ed25519 AAAA... test@example.com",
            Some(ZfsSetupConfig::default()),
        );
        assert_eq!(plan.step_count(), 6);
        let names = plan.step_names();
        assert_eq!(names[5], "ZfsSetup");
    }

    #[test]
    fn test_standard_without_zfs_keeps_5_steps() {
        let plan = ProvisionPlan::standard_with_options(
            "ssh-ed25519 AAAA... test@example.com",
            None,
        );
        assert_eq!(plan.step_count(), 5);
        assert!(!plan.step_names().contains(&"ZfsSetup"));
    }

    #[test]
    fn test_full_with_zfs_orders_steps_correctly() {
        let plan = ProvisionPlan::full_with_options(
            "ssh-ed25519 AAAA... test@example.com",
            &FollowerConfig::default(),
            &EnrollmentConfig {
                fleet_name: "test-fleet".to_string(),
                ..Default::default()
            },
            "host.example.com",
            Some(ZfsSetupConfig::default()),
        );
        let names = plan.step_names();
        // Verify ordering: workspace setup (5) then ZFS (5b) then
        // follower install (6) then fleet enroll (7).
        let pos = |n: &str| names.iter().position(|x| *x == n).expect(n);
        assert!(pos("WorkspaceSetup") < pos("ZfsSetup"));
        assert!(pos("ZfsSetup") < pos("FollowerInstall"));
        assert!(pos("FollowerInstall") < pos("FleetEnroll"));
    }
}
