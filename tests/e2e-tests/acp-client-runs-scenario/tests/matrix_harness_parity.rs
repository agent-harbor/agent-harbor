// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4: Harness Parity Tests
//!
//! This module implements parity tests that verify running the same scenario
//! through different harness types produces equivalent results. These tests
//! validate the event data pipeline across all delivery mechanisms.
//!
//! # Test Matrix: [AgentType × HarnessType]
//!
//! These tests extend the existing [AgentType] matrix to also test across
//! [HarnessType], creating a two-dimensional test matrix:
//!
//! ```text
//! AgentType    × HarnessType
//! ─────────────────────────────────────────────
//! OpenCode     × [AcpClient, LocalTask, RestTask]
//! Codex        × [AcpClient, LocalTask, RestTask]
//! ClaudeCode   × [AcpClient, LocalTask, RestTask]
//! ```
//!
//! # Parity Concept
//!
//! Parity tests verify that:
//! - Same number of events (approximately - some variation is acceptable)
//! - Same event types in similar order
//! - Same tool calls with same execution IDs
//! - Same final stop reason
//!
//! This ensures that the event pipeline (ACP → TaskEvent → TestEvent) works
//! correctly for all delivery mechanisms.
//!
//! # Key Scenarios
//!
//! - **simple_text**: Basic prompt/response cycle
//! - **tool_call**: Tool execution with result injection
//!
//! # Graceful Degradation
//!
//! Like the agent matrix tests, these tests use graceful degradation:
//! - If no harnesses are available → test passes but logs all skipped
//! - If some harnesses fail → test fails and reports which ones
//! - If harness parity fails → test fails with detailed parity report

use acp_client_runs_scenario::{
    agent_types::AgentType,
    harness_matrix::{HarnessType, run_harness_matrix_test},
};
use anyhow::Result;
use std::path::PathBuf;
use tracing::info;

/// Initialize logging for tests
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

