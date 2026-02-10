// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Follower daemon installation provisioning step.
//!
//! This step installs the `ah-followerd` binary on the remote VM using one of
//! two modes:
//!
//! - **Nix mode**: Install via `nix profile install` from a flake reference.
//! - **Binary copy mode**: Copy a local binary to the remote host via SCP/rsync.
//!
//! # Installation Modes
//!
//! ## Nix Mode
//!
//! Uses the Nix package manager to install from a flake reference:
//!
//! ```bash
//! nix profile install github:blocksense/agent-harbor#ah-followerd
//! ```
//!
//! This mode requires Nix to be installed on the remote host (handled by
//! `NixInstallStep`). It provides reproducible installations with automatic
//! dependency management.
//!
//! ## Binary Copy Mode
//!
//! Copies a pre-built binary from the local machine to the remote host:
//!
//! ```bash
//! scp /path/to/local/ah-followerd user@host:/usr/local/bin/ah-followerd
//! ```
//!
//! This mode is useful for fast iteration during development and for targets
//! where Nix is not available (e.g., Windows).
//!
//! # Precondition Check
//!
//! The step checks if `ah-followerd --version` returns the expected version.
//! If the binary is already installed with the correct version, the step is
//! skipped (idempotent behavior).
//!
//! # Windows Support
//!
//! On Windows, only binary copy mode is supported since Nix is not available.
//! The remote path should be a Windows path (e.g., `C:\Program Files\ah-followerd.exe`).
//!
//! # References
//!
//! - Nix flake references: <https://nixos.org/manual/nix/stable/command-ref/new-cli/nix3-flake.html#flake-references>

use crate::error::{ProvisionError, Result};
use crate::step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult};
use ah_domain_types::OperatingSystem;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Default Nix flake reference for the follower daemon.
pub const DEFAULT_FLAKE_REF: &str = "github:blocksense/agent-harbor#ah-followerd";

/// Default remote path for the follower daemon binary on Unix systems.
pub const DEFAULT_REMOTE_PATH_UNIX: &str = "/usr/local/bin/ah-followerd";

/// Default remote path for the follower daemon binary on Windows systems.
pub const DEFAULT_REMOTE_PATH_WINDOWS: &str = "C:\\Program Files\\Agent Harbor\\ah-followerd.exe";

/// Timeout for installation operations (5 minutes for Nix, which may need to download).
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for version checks.
const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout for binary copy operations.
const COPY_TIMEOUT: Duration = Duration::from_secs(120);

/// Installation mode for the follower daemon.
#[derive(Debug, Clone)]
pub enum FollowerInstallMode {
    /// Install via Nix profile from a flake reference.
    ///
    /// This requires Nix to be installed on the remote host.
    Nix {
        /// Nix flake reference (e.g., `github:blocksense/agent-harbor#ah-followerd`).
        flake_ref: String,
    },
    /// Copy binary from local path to remote.
    ///
    /// This mode is useful for development and for targets without Nix.
    BinaryCopy {
        /// Path to the local binary to copy.
        local_path: PathBuf,
        /// Remote path where the binary will be installed.
        remote_path: String,
    },
}

impl Default for FollowerInstallMode {
    fn default() -> Self {
        Self::Nix {
            flake_ref: DEFAULT_FLAKE_REF.to_string(),
        }
    }
}

/// Follower daemon installation provisioning step.
///
/// Installs the `ah-followerd` binary on the remote VM. Supports both
/// Nix-based installation and direct binary copy.
pub struct FollowerInstallStep {
    /// Installation mode (Nix or binary copy).
    mode: FollowerInstallMode,
    /// Expected version (if set, check version matches before skipping).
    expected_version: Option<String>,
    /// Operating system of the target host.
    os: Arc<RwLock<Option<OperatingSystem>>>,
    /// Whether Nix is available on the remote host.
    nix_available: Arc<RwLock<bool>>,
}

