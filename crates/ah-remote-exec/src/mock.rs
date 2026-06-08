// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock implementation of the RemoteExecutor trait for testing.
//!
//! This module provides `MockRemoteExecutor`, which allows tests to script
//! responses for remote command execution without actual SSH connections.
//!
//! # Features
//!
//! - **Scripted responses**: Pre-configure responses for specific commands
//! - **Default behavior**: Configurable default response for unscripted commands
//! - **Command recording**: Track all executed commands for verification
//! - **Error simulation**: Test error handling paths with simulated failures
//!
//! # Example
//!
//! ```
//! use ah_remote_exec::mock::{MockRemoteExecutor, ScriptedResponse};
//! use ah_remote_exec::executor::{RemoteExecutor, ExecOutput};
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let mut mock = MockRemoteExecutor::new("test-host", "testuser");
//!
//! // Script a response for a specific command
//! mock.script_response(
//!     "uname -a",
//!     ScriptedResponse::success("Linux test-host 5.15.0 #1 SMP x86_64 GNU/Linux")
//! );
//!
//! let output = mock.exec("uname -a", Duration::from_secs(30)).await.unwrap();
//! assert_eq!(output.stdout.trim(), "Linux test-host 5.15.0 #1 SMP x86_64 GNU/Linux");
//! # });
//! ```

use crate::error::{RemoteExecError, Result};
use crate::events::{RemoteExecEvent, emit};
use crate::executor::{ExecOptions, ExecOutput, RemoteExecutor};
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::debug;

/// A scripted response for the mock executor.
///
/// This defines what the mock executor should return when a command
/// matches a scripted pattern.
#[derive(Debug, Clone)]
pub enum ScriptedResponse {
    /// Return a successful execution with the given stdout.
    Success {
        /// Standard output to return.
        stdout: String,
        /// Standard error to return (optional).
        stderr: String,
        /// Simulated execution duration.
        duration: Duration,
    },

    /// Return a failed execution with the given exit code and stderr.
    Failure {
        /// Exit code to return.
        exit_code: i32,
        /// Standard output to return.
        stdout: String,
        /// Standard error to return.
        stderr: String,
        /// Simulated execution duration.
        duration: Duration,
    },

    /// Simulate a timeout.
    Timeout,

    /// Simulate a connection error.
    ConnectionError {
        /// Error message.
        message: String,
    },

    /// Simulate an authentication error.
    AuthenticationError {
        /// Error message.
        message: String,
    },

    /// Return a transient error (for retry testing).
    TransientError {
        /// Number of times to fail before succeeding.
        fail_count: u32,
        /// Error message for failures.
        error_message: String,
        /// Response to return after failures are exhausted.
        then: Box<ScriptedResponse>,
    },
}

impl ScriptedResponse {
    /// Create a successful response with the given stdout.
    pub fn success(stdout: impl Into<String>) -> Self {
        Self::Success {
            stdout: stdout.into(),
            stderr: String::new(),
            duration: Duration::from_millis(100),
        }
    }

    /// Create a successful response with stdout and stderr.
    pub fn success_with_stderr(stdout: impl Into<String>, stderr: impl Into<String>) -> Self {
        Self::Success {
            stdout: stdout.into(),
            stderr: stderr.into(),
            duration: Duration::from_millis(100),
        }
    }

    /// Create a failed response with the given exit code and stderr.
    pub fn failure(exit_code: i32, stderr: impl Into<String>) -> Self {
        Self::Failure {
            exit_code,
            stdout: String::new(),
            stderr: stderr.into(),
            duration: Duration::from_millis(100),
        }
    }

    /// Create a failed response with stdout and stderr.
    pub fn failure_with_stdout(
        exit_code: i32,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) -> Self {
        Self::Failure {
            exit_code,
            stdout: stdout.into(),
            stderr: stderr.into(),
            duration: Duration::from_millis(100),
        }
    }

    /// Create a timeout response.
    pub fn timeout() -> Self {
        Self::Timeout
    }

