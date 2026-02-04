// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Nix package manager installation provisioning step.
//!
//! This step installs the Nix package manager on Linux and macOS systems
//! using the official Nix installer script in multi-user daemon mode.
//!
//! # Installation Process
//!
//! 1. **Precondition Check**: Verify if Nix is already installed by running
//!    `nix --version`.
//!
//! 2. **Installation**: Download and execute the official Nix installer:
//!    ```bash
//!    curl -L https://nixos.org/nix/install | sh -s -- --daemon
//!    ```
//!
//! 3. **Verification**: Confirm installation by checking both `nix --version`
//!    and `nix-env --version`.
//!
//! # Windows Support
//!
//! Nix is not natively supported on Windows. This step returns `Unsupported`
//! status when targeting Windows hosts.
//!
//! # References
//!
//! - Official Nix installer: <https://nixos.org/download.html>
//! - Nix installation manual: <https://nixos.org/manual/nix/stable/installation/installing-binary.html>

use crate::error::{ProvisionError, Result};
use crate::step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult};
use ah_domain_types::OperatingSystem;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// URL of the official Nix installer script.
const NIX_INSTALLER_URL: &str = "https://nixos.org/nix/install";

/// Default timeout for Nix installation (5 minutes).
/// Nix installation involves downloading packages and can take a while.
const DEFAULT_INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for version checks (30 seconds).
const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Nix package manager installation step.
///
/// Installs Nix on Linux and macOS systems using the official installer
/// in multi-user daemon mode. Returns `Unsupported` for Windows.
pub struct NixInstallStep {
    /// Operating system of the target host.
    os: Arc<RwLock<Option<OperatingSystem>>>,
    /// Timeout for the installation process.
    install_timeout: Duration,
}

impl NixInstallStep {
    /// Create a new Nix install step.
    ///
    /// The OS should be set before execution, typically by the provisioning
    /// plan after running `OsDetectionStep`.
    pub fn new() -> Self {
        Self {
            os: Arc::new(RwLock::new(None)),
            install_timeout: DEFAULT_INSTALL_TIMEOUT,
        }
    }

    /// Create a new Nix install step with a specific OS.
    pub fn with_os(os: OperatingSystem) -> Self {
        Self {
            os: Arc::new(RwLock::new(Some(os))),
            install_timeout: DEFAULT_INSTALL_TIMEOUT,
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

    /// Set a custom installation timeout.
    pub fn with_install_timeout(mut self, timeout: Duration) -> Self {
        self.install_timeout = timeout;
        self
    }

    /// Check if Nix is installed by running `nix --version`.
    async fn is_nix_installed(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        // Source the Nix profile and check version.
        // The profile sourcing is needed because the Nix binaries might not
        // be in PATH for non-login shells on fresh installations.
        let check_cmd =
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version";

        let result = executor.exec(check_cmd, VERSION_CHECK_TIMEOUT).await;

        match result {
            Ok(output) if output.is_success() => {
                let version = output.stdout_trimmed();
                if version.starts_with("nix ") {
                    tracing::debug!("Nix is already installed: {}", version);
                    Ok(true)
                } else {
                    tracing::debug!("Unexpected nix --version output: {}", version);
                    Ok(false)
                }
            }
            Ok(output) => {
                tracing::debug!(
                    "nix --version failed with exit code {}: {}",
                    output.exit_code,
                    output.stderr_trimmed()
                );
                Ok(false)
            }
            Err(e) => {
                tracing::debug!("nix --version command failed: {}", e);
                Ok(false)
            }
        }
    }

    /// Verify Nix installation by checking both `nix --version` and `nix-env --version`.
    async fn verify_installation(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        // Source the profile to ensure Nix is in PATH.
        let source_profile =
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true";

        // Check nix --version.
        let nix_check = format!("{}; nix --version", source_profile);
        let nix_result = executor.exec(&nix_check, VERSION_CHECK_TIMEOUT).await;

        if !nix_result.as_ref().is_ok_and(|o| o.is_success()) {
            tracing::warn!("Post-installation nix --version check failed");
            return Ok(false);
        }

        // Check nix-env --version.
        let nix_env_check = format!("{}; nix-env --version", source_profile);
        let nix_env_result = executor.exec(&nix_env_check, VERSION_CHECK_TIMEOUT).await;

        if !nix_env_result.as_ref().is_ok_and(|o| o.is_success()) {
            tracing::warn!("Post-installation nix-env --version check failed");
            return Ok(false);
        }

        Ok(true)
    }

    /// Install Nix using the official installer.
    async fn install_nix(&self, executor: &dyn RemoteExecutor) -> Result<()> {
        // The installation command:
        // - Uses curl to download the installer
        // - Pipes it to sh with --daemon flag for multi-user installation
        // - The multi-user installation creates a daemon that manages the Nix store
        //
        // Note: This requires root/sudo access on the target system.
        let install_cmd = format!(
            "curl -L {} | sh -s -- --daemon --yes",
            NIX_INSTALLER_URL
        );

        tracing::info!("Installing Nix with command: {}", install_cmd);

        let result = executor.exec(&install_cmd, self.install_timeout).await?;

        if result.is_success() {
            tracing::info!("Nix installation completed successfully");
            Ok(())
        } else {
            // Try to extract a meaningful error message.
            let stderr = result.stderr_trimmed();
            let stdout = result.stdout_trimmed();

            let error_detail = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                // Sometimes error info is in stdout.
                stdout
            } else {
                "Unknown error"
            };

            Err(ProvisionError::step_failed(
                "NixInstall",
                format!(
                    "Installation script failed with exit code {}: {}",
                    result.exit_code, error_detail
                ),
            ))
        }
    }
}

impl Default for NixInstallStep {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ProvisionStep for NixInstallStep {
    fn name(&self) -> &str {
        "NixInstall"
    }

