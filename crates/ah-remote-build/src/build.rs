// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote build execution functionality.
//!
//! This module provides the [`RemoteBuild`] struct for executing builds and tests
//! on remote VMs after synchronizing code via Mutagen.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                       RemoteBuild Workflow                          │
//! │                                                                     │
//! │   Local Code ──► Mutagen Sync ──► Remote VM ──► Build/Test          │
//! │       │              │                │              │              │
//! │       ▼              ▼                ▼              ▼              │
//! │   workspace    mutagen flush      SSH exec      log output          │
//! │                                                                     │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example
//!
//! ```ignore
//! use ah_remote_build::{RemoteBuild, RemoteBuildConfig, BuildProfile};
//! use ah_remote_exec::{RemoteHost, SshRemoteExecutor, SshConfig};
//! use ah_mutagen_sync::MutagenProject;
//! use ah_domain_types::OperatingSystem;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! // Create the remote build instance
//! let host = RemoteHost::with_key_file(
//!     "linux-vm",
//!     "user",
//!     "/path/to/key",
//!     OperatingSystem::Linux,
//! );
//! let executor = SshRemoteExecutor::new(host.clone(), SshConfig::for_testing()).await?;
//!
//! let mutagen_project = /* ... */;
//! let config = RemoteBuildConfig::default();
//!
//! let remote_build = RemoteBuild::new(
//!     Box::new(executor),
//!     Some(mutagen_project),
//!     host,
//!     "/home/user/workspace/project",
//!     config,
//! );
//!
//! // Execute a build
//! let result = remote_build.build(Duration::from_secs(600)).await?;
//! println!("Build result: {}", result);
//!
//! // Execute tests
//! let result = remote_build.test(Some("my_test"), Duration::from_secs(600)).await?;
//! println!("Test result: {}", result);
//! # Ok::<(), ah_remote_build::RemoteBuildError>(())
//! # });
//! ```
//!
//! # Incremental Builds
//!
//! Mutagen keeps the `target/` directory in sync (by default), which means:
//! - Only changed source files are transferred
//! - Rust's incremental compilation reuses previous build artifacts
//! - Subsequent builds are much faster than clean builds
//!
//! # References
//!
//! - Cargo incremental compilation: <https://doc.rust-lang.org/cargo/reference/profiles.html#incremental>
//! - Nix develop command: <https://nixos.org/manual/nix/stable/command-ref/new-cli/nix3-develop>

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::OperatingSystem;
use ah_mutagen_sync::MutagenProject;
use ah_remote_exec::{RemoteExecutor, RemoteHost};
use chrono::Utc;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::config::{BuildProfile, RemoteBuildConfig};
use crate::error::{RemoteBuildError, Result};
use crate::events::{
    BuildKind, RemoteBuildEvent, RemoteBuildEventSender, build_end_event, emit,
    sync_flush_end_event,
};
use crate::result::{BuildResult, TestResult};

/// Remote build executor.
///
/// This struct coordinates the execution of builds and tests on remote VMs,
/// handling Mutagen synchronization, command execution, and log capture.
pub struct RemoteBuild {
    /// Remote executor for SSH commands.
    executor: Box<dyn RemoteExecutor>,

    /// Mutagen project for file synchronization (optional).
    ///
    /// If None, no sync flush is performed before builds.
    mutagen_project: Option<MutagenProject>,

    /// Remote host configuration.
    remote_host: RemoteHost,

    /// Path to the synced workspace on the remote host.
    workspace_path: String,

    /// Build configuration.
    config: RemoteBuildConfig,

    /// Optional event sink for structured progress events (M24).
    ///
    /// When attached, the build/test path emits `RemoteBuildEvent`s in the
    /// documented sequence (BuildStart → SyncFlushStart? → SyncFlushEnd?
    /// → BuildEnd). Delivery is best-effort via `try_send` to keep the
    /// "observability MUST NOT alter command timing" invariant.
    events_tx: Option<RemoteBuildEventSender>,
}

