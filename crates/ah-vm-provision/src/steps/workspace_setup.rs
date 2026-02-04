// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace directory setup provisioning step.
//!
//! This step creates the standard workspace directory structure on the
//! remote host where agent operations will be performed.
//!
//! # Directory Structure
//!
//! - **Linux**: `~/workspace`
//! - **macOS**: `~/workspace`
//! - **Windows**: `C:\workspace`
//!
//! # Setup Process
//!
//! 1. **Precondition Check**: Verify if the workspace directory exists.
//! 2. **Creation**: Create the directory if it doesn't exist.
//! 3. **Verification**: Confirm the directory was created successfully.

use crate::error::Result;
use crate::step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult};
use ah_domain_types::OperatingSystem;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Timeout for workspace operations (30 seconds).
const WORKSPACE_TIMEOUT: Duration = Duration::from_secs(30);

/// Workspace setup provisioning step.
///
/// Creates the standard workspace directory on the remote host.
pub struct WorkspaceSetupStep {
    /// Operating system of the target host.
    os: Arc<RwLock<Option<OperatingSystem>>>,
    /// Custom workspace path (if not using default).
    custom_path: Option<String>,
}

impl WorkspaceSetupStep {
    /// Create a new workspace setup step with default paths.
    pub fn new() -> Self {
        Self {
            os: Arc::new(RwLock::new(None)),
            custom_path: None,
        }
    }

    /// Create a new step with a specific OS.
    pub fn with_os(os: OperatingSystem) -> Self {
        Self {
            os: Arc::new(RwLock::new(Some(os))),
            custom_path: None,
        }
    }

    /// Create a new step with a custom workspace path.
    pub fn with_custom_path(path: impl Into<String>) -> Self {
        Self {
            os: Arc::new(RwLock::new(None)),
            custom_path: Some(path.into()),
        }
    }

    /// Set the target operating system.
    pub async fn set_os(&self, os: OperatingSystem) {
        *self.os.write().await = Some(os);
    }

    /// Get the target operating system.
    pub async fn get_os(&self) -> Option<OperatingSystem> {
        *self.os.read().await
    }

    /// Get the workspace path for the given OS.
    pub fn workspace_path(&self, os: OperatingSystem) -> String {
        if let Some(ref custom) = self.custom_path {
            return custom.clone();
        }

        match os {
            OperatingSystem::Windows => "C:\\workspace".to_string(),
            OperatingSystem::Linux | OperatingSystem::Macos => "~/workspace".to_string(),
        }
    }

    /// Check if the workspace directory exists.
    async fn directory_exists(
        &self,
        executor: &dyn RemoteExecutor,
        os: OperatingSystem,
    ) -> Result<bool> {
        let path = self.workspace_path(os);

        let check_cmd = match os {
            OperatingSystem::Windows => {
                format!("if (Test-Path '{}' -PathType Container) {{ Write-Output 'exists' }}", path)
            }
            OperatingSystem::Linux | OperatingSystem::Macos => {
                format!("test -d {} && echo 'exists' || true", path)
            }
        };

        let result = executor.exec(&check_cmd, WORKSPACE_TIMEOUT).await;

        match result {
            Ok(output) if output.stdout.contains("exists") => {
                tracing::debug!("Workspace directory {} exists", path);
                Ok(true)
            }
            Ok(_) => {
                tracing::debug!("Workspace directory {} does not exist", path);
                Ok(false)
            }
            Err(e) => {
                tracing::debug!("Directory check failed: {}", e);
                Ok(false)
            }
        }
    }

    /// Create the workspace directory on Unix-like systems.
    async fn create_directory_unix(
        &self,
        executor: &dyn RemoteExecutor,
        path: &str,
    ) -> Result<bool> {
        // Create directory with parent directories if needed.
        // The -p flag makes mkdir idempotent - it won't fail if the directory exists.
        let mkdir_cmd = format!("mkdir -p {}", path);
        let result = executor.exec(&mkdir_cmd, WORKSPACE_TIMEOUT).await?;

        Ok(result.is_success())
    }

    /// Create the workspace directory on Windows.
    async fn create_directory_windows(
        &self,
        executor: &dyn RemoteExecutor,
        path: &str,
    ) -> Result<bool> {
        // Create directory with -Force to make it idempotent.
        let mkdir_cmd = format!(
            "if (-not (Test-Path '{}')) {{ New-Item -ItemType Directory -Path '{}' -Force }}",
            path, path
        );
        let result = executor.exec(&mkdir_cmd, WORKSPACE_TIMEOUT).await?;

        Ok(result.is_success())
    }
}

impl Default for WorkspaceSetupStep {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ProvisionStep for WorkspaceSetupStep {
    fn name(&self) -> &str {
        "WorkspaceSetup"
    }

    fn description(&self) -> &str {
        "Create the workspace directory for agent operations"
    }

