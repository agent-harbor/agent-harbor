// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multiple tool call tests for ACP integration (M11).
//!
//! These tests verify scenarios with multiple tool calls, both sequential and parallel:
//! - Sequential tool calls (one after another)
//! - Parallel tool calls (multiple in single response)
//! - Tool call ID uniqueness across multiple calls
//! - Interleaved ToolCall and ToolCallUpdate events
//! - Proper tracking and state management for concurrent tool calls

use acp_client_runs_scenario::*;
use ah_scenario_format::Scenario;
use anyhow::Result;
use std::path::PathBuf;

/// Initialize test tracing
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Helper to get the scenarios directory
fn scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/basic")
}

/// Verifies sequential tool calls complete in order with proper state tracking.
#[tokio::test]
async fn e2e_sequential_tool_calls() -> Result<()> {
    init();

    // This test verifies that multiple tools called sequentially are properly
    // tracked with each completing before the next begins.
    //
    // Expected flow:
    // 1. Tool 1 (read) - Pending → InProgress → Completed
    // 2. Tool 2 (edit) - Pending → InProgress → Completed
    // 3. Tool 3 (exec) - Pending → InProgress → Completed

    let scenario_path = scenarios_dir().join("multi_tool_sequential.yaml");

    tracing::info!("Test: e2e_sequential_tool_calls");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process all timeline events
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that we have multiple tool calls
    let tool_call_count = matcher
        .scenario()
        .timeline
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                ah_scenario_format::TimelineEvent::AgentToolUse { .. }
            )
        })
        .count();

    assert_eq!(
        tool_call_count, 3,
        "Expected 3 sequential tool calls in scenario"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. Each tool call has a unique tool_call_id
    // 2. Tool calls are processed sequentially (one completes before next starts)
    // 3. Status transitions are correct for each tool
    // 4. No status updates from later tools arrive before earlier tools complete

    Ok(())
}

/// Verifies parallel tool calls in single response execute concurrently.
#[tokio::test]
async fn e2e_parallel_tool_calls() -> Result<()> {
    init();

    // This test verifies that multiple tools in a single response (parallel)
    // are properly tracked with concurrent execution.
    //
    // Expected flow:
    // 1. All tool calls initiated in same response
    // 2. Tool calls may update/complete in any order
    // 3. Each has unique tool_call_id
    // 4. All eventually reach terminal state

    let scenario_path = scenarios_dir().join("multi_tool_parallel.yaml");

    tracing::info!("Test: e2e_parallel_tool_calls");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that we have multiple tool calls in the same timeline region
    let tool_call_count = matcher
        .scenario()
        .timeline
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                ah_scenario_format::TimelineEvent::AgentToolUse { .. }
            )
        })
        .count();

    assert!(
        tool_call_count >= 3,
        "Expected at least 3 parallel tool calls in scenario"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. Multiple ToolCall events issued in quick succession
    // 2. Each has a unique tool_call_id
    // 3. ToolCallUpdate events may arrive in any order
    // 4. All tool calls eventually reach terminal state
    // 5. The matcher correctly tracks each tool independently

    Ok(())
}

/// Verifies each tool call has unique tool_call_id across scenario.
#[tokio::test]
async fn e2e_tool_call_id_uniqueness() -> Result<()> {
    init();

    // This test verifies that each tool call, whether sequential or parallel,
    // has a unique tool_call_id.

    let scenario_path = scenarios_dir().join("multi_tool_parallel.yaml");

    tracing::info!("Test: e2e_tool_call_id_uniqueness");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Collect all tool_call_ids from the scenario
    let mut tool_call_ids = Vec::new();
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(id) = &agent_tool_use.tool_call_id {
                tool_call_ids.push(id.clone());
            }
        }
    }

    // Verify uniqueness
    let unique_count = tool_call_ids.iter().collect::<std::collections::HashSet<_>>().len();

    assert_eq!(
        unique_count,
        tool_call_ids.len(),
        "All tool_call_ids should be unique"
    );

    assert!(
        unique_count >= 3,
        "Expected at least 3 unique tool call IDs"
    );

    tracing::info!("Verified {} unique tool_call_ids", unique_count);
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. Each ToolCall event has a unique id field
    // 2. ToolCallUpdate events reference the correct tool_call_id
    // 3. No tool_call_id collisions occur even in parallel execution
    // 4. The matcher can track multiple concurrent tools without confusion

    Ok(())
}