impl RemoteBuild {
    /// Create a new remote build executor.
    ///
    /// # Arguments
    ///
    /// * `executor` - The remote executor for SSH commands.
    /// * `mutagen_project` - Optional Mutagen project for sync. If None, no flush is performed.
    /// * `remote_host` - Configuration for the remote host.
    /// * `workspace_path` - Path to the synced workspace on the remote host.
    /// * `config` - Build configuration.
    pub fn new(
        executor: Box<dyn RemoteExecutor>,
        mutagen_project: Option<MutagenProject>,
        remote_host: RemoteHost,
        workspace_path: impl Into<String>,
        config: RemoteBuildConfig,
    ) -> Self {
        Self {
            executor,
            mutagen_project,
            remote_host,
            workspace_path: workspace_path.into(),
            config,
            events_tx: None,
        }
    }

    /// Attach a structured-events sender to this build.
    ///
    /// Returns `self` so the call can be chained at construction:
    ///
    /// ```ignore
    /// let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    /// let rb = RemoteBuild::new(...).with_events(tx);
    /// ```
    pub fn with_events(mut self, tx: RemoteBuildEventSender) -> Self {
        self.events_tx = Some(tx);
        self
    }

    /// Replace the structured-events sender on an existing build.
    pub fn set_events(&mut self, tx: Option<RemoteBuildEventSender>) {
        self.events_tx = tx;
    }

    /// Get the structured-events sender, if any.
    pub fn events_tx(&self) -> Option<&RemoteBuildEventSender> {
        self.events_tx.as_ref()
    }

    /// Create a new remote build executor without Mutagen sync.
    ///
    /// Use this when synchronization is managed externally or not needed.
    pub fn without_sync(
        executor: Box<dyn RemoteExecutor>,
        remote_host: RemoteHost,
        workspace_path: impl Into<String>,
        config: RemoteBuildConfig,
    ) -> Self {
        Self::new(executor, None, remote_host, workspace_path, config)
    }

    /// Get the remote host configuration.
    pub fn remote_host(&self) -> &RemoteHost {
        &self.remote_host
    }

    /// Get the workspace path on the remote host.
    pub fn workspace_path(&self) -> &str {
        &self.workspace_path
    }

    /// Get the build configuration.
    pub fn config(&self) -> &RemoteBuildConfig {
        &self.config
    }

    /// Get the build profile for this remote host.
    pub fn profile(&self) -> BuildProfile {
        self.config.profile_for_host(&self.remote_host.host, self.remote_host.os)
    }