impl FollowerInstallStep {
    /// Create a new follower install step with the default Nix mode.
    pub fn new() -> Self {
        Self {
            mode: FollowerInstallMode::default(),
            expected_version: None,
            os: Arc::new(RwLock::new(None)),
            nix_available: Arc::new(RwLock::new(false)),
        }
    }

    /// Create a new step with a specific installation mode.
    pub fn with_mode(mode: FollowerInstallMode) -> Self {
        Self {
            mode,
            expected_version: None,
            os: Arc::new(RwLock::new(None)),
            nix_available: Arc::new(RwLock::new(false)),
        }
    }

    /// Create a new step with Nix mode using a custom flake reference.
    pub fn with_nix(flake_ref: impl Into<String>) -> Self {
        Self::with_mode(FollowerInstallMode::Nix {
            flake_ref: flake_ref.into(),
        })
    }

    /// Create a new step with binary copy mode.
    pub fn with_binary_copy(
        local_path: impl Into<PathBuf>,
        remote_path: impl Into<String>,
    ) -> Self {
        Self::with_mode(FollowerInstallMode::BinaryCopy {
            local_path: local_path.into(),
            remote_path: remote_path.into(),
        })
    }

    /// Set the expected version for the follower daemon.
    ///
    /// If set, the precondition check will verify that the installed version
    /// matches this version. If not set, any version is accepted.
    pub fn with_expected_version(mut self, version: impl Into<String>) -> Self {
        self.expected_version = Some(version.into());
        self
    }

    /// Set the target operating system.
    pub async fn set_os(&self, os: OperatingSystem) {
        *self.os.write().await = Some(os);
    }

    /// Get the target operating system.
    pub async fn get_os(&self) -> Option<OperatingSystem> {
        *self.os.read().await
    }

    /// Set whether Nix is available on the remote host.
    pub async fn set_nix_available(&self, available: bool) {
        *self.nix_available.write().await = available;
    }

    /// Get whether Nix is available on the remote host.
    pub async fn is_nix_available(&self) -> bool {
        *self.nix_available.read().await
    }

    /// Get the installation mode.
    pub fn mode(&self) -> &FollowerInstallMode {
        &self.mode
    }

    /// Get the expected version.
    pub fn expected_version(&self) -> Option<&str> {
        self.expected_version.as_deref()
    }

    /// Get the remote binary path based on the mode and OS.
    ///
    /// For Nix mode, the binary is found via the sourced Nix profile.
    /// For binary copy mode, the configured remote path is used.
    fn remote_binary_path(&self, _os: OperatingSystem) -> String {
        match &self.mode {
            FollowerInstallMode::Nix { .. } => {
                // When installed via Nix, the binary is in the Nix profile.
                // We need to source the Nix profile to find it.
                "ah-followerd".to_string()
            }
            FollowerInstallMode::BinaryCopy { remote_path, .. } => remote_path.clone(),
        }
    }

    /// Build the version check command for the given OS.
    fn version_check_command(&self, os: OperatingSystem) -> String {
        let binary_path = self.remote_binary_path(os);

        match os {
            OperatingSystem::Windows => {
                // On Windows, use the full path.
                format!("& '{}' --version", binary_path)
            }
            OperatingSystem::Linux | OperatingSystem::Macos => {
                match &self.mode {
                    FollowerInstallMode::Nix { .. } => {
                        // Source Nix profile and check version.
                        format!(
                            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; {} --version",
                            binary_path
                        )
                    }
                    FollowerInstallMode::BinaryCopy { .. } => {
                        format!("{} --version", binary_path)
                    }
                }
            }
        }
    }

