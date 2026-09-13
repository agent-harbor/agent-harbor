// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process handle for managing `ah acp` client lifecycle in tests.
//!
//! This module provides infrastructure for starting and managing `ah acp` client
//! processes that connect to a pre-existing access-point daemon. This enables
//! testing of the client command's behavior in daemon mode without relying on
//! automatic daemon spawning (which uses `setsid()` and is hard to track).
//!
//! # Architecture
//!
//! The client is started as a child process with explicit CLI arguments, including
//! `--daemonize never` to prevent automatic daemon spawning. The test harness
//! communicates with the client via stdin/stdout using ACP JSON-RPC messages.
//!
//! ```text
//! Test Harness
//!     │
//!     ├─► AccessPointHandle (managed daemon)
//!     │   └─► UDS socket /tmp/test-daemon.sock
//!     │
//!     └─► AcpClientHandle (ah acp server --daemonize never)
//!         ├─► stdin: Test writes ACP JSON-RPC
//!         └─► stdout: Test reads ACP JSON-RPC
//! ```
//!
//! # Usage
//!
//! ```no_run
//! use acp_client_handle::AcpClientHandle;
//! use access_point_handle::AccessPointHandle;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let socket_path = PathBuf::from("/tmp/test-daemon.sock");
//!
//! // Start managed daemon (access-point)
//! let mut daemon = AccessPointHandle::builder(&socket_path)
//!     .agent_cmd("mock-agent --scenario /tmp/scenario.yaml")
//!     .disable_standard_agents()
//!     .spawn()
//!     .await?;
//! daemon.wait_for_ready().await?;
//!
//! // Start ah acp client that connects to the daemon
//! let mut client = AcpClientHandle::builder()
//!     .endpoint(socket_path)
//!     .daemonize_never()  // Don't auto-spawn daemon
//!     .spawn()
//!     .await?;
//!
//! // Send ACP message to client via stdin
//! client.send_json_rpc(serde_json::json!({
//!     "jsonrpc": "2.0",
//!     "id": 1,
//!     "method": "initialize",
//!     "params": {}
//! })).await?;
//!
//! // Receive response from client via stdout
//! let response = client.recv_json_rpc().await?;
//!
//! // Cleanup
//! client.kill().await?;
//! daemon.kill().await?;
//! # Ok(())
//! # }
//! ```

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;
use tracing::{debug, info, warn};

/// Builder for configuring an `ah acp` client process.
///
/// The builder supports two modes:
///
/// 1. **Daemon Mode**: Connect to an existing access-point daemon via UDS socket.
///    Use `.endpoint()` to specify the socket path.
///
/// 2. **Bridge Mode**: Wrap an upstream ACP agent, executing tool calls through
///    Agent Harbor infrastructure (sandbox, working copies, etc.).
///    Use `.acp_agent_cmd()` to specify the upstream agent command.
///
/// # Bridge Mode
///
/// In bridge mode, `ah acp` acts as a bridge between the test harness and an
/// upstream agent:
///
/// ```text
/// Test Harness ─► ah acp (bridge) ─► Upstream Agent (OpenCode, Codex, etc.)
///                    │
///                    └──► Agent Harbor (sandbox, working copies, snapshots)
/// ```
///
/// This enables testing of:
/// - Tool execution through the Agent Harbor tool runner
/// - Sandbox isolation with real tool calls
/// - Working copy provisioning (overlay, git_worktree, snapshot)
/// - Filesystem snapshot integration
#[derive(Debug, Clone)]
pub struct AcpClientBuilder {
    /// The UDS socket endpoint to connect to.
    pub endpoint: Option<PathBuf>,

    /// Daemonize mode for the `ah acp` process.
    pub daemonize: DaemonizeMode,

    /// Whether to log to stdout for debugging.
    pub log_to_stdout: bool,

    /// Remote REST server URL for REST bridge mode.
    ///
    /// When set, `ah acp` connects to a remote Agent Harbor server
    /// instead of a local daemon. This enables testing against
    /// remote task execution infrastructure.
    pub remote_server: Option<String>,

    /// Upstream ACP agent command for bridge mode.
    ///
    /// When set, `ah acp` spawns this command and acts as a bridge,
    /// wrapping the agent's tool calls through Agent Harbor infrastructure.
    /// Format: "opencode-local acp" or "mock-agent --scenario /path/to/scenario.yaml"
    pub acp_agent_cmd: Option<String>,

