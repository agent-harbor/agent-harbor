// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mutagen project lifecycle management.
//!
//! This module provides the [`MutagenProject`] struct which manages the lifecycle
//! of a Mutagen sync project, including starting, stopping, flushing, and
//! querying status of sync sessions.
//!
//! # Lifecycle
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────┐
//! │                     MutagenProject Lifecycle                     │
//! └──────────────────────────────────────────────────────────────────┘
//!
//!  from_fleet_config()     start()           flush()         terminate()
//!       │                    │                  │                 │
//!       ▼                    ▼                  ▼                 ▼
//!  ┌─────────┐         ┌─────────┐        ┌─────────┐      ┌─────────┐
//!  │ Config  │ ──────▶ │ Running │ ◀────▶ │ Synced  │ ───▶ │ Stopped │
//!  │ Created │         │(watching)│        │(flushed)│      │         │
//!  └─────────┘         └─────────┘        └─────────┘      └─────────┘
//!                           │                  ▲
//!                           │   status()       │
//!                           └──────────────────┘
//! ```
//!
//! # Example
//!
//! ```ignore
//! use ah_mutagen_sync::{MutagenProject, FleetSyncConfig, SyncEntry};
//! use ah_domain_types::OperatingSystem;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! // Create configuration
//! let config = FleetSyncConfig::new("agent-harbor")
//!     .with_entry(SyncEntry::with_default_path(
//!         "linux-vm",
//!         "user@linux-vm",
//!         "agent-harbor",
//!         OperatingSystem::Linux,
//!     ));
//!
//! // Create project (generates mutagen.yml)
//! let project = MutagenProject::from_fleet_config(&config)?;
//!
//! // Start syncing
//! project.start().await?;
//!
//! // Make changes locally...
//!
//! // Flush before building on remote
//! project.flush(Duration::from_secs(60)).await?;
//!
//! // Check status
//! let statuses = project.status().await?;
//! for status in statuses {
//!     println!("{}: {}", status.name, status.state);
//! }
//!
//! // Stop syncing when done
//! project.terminate().await?;
//! # Ok::<(), ah_mutagen_sync::MutagenSyncError>(())
//! # });
//! ```
//!
//! # References
//!
//! - Mutagen project commands: <https://mutagen.io/documentation/projects/commands>

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tracing::{debug, info, warn};

use crate::config::{FleetSyncConfig, MutagenConfig, SyncEntry};
use crate::error::{MutagenSyncError, Result};
use crate::status::{SyncStatus, parse_status_json, parse_status_text};
use crate::yaml::write_mutagen_yaml;

/// Default timeout for Mutagen commands (excluding flush).
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Manages a Mutagen sync project for a fleet of VMs.
///
/// This struct wraps Mutagen CLI commands for managing file synchronization
/// to remote hosts. It generates a `mutagen.yml` configuration file and
/// provides async methods for the project lifecycle.
#[derive(Debug, Clone)]
pub struct MutagenProject {
    /// Path to the generated mutagen.yml file.
    config_path: PathBuf,

    /// Root directory to sync (alpha path).
    alpha_path: PathBuf,

    /// Sync entries for each remote host.
    entries: Vec<SyncEntry>,

    /// Mutagen configuration settings.
    mutagen_config: MutagenConfig,
}

impl MutagenProject {
    /// Create a new MutagenProject from fleet sync configuration.
    ///
    /// This generates a `mutagen.yml` file in the alpha path (or a temporary
    /// location if not specified) and prepares the project for starting.
    ///
    /// # Arguments
    ///
    /// * `config` - Fleet sync configuration
    ///
    /// # Returns
    ///
    /// A new `MutagenProject` ready to be started.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No sync entries are configured
    /// - The mutagen.yml file cannot be written
    pub fn from_fleet_config(config: &FleetSyncConfig) -> Result<Self> {
        if config.entries.is_empty() {
            return Err(MutagenSyncError::NoSyncEntries);
        }

        let alpha_path = config.local_path_or_current();
        let config_path = alpha_path.join("mutagen.yml");

        // Generate and write the mutagen.yml file
        write_mutagen_yaml(config, &config_path)?;

        Ok(Self {
            config_path,
            alpha_path,
            entries: config.entries.clone(),
            mutagen_config: config.mutagen.clone(),
        })
    }

