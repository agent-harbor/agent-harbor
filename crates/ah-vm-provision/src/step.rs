// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provisioning step trait and result types.
//!
//! This module defines the core abstraction for provisioning steps, including
//! the `ProvisionStep` trait that all steps must implement, and the `StepResult`
//! and `StepStatus` types for reporting step execution outcomes.
//!
//! # Step Execution Model
//!
//! Each provisioning step follows an idempotent execution model:
//!
//! 1. **Precondition Check**: Before executing, check if the step's effect
//!    is already present (e.g., Nix is already installed).
//! 2. **Conditional Execution**: If the precondition is satisfied, skip
//!    execution and report `Skipped` status.
//! 3. **Execution**: If the precondition is not satisfied, execute the step.
//! 4. **Verification**: After execution, verify that the step's effect is
//!    now present.
//!
//! This model ensures that provisioning can be run multiple times without
//! causing issues (idempotency).

use crate::error::Result;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Status of a provisioning step execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Step executed successfully and achieved its intended effect.
    Completed,
    /// Step was skipped because its precondition was already satisfied.
    /// This indicates idempotent behavior - the system is already in the
    /// desired state.
    Skipped,
    /// Step execution failed. Check the message for details.
    Failed,
    /// Step is not supported on the target operating system.
    /// This is not an error condition - some steps are OS-specific.
    Unsupported,
}

impl StepStatus {
    /// Check if the status indicates success (Completed or Skipped).
    ///
    /// Both `Completed` and `Skipped` are considered successful outcomes
    /// because the system is in the desired state after the step.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Completed | Self::Skipped)
    }

    /// Check if the status indicates the step was executed (not skipped).
    pub fn was_executed(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }

    /// Check if the status indicates the step can be ignored.
    ///
    /// `Skipped` and `Unsupported` statuses can typically be ignored when
    /// determining overall success, as they don't indicate a problem.
    pub fn is_ignorable(&self) -> bool {
        matches!(self, Self::Skipped | Self::Unsupported)
    }
}

impl std::fmt::Display for StepStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Completed => write!(f, "completed"),
            Self::Skipped => write!(f, "skipped"),
            Self::Failed => write!(f, "failed"),
            Self::Unsupported => write!(f, "unsupported"),
        }
    }
}

/// Result of a provisioning step execution.
///
/// This struct captures all relevant information about a step's execution,
/// including its outcome status, any messages, and timing information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    /// Name of the step that was executed.
    pub step_name: String,
    /// Status of the step execution.
    pub status: StepStatus,
    /// Human-readable message describing the outcome.
    ///
    /// For successful steps, this may describe what was done.
    /// For failed steps, this contains the error message.
    /// For skipped steps, this explains why it was skipped.
    pub message: String,
    /// Duration of the step execution.
    ///
    /// This measures the wall-clock time from when the step started
    /// to when it completed (including precondition checks).
    #[serde(with = "duration_millis")]
    pub duration: Duration,
}

/// Serde helper module for serializing Duration as milliseconds.
mod duration_millis {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        duration.as_millis().serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let millis = u64::deserialize(deserializer)?;
        Ok(Duration::from_millis(millis))
    }
}

impl StepResult {
    /// Create a new step result with the given values.
    pub fn new(
        step_name: impl Into<String>,
        status: StepStatus,
        message: impl Into<String>,
        duration: Duration,
    ) -> Self {
        Self {
            step_name: step_name.into(),
            status,
            message: message.into(),
            duration,
        }
    }

    /// Create a completed step result.
    pub fn completed(
        step_name: impl Into<String>,
        message: impl Into<String>,
        duration: Duration,
    ) -> Self {
        Self::new(step_name, StepStatus::Completed, message, duration)
    }

    /// Create a skipped step result.
    pub fn skipped(
        step_name: impl Into<String>,
        message: impl Into<String>,
        duration: Duration,
    ) -> Self {
        Self::new(step_name, StepStatus::Skipped, message, duration)
    }

    /// Create a failed step result.
    pub fn failed(
        step_name: impl Into<String>,
        message: impl Into<String>,
        duration: Duration,
    ) -> Self {
        Self::new(step_name, StepStatus::Failed, message, duration)
    }

