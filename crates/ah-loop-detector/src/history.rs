// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Action history tracking for loop detection.
//!
//! This module provides the [`ActionHistory`] struct which maintains a
//! fixed-size buffer of recent agent actions. The buffer uses a ring-buffer
//! approach to efficiently track the most recent actions while respecting
//! memory limits.
//!
//! # Action Types
//!
//! The [`AgentAction`] enum represents the different types of actions an
//! agent can perform:
//!
//! - [`AgentAction::Command`]: Shell command execution
//! - [`AgentAction::FileRead`]: File read operation
//! - [`AgentAction::TestRun`]: Test execution with result
//! - [`AgentAction::FileWrite`]: A file the agent **changed**
//!
//! # Why a write is an action
//!
//! A loop is the agent getting nowhere, and the thing that decides whether it
//! is getting anywhere is whether it **changed** something. The spec says so
//! twice (`specs/Agent-Anti-Halting.md` § "Agent Loop Detector"): a
//! `read_loop` is the same file read repeatedly "without edits", and the
//! `command_loop` intervention's evidence reads "No code changes between
//! runs". So a write goes into the history beside the reads and the commands,
//! and [`ActionHistory::since_last_change`] is the window every detector
//! works in: `edit → build → edit → build → edit → build` is three builds in
//! three different windows, not a loop.
//!
//! # Example
//!
//! ```
//! use ah_loop_detector::{ActionHistory, AgentAction, TestResult};
//!
//! let mut history = ActionHistory::new(20);
//!
//! history.push(AgentAction::command("git status"));
//! history.push(AgentAction::file_read("/Cargo.toml"));
//! history.push(AgentAction::test_run("test_foo", TestResult::Passed));
//!
//! assert_eq!(history.len(), 3);
//! ```

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;

/// Default history depth if not specified.
pub const DEFAULT_HISTORY_DEPTH: usize = 20;

/// Represents the result of a test execution.
///
/// This enum captures whether a test passed, failed, or was skipped,
/// along with any relevant details about the outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestResult {
    /// Test passed successfully.
    Passed,

    /// Test failed with an error message.
    Failed {
        /// The failure message or assertion error.
        message: String,
    },

    /// Test was skipped.
    Skipped {
        /// Optional reason for skipping.
        reason: Option<String>,
    },
}

impl TestResult {
    /// Returns true if the test passed.
    #[must_use]
    pub fn is_passed(&self) -> bool {
        matches!(self, Self::Passed)
    }

    /// Returns true if the test failed.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    /// Returns the failure message if the test failed.
    #[must_use]
    pub fn failure_message(&self) -> Option<&str> {
        match self {
            Self::Failed { message } => Some(message),
            _ => None,
        }
    }
}

impl std::fmt::Display for TestResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Passed => write!(f, "PASSED"),
            Self::Failed { message } => write!(f, "FAILED: {message}"),
            Self::Skipped { reason } => {
                if let Some(r) = reason {
                    write!(f, "SKIPPED: {r}")
                } else {
                    write!(f, "SKIPPED")
                }
            }
        }
    }
}

/// Represents an action performed by an agent.
///
/// Actions are the fundamental unit of tracking for loop detection.
/// Each action captures what the agent did and when it happened.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentAction {
    /// A shell command was executed.
    Command {
        /// The command string that was executed.
        command: String,
        /// When the command was executed (not serialized).
        #[serde(skip)]
        timestamp: Option<Instant>,
    },

    /// A file was read.
    FileRead {
        /// Path to the file that was read.
        path: PathBuf,
        /// When the file was read (not serialized).
        #[serde(skip)]
        timestamp: Option<Instant>,
    },

    /// A test was executed.
    TestRun {
        /// Name of the test that was run.
        test_name: String,
        /// Result of the test execution.
        result: TestResult,
        /// When the test was run (not serialized).
        #[serde(skip)]
        timestamp: Option<Instant>,
    },

    /// A file was **changed** — the agent edited or wrote it.
    ///
    /// Not a pattern of its own: no number of writes is a loop. It is the
    /// boundary every other pattern is measured against
    /// ([`ActionHistory::since_last_change`]), because an agent that changed
    /// something is, by definition, not going in circles.
    FileWrite {
        /// Path to the file that was changed.
        path: PathBuf,
        /// When it was changed (not serialized).
        #[serde(skip)]
        timestamp: Option<Instant>,
    },
}

impl AgentAction {
    /// Creates a new command action.
    ///
    /// # Arguments
    ///
    /// * `command` - The command string that was executed.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_loop_detector::AgentAction;
    ///
    /// let action = AgentAction::command("cargo build");
    /// ```
    #[must_use]
    pub fn command(command: impl Into<String>) -> Self {
        Self::Command {
            command: command.into(),
            timestamp: Some(Instant::now()),
        }
    }

