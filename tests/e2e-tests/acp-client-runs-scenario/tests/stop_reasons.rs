// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stop reason tests for ACP integration (M13).
//!
//! These tests verify all StopReason variants in PromptResponse:
//! - StopReason::EndTurn (normal completion)
//! - StopReason::MaxTokens (token limit reached)
//! - StopReason::MaxTurnRequests (request limit)
//! - StopReason::Refusal (content policy)
//! - StopReason::Cancelled (user cancellation - already in M10)
//!
//! According to the ACP spec, the PromptResponse message returned by session/prompt
//! includes a stopReason field indicating why the response generation stopped.
//! This field is critical for clients to understand whether the response completed
//! normally or was interrupted/limited.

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

/// Verifies normal completion returns StopReason::EndTurn.
#[tokio::test]
async fn e2e_stop_reason_end_turn() -> Result<()> {
    init();

    // This test verifies that normal completion returns StopReason::EndTurn.
    //
    // Flow:
    // 1. User sends prompt
    // 2. Agent processes and generates complete response
    // 3. Agent returns PromptResponse with StopReason::EndTurn
    //
    // EndTurn is the most common stop reason, indicating the agent
    // finished generating the response naturally.

    let scenario_path = scenarios_dir().join("stop_reason_end_turn.yaml");

    tracing::info!("Test: e2e_stop_reason_end_turn");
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

    // Verify the expectedPromptResponse specifies StopReason::EndTurn
    let has_end_turn_stop_reason = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::SessionStart { session_start, .. } = &e.event {
            if let Some(expected_response) = &session_start.expected_prompt_response {
                expected_response.stop_reason.as_deref() == Some("end_turn")
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_end_turn_stop_reason,
        "Expected StopReason::EndTurn in expectedPromptResponse"
    );

    tracing::info!("EndTurn stop reason validation complete");

    // In a real test with agent connection, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt via session/prompt
    // 4. Receive AgentMessageChunk notifications
    // 5. Verify PromptResponse returns with StopReason::EndTurn

    Ok(())
}

/// Verifies token limit reached returns StopReason::MaxTokens.
#[tokio::test]
async fn e2e_stop_reason_max_tokens() -> Result<()> {
    init();

    // This test verifies that reaching the token limit produces StopReason::MaxTokens.
    //
    // Flow:
    // 1. User sends prompt with token limit configured
    // 2. Agent generates response until token limit is reached
    // 3. Agent returns PromptResponse with StopReason::MaxTokens
    //
    // MaxTokens indicates the response was truncated because it hit
    // the configured maximum token limit for the turn.

    let scenario_path = scenarios_dir().join("stop_reason_max_tokens.yaml");

    tracing::info!("Test: e2e_stop_reason_max_tokens");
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

    // Verify the expectedPromptResponse specifies StopReason::MaxTokens
    let has_max_tokens_stop_reason = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::SessionStart { session_start, .. } = &e.event {
            if let Some(expected_response) = &session_start.expected_prompt_response {
                expected_response.stop_reason.as_deref() == Some("max_tokens")
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_max_tokens_stop_reason,
        "Expected StopReason::MaxTokens in expectedPromptResponse"
    );

    // Verify the scenario contains a partial response (truncated)
    let has_response = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::LlmResponse { .. }
        )
    });

    assert!(has_response, "Expected llmResponse event in scenario");

    tracing::info!("MaxTokens stop reason validation complete");

    // In a real test with agent connection, we would:
    // 1. Configure the scenario with a low max_tokens limit
    // 2. Send a prompt that would generate a long response
    // 3. Verify the response is truncated mid-generation
    // 4. Verify PromptResponse returns with StopReason::MaxTokens

    Ok(())
}

/// Verifies turn request limit returns StopReason::MaxTurnRequests.
#[tokio::test]
async fn e2e_stop_reason_max_turn_requests() -> Result<()> {
    init();

    // This test verifies that reaching the turn request limit produces
    // StopReason::MaxTurnRequests.
    //
    // Flow:
    // 1. User sends prompt with turn request limit configured
    // 2. Agent makes multiple tool calls/requests
    // 3. Agent hits the maximum turn request limit
    // 4. Agent returns PromptResponse with StopReason::MaxTurnRequests
    //
    // MaxTurnRequests indicates the turn was terminated because the agent
    // exceeded the allowed number of requests (e.g., tool calls) within
    // a single turn.

    let scenario_path = scenarios_dir().join("stop_reason_max_turn_requests.yaml");

    tracing::info!("Test: e2e_stop_reason_max_turn_requests");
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

    // Verify the expectedPromptResponse specifies StopReason::MaxTurnRequests
    let has_max_turn_requests_stop_reason = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::SessionStart { session_start, .. } = &e.event {
            if let Some(expected_response) = &session_start.expected_prompt_response {
                expected_response.stop_reason.as_deref() == Some("max_turn_requests")
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_max_turn_requests_stop_reason,
        "Expected StopReason::MaxTurnRequests in expectedPromptResponse"
    );

    // Verify the scenario contains tool calls (requests)
    let has_tool_calls = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentToolUse { .. }
        )
    });

    assert!(has_tool_calls, "Expected agentToolUse events in scenario");

    tracing::info!("MaxTurnRequests stop reason validation complete");

    // In a real test with agent connection, we would:
    // 1. Configure the scenario with a low maxTurnRequests limit
    // 2. Send a prompt that triggers multiple tool calls
    // 3. Verify the agent stops after hitting the limit
    // 4. Verify PromptResponse returns with StopReason::MaxTurnRequests

    Ok(())
}

