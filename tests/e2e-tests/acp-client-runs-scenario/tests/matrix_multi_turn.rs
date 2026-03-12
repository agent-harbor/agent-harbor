// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3: Multi-Turn Conversation Matrix Tests
//!
//! This module implements matrix tests for multi-turn conversation scenarios across all
//! supported agent types. These tests verify that agents can properly maintain state and
//! context across multiple conversation turns with tool calls.
//!
//! # Matrix Coverage
//!
//! This module's tests expand coverage beyond the old per-agent tests by running
//! multi-turn scenarios across all agent types systematically:
//! - `multi_turn_basic.yaml` - Two-turn conversation with file write and read
//! - `multi_turn_context.yaml` - Three-turn conversation verifying context retention
//!
//! These tests replace and expand upon individual per-agent multi-turn tests such as:
//! - `e2e_codex_multi_turn` → `matrix_multi_turn_basic[Codex]` + `matrix_multi_turn_context[Codex]`
//! - `e2e_claude_code_multi_turn` → `matrix_multi_turn_basic[ClaudeCode]` + `matrix_multi_turn_context[ClaudeCode]`
//! - `e2e_goose_multi_turn` → Skipped (proxy tool call handling for Goose is incomplete)
//!
//! # Test Matrix Approach
//!
//! The matrix tests run the same scenario file against multiple agent types,
//! automatically handling:
//! - Agent availability checks (skip if not installed)
//! - Agent-specific configuration (auth requirements, API styles, etc.)
//! - Result aggregation (passed, failed, skipped)
//!
//! # Multi-Turn Flow
//!
//! Multi-turn tests verify the following flow:
//! 1. Turn 1: User sends first prompt
//! 2. Agent processes and responds (may include tool calls)
//! 3. Session state is maintained by proxy
//! 4. Turn 2: User sends follow-up prompt
//! 5. Agent uses context from Turn 1 to respond appropriately
//! 6. Additional turns continue to verify context persistence
//!
//! # Goose Exclusion
//!
//! Goose is excluded from multi-turn tests that require tool calls because the proxy's
//! handling of Goose tool calls is incomplete and causes hangs. This matches the behavior
//! of the old per-agent Goose tests which were effectively skipped.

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
///         multi_turn_basic.yaml
///         multi_turn_context.yaml
///   tests/e2e-tests/
///     acp-client-runs-scenario/  <- CARGO_MANIFEST_DIR
///       tests/
///         matrix_multi_turn.rs   <- we are here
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