    /// Create an unsupported step result.
    pub fn unsupported(
        step_name: impl Into<String>,
        message: impl Into<String>,
        duration: Duration,
    ) -> Self {
        Self::new(step_name, StepStatus::Unsupported, message, duration)
    }

    /// Check if this result indicates success.
    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }

    /// Check if this result indicates failure.
    pub fn is_failure(&self) -> bool {
        self.status == StepStatus::Failed
    }
}

impl std::fmt::Display for StepResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{}] {} ({:?}): {}",
            self.status, self.step_name, self.duration, self.message
        )
    }
}

/// A provisioning step that can be executed on a remote host.
///
/// Each step represents a discrete unit of provisioning work, such as
/// installing Nix, setting up SSH keys, or creating workspace directories.
///
/// # Implementation Guidelines
///
/// - Steps should be idempotent: running them multiple times should have
///   the same effect as running once.
/// - Steps should implement `is_satisfied` to check if their effect is
///   already present, enabling efficient re-provisioning.
/// - Steps should provide clear, actionable error messages.
/// - Steps should log progress using the `tracing` crate.
///
/// # Thread Safety
///
/// Implementations must be `Send + Sync` to allow concurrent execution
/// and use across async task boundaries.
#[async_trait]
pub trait ProvisionStep: Send + Sync {
    /// Name of this step for logging and reporting.
    ///
    /// This should be a short, descriptive name like "NixInstall" or
    /// "SshKeySetup" that identifies the step in logs and progress events.
    fn name(&self) -> &str;

    /// Human-readable description of what this step does.
    ///
    /// This should be a brief description suitable for display to users,
    /// such as "Install Nix package manager" or "Configure SSH authorized keys".
    fn description(&self) -> &str;

    /// Check if this step's effect is already present (idempotency check).
    ///
    /// This method should perform a lightweight check to determine if the
    /// step needs to be executed. For example, checking if a binary exists
    /// or if a file contains expected content.
    ///
    /// # Arguments
    ///
    /// * `executor` - The remote executor to use for running commands.
    ///
    /// # Returns
    ///
    /// - `Ok(true)` if the step's effect is already present (skip execution).
    /// - `Ok(false)` if the step needs to be executed.
    /// - `Err(...)` if the check itself failed.
    async fn is_satisfied(&self, executor: &dyn RemoteExecutor) -> Result<bool>;

    /// Execute this provisioning step.
    ///
    /// This method performs the actual provisioning work. It should:
    ///
    /// 1. Check `is_satisfied` first and return `Skipped` if true.
    /// 2. Execute the provisioning commands.
    /// 3. Verify the step's effect is now present.
    /// 4. Return appropriate `StepResult` based on outcome.
    ///
    /// # Arguments
    ///
    /// * `executor` - The remote executor to use for running commands.
    ///
    /// # Returns
    ///
    /// A `StepResult` describing the outcome of the step execution.
    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult>;
}

/// JSON event emitted for each provisioning step.
///
/// These events are emitted via tracing and can be consumed by harness
/// processes to track provisioning progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepProgressEvent {
    /// Type of event (for easy filtering in log processors).
    #[serde(rename = "type")]
    pub event_type: String,
    /// Name of the step.
    pub step_name: String,
    /// Current phase of the step.
    pub phase: StepPhase,
    /// Optional message with additional details.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Timestamp of the event (Unix milliseconds).
    pub timestamp_ms: u64,
}

/// Phase of a provisioning step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    /// Step is starting (before precondition check).
    Starting,
    /// Checking if precondition is satisfied.
    CheckingPrecondition,
    /// Precondition satisfied, step will be skipped.
    PreconditionSatisfied,
    /// Executing the step.
    Executing,
    /// Step completed successfully.
    Completed,
    /// Step failed.
    Failed,
    /// Step is not supported on this OS.
    Unsupported,
}