    /// Working copy mode for bridge mode.
    ///
    /// Controls filesystem isolation when executing agent commands:
    /// - "in_place": Direct execution (no isolation)
    /// - "git_worktree": Git worktree isolation
    /// - "overlay": OverlayFS/AgentHarborFS copy-on-write
    /// - "snapshot": ZFS/Btrfs snapshot
    pub working_copy_mode: Option<String>,

    /// Working directory for the agent in bridge mode.
    pub working_dir: Option<PathBuf>,
}

/// Daemon spawning mode for `ah acp`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaemonizeMode {
    /// Auto-spawn daemon if not running (default behavior)
    #[default]
    Auto,
    /// Never spawn daemon, fail if not running
    Never,
    /// Disable auto-spawning and inline fallback.
    Disabled,
}

impl std::fmt::Display for DaemonizeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => write!(f, "auto"),
            Self::Never => write!(f, "never"),
            Self::Disabled => write!(f, "disabled"),
        }
    }
}

impl AcpClientBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self {
            endpoint: None,
            daemonize: DaemonizeMode::default(),
            log_to_stdout: false,
            remote_server: None,
            acp_agent_cmd: None,
            working_copy_mode: None,
            working_dir: None,
        }
    }

    /// Set the endpoint (UDS socket path) to connect to
    pub fn endpoint(mut self, path: impl Into<PathBuf>) -> Self {
        self.endpoint = Some(path.into());
        self
    }

    /// Set daemonize mode
    pub fn daemonize(mut self, mode: DaemonizeMode) -> Self {
        self.daemonize = mode;
        self
    }

    /// Convenience: Set daemonize mode to Never (for testing)
    pub fn daemonize_never(mut self) -> Self {
        self.daemonize = DaemonizeMode::Never;
        self
    }

    /// Convenience: Set daemonize mode to Auto
    pub fn daemonize_auto(mut self) -> Self {
        self.daemonize = DaemonizeMode::Auto;
        self
    }

    /// Convenience: Set daemonize mode to Disabled.
    pub fn daemonize_disabled(mut self) -> Self {
        self.daemonize = DaemonizeMode::Disabled;
        self
    }

    /// Enable logging to stdout for debugging
    pub fn log_to_stdout(mut self) -> Self {
        self.log_to_stdout = true;
        self
    }

    /// Set the remote REST server URL for REST bridge mode.
    ///
    /// When set, `ah acp` connects to a remote Agent Harbor server.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let client = AcpClientHandle::builder()
    ///     .remote_server("http://localhost:8080")
    ///     .daemonize_never()
    ///     .spawn()
    ///     .await?;
    /// ```
    pub fn remote_server(mut self, url: impl Into<String>) -> Self {
        self.remote_server = Some(url.into());
        self
    }

    /// Set the upstream ACP agent command for bridge mode.
    ///
    /// When set, `ah acp` spawns this command and acts as a bridge,
    /// wrapping the agent's tool calls through Agent Harbor infrastructure.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let client = AcpClientHandle::builder()
    ///     .acp_agent_cmd("opencode-local acp")
    ///     .working_dir("/tmp/workspace")
    ///     .daemonize_never()
    ///     .spawn()
    ///     .await?;
    /// ```
    pub fn acp_agent_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.acp_agent_cmd = Some(cmd.into());
        self
    }

    /// Set the working copy mode for bridge mode.
    ///
    /// Controls filesystem isolation when executing agent commands:
    /// - "in_place": Direct execution (no isolation)
    /// - "git_worktree": Git worktree isolation
    /// - "overlay": OverlayFS/AgentHarborFS copy-on-write
    /// - "snapshot": ZFS/Btrfs snapshot
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let client = AcpClientHandle::builder()
    ///     .acp_agent_cmd("opencode-local acp")
    ///     .working_copy_mode("git_worktree")
    ///     .spawn()
    ///     .await?;
    /// ```
    pub fn working_copy_mode(mut self, mode: impl Into<String>) -> Self {
        self.working_copy_mode = Some(mode.into());
        self
    }

    /// Set the working directory for the agent in bridge mode.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let client = AcpClientHandle::builder()
    ///     .acp_agent_cmd("opencode-local acp")
    ///     .working_dir("/path/to/workspace")
    ///     .spawn()
    ///     .await?;
    /// ```
    pub fn working_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// Check if this builder is configured for bridge mode.
    ///
    /// Bridge mode is enabled when `acp_agent_cmd` or `remote_server` is set.
    pub fn is_bridge_mode(&self) -> bool {
        self.acp_agent_cmd.is_some() || self.remote_server.is_some()
    }

    /// Build the `ah` CLI arguments for this client.
    ///
    /// Daemon/REST tunnel mode uses the production `ah acp server ...` shape.
    /// Keeping this construction centralized prevents regressions to the old
    /// `ah acp --endpoint ...` form, where `--endpoint` was a top-level ACP
    /// option rather than an option of the `server` subcommand.
    pub fn command_args(&self) -> Result<Vec<String>> {
        if let Some(agent_cmd) = &self.acp_agent_cmd {
            if self.remote_server.is_some() {
                bail!("remote_server is not supported with acp_agent_cmd bridge mode");
            }

            let mut args = vec![
                "acp".to_string(),
                "client".to_string(),
                "--acp-agent-cmd".to_string(),
                agent_cmd.clone(),
            ];

            if let Some(mode) = &self.working_copy_mode {
                args.extend(["--working-copy".to_string(), mode.clone()]);
            }

            return Ok(args);
        }

        let mut args = vec!["acp".to_string(), "server".to_string()];

        if let Some(remote) = &self.remote_server {
            args.extend(["--remote-server".to_string(), remote.clone()]);
        }

        if let Some(endpoint) = &self.endpoint {
            args.extend([
                "--endpoint".to_string(),
                endpoint.display().to_string(),
                "--uds".to_string(),
            ]);
        } else if self.remote_server.is_none() {
            bail!("endpoint must be specified for daemon mode");
        }

        args.extend(["--daemonize".to_string(), self.daemonize.to_string()]);
        Ok(args)
    }

    /// Spawn the `ah acp` client process.
    ///
    /// This method supports two modes:
    ///
    /// 1. **Daemon Mode**: Requires `endpoint` to be set. Connects to an existing
    ///    access-point daemon.
    ///
    /// 2. **Bridge Mode**: Requires `acp_agent_cmd` or `remote_server` to be set.
    ///    Spawns `ah acp` as a bridge to the upstream agent or server.
    pub async fn spawn(self) -> Result<AcpClientHandle> {
        let is_bridge_mode = self.is_bridge_mode();
        let args = self.command_args()?;
        let endpoint = self.endpoint.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!(
                "ah-acp-bridge-{}.sock",
                uuid::Uuid::new_v4().as_simple()
            ))
        });

        info!(
            endpoint = %endpoint.display(),
            daemonize = %self.daemonize,
            bridge_mode = is_bridge_mode,
            "spawning ah acp client process"
        );

        // Resolve `ah` to the workspace target binary, not the system PATH copy.
        // On Nix-managed dev workstations the system PATH may carry a stale `ah`
        // that lacks current subcommands.
        let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
            .context("resolve workspace ah binary for acp client")?;

        // Spawn the process
        let mut command = Command::new(&ah_bin);
        command.args(&args);

        // Set working directory if specified (used in bridge mode)
        if let Some(ref working_dir) = self.working_dir {
            command.current_dir(working_dir);
        }

        // Configure stdio - we need stdin/stdout for ACP communication
        command.stdin(Stdio::piped());
        command.stdout(Stdio::piped());

        if self.log_to_stdout {
            command.stderr(Stdio::inherit());
        } else {
            command.stderr(Stdio::piped());
        }

        let mut child = command.spawn().context("failed to spawn ah acp")?;

        // Capture stdin/stdout handles
        let stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("failed to capture stdin"))?;
        let stdout =
            child.stdout.take().ok_or_else(|| anyhow::anyhow!("failed to capture stdout"))?;

        // Capture stderr for diagnostics
        let stderr = if !self.log_to_stdout {
            child.stderr.take().map(|stderr| {
                let reader = BufReader::new(stderr);
                tokio::spawn(async move {
                    let mut lines = reader.lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        debug!("ah acp stderr: {}", line);
                    }
                })
            })
        } else {
            None
        };

        info!(pid = child.id(), "ah acp client process spawned");

        Ok(AcpClientHandle {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_task: stderr,
            endpoint,
        })
    }
}

