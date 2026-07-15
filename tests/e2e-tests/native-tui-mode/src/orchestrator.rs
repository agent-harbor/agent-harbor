// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test orchestrator for Native TUI Mode E2E tests.
//!
//! This module provides a test harness that:
//! - Starts a REST server with command tracing enabled
//! - Manages the CommandTraceBridge for receiving shim events
//! - Provides utilities for spawning processes under the shim
//! - Collects SSE events for verification
//!
//! # Architecture
//!
//! The orchestrator wraps several components:
//!
//! 1. **CommandTraceBridge**: Listens for shim events on a Unix socket
//! 2. **REST Server** (optional): For testing the full server integration
//! 3. **Shim Injection**: Uses LD_PRELOAD to inject the command trace shim
//! 4. **Event Collection**: Accumulates events for test assertions
//!
//! # Example
//!
//! ```rust,ignore
//! use native_tui_mode::orchestrator::TestOrchestrator;
//!
//! #[tokio::test]
//! async fn test_command_tracing() {
//!     let mut orchestrator = TestOrchestrator::new().await.unwrap();
//!
//!     // Run a command under the shim
//!     let result = orchestrator.run_command("echo", &["hello"]).await.unwrap();
//!     assert!(result.success());
//!
//!     // Verify events were captured
//!     let events = orchestrator.collect_events().await;
//!     assert!(events.iter().any(|e| matches!(e, TestEvent::CommandStart { .. })));
//! }
//! ```

use ah_agents::command_trace_bridge::{CommandTraceBridge, CommandTraceBridgeConfig};
use ah_command_trace_e2e_tests::find_shim_path;
use ah_command_trace_proto::{CommandChunk, CommandEnd, CommandStart, FileWrite};
use ah_core::observed_events::{AgentType, SessionMetadata};
use ah_core::shim_event_adapter::ShimEventAdapter;
use ah_core::task_manager::SessionEvent;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

/// Default timeout for command execution (30 seconds).
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Default time to wait for events after command completion (500ms).
const DEFAULT_EVENT_DRAIN_TIME: Duration = Duration::from_millis(500);

/// Events captured during test execution.
///
/// These are the high-level events that tests can verify. They map
/// to the underlying SessionEvent variants but with simplified structure.
#[derive(Debug, Clone)]
pub enum TestEvent {
    /// A command started executing
    CommandStart {
        execution_id: String,
        pid: u32,
        executable: String,
        args: Vec<String>,
        cwd: Option<String>,
    },
    /// A chunk of output was received
    CommandChunk {
        execution_id: String,
        is_stderr: bool,
        data: Vec<u8>,
    },
    /// A command finished executing
    CommandEnd {
        execution_id: String,
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
    /// A file was written
    FileWrite {
        execution_id: String,
        path: PathBuf,
        bytes_written: u64,
        is_create: bool,
    },
}

impl TestEvent {
    /// Create from a SessionEvent
    pub fn from_session_event(event: &SessionEvent) -> Option<Self> {
        match event {
            SessionEvent::CommandStart {
                execution_id,
                pid,
                parent_pid: _,
                cwd,
                executable,
                args,
                ts: _,
            } => Some(TestEvent::CommandStart {
                execution_id: execution_id.clone(),
                pid: *pid,
                executable: executable.clone(),
                args: args.clone(),
                cwd: cwd.clone(),
            }),
            SessionEvent::CommandChunk {
                execution_id,
                is_stderr,
                data,
                ts: _,
            } => Some(TestEvent::CommandChunk {
                execution_id: execution_id.clone(),
                is_stderr: *is_stderr,
                data: data.clone(),
            }),
            SessionEvent::CommandEnd {
                execution_id,
                exit_code,
                signal,
                ts: _,
            } => Some(TestEvent::CommandEnd {
                execution_id: execution_id.clone(),
                exit_code: *exit_code,
                signal: *signal,
            }),
            SessionEvent::FileWrite {
                execution_id,
                file_path,
                bytes_written,
                is_create,
                ts: _,
            } => Some(TestEvent::FileWrite {
                execution_id: execution_id.clone(),
                path: PathBuf::from(file_path),
                bytes_written: *bytes_written,
                is_create: *is_create,
            }),
            _ => None,
        }
    }
}

/// Result of running a command under the shim.
#[derive(Debug)]
pub struct CommandResult {
    /// The exit code of the command, if available.
    pub exit_code: Option<i32>,
    /// The raw stdout output.
    pub stdout: Vec<u8>,
    /// The raw stderr output.
    pub stderr: Vec<u8>,
    /// Whether the command timed out.
    pub timed_out: bool,
}

impl CommandResult {
    /// Returns true if the command completed successfully (exit code 0).
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }

