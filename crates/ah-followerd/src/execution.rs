// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Execution backends for follower command dispatch.
//!
//! This module provides a trait-based abstraction for command execution,
//! allowing the follower to switch between mock execution (for testing)
//! and real execution (for production use).
//!
//! # Backends
//!
//! - [`MockBackend`]: Returns deterministic mock outputs without running commands.
//!   Used for testing harnesses and dry-run scenarios.
//!
//! - [`LocalBackend`]: Executes commands directly on the local host via shell spawn.
//!   Uses `bash -lc` on Linux/macOS and `powershell -NoProfile -Command` on Windows.
//!
//! # Example
//!
//! ```ignore
//! use ah_followerd::execution::{ExecutionBackend, LocalBackend, MockBackend};
//!
//! let backend = LocalBackend::new();
//! let result = backend.execute(&host, &["echo", "hello"]).await?;
//! assert_eq!(result.stdout, Some("hello\n".to_string()));
//! ```

use ah_domain_types::{
    FleetHost, HostExecutionResult, HostRef, OperatingSystem, PathMetadata, TransportMethod,
};
use async_trait::async_trait;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, info, warn};

/// Errors that can occur during command execution.
#[derive(Debug, Error)]
pub enum ExecutionError {
    /// The command timed out before completing.
    #[error("command timed out after {0:?}")]
    Timeout(Duration),

    /// Failed to spawn the command process.
    #[error("failed to spawn command: {0}")]
    SpawnFailed(#[from] std::io::Error),

    /// The command was terminated by a signal.
    #[error("command terminated by signal")]
    SignalTerminated,

    /// Other execution errors.
    #[error("{0}")]
    Other(String),
}

/// Result type for execution operations.
pub type ExecutionResult<T> = Result<T, ExecutionError>;

/// Trait for command execution backends.
///
/// Implementations of this trait provide different strategies for executing
/// commands on fleet hosts. The trait is async to support non-blocking execution.
#[async_trait]
pub trait ExecutionBackend: Send + Sync {
    /// Execute a command on the specified host.
    ///
    /// # Arguments
    ///
    /// * `host` - The fleet host to execute the command on
    /// * `command` - The command and arguments to execute
    /// * `timeout` - Maximum time to wait for the command to complete
    ///
    /// # Returns
    ///
    /// A [`HostExecutionResult`] containing the command output, exit code, and metadata.
    async fn execute(
        &self,
        host: &FleetHost,
        command: &[String],
        timeout: Duration,
    ) -> ExecutionResult<HostExecutionResult>;

    /// Returns the name of this backend for logging and diagnostics.
    fn backend_name(&self) -> &'static str;
}

/// Mock execution backend for testing.
///
/// Returns deterministic mock outputs without actually running commands.
/// Useful for testing harnesses and verifying control flow without side effects.
#[derive(Debug, Clone, Default)]
pub struct MockBackend {
    /// If true, include mock output text. If false, return None for stdout.
    pub include_output: bool,
}

impl MockBackend {
    /// Create a new mock backend with output enabled.
    pub fn new() -> Self {
        Self {
            include_output: true,
        }
    }

    /// Create a new mock backend with output disabled (no-op mode).
    pub fn no_output() -> Self {
        Self {
            include_output: false,
        }
    }
}

#[async_trait]
impl ExecutionBackend for MockBackend {
    async fn execute(
        &self,
        host: &FleetHost,
        command: &[String],
        _timeout: Duration,
    ) -> ExecutionResult<HostExecutionResult> {
        let stdout = if self.include_output {
            Some(format!(
                "mock exec on {} ({:?}): {}",
                host.name,
                host.os,
                command.join(" ")
            ))
        } else {
            None
        };

        info!(
            backend = "mock",
            host = %host.name,
            os = ?host.os,
            command = %command.join(" "),
            "mock execution completed"
        );

        Ok(HostExecutionResult {
            host: HostRef {
                name: host.name.clone(),
                os: Some(host.os),
            },
            os: host.os,
            transport: host.transports.first().copied().unwrap_or(TransportMethod::Direct),
            path: Some(PathMetadata {
                method: host.transports.first().copied().unwrap_or(TransportMethod::Direct),
                relay: None,
                rtt_ms: Some(0),
            }),
            exit_code: 0,
            stdout,
            stderr: None,
            filesets: Vec::new(),
        })
    }

    fn backend_name(&self) -> &'static str {
        "mock"
    }
}

/// Local execution backend for same-host command dispatch.
///
/// Executes commands directly on the local host using the appropriate shell:
/// - Linux/macOS: `bash -lc "<command>"`
/// - Windows: `powershell -NoProfile -Command "<command>"`
///
/// This backend is used when the follower and the command target are the same machine.
#[derive(Debug, Clone, Default)]
pub struct LocalBackend;

