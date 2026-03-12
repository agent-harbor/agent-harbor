// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4: Agent-Specific Matrix Tests (Thinking Blocks)
//!
//! This module implements matrix tests for Anthropic thinking blocks, using
//! capability-based filtering to run only on compatible agents.
//!
//! # Matrix Coverage
//!
//! This test runs thinking scenarios on agents that support thinking blocks:
//! - `matrix_thinking[ClaudeCode]` - Claude Code supports thinking blocks
//!
//! Automatically skipped on agents without thinking support:
//! - OpenCode - doesn't support thinking blocks
//! - Codex - doesn't support thinking blocks
//! - Goose - doesn't support thinking blocks
//!
//! # Agent Capabilities
//!
//! The test uses `AgentCapabilities::supports_thinking` to determine which agents
//! can handle thinking block scenarios:
//! - **ClaudeCode**: supports_thinking = true (uses Anthropic native API)
//! - **OpenCode**: supports_thinking = false (uses OpenAI API)
//! - **Codex**: supports_thinking = false (uses OpenAI API)
//! - **Goose**: supports_thinking = false (uses OpenAI API)
//! - **MockAgent**: supports_thinking = true (spec-compliant reference)
//!
//! # Thinking Blocks
//!
//! Thinking blocks are Anthropic-specific reasoning blocks that stream via
//! `SessionUpdate::AgentThoughtChunk` events, showing the agent's internal
//! reasoning process before generating a final response.
//!
//! # Design Pattern
//!
//! This test demonstrates capability-based matrix testing:
//! 1. Define all agent types in the matrix
//! 2. Filter to only agents with required capability
//! 3. Automatically skip incompatible agents with clear reason
//! 4. Run scenario only on compatible agents

use acp_client_runs_scenario::{
    agent_types::AgentType,
    matrix_runner::{MatrixTestResults, SkipReason, run_matrix_test},
    test_template::run_agent_scenario_test,
};
use anyhow::Result;
use std::path::{Path, PathBuf};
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
///         thinking.yaml
///   tests/e2e-tests/
///     acp-client-runs-scenario/  <- CARGO_MANIFEST_DIR
///       tests/
///         matrix_thinking.rs      <- we are here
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

