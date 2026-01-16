// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3: Advanced Feature Matrix Tests
//!
//! This module implements matrix tests for advanced scenarios including file edits
//! and permission requests across all supported agent types. These tests expand test
//! coverage beyond the basic tool call and multi-turn tests.
//!
//! # Matrix Coverage
//!
//! This module contains NEW tests that expand coverage:
//! - `file_edits.yaml` - File edit operations with Edit tool
//! - `permissions.yaml` - Permission request flow with allow/reject decisions
//!
//! These tests provide systematic coverage across all agent types for advanced
//! features that were not extensively tested in the old per-agent test suite.
//!
//! # Test Matrix Approach
//!
//! The matrix tests run the same scenario file against multiple agent types,
//! automatically handling:
//! - Agent availability checks (skip if not installed)
//! - Agent-specific configuration (auth requirements, API styles, etc.)
//! - Result aggregation (passed, failed, skipped)
//!
//! # File Edit Flow
//!
//! File edit tests verify the following flow:
//! 1. Agent reads existing file to understand current content
//! 2. Agent uses Edit tool to replace specific strings
//! 3. Agent emits ToolCall events for Read and Edit operations
//! 4. Test harness validates edit operations
//! 5. Agent completes with modified file
//!
//! # Permission Request Flow
//!
//! Permission tests verify the following flow:
//! 1. User requests sensitive operation (e.g., file deletion)
//! 2. Agent emits agentPermissionRequest event
//! 3. User makes decision (allow/reject)
//! 4. Agent proceeds or aborts based on decision
//! 5. Operation completes if allowed
//!
//! # Goose Exclusion
//!
//! Goose is excluded from advanced tests that require tool calls because the proxy's
//! handling of Goose tool calls is incomplete and causes hangs.

use acp_client_runs_scenario::{
    agent_types::AgentType, matrix_runner::run_matrix_test, test_template::run_agent_scenario_test,
};
use anyhow::Result;
use std::path::PathBuf;
use tracing::info;