    /// Returns stdout as a string (lossy UTF-8 conversion).
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }

    /// Returns stderr as a string (lossy UTF-8 conversion).
    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }
}

impl From<Output> for CommandResult {
    fn from(output: Output) -> Self {
        Self {
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
            timed_out: false,
        }
    }
}

/// Configuration for the test orchestrator.
#[derive(Debug, Clone)]
pub struct OrchestratorConfig {
    /// Command timeout duration
    pub command_timeout: Duration,
    /// Time to wait for events after command completes
    pub event_drain_time: Duration,
    /// Working directory for test execution
    pub working_dir: Option<PathBuf>,
    /// Session ID for event tracking
    pub session_id: String,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            event_drain_time: DEFAULT_EVENT_DRAIN_TIME,
            working_dir: None,
            session_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

impl OrchestratorConfig {
    /// Create a new configuration with the given session ID.
    pub fn with_session_id(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Default::default()
        }
    }

    /// Set the working directory.
    pub fn with_working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Set the command timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }
}

/// Test orchestrator for Native TUI Mode E2E tests.
///
/// This orchestrator manages the lifecycle of:
/// - CommandTraceBridge for receiving shim events
/// - Process execution under the shim
/// - Event collection and verification
pub struct TestOrchestrator {
    /// The command trace bridge that receives events from the shim
    bridge: CommandTraceBridge,
    /// Path to the socket for the command trace bridge
    socket_path: PathBuf,
    /// Path to the shim library
    shim_path: PathBuf,
    /// Temporary directory (kept alive for socket)
    _temp_dir: TempDir,
    /// Collected events
    events: Vec<TestEvent>,
    /// Event receiver from the bridge
    event_rx: broadcast::Receiver<SessionEvent>,
    /// Configuration
    config: OrchestratorConfig,
    /// Shim event adapter for converting events to ObservedEvents
    adapter: Option<ShimEventAdapter>,
}

impl TestOrchestrator {
    /// Create a new test orchestrator with default configuration.
    ///
    /// This sets up:
    /// - A temporary directory for the Unix socket
    /// - A CommandTraceBridge listening on the socket
    /// - Locates the shim library for injection
    pub async fn new() -> Result<Self> {
        Self::with_config(OrchestratorConfig::default()).await
    }

    /// Create a new test orchestrator with custom configuration.
    pub async fn with_config(config: OrchestratorConfig) -> Result<Self> {
        // Create temporary directory for socket
        let temp_dir = TempDir::new().context("Failed to create temp directory")?;

        // Create socket path
        let socket_path = temp_dir.path().join("cmdtrace.sock");

        // Find the shim library
        let shim_path = find_shim_path();
        info!("Using shim at: {}", shim_path.display());

        // Create bridge configuration
        let bridge_config = CommandTraceBridgeConfig {
            socket_path: socket_path.clone(),
        };

        // Create a broadcast channel for events
        let (event_tx, event_rx) = broadcast::channel(1024);

        // Start the bridge
        let bridge = CommandTraceBridge::start(bridge_config, event_tx)
            .await
            .context("Failed to start command trace bridge")?;

        info!("CommandTraceBridge started on {}", socket_path.display());

        // Create the shim event adapter for timeline tracking
        let workspace_path =
            config.working_dir.clone().unwrap_or_else(|| temp_dir.path().to_path_buf());
        let session_metadata =
            SessionMetadata::new(config.session_id.clone(), workspace_path.clone());
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);
        adapter.set_workspace_root(workspace_path);

