// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1: First Matrix Test with Equivalence Verification
//!
//! This module implements the first matrix test that runs the simple_text scenario
//! across all supported agent types, verifying that the matrix infrastructure works
//! correctly.
//!
//! # Matrix Coverage
//!
//! This single test replaces these individual agent tests:
//! - `e2e_codex_simple_text` → `matrix_simple_text[Codex]`
//! - `e2e_claude_code_simple_text` → `matrix_simple_text[ClaudeCode]`
//!
//! Note: Goose is currently excluded due to mock proxy integration issues.
//! The Goose agent hangs on prompt responses. See issue tracking for status.
//!
//! # Test Matrix Approach
//!
//! The matrix test runs the same scenario file (`simple_text.yaml`) against multiple
//! agent types, automatically handling:
//! - Agent availability checks (skip if not installed)
//! - Agent-specific configuration (auth requirements, API styles, etc.)
//! - Result aggregation (passed, failed, skipped)
//!
//! # Design Rationale
//!
//! Running tests in a matrix pattern has several advantages:
//! 1. **Single Source of Truth**: Each scenario file defines behavior once
//! 2. **Automatic Coverage**: New agents get tested automatically
//! 3. **Graceful Degradation**: Tests skip unavailable agents instead of failing
//! 4. **Behavior Awareness**: Matrix infrastructure handles agent-specific quirks
//!
//! # Test Lifecycle
//!
//! For each available agent:
//! 1. Check agent binary availability (skip if not found)
//! 2. Spawn LLM API Proxy with scenario configured for agent type
//! 3. Spawn agent pointing to proxy
//! 4. Connect ACP client to agent
//! 5. Authenticate if agent requires it (e.g., Codex)
//! 6. Create session and send prompt
//! 7. Validate response matches scenario expectations
//! 8. Cleanup processes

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
///         simple_text.yaml
///   tests/e2e-tests/
///     acp-client-runs-scenario/  <- CARGO_MANIFEST_DIR
///       tests/
///         matrix_simple.rs       <- we are here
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

/// M1: Matrix test for simple_text scenario across all agents
///
/// This test demonstrates the matrix testing approach by running the simple_text
/// scenario against supported agent types (OpenCode, Codex, ClaudeCode).
/// Note: Goose is currently excluded due to mock proxy integration issues.
///
/// # Equivalence Verification
///
/// This test verifies that the matrix infrastructure produces equivalent results
/// to the existing individual agent tests:
/// - Uses same scenario file (simple_text.yaml)
/// - Validates same behavior (prompt/response cycle)
/// - Handles agent-specific requirements (auth, API styles)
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
async fn matrix_simple_text() -> Result<()> {
    init_logging();
    info!("Test: matrix_simple_text");
    // Get scenario file
    let scenario_file = scenarios_dir().join("e2e").join("simple_text.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix - test across supported agent types
    // The matrix runner will automatically skip agents that aren't available
    //
    // Includes both production agents (OpenCode, Codex, ClaudeCode, Goose) and
    // MockAgent (spec-compliant reference implementation for testing the harness).
    //
    // Note: MockAgent doesn't need the proxy - it replays scenarios directly.
    // The test template handles this automatically via agent_type.requires_proxy().
    let all_agents = vec![
        AgentType::OpenCode,
        AgentType::Codex,
        AgentType::ClaudeCode,
        AgentType::Goose,
        AgentType::MockAgent,
    ];

    // Filter to only testable agents
    let agents: Vec<AgentType> = all_agents
        .into_iter()
        .filter(|agent| {
            if agent.is_testable() {
                true
            } else {
                info!(
                    "Skipping agent {:?}: {}",
                    agent,
                    agent.untestable_reason().unwrap_or("unknown reason")
                );
                false
            }
        })
        .collect();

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

    /// Verifies simple_text.yaml scenario file exists on disk.
    #[test]
    fn test_simple_text_scenario_exists() {
        // Verify the simple_text.yaml scenario file exists
        let scenario_file = scenarios_dir().join("e2e").join("simple_text.yaml");
        assert!(
            scenario_file.exists(),
            "simple_text.yaml scenario should exist: {}",
            scenario_file.display()
        );
        assert!(scenario_file.is_file(), "simple_text.yaml should be a file");
    }

    /// Verifies agent matrix includes all 5 agent types with correct properties.
    #[test]
    fn test_agent_matrix_complete() {
        // Document the agent matrix - includes all 4 production agent types + MockAgent
        let all_agents = [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::MockAgent,
        ];

        // Verify all agent types are defined
        assert!(all_agents.contains(&AgentType::OpenCode));
        assert!(all_agents.contains(&AgentType::Codex));
        assert!(all_agents.contains(&AgentType::ClaudeCode));
        assert!(all_agents.contains(&AgentType::Goose));
        assert!(all_agents.contains(&AgentType::MockAgent));
        assert_eq!(all_agents.len(), 5, "Should define 5 agent types");

        // In CI, OpenCode is excluded (opencode-local exits immediately)
        let testable_agents: Vec<_> = all_agents.iter().filter(|a| a.is_testable()).collect();
        if std::env::var("CI").is_ok() {
            assert_eq!(
                testable_agents.len(),
                4,
                "4 agents testable in CI (OpenCode excluded)"
            );
        } else {
            assert_eq!(
                testable_agents.len(),
                5,
                "All 5 agents should be testable locally"
            );
        }

        // Verify Goose is testable (uses goose-local wrapper with vendor v1.19.0)
        assert!(
            AgentType::Goose.is_testable(),
            "Goose should be testable (using goose-local wrapper with vendor v1.19.0)"
        );

        // Verify MockAgent doesn't require proxy (it IS the mock)
        assert!(
            !AgentType::MockAgent.requires_proxy(),
            "MockAgent should not require proxy"
        );
    }

    /// Documents coverage mapping: old individual tests to new matrix tests.
    #[test]
    fn test_matrix_coverage_documented() {
        // This test documents the equivalence mapping:
        // Old individual tests → New matrix test
        let coverage_map = [
            ("e2e_codex_simple_text", "matrix_simple_text[Codex]"),
            (
                "e2e_claude_code_simple_text",
                "matrix_simple_text[ClaudeCode]",
            ),
            ("e2e_goose_simple_text", "matrix_simple_text[Goose]"),
            (
                "e2e_mock_agent_simple_text",
                "matrix_simple_text[MockAgent]",
            ),
        ];

        // Verify we documented all the old tests this replaces
        assert_eq!(coverage_map.len(), 4, "Should replace 4 individual tests");

        // Note: OpenCode doesn't have an equivalent old test because it was
        // the reference implementation, but the matrix test includes it for completeness
        //
        // MockAgent is the spec-compliant reference implementation used to test
        // the test harness itself. It replays scenarios directly without needing
        // the LLM API Proxy.
    }
}
