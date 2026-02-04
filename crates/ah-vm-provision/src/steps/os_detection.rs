// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OS detection provisioning step.
//!
//! This step detects the operating system of the remote host by running
//! platform-specific commands. The detected OS is used by subsequent steps
//! to determine appropriate commands and configurations.
//!
//! # Detection Strategy
//!
//! 1. **Linux/macOS**: Run `uname -s` and parse the output.
//!    - "Linux" indicates Linux.
//!    - "Darwin" indicates macOS.
//!
//! 2. **Windows**: Check for PowerShell availability.
//!    - If `uname` fails and PowerShell is available, assume Windows.
//!
//! # References
//!
//! - uname(1) manual: <https://man7.org/linux/man-pages/man1/uname.1.html>
//! - macOS uname: <https://ss64.com/osx/uname.html>

use crate::error::{ProvisionError, Result};
use crate::step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult};
use ah_domain_types::OperatingSystem;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Detected operating system information.
///
/// This struct holds the detected OS along with additional metadata
/// that may be useful for subsequent provisioning steps.
#[derive(Debug, Clone)]
pub struct DetectedOs {
    /// The operating system type.
    pub os: OperatingSystem,
    /// Raw output from the detection command (e.g., "Linux" or "Darwin").
    pub raw_output: String,
    /// Kernel version if available.
    pub kernel_version: Option<String>,
}

impl DetectedOs {
    /// Create a new DetectedOs with the given OS type and raw output.
    pub fn new(os: OperatingSystem, raw_output: impl Into<String>) -> Self {
        Self {
            os,
            raw_output: raw_output.into(),
            kernel_version: None,
        }
    }

    /// Add kernel version information.
    pub fn with_kernel_version(mut self, version: impl Into<String>) -> Self {
        self.kernel_version = Some(version.into());
        self
    }

    /// Check if the OS is Unix-like (Linux or macOS).
    pub fn is_unix(&self) -> bool {
        matches!(self.os, OperatingSystem::Linux | OperatingSystem::Macos)
    }

    /// Check if the OS is Windows.
    pub fn is_windows(&self) -> bool {
        matches!(self.os, OperatingSystem::Windows)
    }
}

/// OS detection provisioning step.
///
/// This step always runs (it's a pure read operation) and detects the
/// operating system of the remote host. The detected OS is stored and
/// can be retrieved via [`Self::detected_os`].
pub struct OsDetectionStep {
    /// Detected OS (populated after successful execution).
    detected_os: Arc<RwLock<Option<DetectedOs>>>,
    /// Timeout for detection commands.
    timeout: Duration,
}

impl OsDetectionStep {
    /// Create a new OS detection step with default timeout.
    pub fn new() -> Self {
        Self {
            detected_os: Arc::new(RwLock::new(None)),
            timeout: Duration::from_secs(30),
        }
    }

