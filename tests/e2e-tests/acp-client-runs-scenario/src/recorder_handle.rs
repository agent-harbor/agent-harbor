// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handle for managing `ah agent record` subprocess in tests.
//!
//! This module provides infrastructure for using `ah agent record` as a PTY wrapper
//! in E2E tests. The recorder provides byte-perfect PTY capture with vt100 parsing,
//! IPC socket for snapshot notifications, and `.ahr` file output for replay/debugging.
//!
//! # Architecture
//!
//! ```text
//! Test Harness
//!     │
//!     └─► RecorderHandle (ah agent record)
//!         ├─► PTY master (wrapped agent)
//!         ├─► IPC socket (snapshot requests, input injection)
//!         ├─► .ahr output file (recording)
//!         └─► Task manager socket (event streaming)
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::recorder_handle::{RecorderHandle, RecorderOptions};
//! use std::path::PathBuf;
//!
//! let options = RecorderOptions {
//!     out_file: Some(PathBuf::from("/tmp/test.ahr")),
//!     task_manager_socket: Some(PathBuf::from("/tmp/events.sock")),
//!     headless: true,
//!     ..Default::default()
//! };
//!
//! let mut recorder = RecorderHandle::spawn(
//!     "opencode-local acp",
//!     &PathBuf::from("/tmp/workspace"),
//!     options,
//! ).await?;
//!
//! // Inject input to the agent via IPC
//! recorder.inject_input("Create a hello world file\n").await?;
//!
//! // Request a snapshot
//! let snapshot = recorder.request_snapshot("after_prompt").await?;
//!
//! // Cleanup
//! recorder.kill().await?;
//! ```
//!
//! # IPC Protocol
//!
//! The recorder exposes an IPC socket for:
//! - `InjectInput`: Send input bytes to the agent's PTY
//! - `RequestSnapshot`: Trigger a snapshot with optional label
//! - `GetState`: Query current terminal state
//!
//! See `specs/Public/ah-agent-record.md` for the full IPC protocol specification.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;
use tracing::{debug, info, warn};

/// Configuration options for the recorder.
#[derive(Debug, Clone, Default)]
pub struct RecorderOptions {
    /// Path to write the .ahr recording file.
    ///
    /// If not set, no recording file is created.
    pub out_file: Option<PathBuf>,

    /// Path to the task manager socket for event streaming.
    ///
    /// When set, events are streamed to this socket in addition to
    /// being recorded in the .ahr file.
    pub task_manager_socket: Option<PathBuf>,

    /// Run in headless mode (no live viewer UI).
    ///
    /// Should be true for automated tests.
    pub headless: bool,

    /// Custom IPC socket path.
    ///
    /// If not set, a temporary socket is created automatically.
    pub ipc_socket: Option<PathBuf>,

    /// Environment variables to pass to the agent.
    pub env_vars: Vec<(String, String)>,

    /// Terminal size (columns).
    pub cols: Option<u16>,

    /// Terminal size (rows).
    pub rows: Option<u16>,

    /// Agent-software identifier passed to `ah agent record --agent-software`.
    ///
    /// Selects the native-TUI question recognizer the recorder's question pipe
    /// (Agent-Question-Automation M12) uses for this recording. `None` leaves the
    /// pipe inert.
    pub agent_software: Option<String>,

    /// Enable the recorder's unattended native-TUI question pipe
    /// (`--native-tui-auto-answer`): the Manager answers a rendered question by
    /// injecting the selection keystrokes into the PTY.
    pub native_tui_auto_answer: bool,
}

/// Response from a snapshot request.
#[derive(Debug, Clone)]
pub struct SnapshotResponse {
    /// Byte offset in the PTY stream at snapshot time.
    pub byte_offset: u64,

    /// Terminal line number at snapshot time.
    pub line_number: u32,

    /// Current terminal screen content (if captured).
    pub screen_content: Option<String>,

    /// Timestamp of the snapshot.
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl Default for SnapshotResponse {
    fn default() -> Self {
        Self {
            byte_offset: 0,
            line_number: 0,
            screen_content: None,
            timestamp: chrono::Utc::now(),
        }
    }
}

/// Handle for a running `ah agent record` process.
///
/// The process is automatically killed when this handle is dropped.
pub struct RecorderHandle {
    /// The recorder process.
    process: Child,

    /// IPC socket path for communication.
    ipc_socket: PathBuf,

    /// Whether we own the IPC socket (should clean up on drop).
    owns_ipc_socket: bool,

    /// Task manager socket for event streaming (if configured).
    task_manager_socket: Option<PathBuf>,

    /// Path to .ahr output file (if recording).
    ahr_file: Option<PathBuf>,

    /// Process stdin for direct input (fallback if IPC not available).
    stdin: Option<tokio::process::ChildStdin>,