impl LocalBackend {
    /// Create a new local execution backend.
    pub fn new() -> Self {
        Self
    }

    /// Build the shell command for the current OS.
    fn build_shell_command(os: OperatingSystem, command: &[String]) -> (String, Vec<String>) {
        let joined = command.join(" ");
        match os {
            OperatingSystem::Windows => (
                "powershell".to_string(),
                vec!["-NoProfile".to_string(), "-Command".to_string(), joined],
            ),
            OperatingSystem::Linux | OperatingSystem::Macos => {
                ("bash".to_string(), vec!["-lc".to_string(), joined])
            }
        }
    }
}

#[async_trait]
impl ExecutionBackend for LocalBackend {
    async fn execute(
        &self,
        host: &FleetHost,
        command: &[String],
        timeout: Duration,
    ) -> ExecutionResult<HostExecutionResult> {
        let start = Instant::now();
        let (shell, args) = Self::build_shell_command(host.os, command);

        debug!(
            backend = "local",
            host = %host.name,
            shell = %shell,
            args = ?args,
            timeout_secs = timeout.as_secs(),
            "executing local command"
        );

        let mut cmd = Command::new(&shell);
        cmd.args(&args);

        // Capture stdout and stderr
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        // Spawn the process
        let child = cmd.spawn()?;

        // Wait for completion with timeout
        let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(ExecutionError::SpawnFailed(e)),
            Err(_) => {
                warn!(
                    backend = "local",
                    host = %host.name,
                    timeout_secs = timeout.as_secs(),
                    "command timed out"
                );
                return Err(ExecutionError::Timeout(timeout));
            }
        };

        let elapsed = start.elapsed();
        let exit_code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        info!(
            backend = "local",
            host = %host.name,
            exit_code = exit_code,
            elapsed_ms = elapsed.as_millis(),
            stdout_len = stdout.len(),
            stderr_len = stderr.len(),
            "local execution completed"
        );

        Ok(HostExecutionResult {
            host: HostRef {
                name: host.name.clone(),
                os: Some(host.os),
            },
            os: host.os,
            transport: TransportMethod::Direct,
            path: Some(PathMetadata {
                method: TransportMethod::Direct,
                relay: None,
                rtt_ms: Some(elapsed.as_millis() as u64),
            }),
            exit_code,
            stdout: if stdout.is_empty() {
                None
            } else {
                Some(stdout)
            },
            stderr: if stderr.is_empty() {
                None
            } else {
                Some(stderr)
            },
            filesets: Vec::new(),
        })
    }

    fn backend_name(&self) -> &'static str {
        "local"
    }
}