impl Default for AcpClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Handle for a running `ah acp` client process
///
/// The process is automatically killed when this handle is dropped.
pub struct AcpClientHandle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
    endpoint: PathBuf,
}

impl AcpClientHandle {
    /// Create a new builder for configuring an `ah acp` client
    pub fn builder() -> AcpClientBuilder {
        AcpClientBuilder::new()
    }

    /// Get the endpoint (socket path) this client is connected to
    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }

    /// Get the process ID
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Send a JSON-RPC message to the client via stdin
    ///
    /// The message is serialized to JSON and sent as a single line.
    pub async fn send_json_rpc(&mut self, msg: Value) -> Result<()> {
        let line = serde_json::to_string(&msg)?;
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        debug!("sent to ah acp stdin: {}", line);
        Ok(())
    }

    /// Receive a JSON-RPC message from the client via stdout
    ///
    /// Reads a single line from stdout and parses it as JSON.
    /// Returns an error if the stream is closed or the message is invalid.
    pub async fn recv_json_rpc(&mut self) -> Result<Value> {
        let mut line = String::new();
        self.stdout.read_line(&mut line).await?;

        if line.is_empty() {
            bail!("ah acp stdout closed");
        }

        let msg: Value = serde_json::from_str(&line)
            .with_context(|| format!("failed to parse JSON from ah acp stdout: {}", line))?;

        debug!("received from ah acp stdout: {}", line.trim());
        Ok(msg)
    }

    /// Receive a JSON-RPC message with a timeout
    pub async fn recv_json_rpc_timeout(&mut self, timeout_duration: Duration) -> Result<Value> {
        timeout(timeout_duration, self.recv_json_rpc())
            .await
            .context("timeout waiting for ah acp response")?
    }

    /// Wait for the client process to exit
    ///
    /// Returns the exit status. This is useful when testing failure modes
    /// where the client is expected to exit with an error.
    pub async fn wait(&mut self) -> Result<std::process::ExitStatus> {
        self.child.wait().await.context("failed to wait for ah acp")
    }

    /// Wait for the client to exit with a timeout
    pub async fn wait_timeout(
        &mut self,
        timeout_duration: Duration,
    ) -> Result<std::process::ExitStatus> {
        timeout(timeout_duration, self.wait())
            .await
            .context("timeout waiting for ah acp to exit")?
    }

    /// Check if the client process has exited
    pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>> {
        self.child.try_wait().context("failed to check ah acp status")
    }

    /// Kill the client process
    ///
    /// Sends SIGTERM and waits for the process to exit.
    /// If the process doesn't exit within 5 seconds, logs a warning.
    pub async fn kill(&mut self) -> Result<()> {
        info!(pid = self.pid(), "killing ah acp client process");

        // Send SIGTERM
        self.child.kill().await.context("failed to kill ah acp")?;

        // Wait for exit with timeout
        match timeout(Duration::from_secs(5), self.child.wait()).await {
            Ok(Ok(status)) => {
                info!(
                    pid = self.pid(),
                    status = %status,
                    "ah acp client process exited"
                );
            }
            Ok(Err(e)) => {
                warn!(
                    pid = self.pid(),
                    error = %e,
                    "error waiting for ah acp to exit"
                );
            }
            Err(_) => {
                warn!(
                    pid = self.pid(),
                    "ah acp did not exit within timeout, process may be orphaned"
                );
            }
        }

        // Wait for stderr task to complete
        if let Some(task) = self.stderr_task.take() {
            let _ = timeout(Duration::from_secs(1), task).await;
        }

        Ok(())
    }
}