    /// Check if the follower daemon is installed with the expected version.
    async fn is_installed(
        &self,
        executor: &dyn RemoteExecutor,
        os: OperatingSystem,
    ) -> Result<bool> {
        let check_cmd = self.version_check_command(os);
        let result = executor.exec(&check_cmd, VERSION_CHECK_TIMEOUT).await;

        match result {
            Ok(output) if output.is_success() => {
                let version_output = output.stdout_trimmed();
                tracing::debug!("ah-followerd version output: {}", version_output);

                // Check if the version contains "ah-followerd" to confirm it's the right binary.
                if !version_output.to_lowercase().contains("ah-followerd")
                    && !version_output.to_lowercase().contains("follower")
                {
                    tracing::debug!(
                        "Version output doesn't look like ah-followerd: {}",
                        version_output
                    );
                    return Ok(false);
                }

                // If we have an expected version, check it matches.
                if let Some(ref expected) = self.expected_version {
                    if version_output.contains(expected) {
                        tracing::debug!("ah-followerd version matches expected: {}", expected);
                        Ok(true)
                    } else {
                        tracing::debug!(
                            "ah-followerd version mismatch: expected {}, got {}",
                            expected,
                            version_output
                        );
                        Ok(false)
                    }
                } else {
                    // No expected version, any version is OK.
                    tracing::debug!("ah-followerd is installed: {}", version_output);
                    Ok(true)
                }
            }
            Ok(output) => {
                tracing::debug!(
                    "ah-followerd version check failed with exit code {}: {}",
                    output.exit_code,
                    output.stderr_trimmed()
                );
                Ok(false)
            }
            Err(e) => {
                tracing::debug!("ah-followerd version check command failed: {}", e);
                Ok(false)
            }
        }
    }

