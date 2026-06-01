// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote executor trait for command execution on remote hosts.
//!
//! This module defines the core trait for remote command execution, enabling
//! both real SSH implementations and mock implementations for testing.
//!
//! # Trait Design
//!
//! The `RemoteExecutor` trait uses `async_trait` for async method support
//! and is designed to be:
//!
//! - **Thread-safe**: `Send + Sync` bounds allow use across async tasks.
//! - **Mockable**: The trait interface enables mock implementations for testing.
//! - **Flexible**: Supports various authentication methods and OS types.
//!
//! # Example
//!
//! ```ignore
//! use ah_remote_exec::{RemoteExecutor, ExecOutput};
//! use std::time::Duration;
//!
//! async fn run_command(executor: &dyn RemoteExecutor) -> Result<ExecOutput, RemoteExecError> {
//!     executor.exec("uname -a", Duration::from_secs(30)).await
//! }
//! ```

use crate::error::Result;
use crate::events::RemoteExecEvent;
use async_trait::async_trait;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc;

/// Per-call execution options for `RemoteExecutor::exec_with_options`.
///
/// Captures the two extensions M22 layers on top of the legacy
/// `exec(cmd, timeout)` surface:
///
///   1. **Per-call timeout granularity**: `timeout` always overrides
///      any global `SshConfig::command_timeout`, so callers can run
///      a long-haul build with a 30-minute budget alongside a 2-second
///      `is_alive`-style ping on the same executor instance without
///      reconfiguring the executor.
///   2. **Structured progress events**: an optional
///      `tokio::sync::mpsc::Sender<RemoteExecEvent>` channel that
///      receives connection-lifecycle + per-line stdio events as the
///      command runs. See [`crate::events::RemoteExecEvent`] for the
///      event grammar.
///
/// Construct via `ExecOptions::new(timeout)` then chain
/// `.with_events(tx)` to attach the channel.
#[derive(Clone)]
pub struct ExecOptions {
    /// Per-call timeout. Overrides any global default in
    /// `SshConfig::command_timeout`.
    pub timeout: Duration,

    /// Optional channel for `RemoteExecEvent` progress reports. If
    /// `None`, the call is fire-and-forget like the legacy `exec()`.
    pub event_tx: Option<mpsc::Sender<RemoteExecEvent>>,
}

impl ExecOptions {
    /// Construct with a per-call timeout. No event channel attached.
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            event_tx: None,
        }
    }

    /// Attach an event channel. Subsequent `exec_with_options` calls
    /// using this struct will emit `RemoteExecEvent`s on `tx`
    /// best-effort (full channel = drop, closed channel = drop, no
    /// blocking on either path — observability MUST NOT alter command
    /// timing).
    pub fn with_events(mut self, tx: mpsc::Sender<RemoteExecEvent>) -> Self {
        self.event_tx = Some(tx);
        self
    }
}

impl std::fmt::Debug for ExecOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecOptions")
            .field("timeout", &self.timeout)
            .field("event_tx_attached", &self.event_tx.is_some())
            .finish()
    }
}

/// Output of a remote command execution.
///
/// This struct captures all the relevant information from executing
/// a command on a remote host, including exit status, output streams,
/// and timing information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    /// Exit code returned by the command.
    ///
    /// A value of 0 typically indicates success, while non-zero values
    /// indicate various error conditions. The meaning of specific exit
    /// codes depends on the command being executed.
    pub exit_code: i32,

    /// Standard output (stdout) from the command.
    ///
    /// This contains all output written to stdout by the command.
    /// Line endings are preserved as received from the remote host.
    pub stdout: String,

    /// Standard error (stderr) from the command.
    ///
    /// This contains all output written to stderr by the command.
    /// Some commands write status information to stderr even on success.
    pub stderr: String,

    /// Duration of the command execution.
    ///
    /// This measures the wall-clock time from when the command started
    /// to when it completed (or timed out).
    pub duration: Duration,
}

impl ExecOutput {
    /// Create a new ExecOutput with the given values.
    pub fn new(exit_code: i32, stdout: String, stderr: String, duration: Duration) -> Self {
        Self {
            exit_code,
            stdout,
            stderr,
            duration,
        }
    }

    /// Create a successful output (exit code 0) with the given stdout.
    pub fn success(stdout: impl Into<String>, duration: Duration) -> Self {
        Self {
            exit_code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
            duration,
        }
    }

    /// Create a failed output with the given exit code and stderr.
    pub fn failure(exit_code: i32, stderr: impl Into<String>, duration: Duration) -> Self {
        Self {
            exit_code,
            stdout: String::new(),
            stderr: stderr.into(),
            duration,
        }
    }

