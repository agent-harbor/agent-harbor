// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Result types for orchestration operations.
//!
//! This module provides types for capturing the results of orchestration stages
//! and the overall orchestration outcome, including per-VM status, timing, and
//! log paths.
//!
//! # JSON Event Output
//!
//! The result types are designed to be serialized as JSON events for harness
//! consumption. Each stage result can be emitted as a structured event.

use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::stage::OrchestrationStage;

/// Status of a VM operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VmStatus {
    /// Operation succeeded.
    Success,
    /// Operation failed.
    Failed,
    /// Operation was skipped.
    Skipped,
    /// Operation is in progress.
    InProgress,
    /// Operation has not started.
    Pending,
}

impl VmStatus {
    /// Check if this status represents a successful outcome.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success | Self::Skipped)
    }

    /// Check if this status represents a failure.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failed)
    }
}

/// Result of a single stage for a single VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct StageResult {
    /// Name of the VM.
    pub vm_name: String,

    /// Stage that was executed.
    pub stage: OrchestrationStage,

    /// Status of the operation.
    pub status: VmStatus,

    /// Human-readable message describing the result.
    pub message: String,

    /// Duration of the operation.
    #[serde(with = "duration_serde")]
    pub duration: Duration,

    /// Timestamp when the stage started.
    pub started_at: DateTime<Utc>,

    /// Timestamp when the stage completed.
    pub completed_at: DateTime<Utc>,

    /// Path to log file, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_path: Option<PathBuf>,

    /// Exit code from the executed command, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,

    /// Error message if the operation failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl StageResult {
    /// Create a new successful stage result.
    pub fn success(
        vm_name: impl Into<String>,
        stage: OrchestrationStage,
        message: impl Into<String>,
        duration: Duration,
        started_at: DateTime<Utc>,
    ) -> Self {
        Self {
            vm_name: vm_name.into(),
            stage,
            status: VmStatus::Success,
            message: message.into(),
            duration,
            started_at,
            completed_at: Utc::now(),
            log_path: None,
            exit_code: Some(0),
            error: None,
        }
    }

    /// Create a new failed stage result.
    pub fn failed(
        vm_name: impl Into<String>,
        stage: OrchestrationStage,
        message: impl Into<String>,
        error: impl Into<String>,
        duration: Duration,
        started_at: DateTime<Utc>,
    ) -> Self {
        Self {
            vm_name: vm_name.into(),
            stage,
            status: VmStatus::Failed,
            message: message.into(),
            duration,
            started_at,
            completed_at: Utc::now(),
            log_path: None,
            exit_code: None,
            error: Some(error.into()),
        }
    }

    /// Create a skipped stage result.
    pub fn skipped(
        vm_name: impl Into<String>,
        stage: OrchestrationStage,
        message: impl Into<String>,
    ) -> Self {
        Self {
            vm_name: vm_name.into(),
            stage,
            status: VmStatus::Skipped,
            message: message.into(),
            duration: Duration::ZERO,
            started_at: Utc::now(),
            completed_at: Utc::now(),
            log_path: None,
            exit_code: None,
            error: None,
        }
    }

    /// Set the log path.
    pub fn with_log_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.log_path = Some(path.into());
        self
    }

    /// Set the exit code.
    pub fn with_exit_code(mut self, code: i32) -> Self {
        self.exit_code = Some(code);
        self
    }

    /// Emit this result as a JSON event via tracing.
    pub fn emit(&self) {
        if let Ok(json) = serde_json::to_string(self) {
            tracing::info!(
                target: "orchestration_event",
                event = %json,
                "stage result"
            );
        }
    }
}

/// Result for a single VM across all stages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct VmResult {
    /// Name of the VM.
    pub vm_name: String,

    /// Operating system of the VM.
    pub os: OperatingSystem,

    /// Overall status of the VM.
    pub status: VmStatus,

    /// Results for each stage executed on this VM.
    pub stages: Vec<StageResult>,

    /// Total duration across all stages.
    #[serde(with = "duration_serde")]
    pub total_duration: Duration,

    /// Path to build log, if a build was executed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_log_path: Option<PathBuf>,
}

impl VmResult {
    /// Create a new VM result.
    pub fn new(vm_name: impl Into<String>, os: OperatingSystem) -> Self {
        Self {
            vm_name: vm_name.into(),
            os,
            status: VmStatus::Pending,
            stages: Vec::new(),
            total_duration: Duration::ZERO,
            build_log_path: None,
        }
    }