    /// Create a connection error response.
    pub fn connection_error(message: impl Into<String>) -> Self {
        Self::ConnectionError {
            message: message.into(),
        }
    }

    /// Create an authentication error response.
    pub fn auth_error(message: impl Into<String>) -> Self {
        Self::AuthenticationError {
            message: message.into(),
        }
    }

    /// Create a transient error response that fails a specified number of times.
    pub fn transient_then(
        fail_count: u32,
        message: impl Into<String>,
        then: ScriptedResponse,
    ) -> Self {
        Self::TransientError {
            fail_count,
            error_message: message.into(),
            then: Box::new(then),
        }
    }

    /// Set the simulated duration for this response.
    pub fn with_duration(mut self, duration: Duration) -> Self {
        match &mut self {
            Self::Success { duration: d, .. } => *d = duration,
            Self::Failure { duration: d, .. } => *d = duration,
            _ => {}
        }
        self
    }
}

/// Internal state for tracking transient error counts.
#[derive(Debug, Default)]
struct TransientState {
    /// Map from command to number of times it has failed.
    fail_counts: HashMap<String, u32>,
}

/// Mock implementation of RemoteExecutor for testing.
///
/// This executor allows tests to script responses for specific commands
/// and verify that the correct commands were executed.
///
/// # Thread Safety
///
/// This struct is thread-safe. Internal state is protected by a Mutex.
pub struct MockRemoteExecutor {
    /// Host name for display/logging.
    host: String,

    /// Username for display/logging.
    username: String,

    /// Scripted responses keyed by command string.
    responses: Arc<Mutex<HashMap<String, ScriptedResponse>>>,

    /// Default response for commands without scripted responses.
    default_response: Arc<Mutex<ScriptedResponse>>,

    /// Recorded commands that have been executed.
    recorded_commands: Arc<Mutex<Vec<String>>>,

    /// State for transient error tracking.
    transient_state: Arc<Mutex<TransientState>>,

    /// Simulated file system for copy operations.
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,

    /// Whether the mock is "reachable".
    reachable: Arc<Mutex<bool>>,
}

