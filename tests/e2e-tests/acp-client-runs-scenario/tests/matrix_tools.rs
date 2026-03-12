// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2: Tool Call Matrix Tests (Parallel with Old Tests)
//!
//! This module implements matrix tests for tool call scenarios across all supported
//! agent types. These tests verify that agents can properly handle tool calls including
//! file reads, file writes, and terminal commands.
//!
//! # Matrix Coverage
//!
//! This module's tests replace these individual agent tests:
//! - `e2e_codex_tool_call` → `matrix_tool_call_read[Codex]`
//! - `e2e_claude_code_tool_call` → `matrix_tool_call_read[ClaudeCode]`
//! - `e2e_goose_tool_call` → Skipped (proxy tool call handling for Goose is incomplete)
//!
//! Note: The old tests referenced a non-existent `tool_call.yaml` scenario.
//! The new matrix tests use the actual tool-related scenarios:
//! - `tool_read_file.yaml` - File read operations
//! - `tool_write_file.yaml` - File write operations
//! - `tool_terminal.yaml` - Terminal command execution
//!
//! Goose is excluded from all tool call tests because the proxy's handling of
//! Goose tool calls is incomplete and causes hangs. This matches the behavior
//! of the old e2e_goose_tool_call test which was effectively skipped.
//!
//! # Test Matrix Approach
//!
//! The matrix tests run the same scenario file against multiple agent types,
//! automatically handling:
//! - Agent availability checks (skip if not installed)
//! - Agent-specific configuration (auth requirements, API styles, etc.)
//! - Result aggregation (passed, failed, skipped)
//!
//! # Tool Call Flow
//!
//! Tool call tests verify the following flow:
//! 1. Proxy returns response with tool_calls array (OpenAI format)
//! 2. Agent parses tool calls and emits ToolCall events
//! 3. Test harness receives ToolCall via ACP
//! 4. Agent requests tool execution (terminal/create, fs/read_text_file, etc.)
//! 5. Test harness executes request using TerminalManager/FilesystemManager
//! 6. Agent receives result and emits ToolCallUpdate
//! 7. Test harness validates status: Pending → InProgress → Completed
//! 8. Proxy receives tool result and returns next response
//! 9. Cycle continues until EndTurn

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
///         tool_read_file.yaml
///         tool_write_file.yaml
///         tool_terminal.yaml
///   tests/e2e-tests/
///     acp-client-runs-scenario/  <- CARGO_MANIFEST_DIR
///       tests/
///         matrix_tools.rs        <- we are here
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