    /// Creates a new file read action.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the file that was read.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_loop_detector::AgentAction;
    ///
    /// let action = AgentAction::file_read("/home/user/config.toml");
    /// ```
    #[must_use]
    pub fn file_read(path: impl Into<PathBuf>) -> Self {
        Self::FileRead {
            path: path.into(),
            timestamp: Some(Instant::now()),
        }
    }

    /// Creates a new file write action — a file the agent changed.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the file that was changed.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_loop_detector::AgentAction;
    ///
    /// let action = AgentAction::file_write("/home/user/src/main.rs");
    /// ```
    #[must_use]
    pub fn file_write(path: impl Into<PathBuf>) -> Self {
        Self::FileWrite {
            path: path.into(),
            timestamp: Some(Instant::now()),
        }
    }

    /// Creates a new test run action.
    ///
    /// # Arguments
    ///
    /// * `test_name` - Name of the test that was run.
    /// * `result` - Result of the test execution.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_loop_detector::{AgentAction, TestResult};
    ///
    /// let action = AgentAction::test_run(
    ///     "test_authentication",
    ///     TestResult::Failed { message: "assertion failed".to_string() }
    /// );
    /// ```
    #[must_use]
    pub fn test_run(test_name: impl Into<String>, result: TestResult) -> Self {
        Self::TestRun {
            test_name: test_name.into(),
            result,
            timestamp: Some(Instant::now()),
        }
    }

    /// Returns the action type as a string for display purposes.
    #[must_use]
    pub fn action_type(&self) -> &'static str {
        match self {
            Self::Command { .. } => "command",
            Self::FileRead { .. } => "file_read",
            Self::TestRun { .. } => "test_run",
            Self::FileWrite { .. } => "file_write",
        }
    }

    /// Returns a brief description of the action for display purposes.
    #[must_use]
    pub fn brief_description(&self) -> String {
        match self {
            Self::Command { command, .. } => {
                // Truncate long commands for display
                if command.len() > 50 {
                    format!("{}...", &command[..47])
                } else {
                    command.clone()
                }
            }
            Self::FileRead { path, .. } | Self::FileWrite { path, .. } => {
                // Show just the filename for brevity
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string_lossy().to_string())
            }
            Self::TestRun {
                test_name, result, ..
            } => {
                format!(
                    "{} ({})",
                    test_name,
                    if result.is_passed() {
                        "passed"
                    } else if result.is_failed() {
                        "failed"
                    } else {
                        "skipped"
                    }
                )
            }
        }
    }

    /// Returns the command string if this is a Command action.
    #[must_use]
    pub fn as_command(&self) -> Option<&str> {
        match self {
            Self::Command { command, .. } => Some(command),
            _ => None,
        }
    }

    /// Returns the file path if this is a FileRead action.
    #[must_use]
    pub fn as_file_read(&self) -> Option<&PathBuf> {
        match self {
            Self::FileRead { path, .. } => Some(path),
            _ => None,
        }
    }

    /// Returns the test details if this is a TestRun action.
    #[must_use]
    pub fn as_test_run(&self) -> Option<(&str, &TestResult)> {
        match self {
            Self::TestRun {
                test_name, result, ..
            } => Some((test_name, result)),
            _ => None,
        }
    }

    /// Returns the file path if this is a FileWrite action.
    #[must_use]
    pub fn as_file_write(&self) -> Option<&PathBuf> {
        match self {
            Self::FileWrite { path, .. } => Some(path),
            _ => None,
        }
    }

    /// Whether this action **changed** something, and so ends the window
    /// every loop pattern is measured in
    /// ([`ActionHistory::since_last_change`]).
    #[must_use]
    pub fn is_change(&self) -> bool {
        matches!(self, Self::FileWrite { .. })
    }

    /// Returns the timestamp of the action, if available.
    #[must_use]
    pub fn timestamp(&self) -> Option<Instant> {
        match self {
            Self::Command { timestamp, .. }
            | Self::FileRead { timestamp, .. }
            | Self::TestRun { timestamp, .. }
            | Self::FileWrite { timestamp, .. } => *timestamp,
        }
    }
}

impl std::fmt::Display for AgentAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.action_type(), self.brief_description())
    }
}

