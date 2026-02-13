// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock scenario executor for deterministic test responses.
//!
//! The `MockScenarioExecutor` provides a way to define expected commands and
//! their responses, enabling deterministic testing of fleet execution flows.

use anyhow::{Result, anyhow};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// A command expected by the mock executor.
#[derive(Debug, Clone)]
pub struct ScenarioCommand {
    /// The command string or pattern to match.
    pub command: String,
    /// Working directory for the command (optional).
    pub working_dir: Option<String>,
    /// Environment variables (optional).
    pub env: Vec<(String, String)>,
}

impl ScenarioCommand {
    /// Create a new scenario command.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            working_dir: None,
            env: Vec::new(),
        }
    }

    /// Set the working directory.
    pub fn with_working_dir(mut self, dir: impl Into<String>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// Add an environment variable.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Check if a command matches this expected command.
    pub fn matches(&self, command: &str) -> bool {
        // Simple string matching for now; could be extended to support patterns
        self.command == command || command.contains(&self.command)
    }
}

/// A response to return for a matched command.
#[derive(Debug, Clone)]
pub struct ScenarioResponse {
    /// Exit code to return.
    pub exit_code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
    /// Simulated execution duration in milliseconds.
    pub duration_ms: u64,
}

impl ScenarioResponse {
    /// Create a successful response.
    pub fn success(stdout: impl Into<String>) -> Self {
        Self {
            exit_code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
            duration_ms: 0,
        }
    }

    /// Create a failure response.
    pub fn failure(exit_code: i32, stderr: impl Into<String>) -> Self {
        Self {
            exit_code,
            stdout: String::new(),
            stderr: stderr.into(),
            duration_ms: 0,
        }
    }

    /// Set stdout.
    pub fn with_stdout(mut self, stdout: impl Into<String>) -> Self {
        self.stdout = stdout.into();
        self
    }

    /// Set stderr.
    pub fn with_stderr(mut self, stderr: impl Into<String>) -> Self {
        self.stderr = stderr.into();
        self
    }

    /// Set simulated duration.
    pub fn with_duration_ms(mut self, duration_ms: u64) -> Self {
        self.duration_ms = duration_ms;
        self
    }
}

impl Default for ScenarioResponse {
    fn default() -> Self {
        Self::success("")
    }
}

/// A command-response pair for the mock executor.
#[derive(Debug, Clone)]
struct ExpectedInteraction {
    command: ScenarioCommand,
    response: ScenarioResponse,
}

/// Mock executor that returns deterministic responses for expected commands.
///
/// The executor maintains a queue of expected command-response pairs and
/// returns the corresponding response when a matching command is executed.
///
/// # Thread Safety
///
/// The executor is thread-safe and can be shared across async tasks.
///
/// # Example
///
/// ```
/// use fleet_e2e::{MockScenarioExecutor, ScenarioCommand, ScenarioResponse};
///
/// let mut executor = MockScenarioExecutor::new();
///
/// executor.expect(
///     ScenarioCommand::new("echo hello"),
///     ScenarioResponse::success("hello\n"),
/// );
///
/// let response = executor.execute("echo hello").unwrap();
/// assert_eq!(response.exit_code, 0);
/// assert_eq!(response.stdout, "hello\n");
/// ```
#[derive(Debug, Clone)]
pub struct MockScenarioExecutor {
    /// Queue of expected interactions.
    expectations: Arc<Mutex<VecDeque<ExpectedInteraction>>>,
    /// Fallback response for unexpected commands.
    fallback: Option<ScenarioResponse>,
    /// Whether to strict-match commands in order.
    strict_order: bool,
    /// History of executed commands.
    history: Arc<Mutex<Vec<String>>>,
}

