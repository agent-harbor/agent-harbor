// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process handle for OpenCode agent with ACP support.
//!
//! This module provides `AgentHandle` which manages the lifecycle of an OpenCode agent
//! process. It provides access to stdin/stdout for ACP communication and handles
//! cleanup when the process is no longer needed.

use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tracing::{debug, warn};

/// Handle to a running OpenCode agent process
///
/// This handle manages the lifecycle of the agent process and provides access to
/// stdin/stdout for ACP communication. When dropped, it will attempt to kill the process.
#[derive(Clone)]
pub struct AgentHandle {
    /// Shared state for the agent process
    inner: Arc<Mutex<AgentHandleInner>>,

    /// Path to the configuration file used
    config_path: PathBuf,

    /// Process ID (stored separately for sync access without requiring block_in_place).
    /// This is safe because PID is immutable after spawn.
    pid: u32,
}

struct AgentHandleInner {
    /// The child process
    child: Option<Child>,

    /// Whether stdin has been taken
    stdin_taken: bool,

    /// Whether stdout has been taken
    stdout_taken: bool,

    /// Background task reading stderr lines
    stderr_task: Option<tokio::task::JoinHandle<()>>,
}

impl AgentHandle {
    /// Spawn the OpenCode agent with ACP support
    ///
    /// # Arguments
    /// * `command` - The configured command to spawn
    /// * `config_path` - Path to the opencode.jsonc configuration file
    ///
    /// # Returns
    /// An `AgentHandle` that manages the process lifecycle
    pub async fn spawn(mut command: Command, config_path: PathBuf) -> Result<Self> {
        debug!("Spawning agent process: {:?}", command);

        // Configure stdin/stdout for ACP communication
        command.stdin(std::process::Stdio::piped());
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        // Spawn the process
        let mut child = command.spawn().context("Failed to spawn agent process")?;

        let pid = child.id().unwrap_or(0);
        debug!("Agent process spawned with PID: {}", pid);

        // Capture stderr for diagnostics
        let stderr_task = child.stderr.take().map(|stderr| {
            let reader = BufReader::new(stderr);
            tokio::spawn(async move {
                let mut lines = reader.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    debug!("agent stderr: {}", line);
                }
            })
        });

        let inner = Arc::new(Mutex::new(AgentHandleInner {
            child: Some(child),
            stdin_taken: false,
            stdout_taken: false,
            stderr_task,
        }));