impl MockRemoteExecutor {
    /// Create a new mock executor with default configuration.
    ///
    /// The default response for unscripted commands is a success with
    /// empty output.
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            username: username.into(),
            responses: Arc::new(Mutex::new(HashMap::new())),
            default_response: Arc::new(Mutex::new(ScriptedResponse::success(""))),
            recorded_commands: Arc::new(Mutex::new(Vec::new())),
            transient_state: Arc::new(Mutex::new(TransientState::default())),
            files: Arc::new(Mutex::new(HashMap::new())),
            reachable: Arc::new(Mutex::new(true)),
        }
    }

    /// Script a response for a specific command.
    ///
    /// When the executor receives this exact command, it will return
    /// the scripted response.
    pub fn script_response(&mut self, command: impl Into<String>, response: ScriptedResponse) {
        let mut responses = self.responses.lock().unwrap();
        responses.insert(command.into(), response);
    }

    /// Script multiple responses at once.
    pub fn script_responses<I, S>(&mut self, responses: I)
    where
        I: IntoIterator<Item = (S, ScriptedResponse)>,
        S: Into<String>,
    {
        let mut resp = self.responses.lock().unwrap();
        for (cmd, response) in responses {
            resp.insert(cmd.into(), response);
        }
    }

    /// Set the default response for commands without scripted responses.
    pub fn set_default_response(&mut self, response: ScriptedResponse) {
        let mut default = self.default_response.lock().unwrap();
        *default = response;
    }

    /// Set whether the mock executor appears reachable.
    pub fn set_reachable(&mut self, reachable: bool) {
        let mut r = self.reachable.lock().unwrap();
        *r = reachable;
    }

    /// Add a file to the mock file system.
    ///
    /// This file will be "present" on the remote system for copy operations.
    pub fn add_file(&mut self, path: impl Into<String>, content: impl Into<Vec<u8>>) {
        let mut files = self.files.lock().unwrap();
        files.insert(path.into(), content.into());
    }

    /// Get all recorded commands.
    pub fn recorded_commands(&self) -> Vec<String> {
        let commands = self.recorded_commands.lock().unwrap();
        commands.clone()
    }

    /// Check if a specific command was executed.
    pub fn was_executed(&self, command: &str) -> bool {
        let commands = self.recorded_commands.lock().unwrap();
        commands.iter().any(|c| c == command)
    }

    /// Get the number of times a command was executed.
    pub fn execution_count(&self, command: &str) -> usize {
        let commands = self.recorded_commands.lock().unwrap();
        commands.iter().filter(|c| *c == command).count()
    }

    /// Clear all recorded commands.
    pub fn clear_recorded(&mut self) {
        let mut commands = self.recorded_commands.lock().unwrap();
        commands.clear();
    }

    /// Get the response for a command.
    fn get_response(&self, command: &str) -> ScriptedResponse {
        let responses = self.responses.lock().unwrap();
        if let Some(response) = responses.get(command) {
            response.clone()
        } else {
            let default = self.default_response.lock().unwrap();
            default.clone()
        }
    }

    /// Process a scripted response, handling transient errors.
    ///
    /// This method handles the response synchronously to avoid async recursion issues.
    fn process_response(
        &self,
        command: &str,
        mut response: ScriptedResponse,
        timeout_duration: Duration,
    ) -> Result<ExecOutput> {
        // Loop to handle TransientError without recursion
        loop {
            match response {
                ScriptedResponse::Success {
                    stdout,
                    stderr,
                    duration,
                } => return Ok(ExecOutput::new(0, stdout, stderr, duration)),

                ScriptedResponse::Failure {
                    exit_code,
                    stdout,
                    stderr,
                    duration,
                } => return Ok(ExecOutput::new(exit_code, stdout, stderr, duration)),

                ScriptedResponse::Timeout => {
                    return Err(RemoteExecError::CommandTimeout(timeout_duration));
                }

                ScriptedResponse::ConnectionError { message } => {
                    return Err(RemoteExecError::ConnectionFailed {
                        host: self.host.clone(),
                        message,
                    });
                }

                ScriptedResponse::AuthenticationError { message } => {
                    return Err(RemoteExecError::AuthenticationFailed {
                        host: self.host.clone(),
                        user: self.username.clone(),
                        message,
                    });
                }

                ScriptedResponse::TransientError {
                    fail_count,
                    error_message,
                    then,
                } => {
                    let mut state = self.transient_state.lock().unwrap();
                    let current_fails = state.fail_counts.entry(command.to_string()).or_insert(0);

                    if *current_fails < fail_count {
                        *current_fails += 1;
                        return Err(RemoteExecError::transient(
                            *current_fails,
                            fail_count,
                            error_message,
                        ));
                    } else {
                        // Reset the counter and continue with the "then" response.
                        *current_fails = 0;
                        response = *then;
                        // Continue the loop with the new response
                    }
                }
            }
        }
    }
}

#[async_trait]
impl RemoteExecutor for MockRemoteExecutor {
    async fn exec(&self, command: &str, timeout_duration: Duration) -> Result<ExecOutput> {
        debug!("MockRemoteExecutor: exec({})", command);

        // Record the command.
        {
            let mut commands = self.recorded_commands.lock().unwrap();
            commands.push(command.to_string());
        }

        // Get and process the response.
        let response = self.get_response(command);
        self.process_response(command, response, timeout_duration)
    }

