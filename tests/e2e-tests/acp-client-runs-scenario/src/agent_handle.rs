// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process handle for OpenCode agent with ACP support.
//!
//! This module provides `AgentHandle` which manages the lifecycle of an OpenCode agent
//! process. It provides access to stdin/stdout for ACP communication and handles
//! cleanup when the process is no longer needed.

use anyhow::{Context, Result};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tracing::{debug, warn};

/// Stdin stream for the agent process, supporting both standard process pipes and PTY duplex streams.
pub enum AgentStdin {
    Child(ChildStdin),
    Pty(tokio::io::DuplexStream),
}

/// Stdout stream for the agent process, supporting both standard process pipes and PTY duplex streams.
pub enum AgentStdout {
    Child(ChildStdout),
    Pty(tokio::io::DuplexStream),
}

impl tokio::io::AsyncWrite for AgentStdin {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match Pin::get_mut(self) {
            AgentStdin::Child(inner) => Pin::new(inner).poll_write(cx, buf),
            AgentStdin::Pty(inner) => Pin::new(inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match Pin::get_mut(self) {
            AgentStdin::Child(inner) => Pin::new(inner).poll_flush(cx),
            AgentStdin::Pty(inner) => Pin::new(inner).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match Pin::get_mut(self) {
            AgentStdin::Child(inner) => Pin::new(inner).poll_shutdown(cx),
            AgentStdin::Pty(inner) => Pin::new(inner).poll_shutdown(cx),
        }
    }
}

impl tokio::io::AsyncRead for AgentStdout {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match Pin::get_mut(self) {
            AgentStdout::Child(inner) => Pin::new(inner).poll_read(cx, buf),
            AgentStdout::Pty(inner) => Pin::new(inner).poll_read(cx, buf),
        }
    }
}

enum AgentProcess {
    Child(Child),
    Pty {
        child: Box<dyn portable_pty::Child + Send + Sync>,
        master: Box<dyn portable_pty::MasterPty + Send>,
        stdin: Option<tokio::io::DuplexStream>,
        stdout: Option<tokio::io::DuplexStream>,
        stdin_forwarder: tokio::task::JoinHandle<()>,
        stdout_forwarder: tokio::task::JoinHandle<()>,
    },
}

#[cfg(unix)]
fn exit_status_from_code(code: u32) -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw((code as i32) << 8)
}