    /// Execute a build on the remote host.
    ///
    /// This method:
    /// 1. Flushes Mutagen sync (if configured)
    /// 2. Executes the build command via SSH
    /// 3. Captures stdout/stderr to a log file
    /// 4. Returns the build result
    ///
    /// # Arguments
    ///
    /// * `timeout` - Maximum time for the build command.
    ///
    /// # Returns
    ///
    /// A `BuildResult` containing exit code, duration, and log path.
    pub async fn build(&self, timeout: Duration) -> Result<BuildResult> {
        let started_at = Utc::now();
        let profile = self.profile();

        info!(
            "Starting build on {} ({:?})",
            self.remote_host.host, self.remote_host.os
        );

        // Generate the build command (needed up-front for the BuildStart event).
        let command = profile.generate_build_command(&self.workspace_path);

        // Emit BuildStart event.
        emit(
            self.events_tx.as_ref(),
            RemoteBuildEvent::BuildStart {
                host: self.remote_host.host.clone(),
                os: os_to_string(self.remote_host.os),
                command: command.clone(),
                kind: BuildKind::Build,
            },
        );

        // Flush Mutagen sync if configured (emits SyncFlushStart/End events).
        let (sync_flushed, flush_duration) = self.flush_sync_if_needed().await?;

        debug!("Build command: {}", command);

        // Create log file
        let log_path = self.create_log_path("build")?;
        let mut log_file = self.create_log_file(&log_path)?;

        // Write header to log file
        writeln!(
            log_file,
            "=== Build Log ===\nHost: {}\nOS: {:?}\nCommand: {}\nStarted: {}\n",
            self.remote_host.host, self.remote_host.os, command, started_at
        )
        .map_err(|e| RemoteBuildError::LogWriteFailed {
            path: log_path.clone(),
            message: e.to_string(),
        })?;

        // Execute the build
        let exec_start = Instant::now();
        let output = self.executor.exec(&command, timeout).await?;
        let duration = exec_start.elapsed();

        // Write output to log file
        writeln!(log_file, "=== STDOUT ===\n{}", output.stdout).map_err(|e| {
            RemoteBuildError::LogWriteFailed {
                path: log_path.clone(),
                message: e.to_string(),
            }
        })?;
        writeln!(log_file, "\n=== STDERR ===\n{}", output.stderr).map_err(|e| {
            RemoteBuildError::LogWriteFailed {
                path: log_path.clone(),
                message: e.to_string(),
            }
        })?;
        writeln!(
            log_file,
            "\n=== Result ===\nExit code: {}\nDuration: {:?}",
            output.exit_code, duration
        )
        .map_err(|e| RemoteBuildError::LogWriteFailed {
            path: log_path.clone(),
            message: e.to_string(),
        })?;

        // Create result
        let result = BuildResult::new(
            output.exit_code,
            duration,
            log_path.clone(),
            output.stdout,
            output.stderr,
            self.remote_host.host.clone(),
            os_to_string(self.remote_host.os),
            started_at,
        )
        .with_flush(sync_flushed, flush_duration);

        // Emit BuildEnd event.
        emit(
            self.events_tx.as_ref(),
            build_end_event(&self.remote_host.host, result.exit_code, duration),
        );

        // Log result summary
        if result.is_success() {
            info!("Build succeeded in {:?}", duration);
        } else {
            warn!(
                "Build failed with exit code {}. Log: {} ({} bytes)",
                result.exit_code,
                log_path.display(),
                result.log_file_size().unwrap_or(0)
            );
        }

        Ok(result)
    }