    /// Create a new OS detection step with a custom timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            detected_os: Arc::new(RwLock::new(None)),
            timeout,
        }
    }

    /// Get the detected OS after execution.
    ///
    /// Returns `None` if the step hasn't been executed yet or if
    /// detection failed.
    pub async fn detected_os(&self) -> Option<DetectedOs> {
        self.detected_os.read().await.clone()
    }

    /// Set the detected OS (for testing or manual override).
    pub async fn set_detected_os(&self, os: DetectedOs) {
        *self.detected_os.write().await = Some(os);
    }

    /// Detect OS using uname command (Linux/macOS).
    async fn detect_via_uname(&self, executor: &dyn RemoteExecutor) -> Result<Option<DetectedOs>> {
        // Run uname -s to get the kernel name.
        let result = executor.exec("uname -s", self.timeout).await;

        match result {
            Ok(output) if output.is_success() => {
                let kernel_name = output.stdout_trimmed().to_string();
                let os = match kernel_name.as_str() {
                    "Linux" => OperatingSystem::Linux,
                    "Darwin" => OperatingSystem::Macos,
                    _ => {
                        // Unknown Unix-like system, treat as Linux.
                        tracing::warn!(
                            "Unknown uname output '{}', treating as Linux",
                            kernel_name
                        );
                        OperatingSystem::Linux
                    }
                };

                // Try to get kernel version.
                let version_result = executor.exec("uname -r", self.timeout).await;
                let kernel_version = version_result
                    .ok()
                    .filter(|o| o.is_success())
                    .map(|o| o.stdout_trimmed().to_string());

                let mut detected = DetectedOs::new(os, &kernel_name);
                if let Some(version) = kernel_version {
                    detected = detected.with_kernel_version(version);
                }

                Ok(Some(detected))
            }
            Ok(output) => {
                // uname failed with non-zero exit code - might be Windows.
                tracing::debug!(
                    "uname failed with exit code {}: {}",
                    output.exit_code,
                    output.stderr_trimmed()
                );
                Ok(None)
            }
            Err(e) => {
                // Command execution failed - might be Windows or unreachable.
                tracing::debug!("uname command failed: {}", e);
                Ok(None)
            }
        }
    }

    /// Detect Windows by checking for PowerShell.
    async fn detect_windows(&self, executor: &dyn RemoteExecutor) -> Result<Option<DetectedOs>> {
        // Try to run a simple PowerShell command.
        // Note: The RemoteExecutor wraps commands for the target OS, but for
        // detection we need to try the raw command.
        let result = executor
            .exec("powershell -Command \"Write-Output Windows\"", self.timeout)
            .await;

        match result {
            Ok(output) if output.is_success() && output.stdout_trimmed().contains("Windows") => {
                // Get Windows version info.
                let version_result = executor
                    .exec(
                        "powershell -Command \"(Get-WmiObject -Class Win32_OperatingSystem).Version\"",
                        self.timeout,
                    )
                    .await;

                let mut detected = DetectedOs::new(OperatingSystem::Windows, "Windows");
                if let Ok(ver_output) = version_result {
                    if ver_output.is_success() {
                        detected = detected.with_kernel_version(ver_output.stdout_trimmed());
                    }
                }

                Ok(Some(detected))
            }
            _ => Ok(None),
        }
    }
}

impl Default for OsDetectionStep {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ProvisionStep for OsDetectionStep {
    fn name(&self) -> &str {
        "OsDetection"
    }

    fn description(&self) -> &str {
        "Detect the remote host's operating system"
    }

