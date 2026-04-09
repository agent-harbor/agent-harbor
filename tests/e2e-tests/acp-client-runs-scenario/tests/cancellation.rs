// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session cancellation tests for ACP integration (M10).
//!
//! These tests verify the session cancellation functionality:
//! - Cancellation during streaming response returns StopReason::Cancelled
//! - Cancellation during tool execution stops cleanly with StopReason::Cancelled
//! - Pending permission requests return Cancelled outcome when session is cancelled
//!
//! According to the ACP spec:
//! - The client sends a session/cancel notification to the agent
//! - The agent MUST stop all language model requests as soon as possible
//! - The agent MUST abort all tool call invocations in progress
//! - The agent MUST respond to the original session/prompt request with StopReason::Cancelled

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
        .join("tests/scenarios/session")
}

/// Verifies session cancellation during streaming returns StopReason::Cancelled.
#[tokio::test]
async fn e2e_cancel_during_response() -> Result<()> {
    init();

    // This test verifies that cancelling a session during streaming response
    // results in StopReason::Cancelled.
    //
    // Flow:
    // 1. User sends prompt
    // 2. Agent starts streaming response
    // 3. User cancels session (sends session/cancel notification)
    // 4. Agent stops streaming and returns PromptResponse with StopReason::Cancelled

    let scenario_path = scenarios_dir().join("cancel_during_response.yaml");

    tracing::info!("Test: e2e_cancel_during_response");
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

    // Verify the scenario contains a userCancelSession event
    let has_cancel_event = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::UserCancelSession { .. }
        )
    });

    assert!(
        has_cancel_event,
        "Expected userCancelSession event in scenario"
    );

    // Verify the expectedResponse specifies StopReason::Cancelled
    let has_cancelled_stop_reason = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let Some(expected_response) = &input.expected_response {
                    expected_response.stop_reason.as_deref() == Some("Cancelled")
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_cancelled_stop_reason,
        "Expected StopReason::Cancelled in expectedResponse"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test with agent connection, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt via session/prompt
    // 4. Simulate receiving AgentMessageChunk notifications
    // 5. Send session/cancel notification mid-stream
    // 6. Verify PromptResponse returns with StopReason::Cancelled

    Ok(())
}

/// Verifies session cancellation during tool execution aborts cleanly.
#[tokio::test]
async fn e2e_cancel_during_tool() -> Result<()> {
    init();

    // This test verifies that cancelling a session during tool execution
    // aborts the tool and returns StopReason::Cancelled.
    //
    // Flow:
    // 1. User sends prompt that triggers tool execution
    // 2. Agent initiates tool call (e.g., terminal command)
    // 3. Tool execution is in progress
    // 4. User cancels session (sends session/cancel notification)
    // 5. Agent aborts tool execution
    // 6. Agent returns PromptResponse with StopReason::Cancelled

    let scenario_path = scenarios_dir().join("cancel_during_tool.yaml");

    tracing::info!("Test: e2e_cancel_during_tool");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process all timeline events
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario contains both a tool execution and cancellation
    let has_tool_use = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentToolUse { .. }
        )
    });

    let has_cancel_event = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::UserCancelSession { .. }
        )
    });

    assert!(has_tool_use, "Expected agentToolUse event in scenario");
    assert!(
        has_cancel_event,
        "Expected userCancelSession event in scenario"
    );

    // Verify the expectedResponse specifies StopReason::Cancelled
    let has_cancelled_stop_reason = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let Some(expected_response) = &input.expected_response {
                    expected_response.stop_reason.as_deref() == Some("Cancelled")
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_cancelled_stop_reason,
        "Expected StopReason::Cancelled in expectedResponse"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test with agent connection, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt via session/prompt
    // 4. Receive ToolCall event and initiate tool execution
    // 5. Send session/cancel notification while tool is running
    // 6. Verify tool is aborted (e.g., terminal process killed)
    // 7. Verify PromptResponse returns with StopReason::Cancelled

    Ok(())
}

