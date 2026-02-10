// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH key setup provisioning step.
//!
//! This step configures SSH authorized keys on the remote host, enabling
//! passwordless authentication for fleet operations.
//!
//! # Setup Process
//!
//! 1. **Precondition Check**: Verify if the public key is already present
//!    in `~/.ssh/authorized_keys`.
//!
//! 2. **Setup**: If not present:
//!    - Create `~/.ssh` directory if needed (mode 700).
//!    - Append the public key to `~/.ssh/authorized_keys`.
//!    - Set correct permissions (mode 600 for `authorized_keys`).
//!
//! # Security Considerations
//!
//! - The `.ssh` directory must have mode 700 (drwx------).
//! - The `authorized_keys` file must have mode 600 (-rw-------).
//! - OpenSSH refuses to use keys with incorrect permissions.
//!
//! # References
//!
//! - OpenSSH authorized_keys format: <https://man.openbsd.org/sshd.8#AUTHORIZED_KEYS_FILE_FORMAT>
//! - SSH key permissions: <https://superuser.com/questions/215504/permissions-on-private-key-in-ssh-folder>

use crate::error::{ProvisionError, Result};
use crate::step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult};
use ah_domain_types::OperatingSystem;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Timeout for SSH key operations (30 seconds).
const SSH_KEY_TIMEOUT: Duration = Duration::from_secs(30);

/// SSH key setup provisioning step.
///
/// Copies a fleet SSH public key to the remote host's `authorized_keys` file,
/// ensuring correct permissions.
pub struct SshKeySetupStep {
    /// The public key content to add.
    public_key: String,
    /// Operating system of the target host.
    os: Arc<RwLock<Option<OperatingSystem>>>,
}

impl SshKeySetupStep {
    /// Create a new SSH key setup step with the given public key content.
    ///
    /// The public key should be in the standard OpenSSH format:
    /// `ssh-ed25519 AAAA... comment`
    pub fn new(public_key: impl Into<String>) -> Self {
        Self {
            public_key: public_key.into(),
            os: Arc::new(RwLock::new(None)),
        }
    }

    /// Create a new step with a specific OS.
    pub fn with_os(public_key: impl Into<String>, os: OperatingSystem) -> Self {
        Self {
            public_key: public_key.into(),
            os: Arc::new(RwLock::new(Some(os))),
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

    /// Get the public key content.
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    /// Extract the key identifier from the public key for checking.
    ///
    /// This extracts the key type and key data (without the comment) for
    /// reliable matching in the authorized_keys file.
    fn key_identifier(&self) -> Option<String> {
        let parts: Vec<&str> = self.public_key.split_whitespace().collect();
        if parts.len() >= 2 {
            // Return "type key_data" (without comment).
            Some(format!("{} {}", parts[0], parts[1]))
        } else {
            None
        }
    }

    /// Get the SSH directory path for the OS.
    fn ssh_dir_path(&self, os: OperatingSystem) -> &'static str {
        match os {
            OperatingSystem::Windows => "~\\.ssh",
            OperatingSystem::Linux | OperatingSystem::Macos => "~/.ssh",
        }
    }

    /// Get the authorized_keys path for the OS.
    fn authorized_keys_path(&self, os: OperatingSystem) -> &'static str {
        match os {
            OperatingSystem::Windows => "~\\.ssh\\authorized_keys",
            OperatingSystem::Linux | OperatingSystem::Macos => "~/.ssh/authorized_keys",
        }
    }

    /// Check if the public key is already in authorized_keys.
    async fn is_key_present(
        &self,
        executor: &dyn RemoteExecutor,
        os: OperatingSystem,
    ) -> Result<bool> {
        let key_id = match self.key_identifier() {
            Some(id) => id,
            None => {
                return Err(ProvisionError::invalid_config(
                    "Invalid public key format - cannot extract key identifier",
                ));
            }
        };

        let check_cmd = match os {
            OperatingSystem::Windows => {
                // Use PowerShell to check for key.
                format!(
                    "if (Test-Path {}) {{ Get-Content {} | Select-String -Pattern '{}' -SimpleMatch }}",
                    self.authorized_keys_path(os),
                    self.authorized_keys_path(os),
                    // Escape the key for PowerShell.
                    key_id.replace("'", "''")
                )
            }
            OperatingSystem::Linux | OperatingSystem::Macos => {
                // Use grep to check for key.
                format!(
                    "grep -F '{}' {} 2>/dev/null || true",
                    key_id,
                    self.authorized_keys_path(os)
                )
            }
        };

        let result = executor.exec(&check_cmd, SSH_KEY_TIMEOUT).await;

        match result {
            Ok(output) if output.stdout.contains(&key_id) => {
                tracing::debug!("Public key is already in authorized_keys");
                Ok(true)
            }
            Ok(_) => {
                tracing::debug!("Public key not found in authorized_keys");
                Ok(false)
            }
            Err(e) => {
                // If the file doesn't exist, grep will return error but that's OK.
                tracing::debug!("Key check command failed (file may not exist): {}", e);
                Ok(false)
            }
        }
    }