    /// OS detection is always satisfied (never skipped) because it's a
    /// read-only operation that should always run to get fresh information.
    async fn is_satisfied(&self, _executor: &dyn RemoteExecutor) -> Result<bool> {
        // Always run OS detection - it's a pure read operation.
        Ok(false)
    }

    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult> {
        let start = Instant::now();
        let step_name = self.name();

        // Emit starting event.
        StepProgressEvent::new(step_name, StepPhase::Starting).emit();

        // Try Unix-like detection first (uname).
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message("Trying uname detection")
            .emit();

        if let Some(detected) = self.detect_via_uname(executor).await? {
            let duration = start.elapsed();
            let message = format!(
                "Detected {} (kernel: {})",
                match detected.os {
                    OperatingSystem::Linux => "Linux",
                    OperatingSystem::Macos => "macOS",
                    OperatingSystem::Windows => "Windows",
                },
                detected.kernel_version.as_deref().unwrap_or("unknown")
            );

            // Store the detected OS.
            *self.detected_os.write().await = Some(detected);

            StepProgressEvent::new(step_name, StepPhase::Completed)
                .with_message(&message)
                .emit();

            return Ok(StepResult::completed(step_name, message, duration));
        }

        // Try Windows detection (PowerShell).
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message("Trying Windows detection")
            .emit();

        if let Some(detected) = self.detect_windows(executor).await? {
            let duration = start.elapsed();
            let message = format!(
                "Detected Windows (version: {})",
                detected.kernel_version.as_deref().unwrap_or("unknown")
            );

            // Store the detected OS.
            *self.detected_os.write().await = Some(detected);

            StepProgressEvent::new(step_name, StepPhase::Completed)
                .with_message(&message)
                .emit();

            return Ok(StepResult::completed(step_name, message, duration));
        }

        // Detection failed.
        let _duration = start.elapsed();
        let message = "Failed to detect operating system - neither uname nor PowerShell available";

        StepProgressEvent::new(step_name, StepPhase::Failed)
            .with_message(message)
            .emit();

        Err(ProvisionError::os_detection_failed(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};

    #[tokio::test]
    async fn test_detect_linux() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
        mock.script_response("uname -r", ScriptedResponse::success("5.15.0-generic\n"));

        let step = OsDetectionStep::new();
        let result = step.execute(&mock).await.unwrap();

        assert!(result.is_success());
        assert!(result.message.contains("Linux"));
        assert!(result.message.contains("5.15.0-generic"));

        let detected = step.detected_os().await.unwrap();
        assert_eq!(detected.os, OperatingSystem::Linux);
        assert_eq!(detected.raw_output, "Linux");
        assert_eq!(detected.kernel_version, Some("5.15.0-generic".to_string()));
        assert!(detected.is_unix());
        assert!(!detected.is_windows());
    }

    #[tokio::test]
    async fn test_detect_macos() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response("uname -s", ScriptedResponse::success("Darwin\n"));
        mock.script_response("uname -r", ScriptedResponse::success("23.0.0\n"));

        let step = OsDetectionStep::new();
        let result = step.execute(&mock).await.unwrap();

        assert!(result.is_success());
        assert!(result.message.contains("macOS"));

        let detected = step.detected_os().await.unwrap();
        assert_eq!(detected.os, OperatingSystem::Macos);
        assert_eq!(detected.raw_output, "Darwin");
        assert!(detected.is_unix());
    }

    #[tokio::test]
    async fn test_detect_windows() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        // uname fails on Windows.
        mock.script_response("uname -s", ScriptedResponse::failure(1, "command not found"));
        // PowerShell succeeds.
        mock.script_response(
            "powershell -Command \"Write-Output Windows\"",
            ScriptedResponse::success("Windows\n"),
        );
        mock.script_response(
            "powershell -Command \"(Get-WmiObject -Class Win32_OperatingSystem).Version\"",
            ScriptedResponse::success("10.0.19045\n"),
        );

        let step = OsDetectionStep::new();
        let result = step.execute(&mock).await.unwrap();

        assert!(result.is_success());
        assert!(result.message.contains("Windows"));

        let detected = step.detected_os().await.unwrap();
        assert_eq!(detected.os, OperatingSystem::Windows);
        assert!(!detected.is_unix());
        assert!(detected.is_windows());
    }

    #[tokio::test]
    async fn test_detect_unknown_fails() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        // Both uname and PowerShell fail.
        mock.script_response("uname -s", ScriptedResponse::failure(1, "command not found"));
        mock.script_response(
            "powershell -Command \"Write-Output Windows\"",
            ScriptedResponse::failure(1, "command not found"),
        );

        let step = OsDetectionStep::new();
        let result = step.execute(&mock).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            ProvisionError::OsDetectionFailed { message } => {
                assert!(message.contains("Failed to detect"));
            }
            e => panic!("Expected OsDetectionFailed, got: {:?}", e),
        }
    }

    #[tokio::test]
    async fn test_is_satisfied_always_false() {
        let mock = MockRemoteExecutor::new("test-host", "testuser");
        let step = OsDetectionStep::new();

        // OS detection should always run.
        assert!(!step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_set_detected_os() {
        let step = OsDetectionStep::new();

        // Initially no detected OS.
        assert!(step.detected_os().await.is_none());

        // Set manually.
        step.set_detected_os(DetectedOs::new(OperatingSystem::Linux, "Linux"))
            .await;

        let detected = step.detected_os().await.unwrap();
        assert_eq!(detected.os, OperatingSystem::Linux);
    }
}