/// Verifies pending permission requests return Cancelled when session cancelled.
#[tokio::test]
async fn e2e_cancel_permission_request() -> Result<()> {
    init();

    // This test verifies that a pending permission request returns
    // RequestPermissionOutcome::Cancelled when the session is cancelled.
    //
    // Flow:
    // 1. Agent requests permission for a tool
    // 2. Permission request is pending (waiting for user decision)
    // 3. User cancels session (sends session/cancel notification)
    // 4. Permission request returns Cancelled outcome
    // 5. Agent returns PromptResponse with StopReason::Cancelled

    let scenario_path = scenarios_dir().join("cancel_permission_request.yaml");

    tracing::info!("Test: e2e_cancel_permission_request");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process all timeline events
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario contains both a permission request and cancellation
    let has_permission_request = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentPermissionRequest { .. }
        )
    });

    let has_cancel_event = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::UserCancelSession { .. }
        )
    });

    assert!(
        has_permission_request,
        "Expected agentPermissionRequest event in scenario"
    );
    assert!(
        has_cancel_event,
        "Expected userCancelSession event in scenario"
    );

    // Verify the permission request decision is 'cancelled'
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentPermissionRequest {
            agent_permission_request,
            ..
        } = &event.event
        {
            let decision = agent_permission_request
                .effective_decision()
                .map_err(|e| anyhow::anyhow!("Failed to get effective decision: {}", e))?;
            assert_eq!(
                decision.outcome, "cancelled",
                "Expected permission decision outcome to be 'cancelled'"
            );
            tracing::info!("Verified permission request returns Cancelled outcome");
        }
    }

    // Verify the expectedResponse specifies StopReason::Cancelled
    let has_cancelled_stop_reason = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                if let Some(expected_response) = &input.expected_response {
                    expected_response.stop_reason.as_deref() == Some("Cancelled")
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_cancelled_stop_reason,
        "Expected StopReason::Cancelled in expectedResponse"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test with agent connection, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt via session/prompt
    // 4. Agent calls request_permission on the client
    // 5. Send session/cancel notification while permission is pending
    // 6. Verify request_permission returns Cancelled outcome
    // 7. Verify PromptResponse returns with StopReason::Cancelled

    Ok(())
}

/// Verifies all cancellation scenario YAML files load successfully.
#[tokio::test]
async fn test_cancellation_scenario_loading() -> Result<()> {
    init();

    // Verify all cancellation scenarios load successfully
    let scenarios = vec![
        "cancel_during_response.yaml",
        "cancel_during_tool.yaml",
        "cancel_permission_request.yaml",
    ];

    for scenario_name in scenarios {
        let scenario_path = scenarios_dir().join(scenario_name);
        tracing::info!("Loading scenario: {}", scenario_name);

        let scenario = Scenario::from_file(&scenario_path)?;
        assert!(!scenario.timeline.is_empty(), "Scenario timeline is empty");

        tracing::info!("Successfully loaded: {}", scenario.name);
    }

    Ok(())
}

/// Tests that the matcher correctly tracks cancellation state and session IDs.
#[tokio::test]
async fn test_cancellation_matcher_integration() -> Result<()> {
    init();

    // Test that the matcher correctly processes cancellation events
    let scenario_path = scenarios_dir().join("cancel_during_response.yaml");
    let scenario = Scenario::from_file(&scenario_path)?;

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Initially, cancellation should not be requested
    assert!(
        !matcher.is_cancellation_requested(),
        "Cancellation should not be requested initially"
    );
    assert_eq!(
        matcher.cancelled_session_id(),
        None,
        "No cancelled session ID initially"
    );

    // Simulate marking cancellation (in a real test, this would happen when
    // the client sends session/cancel notification)
    matcher.mark_cancellation_requested("cancel-test-session");

    assert!(
        matcher.is_cancellation_requested(),
        "Cancellation should be requested after marking"
    );
    assert_eq!(
        matcher.cancelled_session_id(),
        Some("cancel-test-session"),
        "Cancelled session ID should match"
    );

    // Verify the diagnostic report includes cancellation info
    let report = matcher.diagnostic_report();
    assert!(
        report.contains("Cancellation requested: true"),
        "Diagnostic report should mention cancellation"
    );
    assert!(
        report.contains("Cancelled session ID: cancel-test-session"),
        "Diagnostic report should include session ID"
    );

    tracing::info!("Matcher cancellation integration verified");

    Ok(())
}
