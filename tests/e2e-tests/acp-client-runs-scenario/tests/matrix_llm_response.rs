// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2: LLM Response Events Tests
//!
//! These tests verify that LLM response events (Text and Thinking) are correctly
//! captured and converted through the LocalTaskHarness infrastructure using mock-agent.
//!
//! # Test Strategy
//!
//! - Use LocalTaskHarness with mock-agent (NOT real agent binaries)
//! - Use minimal scenario files that define expected events
//! - Verify specific event types are received (Text, Thinking)
//! - Tests complete in seconds, not minutes
//!
//! # Reference
//!
//! These tests follow the pattern from local_task_harness_tests.rs which already
//! demonstrates Text events flowing through the system successfully.

use acp_client_runs_scenario::local_task_harness::LocalTaskHarnessBuilder;
use acp_client_runs_scenario::test_event_matcher::TestEventMatcher;
use acp_client_runs_scenario::test_harness::TestHarness;
use ah_scenario_format::Scenario;
use anyhow::Result;
use ci_skip_tracker::{skip, skip_if_path_missing};
use serial_test::serial;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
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

/// Get the path to test scenarios
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Test: Text events from llm-response-text scenario
///
/// This test verifies that Text events are correctly received from the
/// LocalTaskHarness when using the llm-response-text.yaml scenario.
#[tokio::test]
#[serial]
async fn test_llm_response_text_via_local_harness() -> Result<()> {
    if cfg!(windows) {
        skip!("LocalTaskHarness/mock-agent tests not supported on Windows");
    }
    init_logging();
    info!("Test: test_llm_response_text_via_local_harness");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("llm-response-text.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Send prompt and collect events - propagate errors instead of accepting them
    let events = harness.send_prompt("Say hello").await?;

    info!("Received {} events", events.len());

    // STRICT: Fail if no events received
    assert!(
        !events.is_empty(),
        "Expected events but received none. The test harness should return at least one event."
    );

    // STRICT: Fail if no Text event found
    let has_text_event = events.iter().any(|e| {
        matches!(
            e,
            acp_client_runs_scenario::test_harness::TestEvent::Text { .. }
        )
    });

    assert!(
        has_text_event,
        "Expected at least one Text event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    info!("SUCCESS: Found at least one Text event");

    // M7: Content validation with TestEventMatcher
    info!("Starting content validation with TestEventMatcher");
    let scenario = Scenario::from_file(&scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);

    // Process scenario to build expected events
    matcher.process_all_events()?;

    // Match each received event against expectations
    for event in &events {
        matcher.match_test_event(event)?;
    }

    // Validate final state (all expectations met, content matches)
    matcher.validate_final_state()?;
    matcher.validate_final_text()?;

    info!(
        "Content validation passed: matched {} events, accumulated {} chars of text",
        matcher.matched_count(),
        matcher.accumulated_text().len()
    );

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}

/// Test: Thinking events from llm-response-thinking scenario
///
/// This test verifies that Thinking events are correctly received from the
/// LocalTaskHarness when using the llm-response-thinking.yaml scenario.
#[tokio::test]
#[serial]
async fn test_llm_response_thinking_via_local_harness() -> Result<()> {
    if cfg!(windows) {
        skip!("LocalTaskHarness/mock-agent tests not supported on Windows");
    }
    init_logging();
    info!("Test: test_llm_response_thinking_via_local_harness");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("llm-response-thinking.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Send prompt and collect events - propagate errors instead of accepting them
    let events = harness.send_prompt("Think about this").await?;

    info!("Received {} events", events.len());

    // STRICT: Fail if no events received
    assert!(
        !events.is_empty(),
        "Expected events but received none. The test harness should return at least one event."
    );

    // STRICT: Fail if no Thinking event found
    let has_thinking_event = events.iter().any(|e| {
        matches!(
            e,
            acp_client_runs_scenario::test_harness::TestEvent::Thinking { .. }
        )
    });

    assert!(
        has_thinking_event,
        "Expected at least one Thinking event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    info!("SUCCESS: Found at least one Thinking event");

    // Also check for Text events (the assistant response after thinking)
    let has_text_event = events.iter().any(|e| {
        matches!(
            e,
            acp_client_runs_scenario::test_harness::TestEvent::Text { .. }
        )
    });

    if has_text_event {
        info!("Found Text event (assistant response after thinking)");
    }

    // M7: Content validation with TestEventMatcher
    info!("Starting content validation with TestEventMatcher");
    let scenario = Scenario::from_file(&scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);

    // Process scenario to build expected events
    matcher.process_all_events()?;

    // Match each received event against expectations
    for event in &events {
        matcher.match_test_event(event)?;
    }

    // Validate final state (all expectations met, content matches)
    matcher.validate_final_state()?;
    matcher.validate_final_text()?;
    matcher.validate_final_thinking()?;

    info!(
        "Content validation passed: matched {} events, accumulated {} chars of thinking, {} chars of text",
        matcher.matched_count(),
        matcher.accumulated_thinking().len(),
        matcher.accumulated_text().len()
    );

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}

/// Test: Combined Text and Thinking events
///
/// This test verifies that both Text and Thinking events can be received
/// in the same session, demonstrating the full range of LLM response events.
#[tokio::test]
#[serial]
async fn test_llm_response_combined_events() -> Result<()> {
    if cfg!(windows) {
        skip!("LocalTaskHarness/mock-agent tests not supported on Windows");
    }
    init_logging();
    info!("Test: test_llm_response_combined_events");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("llm-response-thinking.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Send prompt and collect events - propagate errors instead of accepting them
    let events = harness.send_prompt("Think about this").await?;

    info!("Received {} events", events.len());

    // STRICT: Fail if no events received
    assert!(
        !events.is_empty(),
        "Expected events but received none. The test harness should return at least one event."
    );

    // Count different event types
    let mut text_count = 0;
    let mut thinking_count = 0;
    let mut status_count = 0;

    for event in &events {
        match event {
            acp_client_runs_scenario::test_harness::TestEvent::Text { .. } => text_count += 1,
            acp_client_runs_scenario::test_harness::TestEvent::Thinking { .. } => {
                thinking_count += 1
            }
            acp_client_runs_scenario::test_harness::TestEvent::Status { .. } => status_count += 1,
            _ => {}
        }
    }

    info!(
        "Event counts - Text: {}, Thinking: {}, Status: {}",
        text_count, thinking_count, status_count
    );

    // STRICT: Fail if no Thinking events found (this is a thinking scenario)
    assert!(
        thinking_count > 0,
        "Expected at least one Thinking event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    // STRICT: Fail if no Text events found (expecting assistant response after thinking)
    assert!(
        text_count > 0,
        "Expected at least one Text event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    info!("SUCCESS: Found both Thinking and Text events");

    // M7: Content validation with TestEventMatcher
    info!("Starting content validation with TestEventMatcher");
    let scenario = Scenario::from_file(&scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);

    // Process scenario to build expected events
    matcher.process_all_events()?;

    // Match each received event against expectations
    for event in &events {
        matcher.match_test_event(event)?;
    }

    // Validate final state (all expectations met, content matches)
    matcher.validate_final_state()?;
    matcher.validate_final_text()?;
    matcher.validate_final_thinking()?;

    info!(
        "Content validation passed: matched {} events, accumulated {} chars of thinking, {} chars of text",
        matcher.matched_count(),
        matcher.accumulated_thinking().len(),
        matcher.accumulated_text().len()
    );

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}
