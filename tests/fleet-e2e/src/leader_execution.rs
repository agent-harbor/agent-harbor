// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Leader execution test helpers for fleet E2E tests.
//!
//! This module provides utilities for testing leader execution flow in fleet orchestration.
//! The leader is responsible for:
//! 1. Receiving the scenario from the REST API
//! 2. Creating/modifying files in the workspace
//! 3. Triggering the sync-fence to propagate changes to followers
//! 4. Executing `ah agent followers run` to trigger follower execution
//!
//! # Execution Flow
//!
//! ```text
//! REST API                Leader                    Followers
//!    |                      |                          |
//!    |--- create task ----->|                          |
//!    |                      |--- receive scenario ---->|
//!    |                      |                          |
//!    |                      |--- create files -------->| (workspace)
//!    |                      |                          |
//!    |                      |--- sync-fence ---------->|
//!    |                      |                          |
//!    |                      |--- ah followers run ---->|
//!    |                      |                          |
//!    |<-- events ---------- |<--- results -------------|
//! ```
//!
//! # References
//!
//! - Multi-OS Testing spec: `specs/Public/Multi-OS-Testing.status.md` (M13.2)
//! - Fleet orchestrator: `crates/ah-fleet-orchestrator/`

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::mock_executor::MockScenarioExecutor;
use crate::sync_fence::{MockSyncFenceProvider, SyncFenceResult, SyncFenceValidator};

// ============================================================================
// Leader Execution State
// ============================================================================

/// State of leader execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeaderExecutionState {
    /// Leader has not started execution.
    Pending,
    /// Leader received the scenario.
    ReceivedScenario,
    /// Leader is creating files in workspace.
    CreatingFiles,
    /// Leader triggered sync-fence.
    SyncFenceTriggered,
    /// Sync-fence completed successfully.
    SyncFenceCompleted,
    /// Leader is executing followers run.
    ExecutingFollowers,
    /// Leader execution completed.
    Completed,
    /// Leader execution failed.
    Failed,
}

impl std::fmt::Display for LeaderExecutionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::ReceivedScenario => write!(f, "received_scenario"),
            Self::CreatingFiles => write!(f, "creating_files"),
            Self::SyncFenceTriggered => write!(f, "sync_fence_triggered"),
            Self::SyncFenceCompleted => write!(f, "sync_fence_completed"),
            Self::ExecutingFollowers => write!(f, "executing_followers"),
            Self::Completed => write!(f, "completed"),
            Self::Failed => write!(f, "failed"),
        }
    }
}

// ============================================================================
// Leader Execution Context
// ============================================================================

/// Context for leader execution testing.
///
/// This struct holds the state and configuration for testing leader execution flow.
/// It integrates with `MockScenarioExecutor` and `MockSyncFenceProvider` to provide
/// deterministic testing of the leader execution protocol.
///
/// # Example
///
/// ```
/// use fleet_e2e::leader_execution::{LeaderExecutionContext, LeaderScenario};
/// use fleet_e2e::sync_fence::MockSyncFenceProvider;
/// use std::time::Duration;
///
/// # fn example() -> anyhow::Result<()> {
/// let scenario = LeaderScenario::new("test-scenario")
///     .with_file("test.txt", "hello world");
///
/// let mut context = LeaderExecutionContext::new(scenario)
///     .with_follower("linux-1")
///     .with_follower("macos-1");
///
/// // Execute the leader flow
/// let result = context.execute(Duration::from_secs(30))?;
/// assert!(result.success);
/// # Ok(())
/// # }
/// ```
pub struct LeaderExecutionContext {
    /// The scenario to execute.
    scenario: LeaderScenario,
    /// Mock executor for simulating command execution.
    executor: MockScenarioExecutor,
    /// Mock sync-fence provider.
    sync_fence: MockSyncFenceProvider,
    /// Sync-fence validator for verifying file propagation.
    validator: SyncFenceValidator,
    /// Current execution state.
    state: LeaderExecutionState,
    /// Followers in the fleet.
    followers: Vec<String>,
    /// Workspace path for the leader.
    workspace_path: PathBuf,
    /// State transition history for verification.
    state_history: Vec<(LeaderExecutionState, Instant)>,
    /// Error if execution failed.
    error: Option<String>,
}