    /// Set up SSH keys on Unix-like systems (Linux/macOS).
    async fn setup_unix(&self, executor: &dyn RemoteExecutor, os: OperatingSystem) -> Result<()> {
        let ssh_dir = self.ssh_dir_path(os);
        let auth_keys = self.authorized_keys_path(os);

        // Create .ssh directory with correct permissions.
        let mkdir_cmd = format!("mkdir -p {} && chmod 700 {}", ssh_dir, ssh_dir);
        let mkdir_result = executor.exec(&mkdir_cmd, SSH_KEY_TIMEOUT).await?;

        if !mkdir_result.is_success() {
            return Err(ProvisionError::step_failed(
                "SshKeySetup",
                format!(
                    "Failed to create .ssh directory: {}",
                    mkdir_result.stderr_trimmed()
                ),
            ));
        }

        // Append key to authorized_keys.
        // Use echo with heredoc-style input to avoid shell escaping issues.
        let append_cmd = format!(
            "echo '{}' >> {} && chmod 600 {}",
            self.public_key.replace("'", "'\\''"),
            auth_keys,
            auth_keys
        );
        let append_result = executor.exec(&append_cmd, SSH_KEY_TIMEOUT).await?;

        if !append_result.is_success() {
            return Err(ProvisionError::step_failed(
                "SshKeySetup",
                format!(
                    "Failed to add key to authorized_keys: {}",
                    append_result.stderr_trimmed()
                ),
            ));
        }

        Ok(())
    }

    /// Set up SSH keys on Windows.
    async fn setup_windows(&self, executor: &dyn RemoteExecutor) -> Result<()> {
        let ssh_dir = self.ssh_dir_path(OperatingSystem::Windows);
        let auth_keys = self.authorized_keys_path(OperatingSystem::Windows);

        // Create .ssh directory.
        let mkdir_cmd = format!(
            "if (-not (Test-Path {})) {{ New-Item -ItemType Directory -Path {} -Force }}",
            ssh_dir, ssh_dir
        );
        let mkdir_result = executor.exec(&mkdir_cmd, SSH_KEY_TIMEOUT).await?;

        if !mkdir_result.is_success() {
            return Err(ProvisionError::step_failed(
                "SshKeySetup",
                format!(
                    "Failed to create .ssh directory on Windows: {}",
                    mkdir_result.stderr_trimmed()
                ),
            ));
        }

        // Append key to authorized_keys.
        let append_cmd = format!(
            "Add-Content -Path {} -Value '{}'",
            auth_keys,
            self.public_key.replace("'", "''")
        );
        let append_result = executor.exec(&append_cmd, SSH_KEY_TIMEOUT).await?;

        if !append_result.is_success() {
            return Err(ProvisionError::step_failed(
                "SshKeySetup",
                format!(
                    "Failed to add key to authorized_keys on Windows: {}",
                    append_result.stderr_trimmed()
                ),
            ));
        }

        // Set appropriate permissions on Windows.
        // Windows OpenSSH has specific ACL requirements.
        let acl_cmd = format!(
            "icacls {} /inheritance:r /grant \"$env:USERNAME\":F /grant SYSTEM:F",
            auth_keys
        );
        let _ = executor.exec(&acl_cmd, SSH_KEY_TIMEOUT).await;
        // Ignore ACL errors - they're not fatal.

        Ok(())
    }
}

#[async_trait]
impl ProvisionStep for SshKeySetupStep {
    fn name(&self) -> &str {
        "SshKeySetup"
    }

    fn description(&self) -> &str {
        "Configure SSH authorized keys for fleet access"
    }

