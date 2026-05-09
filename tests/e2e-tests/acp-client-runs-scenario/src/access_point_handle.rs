// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process handle for managing `ah agent access-point` lifecycle in tests.
//!
//! This module provides infrastructure for starting and managing access-point
//! processes in direct mode (not via `ah acp` daemon auto-spawning). This enables
//! predictable process management for E2E testing.
//!
//! # Architecture
//!
//! The access-point is started as a child process with explicit CLI arguments.
//! Tests connect directly to its Unix domain socket using tokio UnixStream,
//! bypassing the `ah acp` command entirely.
//!
//! # Usage
//!
//! ```no_run
//! use access_point_handle::AccessPointHandle;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let socket_path = PathBuf::from("/tmp/test-ap.sock");
//! let scenario_path = PathBuf::from("/tmp/scenario.yaml");
//!
//! // Start access-point with mock-agent as downstream
//! let mut handle = AccessPointHandle::builder()
//!     .socket_path(socket_path.clone())
//!     .agent_cmd(format!("mock-agent --scenario {}", scenario_path.display()))
//!     .disable_standard_agents()
//!     .spawn()
//!     .await?;
//!
//! // Wait for socket to be ready
//! handle.wait_for_ready().await?;
//!
//! // Connect to the socket
//! let stream = handle.connect().await?;
//!
//! // Use the stream for ACP JSON-RPC communication
//! // ...
//!
//! // Cleanup
//! handle.kill().await?;
//! # Ok(())
//! # }
//! ```

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

pub type AccessPointStream = ah_ipc::BoxedIpcStream;

/// Builder for configuring an access-point process
#[derive(Debug, Clone)]
pub struct AccessPointBuilder {
    socket_path: PathBuf,
    agent_cmds: Vec<String>,
    standard_agents: bool,
    log_to_stdout: bool,
}

impl AccessPointBuilder {
    /// Create a new builder with the given socket path
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            agent_cmds: Vec::new(),
            standard_agents: false,
            log_to_stdout: false,
        }
    }

    /// Add an agent command (repeatable)
    ///
    /// The command string will be parsed with shell-style splitting.
    /// Example: `"mock-agent --scenario /tmp/test.yaml"`
    pub fn agent_cmd(mut self, cmd: impl Into<String>) -> Self {
        self.agent_cmds.push(cmd.into());
        self
    }

    /// Enable auto-discovery of standard ACP agents (opencode, goose)
    ///
    /// Default: disabled for predictable testing
    pub fn enable_standard_agents(mut self) -> Self {
        self.standard_agents = true;
        self
    }

    /// Disable auto-discovery of standard ACP agents (default)
    pub fn disable_standard_agents(mut self) -> Self {
        self.standard_agents = false;
        self
    }

    /// Enable logging to stdout for debugging
    pub fn log_to_stdout(mut self) -> Self {
        self.log_to_stdout = true;
        self
    }

    /// Spawn the access-point process
    pub async fn spawn(self) -> Result<AccessPointHandle> {
        if self.agent_cmds.is_empty() && !self.standard_agents {
            bail!(
                "At least one agent command must be specified or standard agents must be enabled"
            );
        }

        // Clean up any existing socket
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }

        // Build command arguments
        let mut args = vec![
            "agent".to_string(),
            "access-point".to_string(),
            "--acp-uds".to_string(),
            self.socket_path.display().to_string(),
            "--acp-standard-agents".to_string(),
            self.standard_agents.to_string(),
        ];

        // Add agent commands
        for cmd in &self.agent_cmds {
            args.push("--acp-agent-cmd".to_string());
            args.push(cmd.clone());
        }

        info!(
            socket = %self.socket_path.display(),
            agent_cmds = %self.agent_cmds.len(),
            standard_agents = %self.standard_agents,
            "spawning access-point process"
        );

        // Resolve `ah` to the workspace target binary, not the system PATH copy.
        // On Nix-managed dev workstations the system PATH may carry a stale `ah`
        // that lacks current subcommands.
        let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
            .context("resolve workspace ah binary for access-point")?;

        // Spawn the process
        let mut command = Command::new(&ah_bin);
        command.args(&args);

        // Configure stdio - capture stderr for diagnostics
        if self.log_to_stdout {
            command.stdout(Stdio::inherit());
            command.stderr(Stdio::inherit());
        } else {
            command.stdout(Stdio::piped());
            command.stderr(Stdio::piped());
        }

        let mut child = command.spawn().context("failed to spawn ah agent access-point")?;

        // Capture stderr for diagnostics
        let stderr = if !self.log_to_stdout {
            child.stderr.take().map(|stderr| {
                let reader = BufReader::new(stderr);
                tokio::spawn(async move {
                    let mut lines = reader.lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        debug!("access-point stderr: {}", line);
                    }
                })
            })
        } else {
            None
        };

        info!(pid = child.id(), "access-point process spawned");

        Ok(AccessPointHandle {
            child,
            socket_path: self.socket_path,
            stderr_task: stderr,
        })
    }
}