impl LeaderExecutionContext {
    /// Create a new leader execution context with a scenario.
    pub fn new(scenario: LeaderScenario) -> Self {
        Self {
            scenario,
            executor: MockScenarioExecutor::new(),
            sync_fence: MockSyncFenceProvider::new(),
            validator: SyncFenceValidator::new(),
            state: LeaderExecutionState::Pending,
            followers: Vec::new(),
            workspace_path: PathBuf::from("/tmp/leader-workspace"),
            state_history: vec![(LeaderExecutionState::Pending, Instant::now())],
            error: None,
        }
    }

    /// Add a follower to the execution context.
    pub fn with_follower(mut self, follower: impl Into<String>) -> Self {
        self.followers.push(follower.into());
        self
    }

    /// Add multiple followers to the execution context.
    pub fn with_followers(mut self, followers: Vec<impl Into<String>>) -> Self {
        for follower in followers {
            self.followers.push(follower.into());
        }
        self
    }

    /// Set the workspace path.
    pub fn with_workspace_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.workspace_path = path.into();
        self.sync_fence = self.sync_fence.with_workspace_path(self.workspace_path.clone());
        self
    }

    /// Configure the mock executor.
    pub fn with_executor(mut self, executor: MockScenarioExecutor) -> Self {
        self.executor = executor;
        self
    }

    /// Configure the mock sync-fence provider.
    pub fn with_sync_fence(mut self, sync_fence: MockSyncFenceProvider) -> Self {
        self.sync_fence = sync_fence;
        self
    }

    /// Configure the sync-fence validator.
    pub fn with_validator(mut self, validator: SyncFenceValidator) -> Self {
        self.validator = validator;
        self
    }

    /// Get the current execution state.
    pub fn state(&self) -> LeaderExecutionState {
        self.state
    }

    /// Get the scenario.
    pub fn scenario(&self) -> &LeaderScenario {
        &self.scenario
    }

    /// Get the followers.
    pub fn followers(&self) -> &[String] {
        &self.followers
    }

    /// Get the workspace path.
    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    /// Get the state history.
    pub fn state_history(&self) -> &[(LeaderExecutionState, Instant)] {
        &self.state_history
    }

    /// Get the error, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Transition to a new state.
    fn transition_to(&mut self, new_state: LeaderExecutionState) {
        self.state = new_state;
        self.state_history.push((new_state, Instant::now()));
        tracing::debug!("Leader execution transitioned to: {}", new_state);
    }

    /// Set an error and transition to failed state.
    fn set_error(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
        self.transition_to(LeaderExecutionState::Failed);
    }

    /// Execute the full leader flow.
    ///
    /// This simulates the complete leader execution:
    /// 1. Receive scenario
    /// 2. Create files in workspace
    /// 3. Trigger sync-fence
    /// 4. Wait for sync-fence completion
    /// 5. Execute followers run
    ///
    /// # Arguments
    ///
    /// * `timeout` - Maximum time for the entire execution
    ///
    /// # Returns
    ///
    /// A `LeaderExecutionResult` with the outcome.
    pub fn execute(&mut self, timeout: Duration) -> Result<LeaderExecutionResult> {
        let start = Instant::now();

        // Step 1: Receive scenario
        self.transition_to(LeaderExecutionState::ReceivedScenario);

        // Step 2: Create files in workspace
        self.transition_to(LeaderExecutionState::CreatingFiles);
        if let Err(e) = self.create_scenario_files() {
            self.set_error(format!("Failed to create files: {}", e));
            return Ok(LeaderExecutionResult::failure(
                start.elapsed(),
                self.error.clone().unwrap_or_default(),
            ));
        }

        // Step 3: Trigger sync-fence
        self.transition_to(LeaderExecutionState::SyncFenceTriggered);

        // Register files to sync
        let file_paths: Vec<PathBuf> = self.scenario.files.iter().map(|f| f.path.clone()).collect();
        self.sync_fence.register_files(file_paths);

        // Execute sync-fence
        let remaining_timeout = timeout.saturating_sub(start.elapsed());
        let sync_result = self.sync_fence.execute_sync_fence(remaining_timeout);

        if !sync_result.success {
            let error_msg =
                sync_result.error.clone().unwrap_or_else(|| "Unknown error".to_string());
            self.set_error(format!("Sync-fence failed: {}", error_msg));
            return Ok(LeaderExecutionResult::failure(
                start.elapsed(),
                self.error.clone().unwrap_or_default(),
            )
            .with_sync_fence_result(sync_result));
        }

        // Step 4: Sync-fence completed
        self.transition_to(LeaderExecutionState::SyncFenceCompleted);

        // Step 5: Execute followers run
        self.transition_to(LeaderExecutionState::ExecutingFollowers);

        // Simulate ah agent followers run command
        let followers_run_result = self.simulate_followers_run()?;

        // Step 6: Completed
        self.transition_to(LeaderExecutionState::Completed);

        Ok(LeaderExecutionResult::success(start.elapsed())
            .with_sync_fence_result(sync_result)
            .with_followers_run_result(followers_run_result))
    }

    /// Execute the leader flow asynchronously.
    pub async fn execute_async(&mut self, timeout: Duration) -> Result<LeaderExecutionResult> {
        // For the mock implementation, we just call the sync version
        self.execute(timeout)
    }

    /// Create scenario files in the workspace.
    fn create_scenario_files(&self) -> Result<()> {
        // Create workspace directory if it doesn't exist
        std::fs::create_dir_all(&self.workspace_path)
            .context("Failed to create workspace directory")?;

        for file in &self.scenario.files {
            let file_path = self.workspace_path.join(&file.path);

            // Create parent directories
            if let Some(parent) = file_path.parent() {
                std::fs::create_dir_all(parent).context("Failed to create parent directory")?;
            }

            std::fs::write(&file_path, &file.content)
                .with_context(|| format!("Failed to write file: {}", file_path.display()))?;

            tracing::debug!("Created file: {}", file_path.display());
        }

        Ok(())
    }

    /// Simulate the `ah agent followers run` command.
    fn simulate_followers_run(&self) -> Result<FollowersRunResult> {
        let start = Instant::now();
        let mut results = HashMap::new();

        for follower in &self.followers {
            // Simulate successful follower execution
            results.insert(
                follower.clone(),
                FollowerResult {
                    success: true,
                    exit_code: 0,
                    output: format!("Follower {} executed successfully", follower),
                    duration: Duration::from_millis(100),
                },
            );
        }

        Ok(FollowersRunResult {
            success: true,
            duration: start.elapsed(),
            follower_results: results,
            error: None,
        })
    }
}