#[cfg(windows)]
fn exit_status_from_code(code: u32) -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(code)
}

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
    child: Option<AgentProcess>,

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
            child: Some(AgentProcess::Child(child)),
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

    /// Spawn the agent inside a PTY, e.g. for AntiGravity.
    ///
    /// # Arguments
    /// * `cmd` - The configured CommandBuilder to spawn inside the PTY
    /// * `config_path` - Path to the configuration file
    ///
    /// # Returns
    /// An `AgentHandle` that manages the PTY-spawned process lifecycle
    pub async fn spawn_with_pty(
        cmd: portable_pty::CommandBuilder,
        config_path: PathBuf,
    ) -> Result<Self> {
        debug!("Spawning agent process in PTY: {:?}", cmd);

        let pty_system = portable_pty::native_pty_system();
        let pty_size = portable_pty::PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = pty_system.openpty(pty_size).context("Failed to create PTY")?;

        #[cfg(unix)]
        {
            use nix::sys::termios::{self, SetArg};
            use std::os::fd::BorrowedFd;
            if let Some(fd) = pair.master.as_raw_fd() {
                let fd_ref = unsafe { BorrowedFd::borrow_raw(fd) };
                if let Ok(mut attrs) = termios::tcgetattr(fd_ref) {
                    termios::cfmakeraw(&mut attrs);
                    if let Err(e) = termios::tcsetattr(fd_ref, SetArg::TCSANOW, &attrs) {
                        warn!("Failed to set raw mode on PTY master: {}", e);
                    }
                }
            }
        }

        let child = pair.slave.spawn_command(cmd).context("Failed to spawn command in PTY")?;

        let pid = child.process_id().unwrap_or(0);
        debug!("Agent process spawned in PTY with PID: {}", pid);

        // Setup the duplex streams for async I/O
        let (client_stdin, mut server_stdin) = tokio::io::duplex(65536);
        let (mut server_stdout, client_stdout) = tokio::io::duplex(65536);

        let mut pty_writer = pair.master.take_writer().context("Failed to take PTY writer")?;
        let mut pty_reader = pair.master.try_clone_reader().context("Failed to get PTY reader")?;

        // Stdin forwarder: reads from client's server_stdin, writes to PTY writer
        let stdin_forwarder = tokio::task::spawn_blocking(move || {
            use std::io::Write;
            use tokio::io::AsyncReadExt;
            let mut buf = [0u8; 4096];
            let rt = tokio::runtime::Handle::current();
            loop {
                let read_res = rt.block_on(server_stdin.read(&mut buf));
                match read_res {
                    Ok(0) => break, // EOF
                    Ok(n) => {
                        if pty_writer.write_all(&buf[..n]).and_then(|_| pty_writer.flush()).is_err()
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Stdout forwarder: reads from PTY reader, writes to server_stdout
        let stdout_forwarder = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            use tokio::io::AsyncWriteExt;
            let mut buf = [0u8; 4096];
            let rt = tokio::runtime::Handle::current();
            loop {
                match pty_reader.read(&mut buf) {
                    Ok(0) => break, // EOF
                    Ok(n) => {
                        let write_res = rt.block_on(async {
                            server_stdout.write_all(&buf[..n]).await?;
                            server_stdout.flush().await
                        });
                        if write_res.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        let inner = Arc::new(Mutex::new(AgentHandleInner {
            child: Some(AgentProcess::Pty {
                child,
                master: pair.master,
                stdin: Some(client_stdin),
                stdout: Some(client_stdout),
                stdin_forwarder,
                stdout_forwarder,
            }),
            stdin_taken: false,
            stdout_taken: false,
            stderr_task: None,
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
    /// `Some(AgentStdin)` if stdin is available, `None` if it has already been taken
    pub fn stdin(&self) -> Option<AgentStdin> {
        tokio::task::block_in_place(|| {
            let rt = tokio::runtime::Handle::current();
            rt.block_on(async {
                let mut inner = self.inner.lock().await;

                if inner.stdin_taken {
                    debug!("Stdin already taken");
                    return None;
                }

                inner.stdin_taken = true;
                if let Some(ref mut process) = inner.child {
                    match process {
                        AgentProcess::Child(ref mut child) => {
                            child.stdin.take().map(AgentStdin::Child)
                        }
                        AgentProcess::Pty { ref mut stdin, .. } => {
                            stdin.take().map(AgentStdin::Pty)
                        }
                    }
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
    /// `Some(AgentStdin)` if stdin is available, `None` if it has already been taken
    pub async fn stdin_async(&self) -> Option<AgentStdin> {
        let mut inner = self.inner.lock().await;

        if inner.stdin_taken {
            debug!("Stdin already taken");
            return None;
        }

        inner.stdin_taken = true;
        if let Some(ref mut process) = inner.child {
            match process {
                AgentProcess::Child(ref mut child) => child.stdin.take().map(AgentStdin::Child),
                AgentProcess::Pty { ref mut stdin, .. } => stdin.take().map(AgentStdin::Pty),
            }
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
    /// `Some(AgentStdout)` if stdout is available, `None` if it has already been taken
    pub fn stdout(&self) -> Option<AgentStdout> {
        tokio::task::block_in_place(|| {
            let rt = tokio::runtime::Handle::current();
            rt.block_on(async {
                let mut inner = self.inner.lock().await;

                if inner.stdout_taken {
                    debug!("Stdout already taken");
                    return None;
                }

                inner.stdout_taken = true;
                if let Some(ref mut process) = inner.child {
                    match process {
                        AgentProcess::Child(ref mut child) => {
                            child.stdout.take().map(AgentStdout::Child)
                        }
                        AgentProcess::Pty { ref mut stdout, .. } => {
                            stdout.take().map(AgentStdout::Pty)
                        }
                    }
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
    /// `Some(AgentStdout)` if stdout is available, `None` if it has already been taken
    pub async fn stdout_async(&self) -> Option<AgentStdout> {
        let mut inner = self.inner.lock().await;

        if inner.stdout_taken {
            debug!("Stdout already taken");
            return None;
        }

        inner.stdout_taken = true;
        if let Some(ref mut process) = inner.child {
            match process {
                AgentProcess::Child(ref mut child) => child.stdout.take().map(AgentStdout::Child),
                AgentProcess::Pty { ref mut stdout, .. } => stdout.take().map(AgentStdout::Pty),
            }
        } else {
            None
        }
    }

    /// Check if the agent process is still running
    pub async fn is_running(&self) -> bool {
        let mut inner = self.inner.lock().await;
        if let Some(ref mut process) = inner.child {
            match process {
                AgentProcess::Child(ref mut child) => child.try_wait().ok().flatten().is_none(),
                AgentProcess::Pty { ref mut child, .. } => {
                    child.try_wait().ok().flatten().is_none()
                }
            }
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

        if let Some(process) = inner.child.take() {
            match process {
                AgentProcess::Child(mut child) => {
                    let wait_result = timeout(timeout_duration, child.wait()).await;

                    match wait_result {
                        Ok(Ok(status)) => {
                            debug!("Agent process exited with status: {:?}", status);
                            Ok(status)
                        }
                        Ok(Err(e)) => {
                            inner.child = Some(AgentProcess::Child(child));
                            Err(e.into())
                        }
                        Err(_) => {
                            inner.child = Some(AgentProcess::Child(child));
                            anyhow::bail!("Timeout waiting for agent to exit")
                        }
                    }
                }
                AgentProcess::Pty {
                    mut child,
                    stdin_forwarder,
                    stdout_forwarder,
                    master,
                    stdin,
                    stdout,
                } => {
                    let start = std::time::Instant::now();
                    let mut status = None;
                    loop {
                        match child.try_wait() {
                            Ok(Some(s)) => {
                                status = Some(s);
                                break;
                            }
                            Ok(None) => {
                                if start.elapsed() >= timeout_duration {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                            Err(e) => {
                                inner.child = Some(AgentProcess::Pty {
                                    child,
                                    stdin_forwarder,
                                    stdout_forwarder,
                                    master,
                                    stdin,
                                    stdout,
                                });
                                return Err(e.into());
                            }
                        }
                    }

                    if let Some(s) = status {
                        debug!("Agent process (PTY) exited with status: {:?}", s);
                        stdin_forwarder.abort();
                        stdout_forwarder.abort();
                        Ok(exit_status_from_code(s.exit_code()))
                    } else {
                        inner.child = Some(AgentProcess::Pty {
                            child,
                            stdin_forwarder,
                            stdout_forwarder,
                            master,
                            stdin,
                            stdout,
                        });
                        anyhow::bail!("Timeout waiting for agent to exit")
                    }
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

        if let Some(process) = inner.child.take() {
            match process {
                AgentProcess::Child(mut child) => {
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

                    // On Windows, terminate the whole process TREE.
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
                }
                AgentProcess::Pty {
                    mut child,
                    stdin_forwarder,
                    stdout_forwarder,
                    ..
                } => {
                    debug!("Killing agent process PTY PID: {:?}", child.process_id());
                    stdin_forwarder.abort();
                    stdout_forwarder.abort();

                    let mut killer = child.clone_killer();
                    let _ = killer.kill();

                    // Wait for process to exit (with timeout)
                    let wait_result = timeout(
                        Duration::from_secs(5),
                        tokio::task::spawn_blocking(move || child.wait()),
                    )
                    .await;

                    match wait_result {
                        Ok(Ok(Ok(status))) => {
                            debug!("Agent process PTY exited with status: {:?}", status);
                            Ok(())
                        }
                        Ok(Ok(Err(e))) => {
                            warn!("Error waiting for agent process PTY: {}", e);
                            Err(e.into())
                        }
                        Ok(Err(join_err)) => {
                            warn!("Join error waiting for agent process PTY: {}", join_err);
                            Err(anyhow::anyhow!("Join error: {}", join_err))
                        }
                        Err(_) => {
                            warn!("Timeout waiting for agent process PTY to exit");
                            Ok(())
                        }
                    }
                }
            }
        } else {
            debug!("Agent process already killed");
            Ok(())
        }
    }
}

// Implement Drop to ensure cleanup
impl Drop for AgentHandleInner {
    fn drop(&mut self) {
        if let Some(process) = self.child.take() {
            warn!("AgentHandle dropped without explicit cleanup, killing process");
            match process {
                AgentProcess::Child(mut child) => {
                    // Kill the whole process tree on Windows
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
                AgentProcess::Pty {
                    mut child,
                    stdin_forwarder,
                    stdout_forwarder,
                    ..
                } => {
                    stdin_forwarder.abort();
                    stdout_forwarder.abort();
                    let mut killer = child.clone_killer();
                    let _ = killer.kill();
                    let deadline = std::time::Instant::now() + Duration::from_secs(2);
                    while std::time::Instant::now() < deadline {
                        match child.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                            Err(_) => break,
                        }
                    }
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
        let config_path = PathBuf::from("/tmp/opencode.jsonc");
        let _path_ref: &PathBuf = &config_path;
    }

    /// Tests AgentHandleInner fields for stdin/stdout tracking.
    #[tokio::test]
    async fn test_agent_handle_inner_state() {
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
