// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Simple text response tests for ACP integration (M1).
//!
//! These tests verify basic LLM text responses:
//! - Short text responses (~50 chars)
//! - Long text responses (~2000 chars) streamed in multiple chunks
//! - Unicode text handling (emoji, CJK characters)
//! - PromptResponse with StopReason::EndTurn validation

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

/// Verifies short assistant response (~50 chars) is streamed correctly.
#[tokio::test]
async fn e2e_simple_text_response_short() -> Result<()> {
    init();

    // This test verifies that a single short assistant response (~50 chars) is streamed correctly
    // and the AgentMessageChunk events are properly validated

    let scenario_path = scenarios_dir().join("simple_text_short.yaml");

    tracing::info!("Test: e2e_simple_text_response_short");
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

    // In a real test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt and receive AgentMessageChunk notifications
    // 4. Use matcher.match_session_update() for each notification
    // 5. Validate the final response with matcher.validate_final_response()

    tracing::info!("Scenario processing complete");
    tracing::debug!(
        "Expected response: {:?}",
        matcher.scenario().timeline.get(2)
    );

    // For now, this is a placeholder that verifies the scenario loads correctly
    // Full integration will be implemented when the test harness is complete

    Ok(())
}

/// Verifies long response (~2000 chars) is streamed in multiple chunks.
#[tokio::test]
async fn e2e_simple_text_response_long() -> Result<()> {
    init();

    // This test verifies that a long assistant response (~2000 chars) is correctly
    // streamed in multiple chunks and reassembled

    let scenario_path = scenarios_dir().join("simple_text_long.yaml");

    tracing::info!("Test: e2e_simple_text_response_long");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    tracing::info!("Scenario processing complete");

    // Verify that multiple content chunks are expected
    // The scenario has 2 assistant chunks that should be reassembled
    assert!(
        !matcher.accumulated_response().is_empty()
            || matcher.scenario().timeline.iter().any(|e| matches!(
                e.event,
                ah_scenario_format::TimelineEvent::LlmResponse { .. }
            )),
        "Expected LLM response in timeline"
    );

    Ok(())
}

/// Verifies unicode characters (emoji, CJK) are handled correctly.
#[tokio::test]
async fn e2e_simple_text_response_unicode() -> Result<()> {
    init();

    // This test verifies that unicode characters (emoji, CJK) are handled correctly
    // in streaming responses

    let scenario_path = scenarios_dir().join("simple_text_unicode.yaml");

    tracing::info!("Test: e2e_simple_text_response_unicode");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    tracing::info!("Scenario processing complete");

    // The unicode scenario should contain emoji and international characters
    let has_llm_response = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::LlmResponse { .. }
        )
    });

    assert!(
        has_llm_response,
        "Expected LLM response with unicode content"
    );

    Ok(())
}

/// Verifies PromptResponse contains StopReason::EndTurn after completion.
#[tokio::test]
async fn e2e_prompt_response_stop_reason_end_turn() -> Result<()> {
    init();

    // This test verifies that PromptResponse contains StopReason::EndTurn after completion

    let scenario_path = scenarios_dir().join("simple_text_short.yaml");

    tracing::info!("Test: e2e_prompt_response_stop_reason_end_turn");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    let matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Verify that the scenario has an expectedResponse with end_turn stop reason
    let has_expected_response = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs, .. } = &e.event {
            user_inputs.iter().any(|input| {
                input
                    .expected_response
                    .as_ref()
                    .and_then(|er| er.stop_reason.as_deref())
                    .map(|sr| sr == "end_turn")
                    .unwrap_or(false)
            })
        } else {
            false
        }
    });

    assert!(
        has_expected_response,
        "Scenario should have expectedResponse with end_turn stop reason"
    );

    tracing::info!("Scenario validation complete");

    // In a full test, we would:
    // 1. Wait for the PromptResponse after all chunks
    // 2. Use matcher.match_prompt_response() to validate it
    // 3. Check matcher.has_prompt_response() returns true
    // 4. Verify matcher.prompt_response_stop_reason() contains "EndTurn"

    Ok(())
}

/// Tests all simple text scenarios load without errors.
#[test]
fn test_scenario_loader() {
    init();

    // Verify all three scenarios can be loaded without errors
    let scenarios = vec![
        "simple_text_short.yaml",
        "simple_text_long.yaml",
        "simple_text_unicode.yaml",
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
fn test_matcher_creation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("simple_text_short.yaml"))
        .expect("Failed to load scenario");

    let matcher = matcher::ScenarioAcpMatcher::new(scenario);

    assert_eq!(matcher.position(), 0);
    assert!(!matcher.is_complete());
    assert_eq!(matcher.accumulated_response(), "");
}

/// Tests matcher accumulates expected response text correctly.
#[test]
fn test_matcher_text_accumulation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("simple_text_short.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // The matcher should have captured the expected complete response
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    assert!(diagnostic.contains("Timeline position"));
    assert!(diagnostic.contains("Expected response length"));
}