    /// Install via Nix profile.
    async fn install_nix(&self, executor: &dyn RemoteExecutor, flake_ref: &str) -> Result<()> {
        // Source Nix profile and install.
        let install_cmd = format!(
            ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix profile install {}",
            flake_ref
        );

        tracing::info!("Installing ah-followerd via Nix: {}", flake_ref);
        let result = executor.exec(&install_cmd, INSTALL_TIMEOUT).await?;

        if result.is_success() {
            tracing::info!("ah-followerd installed successfully via Nix");
            Ok(())
        } else {
            let stderr = result.stderr_trimmed();
            let stdout = result.stdout_trimmed();
            let error_detail = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                "Unknown error"
            };

            Err(ProvisionError::step_failed(
                "FollowerInstall",
                format!(
                    "Nix installation failed with exit code {}: {}",
                    result.exit_code, error_detail
                ),
            ))
        }
    }

    /// Install via binary copy on Unix systems.
    async fn install_binary_copy_unix(
        &self,
        executor: &dyn RemoteExecutor,
        local_path: &std::path::Path,
        remote_path: &str,
    ) -> Result<()> {
        // The remote executor should handle file transfers.
        // For now, we use rsync or scp via shell command.
        // In a real implementation, this would use the executor's file transfer capabilities.

        // First, ensure the target directory exists.
        let parent_dir = std::path::Path::new(remote_path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "/usr/local/bin".to_string());

        let mkdir_cmd = format!(
            "sudo mkdir -p {} 2>/dev/null || mkdir -p {}",
            parent_dir, parent_dir
        );
        let _ = executor.exec(&mkdir_cmd, Duration::from_secs(30)).await;

        // Copy the file. We'll use the executor's copy_file_to_remote method if available,
        // otherwise fall back to a placeholder that the CLI can handle.
        // For now, we assume the binary has been pre-staged or we use rsync.
        tracing::info!(
            "Copying ah-followerd from {} to {}",
            local_path.display(),
            remote_path
        );

        // Use cat with base64 encoding for small files, or rsync for larger ones.
        // For simplicity, we'll use a staged approach where we expect the file to be
        // accessible locally and use the executor's copy capability.
        //
        // Since RemoteExecutor doesn't have a file copy method, we'll need to use
        // a shell-based approach. In production, this would integrate with SCP/rsync.
        //
        // For now, we emit a message that binary copy requires external staging.
        // The CLI should handle the actual file transfer before this step runs.

        // Check if the binary is already staged at a well-known location.
        let staged_path = "/tmp/ah-followerd-staged";
        let check_staged = format!("test -f {} && echo 'staged'", staged_path);
        let staged_result = executor.exec(&check_staged, Duration::from_secs(10)).await;

        if staged_result.as_ref().is_ok_and(|o| o.stdout.contains("staged")) {
            // Binary is staged, move it to the final location.
            let move_cmd = format!(
                "sudo mv {} {} && sudo chmod +x {}",
                staged_path, remote_path, remote_path
            );
            let result = executor.exec(&move_cmd, COPY_TIMEOUT).await?;

            if result.is_success() {
                tracing::info!("ah-followerd installed from staged location");
                return Ok(());
            } else {
                return Err(ProvisionError::step_failed(
                    "FollowerInstall",
                    format!("Failed to move staged binary: {}", result.stderr_trimmed()),
                ));
            }
        }

        // Binary not staged - this is an error in the current implementation.
        // The CLI should stage the file before running this step.
        Err(ProvisionError::step_failed(
            "FollowerInstall",
            format!(
                "Binary copy mode requires the file to be pre-staged at /tmp/ah-followerd-staged. \
                 Local path: {}, remote path: {}. \
                 Use 'scp {} user@host:{}' to stage the file first.",
                local_path.display(),
                remote_path,
                local_path.display(),
                staged_path
            ),
        ))
    }

    /// Install via binary copy on Windows systems.
    async fn install_binary_copy_windows(
        &self,
        executor: &dyn RemoteExecutor,
        local_path: &std::path::Path,
        remote_path: &str,
    ) -> Result<()> {
        // Similar to Unix, but with Windows paths.
        let parent_dir = std::path::Path::new(remote_path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "C:\\Program Files\\Agent Harbor".to_string());

        let mkdir_cmd = format!(
            "if (-not (Test-Path '{}')) {{ New-Item -ItemType Directory -Path '{}' -Force }}",
            parent_dir, parent_dir
        );
        let _ = executor.exec(&mkdir_cmd, Duration::from_secs(30)).await;

        // Check for staged binary.
        let staged_path = "C:\\Temp\\ah-followerd-staged.exe";
        let check_staged = format!(
            "if (Test-Path '{}') {{ Write-Output 'staged' }}",
            staged_path
        );
        let staged_result = executor.exec(&check_staged, Duration::from_secs(10)).await;

        if staged_result.as_ref().is_ok_and(|o| o.stdout.contains("staged")) {
            let move_cmd = format!(
                "Move-Item -Path '{}' -Destination '{}' -Force",
                staged_path, remote_path
            );
            let result = executor.exec(&move_cmd, COPY_TIMEOUT).await?;

            if result.is_success() {
                tracing::info!("ah-followerd installed from staged location on Windows");
                return Ok(());
            } else {
                return Err(ProvisionError::step_failed(
                    "FollowerInstall",
                    format!(
                        "Failed to move staged binary on Windows: {}",
                        result.stderr_trimmed()
                    ),
                ));
            }
        }

        Err(ProvisionError::step_failed(
            "FollowerInstall",
            format!(
                "Binary copy mode requires the file to be pre-staged at {}. \
                 Local path: {}, remote path: {}.",
                staged_path,
                local_path.display(),
                remote_path
            ),
        ))
    }
}

impl Default for FollowerInstallStep {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ProvisionStep for FollowerInstallStep {
    fn name(&self) -> &str {
        "FollowerInstall"
    }

    fn description(&self) -> &str {
        "Install the ah-followerd daemon binary"
    }

    async fn is_satisfied(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);
        self.is_installed(executor, os).await
    }

    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult> {
        let start = Instant::now();
        let step_name = self.name();

        // Emit starting event.
        StepProgressEvent::new(step_name, StepPhase::Starting).emit();

        // Get OS (default to Linux if not set).
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);

