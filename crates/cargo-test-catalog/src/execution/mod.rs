// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! External test execution module for running YAML-defined tests.
//!
//! This module provides functionality to execute external tests defined in YAML files.
//! It handles:
//! - Spawning processes with the specified command and arguments
//! - Applying working directory and environment variables
//! - Enforcing timeouts with process termination
//! - Capturing stdout and stderr for failure reporting
//! - Mapping exit codes to pass/fail status
//! - Concurrency control via file-based locks (serial groups, exclusive, max_parallel)
//!
//! # Architecture
//!
//! The execution flow is:
//! 1. Acquire any necessary concurrency locks
//! 2. Build a `Command` from the test definition
//! 3. Spawn the process with piped stdout/stderr
//! 4. Spawn reader threads to drain stdout/stderr concurrently (avoids pipe deadlock)
//! 5. Wait for completion with timeout
//! 6. Join reader threads and collect captured output
//! 7. Determine success/failure based on exit code
//! 8. Release locks (automatically on drop)
//!
//! ```text
//! ExecutionConfig
//!     │
//!     ├─► ExternalTestDefinition
//!     │   ├─► command, args
//!     │   ├─► cwd, env
//!     │   ├─► timeout
//!     │   ├─► expected_exit
//!     │   ├─► serial_group      ─┐
//!     │   ├─► exclusive          │─► concurrency controls
//!     │   └─► max_parallel      ─┘
//!     │
//!     └─► execute_test()
//!         ├─► Acquire locks (if needed)
//!         ├─► Build Command
//!         ├─► Spawn with piped I/O
//!         ├─► Spawn threads to drain stdout/stderr (avoids pipe deadlock)
//!         ├─► Wait with timeout
//!         │   ├─► Success: join reader threads
//!         │   └─► Timeout: kill process, join reader threads
//!         ├─► Return ExecutionResult
//!         └─► Release locks (RAII)
//! ```
//!
//! # Usage
//!
//! ```no_run
//! use cargo_test_catalog::execution::{ExecutionConfig, execute_test};
//! use cargo_test_catalog::yaml::ExternalTestDefinition;
//!
//! let test = ExternalTestDefinition {
//!     id: "smoke_test".to_string(),
//!     description: "Simple smoke test".to_string(),
//!     command: "echo".to_string(),
//!     args: vec!["hello".to_string()],
//!     timeout: Some("30s".to_string()),
//!     ..Default::default()
//! };
//!
//! let config = ExecutionConfig {
//!     test,
//!     cwd_override: None,
//! };
//!
//! let result = execute_test(&config).expect("execution failed");
//! assert!(result.success);
//! assert_eq!(result.exit_code, Some(0));
//! ```
//!
//! # Timeout Handling
//!
//! When a test exceeds its timeout:
//! 1. The process is killed (SIGKILL on Unix, TerminateProcess on Windows)
//! 2. Any captured output up to that point is preserved
//! 3. `timed_out` is set to `true` in the result
//! 4. `success` is set to `false`
//!
//! # Error Handling
//!
//! Errors are returned for infrastructure failures:
//! - Command not found (e.g., invalid path to executable)
//! - I/O errors when capturing output
//! - System errors when spawning processes
//!
//! Test failures (non-zero exit code, timeout) are NOT errors - they are
//! represented in `ExecutionResult` with `success = false`.
//!
//! # Concurrency Control
//!
//! See [`concurrency`] module for details on how tests coordinate execution
//! across parallel nextest processes using file locks.

pub mod concurrency;

use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use wait_timeout::ChildExt;

use crate::yaml::ExternalTestDefinition;

/// Default timeout for test execution if none is specified.
///
/// This is a generous default (5 minutes) to allow for slow tests. Tests should
/// ideally specify their own timeout based on expected execution time.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);