impl Drop for AcpClientHandle {
    fn drop(&mut self) {
        // Try to kill the process synchronously
        if let Some(pid) = self.child.id() {
            debug!(pid, "dropping AcpClientHandle, killing process");
            let _ = self.child.start_kill();
        }
    }
}

/// Helper function to drain session updates until a prompt response
///
/// This is useful in tests where you want to skip past streaming updates
/// and just verify that a prompt completed successfully.
pub async fn drain_until_prompt_response(
    client: &mut AcpClientHandle,
    timeout_secs: u64,
) -> Result<Vec<Value>> {
    let mut updates = Vec::new();
    let timeout_duration = Duration::from_secs(timeout_secs);
    let deadline = tokio::time::Instant::now() + timeout_duration;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("timeout waiting for prompt response");
        }

        match client.recv_json_rpc_timeout(remaining).await {
            Ok(msg) => {
                // Check if this is a session/update notification
                if msg.get("method").and_then(|m| m.as_str()) == Some("session/update") {
                    updates.push(msg);
                }
                // Check if this is a response (has result or error)
                else if msg.get("result").is_some() || msg.get("error").is_some() {
                    debug!("received prompt response after {} updates", updates.len());
                    return Ok(updates);
                }
            }
            Err(e) => {
                bail!("error reading from ah acp: {}", e);
            }
        }
    }
}