    /// Execute tests on the remote host.
    ///
    /// This method:
    /// 1. Flushes Mutagen sync (if configured)
    /// 2. Executes the test command via SSH
    /// 3. Captures stdout/stderr to a log file
    /// 4. Parses test counts from output
    /// 5. Returns the test result
    ///
    /// # Arguments
    ///
    /// * `test_name` - Optional name of a specific test or test suite to run.
    ///   If None, runs all tests.
    /// * `timeout` - Maximum time for the test command.
    ///
    /// # Returns
    ///
    /// A `TestResult` containing exit code, duration, test counts, and log path.
    pub async fn test(&self, test_name: Option<&str>, timeout: Duration) -> Result<TestResult> {
        let started_at = Utc::now();
        let profile = self.profile();

        let test_desc = test_name.unwrap_or("all tests");
        info!(
            "Starting test '{}' on {} ({:?})",
            test_desc, self.remote_host.host, self.remote_host.os
        );

        // Generate the test command (needed up-front for the BuildStart event).
        let command = profile.generate_test_command(&self.workspace_path, test_name);

        // Emit BuildStart event (kind = Test).
        emit(
            self.events_tx.as_ref(),
            RemoteBuildEvent::BuildStart {
                host: self.remote_host.host.clone(),
                os: os_to_string(self.remote_host.os),
                command: command.clone(),
                kind: BuildKind::Test,
            },
        );

        // Flush Mutagen sync if configured (emits SyncFlushStart/End events).
        let (sync_flushed, flush_duration) = self.flush_sync_if_needed().await?;

        debug!("Test command: {}", command);

        // Create log file
        let log_path = self.create_log_path("test")?;
        let mut log_file = self.create_log_file(&log_path)?;

        // Write header to log file
        writeln!(
            log_file,
            "=== Test Log ===\nHost: {}\nOS: {:?}\nTest: {}\nCommand: {}\nStarted: {}\n",
            self.remote_host.host, self.remote_host.os, test_desc, command, started_at
        )
        .map_err(|e| RemoteBuildError::LogWriteFailed {
            path: log_path.clone(),
            message: e.to_string(),
        })?;

        // Execute the tests
        let exec_start = Instant::now();
        let output = self.executor.exec(&command, timeout).await?;
        let duration = exec_start.elapsed();

        // Write output to log file
        writeln!(log_file, "=== STDOUT ===\n{}", output.stdout).map_err(|e| {
            RemoteBuildError::LogWriteFailed {
                path: log_path.clone(),
                message: e.to_string(),
            }
        })?;
        writeln!(log_file, "\n=== STDERR ===\n{}", output.stderr).map_err(|e| {
            RemoteBuildError::LogWriteFailed {
                path: log_path.clone(),
                message: e.to_string(),
            }
        })?;
        writeln!(
            log_file,
            "\n=== Result ===\nExit code: {}\nDuration: {:?}",
            output.exit_code, duration
        )
        .map_err(|e| RemoteBuildError::LogWriteFailed {
            path: log_path.clone(),
            message: e.to_string(),
        })?;

        // Create result and parse test counts
        let mut result = TestResult::new(
            output.exit_code,
            duration,
            log_path.clone(),
            output.stdout,
            output.stderr,
            self.remote_host.host.clone(),
            os_to_string(self.remote_host.os),
            started_at,
            test_name.map(String::from),
        )
        .with_flush(sync_flushed, flush_duration);

        // Try to parse test counts from cargo output
        result.parse_cargo_test_counts();

        // Emit BuildEnd event.
        emit(
            self.events_tx.as_ref(),
            build_end_event(&self.remote_host.host, result.exit_code, duration),
        );

        // Log result summary
        if result.is_success() {
            info!(
                "Tests passed in {:?} (passed: {:?}, failed: {:?})",
                duration, result.tests_passed, result.tests_failed
            );
        } else {
            warn!(
                "Tests failed with exit code {}. Log: {} ({} bytes)",
                result.exit_code,
                log_path.display(),
                result.log_file_size().unwrap_or(0)
            );
        }

        Ok(result)
    }

    /// Flush Mutagen sync if configured.
    ///
    /// Returns (flushed, optional_duration).
    async fn flush_sync_if_needed(&self) -> Result<(bool, Option<Duration>)> {
        if self.config.skip_flush {
            debug!("Skipping Mutagen flush (skip_flush=true)");
            return Ok((false, None));
        }

        if let Some(ref project) = self.mutagen_project {
            info!("Flushing Mutagen sync...");
            // Emit SyncFlushStart event.
            emit(
                self.events_tx.as_ref(),
                RemoteBuildEvent::SyncFlushStart {
                    host: self.remote_host.host.clone(),
                },
            );
            let flush_start = Instant::now();

            project
                .flush(self.config.flush_timeout())
                .await
                .map_err(|e| RemoteBuildError::sync_flush_failed(e.to_string()))?;

            let flush_duration = flush_start.elapsed();
            debug!("Mutagen flush completed in {:?}", flush_duration);

            // Emit SyncFlushEnd event.
            emit(
                self.events_tx.as_ref(),
                sync_flush_end_event(&self.remote_host.host, flush_duration),
            );

            Ok((true, Some(flush_duration)))
        } else {
            debug!("No Mutagen project configured, skipping flush");
            Ok((false, None))
        }
    }