/// Result of executing an external test.
///
/// This struct contains all information about the test execution, including
/// whether it passed or failed, the exit code, captured output, timing, and
/// whether it timed out.
///
/// # Success Determination
///
/// A test is considered successful if:
/// 1. It did not time out
/// 2. Its exit code matches the expected exit code (default: 0)
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::execution::ExecutionResult;
/// use std::time::Duration;
///
/// let result = ExecutionResult {
///     success: true,
///     exit_code: Some(0),
///     stdout: "test output\n".to_string(),
///     stderr: "".to_string(),
///     duration: Duration::from_millis(150),
///     timed_out: false,
/// };
///
/// assert!(result.success);
/// assert!(!result.timed_out);
/// ```
#[derive(Debug, Clone)]
pub struct ExecutionResult {
    /// Whether the test passed.
    ///
    /// This is `true` if:
    /// - The test did not time out
    /// - The exit code matches the expected exit code (default: 0)
    pub success: bool,

    /// The exit code of the process, if available.
    ///
    /// This may be `None` if:
    /// - The process was killed by a signal (on Unix)
    /// - The process timed out and was terminated
    pub exit_code: Option<i32>,

    /// Captured stdout from the test process.
    ///
    /// This is captured in its entirety for failure reporting. For very large
    /// outputs, consider using streaming capture in the future.
    pub stdout: String,

    /// Captured stderr from the test process.
    ///
    /// This is captured in its entirety for failure reporting, as stderr often
    /// contains the most useful diagnostic information.
    pub stderr: String,

    /// How long the test took to execute.
    ///
    /// This measures wall-clock time from process spawn to completion or timeout.
    pub duration: Duration,

    /// Whether the test was terminated due to timeout.
    ///
    /// If `true`, the process was killed because it exceeded its timeout.
    /// The `success` field will be `false` in this case.
    pub timed_out: bool,
}

impl ExecutionResult {
    /// Format the result for display in error messages.
    ///
    /// This provides a human-readable summary suitable for test failure reports.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::execution::ExecutionResult;
    /// use std::time::Duration;
    ///
    /// let result = ExecutionResult {
    ///     success: false,
    ///     exit_code: Some(1),
    ///     stdout: "some output".to_string(),
    ///     stderr: "error: something went wrong".to_string(),
    ///     duration: Duration::from_secs(2),
    ///     timed_out: false,
    /// };
    ///
    /// let formatted = result.format_failure();
    /// assert!(formatted.contains("Exit code: 1"));
    /// assert!(formatted.contains("error: something went wrong"));
    /// ```
    pub fn format_failure(&self) -> String {
        let mut output = String::new();

        if self.timed_out {
            output.push_str(&format!("TIMEOUT after {:?}\n", self.duration));
        } else if let Some(code) = self.exit_code {
            output.push_str(&format!("Exit code: {}\n", code));
        } else {
            output.push_str("Process terminated without exit code (killed by signal?)\n");
        }

        output.push_str(&format!("Duration: {:?}\n", self.duration));

        if !self.stdout.is_empty() {
            output.push_str("\n--- stdout ---\n");
            output.push_str(&self.stdout);
            if !self.stdout.ends_with('\n') {
                output.push('\n');
            }
        }

        if !self.stderr.is_empty() {
            output.push_str("\n--- stderr ---\n");
            output.push_str(&self.stderr);
            if !self.stderr.ends_with('\n') {
                output.push('\n');
            }
        }

        output
    }
}

/// Configuration for test execution.
///
/// This struct combines the test definition with any runtime overrides.
/// It is the input to [`execute_test`].
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::execution::ExecutionConfig;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
/// use std::path::PathBuf;
///
/// let test = ExternalTestDefinition {
///     id: "my_test".to_string(),
///     description: "My test".to_string(),
///     command: "./test.sh".to_string(),
///     ..Default::default()
/// };
///
/// // Use the test's cwd if specified, or current directory
/// let config = ExecutionConfig {
///     test,
///     cwd_override: None,
/// };
///
/// // Override the cwd regardless of test definition
/// let config_with_override = ExecutionConfig {
///     test: ExternalTestDefinition::default(),
///     cwd_override: Some(PathBuf::from("/tmp/test-workspace")),
/// };
/// ```
#[derive(Debug, Clone)]
pub struct ExecutionConfig {
    /// The test definition containing command, args, env, timeout, etc.
    pub test: ExternalTestDefinition,

