// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet enrollment provisioning step.
//!
//! This step enrolls a VM in an Agent Harbor fleet by running the follower
//! daemon in enrollment mode. The enrollment process:
//!
//! 1. Runs `ah-followerd` with fleet enrollment parameters.
//! 2. Captures the JSON enrollment record from the daemon's output.
//! 3. Stores the enrollment record locally for fleet management.
//!
//! # Enrollment Command
//!
//! ```bash
//! ah-followerd --fleet <name> --name <vm-name> --os <os> --tag <tags>
//! ```
//!
//! # Precondition Check
//!
//! The step checks if an enrollment record for this host already exists in
//! the local enrollment records directory. If it does, the step is skipped.
//!
//! # Enrollment Record
//!
//! The enrollment record is a JSON file containing:
//!
//! - `host_name`: Name of the enrolled host.
//! - `fleet_name`: Name of the fleet.
//! - `enrolled_at`: ISO 8601 timestamp of enrollment.
//! - `os`: Operating system of the host.
//! - `tags`: List of tags associated with the host.
//!
//! # References
//!
//! - JSON Lines format: <https://jsonlines.org/>

use crate::error::{ProvisionError, Result};
use crate::step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult};
use ah_domain_types::OperatingSystem;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Default directory for storing enrollment records.
pub const DEFAULT_ENROLLMENT_DIR: &str = "./.agents/enrollments";

/// Timeout for enrollment operations.
const ENROLLMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// Timeout for precondition checks.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Enrollment record for a fleet member.
///
/// This record is captured during enrollment and stored locally for
/// fleet management purposes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollmentRecord {
    /// Name of the enrolled host.
    pub host_name: String,
    /// Name of the fleet this host is enrolled in.
    pub fleet_name: String,
    /// Timestamp when the host was enrolled (ISO 8601 format).
    pub enrolled_at: DateTime<Utc>,
    /// Operating system of the enrolled host.
    pub os: OperatingSystem,
    /// Tags associated with this host.
    pub tags: Vec<String>,
    /// Remote host address (hostname or IP).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<String>,
}

impl EnrollmentRecord {
    /// Create a new enrollment record.
    pub fn new(
        host_name: impl Into<String>,
        fleet_name: impl Into<String>,
        os: OperatingSystem,
        tags: Vec<String>,
    ) -> Self {
        Self {
            host_name: host_name.into(),
            fleet_name: fleet_name.into(),
            enrolled_at: Utc::now(),
            os,
            tags,
            remote_host: None,
        }
    }

    /// Set the remote host address.
    pub fn with_remote_host(mut self, host: impl Into<String>) -> Self {
        self.remote_host = Some(host.into());
        self
    }

    /// Get the filename for this enrollment record.
    ///
    /// The filename is derived from the host name with spaces and special
    /// characters replaced by underscores.
    pub fn filename(&self) -> String {
        let sanitized: String = self
            .host_name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' })
            .collect();
        format!("{}.json", sanitized)
    }

    /// Load an enrollment record from a file.
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            ProvisionError::step_failed(
                "FleetEnroll",
                format!("Failed to read enrollment record: {}", e),
            )
        })?;

        serde_json::from_str(&content).map_err(|e| {
            ProvisionError::step_failed(
                "FleetEnroll",
                format!("Failed to parse enrollment record: {}", e),
            )
        })
    }

    /// Save this enrollment record to a file.
    pub fn save(&self, dir: &std::path::Path) -> Result<PathBuf> {
        // Ensure the directory exists.
        std::fs::create_dir_all(dir).map_err(|e| {
            ProvisionError::step_failed(
                "FleetEnroll",
                format!("Failed to create enrollment directory: {}", e),
            )
        })?;

        let path = dir.join(self.filename());
        let content = serde_json::to_string_pretty(self).map_err(|e| {
            ProvisionError::step_failed(
                "FleetEnroll",
                format!("Failed to serialize enrollment record: {}", e),
            )
        })?;

        std::fs::write(&path, content).map_err(|e| {
            ProvisionError::step_failed(
                "FleetEnroll",
                format!("Failed to write enrollment record: {}", e),
            )
        })?;

        Ok(path)
    }
}