/// Execute commands on a set of matched hosts using the specified backend.
///
/// This is the main entry point for command execution in the follower.
///
/// # Arguments
///
/// * `backend` - The execution backend to use
/// * `matched_hosts` - The hosts that matched the selector
/// * `command` - The command to execute on each host
/// * `timeout` - Maximum time to wait for each command
///
/// # Returns
///
/// A vector of [`HostExecutionResult`]s, one per matched host.
pub async fn execute_on_hosts(
    backend: &dyn ExecutionBackend,
    matched_hosts: &[FleetHost],
    command: &[String],
    timeout: Duration,
) -> Vec<ExecutionResult<HostExecutionResult>> {
    let mut results = Vec::with_capacity(matched_hosts.len());

    // Execute commands sequentially for now (concurrent execution can be added later)
    for host in matched_hosts {
        let result = backend.execute(host, command, timeout).await;
        results.push(result);
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::Tag;

    fn test_host(name: &str, os: OperatingSystem) -> FleetHost {
        FleetHost {
            name: name.to_string(),
            os,
            tags: vec![Tag {
                key: "env".to_string(),
                value: "test".to_string(),
            }],
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        }
    }

    #[tokio::test]
    async fn test_mock_backend_returns_mock_output() {
        let backend = MockBackend::new();
        let host = test_host("test-host", OperatingSystem::Linux);
        let command = vec!["echo".to_string(), "hello".to_string()];

        let result = backend.execute(&host, &command, Duration::from_secs(10)).await.unwrap();

        assert_eq!(result.exit_code, 0);
        assert!(result.stdout.is_some());
        assert!(result.stdout.unwrap().contains("mock exec on test-host"));
        assert!(result.stderr.is_none());
        assert_eq!(result.host.name, "test-host");
    }

    #[tokio::test]
    async fn test_mock_backend_no_output_mode() {
        let backend = MockBackend::no_output();
        let host = test_host("test-host", OperatingSystem::Linux);
        let command = vec!["echo".to_string(), "hello".to_string()];

        let result = backend.execute(&host, &command, Duration::from_secs(10)).await.unwrap();

        assert_eq!(result.exit_code, 0);
        assert!(result.stdout.is_none());
    }

    #[tokio::test]
    async fn test_local_backend_shell_command_linux() {
        let (shell, args) = LocalBackend::build_shell_command(
            OperatingSystem::Linux,
            &["echo".to_string(), "hello".to_string()],
        );

        assert_eq!(shell, "bash");
        assert_eq!(args, vec!["-lc", "echo hello"]);
    }

    #[tokio::test]
    async fn test_local_backend_shell_command_macos() {
        let (shell, args) = LocalBackend::build_shell_command(
            OperatingSystem::Macos,
            &["echo".to_string(), "hello".to_string()],
        );

        assert_eq!(shell, "bash");
        assert_eq!(args, vec!["-lc", "echo hello"]);
    }

    #[tokio::test]
    async fn test_local_backend_shell_command_windows() {
        let (shell, args) = LocalBackend::build_shell_command(
            OperatingSystem::Windows,
            &["echo".to_string(), "hello".to_string()],
        );

        assert_eq!(shell, "powershell");
        assert_eq!(args, vec!["-NoProfile", "-Command", "echo hello"]);
    }

    #[tokio::test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn test_local_backend_real_execution_unix() {
        let backend = LocalBackend::new();
        let host = test_host("localhost", OperatingSystem::Linux);
        let command = vec!["echo".to_string(), "hello world".to_string()];

        let result = backend.execute(&host, &command, Duration::from_secs(10)).await.unwrap();

        assert_eq!(result.exit_code, 0);
        assert!(result.stdout.is_some());
        let stdout = result.stdout.unwrap();
        assert!(
            stdout.contains("hello world"),
            "expected 'hello world' in stdout: {}",
            stdout
        );
    }

    #[tokio::test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn test_local_backend_captures_exit_code() {
        let backend = LocalBackend::new();
        let host = test_host("localhost", OperatingSystem::Linux);
        let command = vec!["exit".to_string(), "42".to_string()];

        let result = backend.execute(&host, &command, Duration::from_secs(10)).await.unwrap();

        assert_eq!(result.exit_code, 42);
    }

    #[tokio::test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn test_local_backend_captures_stderr() {
        let backend = LocalBackend::new();
        let host = test_host("localhost", OperatingSystem::Linux);
        let command = vec![
            "echo".to_string(),
            "error message".to_string(),
            ">&2".to_string(),
        ];

        let result = backend.execute(&host, &command, Duration::from_secs(10)).await.unwrap();

        assert!(result.stderr.is_some());
        let stderr = result.stderr.unwrap();
        assert!(
            stderr.contains("error message"),
            "expected 'error message' in stderr: {}",
            stderr
        );
    }

    #[tokio::test]
    async fn test_local_backend_timeout() {
        // Use a per-OS sleep command so the test works on both Unix (via
        // `bash -lc "sleep 10"`) and Windows (via `powershell
        // -NoProfile -Command "Start-Sleep -Seconds 10"`). The timeout
        // path itself is platform-agnostic: it relies on
        // `tokio::time::timeout`, which returns
        // `ExecutionError::Timeout` whether the child is on POSIX or
        // Windows.
        let backend = LocalBackend::new();
        let (host, command) = if cfg!(windows) {
            (
                test_host("localhost", OperatingSystem::Windows),
                vec!["Start-Sleep".to_string(), "-Seconds".to_string(), "10".to_string()],
            )
        } else {
            (
                test_host("localhost", OperatingSystem::Linux),
                vec!["sleep".to_string(), "10".to_string()],
            )
        };

        let result = backend.execute(&host, &command, Duration::from_millis(500)).await;

        assert!(
            matches!(result, Err(ExecutionError::Timeout(_))),
            "expected Timeout, got {:?}",
            result
        );
    }

    #[tokio::test]
    async fn test_execute_on_hosts_multiple() {
        let backend = MockBackend::new();
        let hosts = vec![
            test_host("host1", OperatingSystem::Linux),
            test_host("host2", OperatingSystem::Macos),
        ];
        let command = vec!["echo".to_string(), "test".to_string()];

        let results = execute_on_hosts(&backend, &hosts, &command, Duration::from_secs(10)).await;

        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.is_ok()));
    }

    #[test]
    fn test_backend_names() {
        assert_eq!(MockBackend::new().backend_name(), "mock");
        assert_eq!(LocalBackend::new().backend_name(), "local");
    }
}