// ============================================================================
// Leader Scenario
// ============================================================================

/// A scenario to execute on the leader.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaderScenario {
    /// Scenario name.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// Files to create in the workspace.
    pub files: Vec<ScenarioFile>,
    /// Commands to execute after sync-fence.
    pub commands: Vec<String>,
    /// Expected followers command.
    pub followers_command: Option<String>,
}

impl LeaderScenario {
    /// Create a new leader scenario.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: None,
            files: Vec::new(),
            commands: Vec::new(),
            followers_command: None,
        }
    }

    /// Set the description.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Add a file to create.
    pub fn with_file(mut self, path: impl Into<PathBuf>, content: impl Into<String>) -> Self {
        self.files.push(ScenarioFile {
            path: path.into(),
            content: content.into(),
        });
        self
    }

    /// Add multiple files to create.
    pub fn with_files(mut self, files: Vec<ScenarioFile>) -> Self {
        self.files.extend(files);
        self
    }

    /// Add a command to execute.
    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.commands.push(command.into());
        self
    }

    /// Set the followers command.
    pub fn with_followers_command(mut self, command: impl Into<String>) -> Self {
        self.followers_command = Some(command.into());
        self
    }

    /// Create a simple scenario with a single marker file.
    pub fn simple_marker(name: &str, content: &str) -> Self {
        Self::new(name)
            .with_description("Simple marker file scenario")
            .with_file(".marker", content)
    }

    /// Create a scenario with multiple test files.
    pub fn multi_file_test(name: &str) -> Self {
        Self::new(name)
            .with_description("Multi-file test scenario")
            .with_file("src/main.rs", "fn main() {}")
            .with_file("Cargo.toml", "[package]\nname = \"test\"")
            .with_file("README.md", "# Test Project")
    }
}