    /// Check if the command succeeded (exit code 0).
    pub fn is_success(&self) -> bool {
        self.exit_code == 0
    }

    /// Get the stdout with trailing whitespace trimmed.
    pub fn stdout_trimmed(&self) -> &str {
        self.stdout.trim()
    }

    /// Get the stderr with trailing whitespace trimmed.
    pub fn stderr_trimmed(&self) -> &str {
        self.stderr.trim()
    }

    /// Get stdout lines as an iterator.
    pub fn stdout_lines(&self) -> impl Iterator<Item = &str> {
        self.stdout.lines()
    }

    /// Get stderr lines as an iterator.
    pub fn stderr_lines(&self) -> impl Iterator<Item = &str> {
        self.stderr.lines()
    }
}

impl std::fmt::Display for ExecOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exit_code={}, stdout_len={}, stderr_len={}, duration={:?}",
            self.exit_code,
            self.stdout.len(),
            self.stderr.len(),
            self.duration
        )
    }
}

/// Trait for remote command execution.
///
/// This trait defines the interface for executing commands on remote hosts.
/// Implementations may use SSH, mock responses, or other transport mechanisms.
///
/// # Thread Safety
///
/// Implementations must be `Send + Sync` to allow use across async tasks.
/// This is typically achieved by using interior mutability (e.g., `Mutex`)
/// for any mutable state.
///
/// # Error Handling
///
/// Methods return `Result<T, RemoteExecError>` where errors provide detailed
/// information about what went wrong. Transient errors (connection issues)
/// should be wrapped appropriately to enable retry logic at higher levels.
///
/// # Lifetime
///
/// The trait is object-safe, allowing use as `dyn RemoteExecutor` for
/// runtime polymorphism.
#[async_trait]
pub trait RemoteExecutor: Send + Sync {
    /// Execute a command on the remote host.
    ///
    /// The command is executed using the appropriate shell for the target OS:
    /// - Linux: `bash -lc '...'`
    /// - macOS: `zsh -lc '...'`
    /// - Windows: `powershell -NoProfile -Command "..."`
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute. For Linux/macOS, this is passed
    ///   to the shell's `-c` argument. For Windows, this is passed to
    ///   PowerShell's `-Command` argument.
    /// * `timeout` - Maximum time to wait for the command to complete.
    ///   If the command takes longer, it will be terminated and a
    ///   `CommandTimeout` error will be returned.
    ///
    /// # Returns
    ///
    /// Returns `ExecOutput` containing the exit code, stdout, stderr, and
    /// execution duration on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The SSH connection fails (`ConnectionFailed`)
    /// - Authentication fails (`AuthenticationFailed`)
    /// - The command times out (`CommandTimeout`)
    /// - The command fails with a non-zero exit code (`CommandFailed`) - only
    ///   if the implementation is configured to treat non-zero as an error
    ///
    /// # Example
    ///
    /// ```ignore
    /// let output = executor.exec("echo 'hello world'", Duration::from_secs(30)).await?;
    /// println!("Output: {}", output.stdout);
    /// ```
    async fn exec(&self, command: &str, timeout: Duration) -> Result<ExecOutput>;

    /// Execute with structured progress events + per-call options.
    ///
    /// This is the M22 superset of [`exec`]. The default impl simply
    /// forwards to `exec(command, opts.timeout)` and ignores any
    /// attached event channel (so legacy implementations like
    /// `MockRemoteExecutor` keep working unchanged). The real
    /// [`SshRemoteExecutor`](crate::SshRemoteExecutor) overrides this
    /// to stream `RemoteExecEvent`s through `opts.event_tx`.
    ///
    /// # When to use
    ///
    /// - Use `exec()` when you don't need progress reporting and the
    ///   global `SshConfig::command_timeout` is the right deadline.
    /// - Use `exec_with_options()` when you need any of: a per-call
    ///   timeout that differs from the executor's default, progress
    ///   events for a UI / log streamer, or future per-call
    ///   extensions (retry overrides, environment injection, etc.)
    ///   that will be added to `ExecOptions` in a backward-compatible
    ///   way.
    async fn exec_with_options(&self, command: &str, opts: ExecOptions) -> Result<ExecOutput> {
        // Default impl: drop the event channel and call the legacy
        // path. SshRemoteExecutor overrides to actually emit events.
        let _ = opts.event_tx;
        self.exec(command, opts.timeout).await
    }