impl MockScenarioExecutor {
    /// Create a new mock executor.
    pub fn new() -> Self {
        Self {
            expectations: Arc::new(Mutex::new(VecDeque::new())),
            fallback: None,
            strict_order: true,
            history: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Set a fallback response for unexpected commands.
    ///
    /// By default, unexpected commands will return an error. Setting a fallback
    /// allows the executor to return a default response instead.
    pub fn with_fallback(mut self, response: ScenarioResponse) -> Self {
        self.fallback = Some(response);
        self
    }

    /// Disable strict ordering of command matching.
    ///
    /// When disabled, commands can be matched in any order from the
    /// expectations queue.
    pub fn with_loose_ordering(mut self) -> Self {
        self.strict_order = false;
        self
    }

    /// Add an expected command and its response.
    pub fn expect(&mut self, command: ScenarioCommand, response: ScenarioResponse) {
        let mut expectations = self.expectations.lock().unwrap();
        expectations.push_back(ExpectedInteraction { command, response });
    }

    /// Add multiple expected interactions at once.
    pub fn expect_all(&mut self, interactions: Vec<(ScenarioCommand, ScenarioResponse)>) {
        for (command, response) in interactions {
            self.expect(command, response);
        }
    }

    /// Execute a command and return the mock response.
    pub fn execute(&self, command: &str) -> Result<ScenarioResponse> {
        // Record the command in history
        {
            let mut history = self.history.lock().unwrap();
            history.push(command.to_string());
        }

        let mut expectations = self.expectations.lock().unwrap();

        if self.strict_order {
            // In strict mode, the next expected command must match
            if let Some(expected) = expectations.front() {
                if expected.command.matches(command) {
                    let interaction = expectations.pop_front().unwrap();
                    return Ok(interaction.response);
                }
            }
        } else {
            // In loose mode, find any matching command
            if let Some(pos) = expectations.iter().position(|e| e.command.matches(command)) {
                let interaction = expectations.remove(pos).unwrap();
                return Ok(interaction.response);
            }
        }

        // No match found
        if let Some(ref fallback) = self.fallback {
            return Ok(fallback.clone());
        }

        Err(anyhow!(
            "Unexpected command: '{}'. Expected: {:?}",
            command,
            expectations
                .front()
                .map(|e| &e.command.command)
                .unwrap_or(&String::from("<none>"))
        ))
    }

    /// Check if all expectations have been satisfied.
    pub fn all_expectations_met(&self) -> bool {
        let expectations = self.expectations.lock().unwrap();
        expectations.is_empty()
    }

    /// Get the number of remaining expectations.
    pub fn remaining_expectations(&self) -> usize {
        let expectations = self.expectations.lock().unwrap();
        expectations.len()
    }

    /// Get the command execution history.
    pub fn history(&self) -> Vec<String> {
        let history = self.history.lock().unwrap();
        history.clone()
    }

    /// Clear all expectations and history.
    pub fn reset(&mut self) {
        let mut expectations = self.expectations.lock().unwrap();
        expectations.clear();
        let mut history = self.history.lock().unwrap();
        history.clear();
    }

    /// Verify all expectations were met, returning an error if not.
    pub fn verify(&self) -> Result<()> {
        let expectations = self.expectations.lock().unwrap();
        if expectations.is_empty() {
            Ok(())
        } else {
            let remaining: Vec<_> = expectations.iter().map(|e| &e.command.command).collect();
            Err(anyhow!(
                "Not all expectations were met. Remaining: {:?}",
                remaining
            ))
        }
    }
}

impl Default for MockScenarioExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_basic_execution() {
        let mut executor = MockScenarioExecutor::new();
        executor.expect(
            ScenarioCommand::new("echo hello"),
            ScenarioResponse::success("hello\n"),
        );

        let response = executor.execute("echo hello").unwrap();
        assert_eq!(response.exit_code, 0);
        assert_eq!(response.stdout, "hello\n");
        assert!(executor.all_expectations_met());
    }

    #[test]
    fn test_multiple_expectations() {
        let mut executor = MockScenarioExecutor::new();
        executor.expect_all(vec![
            (
                ScenarioCommand::new("cmd1"),
                ScenarioResponse::success("out1"),
            ),
            (
                ScenarioCommand::new("cmd2"),
                ScenarioResponse::success("out2"),
            ),
        ]);

        let r1 = executor.execute("cmd1").unwrap();
        assert_eq!(r1.stdout, "out1");

        let r2 = executor.execute("cmd2").unwrap();
        assert_eq!(r2.stdout, "out2");

        assert!(executor.all_expectations_met());
    }

    #[test]
    fn test_unexpected_command_error() {
        let executor = MockScenarioExecutor::new();
        let result = executor.execute("unexpected");
        assert!(result.is_err());
    }

    #[test]
    fn test_fallback_response() {
        let executor =
            MockScenarioExecutor::new().with_fallback(ScenarioResponse::success("fallback"));

        let response = executor.execute("any command").unwrap();
        assert_eq!(response.stdout, "fallback");
    }

    #[test]
    fn test_loose_ordering() {
        let mut executor = MockScenarioExecutor::new().with_loose_ordering();
        executor.expect_all(vec![
            (
                ScenarioCommand::new("cmd1"),
                ScenarioResponse::success("out1"),
            ),
            (
                ScenarioCommand::new("cmd2"),
                ScenarioResponse::success("out2"),
            ),
        ]);

        // Execute in reverse order
        let r2 = executor.execute("cmd2").unwrap();
        assert_eq!(r2.stdout, "out2");

        let r1 = executor.execute("cmd1").unwrap();
        assert_eq!(r1.stdout, "out1");

        assert!(executor.all_expectations_met());
    }

    #[test]
    fn test_history_tracking() {
        let executor = MockScenarioExecutor::new().with_fallback(ScenarioResponse::success("ok"));

        executor.execute("cmd1").unwrap();
        executor.execute("cmd2").unwrap();

        let history = executor.history();
        assert_eq!(history, vec!["cmd1", "cmd2"]);
    }

    #[test]
    fn test_failure_response() {
        let mut executor = MockScenarioExecutor::new();
        executor.expect(
            ScenarioCommand::new("fail"),
            ScenarioResponse::failure(1, "error message"),
        );

        let response = executor.execute("fail").unwrap();
        assert_eq!(response.exit_code, 1);
        assert_eq!(response.stderr, "error message");
    }

    #[test]
    fn test_verify() {
        let mut executor = MockScenarioExecutor::new();
        executor.expect(ScenarioCommand::new("cmd"), ScenarioResponse::success("ok"));

        // Verify should fail before execution
        assert!(executor.verify().is_err());

        executor.execute("cmd").unwrap();

        // Verify should succeed after execution
        assert!(executor.verify().is_ok());
    }
}