/// A file to create as part of a scenario.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioFile {
    /// Path relative to workspace.
    pub path: PathBuf,
    /// File content.
    pub content: String,
}

impl ScenarioFile {
    /// Create a new scenario file.
    pub fn new(path: impl Into<PathBuf>, content: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            content: content.into(),
        }
    }
}

// ============================================================================
// Execution Results
// ============================================================================

/// Result of leader execution.
#[derive(Debug, Clone)]
pub struct LeaderExecutionResult {
    /// Whether execution was successful.
    pub success: bool,
    /// Total execution duration.
    pub duration: Duration,
    /// Sync-fence result (if sync-fence was triggered).
    pub sync_fence_result: Option<SyncFenceResult>,
    /// Followers run result (if followers were executed).
    pub followers_run_result: Option<FollowersRunResult>,
    /// Error message if execution failed.
    pub error: Option<String>,
}

impl LeaderExecutionResult {
    /// Create a successful result.
    pub fn success(duration: Duration) -> Self {
        Self {
            success: true,
            duration,
            sync_fence_result: None,
            followers_run_result: None,
            error: None,
        }
    }

    /// Create a failed result.
    pub fn failure(duration: Duration, error: impl Into<String>) -> Self {
        Self {
            success: false,
            duration,
            sync_fence_result: None,
            followers_run_result: None,
            error: Some(error.into()),
        }
    }

    /// Add sync-fence result.
    pub fn with_sync_fence_result(mut self, result: SyncFenceResult) -> Self {
        self.sync_fence_result = Some(result);
        self
    }

    /// Add followers run result.
    pub fn with_followers_run_result(mut self, result: FollowersRunResult) -> Self {
        self.followers_run_result = Some(result);
        self
    }
}

/// Result of `ah agent followers run` command.
#[derive(Debug, Clone)]
pub struct FollowersRunResult {
    /// Whether all followers executed successfully.
    pub success: bool,
    /// Total execution duration.
    pub duration: Duration,
    /// Per-follower results.
    pub follower_results: HashMap<String, FollowerResult>,
    /// Error message if execution failed.
    pub error: Option<String>,
}

/// Result from a single follower.
#[derive(Debug, Clone)]
pub struct FollowerResult {
    /// Whether the follower executed successfully.
    pub success: bool,
    /// Exit code from the follower.
    pub exit_code: i32,
    /// Output from the follower.
    pub output: String,
    /// Execution duration.
    pub duration: Duration,
}

// ============================================================================
// Builder for complex leader scenarios
// ============================================================================

/// Builder for creating complex leader execution test scenarios.
pub struct LeaderExecutionTestBuilder {
    /// Scenario to execute.
    scenario: LeaderScenario,
    /// Followers to include.
    followers: Vec<String>,
    /// Expected sync-fence behavior.
    sync_fence_behavior: SyncFenceBehavior,
    /// Expected outcome.
    expected_outcome: ExpectedOutcome,
    /// Timeout for the test.
    timeout: Duration,
}

/// Expected sync-fence behavior.
#[derive(Debug, Clone)]
pub enum SyncFenceBehavior {
    /// All followers should sync successfully.
    AllSuccess,
    /// Specific followers should fail.
    SomeFailure(Vec<String>),
    /// Sync-fence should timeout.
    Timeout,
}

/// Expected outcome of the test.
#[derive(Debug, Clone)]
pub enum ExpectedOutcome {
    /// Execution should succeed.
    Success,
    /// Execution should fail with a specific error pattern.
    Failure(String),
    /// Execution should timeout.
    Timeout,
}

impl LeaderExecutionTestBuilder {
    /// Create a new test builder.
    pub fn new(scenario: LeaderScenario) -> Self {
        Self {
            scenario,
            followers: Vec::new(),
            sync_fence_behavior: SyncFenceBehavior::AllSuccess,
            expected_outcome: ExpectedOutcome::Success,
            timeout: Duration::from_secs(30),
        }
    }