/// Handle for a running access-point process
///
/// The process is automatically killed when this handle is dropped.
pub struct AccessPointHandle {
    child: Child,
    socket_path: PathBuf,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
}

impl AccessPointHandle {
    /// Create a new builder for configuring an access-point process
    pub fn builder(socket_path: impl Into<PathBuf>) -> AccessPointBuilder {
        AccessPointBuilder::new(socket_path)
    }

    /// Get the socket path for this access-point
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Get the process ID
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Wait for the access-point socket to be ready
    ///
    /// Polls the socket path until it exists and is connectable.
    /// Returns an error if the socket doesn't become ready within the timeout.
    pub async fn wait_for_ready(&mut self) -> Result<()> {
        self.wait_for_ready_with_timeout(Duration::from_secs(10)).await
    }

    /// Wait for the access-point socket to be ready with a custom timeout
    pub async fn wait_for_ready_with_timeout(&mut self, timeout_duration: Duration) -> Result<()> {
        let start = std::time::Instant::now();
        let poll_interval = Duration::from_millis(50);

        timeout(timeout_duration, async {
            loop {
                // Check if process has exited
                if let Ok(Some(status)) = self.child.try_wait() {
                    bail!(
                        "access-point process exited unexpectedly with status: {}",
                        status
                    );
                }

                // On Windows, named pipes don't appear as files on disk,
                // so we skip the exists() check and try connecting directly.
                let should_try_connect = if cfg!(windows) {
                    true
                } else {
                    self.socket_path.exists()
                };

                if should_try_connect {
                    // Try to connect to verify it's ready
                    match connect_socket(&self.socket_path).await {
                        Ok(stream) => {
                            drop(stream); // Close the test connection
                            let elapsed = start.elapsed();
                            info!(
                                socket = %self.socket_path.display(),
                                elapsed_ms = elapsed.as_millis(),
                                "access-point socket is ready"
                            );
                            return Ok::<(), anyhow::Error>(());
                        }
                        Err(e) => {
                            debug!("socket not yet connectable: {}", e);
                        }
                    }
                }

                sleep(poll_interval).await;
            }
        })
        .await
        .context("timeout waiting for access-point socket")??;

        Ok(())
    }

    /// Connect to the access-point Unix domain socket
    ///
    /// Returns a connected UnixStream for ACP JSON-RPC communication.
    /// You should call `wait_for_ready()` before this method.
    pub async fn connect(&self) -> Result<AccessPointStream> {
        connect_socket(&self.socket_path)
            .await
            .context("failed to connect to access-point socket")
    }

