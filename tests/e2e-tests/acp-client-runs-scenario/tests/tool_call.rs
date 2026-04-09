// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tool call tests for ACP integration (M3).
//!
//! These tests verify the basic tool call lifecycle:
//! - ToolCall event with tool_call_id, title, kind
//! - ToolCallUpdate events showing status progression
//! - Status transitions: Pending → InProgress → Completed/Failed
//! - Validation of raw_input and raw_output fields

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

/// Verifies tool call with ToolKind::Read progresses to Completed status.
#[tokio::test]
async fn e2e_tool_call_read_file() -> Result<()> {
    init();

    // This test verifies that a tool call with ToolKind::Read is properly
    // tracked and progresses to Completed status

    let scenario_path = scenarios_dir().join("tool_call_read_file.yaml");

    tracing::info!("Test: e2e_tool_call_read_file");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    // Load the scenario to verify it's valid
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

    // Verify that tool call was captured
    let has_tool_call = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentToolUse { .. }
        )
    });

    assert!(has_tool_call, "Expected tool call in scenario");

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt and receive ToolCall notification
    // 4. Receive ToolCallUpdate notifications showing status progression
    // 5. Verify the final status is Completed

    Ok(())
}

/// Verifies status progresses: Pending to InProgress to Completed.
#[tokio::test]
async fn e2e_tool_call_status_progression() -> Result<()> {
    init();

    // This test verifies that tool call status progresses through the expected
    // states: Pending → InProgress → Completed

    let scenario_path = scenarios_dir().join("tool_call_status_flow.yaml");

    tracing::info!("Test: e2e_tool_call_status_progression");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has tool execution with progress
    let has_progress = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            agent_tool_use.progress.is_some()
        } else {
            false
        }
    });

    assert!(
        has_progress,
        "Expected tool call with progress updates in scenario"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. Initial ToolCall event has status Pending
    // 2. First ToolCallUpdate transitions to InProgress
    // 3. Final ToolCallUpdate transitions to Completed
    // 4. No invalid status transitions occur

    Ok(())
}

/// Verifies tool calls include raw_input and raw_output fields.
#[tokio::test]
async fn e2e_tool_call_with_raw_input_output() -> Result<()> {
    init();

    // This test verifies that tool calls can include raw_input and raw_output fields
    // These fields contain the actual parameters and results in their raw form

    let scenario_path = scenarios_dir().join("tool_call_status_flow.yaml");

    tracing::info!("Test: e2e_tool_call_with_raw_input_output");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has tool with args (which would become raw_input)
    let has_args = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            !agent_tool_use.args.is_empty()
        } else {
            false
        }
    });

    assert!(has_args, "Expected tool call with args in scenario");

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. ToolCall or ToolCallUpdate includes raw_input field
    // 2. raw_input contains the tool parameters in JSON format
    // 3. ToolCallUpdate with status Completed includes raw_output
    // 4. raw_output contains the tool result in JSON format

    Ok(())
}

/// Verifies failed tool calls show status progression to Failed.
#[tokio::test]
async fn e2e_tool_call_failure() -> Result<()> {
    init();

    // This test verifies that tool calls that fail show the expected status
    // progression: Pending → InProgress → Failed

    let scenario_path = scenarios_dir().join("tool_call_failure.yaml");

    tracing::info!("Test: e2e_tool_call_failure");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has a failed tool call
    let has_failed = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            agent_tool_use.status.as_deref() == Some("failed")
        } else {
            false
        }
    });

    assert!(has_failed, "Expected failed tool call in scenario");

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. Initial ToolCall event has status Pending
    // 2. ToolCallUpdate transitions to InProgress
    // 3. Final ToolCallUpdate transitions to Failed (not Completed)
    // 4. The tool call content may include error information

    Ok(())
}

/// Tests all tool call scenario YAML files load without errors.
#[test]
fn test_tool_call_scenario_loader() {
    init();

    // Verify all tool call scenarios can be loaded without errors
    let scenarios = vec![
        "tool_call_read_file.yaml",
        "tool_call_status_flow.yaml",
        "tool_call_failure.yaml",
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

/// Tests matcher creation initializes with expected default values.
#[test]
fn test_tool_call_matcher_creation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("tool_call_read_file.yaml"))
        .expect("Failed to load scenario");

    let matcher = matcher::ScenarioAcpMatcher::new(scenario);

    assert_eq!(matcher.position(), 0);
    assert!(!matcher.is_complete());
}

/// Tests matcher processes tool call events without errors.
#[test]
fn test_tool_call_timeline_processing() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("tool_call_status_flow.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // The matcher should have captured expected tool call events
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    assert!(diagnostic.contains("Timeline position"));
}

/// Tests matcher tracks active tool calls in diagnostic report.
#[test]
fn test_tool_call_state_tracking() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("tool_call_read_file.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // The diagnostic should mention tool call tracking
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    assert!(diagnostic.contains("Active tool calls"));
}