    /// Add a stage result.
    pub fn add_stage(&mut self, result: StageResult) {
        // Update overall status based on stage result
        if result.status.is_failure() {
            self.status = VmStatus::Failed;
        } else if self.status != VmStatus::Failed && result.status == VmStatus::Success {
            self.status = VmStatus::Success;
        }

        // Accumulate duration
        self.total_duration += result.duration;

        // Track build log path
        if result.stage == OrchestrationStage::Build {
            self.build_log_path = result.log_path.clone();
        }

        self.stages.push(result);
    }

    /// Check if all stages succeeded.
    pub fn is_success(&self) -> bool {
        !self.stages.is_empty() && self.stages.iter().all(|s| s.status.is_success())
    }

    /// Check if any stage failed.
    pub fn is_failure(&self) -> bool {
        self.stages.iter().any(|s| s.status.is_failure())
    }

    /// Get the last error message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.stages
            .iter()
            .filter(|s| s.status.is_failure())
            .last()
            .and_then(|s| s.error.as_deref())
    }
}

/// Overall orchestration result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct OrchestrationResult {
    /// Fleet name.
    pub fleet_name: String,

    /// Stages that were executed.
    pub stages_executed: Vec<OrchestrationStage>,

    /// Per-VM results.
    pub vm_results: Vec<VmResult>,

    /// Overall success status.
    pub success: bool,

    /// Number of successful VMs.
    pub success_count: usize,

    /// Number of failed VMs.
    pub failure_count: usize,

    /// Total duration of the orchestration.
    #[serde(with = "duration_serde")]
    pub total_duration: Duration,

    /// Timestamp when orchestration started.
    pub started_at: DateTime<Utc>,

    /// Timestamp when orchestration completed.
    pub completed_at: DateTime<Utc>,
}

impl OrchestrationResult {
    /// Create a new orchestration result.
    pub fn new(fleet_name: impl Into<String>, started_at: DateTime<Utc>) -> Self {
        Self {
            fleet_name: fleet_name.into(),
            stages_executed: Vec::new(),
            vm_results: Vec::new(),
            success: true,
            success_count: 0,
            failure_count: 0,
            total_duration: Duration::ZERO,
            started_at,
            completed_at: Utc::now(),
        }
    }

    /// Add a VM result.
    pub fn add_vm_result(&mut self, result: VmResult) {
        if result.is_success() {
            self.success_count += 1;
        } else {
            self.failure_count += 1;
            self.success = false;
        }
        self.vm_results.push(result);
    }

    /// Set the stages that were executed.
    pub fn with_stages(mut self, stages: Vec<OrchestrationStage>) -> Self {
        self.stages_executed = stages;
        self
    }

    /// Finalize the result with timing information.
    pub fn finalize(&mut self) {
        self.completed_at = Utc::now();
        let duration = self.completed_at.signed_duration_since(self.started_at);
        self.total_duration = Duration::from_millis(duration.num_milliseconds().max(0) as u64);
    }

    /// Get names of failed VMs.
    pub fn failed_vms(&self) -> Vec<&str> {
        self.vm_results
            .iter()
            .filter(|r| r.is_failure())
            .map(|r| r.vm_name.as_str())
            .collect()
    }

    /// Get names of successful VMs.
    pub fn successful_vms(&self) -> Vec<&str> {
        self.vm_results
            .iter()
            .filter(|r| r.is_success())
            .map(|r| r.vm_name.as_str())
            .collect()
    }

    /// Emit this result as a JSON summary event.
    pub fn emit_summary(&self) {
        if let Ok(json) = serde_json::to_string(self) {
            tracing::info!(
                target: "orchestration_event",
                event = %json,
                "orchestration summary"
            );
        }
    }
}

/// JSON event for stage progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct StageEvent {
    /// Event type.
    #[serde(rename = "type")]
    pub event_type: String,

    /// Stage being executed.
    pub stage: OrchestrationStage,

    /// VM name, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_name: Option<String>,

    /// Phase within the stage.
    pub phase: StagePhase,

    /// Timestamp in milliseconds.
    pub timestamp_ms: u64,

    /// Optional message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Phase within a stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StagePhase {
    /// Stage is starting.
    Starting,
    /// Stage is in progress.
    Progress,
    /// Stage completed successfully.
    Completed,
    /// Stage failed.
    Failed,
}

impl StageEvent {
    /// Create a new stage event.
    pub fn new(stage: OrchestrationStage, phase: StagePhase) -> Self {
        Self {
            event_type: "stage_event".to_string(),
            stage,
            vm_name: None,
            phase,
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            message: None,
        }
    }