        Ok(Self {
            bridge,
            socket_path,
            shim_path,
            _temp_dir: temp_dir,
            events: Vec::new(),
            event_rx,
            config,
            adapter: Some(adapter),
        })
    }

    /// Get the socket path for the command trace bridge.
    ///
    /// This is the path that should be passed to the shim via the
    /// `AH_CMDTRACE_SOCKET` environment variable.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Get the path to the shim library.
    pub fn shim_path(&self) -> &Path {
        &self.shim_path
    }

    /// Get the session ID.
    pub fn session_id(&self) -> &str {
        &self.config.session_id
    }

    /// Run a command under the shim with event capture.
    ///
    /// This injects the shim using LD_PRELOAD (Linux) or DYLD_INSERT_LIBRARIES (macOS)
    /// and captures all trace events generated during execution.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to run
    /// * `args` - Arguments to pass to the command
    ///
    /// # Returns
    ///
    /// A CommandResult containing exit status and output, or an error.
    pub async fn run_command(&mut self, command: &str, args: &[&str]) -> Result<CommandResult> {
        self.run_command_with_env(command, args, &[]).await
    }

    /// Run a command under the shim with additional environment variables.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to run
    /// * `args` - Arguments to pass to the command
    /// * `env` - Additional environment variables as (key, value) pairs
    pub async fn run_command_with_env(
        &mut self,
        command: &str,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Result<CommandResult> {
        // `shim_path_str` is only consumed on linux/macos where the shim
        // is injected via LD_PRELOAD / DYLD_INSERT_LIBRARIES.
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "macos")),
            allow(unused_variables)
        )]
        let shim_path_str = self.shim_path.to_string_lossy();
        let socket_path_str = self.socket_path.to_string_lossy();

        // Build the command with shim injection
        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args);

        // Set shim injection environment variables
        #[cfg(target_os = "linux")]
        cmd.env("LD_PRELOAD", shim_path_str.as_ref());

        #[cfg(target_os = "macos")]
        cmd.env("DYLD_INSERT_LIBRARIES", shim_path_str.as_ref());

        cmd.env("AH_CMDTRACE_SOCKET", socket_path_str.as_ref())
            .env("AH_CMDTRACE_LOG", "1");

        // Add custom environment variables
        for (key, value) in env {
            cmd.env(key, value);
        }

        // Set working directory if configured
        if let Some(ref working_dir) = self.config.working_dir {
            cmd.current_dir(working_dir);
        }

        info!("Running command: {} {:?}", command, args);

        // Execute with timeout
        let output_result = tokio::time::timeout(self.config.command_timeout, cmd.output()).await;

        let result = match output_result {
            Ok(Ok(output)) => CommandResult::from(output),
            Ok(Err(e)) => {
                return Err(e).context("Failed to execute command");
            }
            Err(_) => {
                warn!("Command timed out after {:?}", self.config.command_timeout);
                CommandResult {
                    exit_code: None,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    timed_out: true,
                }
            }
        };

        // Wait for events to drain
        self.drain_events().await;

        Ok(result)
    }

    /// Drain pending events from the bridge.
    ///
    /// This waits for `event_drain_time` and collects any events that arrive.
    pub async fn drain_events(&mut self) {
        let drain_until = tokio::time::Instant::now() + self.config.event_drain_time;

        loop {
            let remaining = drain_until.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }

            match tokio::time::timeout(remaining, self.event_rx.recv()).await {
                Ok(Ok(event)) => {
                    debug!("Received event: {:?}", event);
                    if let Some(test_event) = TestEvent::from_session_event(&event) {
                        self.events.push(test_event);
                    }
                    // Also process through the adapter
                    self.process_event_for_adapter(&event);
                }
                Ok(Err(broadcast::error::RecvError::Lagged(n))) => {
                    warn!("Event receiver lagged, missed {} events", n);
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    debug!("Event receiver closed");
                    break;
                }
                Err(_) => {
                    // Timeout - no more events in the drain window
                    break;
                }
            }
        }

        info!("Collected {} events during drain", self.events.len());
    }

    /// Process a SessionEvent through the ShimEventAdapter.
    fn process_event_for_adapter(&mut self, event: &SessionEvent) {
        if let Some(ref mut adapter) = self.adapter {
            match event {
                SessionEvent::CommandStart {
                    execution_id,
                    pid,
                    parent_pid,
                    cwd,
                    executable,
                    args,
                    ts: _,
                } => {
                    // Parse execution_id as command_id (it's stored as a string representation of u64)
                    let command_id = execution_id.parse::<u64>().unwrap_or(0);
                    let cmd_start = CommandStart {
                        command_id,
                        pid: *pid,
                        ppid: parent_pid.unwrap_or(0),
                        cwd: cwd.as_ref().map(|s| s.as_bytes().to_vec()).unwrap_or_default(),
                        executable: executable.as_bytes().to_vec(),
                        args: args.iter().map(|s| s.as_bytes().to_vec()).collect(),
                        env: vec![],
                        start_time_ns: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64,
                    };
                    adapter.on_command_start(cmd_start);
                }
                SessionEvent::CommandChunk {
                    execution_id,
                    is_stderr,
                    data,
                    ts: _,
                } => {
                    let command_id = execution_id.parse::<u64>().unwrap_or(0);
                    let chunk = CommandChunk {
                        command_id,
                        stream_type: if *is_stderr { 1 } else { 0 },
                        sequence_no: 0, // We don't track sequence numbers in this context
                        data: data.clone(),
                        pty_offset: None,
                        timestamp_ns: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64,
                    };
                    adapter.on_command_chunk(chunk);
                }
                SessionEvent::CommandEnd {
                    execution_id,
                    exit_code,
                    signal,
                    ts: _,
                } => {
                    let command_id = execution_id.parse::<u64>().unwrap_or(0);
                    let cmd_end = CommandEnd {
                        command_id,
                        exit_code: exit_code.unwrap_or(0) as u32,
                        signal: signal.unwrap_or(0) as u32,
                        end_time_ns: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64,
                    };
                    adapter.on_command_end(cmd_end);
                }
                SessionEvent::FileWrite {
                    execution_id,
                    file_path,
                    bytes_written,
                    is_create,
                    ts: _,
                } => {
                    let command_id = execution_id.parse::<u64>().unwrap_or(0);
                    let file_write = FileWrite {
                        command_id,
                        path: file_path.as_bytes().to_vec(),
                        bytes_written: *bytes_written,
                        is_create: *is_create,
                        timestamp_ns: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64,
                    };
                    adapter.on_file_write(file_write);
                }
                _ => {}
            }
        }
    }

    /// Get all collected events.
    pub fn events(&self) -> &[TestEvent] {
        &self.events
    }

    /// Take ownership of collected events, clearing the internal buffer.
    pub fn take_events(&mut self) -> Vec<TestEvent> {
        std::mem::take(&mut self.events)
    }

    /// Clear all collected events.
    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    /// Get the ShimEventAdapter for accessing the ObservedEventTimeline.
    ///
    /// This is useful for testing session forking scenarios where you need
    /// to verify the timeline contents.
    pub fn adapter(&self) -> Option<&ShimEventAdapter> {
        self.adapter.as_ref()
    }

    /// Take ownership of the ShimEventAdapter.
    ///
    /// This allows extracting the ObservedEventTimeline for session forking tests.
    pub fn take_adapter(&mut self) -> Option<ShimEventAdapter> {
        self.adapter.take()
    }

    /// Get the number of CommandStart events collected.
    pub fn command_start_count(&self) -> usize {
        self.events
            .iter()
            .filter(|e| matches!(e, TestEvent::CommandStart { .. }))
            .count()
    }

    /// Get the number of CommandEnd events collected.
    pub fn command_end_count(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, TestEvent::CommandEnd { .. })).count()
    }

    /// Get the number of FileWrite events collected.
    pub fn file_write_count(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, TestEvent::FileWrite { .. })).count()
    }

    /// Assert that a command was captured with the given executable.
    ///
    /// # Arguments
    ///
    /// * `executable` - The executable name to look for (can be a substring)
    ///
    /// # Returns
    ///
    /// The matching CommandStart event, or panics if not found.
    ///
    /// # Note
    ///
    /// On NixOS systems, many commands (like `echo`, `cat`) are implemented as
    /// symlinks to `coreutils` or similar multi-call binaries. In such cases,
    /// the executable path may be something like `/nix/store/.../coreutils`,
    /// but the actual command name (e.g., "echo") will be in `args[0]`.
    /// This function checks both the executable path AND args[0] to handle
    /// this case correctly.
    pub fn assert_command_captured(&self, executable: &str) -> &TestEvent {
        self.events
            .iter()
            .find(|e| {
                if let TestEvent::CommandStart {
                    executable: exec,
                    args,
                    ..
                } = e
                {
                    // Check if executable contains the search string
                    if exec.contains(executable) {
                        return true;
                    }
                    // Also check args[0] for NixOS-style multicall binaries
                    // (e.g., coreutils with "echo" as first arg)
                    if let Some(first_arg) = args.first() {
                        if first_arg.contains(executable) {
                            return true;
                        }
                    }
                    false
                } else {
                    false
                }
            })
            .unwrap_or_else(|| {
                panic!(
                    "Expected to find command containing '{}' in events: {:?}",
                    executable, self.events
                )
            })
    }

    /// Assert that a file write was captured for the given path.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to look for (can be a substring)
    ///
    /// # Returns
    ///
    /// The matching FileWrite event, or panics if not found.
    pub fn assert_file_write_captured(&self, path: &str) -> &TestEvent {
        self.events
            .iter()
            .find(|e| {
                if let TestEvent::FileWrite { path: p, .. } = e {
                    p.to_string_lossy().contains(path)
                } else {
                    false
                }
            })
            .unwrap_or_else(|| {
                panic!(
                    "Expected to find file write for path containing '{}' in events: {:?}",
                    path, self.events
                )
            })
    }

    /// Shutdown the bridge gracefully.
    pub async fn shutdown(self) {
        self.bridge.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_orchestrator_config_defaults() {
        let config = OrchestratorConfig::default();
        assert_eq!(config.command_timeout, DEFAULT_COMMAND_TIMEOUT);
        assert_eq!(config.event_drain_time, DEFAULT_EVENT_DRAIN_TIME);
        assert!(config.working_dir.is_none());
    }

    #[test]
    fn test_orchestrator_config_builder() {
        let config = OrchestratorConfig::with_session_id("test-session")
            .with_working_dir(PathBuf::from("/tmp/test"))
            .with_timeout(Duration::from_secs(60));

        assert_eq!(config.session_id, "test-session");
        assert_eq!(config.working_dir, Some(PathBuf::from("/tmp/test")));
        assert_eq!(config.command_timeout, Duration::from_secs(60));
    }

    #[test]
    fn test_command_result_success() {
        let result = CommandResult {
            exit_code: Some(0),
            stdout: b"hello".to_vec(),
            stderr: Vec::new(),
            timed_out: false,
        };
        assert!(result.success());
        assert_eq!(result.stdout_str(), "hello");
        assert_eq!(result.stderr_str(), "");

        let failed = CommandResult {
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr: b"error".to_vec(),
            timed_out: false,
        };
        assert!(!failed.success());
    }
}