        Ok(Self {
            inner,
            config_path,
            pid,
        })
    }

    /// Get the process ID of the agent.
    ///
    /// This is a sync method that doesn't require async context or block_in_place,
    /// making it safe to call from any context including LocalSet.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Get the path to the configuration file
    pub fn config_path(&self) -> &PathBuf {
        &self.config_path
    }

    /// Take stdin for ACP communication (synchronous version).
    ///
    /// This method can only be called once. Subsequent calls will return None.
    ///
    /// **NOTE:** This method uses `block_in_place` and CANNOT be called from within
    /// a `LocalSet`. Use `stdin_async()` if you need to call from a LocalSet context.
    ///
    /// # Returns
    /// `Some(ChildStdin)` if stdin is available, `None` if it has already been taken
    pub fn stdin(&self) -> Option<ChildStdin> {
        tokio::task::block_in_place(|| {
            let rt = tokio::runtime::Handle::current();
            rt.block_on(async {
                let mut inner = self.inner.lock().await;

                if inner.stdin_taken {
                    debug!("Stdin already taken");
                    return None;
                }

                inner.stdin_taken = true;
                if let Some(ref mut child) = inner.child {
                    child.stdin.take()
                } else {
                    None
                }
            })
        })
    }

    /// Take stdin for ACP communication (async version).
    ///
    /// This method can only be called once. Subsequent calls will return None.
    ///
    /// This is the async-safe version that can be called from any async context,
    /// including inside a `LocalSet`.
    ///
    /// # Returns
    /// `Some(ChildStdin)` if stdin is available, `None` if it has already been taken
    pub async fn stdin_async(&self) -> Option<ChildStdin> {
        let mut inner = self.inner.lock().await;

        if inner.stdin_taken {
            debug!("Stdin already taken");
            return None;
        }

        inner.stdin_taken = true;
        if let Some(ref mut child) = inner.child {
            child.stdin.take()
        } else {
            None
        }
    }

    /// Take stdout for ACP communication (synchronous version).
    ///
    /// This method can only be called once. Subsequent calls will return None.
    ///
    /// **NOTE:** This method uses `block_in_place` and CANNOT be called from within
    /// a `LocalSet`. Use `stdout_async()` if you need to call from a LocalSet context.
    ///
    /// # Returns
    /// `Some(ChildStdout)` if stdout is available, `None` if it has already been taken
    pub fn stdout(&self) -> Option<ChildStdout> {
        tokio::task::block_in_place(|| {
            let rt = tokio::runtime::Handle::current();
            rt.block_on(async {
                let mut inner = self.inner.lock().await;

                if inner.stdout_taken {
                    debug!("Stdout already taken");
                    return None;
                }

                inner.stdout_taken = true;
                if let Some(ref mut child) = inner.child {
                    child.stdout.take()
                } else {
                    None
                }
            })
        })
    }

    /// Take stdout for ACP communication (async version).
    ///
    /// This method can only be called once. Subsequent calls will return None.
    ///
    /// This is the async-safe version that can be called from any async context,
    /// including inside a `LocalSet`.
    ///
    /// # Returns
    /// `Some(ChildStdout)` if stdout is available, `None` if it has already been taken
    pub async fn stdout_async(&self) -> Option<ChildStdout> {
        let mut inner = self.inner.lock().await;

        if inner.stdout_taken {
            debug!("Stdout already taken");
            return None;
        }

        inner.stdout_taken = true;
        if let Some(ref mut child) = inner.child {
            child.stdout.take()
        } else {
            None
        }
    }

    /// Check if the agent process is still running
    pub async fn is_running(&self) -> bool {
        let mut inner = self.inner.lock().await;
        if let Some(ref mut child) = inner.child {
            child.try_wait().ok().and_then(|status| status).is_none()
        } else {
            false
        }
    }

    /// Wait for the agent process to exit
    ///
    /// # Arguments
    /// * `timeout_duration` - Maximum time to wait for the process to exit
    ///
    /// # Returns
    /// The exit status if the process exits within the timeout, or an error
    pub async fn wait_with_timeout(
        &self,
        timeout_duration: Duration,
    ) -> Result<std::process::ExitStatus> {
        let mut inner = self.inner.lock().await;

        if let Some(mut child) = inner.child.take() {
            let wait_result = timeout(timeout_duration, child.wait()).await;

            match wait_result {
                Ok(Ok(status)) => {
                    debug!("Agent process exited with status: {:?}", status);
                    Ok(status)
                }
                Ok(Err(e)) => {
                    // Put the child back
                    inner.child = Some(child);
                    Err(e.into())
                }
                Err(_) => {
                    // Put the child back
                    inner.child = Some(child);
                    anyhow::bail!("Timeout waiting for agent to exit")
                }
            }
        } else {
            anyhow::bail!("Agent process not available (already waited or killed)")
        }
    }

    /// Kill the agent process
    ///
    /// This method sends a SIGTERM (or equivalent on Windows) to the process
    /// and waits for it to exit.
    pub async fn kill(&self) -> Result<()> {
        let mut inner = self.inner.lock().await;

        if let Some(mut child) = inner.child.take() {
            let pid = child.id();
            debug!("Killing agent process PID: {:?}", pid);

            // Try graceful shutdown first
            #[cfg(unix)]
            {
                if let Some(pid) = pid {
                    use nix::sys::signal::{Signal, kill};
                    use nix::unistd::Pid;
                    let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
                }
            }

            // On Windows, terminate the whole process TREE. `child.kill()`
            // (TerminateProcess) only kills the direct child — but agents
            // launched through a `.cmd` shim (e.g. `claude-code-acp`, a Node
            // wrapper) run as `cmd.exe -> node.exe`. Killing only `cmd.exe`
            // orphans `node.exe`, which keeps the inherited stdout/stderr
            // pipe handles open; the test's pipe-reader tasks then never see
            // EOF and the test process cannot exit (cargo reports the run as
            // failed even though every assertion passed). `taskkill /T`
            // walks the child tree and `/F` forces termination.
            #[cfg(windows)]
            {
                if let Some(pid) = pid {
                    let _ = std::process::Command::new("taskkill")
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }

            // Wait for process to exit (with timeout)
            let wait_result = timeout(Duration::from_secs(5), child.wait()).await;

            let result = match wait_result {
                Ok(Ok(status)) => {
                    debug!("Agent process exited with status: {:?}", status);
                    Ok(())
                }
                Ok(Err(e)) => {
                    warn!("Error waiting for agent process: {}", e);
                    Err(e.into())
                }
                Err(_) => {
                    warn!("Timeout waiting for agent to exit, sending SIGKILL");
                    let _ = child.kill().await;
                    Ok(())
                }
            };

            // Wait for stderr task to complete
            if let Some(task) = inner.stderr_task.take() {
                let _ = timeout(Duration::from_secs(1), task).await;
            }

            result
        } else {
            debug!("Agent process already killed");
            Ok(())
        }
    }
}

// Implement Drop to ensure cleanup
impl Drop for AgentHandleInner {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            warn!("AgentHandle dropped without explicit cleanup, killing process");
            // Kill the whole process tree on Windows so `.cmd`-shim agents
            // (cmd.exe -> node.exe) don't orphan grandchildren — see the
            // detailed rationale in `kill()`.
            #[cfg(windows)]
            if let Some(pid) = child.id() {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            let _ = child.start_kill();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => break,
                }
            }
        }

        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies agent handle types compile correctly with PathBuf config.
    #[test]
    fn test_agent_handle_construction() {
        // We can't easily test actual process spawning in unit tests,
        // but we can test the structure compiles
        let config_path = PathBuf::from("/tmp/opencode.jsonc");

        // Just verify the types are correct
        let _path_ref: &PathBuf = &config_path;
    }

    /// Tests AgentHandleInner fields for stdin/stdout tracking.
    ///
    /// Note: PID is now stored directly on AgentHandle (outside mutex) for
    /// sync access, so this test only validates stdin/stdout state tracking.
    #[tokio::test]
    async fn test_agent_handle_inner_state() {
        // Test the inner state structure
        let inner = AgentHandleInner {
            child: None,
            stdin_taken: false,
            stdout_taken: false,
            stderr_task: None,
        };

        assert!(!inner.stdin_taken);
        assert!(!inner.stdout_taken);
    }
}