    /// Set the VM name.
    pub fn with_vm(mut self, vm_name: impl Into<String>) -> Self {
        self.vm_name = Some(vm_name.into());
        self
    }

    /// Set a message.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Emit this event via tracing.
    pub fn emit(&self) {
        if let Ok(json) = serde_json::to_string(self) {
            tracing::info!(
                target: "orchestration_event",
                event = %json,
                "stage event"
            );
        }
    }
}

/// Custom serde implementation for Duration as milliseconds.
mod duration_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    #[derive(Serialize, Deserialize)]
    struct DurationMs {
        secs: u64,
        millis: u32,
    }

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        DurationMs {
            secs: duration.as_secs(),
            millis: duration.subsec_millis(),
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let ms = DurationMs::deserialize(deserializer)?;
        Ok(Duration::new(ms.secs, ms.millis * 1_000_000))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vm_status() {
        assert!(VmStatus::Success.is_success());
        assert!(VmStatus::Skipped.is_success());
        assert!(!VmStatus::Failed.is_success());
        assert!(VmStatus::Failed.is_failure());
        assert!(!VmStatus::Success.is_failure());
    }

    #[test]
    fn test_stage_result_creation() {
        let started = Utc::now();
        let result = StageResult::success(
            "linux-vm",
            OrchestrationStage::Connect,
            "Connected successfully",
            Duration::from_secs(2),
            started,
        );

        assert_eq!(result.vm_name, "linux-vm");
        assert_eq!(result.stage, OrchestrationStage::Connect);
        assert!(result.status.is_success());
    }

    #[test]
    fn test_vm_result_accumulation() {
        let mut vm_result = VmResult::new("test-vm", OperatingSystem::Linux);

        vm_result.add_stage(StageResult::success(
            "test-vm",
            OrchestrationStage::Connect,
            "OK",
            Duration::from_secs(1),
            Utc::now(),
        ));

        vm_result.add_stage(StageResult::success(
            "test-vm",
            OrchestrationStage::Build,
            "OK",
            Duration::from_secs(10),
            Utc::now(),
        ));

        assert!(vm_result.is_success());
        assert_eq!(vm_result.stages.len(), 2);
        assert_eq!(vm_result.total_duration.as_secs(), 11);
    }

    #[test]
    fn test_vm_result_failure() {
        let mut vm_result = VmResult::new("test-vm", OperatingSystem::Linux);

        vm_result.add_stage(StageResult::success(
            "test-vm",
            OrchestrationStage::Connect,
            "OK",
            Duration::from_secs(1),
            Utc::now(),
        ));

        vm_result.add_stage(StageResult::failed(
            "test-vm",
            OrchestrationStage::Build,
            "Build failed",
            "Compilation error",
            Duration::from_secs(5),
            Utc::now(),
        ));

        assert!(vm_result.is_failure());
        assert_eq!(vm_result.last_error(), Some("Compilation error"));
    }

    #[test]
    fn test_orchestration_result() {
        let started = Utc::now();
        let mut result = OrchestrationResult::new("test-fleet", started);

        let mut vm1 = VmResult::new("vm1", OperatingSystem::Linux);
        vm1.add_stage(StageResult::success(
            "vm1",
            OrchestrationStage::Connect,
            "OK",
            Duration::from_secs(1),
            Utc::now(),
        ));
        vm1.status = VmStatus::Success;
        result.add_vm_result(vm1);

        let mut vm2 = VmResult::new("vm2", OperatingSystem::Macos);
        vm2.add_stage(StageResult::failed(
            "vm2",
            OrchestrationStage::Connect,
            "Failed",
            "Timeout",
            Duration::from_secs(30),
            Utc::now(),
        ));
        vm2.status = VmStatus::Failed;
        result.add_vm_result(vm2);

        result.finalize();

        assert!(!result.success);
        assert_eq!(result.success_count, 1);
        assert_eq!(result.failure_count, 1);
        assert_eq!(result.failed_vms(), vec!["vm2"]);
        assert_eq!(result.successful_vms(), vec!["vm1"]);
    }

    #[test]
    fn test_stage_event_serialization() {
        let event = StageEvent::new(OrchestrationStage::Build, StagePhase::Starting)
            .with_vm("linux-vm")
            .with_message("Starting build");

        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("build"));
        assert!(json.contains("linux-vm"));
        assert!(json.contains("starting"));
    }
}