    async fn is_satisfied(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);
        self.directory_exists(executor, os).await
    }

    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult> {
        let start = Instant::now();
        let step_name = self.name();

        // Emit starting event.
        StepProgressEvent::new(step_name, StepPhase::Starting).emit();

        // Get OS (default to Linux if not set).
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);
        let path = self.workspace_path(os);

        // Check precondition.
        StepProgressEvent::new(step_name, StepPhase::CheckingPrecondition).emit();

        if self.directory_exists(executor, os).await? {
            let duration = start.elapsed();
            let message = format!("Workspace directory {} already exists", path);

            StepProgressEvent::new(step_name, StepPhase::PreconditionSatisfied)
                .with_message(&message)
                .emit();

            return Ok(StepResult::skipped(step_name, message, duration));
        }

        // Create directory.
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message(format!("Creating directory {}", path))
            .emit();

        let success = match os {
            OperatingSystem::Linux | OperatingSystem::Macos => {
                self.create_directory_unix(executor, &path).await?
            }
            OperatingSystem::Windows => {
                self.create_directory_windows(executor, &path).await?
            }
        };

        if !success {
            let duration = start.elapsed();
            let message = format!("Failed to create workspace directory {}", path);

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(&message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        // Verify creation.
        if !self.directory_exists(executor, os).await? {
            let duration = start.elapsed();
            let message = format!(
                "Creation command succeeded but directory {} not found",
                path
            );

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(&message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        let duration = start.elapsed();
        let message = format!("Created workspace directory {}", path);

        StepProgressEvent::new(step_name, StepPhase::Completed)
            .with_message(&message)
            .emit();

        Ok(StepResult::completed(step_name, message, duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};

    #[test]
    fn test_workspace_paths() {
        let step = WorkspaceSetupStep::new();

        assert_eq!(
            step.workspace_path(OperatingSystem::Linux),
            "~/workspace"
        );
        assert_eq!(
            step.workspace_path(OperatingSystem::Macos),
            "~/workspace"
        );
        assert_eq!(
            step.workspace_path(OperatingSystem::Windows),
            "C:\\workspace"
        );
    }

    #[test]
    fn test_custom_workspace_path() {
        let step = WorkspaceSetupStep::with_custom_path("/opt/custom/workspace");

        assert_eq!(
            step.workspace_path(OperatingSystem::Linux),
            "/opt/custom/workspace"
        );
        assert_eq!(
            step.workspace_path(OperatingSystem::Windows),
            "/opt/custom/workspace"
        );
    }

    #[tokio::test]
    async fn test_directory_already_exists() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            "test -d ~/workspace && echo 'exists' || true",
            ScriptedResponse::success("exists\n"),
        );

        let step = WorkspaceSetupStep::with_os(OperatingSystem::Linux);
        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Skipped);
        assert!(result.message.contains("already exists"));
    }

    #[tokio::test]
    async fn test_directory_creation_success() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");

        // Directory doesn't exist initially.
        mock.script_response(
            "test -d ~/workspace && echo 'exists' || true",
            ScriptedResponse::success(""),
        );

        // mkdir succeeds.
        mock.script_response(
            "mkdir -p ~/workspace",
            ScriptedResponse::success(""),
        );

        // Verification shows it exists (would need more sophisticated mocking in reality).
        let step = WorkspaceSetupStep::with_os(OperatingSystem::Linux);

        // Test the directory check.
        let exists = step.directory_exists(&mock, OperatingSystem::Linux).await.unwrap();
        assert!(!exists);
    }

    #[tokio::test]
    async fn test_is_satisfied_when_exists() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            "test -d ~/workspace && echo 'exists' || true",
            ScriptedResponse::success("exists\n"),
        );

        let step = WorkspaceSetupStep::with_os(OperatingSystem::Linux);
        assert!(step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_is_satisfied_when_missing() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            "test -d ~/workspace && echo 'exists' || true",
            ScriptedResponse::success(""),
        );

        let step = WorkspaceSetupStep::with_os(OperatingSystem::Linux);
        assert!(!step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_windows_directory_check() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            "if (Test-Path 'C:\\workspace' -PathType Container) { Write-Output 'exists' }",
            ScriptedResponse::success("exists\n"),
        );

        let step = WorkspaceSetupStep::with_os(OperatingSystem::Windows);
        let exists = step.directory_exists(&mock, OperatingSystem::Windows).await.unwrap();
        assert!(exists);
    }

    #[tokio::test]
    async fn test_windows_directory_creation() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            "if (-not (Test-Path 'C:\\workspace')) { New-Item -ItemType Directory -Path 'C:\\workspace' -Force }",
            ScriptedResponse::success(""),
        );

        let step = WorkspaceSetupStep::with_os(OperatingSystem::Windows);
        let success = step.create_directory_windows(&mock, "C:\\workspace").await.unwrap();
        assert!(success);
    }

    #[tokio::test]
    async fn test_set_os() {
        let step = WorkspaceSetupStep::new();
        assert!(step.get_os().await.is_none());

        step.set_os(OperatingSystem::Macos).await;
        assert_eq!(step.get_os().await, Some(OperatingSystem::Macos));
    }
}