/// Run matrix test with capability-based filtering
///
/// This helper function wraps `run_matrix_test` to add capability filtering.
/// It checks each agent's capabilities before running the test, automatically
/// skipping agents that don't support the required feature.
///
/// # Arguments
///
/// * `agents` - All agent types to consider for testing
/// * `scenario_path` - Path to the scenario file
/// * `capability_check` - Function that checks if agent supports required feature
/// * `incompatibility_reason` - Message explaining why agent was skipped
/// * `test_fn` - The actual test function to run for compatible agents
///
/// # Returns
///
/// `MatrixTestResults` with passed, failed, and skipped agents
async fn run_capability_filtered_test<F, Fut, C>(
    agents: &[AgentType],
    scenario_path: &Path,
    capability_check: C,
    incompatibility_reason: &str,
    test_fn: F,
) -> MatrixTestResults
where
    F: Fn(AgentType, PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
    C: Fn(AgentType) -> bool,
{
    // Filter agents to only those with the required capability
    // Build a manual results struct to include skipped agents
    let mut results = MatrixTestResults::new();

    // Process each agent
    for agent_type in agents {
        // Check if agent supports the required capability
        if !capability_check(*agent_type) {
            info!(
                "Matrix test: Skipping {:?} - {}",
                agent_type, incompatibility_reason
            );
            results.record_skip(
                *agent_type,
                SkipReason::ScenarioIncompatible(incompatibility_reason.to_string()),
            );
            continue;
        }

        // Agent supports the capability, include it in the filtered list
        info!("Matrix test: {:?} supports required capability", agent_type);
    }

    // Get the filtered agents (those with capability)
    let filtered_agents: Vec<AgentType> =
        agents.iter().filter(|agent| capability_check(**agent)).copied().collect();

    // Run the matrix test on filtered agents
    let test_results = run_matrix_test(&filtered_agents, scenario_path, test_fn).await;

    // Merge the results (capability-skipped + test results)
    for agent in test_results.passed {
        results.record_pass(agent);
    }
    for (agent, error) in test_results.failed {
        results.record_failure(agent, error);
    }
    for (agent, reason) in test_results.skipped {
        results.record_skip(agent, reason);
    }

    results
}

/// M4: Matrix test for thinking scenario across thinking-capable agents
///
/// This test demonstrates capability-based matrix testing by running the thinking
/// scenario only on agents that support Anthropic thinking blocks.
///
/// # Capability Filtering
///
/// The test uses `AgentCapabilities::supports_thinking` to filter agents:
/// - **ClaudeCode**: Runs the test (supports_thinking = true)
/// - **OpenCode**: Skipped (supports_thinking = false)
/// - **Codex**: Skipped (supports_thinking = false)
/// - **Goose**: Skipped (supports_thinking = false)
///
/// # Thinking Blocks Verification
///
/// This test verifies that agents can:
/// - Stream thinking blocks via `SessionUpdate::AgentThoughtChunk`
/// - Show internal reasoning before generating responses
/// - Emit thinking blocks in correct order (before assistant response)
/// - Complete the interaction with proper stop reason
///
/// # Expected Behavior
///
/// - **If no agents support thinking**: Test passes but reports all skipped
/// - **If ClaudeCode available**: Test runs on ClaudeCode and passes
/// - **If agent fails**: Test fails and reports which agent(s) failed
///
/// # Test Assertions
///
/// The test asserts:
/// 1. All agents were processed (passed + failed + skipped == total agents)
/// 2. At least one agent passed OR all were skipped (graceful degradation)
/// 3. Non-thinking agents are skipped with ScenarioIncompatible reason
/// 4. Individual agent failures are reported clearly
/// Tests thinking blocks on agents that support them (ClaudeCode, MockAgent).
#[tokio::test(flavor = "multi_thread")]
async fn matrix_thinking() -> Result<()> {
    init_logging();
    info!("Test: matrix_thinking");

    // Get scenario file for thinking blocks
    let scenario_file = scenarios_dir().join("e2e").join("thinking.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix - test across all supported agent types
    // The capability filter will automatically skip agents that don't support thinking
    // Also filter out agents with known critical bugs using is_testable()
    //
    // MockAgent supports thinking and is included to verify the harness handles
    // thinking blocks correctly from a spec-compliant agent.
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

    // Document which agents support thinking
    for agent_type in &agents {
        let caps = agent_type.capabilities();
        info!(
            "Agent {:?}: supports_thinking = {}",
            agent_type, caps.supports_thinking
        );
    }

    // Run the capability-filtered matrix test
    // Only agents with supports_thinking = true will run the test
    let results = run_capability_filtered_test(
        &agents,
        &scenario_file,
        |agent_type| agent_type.capabilities().supports_thinking,
        "Requires thinking blocks but agent doesn't support them",
        |agent_type, scenario_path| async move {
            info!(
                "Testing agent {:?} with scenario {}",
                agent_type,
                scenario_path.display()
            );

            // Run the scenario test for this thinking-capable agent
            // The template handles all the boilerplate:
            // - Agent availability check
            // - Proxy and agent spawning
            // - ACP connection setup
            // - Agent-specific authentication
            // - Session creation and prompt sending
            // - Thinking block streaming via AgentThoughtChunk
            // - Cleanup
            run_agent_scenario_test(agent_type, &scenario_path).await
        },
    )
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

    // Verify that non-thinking agents were skipped with correct reason
    for (agent, reason) in &results.skipped {
        let caps = agent.capabilities();
        if !caps.supports_thinking {
            match reason {
                SkipReason::ScenarioIncompatible(msg) => {
                    assert!(
                        msg.contains("thinking"),
                        "Skip reason should mention thinking blocks for {:?}",
                        agent
                    );
                }
                SkipReason::AgentNotAvailable => {
                    // This is fine - agent wasn't installed
                }
            }
        }
    }

    // Test passes if either:
    // 1. At least one agent passed (some thinking-capable agents available)
    // 2. All agents were skipped (no thinking-capable agents available)
    //
    // The intention is that if no thinking-capable agents are available, the test
    // should pass but log that all were skipped. This is important for CI environments
    // where ClaudeCode might not be installed.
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

    /// Verifies thinking.yaml scenario file exists on disk.
    #[test]
    fn test_thinking_scenario_exists() {
        // Verify the thinking.yaml scenario file exists
        let scenario_file = scenarios_dir().join("e2e").join("thinking.yaml");
        assert!(
            scenario_file.exists(),
            "thinking.yaml scenario should exist: {}",
            scenario_file.display()
        );
        assert!(scenario_file.is_file(), "thinking.yaml should be a file");
    }

    /// Documents which agents support thinking blocks.
    #[test]
    fn test_agent_thinking_capabilities() {
        // Document which agents support thinking blocks
        let thinking_agents = [AgentType::ClaudeCode];

        let non_thinking_agents = [AgentType::OpenCode, AgentType::Codex, AgentType::Goose];

        // Verify thinking-capable agents
        for agent in &thinking_agents {
            assert!(
                agent.capabilities().supports_thinking,
                "{:?} should support thinking",
                agent
            );
        }

        // Verify non-thinking agents
        for agent in &non_thinking_agents {
            assert!(
                !agent.capabilities().supports_thinking,
                "{:?} should not support thinking",
                agent
            );
        }
    }

    /// Verifies thinking-capable agents use Anthropic API.
    #[test]
    fn test_thinking_agent_uses_anthropic_api() {
        // Verify that thinking-capable agents use Anthropic API
        // (thinking blocks are an Anthropic-specific feature)
        let thinking_agents = [AgentType::ClaudeCode];

        for agent in &thinking_agents {
            let caps = agent.capabilities();
            if caps.supports_thinking {
                assert_eq!(
                    caps.preferred_api_style,
                    acp_client_runs_scenario::config_gen::ApiStyle::Anthropic,
                    "{:?} should use Anthropic API for thinking blocks",
                    agent
                );
            }
        }
    }

    /// Verifies agent matrix includes all supported types.
    #[test]
    fn test_agent_matrix_complete() {
        // Document that our agent matrix includes all supported types
        // (even though most will be skipped due to lack of thinking support)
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

        // Verify MockAgent supports thinking
        assert!(
            AgentType::MockAgent.capabilities().supports_thinking,
            "MockAgent should support thinking (spec-compliant reference)"
        );
    }

    /// Verifies exactly 2 agents support thinking (ClaudeCode, MockAgent).
    #[test]
    fn test_capability_filtering_counts() {
        // Verify that we expect exactly 2 agents to support thinking (ClaudeCode, MockAgent)
        let all_agents = [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::MockAgent,
        ];

        let thinking_capable_count =
            all_agents.iter().filter(|agent| agent.capabilities().supports_thinking).count();

        assert_eq!(
            thinking_capable_count, 2,
            "Should have exactly 2 thinking-capable agents (ClaudeCode, MockAgent)"
        );

        // ClaudeCode and MockAgent support thinking and are testable
        let testable_and_thinking: Vec<_> = all_agents
            .iter()
            .filter(|a| a.is_testable() && a.capabilities().supports_thinking)
            .collect();
        assert_eq!(
            testable_and_thinking.len(),
            2,
            "Exactly 2 agents are both testable and thinking-capable"
        );
    }

    /// Documents coverage mapping: which agents run vs skip for thinking.
    #[test]
    fn test_matrix_coverage_documented() {
        // This test documents the coverage mapping:
        // Which agents run vs which are skipped for thinking tests
        let coverage_map = [
            ("ClaudeCode", "Runs (supports thinking)"),
            ("MockAgent", "Runs (supports thinking)"),
            ("OpenCode", "Skipped (no thinking support)"),
            ("Codex", "Skipped (no thinking support)"),
            ("Goose", "Skipped (no thinking support)"),
        ];

        assert_eq!(coverage_map.len(), 5, "Should document all 5 agent types");

        // Verify exactly two agents run (ClaudeCode and MockAgent)
        let running_count =
            coverage_map.iter().filter(|(_, status)| status.contains("Runs")).count();
        assert_eq!(
            running_count, 2,
            "Exactly two agents should run (ClaudeCode, MockAgent)"
        );
    }
}