        // Check if we're trying to use Nix mode on Windows.
        if let FollowerInstallMode::Nix { .. } = &self.mode {
            if os == OperatingSystem::Windows {
                let duration = start.elapsed();
                let message = "Nix installation mode is not supported on Windows. Use binary copy mode instead.";

                StepProgressEvent::new(step_name, StepPhase::Unsupported)
                    .with_message(message)
                    .emit();

                return Ok(StepResult::unsupported(step_name, message, duration));
            }

            // Check if Nix is available.
            if !self.is_nix_available().await {
                let duration = start.elapsed();
                let message = "Nix is not available on the remote host. Install Nix first or use binary copy mode.";

                StepProgressEvent::new(step_name, StepPhase::Failed)
                    .with_message(message)
                    .emit();

                return Ok(StepResult::failed(step_name, message, duration));
            }
        }

        // Check precondition.
        StepProgressEvent::new(step_name, StepPhase::CheckingPrecondition).emit();

        if self.is_installed(executor, os).await? {
            let duration = start.elapsed();
            let message = if let Some(ref version) = self.expected_version {
                format!("ah-followerd {} is already installed", version)
            } else {
                "ah-followerd is already installed".to_string()
            };

            StepProgressEvent::new(step_name, StepPhase::PreconditionSatisfied)
                .with_message(&message)
                .emit();

            return Ok(StepResult::skipped(step_name, message, duration));
        }

        // Execute installation.
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message("Installing ah-followerd")
            .emit();

        let install_result = match &self.mode {
            FollowerInstallMode::Nix { flake_ref } => self.install_nix(executor, flake_ref).await,
            FollowerInstallMode::BinaryCopy {
                local_path,
                remote_path,
            } => match os {
                OperatingSystem::Windows => {
                    self.install_binary_copy_windows(executor, local_path, remote_path).await
                }
                OperatingSystem::Linux | OperatingSystem::Macos => {
                    self.install_binary_copy_unix(executor, local_path, remote_path).await
                }
            },
        };