/// Fleet enrollment provisioning step.
///
/// Enrolls the remote VM in an Agent Harbor fleet by running the follower
/// daemon and capturing the enrollment record.
pub struct FleetEnrollStep {
    /// Name of the fleet to enroll in.
    fleet_name: String,
    /// Name to use for this host in the fleet.
    host_name: String,
    /// Tags to associate with this host.
    tags: Vec<String>,
    /// Directory to store enrollment records locally.
    enrollment_dir: PathBuf,
    /// Operating system of the target host.
    os: Arc<RwLock<Option<OperatingSystem>>>,
    /// Remote host address (for record keeping).
    remote_host: Arc<RwLock<Option<String>>>,
    /// Cached enrollment record (populated after successful enrollment).
    enrollment_record: Arc<RwLock<Option<EnrollmentRecord>>>,
}

impl FleetEnrollStep {
    /// Create a new fleet enrollment step.
    pub fn new(
        fleet_name: impl Into<String>,
        host_name: impl Into<String>,
        tags: Vec<String>,
    ) -> Self {
        Self {
            fleet_name: fleet_name.into(),
            host_name: host_name.into(),
            tags,
            enrollment_dir: PathBuf::from(DEFAULT_ENROLLMENT_DIR),
            os: Arc::new(RwLock::new(None)),
            remote_host: Arc::new(RwLock::new(None)),
            enrollment_record: Arc::new(RwLock::new(None)),
        }
    }

    /// Set a custom enrollment directory.
    pub fn with_enrollment_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.enrollment_dir = dir.into();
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

    /// Set the remote host address.
    pub async fn set_remote_host(&self, host: impl Into<String>) {
        *self.remote_host.write().await = Some(host.into());
    }

    /// Get the remote host address.
    pub async fn get_remote_host(&self) -> Option<String> {
        self.remote_host.read().await.clone()
    }

    /// Get the fleet name.
    pub fn fleet_name(&self) -> &str {
        &self.fleet_name
    }

    /// Get the host name.
    pub fn host_name(&self) -> &str {
        &self.host_name
    }

    /// Get the tags.
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Get the enrollment directory.
    pub fn enrollment_dir(&self) -> &PathBuf {
        &self.enrollment_dir
    }

    /// Get the enrollment record after successful enrollment.
    pub async fn enrollment_record(&self) -> Option<EnrollmentRecord> {
        self.enrollment_record.read().await.clone()
    }

    /// Get the local path where the enrollment record would be stored.
    fn enrollment_record_path(&self) -> PathBuf {
        let sanitized: String = self
            .host_name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' })
            .collect();
        self.enrollment_dir.join(format!("{}.json", sanitized))
    }

    /// Check if an enrollment record already exists locally.
    fn has_local_enrollment_record(&self) -> bool {
        self.enrollment_record_path().exists()
    }

    /// Load the existing enrollment record from disk.
    fn load_existing_record(&self) -> Option<EnrollmentRecord> {
        let path = self.enrollment_record_path();
        if path.exists() {
            EnrollmentRecord::load(&path).ok()
        } else {
            None
        }
    }

    /// Build the enrollment command for the remote host.
    fn enrollment_command(&self, os: OperatingSystem) -> String {
        let os_str = match os {
            OperatingSystem::Linux => "linux",
            OperatingSystem::Macos => "macos",
            OperatingSystem::Windows => "windows",
        };

        let tags_args: String = self
            .tags
            .iter()
            .map(|t| format!(" --tag \"{}\"", t.replace('"', "\\\"")))
            .collect();

        match os {
            OperatingSystem::Windows => {
                format!(
                    "ah-followerd enroll --fleet \"{}\" --name \"{}\" --os {}{}",
                    self.fleet_name.replace('"', "\\\""),
                    self.host_name.replace('"', "\\\""),
                    os_str,
                    tags_args
                )
            }
            OperatingSystem::Linux | OperatingSystem::Macos => {
                // Source Nix profile to find the binary if installed via Nix.
                format!(
                    ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; \
                     ah-followerd enroll --fleet '{}' --name '{}' --os {}{}",
                    self.fleet_name.replace('\'', "'\\''"),
                    self.host_name.replace('\'', "'\\''"),
                    os_str,
                    tags_args.replace('"', "'")
                )
            }
        }
    }