    /// Override the default forwarding impl so tests can exercise the
    /// event stream without spinning up real SSH. We emit a synthetic
    /// `ConnectStart`/`ConnectOk`/`CommandStart` prefix, replay the
    /// scripted response's stdout/stderr as line-delimited events,
    /// then emit `CommandEnd`. This matches the SSH path's event
    /// grammar 1:1 so harness consumers can treat both executors
    /// uniformly.
    async fn exec_with_options(&self, command: &str, opts: ExecOptions) -> Result<ExecOutput> {
        let event_tx = opts.event_tx;
        emit(
            &event_tx,
            RemoteExecEvent::ConnectStart {
                host: self.host.clone(),
                port: 22,
                username: self.username.clone(),
            },
        );
        emit(
            &event_tx,
            RemoteExecEvent::ConnectOk {
                host: self.host.clone(),
                control_master: false,
            },
        );
        emit(
            &event_tx,
            RemoteExecEvent::CommandStart {
                command: command.to_string(),
            },
        );

        let result = self.exec(command, opts.timeout).await;

        match &result {
            Ok(output) => {
                for line in output.stdout_lines() {
                    emit(
                        &event_tx,
                        RemoteExecEvent::CommandStdout {
                            line: line.to_string(),
                        },
                    );
                }
                for line in output.stderr_lines() {
                    emit(
                        &event_tx,
                        RemoteExecEvent::CommandStderr {
                            line: line.to_string(),
                        },
                    );
                }
                emit(
                    &event_tx,
                    RemoteExecEvent::command_end(output.exit_code, output.duration),
                );
            }
            Err(_) => {
                emit(&event_tx, RemoteExecEvent::command_end(-1, Duration::ZERO));
            }
        }
        result
    }

    async fn copy_to(&self, local: &Path, remote: &str) -> Result<()> {
        debug!(
            "MockRemoteExecutor: copy_to({}, {})",
            local.display(),
            remote
        );

        // Check if the local file "exists" (is in our mock filesystem).
        // In a real mock, you might want to actually read the file.
        if !local.exists() {
            return Err(RemoteExecError::file_copy_failed(
                local.display().to_string(),
                remote.to_string(),
                "Local file does not exist",
            ));
        }

        // Add the file to the remote mock filesystem.
        let content = std::fs::read(local).map_err(|e| {
            RemoteExecError::file_copy_failed(
                local.display().to_string(),
                remote.to_string(),
                format!("Failed to read local file: {}", e),
            )
        })?;

        let mut files = self.files.lock().unwrap();
        files.insert(remote.to_string(), content);

        Ok(())
    }

    async fn copy_from(&self, remote: &str, local: &Path) -> Result<()> {
        debug!(
            "MockRemoteExecutor: copy_from({}, {})",
            remote,
            local.display()
        );

        // Check if the remote file "exists" in our mock filesystem.
        // Clone the content to avoid holding the lock across the write operation.
        let content = {
            let files = self.files.lock().unwrap();
            files.get(remote).cloned().ok_or_else(|| {
                RemoteExecError::file_copy_failed(
                    remote.to_string(),
                    local.display().to_string(),
                    "Remote file does not exist",
                )
            })?
        };

        // Write the content to the local file.
        std::fs::write(local, content).map_err(|e| {
            RemoteExecError::file_copy_failed(
                remote.to_string(),
                local.display().to_string(),
                format!("Failed to write local file: {}", e),
            )
        })?;

        Ok(())
    }

    async fn is_reachable(&self, _timeout: Duration) -> Result<bool> {
        let reachable = self.reachable.lock().unwrap();
        Ok(*reachable)
    }

    fn host(&self) -> &str {
        &self.host
    }

    fn username(&self) -> &str {
        &self.username
    }
}

impl Clone for MockRemoteExecutor {
    fn clone(&self) -> Self {
        Self {
            host: self.host.clone(),
            username: self.username.clone(),
            responses: Arc::clone(&self.responses),
            default_response: Arc::clone(&self.default_response),
            recorded_commands: Arc::clone(&self.recorded_commands),
            transient_state: Arc::clone(&self.transient_state),
            files: Arc::clone(&self.files),
            reachable: Arc::clone(&self.reachable),
        }
    }
}

impl std::fmt::Debug for MockRemoteExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockRemoteExecutor")
            .field("host", &self.host)
            .field("username", &self.username)
            .field("responses_count", &self.responses.lock().unwrap().len())
            .field(
                "recorded_commands_count",
                &self.recorded_commands.lock().unwrap().len(),
            )
            .finish()
    }
}

// Note: Tests for MockRemoteExecutor are in tests/mock_tests.rs
// to avoid type inference issues with trait methods in inline tests.
