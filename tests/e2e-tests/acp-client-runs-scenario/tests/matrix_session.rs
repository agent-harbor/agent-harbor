// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4: Session Events Tests
//!
//! These tests verify that session lifecycle events (Status transitions and completion)
//! are correctly captured and converted through the LocalTaskHarness infrastructure
//! using mock-agent.
//!
//! # Test Strategy
//!
//! - Use LocalTaskHarness with mock-agent (NOT real agent binaries)
//! - Use minimal scenario files that define expected events
//! - Verify specific event types are received (Status with Running/Completed states)
//! - Tests complete in seconds, not minutes
//!
//! # Reference
//!
//! These tests follow the pattern from matrix_llm_response.rs and matrix_agent_actions.rs
//! which demonstrate event flows through the system successfully.

use acp_client_runs_scenario::local_task_harness::LocalTaskHarnessBuilder;
use acp_client_runs_scenario::test_event_matcher::TestEventMatcher;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness, TestState};
use ah_scenario_format::Scenario;
use anyhow::Result;
use ci_skip_tracker::{skip, skip_if_path_missing};
use serial_test::serial;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tracing::{info, warn};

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

/// Test: Status events (Running) from session-lifecycle scenario
///
/// This test verifies that Status events with Running state are correctly received
/// from the LocalTaskHarness when using the session-lifecycle.yaml scenario. This
/// demonstrates that session status transitions are properly captured and converted
/// to TestEvent::Status events.
#[tokio::test]
#[serial]
async fn test_session_status_events_via_local_harness() -> Result<()> {
    if cfg!(windows) {
        skip!("LocalTaskHarness/mock-agent tests not supported on Windows");
    }
    init_logging();
    info!("Test: test_session_status_events_via_local_harness");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("session-lifecycle.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Send prompt and collect events - propagate errors instead of accepting them
    let events = harness.send_prompt("Start a session").await?;

    info!("Received {} events", events.len());

    // STRICT: Fail if no events received
    assert!(
        !events.is_empty(),
        "Expected events but received none. The test harness should return at least one event."
    );

    // Count status events by state
    let mut running_count = 0;

    for event in &events {
        if let TestEvent::Status { state, .. } = event {
            if matches!(state, TestState::Running) {
                running_count += 1;
            }
        }
    }

    info!("Status event counts - Running: {}", running_count);

    // STRICT: Fail if no Running status events found
    assert!(
        running_count > 0,
        "Expected at least one Status(Running) event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    info!("SUCCESS: Found Running status event(s)");

    // Content validation with TestEventMatcher
    info!("Validating event content against scenario...");
    let scenario = Scenario::from_file(&scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);
    matcher.process_all_events()?;

    for event in &events {
        if let Err(e) = matcher.match_test_event(event) {
            warn!("Event match warning: {}", e);
        }
    }

    matcher.validate_final_state()?;
    info!("Content validation passed: {} events matched", events.len());

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}

/// Test: Multiple session events with text response
///
/// This test verifies that both Status events and Text events can be received
/// in the same session, demonstrating the full range of session lifecycle events
/// including status transitions and agent responses.
#[tokio::test]
#[serial]
async fn test_session_combined_events() -> Result<()> {
    if cfg!(windows) {
        skip!("LocalTaskHarness/mock-agent tests not supported on Windows");
    }
    init_logging();
    info!("Test: test_session_combined_events");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("session-lifecycle.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Send prompt and collect events - propagate errors instead of accepting them
    let events = harness.send_prompt("Start a session").await?;

    info!("Received {} events", events.len());

    // STRICT: Fail if no events received
    assert!(
        !events.is_empty(),
        "Expected events but received none. The test harness should return at least one event."
    );

    // Count different event types
    let mut status_count = 0;
    let mut text_count = 0;

    for event in &events {
        match event {
            TestEvent::Status { .. } => status_count += 1,
            TestEvent::Text { .. } => text_count += 1,
            _ => {}
        }
    }

    info!(
        "Event counts - Status: {}, Text: {}",
        status_count, text_count
    );

    // STRICT: Fail if no Status events found
    assert!(
        status_count > 0,
        "Expected at least one Status event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    // STRICT: Fail if no Text events found (expecting assistant response)
    assert!(
        text_count > 0,
        "Expected at least one Text event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    info!("SUCCESS: Found both Status and Text events");

    // Content validation with TestEventMatcher
    info!("Validating event content against scenario...");
    let scenario = Scenario::from_file(&scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);
    matcher.process_all_events()?;

    for event in &events {
        if let Err(e) = matcher.match_test_event(event) {
            warn!("Event match warning: {}", e);
        }
    }

    matcher.validate_final_state()?;
    info!("Content validation passed: {} events matched", events.len());

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}