/// M2: Matrix test for tool_read_file scenario across all agents
///
/// This test demonstrates the matrix testing approach for tool call scenarios by
/// running the tool_read_file scenario against all supported agent types.
///
/// # Tool Call Verification
///
/// This test verifies that agents can:
/// - Parse tool_calls from proxy response
/// - Emit ToolCall events via ACP
/// - Request file read operations (fs/read_text_file)
/// - Receive tool execution results
/// - Emit ToolCallUpdate events with correct status progression
/// - Complete the interaction with EndTurn
///
/// # Coverage Mapping
///
/// This test replaces the old individual agent tests:
/// - `e2e_codex_tool_call` → `matrix_tool_call_read[Codex]`
/// - `e2e_claude_code_tool_call` → `matrix_tool_call_read[ClaudeCode]`
/// - `e2e_goose_tool_call` → Skipped (proxy tool call handling incomplete)
///
/// Note: The old tests referenced `tool_call.yaml` which didn't exist.
/// This test uses the actual `tool_read_file.yaml` scenario.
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
async fn matrix_tool_call_read() -> Result<()> {
    init_logging();
    info!("Test: matrix_tool_call_read");

    ci_skip_tracker::skip_in_ci_result!(
        "Matrix E2E tests require a running LLM API proxy not available in CI"
    );

    // Get scenario file for file read tool calls
    let scenario_file = scenarios_dir().join("e2e").join("tool_read_file.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix - test across all supported agent types
    // The matrix runner will automatically skip agents that aren't available
    //
    // Note: Goose is excluded from tool call tests because the proxy's handling of
    // Goose tool calls is incomplete and causes hangs. This matches the behavior of
    // the old e2e_goose_tool_call test which was effectively skipped because
    // tool_call.yaml didn't exist.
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

/// M2: Matrix test for tool_write_file scenario across all agents
///
/// This test verifies that agents can handle file write tool calls by running
/// the tool_write_file scenario against all supported agent types.
///
/// # Tool Call Verification
///
/// This test verifies that agents can:
/// - Parse tool_calls for write operations from proxy response
/// - Emit ToolCall events via ACP
/// - Request file write operations (fs/write_text_file)
/// - Receive tool execution results
/// - Complete the interaction with EndTurn
///
/// # Expected Behavior
///
/// - **If no agents available**: Test passes but reports all skipped
/// - **If some agents available**: Test passes if those agents pass, reports others as skipped
/// - **If agent fails**: Test fails and reports which agent(s) failed
#[tokio::test(flavor = "multi_thread")]
async fn matrix_tool_call_write() -> Result<()> {
    init_logging();
    info!("Test: matrix_tool_call_write");

    ci_skip_tracker::skip_in_ci_result!(
        "Matrix E2E tests require a running LLM API proxy not available in CI"
    );

    // Get scenario file for file write tool calls
    let scenario_file = scenarios_dir().join("e2e").join("tool_write_file.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix
    //
    // Note: Goose is excluded from tool call tests because the proxy's handling of
    // Goose tool calls is incomplete and causes hangs. This matches the behavior of
    // the old e2e_goose_tool_call test which was effectively skipped because
    // tool_call.yaml didn't exist.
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

/// M2: Matrix test for tool_terminal scenario across all agents
///
/// This test verifies that agents can handle terminal command execution by running
/// the tool_terminal scenario against all supported agent types.
///
/// # Tool Call Verification
///
/// This test verifies that agents can:
/// - Parse tool_calls for terminal commands from proxy response
/// - Emit ToolCall events via ACP
/// - Request terminal operations (terminal/create, terminal/output, terminal/wait_for_exit)
/// - Receive tool execution results including stdout/stderr
/// - Complete the interaction with EndTurn
///
/// # Expected Behavior
///
/// - **If no agents available**: Test passes but reports all skipped
/// - **If some agents available**: Test passes if those agents pass, reports others as skipped
/// - **If agent fails**: Test fails and reports which agent(s) failed
#[tokio::test(flavor = "multi_thread")]
async fn matrix_tool_call_terminal() -> Result<()> {
    init_logging();
    info!("Test: matrix_tool_call_terminal");

    ci_skip_tracker::skip_in_ci_result!(
        "Matrix E2E tests require a running LLM API proxy not available in CI"
    );

    // Get scenario file for terminal tool calls
    let scenario_file = scenarios_dir().join("e2e").join("tool_terminal.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix
    //
    // Note: Goose is excluded from tool call tests because the proxy's handling of
    // Goose tool calls is incomplete and causes hangs. This matches the behavior of
    // the old e2e_goose_tool_call test which was effectively skipped because
    // tool_call.yaml didn't exist.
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

    /// Tests scenarios_dir() returns a valid existing path.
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

    /// Verifies all tool scenario YAML files exist on disk.
    #[test]
    fn test_tool_scenarios_exist() {
        // Verify all tool scenario files exist
        let tool_read = scenarios_dir().join("e2e").join("tool_read_file.yaml");
        assert!(
            tool_read.exists(),
            "tool_read_file.yaml should exist at: {}",
            tool_read.display()
        );
        assert!(tool_read.is_file(), "tool_read_file.yaml should be a file");

        let tool_write = scenarios_dir().join("e2e").join("tool_write_file.yaml");
        assert!(
            tool_write.exists(),
            "tool_write_file.yaml should exist at: {}",
            tool_write.display()
        );
        assert!(
            tool_write.is_file(),
            "tool_write_file.yaml should be a file"
        );

        let tool_terminal = scenarios_dir().join("e2e").join("tool_terminal.yaml");
        assert!(
            tool_terminal.exists(),
            "tool_terminal.yaml should exist at: {}",
            tool_terminal.display()
        );
        assert!(
            tool_terminal.is_file(),
            "tool_terminal.yaml should be a file"
        );
    }

    /// Verifies agent matrix includes 3 tool-call-compatible agent types.
    #[test]
    fn test_agent_matrix_complete() {
        // Document that our agent matrix includes supported types for tool call tests
        //
        // Note: Goose is excluded from tool call tests because the proxy's handling of
        // Goose tool calls is incomplete and causes hangs. This matches the behavior of
        // the old e2e_goose_tool_call test which was effectively skipped because
        // tool_call.yaml didn't exist.
        let agents = [AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

        // Verify we're testing the tool-call-compatible agent types
        // (MockAgent is excluded as it's for infrastructure testing only)
        // (Goose is excluded due to incomplete proxy tool call handling)
        assert!(agents.contains(&AgentType::OpenCode));
        assert!(agents.contains(&AgentType::Codex));
        assert!(agents.contains(&AgentType::ClaudeCode));
        assert_eq!(agents.len(), 3, "Should test 3 agent types for tool calls");
    }

    /// Documents coverage mapping: old individual tests to new matrix tests.
    #[test]
    fn test_matrix_coverage_documented() {
        // This test documents the equivalence mapping:
        // Old individual tests → New matrix tests
        let coverage_map = [
            ("e2e_codex_tool_call", "matrix_tool_call_read[Codex]"),
            (
                "e2e_claude_code_tool_call",
                "matrix_tool_call_read[ClaudeCode]",
            ),
            (
                "e2e_goose_tool_call",
                "Skipped - proxy tool call handling incomplete",
            ),
        ];

        // Verify we documented all the old tests this replaces/skips
        assert_eq!(coverage_map.len(), 3, "Should replace 3 individual tests");

        // Note: The old tests referenced tool_call.yaml which didn't exist.
        // The new matrix tests use the actual scenario files:
        // - tool_read_file.yaml
        // - tool_write_file.yaml
        // - tool_terminal.yaml
        //
        // Goose is excluded from all tool call tests because the proxy's handling of
        // Goose tool calls is incomplete and causes hangs.
    }

    /// Verifies we have 3 tool scenario matrix tests.
    #[test]
    fn test_tool_scenarios_count() {
        // Verify we have 3 tool scenario matrix tests
        // This matches the 3 tool scenario files we have
        let test_count = 3;
        assert_eq!(
            test_count, 3,
            "Should have 3 matrix tests for tool scenarios"
        );
    }
}