    /// Kill the access-point process
    ///
    /// Sends SIGTERM and waits for the process to exit.
    /// If the process doesn't exit within 5 seconds, sends SIGKILL.
    pub async fn kill(&mut self) -> Result<()> {
        info!(pid = self.pid(), "killing access-point process");

        // Send SIGTERM
        self.child.kill().await.context("failed to kill access-point")?;

        // Wait for exit with timeout
        match timeout(Duration::from_secs(5), self.child.wait()).await {
            Ok(Ok(status)) => {
                info!(
                    pid = self.pid(),
                    status = %status,
                    "access-point process exited"
                );
            }
            Ok(Err(e)) => {
                warn!(
                    pid = self.pid(),
                    error = %e,
                    "error waiting for access-point to exit"
                );
            }
            Err(_) => {
                warn!(
                    pid = self.pid(),
                    "access-point did not exit within timeout, process may be orphaned"
                );
            }
        }

        // Wait for stderr task to complete
        if let Some(task) = self.stderr_task.take() {
            let _ = timeout(Duration::from_secs(1), task).await;
        }

        // Clean up socket
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }

        Ok(())
    }

    /// Check if the access-point process has exited
    ///
    /// Returns the exit status if the process has exited, or None if still running.
    pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>> {
        self.child.try_wait().context("failed to check access-point status")
    }

    /// Wait for the access-point process to exit
    ///
    /// Returns the exit status.
    pub async fn wait(&mut self) -> Result<std::process::ExitStatus> {
        self.child.wait().await.context("failed to wait for access-point")
    }
}

impl Drop for AccessPointHandle {
    fn drop(&mut self) {
        // Try to kill the process synchronously
        if let Some(pid) = self.child.id() {
            debug!(pid, "dropping AccessPointHandle, killing process");
            let _ = self.child.start_kill();
        }

        // Clean up socket
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

/// Wait for an IPC socket (Unix domain socket or Windows named pipe) to become
/// available.
///
/// Uses a try-connect loop instead of checking for filesystem presence, since
/// Windows named pipes have no filesystem entry to check.
pub async fn wait_for_socket(socket_path: &Path, timeout_duration: Duration) -> Result<()> {
    let start = std::time::Instant::now();
    let poll_interval = Duration::from_millis(50);

    timeout(timeout_duration, async {
        loop {
            match ah_ipc::connect(socket_path).await {
                Ok(stream) => {
                    drop(stream);
                    let elapsed = start.elapsed();
                    debug!(
                        socket = %socket_path.display(),
                        elapsed_ms = elapsed.as_millis(),
                        "socket is ready"
                    );
                    return Ok::<(), anyhow::Error>(());
                }
                Err(_) => {
                    // Not connectable yet
                }
            }
            sleep(poll_interval).await;
        }
    })
    .await
    .context("timeout waiting for socket")??;

    Ok(())
}

async fn connect_socket(path: &Path) -> Result<AccessPointStream> {
    Ok(ah_ipc::connect(path).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies builder fails without agent commands or standard agents.
    #[tokio::test]
    async fn test_builder_validation() {
        let tmpdir = TempDir::new().unwrap();
        let socket_path = tmpdir.path().join("test.sock");

        // Should fail without agent commands or standard agents
        let result = AccessPointBuilder::new(&socket_path).spawn().await;
        assert!(result.is_err());

        // Should succeed with agent command
        let builder =
            AccessPointBuilder::new(&socket_path).agent_cmd("mock-agent --scenario /tmp/test.yaml");

        // Note: We don't actually spawn here since mock-agent may not be available
        assert_eq!(builder.agent_cmds.len(), 1);
    }

    /// Tests fluent API for chaining builder methods.
    #[test]
    fn test_builder_fluent_api() {
        let socket_path = PathBuf::from("/tmp/test.sock");

        let builder = AccessPointBuilder::new(&socket_path)
            .agent_cmd("agent1")
            .agent_cmd("agent2")
            .enable_standard_agents()
            .log_to_stdout();

        assert_eq!(builder.agent_cmds.len(), 2);
        assert!(builder.standard_agents);
        assert!(builder.log_to_stdout);
    }
}