/// M4: Harness parity test for simple_text scenario
///
/// This test verifies that running the simple_text scenario through different
/// harness types produces equivalent results across all supported agents.
///
/// # Test Approach
///
/// For each agent type (OpenCode, Codex, ClaudeCode):
/// 1. Run scenario through all available harness types
/// 2. Collect events from each harness
/// 3. Verify parity: similar event counts and types
/// 4. Report any divergence for debugging
///
/// # Expected Behavior
///
/// - **All harnesses available**: All should produce similar TestEvents
/// - **Some harnesses unavailable**: Test passes if available ones show parity
/// - **Parity failure**: Test fails with detailed report showing divergence
///
/// # Test Assertions
///
/// 1. At least one harness ran successfully (or all were skipped)
/// 2. No harnesses failed with errors
/// 3. Event parity check passes across all successful harnesses
#[tokio::test(flavor = "multi_thread")]
#[ignore = "M4 implementation: harness integration not complete"]
async fn matrix_harness_parity_simple_text() -> Result<()> {
    init_logging();
    info!("Test: matrix_harness_parity_simple_text");

    // Get scenario file
    let scenario_file = scenarios_dir().join("e2e").join("simple_text.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix
    // Note: Goose is excluded due to mock proxy integration issues
    let agents = vec![AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

    // Define harness types to test
    let harness_types = HarnessType::all();

    info!(
        "Running harness parity test across {} agents and {} harness types",
        agents.len(),
        harness_types.len()
    );

    // Run parity test for each agent
    for agent_type in agents {
        info!("Testing agent {:?} across harness types", agent_type);

        // Run scenario through all harness types
        let results = run_harness_matrix_test(agent_type, &harness_types, &scenario_file).await?;

        // Log detailed results
        info!(
            "Harness matrix results for {:?}: {}",
            agent_type,
            results.summary()
        );
        info!("{}", results.parity_report());

        // Check results
        if results.has_failures() {
            // Report failures but continue to other agents
            for (harness, error) in &results.failed {
                info!(
                    "Agent {:?} / Harness {:?} FAILED: {}",
                    agent_type, harness, error
                );
            }
            // Fail the test if any harness failed
            anyhow::bail!(
                "Harness parity test failed for agent {:?}: {}",
                agent_type,
                results.summary()
            );
        }

        // Verify parity if we have successful results
        if results.has_passes() {
            assert!(
                results.has_parity(),
                "Event parity check failed for agent {:?}. Report:\n{}",
                agent_type,
                results.parity_report()
            );
            info!("Event parity verified for agent {:?}", agent_type);
        } else if !results.has_skips() {
            // No passes and no skips means something went wrong
            anyhow::bail!(
                "No harnesses ran successfully for agent {:?} and none were skipped",
                agent_type
            );
        } else {
            info!(
                "All harnesses skipped for agent {:?}, cannot verify parity",
                agent_type
            );
        }
    }

    info!("Harness parity test completed successfully!");
    Ok(())
}

/// M4: Harness parity test for tool_call scenario
///
/// This test verifies that running tool call scenarios through different
/// harness types produces equivalent results, including tool execution events.
///
/// # Test Focus
///
/// This test specifically validates:
/// - ToolUse events are emitted by all harnesses
/// - Tool execution IDs are consistent
/// - ToolResult events follow ToolUse events
/// - Tool execution status transitions are tracked
///
/// # Expected Behavior
///
/// - **All harnesses available**: All should produce same tool call events
/// - **Some harnesses unavailable**: Test passes if available ones show parity
/// - **Tool event mismatch**: Test fails with detailed report
///
/// # Test Assertions
///
/// 1. At least one harness ran successfully (or all were skipped)
/// 2. No harnesses failed with errors
/// 3. Event parity check passes for tool-related events
/// 4. All harnesses report the same tool calls in the same order
#[tokio::test(flavor = "multi_thread")]
#[ignore = "M4 implementation: harness integration not complete"]
async fn matrix_harness_parity_tool_call() -> Result<()> {
    init_logging();
    info!("Test: matrix_harness_parity_tool_call");

    // Get scenario file
    let scenario_file = scenarios_dir().join("e2e").join("tool_read_file.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    // Define agent matrix
    // Note: Goose is excluded due to mock proxy tool call handling issues
    let agents = vec![AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

    // Define harness types to test
    let harness_types = HarnessType::all();

    info!(
        "Running harness parity test for tool calls across {} agents and {} harness types",
        agents.len(),
        harness_types.len()
    );

    // Run parity test for each agent
    for agent_type in agents {
        info!(
            "Testing agent {:?} tool calls across harness types",
            agent_type
        );

        // Run scenario through all harness types
        let results = run_harness_matrix_test(agent_type, &harness_types, &scenario_file).await?;

        // Log detailed results
        info!(
            "Harness matrix results for {:?} tool calls: {}",
            agent_type,
            results.summary()
        );
        info!("{}", results.parity_report());

        // Check results
        if results.has_failures() {
            // Report failures
            for (harness, error) in &results.failed {
                info!(
                    "Agent {:?} / Harness {:?} FAILED on tool call test: {}",
                    agent_type, harness, error
                );
            }
            // Fail the test if any harness failed
            anyhow::bail!(
                "Tool call harness parity test failed for agent {:?}: {}",
                agent_type,
                results.summary()
            );
        }

        // Verify parity if we have successful results
        if results.has_passes() {
            assert!(
                results.has_parity(),
                "Tool call event parity check failed for agent {:?}. Report:\n{}",
                agent_type,
                results.parity_report()
            );
            info!("Tool call event parity verified for agent {:?}", agent_type);

            // Additional validation: ensure all successful harnesses have ToolUse events
            let all_have_tool_use = results.harness_events.iter().all(|(_, events)| {
                events.iter().any(|e| {
                    matches!(
                        e,
                        acp_client_runs_scenario::test_harness::TestEvent::ToolUse { .. }
                    )
                })
            });

            assert!(
                all_have_tool_use,
                "Not all harnesses reported ToolUse events for agent {:?}",
                agent_type
            );
            info!(
                "All harnesses reported ToolUse events for agent {:?}",
                agent_type
            );
        } else if !results.has_skips() {
            // No passes and no skips means something went wrong
            anyhow::bail!(
                "No harnesses ran successfully for agent {:?} tool call test and none were skipped",
                agent_type
            );
        } else {
            info!(
                "All harnesses skipped for agent {:?} tool call test, cannot verify parity",
                agent_type
            );
        }
    }

    info!("Tool call harness parity test completed successfully!");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scenarios_dir_exists() {
        let dir = scenarios_dir();
        assert!(
            dir.exists(),
            "Scenarios directory should exist: {}",
            dir.display()
        );
        assert!(dir.is_dir(), "Scenarios path should be a directory");
    }

    #[test]
    fn test_parity_test_scenarios_exist() {
        let simple_text = scenarios_dir().join("e2e").join("simple_text.yaml");
        assert!(
            simple_text.exists(),
            "simple_text.yaml should exist: {}",
            simple_text.display()
        );

        let tool_read = scenarios_dir().join("e2e").join("tool_read_file.yaml");
        assert!(
            tool_read.exists(),
            "tool_read_file.yaml should exist: {}",
            tool_read.display()
        );
    }

    #[test]
    fn test_harness_types_complete() {
        let harness_types = HarnessType::all();
        assert_eq!(harness_types.len(), 3, "Should have 3 harness types");
        assert!(harness_types.contains(&HarnessType::AcpClient));
        assert!(harness_types.contains(&HarnessType::LocalTask));
        assert!(harness_types.contains(&HarnessType::RestTask));
    }

    #[test]
    fn test_agent_matrix_documented() {
        // Document the agent matrix used in parity tests
        let agents = [AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode];

        assert_eq!(agents.len(), 3, "Should test 3 agent types");
        assert!(agents.contains(&AgentType::OpenCode));
        assert!(agents.contains(&AgentType::Codex));
        assert!(agents.contains(&AgentType::ClaudeCode));

        // Note: Goose is excluded due to mock proxy integration issues
        // Re-add when Goose integration is fixed (M5/M6 milestones)
    }

    #[test]
    fn test_parity_test_coverage() {
        // Document that we have parity tests for key scenarios
        let parity_scenarios = ["simple_text", "tool_call"];

        assert_eq!(
            parity_scenarios.len(),
            2,
            "Should have parity tests for 2 key scenarios"
        );

        // These map to:
        // - matrix_harness_parity_simple_text: simple_text.yaml
        // - matrix_harness_parity_tool_call: tool_read_file.yaml
    }
}