impl StepProgressEvent {
    /// Create a new progress event.
    pub fn new(step_name: impl Into<String>, phase: StepPhase) -> Self {
        Self {
            event_type: "provision_step".to_string(),
            step_name: step_name.into(),
            phase,
            message: None,
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }

    /// Add a message to this event.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Emit this event as a JSON tracing event.
    pub fn emit(&self) {
        if let Ok(json) = serde_json::to_string(self) {
            tracing::info!(target: "provision_progress", event = %json, "step progress");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_step_status_is_success() {
        assert!(StepStatus::Completed.is_success());
        assert!(StepStatus::Skipped.is_success());
        assert!(!StepStatus::Failed.is_success());
        assert!(!StepStatus::Unsupported.is_success());
    }

    #[test]
    fn test_step_status_was_executed() {
        assert!(StepStatus::Completed.was_executed());
        assert!(StepStatus::Failed.was_executed());
        assert!(!StepStatus::Skipped.was_executed());
        assert!(!StepStatus::Unsupported.was_executed());
    }

    #[test]
    fn test_step_status_is_ignorable() {
        assert!(StepStatus::Skipped.is_ignorable());
        assert!(StepStatus::Unsupported.is_ignorable());
        assert!(!StepStatus::Completed.is_ignorable());
        assert!(!StepStatus::Failed.is_ignorable());
    }

    #[test]
    fn test_step_status_display() {
        assert_eq!(StepStatus::Completed.to_string(), "completed");
        assert_eq!(StepStatus::Skipped.to_string(), "skipped");
        assert_eq!(StepStatus::Failed.to_string(), "failed");
        assert_eq!(StepStatus::Unsupported.to_string(), "unsupported");
    }

    #[test]
    fn test_step_result_helpers() {
        let completed = StepResult::completed("TestStep", "Done", Duration::from_secs(1));
        assert!(completed.is_success());
        assert!(!completed.is_failure());
        assert_eq!(completed.status, StepStatus::Completed);

        let skipped = StepResult::skipped("TestStep", "Already done", Duration::from_millis(50));
        assert!(skipped.is_success());
        assert!(!skipped.is_failure());
        assert_eq!(skipped.status, StepStatus::Skipped);

        let failed = StepResult::failed("TestStep", "Error occurred", Duration::from_secs(2));
        assert!(!failed.is_success());
        assert!(failed.is_failure());
        assert_eq!(failed.status, StepStatus::Failed);

        let unsupported = StepResult::unsupported(
            "TestStep",
            "Not supported on Windows",
            Duration::from_millis(10),
        );
        assert!(!unsupported.is_success());
        assert!(!unsupported.is_failure());
        assert_eq!(unsupported.status, StepStatus::Unsupported);
    }

    #[test]
    fn test_step_result_display() {
        let result = StepResult::completed(
            "NixInstall",
            "Installed successfully",
            Duration::from_secs(30),
        );
        let display = result.to_string();
        assert!(display.contains("completed"));
        assert!(display.contains("NixInstall"));
        assert!(display.contains("Installed successfully"));
    }

    #[test]
    fn test_step_result_serialization() {
        let result = StepResult::completed("TestStep", "Done", Duration::from_millis(1500));
        let json = serde_json::to_string(&result).unwrap();

        // Verify duration is serialized as milliseconds.
        assert!(json.contains("1500"));
        assert!(json.contains("\"status\":\"completed\""));
        assert!(json.contains("\"step_name\":\"TestStep\""));

        // Verify round-trip.
        let deserialized: StepResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.step_name, "TestStep");
        assert_eq!(deserialized.status, StepStatus::Completed);
        assert_eq!(deserialized.duration, Duration::from_millis(1500));
    }

    #[test]
    fn test_step_progress_event_creation() {
        let event = StepProgressEvent::new("NixInstall", StepPhase::Starting);
        assert_eq!(event.event_type, "provision_step");
        assert_eq!(event.step_name, "NixInstall");
        assert_eq!(event.phase, StepPhase::Starting);
        assert!(event.message.is_none());
        assert!(event.timestamp_ms > 0);
    }

    #[test]
    fn test_step_progress_event_with_message() {
        let event = StepProgressEvent::new("NixInstall", StepPhase::Failed)
            .with_message("Installation script returned error");
        assert_eq!(
            event.message,
            Some("Installation script returned error".to_string())
        );
    }
}