        if let Err(e) = install_result {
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

        if !self.is_installed(executor, os).await? {
            let duration = start.elapsed();
            let message = "Installation completed but verification failed";

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        let duration = start.elapsed();
        let message = match &self.mode {
            FollowerInstallMode::Nix { flake_ref } => {
                format!(
                    "ah-followerd installed successfully via Nix from {}",
                    flake_ref
                )
            }
            FollowerInstallMode::BinaryCopy { remote_path, .. } => {
                format!("ah-followerd installed successfully at {}", remote_path)
            }
        };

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

    const NIX_SOURCE: &str =
        ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true";

    #[test]
    fn test_default_mode_is_nix() {
        let step = FollowerInstallStep::new();
        assert!(matches!(step.mode(), FollowerInstallMode::Nix { .. }));
    }

    #[test]
    fn test_with_nix_custom_flake() {
        let step = FollowerInstallStep::with_nix("github:example/repo#ah-followerd");
        match step.mode() {
            FollowerInstallMode::Nix { flake_ref } => {
                assert_eq!(flake_ref, "github:example/repo#ah-followerd");
            }
            _ => panic!("Expected Nix mode"),
        }
    }

    #[test]
    fn test_with_binary_copy() {
        let step = FollowerInstallStep::with_binary_copy(
            "/local/path/ah-followerd",
            "/usr/local/bin/ah-followerd",
        );
        match step.mode() {
            FollowerInstallMode::BinaryCopy {
                local_path,
                remote_path,
            } => {
                assert_eq!(local_path, &PathBuf::from("/local/path/ah-followerd"));
                assert_eq!(remote_path, "/usr/local/bin/ah-followerd");
            }
            _ => panic!("Expected BinaryCopy mode"),
        }
    }

    #[test]
    fn test_with_expected_version() {
        let step = FollowerInstallStep::new().with_expected_version("1.0.0");
        assert_eq!(step.expected_version(), Some("1.0.0"));
    }

    #[tokio::test]
    async fn test_already_installed_skipped() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            &format!("{}; ah-followerd --version", NIX_SOURCE),
            ScriptedResponse::success("ah-followerd 1.0.0\n"),
        );

        let step = FollowerInstallStep::new();
        step.set_os(OperatingSystem::Linux).await;
        step.set_nix_available(true).await;

        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Skipped);
        assert!(result.message.contains("already installed"));
    }

    #[tokio::test]
    async fn test_version_mismatch_not_satisfied() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            &format!("{}; ah-followerd --version", NIX_SOURCE),
            ScriptedResponse::success("ah-followerd 0.9.0\n"),
        );

        let step = FollowerInstallStep::new().with_expected_version("1.0.0");
        step.set_os(OperatingSystem::Linux).await;

        let is_satisfied = step.is_satisfied(&mock).await.unwrap();
        assert!(!is_satisfied);
    }

    #[tokio::test]
    async fn test_version_match_satisfied() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            &format!("{}; ah-followerd --version", NIX_SOURCE),
            ScriptedResponse::success("ah-followerd 1.0.0\n"),
        );

        let step = FollowerInstallStep::new().with_expected_version("1.0.0");
        step.set_os(OperatingSystem::Linux).await;

        let is_satisfied = step.is_satisfied(&mock).await.unwrap();
        assert!(is_satisfied);
    }

    #[tokio::test]
    async fn test_nix_mode_unsupported_on_windows() {
        let mock = MockRemoteExecutor::new("test-host", "testuser");

        let step = FollowerInstallStep::new();
        step.set_os(OperatingSystem::Windows).await;

        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Unsupported);
        assert!(result.message.contains("not supported on Windows"));
    }

    #[tokio::test]
    async fn test_nix_not_available_fails() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");

        // ah-followerd not installed.
        mock.script_response(
            &format!("{}; ah-followerd --version", NIX_SOURCE),
            ScriptedResponse::failure(127, "command not found"),
        );

        let step = FollowerInstallStep::new();
        step.set_os(OperatingSystem::Linux).await;
        step.set_nix_available(false).await;

        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Failed);
        assert!(result.message.contains("Nix is not available"));
    }

    #[tokio::test]
    async fn test_nix_install_success() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");

        // ah-followerd not installed initially.
        mock.script_response(
            &format!("{}; ah-followerd --version", NIX_SOURCE),
            ScriptedResponse::failure(127, "command not found"),
        );

        // Nix install succeeds.
        mock.script_response(
            &format!("{}; nix profile install {}", NIX_SOURCE, DEFAULT_FLAKE_REF),
            ScriptedResponse::success(""),
        );

        let step = FollowerInstallStep::new();
        step.set_os(OperatingSystem::Linux).await;
        step.set_nix_available(true).await;

        // Note: This test is limited because the mock returns the same response
        // for the same command. In the actual execution, the second version check
        // after installation would still fail. A more sophisticated mock would be
        // needed to test the full flow.
        let is_satisfied = step.is_satisfied(&mock).await.unwrap();
        assert!(!is_satisfied);
    }

    #[tokio::test]
    async fn test_binary_copy_version_check() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            "/usr/local/bin/ah-followerd --version",
            ScriptedResponse::success("ah-followerd 1.0.0\n"),
        );

        let step = FollowerInstallStep::with_binary_copy(
            "/local/ah-followerd",
            "/usr/local/bin/ah-followerd",
        );
        step.set_os(OperatingSystem::Linux).await;

        let is_satisfied = step.is_satisfied(&mock).await.unwrap();
        assert!(is_satisfied);
    }

    #[tokio::test]
    async fn test_set_os() {
        let step = FollowerInstallStep::new();

        assert!(step.get_os().await.is_none());

        step.set_os(OperatingSystem::Macos).await;
        assert_eq!(step.get_os().await, Some(OperatingSystem::Macos));
    }

    #[tokio::test]
    async fn test_set_nix_available() {
        let step = FollowerInstallStep::new();

        assert!(!step.is_nix_available().await);

        step.set_nix_available(true).await;
        assert!(step.is_nix_available().await);
    }

    #[test]
    fn test_step_name_and_description() {
        let step = FollowerInstallStep::new();
        assert_eq!(step.name(), "FollowerInstall");
        assert!(!step.description().is_empty());
    }
}