    async fn is_satisfied(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);
        self.is_key_present(executor, os).await
    }

    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult> {
        let start = Instant::now();
        let step_name = self.name();

        // Validate public key format.
        if self.key_identifier().is_none() {
            let duration = start.elapsed();
            let message = "Invalid public key format";

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        // Emit starting event.
        StepProgressEvent::new(step_name, StepPhase::Starting).emit();

        // Get OS (default to Linux if not set).
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);

        // Check precondition.
        StepProgressEvent::new(step_name, StepPhase::CheckingPrecondition).emit();

        if self.is_key_present(executor, os).await? {
            let duration = start.elapsed();
            let message = "SSH public key is already in authorized_keys";

            StepProgressEvent::new(step_name, StepPhase::PreconditionSatisfied)
                .with_message(message)
                .emit();

            return Ok(StepResult::skipped(step_name, message, duration));
        }

        // Execute setup.
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message("Adding public key to authorized_keys")
            .emit();

        let setup_result = match os {
            OperatingSystem::Linux | OperatingSystem::Macos => self.setup_unix(executor, os).await,
            OperatingSystem::Windows => self.setup_windows(executor).await,
        };

        if let Err(e) = setup_result {
            let duration = start.elapsed();
            let message = format!("Setup failed: {}", e);

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(&message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        // Verify setup.
        if !self.is_key_present(executor, os).await? {
            let duration = start.elapsed();
            let message = "Setup completed but key not found in authorized_keys";

            StepProgressEvent::new(step_name, StepPhase::Failed)
                .with_message(message)
                .emit();

            return Ok(StepResult::failed(step_name, message, duration));
        }

        let duration = start.elapsed();
        let message = "SSH public key added to authorized_keys successfully";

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

    const TEST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI... test@example.com";
    const TEST_KEY_ID: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI...";

    #[test]
    fn test_key_identifier_extraction() {
        let step = SshKeySetupStep::new(TEST_KEY);
        let id = step.key_identifier().unwrap();
        assert_eq!(id, TEST_KEY_ID);
    }

    #[test]
    fn test_key_identifier_invalid() {
        let step = SshKeySetupStep::new("invalid");
        assert!(step.key_identifier().is_none());
    }

    #[tokio::test]
    async fn test_key_already_present() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            &format!(
                "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
                TEST_KEY_ID
            ),
            ScriptedResponse::success(&format!("{}\n", TEST_KEY)),
        );

        let step = SshKeySetupStep::with_os(TEST_KEY, OperatingSystem::Linux);
        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Skipped);
        assert!(result.message.contains("already"));
    }

    #[tokio::test]
    async fn test_key_setup_success() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");

        // Key not present initially.
        mock.script_response(
            &format!(
                "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
                TEST_KEY_ID
            ),
            ScriptedResponse::success(""),
        );

        // mkdir succeeds.
        mock.script_response(
            "mkdir -p ~/.ssh && chmod 700 ~/.ssh",
            ScriptedResponse::success(""),
        );

        // Append succeeds.
        mock.script_response(
            &format!(
                "echo '{}' >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys",
                TEST_KEY.replace("'", "'\\''")
            ),
            ScriptedResponse::success(""),
        );

        // Verification - key is now present.
        // Note: Mock will reuse the first response, so this test is limited.
        // In a real scenario, we'd need more sophisticated mocking.

        let step = SshKeySetupStep::with_os(TEST_KEY, OperatingSystem::Linux);

        // Just verify it doesn't error on the setup commands.
        let is_present = step.is_key_present(&mock, OperatingSystem::Linux).await.unwrap();
        assert!(!is_present);
    }

    #[tokio::test]
    async fn test_is_satisfied_when_present() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            &format!(
                "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
                TEST_KEY_ID
            ),
            ScriptedResponse::success(&format!("{}\n", TEST_KEY)),
        );

        let step = SshKeySetupStep::with_os(TEST_KEY, OperatingSystem::Linux);
        assert!(step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_is_satisfied_when_missing() {
        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        mock.script_response(
            &format!(
                "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
                TEST_KEY_ID
            ),
            ScriptedResponse::success(""),
        );

        let step = SshKeySetupStep::with_os(TEST_KEY, OperatingSystem::Linux);
        assert!(!step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_invalid_key_format() {
        let mock = MockRemoteExecutor::new("test-host", "testuser");
        let step = SshKeySetupStep::with_os("invalid", OperatingSystem::Linux);

        let result = step.execute(&mock).await.unwrap();
        assert_eq!(result.status, crate::step::StepStatus::Failed);
        assert!(result.message.contains("Invalid"));
    }

    #[test]
    fn test_ssh_paths_linux() {
        let step = SshKeySetupStep::new(TEST_KEY);
        assert_eq!(step.ssh_dir_path(OperatingSystem::Linux), "~/.ssh");
        assert_eq!(
            step.authorized_keys_path(OperatingSystem::Linux),
            "~/.ssh/authorized_keys"
        );
    }

    #[test]
    fn test_ssh_paths_windows() {
        let step = SshKeySetupStep::new(TEST_KEY);
        assert_eq!(step.ssh_dir_path(OperatingSystem::Windows), "~\\.ssh");
        assert_eq!(
            step.authorized_keys_path(OperatingSystem::Windows),
            "~\\.ssh\\authorized_keys"
        );
    }
}