/// Maintains a history of recent agent actions.
///
/// The history uses a ring-buffer approach to efficiently track the most
/// recent actions while respecting memory limits. When the buffer is full,
/// the oldest action is discarded to make room for new ones.
///
/// # Example
///
/// ```
/// use ah_loop_detector::{ActionHistory, AgentAction};
///
/// // Create history with capacity for 10 actions
/// let mut history = ActionHistory::new(10);
///
/// for i in 0..15 {
///     history.push(AgentAction::command(format!("command_{i}")));
/// }
///
/// // Only the last 10 actions are retained
/// assert_eq!(history.len(), 10);
/// ```
#[derive(Debug, Clone)]
pub struct ActionHistory {
    /// The maximum number of actions to retain.
    max_depth: usize,

    /// The ring buffer of actions.
    actions: VecDeque<AgentAction>,
}

impl ActionHistory {
    /// Creates a new action history with the specified maximum depth.
    ///
    /// # Arguments
    ///
    /// * `max_depth` - The maximum number of actions to retain.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_loop_detector::ActionHistory;
    ///
    /// let history = ActionHistory::new(20);
    /// assert_eq!(history.len(), 0);
    /// ```
    #[must_use]
    pub fn new(max_depth: usize) -> Self {
        Self {
            max_depth,
            actions: VecDeque::with_capacity(max_depth),
        }
    }

    /// Creates a new action history with the default depth.
    #[must_use]
    pub fn with_default_depth() -> Self {
        Self::new(DEFAULT_HISTORY_DEPTH)
    }

    /// Adds an action to the history.
    ///
    /// If the history is at capacity, the oldest action is removed first.
    ///
    /// # Arguments
    ///
    /// * `action` - The action to add.
    pub fn push(&mut self, action: AgentAction) {
        // Remove oldest if at capacity
        if self.actions.len() >= self.max_depth {
            self.actions.pop_front();
        }
        self.actions.push_back(action);
    }

    /// Returns the number of actions in the history.
    #[must_use]
    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// Returns true if the history is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// Returns the maximum depth of the history.
    #[must_use]
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Clears all actions from the history.
    pub fn clear(&mut self) {
        self.actions.clear();
    }

    /// Returns an iterator over the actions, from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &AgentAction> {
        self.actions.iter()
    }

    /// Returns an iterator over the actions in reverse order (newest to oldest).
    pub fn iter_rev(&self) -> impl Iterator<Item = &AgentAction> {
        self.actions.iter().rev()
    }

    /// Returns the most recent action, if any.
    #[must_use]
    pub fn last(&self) -> Option<&AgentAction> {
        self.actions.back()
    }

    /// Returns the most recent N actions.
    ///
    /// # Arguments
    ///
    /// * `n` - The number of actions to return.
    ///
    /// # Returns
    ///
    /// A vector of the most recent N actions, from oldest to newest.
    #[must_use]
    pub fn last_n(&self, n: usize) -> Vec<&AgentAction> {
        let skip = self.actions.len().saturating_sub(n);
        self.actions.iter().skip(skip).collect()
    }

    /// Returns only the Command actions from the history.
    #[must_use]
    pub fn commands(&self) -> Vec<&str> {
        self.actions.iter().filter_map(|a| a.as_command()).collect()
    }

    /// Returns only the FileRead actions from the history.
    #[must_use]
    pub fn file_reads(&self) -> Vec<&PathBuf> {
        self.actions.iter().filter_map(|a| a.as_file_read()).collect()
    }

    /// Returns only the TestRun actions from the history.
    #[must_use]
    pub fn test_runs(&self) -> Vec<(&str, &TestResult)> {
        self.actions.iter().filter_map(|a| a.as_test_run()).collect()
    }

    /// The actions since the agent last **changed** something, oldest to
    /// newest — the window every loop pattern is measured in.
    ///
    /// A loop is the agent getting nowhere. A file the agent wrote is the
    /// substrate's evidence that it got somewhere, so the run of repeats a
    /// detector counts may not span one: `edit → cargo build` three times
    /// over is three windows of one command each, and the read-before-edit
    /// contract Claude Code enforces (`read X → edit X → read X → …`) is a
    /// window of one read each time. Without this the detectors would report
    /// both, which is the worst thing a `trust: substrate` class-1 event can
    /// do — it is injected into the agent's own context.
    ///
    /// With no change in the history at all, the window is the whole
    /// history.
    #[must_use]
    pub fn since_last_change(&self) -> Vec<&AgentAction> {
        let after = self.actions.iter().rposition(AgentAction::is_change).map_or(0, |at| at + 1);
        self.actions.iter().skip(after).collect()
    }

    /// The Command actions of [`Self::since_last_change`].
    #[must_use]
    pub fn commands_since_change(&self) -> Vec<&str> {
        self.since_last_change().into_iter().filter_map(|a| a.as_command()).collect()
    }

    /// The FileRead actions of [`Self::since_last_change`].
    #[must_use]
    pub fn file_reads_since_change(&self) -> Vec<&PathBuf> {
        self.since_last_change().into_iter().filter_map(|a| a.as_file_read()).collect()
    }

    /// The TestRun actions of [`Self::since_last_change`].
    #[must_use]
    pub fn test_runs_since_change(&self) -> Vec<(&str, &TestResult)> {
        self.since_last_change().into_iter().filter_map(|a| a.as_test_run()).collect()
    }
}