/// Helper function to wait for a specific method in the client's output stream
///
/// Skips over other messages until the expected method is found.
pub async fn wait_for_method(
    client: &mut AcpClientHandle,
    expected_method: &str,
    timeout_secs: u64,
) -> Result<Value> {
    let timeout_duration = Duration::from_secs(timeout_secs);
    let deadline = tokio::time::Instant::now() + timeout_duration;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("timeout waiting for method: {}", expected_method);
        }

        match client.recv_json_rpc_timeout(remaining).await {
            Ok(msg) => {
                if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
                    if method == expected_method {
                        return Ok(msg);
                    }
                    debug!(
                        "skipping method: {} (waiting for {})",
                        method, expected_method
                    );
                } else if msg.get("result").is_some() || msg.get("error").is_some() {
                    debug!(
                        "skipping response (waiting for method: {})",
                        expected_method
                    );
                }
            }
            Err(e) => bail!("error reading from ah acp: {}", e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies builder fails without endpoint configuration.
    #[test]
    fn test_builder_validation() {
        // Should fail without endpoint
        let builder = AcpClientBuilder::new();
        let result = tokio::runtime::Runtime::new().unwrap().block_on(builder.spawn());
        assert!(result.is_err());
    }

    /// Tests fluent API for configuring endpoint and daemonize mode.
    #[test]
    fn test_builder_fluent_api() {
        let builder = AcpClientBuilder::new()
            .endpoint("/tmp/test.sock")
            .daemonize_never()
            .log_to_stdout();

        assert_eq!(builder.endpoint, Some(PathBuf::from("/tmp/test.sock")));
        assert_eq!(builder.daemonize, DaemonizeMode::Never);
        assert!(builder.log_to_stdout);
    }

    /// Verifies Display implementation for all DaemonizeMode variants.
    #[test]
    fn test_daemonize_mode_display() {
        assert_eq!(DaemonizeMode::Auto.to_string(), "auto");
        assert_eq!(DaemonizeMode::Never.to_string(), "never");
        assert_eq!(DaemonizeMode::Disabled.to_string(), "disabled");
    }

    /// Verifies daemon mode uses the current ACP server subcommand shape.
    #[test]
    fn test_daemon_mode_command_args_use_server_subcommand() {
        let builder = AcpClientBuilder::new().endpoint("/tmp/test.sock").daemonize_never();

        let args = builder.command_args().expect("command args");

        assert_eq!(
            args,
            vec![
                "acp",
                "server",
                "--endpoint",
                "/tmp/test.sock",
                "--uds",
                "--daemonize",
                "never"
            ]
        );
        assert_ne!(
            args.get(1).map(String::as_str),
            Some("--endpoint"),
            "--endpoint must remain scoped under `ah acp server`"
        );
    }

    /// Tests bridge mode detection.
    #[test]
    fn test_bridge_mode_detection() {
        // No bridge mode by default
        let builder = AcpClientBuilder::new();
        assert!(!builder.is_bridge_mode());

        // With acp_agent_cmd
        let builder = AcpClientBuilder::new().acp_agent_cmd("opencode-local acp");
        assert!(builder.is_bridge_mode());

        // With remote_server
        let builder = AcpClientBuilder::new().remote_server("http://localhost:8080");
        assert!(builder.is_bridge_mode());

        // With both
        let builder = AcpClientBuilder::new()
            .acp_agent_cmd("opencode-local acp")
            .remote_server("http://localhost:8080");
        assert!(builder.is_bridge_mode());
    }

    /// Tests fluent API for bridge mode options.
    #[test]
    fn test_bridge_mode_builder_api() {
        let builder = AcpClientBuilder::new()
            .acp_agent_cmd("mock-agent --scenario /tmp/test.yaml")
            .working_dir("/tmp/workspace")
            .working_copy_mode("git_worktree")
            .daemonize_never();

        assert_eq!(
            builder.acp_agent_cmd,
            Some("mock-agent --scenario /tmp/test.yaml".to_string())
        );
        assert_eq!(builder.working_dir, Some(PathBuf::from("/tmp/workspace")));
        assert_eq!(builder.working_copy_mode, Some("git_worktree".to_string()));
        assert_eq!(builder.daemonize, DaemonizeMode::Never);
        assert!(builder.is_bridge_mode());
    }

    /// Tests that bridge mode doesn't require explicit endpoint.
    #[test]
    fn test_bridge_mode_auto_endpoint() {
        // Bridge mode with acp_agent_cmd but no explicit endpoint
        let builder = AcpClientBuilder::new().acp_agent_cmd("mock-agent").daemonize_never();

        // This should work - endpoint will be auto-generated
        assert!(builder.is_bridge_mode());
        assert!(builder.endpoint.is_none());
    }
}