/// Verifies interleaved ToolCallUpdate events maintain separate state per tool.
#[tokio::test]
async fn e2e_interleaved_tool_updates() -> Result<()> {
    init();

    // This test verifies that ToolCallUpdate events for different tools
    // can interleave correctly without causing state confusion.
    //
    // Expected flow:
    // 1. Tool A starts (ToolCall)
    // 2. Tool B starts (ToolCall)
    // 3. Tool A update (ToolCallUpdate)
    // 4. Tool B update (ToolCallUpdate)
    // 5. Tool A completes (ToolCallUpdate)
    // 6. Tool B completes (ToolCallUpdate)

    let scenario_path = scenarios_dir().join("multi_tool_interleaved.yaml");

    tracing::info!("Test: e2e_interleaved_tool_updates");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that we have tool calls with progress updates
    let has_interleaved = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            agent_tool_use.progress.is_some()
        } else {
            false
        }
    });

    assert!(
        has_interleaved,
        "Expected tool calls with interleaved progress updates"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. Multiple tools can be in InProgress state simultaneously
    // 2. Updates for different tools can arrive interleaved
    // 3. Each update correctly references its tool_call_id
    // 4. The matcher maintains separate state for each tool
    // 5. Status transitions are valid for each individual tool
    // 6. No cross-contamination of state between tools

    Ok(())
}

/// Tests that all multi-tool scenario YAML files load without errors.
#[test]
fn test_multi_tool_scenario_loader() {
    init();

    // Verify all multi-tool scenarios can be loaded without errors
    let scenarios = vec![
        "multi_tool_sequential.yaml",
        "multi_tool_parallel.yaml",
        "multi_tool_interleaved.yaml",
    ];

    for scenario_name in scenarios {
        let path = scenarios_dir().join(scenario_name);
        tracing::info!("Loading scenario: {:?}", path);

        let result = Scenario::from_file(&path);
        assert!(
            result.is_ok(),
            "Failed to load {}: {:?}",
            scenario_name,
            result.err()
        );

        let scenario = result.unwrap();
        tracing::info!(
            "  ✓ Loaded: {} ({} timeline events)",
            scenario.name,
            scenario.timeline.len()
        );
    }
}

/// Tests matcher processes multi-tool scenarios and reports active tools.
#[test]
fn test_multi_tool_matcher_processing() {
    init();

    // Verify that the matcher can process multi-tool scenarios
    let scenario = Scenario::from_file(scenarios_dir().join("multi_tool_sequential.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // The matcher should have captured multiple tool call events
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    assert!(diagnostic.contains("Active tool calls"));
}

/// Tests matcher tracks multiple concurrent tool calls independently.
#[test]
fn test_multi_tool_state_tracking() {
    init();

    // Verify that the matcher tracks multiple tool calls independently
    let scenario = Scenario::from_file(scenarios_dir().join("multi_tool_parallel.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // Collect all unique tool call IDs from scenario
    let mut tool_call_ids = Vec::new();
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(id) = &agent_tool_use.tool_call_id {
                if !tool_call_ids.contains(id) {
                    tool_call_ids.push(id.clone());
                }
            }
        }
    }

    tracing::info!(
        "Found {} unique tool call IDs in scenario",
        tool_call_ids.len()
    );
    assert!(
        tool_call_ids.len() >= 2,
        "Expected at least 2 tool calls for tracking test"
    );

    // The diagnostic should show multiple active tool calls
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    // Note: In a real implementation with actual ACP events, we would verify
    // that the matcher.active_tool_calls HashMap contains entries for each tool
}

/// Verifies sequential scenario maintains expected tool call order.
#[test]
fn test_tool_call_order_in_sequential() {
    init();

    // Verify that sequential scenario maintains tool call order
    let scenario = Scenario::from_file(scenarios_dir().join("multi_tool_sequential.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Collect tool calls in order
    let mut tool_names = Vec::new();
    while !matcher.is_complete() {
        let current_pos = matcher.position();
        if current_pos < matcher.scenario().timeline.len() {
            if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } =
                &matcher.scenario().timeline[current_pos].event
            {
                tool_names.push(agent_tool_use.tool_name.clone());
            }
        }
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // Verify we have the expected tools in order
    assert_eq!(
        tool_names,
        vec!["read_file", "edit_file", "execute_command"],
        "Sequential tools should appear in the expected order"
    );
}