    /// Check if the remote host is already enrolled in the fleet.
    async fn is_enrolled_remotely(
        &self,
        executor: &dyn RemoteExecutor,
        os: OperatingSystem,
    ) -> Result<bool> {
        // Check if the follower daemon reports enrollment status.
        let check_cmd = match os {
            OperatingSystem::Windows => {
                format!(
                    "ah-followerd status --fleet \"{}\" --name \"{}\"",
                    self.fleet_name, self.host_name
                )
            }
            OperatingSystem::Linux | OperatingSystem::Macos => {
                format!(
                    ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; \
                     ah-followerd status --fleet '{}' --name '{}'",
                    self.fleet_name, self.host_name
                )
            }
        };

        let result = executor.exec(&check_cmd, CHECK_TIMEOUT).await;

        match result {
            Ok(output) if output.is_success() => {
                // Parse the output to check enrollment status.
                let stdout = output.stdout_trimmed();
                if stdout.contains("enrolled") || stdout.contains("active") {
                    tracing::debug!("Host {} is already enrolled in fleet {}", self.host_name, self.fleet_name);
                    Ok(true)
                } else {
                    tracing::debug!("Host {} is not enrolled: {}", self.host_name, stdout);
                    Ok(false)
                }
            }
            Ok(output) => {
                // Non-zero exit likely means not enrolled.
                tracing::debug!(
                    "Status check returned non-zero ({}): {}",
                    output.exit_code,
                    output.stderr_trimmed()
                );
                Ok(false)
            }
            Err(e) => {
                // Command failed - might not be enrolled or binary not found.
                tracing::debug!("Status check failed: {}", e);
                Ok(false)
            }
        }
    }

    /// Enroll the remote host in the fleet.
    async fn enroll(
        &self,
        executor: &dyn RemoteExecutor,
        os: OperatingSystem,
    ) -> Result<EnrollmentRecord> {
        let cmd = self.enrollment_command(os);
        tracing::info!("Enrolling host {} in fleet {}", self.host_name, self.fleet_name);

        let result = executor.exec(&cmd, ENROLLMENT_TIMEOUT).await?;

        if result.is_success() {
            let stdout = result.stdout_trimmed();
            tracing::debug!("Enrollment output: {}", stdout);

            // Try to parse the output as JSON enrollment record.
            // The daemon should output JSON when enrollment succeeds.
            let record: EnrollmentRecord = if let Ok(parsed) = serde_json::from_str(stdout) {
                parsed
            } else {
                // If not JSON, create a record based on our inputs.
                tracing::debug!(
                    "Enrollment output was not JSON, creating record from inputs"
                );
                let mut record = EnrollmentRecord::new(
                    &self.host_name,
                    &self.fleet_name,
                    os,
                    self.tags.clone(),
                );
                if let Some(host) = self.get_remote_host().await {
                    record = record.with_remote_host(host);
                }
                record
            };

            Ok(record)
        } else {
            let stderr = result.stderr_trimmed();
            let stdout = result.stdout_trimmed();
            let error_msg = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                "Unknown error"
            };

            Err(ProvisionError::step_failed(
                "FleetEnroll",
                format!(
                    "Enrollment failed with exit code {}: {}",
                    result.exit_code, error_msg
                ),
            ))
        }
    }
}

#[async_trait]
impl ProvisionStep for FleetEnrollStep {
    fn name(&self) -> &str {
        "FleetEnroll"
    }

    fn description(&self) -> &str {
        "Enroll the VM in the Agent Harbor fleet"
    }