    /// Override the working directory.
    ///
    /// If `Some`, this takes precedence over `test.cwd`.
    /// If `None`, uses `test.cwd` if specified, otherwise the current directory.
    pub cwd_override: Option<PathBuf>,
}

/// Error type for test execution failures.
///
/// This represents infrastructure failures, not test failures. Test failures
/// (wrong exit code, timeout) are represented in `ExecutionResult`.
#[derive(Debug)]
pub struct ExecutionError {
    /// The kind of error that occurred.
    pub kind: ExecutionErrorKind,
    /// Human-readable error message.
    pub message: String,
    /// The underlying I/O error, if any.
    pub source: Option<io::Error>,
}

/// Types of execution errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionErrorKind {
    /// The command was not found or could not be executed.
    ///
    /// This typically means:
    /// - The executable path is incorrect
    /// - The executable does not exist
    /// - The executable lacks execute permissions
    CommandNotFound,

    /// The specified working directory does not exist or is not a directory.
    InvalidWorkingDirectory,

    /// An I/O error occurred during execution.
    ///
    /// This could be:
    /// - Error reading stdout/stderr
    /// - Error spawning the process
    /// - System resource exhaustion
    IoError,
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(source) = &self.source {
            write!(f, ": {}", source)?;
        }
        Ok(())
    }
}

impl std::error::Error for ExecutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

impl ExecutionError {
    /// Create a new command-not-found error.
    pub fn command_not_found(command: &str, source: io::Error) -> Self {
        Self {
            kind: ExecutionErrorKind::CommandNotFound,
            message: format!("command not found: '{}'", command),
            source: Some(source),
        }
    }

    /// Create a new invalid-working-directory error.
    pub fn invalid_working_directory(path: &std::path::Path) -> Self {
        Self {
            kind: ExecutionErrorKind::InvalidWorkingDirectory,
            message: format!("invalid working directory: '{}'", path.display()),
            source: None,
        }
    }

    /// Create a new I/O error.
    pub fn io_error(message: impl Into<String>, source: io::Error) -> Self {
        Self {
            kind: ExecutionErrorKind::IoError,
            message: message.into(),
            source: Some(source),
        }
    }
}