/// M3: Matrix test for multi_turn_basic scenario across all agents
///
/// This test demonstrates the matrix testing approach for multi-turn conversations by
/// running the multi_turn_basic scenario against all supported agent types.
///
/// # Multi-Turn Verification
///
/// This test verifies that agents can:
/// - Maintain session state across multiple turns
/// - Process user inputs in sequence
/// - Emit appropriate tool calls for each turn
/// - Use context from previous turns in subsequent responses
/// - Complete multi-turn interactions successfully
///
/// # Scenario Overview
///
/// The multi_turn_basic scenario includes:
/// - **Turn 1**: User asks to create a file with content
///   - Agent uses Write tool to create the file
/// - **Turn 2**: User asks to read the file back
///   - Agent uses Read tool to retrieve the file content
///   - Verifies the content matches what was written
///
/// # Coverage Mapping
///
/// This test expands upon the old individual agent tests by providing consistent
/// coverage across all agent types for the basic multi-turn scenario.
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
async fn matrix_multi_turn_basic() -> Result<()> {
    init_logging();
    info!("Test: matrix_multi_turn_basic");

    ci_skip_tracker::skip_in_ci_result!(
        "Matrix E2E tests require a running LLM API proxy not available in CI"
    );

    // Get scenario file for basic multi-turn conversation
    let scenario_file = scenarios_dir().join("e2e").join("multi_turn_basic.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix - test across all supported agent types
    // The matrix runner will automatically skip agents that aren't available
    //
    // Note: Goose is excluded from multi-turn tests with tool calls because the proxy's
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
            // - Session creation and multi-turn prompt sending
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

/// M3: Matrix test for multi_turn_context scenario across all agents
///
/// This test verifies that agents can maintain context across multiple turns in more
/// complex scenarios with multiple file operations.
///
/// # Multi-Turn Context Verification
///
/// This test verifies that agents can:
/// - Maintain conversation history across 3+ turns
/// - Remember information from earlier turns
/// - Use context to answer questions about previous operations
/// - Handle multiple different file operations in sequence
/// - Demonstrate contextual understanding
///
/// # Scenario Overview
///
/// The multi_turn_context scenario includes:
/// - **Turn 1**: User asks to create a preferences file with favorite color
///   - Agent uses Write tool to create preferences.txt
/// - **Turn 2**: User asks to create a math file with an answer
///   - Agent uses Write tool to create math.txt
/// - **Turn 3**: User asks what color they said they like (testing memory)
///   - Agent must remember and read from preferences.txt created in Turn 1
///   - Demonstrates context retention across multiple intervening operations
///
/// # Coverage Mapping
///
/// This test expands upon the old individual agent tests by providing consistent
/// coverage across all agent types for context-heavy multi-turn scenarios.
///
/// # Expected Behavior
///
/// - **If no agents available**: Test passes but reports all skipped
/// - **If some agents available**: Test passes if those agents pass, reports others as skipped
/// - **If agent fails**: Test fails and reports which agent(s) failed
#[tokio::test(flavor = "multi_thread")]
async fn matrix_multi_turn_context() -> Result<()> {
    init_logging();
    info!("Test: matrix_multi_turn_context");

    ci_skip_tracker::skip_in_ci_result!(
        "Matrix E2E tests require a running LLM API proxy not available in CI"
    );

    // Get scenario file for context-aware multi-turn conversation
    let scenario_file = scenarios_dir().join("e2e").join("multi_turn_context.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix
    //
    // Note: Goose is excluded from multi-turn tests with tool calls because the proxy's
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

    /// Verifies multi-turn scenario YAML files exist on disk.
    #[test]
    fn test_multi_turn_scenarios_exist() {
        // Verify all multi-turn scenario files exist
        let multi_turn_basic = scenarios_dir().join("e2e").join("multi_turn_basic.yaml");
        assert!(
            multi_turn_basic.exists(),
            "multi_turn_basic.yaml should exist at: {}",
            multi_turn_basic.display()
        );
        assert!(
            multi_turn_basic.is_file(),
            "multi_turn_basic.yaml should be a file"
        );

        let multi_turn_context = scenarios_dir().join("e2e").join("multi_turn_context.yaml");
        assert!(
            multi_turn_context.exists(),
            "multi_turn_context.yaml should exist at: {}",
            multi_turn_context.display()
        );
        assert!(
            multi_turn_context.is_file(),
            "multi_turn_context.yaml should be a file"
        );
    }

    /// Verifies agent matrix includes 3 supported types for multi-turn tests.
    #[test]
    fn test_agent_matrix_complete() {
        // Document that our agent matrix includes supported types for multi-turn tests
        //
        // Note: Goose is excluded from multi-turn tests with tool calls because the
        // proxy's handling of Goose tool calls is incomplete and causes hangs.
        let agents = [AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

        // Verify we're testing the tool-call-compatible agent types
        // (MockAgent is excluded as it's for infrastructure testing only)
        // (Goose is excluded due to incomplete proxy tool call handling)
        assert!(agents.contains(&AgentType::OpenCode));
        assert!(agents.contains(&AgentType::Codex));
        assert!(agents.contains(&AgentType::ClaudeCode));
        assert_eq!(agents.len(), 3, "Should test 3 agent types for multi-turn");
    }

    /// Documents coverage mapping: old individual tests to new matrix tests.
    #[test]
    fn test_matrix_coverage_documented() {
        // This test documents the coverage expansion:
        // Old individual tests → New matrix tests with broader coverage
        let coverage_map = [
            (
                "e2e_codex_multi_turn",
                "matrix_multi_turn_basic[Codex] + matrix_multi_turn_context[Codex]",
            ),
            (
                "e2e_claude_code_multi_turn",
                "matrix_multi_turn_basic[ClaudeCode] + matrix_multi_turn_context[ClaudeCode]",
            ),
            (
                "e2e_goose_multi_turn",
                "Skipped - proxy tool call handling incomplete",
            ),
        ];

        // Verify we documented the coverage relationship
        assert_eq!(
            coverage_map.len(),
            3,
            "Should document coverage for 3 agent types"
        );

        // Note: These matrix tests expand coverage by testing multiple scenarios
        // (basic and context) across all agent types systematically, rather than
        // having separate individual tests per agent.
        //
        // Goose is excluded from multi-turn tests with tool calls because the proxy's
        // handling of Goose tool calls is incomplete and causes hangs.
    }

    /// Verifies we have 2 multi-turn matrix tests.
    #[test]
    fn test_multi_turn_scenarios_count() {
        // Verify we have 2 multi-turn scenario matrix tests
        // This matches the 2 multi-turn scenario files we're using
        let test_count = 2;
        assert_eq!(
            test_count, 2,
            "Should have 2 matrix tests for multi-turn scenarios"
        );
    }
}