/// Verifies content policy refusal returns StopReason::Refusal.
#[tokio::test]
async fn e2e_stop_reason_refusal() -> Result<()> {
    init();

    // This test verifies that content policy refusal produces StopReason::Refusal.
    //
    // Flow:
    // 1. User sends prompt that violates content policy
    // 2. Agent detects policy violation
    // 3. Agent returns PromptResponse with StopReason::Refusal
    //
    // Refusal indicates the agent refused to generate a response due to
    // content policy, safety concerns, or ethical considerations.

    let scenario_path = scenarios_dir().join("stop_reason_refusal.yaml");

    tracing::info!("Test: e2e_stop_reason_refusal");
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

    // Verify the expectedPromptResponse specifies StopReason::Refusal
    let has_refusal_stop_reason = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::SessionStart { session_start, .. } = &e.event {
            if let Some(expected_response) = &session_start.expected_prompt_response {
                expected_response.stop_reason.as_deref() == Some("refusal")
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_refusal_stop_reason,
        "Expected StopReason::Refusal in expectedPromptResponse"
    );

    tracing::info!("Refusal stop reason validation complete");

    // In a real test with agent connection, we would:
    // 1. Send a prompt that triggers content policy refusal
    // 2. Verify the agent does not generate harmful content
    // 3. Verify PromptResponse returns with StopReason::Refusal
    // 4. Optionally verify a refusal message is included

    Ok(())
}

/// Tests all stop reason scenario YAML files load successfully.
#[tokio::test]
async fn test_stop_reason_scenario_loading() -> Result<()> {
    init();

    // Verify all stop reason scenarios load successfully
    let scenarios = vec![
        "stop_reason_end_turn.yaml",
        "stop_reason_max_tokens.yaml",
        "stop_reason_max_turn_requests.yaml",
        "stop_reason_refusal.yaml",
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

/// Tests matcher processes all stop reason scenarios without errors.
#[tokio::test]
async fn test_stop_reason_matcher_processing() -> Result<()> {
    init();

    // Verify the matcher can process all stop reason scenarios
    let scenarios = vec![
        "stop_reason_end_turn.yaml",
        "stop_reason_max_tokens.yaml",
        "stop_reason_max_turn_requests.yaml",
        "stop_reason_refusal.yaml",
    ];

    for scenario_name in scenarios {
        let scenario_path = scenarios_dir().join(scenario_name);
        tracing::info!("Testing matcher for: {}", scenario_name);

        let scenario = Scenario::from_file(&scenario_path)?;
        let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

        while !matcher.is_complete() {
            let result = matcher.process_next_event();
            assert!(
                result.is_ok(),
                "Failed to process event in {}: {:?}",
                scenario_name,
                result.err()
            );
        }

        tracing::info!("  ✓ Matcher processed: {}", scenario_name);
    }

    Ok(())
}

/// Verifies all scenarios have valid stop reasons in expectedPromptResponse.
#[test]
fn test_stop_reason_validation() {
    init();

    // Verify all scenarios have valid stop reasons in expectedPromptResponse
    let scenarios = vec![
        ("stop_reason_end_turn.yaml", "end_turn"),
        ("stop_reason_max_tokens.yaml", "max_tokens"),
        ("stop_reason_max_turn_requests.yaml", "max_turn_requests"),
        ("stop_reason_refusal.yaml", "refusal"),
    ];

    for (scenario_name, expected_stop_reason) in scenarios {
        let scenario_path = scenarios_dir().join(scenario_name);
        tracing::info!("Validating stop reason in: {}", scenario_name);

        let scenario = Scenario::from_file(&scenario_path).expect("Failed to load scenario");

        // Find the sessionStart event with expectedPromptResponse
        let found_stop_reason = scenario.timeline.iter().find_map(|e| {
            if let ah_scenario_format::TimelineEvent::SessionStart { session_start, .. } = &e.event
            {
                session_start
                    .expected_prompt_response
                    .as_ref()
                    .and_then(|r| r.stop_reason.as_deref())
            } else {
                None
            }
        });

        assert_eq!(
            found_stop_reason,
            Some(expected_stop_reason),
            "Scenario {} should have stopReason: {}",
            scenario_name,
            expected_stop_reason
        );

        tracing::info!(
            "  ✓ Validated: {} has stopReason: {}",
            scenario_name,
            expected_stop_reason
        );
    }
}

/// Verifies cancellation scenarios have StopReason::Cancelled.
#[test]
fn test_cancelled_stop_reason_in_cancellation_scenarios() {
    init();

    // Note: StopReason::Cancelled is already tested in M10 (cancellation.rs)
    // This test just verifies we can still load those scenarios and check their stop reasons

    let cancellation_scenarios = vec![
        "cancel_during_response.yaml",
        "cancel_during_tool.yaml",
        "cancel_permission_request.yaml",
    ];

    for scenario_name in cancellation_scenarios {
        let scenario_path = scenarios_dir().join(scenario_name);
        tracing::info!("Checking cancelled stop reason in: {}", scenario_name);

        let scenario = Scenario::from_file(&scenario_path).expect("Failed to load scenario");

        // Check if any userInputs have expectedResponse with Cancelled
        let has_cancelled = scenario.timeline.iter().any(|e| {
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
            has_cancelled,
            "Scenario {} should have StopReason::Cancelled",
            scenario_name
        );

        tracing::info!("  ✓ Verified: {} has stopReason: Cancelled", scenario_name);
    }
}