/// Execute an external test and return the result.
///
/// This is the main entry point for test execution. It:
/// 1. Builds a `Command` from the test definition
/// 2. Spawns the process with piped stdout/stderr
/// 3. Waits for completion with the specified timeout
/// 4. Captures output and determines success/failure
///
/// # Arguments
///
/// * `config` - The execution configuration containing the test definition and any overrides.
///
/// # Returns
///
/// Returns `Ok(ExecutionResult)` on successful execution (even if the test fails).
/// Returns `Err(ExecutionError)` for infrastructure failures like command-not-found.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::execution::{ExecutionConfig, execute_test};
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let test = ExternalTestDefinition {
///     id: "echo_test".to_string(),
///     description: "Test echo command".to_string(),
///     command: "echo".to_string(),
///     args: vec!["hello".to_string(), "world".to_string()],
///     expected_exit: Some(0),
///     ..Default::default()
/// };
///
/// let config = ExecutionConfig { test, cwd_override: None };
/// let result = execute_test(&config).expect("execution failed");
///
/// assert!(result.success);
/// assert_eq!(result.stdout.trim(), "hello world");
/// ```
///
/// # Timeout Behavior
///
/// If the test exceeds its timeout (default: 5 minutes), the process is killed
/// and the result indicates timeout:
///
/// ```rust
/// use cargo_test_catalog::execution::ExecutionResult;
/// use std::time::Duration;
///
/// // A timed-out test result would look like this:
/// let result = ExecutionResult {
///     success: false,
///     exit_code: None,
///     stdout: "partial output...".to_string(),
///     stderr: "".to_string(),
///     duration: Duration::from_secs(30),  // the timeout duration
///     timed_out: true,
/// };
/// ```
pub fn execute_test(config: &ExecutionConfig) -> Result<ExecutionResult, ExecutionError> {
    let test = &config.test;

    // Build the command
    let mut cmd = Command::new(&test.command);

    // Apply arguments
    cmd.args(&test.args);

    // Apply working directory
    // Priority: cwd_override > test.cwd > current directory
    if let Some(cwd) =
        config.cwd_override.as_ref().or(test.cwd.as_ref().map(PathBuf::from).as_ref())
    {
        // Verify the directory exists before attempting to use it
        if !cwd.exists() || !cwd.is_dir() {
            return Err(ExecutionError::invalid_working_directory(cwd));
        }
        cmd.current_dir(cwd);
    }

    // Apply environment variables
    // These are added to the inherited environment
    for (key, value) in &test.env {
        cmd.env(key, value);
    }

    // Configure I/O capture
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    // Determine timeout
    let timeout = test.timeout_duration().unwrap_or(DEFAULT_TIMEOUT);

    // Record start time
    let start = Instant::now();

    // Spawn the process
    let mut child = cmd.spawn().map_err(|e| {
        // Check if this is a "command not found" type error
        if e.kind() == io::ErrorKind::NotFound {
            ExecutionError::command_not_found(&test.command, e)
        } else {
            ExecutionError::io_error(format!("failed to spawn command: {}", test.command), e)
        }
    })?;

    // Take stdout/stderr handles BEFORE waiting for the child process.
    //
    // IMPORTANT: We must read stdout/stderr concurrently with waiting for the
    // child to exit. If we wait first (as the naive approach would suggest),
    // we create a classic subprocess pipe deadlock:
    //
    //   1. Parent calls wait_timeout() — blocks until child exits
    //   2. Child writes to stdout — fills the OS pipe buffer (64KB on Linux)
    //   3. Child blocks on write() because the pipe buffer is full
    //   4. Neither side makes progress → deadlock → timeout
    //
    // The fix: spawn threads to drain stdout/stderr while the main thread
    // waits for the child process to exit. This ensures the pipe buffers
    // never fill up, so the child can always make progress.
    //
    // See: https://doc.rust-lang.org/std/process/struct.Stdio.html#method.piped
    let stdout_handle = child.stdout.take();
    let stderr_handle = child.stderr.take();

    // Spawn reader threads to drain stdout and stderr concurrently
    let stdout_thread = stdout_handle.map(|mut h| {
        std::thread::spawn(move || -> Result<String, ExecutionError> {
            read_to_string_lossy(&mut h)
        })
    });
    let stderr_thread = stderr_handle.map(|mut h| {
        std::thread::spawn(move || -> Result<String, ExecutionError> {
            read_to_string_lossy(&mut h)
        })
    });

    // Wait for completion with timeout
    // The wait_timeout crate provides a cross-platform way to wait with timeout
    let wait_result = child
        .wait_timeout(timeout)
        .map_err(|e| ExecutionError::io_error("failed to wait for process", e))?;

    let duration = start.elapsed();

    // Handle the result based on whether we timed out
    let (exit_status, timed_out) = match wait_result {
        Some(status) => {
            // Process completed within timeout
            (Some(status), false)
        }
        None => {
            // Timeout expired, kill the process
            // First try to kill, ignore errors (process might have just exited)
            let _ = child.kill();

            // Wait for the process to actually terminate after kill
            // This is important to avoid zombie processes
            let _ = child.wait();

            (None, true)
        }
    };

    // Extract exit code
    let exit_code = exit_status.and_then(|s| s.code());

    // Join the reader threads and collect output
    // After the child has exited (or been killed), the pipe handles will reach
    // EOF and the reader threads will complete.
    let stdout = match stdout_thread {
        Some(thread) => thread.join().map_err(|_| {
            ExecutionError::io_error(
                "stdout reader thread panicked",
                io::Error::other("thread panicked"),
            )
        })??,
        None => String::new(),
    };

    let stderr = match stderr_thread {
        Some(thread) => thread.join().map_err(|_| {
            ExecutionError::io_error(
                "stderr reader thread panicked",
                io::Error::other("thread panicked"),
            )
        })??,
        None => String::new(),
    };

    // Determine success
    // Success requires:
    // 1. No timeout
    // 2. Exit code matches expected (default: 0)
    let expected_exit = test.expected_exit_code();
    let success = !timed_out && exit_code == Some(expected_exit);

    Ok(ExecutionResult {
        success,
        exit_code,
        stdout,
        stderr,
        duration,
        timed_out,
    })
}

/// Read all data from a reader into a String, handling invalid UTF-8 gracefully.
///
/// This uses lossy conversion to handle cases where the test output contains
/// invalid UTF-8 sequences (e.g., binary data accidentally printed).
fn read_to_string_lossy<R: io::Read>(reader: &mut R) -> Result<String, ExecutionError> {
    let mut buffer = Vec::new();
    reader
        .read_to_end(&mut buffer)
        .map_err(|e| ExecutionError::io_error("failed to read process output", e))?;

    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that a simple echo command succeeds
    #[test]
    fn test_execute_simple_command() {
        let test = ExternalTestDefinition {
            id: "echo_test".to_string(),
            description: "Test echo command".to_string(),
            command: "echo".to_string(),
            args: vec!["hello".to_string()],
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(result.success, "test should pass");
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout.trim(), "hello");
        assert!(!result.timed_out);
    }

    /// Test that arguments are passed correctly
    #[test]
    fn test_execute_with_args() {
        let test = ExternalTestDefinition {
            id: "echo_args".to_string(),
            description: "Test arguments".to_string(),
            command: "echo".to_string(),
            args: vec!["arg1".to_string(), "arg2".to_string(), "arg3".to_string()],
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(result.success);
        assert_eq!(result.stdout.trim(), "arg1 arg2 arg3");
    }

    /// Test that cwd is applied correctly
    #[test]
    fn test_execute_applies_cwd() {
        // Use /tmp as a known-existing directory
        let test = ExternalTestDefinition {
            id: "pwd_test".to_string(),
            description: "Test cwd".to_string(),
            command: "pwd".to_string(),
            cwd: Some("/tmp".to_string()),
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(result.success);
        // On some systems /tmp might be a symlink, so we check for both
        let output = result.stdout.trim();
        assert!(
            output == "/tmp" || output.contains("tmp"),
            "expected /tmp or similar, got: {}",
            output
        );
    }

    /// Test that cwd_override takes precedence
    #[test]
    fn test_execute_cwd_override() {
        let test = ExternalTestDefinition {
            id: "pwd_test".to_string(),
            description: "Test cwd override".to_string(),
            command: "pwd".to_string(),
            cwd: Some("/var".to_string()), // This should be overridden
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: Some(PathBuf::from("/tmp")),
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(result.success);
        // Should be /tmp (the override), not /var (the test.cwd)
        let output = result.stdout.trim();
        assert!(
            output == "/tmp" || output.contains("tmp"),
            "expected /tmp or similar, got: {}",
            output
        );
    }

    /// Test that environment variables are applied
    #[test]
    fn test_execute_applies_env() {
        let mut env = std::collections::HashMap::new();
        env.insert("MY_TEST_VAR".to_string(), "test_value_12345".to_string());

        let test = ExternalTestDefinition {
            id: "env_test".to_string(),
            description: "Test environment variables".to_string(),
            command: "sh".to_string(),
            args: vec!["-c".to_string(), "echo $MY_TEST_VAR".to_string()],
            env,
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(result.success);
        assert_eq!(result.stdout.trim(), "test_value_12345");
    }

    /// Test that a nonzero exit code is correctly detected as failure
    #[test]
    fn test_execute_nonzero_exit_fails() {
        let test = ExternalTestDefinition {
            id: "false_test".to_string(),
            description: "Test nonzero exit".to_string(),
            command: "false".to_string(), // The `false` command always exits with 1
            expected_exit: Some(0),       // We expect 0, but it will return 1
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(!result.success, "test should fail");
        assert_eq!(result.exit_code, Some(1));
        assert!(!result.timed_out);
    }

    /// Test that expected nonzero exit codes can be specified
    #[test]
    fn test_execute_expected_nonzero_exit() {
        let test = ExternalTestDefinition {
            id: "false_expected".to_string(),
            description: "Test expected nonzero exit".to_string(),
            command: "false".to_string(),
            expected_exit: Some(1), // We expect 1, which is what false returns
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(
            result.success,
            "test should pass when exit matches expected"
        );
        assert_eq!(result.exit_code, Some(1));
    }

    /// Test that timeouts kill the process
    #[test]
    fn test_execute_timeout_kills_process() {
        let test = ExternalTestDefinition {
            id: "timeout_test".to_string(),
            description: "Test timeout".to_string(),
            command: "sleep".to_string(),
            args: vec!["60".to_string()],    // Sleep for 60 seconds
            timeout: Some("1s".to_string()), // But timeout after 1 second
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let start = Instant::now();
        let result = execute_test(&config).expect("execution should succeed");
        let elapsed = start.elapsed();

        assert!(!result.success, "test should fail due to timeout");
        assert!(result.timed_out, "should be marked as timed out");
        // Should have completed in roughly 1 second, not 60
        assert!(
            elapsed < Duration::from_secs(5),
            "should timeout quickly, took {:?}",
            elapsed
        );
    }

    /// Test that command not found is properly reported
    #[test]
    fn test_execute_command_not_found() {
        let test = ExternalTestDefinition {
            id: "notfound_test".to_string(),
            description: "Test command not found".to_string(),
            command: "/nonexistent/command/that/does/not/exist".to_string(),
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config);

        assert!(
            result.is_err(),
            "should return error for nonexistent command"
        );
        let err = result.unwrap_err();
        assert_eq!(err.kind, ExecutionErrorKind::CommandNotFound);
        assert!(err.message.contains("command not found"));
    }

    /// Test that invalid working directory is properly reported
    #[test]
    fn test_execute_invalid_cwd() {
        let test = ExternalTestDefinition {
            id: "invalid_cwd_test".to_string(),
            description: "Test invalid cwd".to_string(),
            command: "echo".to_string(),
            cwd: Some("/nonexistent/directory/12345".to_string()),
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config);

        assert!(result.is_err(), "should return error for invalid cwd");
        let err = result.unwrap_err();
        assert_eq!(err.kind, ExecutionErrorKind::InvalidWorkingDirectory);
    }

    /// Test that stderr is captured
    #[test]
    fn test_execute_captures_stderr() {
        let test = ExternalTestDefinition {
            id: "stderr_test".to_string(),
            description: "Test stderr capture".to_string(),
            command: "sh".to_string(),
            args: vec!["-c".to_string(), "echo error >&2".to_string()],
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(result.success);
        assert_eq!(result.stderr.trim(), "error");
    }

    /// Test that duration is recorded
    #[test]
    fn test_execute_records_duration() {
        let test = ExternalTestDefinition {
            id: "duration_test".to_string(),
            description: "Test duration recording".to_string(),
            command: "sleep".to_string(),
            args: vec!["0.1".to_string()], // Sleep for 100ms
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(result.success);
        // Duration should be at least 100ms but not more than a few seconds
        assert!(result.duration >= Duration::from_millis(50));
        assert!(result.duration < Duration::from_secs(5));
    }

    /// Test formatting of failure results
    #[test]
    fn test_format_failure() {
        let result = ExecutionResult {
            success: false,
            exit_code: Some(1),
            stdout: "stdout content".to_string(),
            stderr: "stderr content".to_string(),
            duration: Duration::from_secs(2),
            timed_out: false,
        };

        let formatted = result.format_failure();

        assert!(formatted.contains("Exit code: 1"));
        assert!(formatted.contains("stdout content"));
        assert!(formatted.contains("stderr content"));
        assert!(formatted.contains("2s") || formatted.contains("2."));
    }

    /// Test formatting of timeout failure
    #[test]
    fn test_format_timeout_failure() {
        let result = ExecutionResult {
            success: false,
            exit_code: None,
            stdout: "partial output".to_string(),
            stderr: "".to_string(),
            duration: Duration::from_secs(30),
            timed_out: true,
        };

        let formatted = result.format_failure();

        assert!(formatted.contains("TIMEOUT"));
        assert!(formatted.contains("partial output"));
    }
}