impl Default for ActionHistory {
    fn default() -> Self {
        Self::with_default_depth()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_action_history_basic() {
        let mut history = ActionHistory::new(5);

        assert!(history.is_empty());
        assert_eq!(history.len(), 0);

        history.push(AgentAction::command("git status"));
        assert_eq!(history.len(), 1);
        assert!(!history.is_empty());

        history.push(AgentAction::file_read("/test.txt"));
        assert_eq!(history.len(), 2);
    }

    #[test]
    fn test_action_history_depth_limit() {
        let mut history = ActionHistory::new(3);

        history.push(AgentAction::command("cmd1"));
        history.push(AgentAction::command("cmd2"));
        history.push(AgentAction::command("cmd3"));
        history.push(AgentAction::command("cmd4"));

        // Should only have 3 items
        assert_eq!(history.len(), 3);

        // First command should be gone
        let commands: Vec<_> = history.commands();
        assert_eq!(commands, vec!["cmd2", "cmd3", "cmd4"]);
    }

    #[test]
    fn test_action_history_last_n() {
        let mut history = ActionHistory::new(10);

        for i in 0..5 {
            history.push(AgentAction::command(format!("cmd{i}")));
        }

        let last_2 = history.last_n(2);
        assert_eq!(last_2.len(), 2);
        assert!(last_2[0].as_command() == Some("cmd3"));
        assert!(last_2[1].as_command() == Some("cmd4"));

        // Request more than available
        let last_10 = history.last_n(10);
        assert_eq!(last_10.len(), 5);
    }

    #[test]
    fn test_action_history_clear() {
        let mut history = ActionHistory::new(10);
        history.push(AgentAction::command("test"));
        history.push(AgentAction::command("test2"));

        assert!(!history.is_empty());
        history.clear();
        assert!(history.is_empty());
    }

    #[test]
    fn test_action_history_filtering() {
        let mut history = ActionHistory::new(10);

        history.push(AgentAction::command("git status"));
        history.push(AgentAction::file_read("/Cargo.toml"));
        history.push(AgentAction::test_run("test_foo", TestResult::Passed));
        history.push(AgentAction::command("cargo build"));

        assert_eq!(history.commands().len(), 2);
        assert_eq!(history.file_reads().len(), 1);
        assert_eq!(history.test_runs().len(), 1);
    }

    #[test]
    fn test_test_result_display() {
        assert_eq!(TestResult::Passed.to_string(), "PASSED");
        assert_eq!(
            TestResult::Failed {
                message: "error".to_string()
            }
            .to_string(),
            "FAILED: error"
        );
        assert_eq!(TestResult::Skipped { reason: None }.to_string(), "SKIPPED");
        assert_eq!(
            TestResult::Skipped {
                reason: Some("ignore".to_string())
            }
            .to_string(),
            "SKIPPED: ignore"
        );
    }

    #[test]
    fn test_agent_action_constructors() {
        let cmd = AgentAction::command("test");
        assert!(cmd.as_command().is_some());
        assert!(cmd.timestamp().is_some());

        let file = AgentAction::file_read("/test.txt");
        assert!(file.as_file_read().is_some());
        assert!(file.timestamp().is_some());

        let test = AgentAction::test_run("test_foo", TestResult::Passed);
        assert!(test.as_test_run().is_some());
        assert!(test.timestamp().is_some());
    }

    #[test]
    fn test_agent_action_display() {
        let cmd = AgentAction::command("git status");
        assert!(cmd.to_string().contains("command"));
        assert!(cmd.to_string().contains("git status"));

        let long_cmd = AgentAction::command(
            "this is a very long command that should be truncated for display purposes",
        );
        let display = long_cmd.to_string();
        assert!(display.contains("..."));
        assert!(display.len() < 100);
    }

    #[test]
    fn test_test_result_methods() {
        assert!(TestResult::Passed.is_passed());
        assert!(!TestResult::Passed.is_failed());
        assert!(TestResult::Passed.failure_message().is_none());

        let failed = TestResult::Failed {
            message: "error".to_string(),
        };
        assert!(!failed.is_passed());
        assert!(failed.is_failed());
        assert_eq!(failed.failure_message(), Some("error"));
    }
}