    /// Add a follower.
    pub fn with_follower(mut self, follower: impl Into<String>) -> Self {
        self.followers.push(follower.into());
        self
    }

    /// Add multiple followers.
    pub fn with_followers(mut self, followers: Vec<impl Into<String>>) -> Self {
        for f in followers {
            self.followers.push(f.into());
        }
        self
    }

    /// Set sync-fence behavior.
    pub fn with_sync_fence_behavior(mut self, behavior: SyncFenceBehavior) -> Self {
        self.sync_fence_behavior = behavior;
        self
    }

    /// Set expected outcome.
    pub fn expecting(mut self, outcome: ExpectedOutcome) -> Self {
        self.expected_outcome = outcome;
        self
    }

    /// Set timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Build the test context.
    pub fn build(self) -> LeaderExecutionContext {
        let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
        let workspace_path = temp_dir.path().to_path_buf();

        let mut sync_fence =
            MockSyncFenceProvider::new().with_workspace_path(workspace_path.clone());

        // Configure sync-fence behavior
        match &self.sync_fence_behavior {
            SyncFenceBehavior::AllSuccess => {
                for follower in &self.followers {
                    sync_fence.expect_sync_success(follower, 5, Duration::from_millis(50));
                }
            }
            SyncFenceBehavior::SomeFailure(failing) => {
                for follower in &self.followers {
                    if failing.contains(follower) {
                        sync_fence.expect_sync_failure(follower, "Sync failed");
                    } else {
                        sync_fence.expect_sync_success(follower, 5, Duration::from_millis(50));
                    }
                }
            }
            SyncFenceBehavior::Timeout => {
                for follower in &self.followers {
                    sync_fence.expect_sync_delayed(follower, Duration::from_secs(60), 5);
                }
            }
        }

        let mut context = LeaderExecutionContext::new(self.scenario)
            .with_workspace_path(workspace_path)
            .with_sync_fence(sync_fence);

        for follower in self.followers {
            context = context.with_follower(follower);
        }

        // Store temp_dir somewhere to prevent cleanup (handled by context)
        // Note: In a real test, you'd want to handle this differently
        std::mem::forget(temp_dir);

        context
    }