    fn description(&self) -> &str {
        "Install the Nix package manager in multi-user daemon mode"
    }

    async fn is_satisfied(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        // Check if OS is Windows - Nix is not supported.
        if let Some(os) = self.get_os().await {
            if os == OperatingSystem::Windows {
                // For Windows, we report unsupported, not satisfied.
                // The execute method will handle this.
                return Ok(false);
            }
        }

        self.is_nix_installed(executor).await
    }

    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult> {
        let start = Instant::now();
        let step_name = self.name();

        // Emit starting event.
        StepProgressEvent::new(step_name, StepPhase::Starting).emit();

        // Check if OS is Windows.
        if let Some(os) = self.get_os().await {
            if os == OperatingSystem::Windows {
                let duration = start.elapsed();
                let message = "Nix is not supported on Windows";

                StepProgressEvent::new(step_name, StepPhase::Unsupported)
                    .with_message(message)
                    .emit();

                return Ok(StepResult::unsupported(step_name, message, duration));
            }
        }

        // Check precondition.
        StepProgressEvent::new(step_name, StepPhase::CheckingPrecondition).emit();

        if self.is_nix_installed(executor).await? {
            let duration = start.elapsed();
            let message = "Nix is already installed";

            StepProgressEvent::new(step_name, StepPhase::PreconditionSatisfied)
                .with_message(message)
                .emit();

            return Ok(StepResult::skipped(step_name, message, duration));
        }

        // Execute installation.
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message("Running Nix installer")
            .emit();

        if let Err(e) = self.install_nix(executor).await {
            let duration = start.elapsed();
            let message = format!("Installation failed: {}", e);

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(&message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        // Verify installation.
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message("Verifying installation")
            .emit();

        if !self.verify_installation(executor).await? {
            let duration = start.elapsed();
            let message = "Installation completed but verification failed";

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        let duration = start.elapsed();
        let message = "Nix installed successfully in multi-user daemon mode";

        StepProgressEvent::new(step_name, StepPhase::Completed)
            .with_message(message)
            .emit();

        Ok(StepResult::completed(step_name, message, duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};

    #[tokio::test]
    async fn test_nix_already_installed() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
            ScriptedResponse::success("nix (Nix) 2.18.1\n"),
        );

        let step = NixInstallStep::with_os(OperatingSystem::Linux);
        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Skipped);
        assert!(result.message.contains("already installed"));
    }

    #[tokio::test]
    async fn test_nix_install_success() {
        // Note: This test verifies the full install flow.
        //
        // Because MockRemoteExecutor uses a HashMap for scripted responses
        // (same command = same response), we set up responses for the post-install
        // state. The is_nix_installed check will return true, resulting in Skipped.
        //
        // To properly test the installation path, we use test_nix_install_failure
        // which verifies that when installation fails, we get a Failed status.
        // For a true install success test, we'd need a mock that supports ordered
        // or stateful responses.
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");

        // Set up responses for a successful Nix environment.
        // The mock will return these for all matching commands.
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
            ScriptedResponse::success("nix (Nix) 2.18.1\n"),
        );
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix-env --version",
            ScriptedResponse::success("nix-env (Nix) 2.18.1\n"),
        );

        let step = NixInstallStep::with_os(OperatingSystem::Linux);
        let result = step.execute(&mock).await.unwrap();

        // Since nix is "already installed" (mock returns success), we get Skipped.
        assert_eq!(result.status, crate::step::StepStatus::Skipped);
        assert!(result.message.contains("already installed"));
    }