    /// Process stderr reader for log capture.
    stderr_task: Option<tokio::task::JoinHandle<()>>,
}

// Manual Debug implementation because Child, ChildStdin, and JoinHandle don't implement Debug
impl std::fmt::Debug for RecorderHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecorderHandle")
            .field("ipc_socket", &self.ipc_socket)
            .field("owns_ipc_socket", &self.owns_ipc_socket)
            .field("task_manager_socket", &self.task_manager_socket)
            .field("ahr_file", &self.ahr_file)
            .field("pid", &self.process.id())
            .finish()
    }
}

impl RecorderHandle {
    /// Spawn a new `ah agent record` process.
    ///
    /// # Arguments
    ///
    /// * `agent_cmd` - Command to launch the agent (passed after --)
    /// * `working_dir` - Working directory for the agent
    /// * `options` - Configuration options for the recorder
    ///
    /// # Returns
    ///
    /// A handle to the running recorder process.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The `ah` binary is not found
    /// - The process fails to spawn
    /// - The IPC socket cannot be created or connected
    pub async fn spawn(
        agent_cmd: &str,
        working_dir: &Path,
        options: RecorderOptions,
    ) -> Result<Self> {
        info!("Spawning ah agent record for command: {}", agent_cmd);

        // Determine IPC socket path
        let (ipc_socket, owns_ipc_socket) = if let Some(ref path) = options.ipc_socket {
            (path.clone(), false)
        } else {
            // Create a temporary socket path
            let socket_path = std::env::temp_dir().join(format!(
                "ah-record-{}.sock",
                uuid::Uuid::new_v4().as_simple()
            ));
            (socket_path, true)
        };

        // Resolve `ah` to the workspace target binary, not the system PATH copy.
        // On Nix-managed dev workstations the system PATH may carry a stale `ah`
        // that lacks current subcommands.
        let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
            .context("resolve workspace ah binary for recorder")?;

        // Build command
        let mut cmd = Command::new(&ah_bin);
        cmd.arg("agent").arg("record");

        // Add options
        if let Some(ref out) = options.out_file {
            cmd.arg("--out-file").arg(out);
        }

        if let Some(ref socket) = options.task_manager_socket {
            cmd.arg("--task-manager-socket").arg(socket);
        }

        cmd.arg("--ipc-socket").arg(&ipc_socket);

        if options.headless {
            cmd.arg("--headless");
        }

        if let Some(cols) = options.cols {
            cmd.arg("--cols").arg(cols.to_string());
        }

        if let Some(rows) = options.rows {
            cmd.arg("--rows").arg(rows.to_string());
        }

        // Native-TUI question pipe (Agent-Question-Automation M12): thread the
        // agent identity so the recorder selects the right recognizer, and enable
        // unattended auto-answer when requested.
        if let Some(ref agent_software) = options.agent_software {
            cmd.arg("--agent-software").arg(agent_software);
        }
        if options.native_tui_auto_answer {
            cmd.arg("--native-tui-auto-answer");
        }

        // Add environment variables
        for (key, value) in &options.env_vars {
            cmd.env(key, value);
        }

        // Add the agent command after --
        cmd.arg("--").arg("sh").arg("-c").arg(agent_cmd);

        cmd.current_dir(working_dir);

        // Configure stdio
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        debug!(
            "Spawning recorder with IPC socket: {}",
            ipc_socket.display()
        );

        let mut process = cmd.spawn().context("Failed to spawn ah agent record")?;
        let pid = process.id();

        info!(
            pid = pid,
            ipc_socket = %ipc_socket.display(),
            "ah agent record process spawned"
        );

        // Capture stdin
        let stdin = process.stdin.take();

        // Capture stderr for logging
        let stderr = process.stderr.take().map(|stderr| {
            let reader = BufReader::new(stderr);
            tokio::spawn(async move {
                let mut lines = reader.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    debug!("ah agent record stderr: {}", line);
                }
            })
        });

        // Wait for IPC socket to be ready
        Self::wait_for_ipc_socket(&ipc_socket, Duration::from_secs(10)).await?;