    async fn is_satisfied(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        // First check if we have a local enrollment record.
        if self.has_local_enrollment_record() {
            if let Some(record) = self.load_existing_record() {
                // Verify it's for the same fleet and host.
                if record.fleet_name == self.fleet_name && record.host_name == self.host_name {
                    tracing::debug!(
                        "Found existing enrollment record for {} in {}",
                        self.host_name,
                        self.fleet_name
                    );
                    return Ok(true);
                }
            }
        }

        // Also check remote enrollment status.
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);
        self.is_enrolled_remotely(executor, os).await
    }

    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult> {
        let start = Instant::now();
        let step_name = self.name();

        // Emit starting event.
        StepProgressEvent::new(step_name, StepPhase::Starting).emit();

        // Get OS (default to Linux if not set).
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);

        // Check precondition.
        StepProgressEvent::new(step_name, StepPhase::CheckingPrecondition).emit();

        // Check local record first.
        if self.has_local_enrollment_record() {
            if let Some(record) = self.load_existing_record() {
                if record.fleet_name == self.fleet_name && record.host_name == self.host_name {
                    let duration = start.elapsed();
                    let message = format!(
                        "Host {} is already enrolled in fleet {} (enrolled at {})",
                        self.host_name, self.fleet_name, record.enrolled_at
                    );

                    // Store the record for retrieval.
                    *self.enrollment_record.write().await = Some(record);

                    StepProgressEvent::new(step_name, StepPhase::PreconditionSatisfied)
                        .with_message(&message)
                        .emit();

                    return Ok(StepResult::skipped(step_name, message, duration));
                }
            }
        }

        // Check remote enrollment.
        if self.is_enrolled_remotely(executor, os).await? {
            // Create a record from what we know.
            let mut record = EnrollmentRecord::new(
                &self.host_name,
                &self.fleet_name,
                os,
                self.tags.clone(),
            );
            if let Some(host) = self.get_remote_host().await {
                record = record.with_remote_host(host);
            }

            // Save it locally.
            let path = record.save(&self.enrollment_dir)?;
            tracing::info!("Created enrollment record at {}", path.display());

            *self.enrollment_record.write().await = Some(record);

            let duration = start.elapsed();
            let message = format!(
                "Host {} was already enrolled in fleet {}, record saved locally",
                self.host_name, self.fleet_name
            );

            StepProgressEvent::new(step_name, StepPhase::PreconditionSatisfied)
                .with_message(&message)
                .emit();

            return Ok(StepResult::skipped(step_name, message, duration));
        }

        // Execute enrollment.
        StepProgressEvent::new(step_name, StepPhase::Executing)
            .with_message(format!(
                "Enrolling {} in fleet {}",
                self.host_name, self.fleet_name
            ))
            .emit();

        let record = match self.enroll(executor, os).await {
            Ok(mut r) => {
                // Ensure remote host is set.
                if r.remote_host.is_none() {
                    if let Some(host) = self.get_remote_host().await {
                        r = r.with_remote_host(host);
                    }
                }
                r
            }
            Err(e) => {
                let duration = start.elapsed();
                let message = format!("Enrollment failed: {}", e);

                StepProgressEvent::new(step_name, StepPhase::Failed)
                    .with_message(&message)
                    .emit();

                return Ok(StepResult::failed(step_name, message, duration));
            }
        };

        // Save the enrollment record locally.
        let record_path = match record.save(&self.enrollment_dir) {
            Ok(path) => {
                tracing::info!("Saved enrollment record to {}", path.display());
                path
            }
            Err(e) => {
                let duration = start.elapsed();
                let message = format!("Enrollment succeeded but failed to save record: {}", e);

                StepProgressEvent::new(step_name, StepPhase::Failed)
                    .with_message(&message)
                    .emit();

                return Ok(StepResult::failed(step_name, message, duration));
            }
        };

        // Store the record for retrieval.
        *self.enrollment_record.write().await = Some(record.clone());

        let duration = start.elapsed();
        let message = format!(
            "Host {} enrolled in fleet {}, record saved to {}",
            self.host_name,
            self.fleet_name,
            record_path.display()
        );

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
    use tempfile::TempDir;

    const NIX_SOURCE: &str = ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true";

    #[test]
    fn test_enrollment_record_new() {
        let record = EnrollmentRecord::new(
            "test-host",
            "dev-fleet",
            OperatingSystem::Linux,
            vec!["arch=x86_64".to_string(), "env=dev".to_string()],
        );

        assert_eq!(record.host_name, "test-host");
        assert_eq!(record.fleet_name, "dev-fleet");
        assert_eq!(record.os, OperatingSystem::Linux);
        assert_eq!(record.tags.len(), 2);
        assert!(record.remote_host.is_none());
    }

    #[test]
    fn test_enrollment_record_with_remote_host() {
        let record = EnrollmentRecord::new(
            "test-host",
            "dev-fleet",
            OperatingSystem::Linux,
            vec![],
        )
        .with_remote_host("192.168.1.100");

        assert_eq!(record.remote_host, Some("192.168.1.100".to_string()));
    }

    #[test]
    fn test_enrollment_record_filename() {
        let record = EnrollmentRecord::new(
            "my-test-host",
            "fleet",
            OperatingSystem::Linux,
            vec![],
        );
        assert_eq!(record.filename(), "my-test-host.json");

        let record2 = EnrollmentRecord::new(
            "host with spaces",
            "fleet",
            OperatingSystem::Linux,
            vec![],
        );
        assert_eq!(record2.filename(), "host_with_spaces.json");
    }

    #[test]
    fn test_enrollment_record_save_and_load() {
        let temp_dir = TempDir::new().unwrap();
        let record = EnrollmentRecord::new(
            "test-host",
            "dev-fleet",
            OperatingSystem::Linux,
            vec!["tag1".to_string()],
        );

        let path = record.save(temp_dir.path()).unwrap();
        assert!(path.exists());

        let loaded = EnrollmentRecord::load(&path).unwrap();
        assert_eq!(loaded.host_name, "test-host");
        assert_eq!(loaded.fleet_name, "dev-fleet");
        assert_eq!(loaded.tags.len(), 1);
    }

    #[test]
    fn test_enrollment_record_serialization() {
        let record = EnrollmentRecord::new(
            "test-host",
            "dev-fleet",
            OperatingSystem::Linux,
            vec!["tag1".to_string()],
        );

        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains("test-host"));
        assert!(json.contains("dev-fleet"));

        let deserialized: EnrollmentRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.host_name, record.host_name);
    }

    #[test]
    fn test_fleet_enroll_step_new() {
        let step = FleetEnrollStep::new(
            "dev-fleet",
            "test-host",
            vec!["arch=x86_64".to_string()],
        );

        assert_eq!(step.fleet_name(), "dev-fleet");
        assert_eq!(step.host_name(), "test-host");
        assert_eq!(step.tags().len(), 1);
    }

    #[test]
    fn test_fleet_enroll_step_with_enrollment_dir() {
        let step = FleetEnrollStep::new("fleet", "host", vec![])
            .with_enrollment_dir("/custom/path");

        assert_eq!(step.enrollment_dir(), &PathBuf::from("/custom/path"));
    }

    #[test]
    fn test_enrollment_command_linux() {
        let step = FleetEnrollStep::new(
            "dev-fleet",
            "test-host",
            vec!["arch=x86_64".to_string()],
        );

        let cmd = step.enrollment_command(OperatingSystem::Linux);
        assert!(cmd.contains(NIX_SOURCE));
        assert!(cmd.contains("ah-followerd enroll"));
        assert!(cmd.contains("--fleet 'dev-fleet'"));
        assert!(cmd.contains("--name 'test-host'"));
        assert!(cmd.contains("--os linux"));
        assert!(cmd.contains("--tag"));
    }

    #[test]
    fn test_enrollment_command_windows() {
        let step = FleetEnrollStep::new(
            "dev-fleet",
            "test-host",
            vec!["arch=x86_64".to_string()],
        );

        let cmd = step.enrollment_command(OperatingSystem::Windows);
        assert!(!cmd.contains(NIX_SOURCE));
        assert!(cmd.contains("ah-followerd enroll"));
        assert!(cmd.contains("--fleet \"dev-fleet\""));
        assert!(cmd.contains("--os windows"));
    }

    #[tokio::test]
    async fn test_has_local_enrollment_record() {
        let temp_dir = TempDir::new().unwrap();
        let step = FleetEnrollStep::new("dev-fleet", "test-host", vec![])
            .with_enrollment_dir(temp_dir.path());

        // Initially no record.
        assert!(!step.has_local_enrollment_record());

        // Create a record.
        let record = EnrollmentRecord::new(
            "test-host",
            "dev-fleet",
            OperatingSystem::Linux,
            vec![],
        );
        record.save(temp_dir.path()).unwrap();

        // Now record exists.
        assert!(step.has_local_enrollment_record());
    }

    #[tokio::test]
    async fn test_is_satisfied_with_local_record() {
        let temp_dir = TempDir::new().unwrap();
        let step = FleetEnrollStep::new("dev-fleet", "test-host", vec![])
            .with_enrollment_dir(temp_dir.path());

        // Create a matching record.
        let record = EnrollmentRecord::new(
            "test-host",
            "dev-fleet",
            OperatingSystem::Linux,
            vec![],
        );
        record.save(temp_dir.path()).unwrap();

        let mock = MockRemoteExecutor::new("test-host", "testuser");
        assert!(step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_is_satisfied_mismatched_fleet() {
        let temp_dir = TempDir::new().unwrap();
        let step = FleetEnrollStep::new("dev-fleet", "test-host", vec![])
            .with_enrollment_dir(temp_dir.path());

        // Create a record for a different fleet.
        let record = EnrollmentRecord::new(
            "test-host",
            "other-fleet",
            OperatingSystem::Linux,
            vec![],
        );
        record.save(temp_dir.path()).unwrap();

        let mut mock = MockRemoteExecutor::new("test-host", "testuser");
        // Status check returns not enrolled.
        mock.script_response(
            &format!(
                "{}; ah-followerd status --fleet 'dev-fleet' --name 'test-host'",
                NIX_SOURCE
            ),
            ScriptedResponse::failure(1, "not enrolled"),
        );

        // Should not be satisfied because the fleet doesn't match.
        assert!(!step.is_satisfied(&mock).await.unwrap());
    }

    #[tokio::test]
    async fn test_execute_already_enrolled_local() {
        let temp_dir = TempDir::new().unwrap();
        let step = FleetEnrollStep::new("dev-fleet", "test-host", vec![])
            .with_enrollment_dir(temp_dir.path());
        step.set_os(OperatingSystem::Linux).await;

        // Create a matching record.
        let record = EnrollmentRecord::new(
            "test-host",
            "dev-fleet",
            OperatingSystem::Linux,
            vec![],
        );
        record.save(temp_dir.path()).unwrap();

        let mock = MockRemoteExecutor::new("test-host", "testuser");
        let result = step.execute(&mock).await.unwrap();

        assert_eq!(result.status, crate::step::StepStatus::Skipped);
        assert!(result.message.contains("already enrolled"));
    }

    #[tokio::test]
    async fn test_set_os() {
        let step = FleetEnrollStep::new("fleet", "host", vec![]);

        assert!(step.get_os().await.is_none());

        step.set_os(OperatingSystem::Macos).await;
        assert_eq!(step.get_os().await, Some(OperatingSystem::Macos));
    }

    #[tokio::test]
    async fn test_set_remote_host() {
        let step = FleetEnrollStep::new("fleet", "host", vec![]);

        assert!(step.get_remote_host().await.is_none());

        step.set_remote_host("192.168.1.100").await;
        assert_eq!(
            step.get_remote_host().await,
            Some("192.168.1.100".to_string())
        );
    }

    #[test]
    fn test_step_name_and_description() {
        let step = FleetEnrollStep::new("fleet", "host", vec![]);
        assert_eq!(step.name(), "FleetEnroll");
        assert!(!step.description().is_empty());
    }
}