    /// Create a MutagenProject from an existing mutagen.yml file.
    ///
    /// # Arguments
    ///
    /// * `config_path` - Path to an existing mutagen.yml file
    /// * `alpha_path` - Root directory for the sync (alpha)
    /// * `mutagen_config` - Mutagen configuration settings
    ///
    /// # Returns
    ///
    /// A `MutagenProject` using the existing configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration file does not exist.
    pub fn from_existing_config(
        config_path: impl Into<PathBuf>,
        alpha_path: impl Into<PathBuf>,
        mutagen_config: MutagenConfig,
    ) -> Result<Self> {
        let config_path = config_path.into();
        let alpha_path = alpha_path.into();

        if !config_path.exists() {
            return Err(MutagenSyncError::config_not_found(&config_path));
        }

        // Note: entries is empty as we don't parse existing config
        // This is fine for lifecycle operations
        Ok(Self {
            config_path,
            alpha_path,
            entries: Vec::new(),
            mutagen_config,
        })
    }

    /// Get the path to the mutagen.yml configuration file.
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// Get the alpha (local) path.
    pub fn alpha_path(&self) -> &Path {
        &self.alpha_path
    }

    /// Get the sync entries.
    pub fn entries(&self) -> &[SyncEntry] {
        &self.entries
    }

    /// Start the Mutagen project syncing.
    ///
    /// This runs `mutagen project start` to begin synchronization.
    /// The command is executed from the alpha directory.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Mutagen binary is not found
    /// - The project start command fails
    /// - A project is already running
    pub async fn start(&self) -> Result<()> {
        info!(
            "Starting Mutagen project with config {}",
            self.config_path.display()
        );

        // Check if already running
        if self.is_running().await? {
            return Err(MutagenSyncError::ProjectAlreadyRunning);
        }

        let output = self
            .run_mutagen_command(&[
                "project",
                "start",
                "-f",
                &self.config_path.to_string_lossy(),
            ])
            .await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            return Err(MutagenSyncError::project_start_failed(
                format!("Exit code: {:?}", output.status.code()),
                Some(stderr),
            ));
        }

