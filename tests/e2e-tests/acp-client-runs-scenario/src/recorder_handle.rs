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
//!         ├─► session socket (input injection via TaskManagerMessage)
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
//! // Inject input to the agent via the session socket
//! recorder.inject_input("Create a hello world file\n").await?;
//!
//! // Cleanup
//! recorder.kill().await?;
//! ```
//!
//! # Session-socket protocol
//!
//! Input injection speaks the CURRENT `ah agent record` wire protocol: the
//! recorder binds a **session socket** (`--session-socket <path>`,
//! `setup_session_socket` in `crates/ah-tui/src/record.rs`) and reads
//! length-prefixed SSZ [`TaskManagerMessage`] frames from any follower that
//! connects. To inject keystrokes the handle connects to that socket and writes
//! a [`TaskManagerMessage::InjectInput`] frame (4-byte little-endian length
//! prefix + SSZ payload); the recorder forwards the bytes to the wrapped agent's
//! PTY. The obsolete `--ipc-socket` + JSON inject protocol no longer exists on
//! the `ah agent record` CLI and has been removed here.

use ah_core::task_manager_wire::TaskManagerMessage;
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

    /// Custom session socket path (passed to `ah agent record --session-socket`).
    ///
    /// If not set, a temporary socket path is created automatically. The
    /// recorder binds this socket and reads length-prefixed SSZ
    /// [`TaskManagerMessage`] frames from it for input injection.
    pub session_socket: Option<PathBuf>,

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

    /// Pass `--no-monitoring` to the recorder, which disables request/command
    /// monitoring — most importantly the LD_PRELOAD command-trace shim
    /// (`libah_command_trace_shim`) that is otherwise injected into every agent
    /// child process. For Bun/Ink agents (amp) the shim both floods the PTY with
    /// its own INFO logging (corrupting the render the question recognizer reads)
    /// AND hooks every syscall of the runtime, ballooning the RivetKit bootstrap
    /// far past the composer-ready settle so the injected prompt is dropped. The
    /// native-TUI question pipe (`--agent-software` + `--native-tui-auto-answer`)
    /// is INDEPENDENT of monitoring, so it stays fully functional.
    pub no_monitoring: bool,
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

    /// Session socket path for input injection (`--session-socket`).
    session_socket: PathBuf,

    /// Whether we own the session socket (should clean up on drop).
    owns_session_socket: bool,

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
            .field("session_socket", &self.session_socket)
            .field("owns_session_socket", &self.owns_session_socket)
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

        // Determine session socket path (passed as `--session-socket`).
        let (session_socket, owns_session_socket) = if let Some(ref path) = options.session_socket {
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

        // Current `ah agent record` CLI: `--session-socket` binds the socket that
        // followers (and this handle) connect to for length-prefixed SSZ
        // `TaskManagerMessage` frames (input injection / resize). The old
        // `--ipc-socket` + JSON protocol no longer exists.
        cmd.arg("--session-socket").arg(&session_socket);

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
        if options.no_monitoring {
            cmd.arg("--no-monitoring");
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
            "Spawning recorder with session socket: {}",
            session_socket.display()
        );

        let mut process = cmd.spawn().context("Failed to spawn ah agent record")?;
        let pid = process.id();

        info!(
            pid = pid,
            session_socket = %session_socket.display(),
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

        // Wait for the session socket to be ready
        Self::wait_for_session_socket(&session_socket, Duration::from_secs(10)).await?;

        Ok(Self {
            process,
            session_socket,
            owns_session_socket,
            task_manager_socket: options.task_manager_socket,
            ahr_file: options.out_file,
            stdin,
            stderr_task: stderr,
        })
    }

    /// Wait for the session socket to become available.
    ///
    /// Uses a try-connect loop instead of checking filesystem presence, since
    /// Windows named pipes have no filesystem entry to check.
    async fn wait_for_session_socket(socket_path: &Path, timeout_duration: Duration) -> Result<()> {
        let start = tokio::time::Instant::now();

        loop {
            match ah_ipc::connect(socket_path).await {
                Ok(_) => {
                    debug!("Session socket ready: {}", socket_path.display());
                    return Ok(());
                }
                Err(e) => {
                    debug!("Session socket not ready: {}", e);
                }
            }

            if start.elapsed() > timeout_duration {
                bail!(
                    "Timeout waiting for session socket: {}",
                    socket_path.display()
                );
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Get the session socket path (`--session-socket`).
    pub fn session_socket(&self) -> &Path {
        &self.session_socket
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

    /// Inject input to the agent via the session socket.
    ///
    /// This sends input bytes to the agent's PTY, simulating keyboard input,
    /// using the CURRENT `ah agent record` wire protocol: a length-prefixed SSZ
    /// [`TaskManagerMessage::InjectInput`] frame written to the recorder's
    /// `--session-socket`. The recorder's `setup_session_socket` reader decodes
    /// the frame and forwards the raw bytes to the wrapped agent's PTY.
    ///
    /// The bytes are injected verbatim (no implicit newline): callers append a
    /// trailing `\n` themselves when they want to simulate the Enter key.
    ///
    /// # Arguments
    ///
    /// * `input` - The input string to inject (can include newlines, control chars)
    ///
    /// # Returns
    ///
    /// * `Ok(())` if the input was sent successfully
    /// * `Err` if the session socket connection fails
    pub async fn inject_input(&mut self, input: &str) -> Result<()> {
        debug!("Injecting input via session socket: {:?}", input);

        let mut socket = ah_ipc::connect(&self.session_socket)
            .await
            .context("Failed to connect to session socket")?;

        // Current protocol: length-prefixed SSZ TaskManagerMessage. The recorder
        // reads these frames from the session socket (record.rs
        // `setup_session_socket`) and forwards InjectInput bytes to the PTY.
        let frame =
            TaskManagerMessage::InjectInput(input.as_bytes().to_vec()).to_length_prefixed_bytes();
        socket.write_all(&frame).await.context("write InjectInput frame")?;
        socket.flush().await?;

        Ok(())
    }

    /// Deliver a human answer (Agent-Question-Automation M14 human path) to the
    /// currently PARKED native-TUI question, via a length-prefixed SSZ
    /// [`TaskManagerMessage::DeliverQuestionAnswer`] frame. Unlike [`inject_input`]
    /// (raw PTY bytes), the recorder routes this to the native-TUI question pipe's
    /// `deliver_answer` (recognize → drive → confirm), so the answer is the option
    /// LABEL (e.g. `"JWT"`), not keystrokes, and a `SessionResumed { Human }` is
    /// emitted when it lands.
    ///
    /// [`inject_input`]: RecorderHandle::inject_input
    pub async fn deliver_question_answer(&mut self, answer: &str) -> Result<()> {
        debug!(
            "Delivering human question answer via session socket: {:?}",
            answer
        );
        let mut socket = ah_ipc::connect(&self.session_socket)
            .await
            .context("Failed to connect to session socket")?;
        let frame = TaskManagerMessage::DeliverQuestionAnswer(answer.as_bytes().to_vec())
            .to_length_prefixed_bytes();
        socket.write_all(&frame).await.context("write DeliverQuestionAnswer frame")?;
        socket.flush().await?;
        Ok(())
    }

    /// Send input directly via stdin (fallback if the session socket is unavailable).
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

        // Clean up the session socket if we own it
        if self.owns_session_socket && self.session_socket.exists() {
            debug!(
                "Cleaning up session socket: {}",
                self.session_socket.display()
            );
            let _ = std::fs::remove_file(&self.session_socket);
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

    /// Set custom session socket path (`--session-socket`).
    pub fn session_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.options.session_socket = Some(path.into());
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
        assert!(options.session_socket.is_none());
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