        Ok(Self {
            process,
            ipc_socket,
            owns_ipc_socket,
            task_manager_socket: options.task_manager_socket,
            ahr_file: options.out_file,
            stdin,
            stderr_task: stderr,
        })
    }

    /// Wait for the IPC socket to become available.
    ///
    /// Uses a try-connect loop instead of checking filesystem presence, since
    /// Windows named pipes have no filesystem entry to check.
    async fn wait_for_ipc_socket(socket_path: &Path, timeout_duration: Duration) -> Result<()> {
        let start = tokio::time::Instant::now();

        loop {
            match ah_ipc::connect(socket_path).await {
                Ok(_) => {
                    debug!("IPC socket ready: {}", socket_path.display());
                    return Ok(());
                }
                Err(e) => {
                    debug!("IPC socket not ready: {}", e);
                }
            }

            if start.elapsed() > timeout_duration {
                bail!("Timeout waiting for IPC socket: {}", socket_path.display());
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Get the IPC socket path.
    pub fn ipc_socket(&self) -> &Path {
        &self.ipc_socket
    }

    /// Get the task manager socket path (if configured).
    pub fn task_manager_socket(&self) -> Option<&Path> {
        self.task_manager_socket.as_deref()
    }

    /// Get the .ahr output file path (if recording).
    pub fn ahr_file(&self) -> Option<&Path> {
        self.ahr_file.as_deref()
    }

    /// Get the process ID.
    pub fn pid(&self) -> Option<u32> {
        self.process.id()
    }

    /// Inject input to the agent via IPC.
    ///
    /// This sends input bytes to the agent's PTY, simulating keyboard input.
    ///
    /// # Arguments
    ///
    /// * `input` - The input string to inject (can include newlines, control chars)
    ///
    /// # Returns
    ///
    /// * `Ok(())` if the input was sent successfully
    /// * `Err` if the IPC socket connection fails
    pub async fn inject_input(&mut self, input: &str) -> Result<()> {
        debug!("Injecting input via IPC: {:?}", input);

        let mut socket = ah_ipc::connect(&self.ipc_socket)
            .await
            .context("Failed to connect to IPC socket")?;

        // Send InjectInput message (simple JSON protocol for now)
        // A production implementation would use SSZ encoding per ah-agent-record.md spec
        let message = serde_json::json!({
            "type": "InjectInput",
            "data": input
        });

        let payload = serde_json::to_vec(&message)?;
        socket.write_all(&payload).await?;
        socket.write_all(b"\n").await?;
        socket.flush().await?;

        Ok(())
    }

    /// Request a snapshot via IPC.
    ///
    /// This triggers the recorder to capture the current terminal state
    /// and record a snapshot marker in the .ahr file.
    ///
    /// # Arguments
    ///
    /// * `label` - Optional label for the snapshot (e.g., "before_tool_call")
    ///
    /// # Returns
    ///
    /// A `SnapshotResponse` with details about the captured state.
    pub async fn request_snapshot(&mut self, label: &str) -> Result<SnapshotResponse> {
        debug!("Requesting snapshot via IPC: label={}", label);

        let mut socket = ah_ipc::connect(&self.ipc_socket)
            .await
            .context("Failed to connect to IPC socket")?;

        // Send RequestSnapshot message
        let message = serde_json::json!({
            "type": "RequestSnapshot",
            "label": label
        });

        let payload = serde_json::to_vec(&message)?;
        socket.write_all(&payload).await?;
        socket.write_all(b"\n").await?;
        socket.flush().await?;

        // Read response
        let mut reader = BufReader::new(socket);
        let mut response_line = String::new();
        reader.read_line(&mut response_line).await?;

        // Parse response (placeholder - real implementation would parse SSZ)
        let response: serde_json::Value = serde_json::from_str(&response_line)?;

        Ok(SnapshotResponse {
            byte_offset: response.get("byte_offset").and_then(|v| v.as_u64()).unwrap_or(0),
            line_number: response.get("line_number").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            screen_content: response
                .get("screen_content")
                .and_then(|v| v.as_str())
                .map(String::from),
            timestamp: chrono::Utc::now(),
        })
    }

    /// Send input directly via stdin (fallback if IPC not available).
    ///
    /// This is a simpler method that doesn't go through the IPC socket.
    /// Use `inject_input` for more reliable input injection.
    pub async fn send_stdin(&mut self, input: &str) -> Result<()> {
        if let Some(ref mut stdin) = self.stdin {
            stdin.write_all(input.as_bytes()).await?;
            stdin.flush().await?;
            Ok(())
        } else {
            bail!("stdin not available");
        }
    }

    /// Check if the recorder process is still running.
    pub fn is_running(&mut self) -> bool {
        match self.process.try_wait() {
            Ok(None) => true,     // Still running
            Ok(Some(_)) => false, // Exited
            Err(_) => false,      // Error checking status
        }
    }

    /// Wait for the recorder to exit with a timeout.
    pub async fn wait_timeout(
        &mut self,
        timeout_duration: Duration,
    ) -> Result<std::process::ExitStatus> {
        timeout(timeout_duration, self.process.wait())
            .await
            .context("Timeout waiting for recorder to exit")?
            .context("Failed to wait for recorder")
    }

    /// Kill the recorder process.
    ///
    /// Sends SIGTERM and waits for graceful shutdown.
    pub async fn kill(&mut self) -> Result<()> {
        info!(pid = self.pid(), "Killing ah agent record process");

        // Send SIGTERM
        self.process.kill().await.context("Failed to kill recorder")?;

        // Wait for exit with timeout
        match timeout(Duration::from_secs(5), self.process.wait()).await {
            Ok(Ok(status)) => {
                info!(
                    pid = self.pid(),
                    status = %status,
                    "ah agent record exited"
                );
            }
            Ok(Err(e)) => {
                warn!(
                    pid = self.pid(),
                    error = %e,
                    "Error waiting for recorder to exit"
                );
            }
            Err(_) => {
                warn!(pid = self.pid(), "Recorder did not exit within timeout");
            }
        }

        // Wait for stderr task
        if let Some(task) = self.stderr_task.take() {
            let _ = timeout(Duration::from_secs(1), task).await;
        }

        Ok(())
    }
}

impl Drop for RecorderHandle {
    fn drop(&mut self) {
        // Try to kill the process synchronously
        if let Some(pid) = self.process.id() {
            debug!(pid, "Dropping RecorderHandle, killing process");
            let _ = self.process.start_kill();
        }

        // Clean up IPC socket if we own it
        if self.owns_ipc_socket && self.ipc_socket.exists() {
            debug!("Cleaning up IPC socket: {}", self.ipc_socket.display());
            let _ = std::fs::remove_file(&self.ipc_socket);
        }
    }
}

/// Builder for RecorderHandle with fluent API.
#[derive(Debug, Clone, Default)]
pub struct RecorderBuilder {
    /// The agent command to record.
    pub agent_cmd: Option<String>,

    /// The working directory for the agent.
    pub working_dir: Option<PathBuf>,

    /// Configuration options for the recorder.
    pub options: RecorderOptions,
}

impl RecorderBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the agent command to record.
    pub fn agent_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.agent_cmd = Some(cmd.into());
        self
    }

    /// Set the working directory.
    pub fn working_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// Set the output .ahr file path.
    pub fn out_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.options.out_file = Some(path.into());
        self
    }

    /// Set the task manager socket path.
    pub fn task_manager_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.options.task_manager_socket = Some(path.into());
        self
    }

    /// Enable headless mode.
    pub fn headless(mut self) -> Self {
        self.options.headless = true;
        self
    }

    /// Set custom IPC socket path.
    pub fn ipc_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.options.ipc_socket = Some(path.into());
        self
    }

    /// Add an environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.options.env_vars.push((key.into(), value.into()));
        self
    }

    /// Set terminal columns.
    pub fn cols(mut self, cols: u16) -> Self {
        self.options.cols = Some(cols);
        self
    }

    /// Set terminal rows.
    pub fn rows(mut self, rows: u16) -> Self {
        self.options.rows = Some(rows);
        self
    }

    /// Spawn the recorder process.
    pub async fn spawn(self) -> Result<RecorderHandle> {
        let agent_cmd = self.agent_cmd.context("agent_cmd is required")?;
        let working_dir = self.working_dir.unwrap_or_else(|| PathBuf::from("."));

        RecorderHandle::spawn(&agent_cmd, &working_dir, self.options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests RecorderOptions default values.
    #[test]
    fn test_recorder_options_default() {
        let options = RecorderOptions::default();
        assert!(options.out_file.is_none());
        assert!(options.task_manager_socket.is_none());
        assert!(!options.headless);
        assert!(options.ipc_socket.is_none());
        assert!(options.env_vars.is_empty());
    }

    /// Tests RecorderBuilder fluent API.
    #[test]
    fn test_recorder_builder_fluent() {
        let builder = RecorderBuilder::new()
            .agent_cmd("mock-agent")
            .working_dir("/tmp")
            .out_file("/tmp/test.ahr")
            .headless()
            .cols(120)
            .rows(40);

        assert_eq!(builder.agent_cmd, Some("mock-agent".to_string()));
        assert_eq!(builder.working_dir, Some(PathBuf::from("/tmp")));
        assert_eq!(
            builder.options.out_file,
            Some(PathBuf::from("/tmp/test.ahr"))
        );
        assert!(builder.options.headless);
        assert_eq!(builder.options.cols, Some(120));
        assert_eq!(builder.options.rows, Some(40));
    }

    /// Tests RecorderBuilder fails without agent_cmd.
    #[tokio::test]
    async fn test_recorder_builder_requires_agent_cmd() {
        let result = RecorderBuilder::new().working_dir("/tmp").spawn().await;

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("agent_cmd"));
    }

    /// Tests SnapshotResponse default values.
    #[test]
    fn test_snapshot_response_default() {
        let response = SnapshotResponse::default();
        assert_eq!(response.byte_offset, 0);
        assert_eq!(response.line_number, 0);
        assert!(response.screen_content.is_none());
    }
}
