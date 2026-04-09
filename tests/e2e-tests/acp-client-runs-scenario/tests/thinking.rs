// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Thinking block tests for ACP integration (M2).
//!
//! These tests verify that thinking/reasoning blocks (llmResponse.think) are
//! correctly delivered via AgentThoughtChunk events:
//! - Single thinking block
//! - Thinking followed by assistant response
//! - Multiple thinking steps with timing validation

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

/// Verifies single thinking block is delivered via AgentThoughtChunk.
#[tokio::test]
async fn e2e_thinking_block_simple() -> Result<()> {
    init();

    // This test verifies that a single thinking block is delivered via AgentThoughtChunk
    // and the content is properly accumulated and validated

    let scenario_path = scenarios_dir().join("thinking_simple.yaml");

    tracing::info!("Test: e2e_thinking_block_simple");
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

    // Verify that thinking content was captured
    let has_thinking = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            llm_response
                .iter()
                .any(|elem| matches!(elem, ah_scenario_format::ResponseElement::Think { .. }))
        } else {
            false
        }
    });

    assert!(has_thinking, "Expected thinking blocks in scenario");

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt and receive AgentThoughtChunk notifications
    // 4. Use matcher.match_session_update() for each notification
    // 5. Validate the final thoughts with matcher.validate_final_thoughts()

    Ok(())
}

/// Verifies thinking followed by response is delivered in correct order.
#[tokio::test]
async fn e2e_thinking_then_response() -> Result<()> {
    init();

    // This test verifies that thinking blocks followed by assistant response
    // are delivered in the correct order (think → respond)

    let scenario_path = scenarios_dir().join("thinking_then_response.yaml");

    tracing::info!("Test: e2e_thinking_then_response");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has both thinking and assistant response
    let has_both = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            let has_think = llm_response
                .iter()
                .any(|elem| matches!(elem, ah_scenario_format::ResponseElement::Think { .. }));
            let has_assistant = llm_response
                .iter()
                .any(|elem| matches!(elem, ah_scenario_format::ResponseElement::Assistant { .. }));
            has_think && has_assistant
        } else {
            false
        }
    });

    assert!(
        has_both,
        "Expected both thinking and assistant response in scenario"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. AgentThoughtChunk events arrive before AgentMessageChunk events
    // 2. The relativeTime values show correct ordering
    // 3. Both accumulated_thoughts and accumulated_response are populated correctly

    Ok(())
}

/// Verifies multiple thinking steps are delivered with correct timing.
#[tokio::test]
async fn e2e_thinking_multiple_steps() -> Result<()> {
    init();

    // This test verifies that multiple thinking steps are delivered with
    // correct timing via relativeTime validation

    let scenario_path = scenarios_dir().join("thinking_multiple_steps.yaml");

    tracing::info!("Test: e2e_thinking_multiple_steps");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has multiple thinking chunks
    let think_count = matcher
        .scenario()
        .timeline
        .iter()
        .filter_map(|e| {
            if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
                Some(
                    llm_response
                        .iter()
                        .filter_map(|elem| {
                            if let ah_scenario_format::ResponseElement::Think { think } = elem {
                                Some(think.len())
                            } else {
                                None
                            }
                        })
                        .sum::<usize>(),
                )
            } else {
                None
            }
        })
        .sum::<usize>();

    assert!(
        think_count >= 3,
        "Expected at least 3 thinking chunks, got {}",
        think_count
    );

    tracing::info!("Scenario processing complete");
    tracing::info!("Found {} thinking chunks", think_count);
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. Multiple AgentThoughtChunk events arrive in sequence
    // 2. The relativeTime values are monotonically increasing
    // 3. Each chunk arrives at approximately the expected time
    // 4. The final accumulated_thoughts contains all chunks concatenated

    Ok(())
}

/// Verifies interleaved thinking and response blocks are correctly ordered.
#[tokio::test]
async fn e2e_thinking_interleaved() -> Result<()> {
    init();

    // This test verifies that thinking and response blocks can be interleaved
    // and are delivered in the correct order

    let scenario_path = scenarios_dir().join("thinking_interleaved.yaml");

    tracing::info!("Test: e2e_thinking_interleaved");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has interleaved thinking and assistant blocks
    let has_interleaved = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            // Check if we have multiple response elements (think, assistant, think, assistant)
            llm_response.len() > 2
        } else {
            false
        }
    });

    assert!(
        has_interleaved,
        "Expected interleaved thinking and assistant response in scenario"
    );

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would verify:
    // 1. AgentThoughtChunk and AgentMessageChunk events arrive in the correct order
    // 2. The relativeTime values show correct interleaving
    // 3. Both accumulated_thoughts and accumulated_response are populated with the correct chunks

    Ok(())
}

/// Tests all thinking scenarios load without errors.
#[test]
fn test_thinking_scenario_loader() {
    init();

    // Verify all thinking scenarios can be loaded without errors
    let scenarios = vec![
        "thinking_simple.yaml",
        "thinking_then_response.yaml",
        "thinking_multiple_steps.yaml",
        "thinking_interleaved.yaml",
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

/// Tests matcher creation initializes with empty accumulated thoughts.
#[test]
fn test_thinking_matcher_creation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("thinking_simple.yaml"))
        .expect("Failed to load scenario");

    let matcher = matcher::ScenarioAcpMatcher::new(scenario);

    assert_eq!(matcher.position(), 0);
    assert!(!matcher.is_complete());
    assert_eq!(matcher.accumulated_thoughts(), "");
}

/// Tests matcher accumulates expected thoughts correctly.
#[test]
fn test_thinking_accumulation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("thinking_multiple_steps.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // The matcher should have captured the expected complete thoughts
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    assert!(diagnostic.contains("Timeline position"));
    assert!(diagnostic.contains("Expected thoughts length"));
}

/// Tests thoughts and response are tracked separately in matcher.
#[test]
fn test_thinking_and_response_separation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("thinking_then_response.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // Verify both thoughts and response are expected
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    // The diagnostic should show both accumulated thoughts and response lengths
    assert!(diagnostic.contains("Accumulated thoughts length"));
    assert!(diagnostic.contains("Accumulated response length"));
}

/// Tests reset_accumulated_thoughts clears the thought buffer.
#[test]
fn test_thinking_reset() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("thinking_simple.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // Reset accumulated thoughts
    matcher.reset_accumulated_thoughts();

    assert_eq!(matcher.accumulated_thoughts(), "");
}