    /// Copy a file from the local machine to the remote host.
    ///
    /// This uses `scp` or an equivalent mechanism to transfer the file.
    /// The file's permissions are preserved where possible.
    ///
    /// # Arguments
    ///
    /// * `local` - Path to the local file to copy.
    /// * `remote` - Destination path on the remote host. This should be
    ///   an absolute path or relative to the user's home directory.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The local file doesn't exist
    /// - The SSH/SCP connection fails
    /// - Permission is denied on the remote host
    /// - The remote path is invalid
    ///
    /// # Example
    ///
    /// ```ignore
    /// executor.copy_to(Path::new("/local/file.txt"), "/remote/file.txt").await?;
    /// ```
    async fn copy_to(&self, local: &Path, remote: &str) -> Result<()>;

    /// Copy a file from the remote host to the local machine.
    ///
    /// This uses `scp` or an equivalent mechanism to transfer the file.
    ///
    /// # Arguments
    ///
    /// * `remote` - Path to the file on the remote host. This should be
    ///   an absolute path or relative to the user's home directory.
    /// * `local` - Destination path on the local machine.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The remote file doesn't exist
    /// - The SSH/SCP connection fails
    /// - Permission is denied
    /// - The local path is invalid or not writable
    ///
    /// # Example
    ///
    /// ```ignore
    /// executor.copy_from("/remote/file.txt", Path::new("/local/file.txt")).await?;
    /// ```
    async fn copy_from(&self, remote: &str, local: &Path) -> Result<()>;

    /// Check if the remote host is reachable via SSH.
    ///
    /// This performs a lightweight connectivity check without executing
    /// any substantial command. It's useful for health checks and
    /// waiting for a host to become available.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Maximum time to wait for the connectivity check.
    ///
    /// # Returns
    ///
    /// Returns `true` if the host is reachable and SSH authentication
    /// succeeds, `false` if the connection fails for any reason.
    ///
    /// # Errors
    ///
    /// This method typically doesn't return errors - it returns `false`
    /// for any connectivity issues. However, it may return an error for
    /// unexpected conditions like system resource exhaustion.
    ///
    /// # Example
    ///
    /// ```ignore
    /// if executor.is_reachable(Duration::from_secs(5)).await? {
    ///     println!("Host is up!");
    /// }
    /// ```
    async fn is_reachable(&self, timeout: Duration) -> Result<bool>;

    /// Get the remote host's hostname or address.
    ///
    /// This returns the host identifier used for connections, which may
    /// be a hostname, IP address, or SSH config alias.
    fn host(&self) -> &str;

    /// Get the username used for SSH connections.
    fn username(&self) -> &str;

    /// Get a human-readable description of this executor.
    ///
    /// This is useful for logging and error messages.
    fn description(&self) -> String {
        format!("{}@{}", self.username(), self.host())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exec_output_creation() {
        let output = ExecOutput::new(
            0,
            "hello\n".to_string(),
            "".to_string(),
            Duration::from_secs(1),
        );

        assert!(output.is_success());
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "hello\n");
        assert_eq!(output.stdout_trimmed(), "hello");
        assert_eq!(output.stderr, "");
        assert_eq!(output.duration, Duration::from_secs(1));
    }

    #[test]
    fn test_exec_output_success_helper() {
        let output = ExecOutput::success("output text", Duration::from_millis(500));

        assert!(output.is_success());
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "output text");
        assert_eq!(output.stderr, "");
    }

    #[test]
    fn test_exec_output_failure_helper() {
        let output = ExecOutput::failure(1, "error message", Duration::from_millis(100));

        assert!(!output.is_success());
        assert_eq!(output.exit_code, 1);
        assert_eq!(output.stdout, "");
        assert_eq!(output.stderr, "error message");
    }

    #[test]
    fn test_exec_output_lines() {
        let output = ExecOutput::new(
            0,
            "line1\nline2\nline3\n".to_string(),
            "err1\nerr2\n".to_string(),
            Duration::from_secs(1),
        );

        let stdout_lines: Vec<&str> = output.stdout_lines().collect();
        assert_eq!(stdout_lines, vec!["line1", "line2", "line3"]);

        let stderr_lines: Vec<&str> = output.stderr_lines().collect();
        assert_eq!(stderr_lines, vec!["err1", "err2"]);
    }

    #[test]
    fn test_exec_output_display() {
        let output = ExecOutput::new(
            0,
            "hello".to_string(),
            "warning".to_string(),
            Duration::from_millis(1234),
        );

        let display = format!("{}", output);
        assert!(display.contains("exit_code=0"));
        assert!(display.contains("stdout_len=5"));
        assert!(display.contains("stderr_len=7"));
        assert!(display.contains("1.234"));
    }
}