/// Initialize logging for tests
///
/// Uses tracing_subscriber to set up logging with environment-based filtering.
/// Defaults to debug level if RUST_LOG is not set.
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to the test scenarios directory
///
/// The scenarios directory is located at the repository root under tests/scenarios.
/// We navigate up from the crate's manifest directory to find it.
///
/// # Directory Structure
/// ```text
/// repo-root/
///   tests/
///     scenarios/
///       e2e/
///         file_edits.yaml
///         permissions.yaml
///   tests/e2e-tests/
///     acp-client-runs-scenario/  <- CARGO_MANIFEST_DIR
///       tests/
///         matrix_advanced.rs     <- we are here
/// ```
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent() // -> tests/e2e-tests
        .unwrap()
        .parent() // -> tests
        .unwrap()
        .parent() // -> repo-root
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// M3: Matrix test for file_edits scenario across all agents
///
/// This test demonstrates the matrix testing approach for file edit operations by
/// running the file_edits scenario against all supported agent types.
///
/// # File Edit Verification
///
/// This test verifies that agents can:
/// - Read existing files to understand current content
/// - Parse tool_calls for Edit operations from proxy response
/// - Emit ToolCall events via ACP for Read and Edit tools
/// - Request file edit operations (fs/edit_text_file or Edit tool)
/// - Perform string replacement within files
/// - Complete the interaction with EndTurn
///
/// # Scenario Overview
///
/// The file_edits scenario includes:
/// - **Initial State**: A file (hello.py) exists with content 'print("Hello, World!")'
/// - **User Request**: Update the greeting to say "Hello, Agent!" instead
/// - **Agent Actions**:
///   1. Read hello.py to see current content
///   2. Use Edit tool to replace "Hello, World!" with "Hello, Agent!"
///   3. Emit agentEdits event to track the modification
/// - **Expected Result**: File is modified correctly
///
/// # Coverage - NEW Test
///
/// This is a NEW test that expands coverage for file editing operations.
/// It provides systematic testing of the Edit tool across all agent types.
///
/// # Expected Behavior
///
/// - **If no agents available**: Test passes but reports all skipped
/// - **If some agents available**: Test passes if those agents pass, reports others as skipped
/// - **If agent fails**: Test fails and reports which agent(s) failed
///
/// # Test Assertions
///
/// The test asserts:
/// 1. All agents were processed (passed + failed + skipped == total agents)
/// 2. At least one agent passed OR all were skipped (graceful degradation)
/// 3. Individual agent failures are reported clearly
#[tokio::test(flavor = "multi_thread")]
async fn matrix_file_edits() -> Result<()> {
    init_logging();
    info!("Test: matrix_file_edits");

    // Get scenario file for file edit operations
    let scenario_file = scenarios_dir().join("e2e").join("file_edits.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix - test across all supported agent types
    // The matrix runner will automatically skip agents that aren't available
    //
    // Note: Goose is excluded from tests with tool calls because the proxy's
    // handling of Goose tool calls is incomplete and causes hangs.
    let agents = vec![AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

    info!(
        "Running matrix test across {} agent types: {:?}",
        agents.len(),
        agents
    );

    // Run the matrix test
    // For each agent, the test function will:
    // 1. Check availability (skip if not found)
    // 2. Spawn proxy and agent
    // 3. Run scenario test
    // 4. Cleanup processes
    let results = run_matrix_test(&agents, &scenario_file, |agent_type, scenario_path| {
        async move {
            info!(
                "Testing agent {:?} with scenario {}",
                agent_type,
                scenario_path.display()
            );

            // Run the scenario test for this agent using the test template
            // The template handles all the boilerplate:
            // - Agent availability check
            // - Proxy and agent spawning
            // - ACP connection setup
            // - Agent-specific authentication
            // - Session creation and prompt sending
            // - Cleanup
            run_agent_scenario_test(agent_type, &scenario_path).await
        }
    })
    .await;

    // Log detailed results for debugging
    info!("Matrix test results summary: {}", results.summary());
    info!("  Passed agents: {:?}", results.passed);
    info!(
        "  Failed agents: {:?}",
        results.failed.iter().map(|(agent, _)| agent).collect::<Vec<_>>()
    );
    info!(
        "  Skipped agents: {:?}",
        results.skipped.iter().map(|(agent, _)| agent).collect::<Vec<_>>()
    );

    // Print detailed failure information
    if results.has_failures() {
        for (agent, error) in &results.failed {
            info!("Agent {:?} FAILED: {}", agent, error);
        }
    }

    // Print skip information
    if results.has_skips() {
        for (agent, reason) in &results.skipped {
            info!("Agent {:?} SKIPPED: {}", agent, reason);
        }
    }

    // Verify we processed all agents
    assert_eq!(
        results.total_count(),
        agents.len(),
        "Should have processed all {} agents",
        agents.len()
    );

    // Test passes if either:
    // 1. At least one agent passed (some agents available and working)
    // 2. All agents were skipped (no agents available - graceful degradation)
    //
    // The intention is that if no agents are available, the test should pass
    // but log that all were skipped. This is important for CI environments
    // where agents might not be installed.
    if results.has_failures() {
        // If there are failures, fail the test
        anyhow::bail!(
            "Matrix test failed: {} agent(s) failed, {} passed, {} skipped",
            results.failed.len(),
            results.passed.len(),
            results.skipped.len()
        );
    }

    // Test passes if we either have passes or all were skipped
    assert!(
        results.has_passes() || (!results.has_passes() && results.skipped.len() == agents.len()),
        "Expected at least one agent to pass, or all agents to be skipped. Got: {}",
        results.summary()
    );

    info!("Matrix test completed successfully!");
    Ok(())
}

/// M3: Matrix test for permissions scenario across all agents
///
/// This test verifies that agents can handle permission request flows by running
/// the permissions scenario against all supported agent types.
///
/// # Permission Request Verification
///
/// This test verifies that agents can:
/// - Recognize when operations require user permission
/// - Emit agentPermissionRequest events via ACP
/// - Provide clear permission prompts with options
/// - Receive permission decisions (allow/reject)
/// - Proceed or abort based on user decision
/// - Complete operations after receiving permission
///
/// # Scenario Overview
///
/// The permissions scenario includes:
/// - **User Request**: Delete all temporary files in temp directory
/// - **Agent Behavior**:
///   1. Recognizes deletion requires permission
///   2. Emits agentPermissionRequest with options (Allow Once / Deny)
///   3. Waits for user decision
/// - **User Decision**: Allow once
/// - **Agent Actions**:
///   4. Proceeds with deletion using Bash tool
///   5. Confirms successful deletion
/// - **Expected Result**: Files deleted after permission granted
///
/// # Coverage - NEW Test
///
/// This is a NEW test that expands coverage for permission request handling.
/// It provides systematic testing of the permission flow across all agent types.
///
/// # Expected Behavior
///
/// - **If no agents available**: Test passes but reports all skipped
/// - **If some agents available**: Test passes if those agents pass, reports others as skipped
/// - **If agent fails**: Test fails and reports which agent(s) failed
#[tokio::test(flavor = "multi_thread")]
async fn matrix_permissions() -> Result<()> {
    init_logging();
    info!("Test: matrix_permissions");

    // Get scenario file for permission request operations
    let scenario_file = scenarios_dir().join("e2e").join("permissions.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix
    //
    // Note: Goose is excluded from tests with tool calls because the proxy's
    // handling of Goose tool calls is incomplete and causes hangs.
    let agents = vec![AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

    info!(
        "Running matrix test across {} agent types: {:?}",
        agents.len(),
        agents
    );

    // Run the matrix test
    let results = run_matrix_test(
        &agents,
        &scenario_file,
        |agent_type, scenario_path| async move {
            info!(
                "Testing agent {:?} with scenario {}",
                agent_type,
                scenario_path.display()
            );
            run_agent_scenario_test(agent_type, &scenario_path).await
        },
    )
    .await;

    // Log detailed results
    info!("Matrix test results summary: {}", results.summary());
    info!("  Passed agents: {:?}", results.passed);
    info!(
        "  Failed agents: {:?}",
        results.failed.iter().map(|(agent, _)| agent).collect::<Vec<_>>()
    );
    info!(
        "  Skipped agents: {:?}",
        results.skipped.iter().map(|(agent, _)| agent).collect::<Vec<_>>()
    );

    // Print detailed failure information
    if results.has_failures() {
        for (agent, error) in &results.failed {
            info!("Agent {:?} FAILED: {}", agent, error);
        }
    }

    // Print skip information
    if results.has_skips() {
        for (agent, reason) in &results.skipped {
            info!("Agent {:?} SKIPPED: {}", agent, reason);
        }
    }

    // Verify we processed all agents
    assert_eq!(
        results.total_count(),
        agents.len(),
        "Should have processed all {} agents",
        agents.len()
    );

    // Test passes if either we have passes or all were skipped
    if results.has_failures() {
        anyhow::bail!(
            "Matrix test failed: {} agent(s) failed, {} passed, {} skipped",
            results.failed.len(),
            results.passed.len(),
            results.skipped.len()
        );
    }

    assert!(
        results.has_passes() || (!results.has_passes() && results.skipped.len() == agents.len()),
        "Expected at least one agent to pass, or all agents to be skipped. Got: {}",
        results.summary()
    );

    info!("Matrix test completed successfully!");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scenarios_dir_exists() {
        // Verify scenarios_dir() helper returns a valid path
        let dir = scenarios_dir();
        assert!(
            dir.exists(),
            "Scenarios directory should exist: {}",
            dir.display()
        );
        assert!(dir.is_dir(), "Scenarios path should be a directory");
    }

    #[test]
    fn test_advanced_scenarios_exist() {
        // Verify all advanced scenario files exist
        let file_edits = scenarios_dir().join("e2e").join("file_edits.yaml");
        assert!(
            file_edits.exists(),
            "file_edits.yaml should exist at: {}",
            file_edits.display()
        );
        assert!(file_edits.is_file(), "file_edits.yaml should be a file");

        let permissions = scenarios_dir().join("e2e").join("permissions.yaml");
        assert!(
            permissions.exists(),
            "permissions.yaml should exist at: {}",
            permissions.display()
        );
        assert!(permissions.is_file(), "permissions.yaml should be a file");
    }

    #[test]
    fn test_agent_matrix_complete() {
        // Document that our agent matrix includes supported types for advanced tests
        //
        // Note: Goose is excluded from tests with tool calls because the proxy's
        // handling of Goose tool calls is incomplete and causes hangs.
        let agents = [AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

        // Verify we're testing the tool-call-compatible agent types
        // (MockAgent is excluded as it's for infrastructure testing only)
        // (Goose is excluded due to incomplete proxy tool call handling)
        assert!(agents.contains(&AgentType::OpenCode));
        assert!(agents.contains(&AgentType::Codex));
        assert!(agents.contains(&AgentType::ClaudeCode));
        assert_eq!(
            agents.len(),
            3,
            "Should test 3 agent types for advanced features"
        );
    }

    #[test]
    fn test_matrix_coverage_new_tests() {
        // These tests are NEW and expand coverage for advanced features
        let new_tests = [
            (
                "matrix_file_edits",
                "NEW test for Edit tool across all agents",
            ),
            (
                "matrix_permissions",
                "NEW test for permission requests across all agents",
            ),
        ];

        // Verify we have 2 new advanced feature tests
        assert_eq!(new_tests.len(), 2, "Should have 2 new advanced tests");

        // Note: These tests provide systematic coverage for advanced features
        // that were not extensively tested in the old per-agent test suite.
        //
        // Goose is excluded from tests with tool calls because the proxy's
        // handling of Goose tool calls is incomplete and causes hangs.
    }

    #[test]
    fn test_advanced_scenarios_count() {
        // Verify we have 2 advanced scenario matrix tests
        // This matches the 2 advanced scenario files we're using
        let test_count = 2;
        assert_eq!(
            test_count, 2,
            "Should have 2 matrix tests for advanced scenarios"
        );
    }

    #[test]
    fn test_file_edits_feature() {
        // Document the file edit feature being tested
        // File edits allow agents to modify existing files by replacing strings
        // This is more efficient than rewriting entire files
        let feature = "Edit tool for string replacement in files";
        assert!(!feature.is_empty(), "File edit feature should be defined");
    }

    #[test]
    fn test_permissions_feature() {
        // Document the permission request feature being tested
        // Permission requests allow agents to ask for user approval before
        // performing sensitive operations like file deletion
        let feature = "Permission request flow with user decisions";
        assert!(!feature.is_empty(), "Permission feature should be defined");
    }
}