    /// Create a unique log file path.
    fn create_log_path(&self, operation: &str) -> Result<PathBuf> {
        // Ensure log directory exists
        std::fs::create_dir_all(&self.config.log_dir).map_err(|e| {
            RemoteBuildError::log_file_creation_failed(
                &self.config.log_dir,
                format!("Failed to create log directory: {}", e),
            )
        })?;

        // Generate unique filename with timestamp and UUID for uniqueness
        let timestamp = Utc::now().format("%Y%m%d_%H%M%S");
        let uuid_short = &Uuid::new_v4().to_string()[..8];
        let filename = format!(
            "{}_{}_{}_{}.log",
            operation,
            sanitize_hostname(&self.remote_host.host),
            timestamp,
            uuid_short
        );

        Ok(self.config.log_dir.join(filename))
    }

    /// Create a log file for writing.
    fn create_log_file(&self, path: &Path) -> Result<std::fs::File> {
        std::fs::File::create(path)
            .map_err(|e| RemoteBuildError::log_file_creation_failed(path, e.to_string()))
    }
}

/// Sanitize a hostname for use in filenames.
fn sanitize_hostname(host: &str) -> String {
    host.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Convert OperatingSystem to string for results.
fn os_to_string(os: OperatingSystem) -> String {
    match os {
        OperatingSystem::Linux => "linux".to_string(),
        OperatingSystem::Macos => "macos".to_string(),
        OperatingSystem::Windows => "windows".to_string(),
    }
}

impl std::fmt::Debug for RemoteBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteBuild")
            .field("host", &self.remote_host.host)
            .field("os", &self.remote_host.os)
            .field("workspace_path", &self.workspace_path)
            .field("has_mutagen", &self.mutagen_project.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};

    fn create_test_host() -> RemoteHost {
        RemoteHost::with_agent("test-host", "user", OperatingSystem::Linux)
    }

    #[tokio::test]
    async fn test_remote_build_creation() {
        let mock = MockRemoteExecutor::new("test-host", "user");
        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing();

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host.clone(), "/home/user/workspace", config);

        assert_eq!(remote_build.workspace_path(), "/home/user/workspace");
        assert_eq!(remote_build.remote_host().host, "test-host");
    }

    #[tokio::test]
    async fn test_create_log_path() {
        let mock = MockRemoteExecutor::new("test-host", "user");
        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config);

        let path = remote_build.create_log_path("build").unwrap();
        assert!(path.to_string_lossy().contains("build"));
        assert!(path.to_string_lossy().contains("test-host"));
    }

    #[tokio::test]
    async fn test_build_execution() {
        let mut mock = MockRemoteExecutor::new("test-host", "user");
        mock.script_response(
            "cd '/home/user/workspace' && nix develop --command cargo build",
            ScriptedResponse::success("Compiling...\nFinished"),
        );

        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_skip_flush(true)
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test-build"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config);

        let result = remote_build.build(Duration::from_secs(60)).await.unwrap();
        assert!(result.is_success());
        assert!(result.stdout.contains("Compiling"));
    }

    #[tokio::test]
    async fn test_build_failure() {
        let mut mock = MockRemoteExecutor::new("test-host", "user");
        mock.script_response(
            "cd '/home/user/workspace' && nix develop --command cargo build",
            ScriptedResponse::failure(1, "error: could not compile"),
        );

        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_skip_flush(true)
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test-fail"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config);

        let result = remote_build.build(Duration::from_secs(60)).await.unwrap();
        assert!(!result.is_success());
        assert_eq!(result.exit_code, 1);
    }

    #[tokio::test]
    async fn test_test_execution() {
        let mut mock = MockRemoteExecutor::new("test-host", "user");
        mock.script_response(
            "cd '/home/user/workspace' && nix develop --command cargo test",
            ScriptedResponse::success(
                "running 5 tests\ntest result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
            ),
        );

        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_skip_flush(true)
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test-tests"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config);

        let result = remote_build.test(None, Duration::from_secs(60)).await.unwrap();
        assert!(result.is_success());
        assert_eq!(result.tests_passed, Some(5));
        assert_eq!(result.tests_failed, Some(0));
    }

    #[tokio::test]
    async fn test_test_with_name_filter() {
        let mut mock = MockRemoteExecutor::new("test-host", "user");
        mock.script_response(
            "cd '/home/user/workspace' && nix develop --command cargo test my_specific_test",
            ScriptedResponse::success("running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"),
        );

        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_skip_flush(true)
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test-named"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config);

        let result = remote_build
            .test(Some("my_specific_test"), Duration::from_secs(60))
            .await
            .unwrap();
        assert!(result.is_success());
        assert_eq!(result.test_name, Some("my_specific_test".to_string()));
    }

    #[test]
    fn test_sanitize_hostname() {
        assert_eq!(sanitize_hostname("simple"), "simple");
        assert_eq!(sanitize_hostname("with-dash"), "with-dash");
        assert_eq!(sanitize_hostname("with_underscore"), "with_underscore");
        assert_eq!(sanitize_hostname("with.dot"), "with_dot");
        assert_eq!(sanitize_hostname("user@host"), "user_host");
    }

    #[tokio::test]
    async fn test_build_emits_structured_progress_events() {
        let mut mock = MockRemoteExecutor::new("test-host", "user");
        mock.script_response(
            "cd '/home/user/workspace' && nix develop --command cargo build",
            ScriptedResponse::success("Compiling...\nFinished"),
        );

        let (tx, mut rx) = tokio::sync::mpsc::channel::<RemoteBuildEvent>(16);
        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_skip_flush(true)
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test-events"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config)
                .with_events(tx);

        let _result = remote_build.build(Duration::from_secs(60)).await.unwrap();

        // First event must be BuildStart with kind=Build.
        let first = rx.recv().await.unwrap();
        match first {
            RemoteBuildEvent::BuildStart { kind, host, .. } => {
                assert_eq!(kind, BuildKind::Build);
                assert_eq!(host, "test-host");
            }
            other => panic!("expected BuildStart, got {:?}", other),
        }

        // No sync flush (skip_flush=true); next must be BuildEnd.
        let second = rx.recv().await.unwrap();
        match second {
            RemoteBuildEvent::BuildEnd {
                exit_code, success, ..
            } => {
                assert_eq!(exit_code, 0);
                assert!(success);
            }
            other => panic!("expected BuildEnd, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_test_emits_build_start_with_test_kind() {
        let mut mock = MockRemoteExecutor::new("test-host", "user");
        mock.script_response(
            "cd '/home/user/workspace' && nix develop --command cargo test",
            ScriptedResponse::success(
                "running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
            ),
        );

        let (tx, mut rx) = tokio::sync::mpsc::channel::<RemoteBuildEvent>(16);
        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_skip_flush(true)
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test-events-test"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config)
                .with_events(tx);

        let _result = remote_build.test(None, Duration::from_secs(60)).await.unwrap();
        let first = rx.recv().await.unwrap();
        match first {
            RemoteBuildEvent::BuildStart { kind, .. } => {
                assert_eq!(kind, BuildKind::Test);
            }
            other => panic!("expected BuildStart with kind=Test, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_events_do_not_block_on_dropped_receiver() {
        let mut mock = MockRemoteExecutor::new("test-host", "user");
        mock.script_response(
            "cd '/home/user/workspace' && nix develop --command cargo build",
            ScriptedResponse::success("ok"),
        );

        let (tx, rx) = tokio::sync::mpsc::channel::<RemoteBuildEvent>(1);
        drop(rx); // No receiver — emit must drop silently.

        let host = create_test_host();
        let config = RemoteBuildConfig::for_testing()
            .with_skip_flush(true)
            .with_log_dir(std::env::temp_dir().join("ah-remote-build-test-events-dropped"));

        let remote_build =
            RemoteBuild::without_sync(Box::new(mock), host, "/home/user/workspace", config)
                .with_events(tx);

        let start = std::time::Instant::now();
        let result = remote_build.build(Duration::from_secs(60)).await;
        assert!(result.is_ok());
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