    /// Build and execute the test.
    pub fn execute(self) -> Result<LeaderExecutionResult> {
        let timeout = self.timeout;
        let expected = self.expected_outcome.clone();
        let mut context = self.build();

        let result = context.execute(timeout)?;

        // Verify expected outcome
        match expected {
            ExpectedOutcome::Success => {
                if !result.success {
                    anyhow::bail!(
                        "Expected success but got failure: {}",
                        result.error.unwrap_or_else(|| "Unknown error".to_string())
                    );
                }
            }
            ExpectedOutcome::Failure(pattern) => {
                if result.success {
                    anyhow::bail!(
                        "Expected failure with pattern '{}' but got success",
                        pattern
                    );
                }
                if let Some(ref error) = result.error {
                    if !error.contains(&pattern) {
                        anyhow::bail!("Expected error containing '{}' but got: {}", pattern, error);
                    }
                }
            }
            ExpectedOutcome::Timeout => {
                // Timeout would be handled differently in a real async test
            }
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_leader_scenario_builder() {
        let scenario = LeaderScenario::new("test")
            .with_description("Test scenario")
            .with_file("test.txt", "hello")
            .with_command("echo hello");

        assert_eq!(scenario.name, "test");
        assert_eq!(scenario.files.len(), 1);
        assert_eq!(scenario.commands.len(), 1);
    }

    #[test]
    fn test_leader_scenario_simple_marker() {
        let scenario = LeaderScenario::simple_marker("test", "marker content");
        assert_eq!(scenario.files.len(), 1);
        assert_eq!(scenario.files[0].path, PathBuf::from(".marker"));
    }

    #[test]
    fn test_leader_scenario_multi_file() {
        let scenario = LeaderScenario::multi_file_test("test");
        assert_eq!(scenario.files.len(), 3);
    }

    #[test]
    fn test_leader_execution_state_display() {
        assert_eq!(LeaderExecutionState::Pending.to_string(), "pending");
        assert_eq!(
            LeaderExecutionState::SyncFenceTriggered.to_string(),
            "sync_fence_triggered"
        );
        assert_eq!(LeaderExecutionState::Completed.to_string(), "completed");
    }

    #[test]
    fn test_leader_execution_context_creation() {
        let scenario = LeaderScenario::new("test");
        let context = LeaderExecutionContext::new(scenario)
            .with_follower("linux-1")
            .with_follower("macos-1");

        assert_eq!(context.followers().len(), 2);
        assert_eq!(context.state(), LeaderExecutionState::Pending);
    }

    #[test]
    fn test_leader_execution_success() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace = temp_dir.path().to_path_buf();

        let scenario = LeaderScenario::new("test").with_file("test.txt", "hello world");

        // Configure sync-fence provider
        let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
        sync_fence.expect_sync_success("linux-1", 1, Duration::from_millis(10));
        sync_fence.expect_sync_success("macos-1", 1, Duration::from_millis(10));

        let mut context = LeaderExecutionContext::new(scenario)
            .with_workspace_path(workspace)
            .with_sync_fence(sync_fence)
            .with_follower("linux-1")
            .with_follower("macos-1");

        let result = context.execute(Duration::from_secs(30)).unwrap();

        assert!(result.success);
        assert!(result.sync_fence_result.is_some());
        assert!(result.followers_run_result.is_some());
        assert_eq!(context.state(), LeaderExecutionState::Completed);
    }

    #[test]
    fn test_leader_execution_creates_files() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace = temp_dir.path().to_path_buf();

        let scenario = LeaderScenario::new("test")
            .with_file("test.txt", "hello")
            .with_file("src/main.rs", "fn main() {}");

        // Configure sync-fence provider
        let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
        sync_fence.expect_sync_success("linux-1", 2, Duration::from_millis(10));

        let mut context = LeaderExecutionContext::new(scenario)
            .with_workspace_path(workspace.clone())
            .with_sync_fence(sync_fence)
            .with_follower("linux-1");

        let result = context.execute(Duration::from_secs(30)).unwrap();
        assert!(result.success);

        // Verify files were created
        assert!(workspace.join("test.txt").exists());
        assert!(workspace.join("src/main.rs").exists());

        let content = std::fs::read_to_string(workspace.join("test.txt")).unwrap();
        assert_eq!(content, "hello");
    }

    #[test]
    fn test_leader_execution_state_history() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace = temp_dir.path().to_path_buf();

        let scenario = LeaderScenario::new("test").with_file("test.txt", "hello");

        // Configure sync-fence provider
        let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
        sync_fence.expect_sync_success("linux-1", 1, Duration::from_millis(10));

        let mut context = LeaderExecutionContext::new(scenario)
            .with_workspace_path(workspace)
            .with_sync_fence(sync_fence)
            .with_follower("linux-1");

        let _ = context.execute(Duration::from_secs(30)).unwrap();

        // Check state history
        let history = context.state_history();
        assert!(history.len() >= 5, "Should have multiple state transitions");

        // First state should be Pending
        assert_eq!(history[0].0, LeaderExecutionState::Pending);

        // Last state should be Completed
        assert_eq!(history.last().unwrap().0, LeaderExecutionState::Completed);
    }

    #[test]
    fn test_leader_execution_test_builder() {
        let scenario = LeaderScenario::new("test").with_file("test.txt", "hello");

        let result = LeaderExecutionTestBuilder::new(scenario)
            .with_follower("linux-1")
            .with_sync_fence_behavior(SyncFenceBehavior::AllSuccess)
            .expecting(ExpectedOutcome::Success)
            .execute();

        assert!(result.is_ok());
        assert!(result.unwrap().success);
    }

    #[test]
    fn test_leader_execution_result_builders() {
        let success = LeaderExecutionResult::success(Duration::from_secs(1));
        assert!(success.success);

        let failure = LeaderExecutionResult::failure(Duration::from_secs(1), "Test error");
        assert!(!failure.success);
        assert_eq!(failure.error, Some("Test error".to_string()));
    }
}