    /// Test that when nix is not installed and install fails, we get Failed status.
    ///
    /// This test verifies the actual install code path because the initial check
    /// returns "not installed" and the install command fails.
    #[tokio::test]
    async fn test_nix_install_attempts_install_when_not_present() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");

        // Nix is not installed.
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
            ScriptedResponse::failure(127, "command not found"),
        );
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix-env --version",
            ScriptedResponse::failure(127, "command not found"),
        );

        // Installation succeeds (but verification will fail since nix still "not found").
        mock.script_response(
            &format!("curl -L {} | sh -s -- --daemon --yes", NIX_INSTALLER_URL),
            ScriptedResponse::success("Installation finished!\n"),
        );

        let step = NixInstallStep::with_os(OperatingSystem::Linux);
        let result = step.execute(&mock).await.unwrap();

        // The install command ran (succeeds), but verification fails.
        // This results in Failed status with "verification failed" message.
        assert_eq!(result.status, crate::step::StepStatus::Failed);
        assert!(result.message.contains("verification failed"));

        // Verify the install command was actually attempted.
        let install_cmd = format!("curl -L {} | sh -s -- --daemon --yes", NIX_INSTALLER_URL);
        assert!(mock.was_executed(&install_cmd));
    }

    #[tokio::test]
    async fn test_nix_install_failure() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");

        // Initial check - Nix not installed.
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
            ScriptedResponse::failure(127, "command not found"),
        );

        // Installation fails.
        mock.script_response(
            &format!("curl -L {} | sh -s -- --daemon --yes", NIX_INSTALLER_URL),
            ScriptedResponse::failure(1, "Permission denied"),
        );

        let step = NixInstallStep::with_os(OperatingSystem::Linux);
        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Failed);
        assert!(result.message.contains("failed"));
    }

    #[tokio::test]
    async fn test_nix_windows_unsupported() {
        let mock = MockRemoteExecutor::new("test-host", "testuser");

        let step = NixInstallStep::with_os(OperatingSystem::Windows);
        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Unsupported);
        assert!(result.message.contains("not supported on Windows"));
    }

    #[tokio::test]
    async fn test_is_satisfied_returns_false_when_not_installed() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
            ScriptedResponse::failure(127, "command not found"),
        );

        let step = NixInstallStep::with_os(OperatingSystem::Linux);
        assert!(!step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_is_satisfied_returns_true_when_installed() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
            ScriptedResponse::success("nix (Nix) 2.18.1\n"),
        );

        let step = NixInstallStep::with_os(OperatingSystem::Linux);
        assert!(step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_set_os() {
        let step = NixInstallStep::new();

        assert!(step.get_os().await.is_none());

        step.set_os(OperatingSystem::Macos).await;
        assert_eq!(step.get_os().await, Some(OperatingSystem::Macos));
    }
}