        info!("Mutagen project started successfully");
        Ok(())
    }

    /// Flush pending changes and block until synchronized.
    ///
    /// This runs `mutagen project flush` which waits until all pending
    /// changes have been transferred to all endpoints. This is essential
    /// before running builds on remote hosts.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Maximum time to wait for the flush to complete
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The project is not running
    /// - The flush operation fails
    /// - The timeout is exceeded
    pub async fn flush(&self, timeout: Duration) -> Result<()> {
        debug!("Flushing Mutagen project (timeout: {:?})", timeout);

        if !self.is_running().await? {
            return Err(MutagenSyncError::ProjectNotRunning);
        }

        let start = std::time::Instant::now();

        let result = tokio::time::timeout(
            timeout,
            self.run_mutagen_command(&[
                "project",
                "flush",
                "-f",
                &self.config_path.to_string_lossy(),
            ]),
        )
        .await;

        match result {
            Ok(Ok(output)) => {
                if output.status.success() {
                    debug!("Flush completed in {:?}", start.elapsed());
                    Ok(())
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                    Err(MutagenSyncError::flush_failed(stderr))
                }
            }
            Ok(Err(e)) => Err(e),
            Err(_) => {
                warn!("Flush operation timed out after {:?}", timeout);
                Err(MutagenSyncError::FlushTimeout(timeout))
            }
        }
    }

    /// Get sync status for all entries.
    ///
    /// This runs `mutagen project list` to get the current status of
    /// all sync sessions in the project.
    ///
    /// # Returns
    ///
    /// A vector of `SyncStatus` for each session.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The project is not running
    /// - The status command fails
    /// - The output cannot be parsed
    pub async fn status(&self) -> Result<Vec<SyncStatus>> {
        debug!("Getting Mutagen project status");

        // Build command arguments
        let mut args = vec![
            "project".to_string(),
            "list".to_string(),
            "-f".to_string(),
            self.config_path.to_string_lossy().to_string(),
        ];

        // Add JSON flag if configured
        if self.mutagen_config.use_json_output {
            args.push("--json".to_string());
        }

        let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let output = self.run_mutagen_command(&args_refs).await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();

            // Check if project is simply not running
            if stderr.contains("no project found") || stderr.contains("unable to locate") {
                return Ok(Vec::new());
            }

            return Err(MutagenSyncError::command_failed(
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout),
                stderr,
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();

        // Parse based on output format
        if self.mutagen_config.use_json_output {
            parse_status_json(&stdout)
        } else {
            parse_status_text(&stdout)
        }
    }

    /// Terminate the Mutagen project.
    ///
    /// This runs `mutagen project terminate` to stop all sync sessions.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The project is not running
    /// - The terminate command fails
    pub async fn terminate(&self) -> Result<()> {
        info!("Terminating Mutagen project");

        // Don't error if not running, just return success
        if !self.is_running().await? {
            debug!("Project not running, nothing to terminate");
            return Ok(());
        }

        let output = self
            .run_mutagen_command(&[
                "project",
                "terminate",
                "-f",
                &self.config_path.to_string_lossy(),
            ])
            .await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            return Err(MutagenSyncError::ProjectTerminateFailed { message: stderr });
        }

        info!("Mutagen project terminated");
        Ok(())
    }

    /// Check if a Mutagen project is currently running.
    ///
    /// # Returns
    ///
    /// `true` if the project has active sync sessions, `false` otherwise.
    pub async fn is_running(&self) -> Result<bool> {
        let output = self
            .run_mutagen_command(&["project", "list", "-f", &self.config_path.to_string_lossy()])
            .await?;

        // Project is running if the list command succeeds and produces output
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            // Empty output or "No sessions" indicates not running
            Ok(!stdout.is_empty()
                && !stdout.to_lowercase().contains("no sessions")
                && !stdout.to_lowercase().contains("no project"))
        } else {
            // Command failed, likely no project exists
            Ok(false)
        }
    }

    /// Pause all sync sessions.
    ///
    /// # Errors
    ///
    /// Returns an error if the pause command fails.
    pub async fn pause(&self) -> Result<()> {
        debug!("Pausing Mutagen project");

        let output = self
            .run_mutagen_command(&[
                "project",
                "pause",
                "-f",
                &self.config_path.to_string_lossy(),
            ])
            .await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            return Err(MutagenSyncError::command_failed(
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout),
                stderr,
            ));
        }

        Ok(())
    }

    /// Resume paused sync sessions.
    ///
    /// # Errors
    ///
    /// Returns an error if the resume command fails.
    pub async fn resume(&self) -> Result<()> {
        debug!("Resuming Mutagen project");

        let output = self
            .run_mutagen_command(&[
                "project",
                "resume",
                "-f",
                &self.config_path.to_string_lossy(),
            ])
            .await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            return Err(MutagenSyncError::command_failed(
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout),
                stderr,
            ));
        }

        Ok(())
    }

    /// Reset sessions to resolve conflicts.
    ///
    /// This re-scans both endpoints and re-applies the sync configuration,
    /// which can help resolve certain types of conflicts.
    ///
    /// # Errors
    ///
    /// Returns an error if the reset command fails.
    pub async fn reset(&self) -> Result<()> {
        debug!("Resetting Mutagen project");

        let output = self
            .run_mutagen_command(&[
                "project",
                "reset",
                "-f",
                &self.config_path.to_string_lossy(),
            ])
            .await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            return Err(MutagenSyncError::command_failed(
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout),
                stderr,
            ));
        }

        Ok(())
    }

    /// Run a Mutagen command and return the output.
    async fn run_mutagen_command(&self, args: &[&str]) -> Result<std::process::Output> {
        let mutagen_path = &self.mutagen_config.mutagen_path;

        debug!("Running: {} {}", mutagen_path.display(), args.join(" "));

        let mut cmd = Command::new(mutagen_path);
        cmd.args(args)
            .current_dir(&self.alpha_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // A command abandoned at `DEFAULT_COMMAND_TIMEOUT` (`mutagen
            // version` included) is killed rather than left running.
            .kill_on_drop(true);

        // Add extra args if configured
        for extra_arg in &self.mutagen_config.extra_args {
            cmd.arg(extra_arg);
        }

        let result = tokio::time::timeout(DEFAULT_COMMAND_TIMEOUT, cmd.output()).await;

        match result {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(e)) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Err(MutagenSyncError::MutagenNotFound {
                        path: mutagen_path.clone(),
                    })
                } else {
                    Err(MutagenSyncError::from(e))
                }
            }
            Err(_) => Err(MutagenSyncError::CommandTimeout(DEFAULT_COMMAND_TIMEOUT)),
        }
    }

    /// Check if Mutagen is available in PATH.
    ///
    /// # Returns
    ///
    /// `Ok(true)` if Mutagen is available, `Ok(false)` otherwise.
    pub async fn is_mutagen_available(&self) -> Result<bool> {
        let output = self.run_mutagen_command(&["version"]).await;
        match output {
            Ok(o) => Ok(o.status.success()),
            Err(MutagenSyncError::MutagenNotFound { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Get the Mutagen version.
    ///
    /// # Returns
    ///
    /// The version string from `mutagen version`.
    pub async fn mutagen_version(&self) -> Result<String> {
        let output = self.run_mutagen_command(&["version"]).await?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(MutagenSyncError::command_failed(
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ))
        }
    }
}

/// Builder for creating MutagenProject instances.
#[derive(Debug, Default)]
pub struct MutagenProjectBuilder {
    alpha_path: Option<PathBuf>,
    config_path: Option<PathBuf>,
    entries: Vec<SyncEntry>,
    mutagen_config: MutagenConfig,
    project_name: Option<String>,
}

impl MutagenProjectBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the alpha (local) path.
    pub fn alpha_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.alpha_path = Some(path.into());
        self
    }

    /// Set a custom config path.
    pub fn config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_path = Some(path.into());
        self
    }

    /// Add a sync entry.
    pub fn add_entry(mut self, entry: SyncEntry) -> Self {
        self.entries.push(entry);
        self
    }

    /// Add multiple sync entries.
    pub fn add_entries(mut self, entries: impl IntoIterator<Item = SyncEntry>) -> Self {
        self.entries.extend(entries);
        self
    }

    /// Set the Mutagen configuration.
    pub fn mutagen_config(mut self, config: MutagenConfig) -> Self {
        self.mutagen_config = config;
        self
    }

    /// Set the project name (used for default paths).
    pub fn project_name(mut self, name: impl Into<String>) -> Self {
        self.project_name = Some(name.into());
        self
    }

    /// Build the MutagenProject.
    ///
    /// This generates the mutagen.yml file and creates the project.
    pub fn build(self) -> Result<MutagenProject> {
        if self.entries.is_empty() {
            return Err(MutagenSyncError::NoSyncEntries);
        }

        let alpha_path = self.alpha_path.unwrap_or_else(|| PathBuf::from("."));
        let config_path = self.config_path.unwrap_or_else(|| alpha_path.join("mutagen.yml"));

        // Build the fleet config for YAML generation
        let project_name = self.project_name.unwrap_or_else(|| "project".to_string());

        let fleet_config = FleetSyncConfig {
            project_name,
            local_path: Some(alpha_path.clone()),
            mutagen: self.mutagen_config.clone(),
            entries: self.entries.clone(),
        };

        // Generate and write the mutagen.yml file
        write_mutagen_yaml(&fleet_config, &config_path)?;

        Ok(MutagenProject {
            config_path,
            alpha_path,
            entries: self.entries,
            mutagen_config: self.mutagen_config,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;
    use tempfile::TempDir;

    fn create_test_config() -> FleetSyncConfig {
        FleetSyncConfig::new("test-project")
            .with_entry(SyncEntry::new(
                "linux-vm",
                "user@linux-vm",
                "~/workspace/test-project",
                OperatingSystem::Linux,
            ))
            .with_entry(SyncEntry::new(
                "macos-vm",
                "user@macos-vm",
                "~/workspace/test-project",
                OperatingSystem::Macos,
            ))
    }

    #[test]
    fn test_from_fleet_config() {
        let temp_dir = TempDir::new().unwrap();
        let config = create_test_config().with_local_path(temp_dir.path());

        let project = MutagenProject::from_fleet_config(&config).unwrap();

        assert_eq!(project.alpha_path(), temp_dir.path());
        assert_eq!(project.entries().len(), 2);
        assert!(project.config_path().exists());
    }

    #[test]
    fn test_from_fleet_config_no_entries() {
        let config = FleetSyncConfig::new("empty-project");
        let result = MutagenProject::from_fleet_config(&config);

        assert!(matches!(result, Err(MutagenSyncError::NoSyncEntries)));
    }

    #[test]
    fn test_from_existing_config_not_found() {
        let result = MutagenProject::from_existing_config(
            "/nonexistent/mutagen.yml",
            "/some/path",
            MutagenConfig::default(),
        );

        assert!(matches!(
            result,
            Err(MutagenSyncError::ConfigNotFound { .. })
        ));
    }

    #[test]
    fn test_project_builder() {
        let temp_dir = TempDir::new().unwrap();

        let project = MutagenProjectBuilder::new()
            .alpha_path(temp_dir.path())
            .project_name("my-project")
            .add_entry(SyncEntry::new(
                "vm1",
                "user@vm1",
                "~/workspace/my-project",
                OperatingSystem::Linux,
            ))
            .mutagen_config(MutagenConfig::for_testing())
            .build()
            .unwrap();

        assert_eq!(project.entries().len(), 1);
        assert_eq!(project.entries()[0].name, "vm1");
    }

    #[test]
    fn test_project_builder_empty() {
        let result = MutagenProjectBuilder::new().build();
        assert!(matches!(result, Err(MutagenSyncError::NoSyncEntries)));
    }

    #[test]
    fn test_config_file_generated() {
        let temp_dir = TempDir::new().unwrap();
        let config = create_test_config().with_local_path(temp_dir.path());

        let project = MutagenProject::from_fleet_config(&config).unwrap();

        // Check that mutagen.yml was created
        let config_content = std::fs::read_to_string(project.config_path()).unwrap();
        assert!(config_content.contains("linux-vm:"));
        assert!(config_content.contains("macos-vm:"));
        assert!(config_content.contains("two-way-resolved"));
    }
}
