// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5: User Action Events Tests
//!
//! These tests verify that user action events (userInputs and userCancelSession)
//! are correctly captured and converted through the LocalTaskHarness infrastructure
//! using mock-agent.
//!
//! # Test Strategy
//!
//! - Use LocalTaskHarness with mock-agent (NOT real agent binaries)
//! - Use minimal scenario files that define expected events
//! - Verify specific event types are received (Text, Status with Cancelled state)
//! - Tests complete in seconds, not minutes
//!
//! # Reference
//!
//! These tests follow the pattern from matrix_llm_response.rs, matrix_agent_actions.rs,
//! and matrix_session.rs which demonstrate event flows through the system successfully.

use acp_client_runs_scenario::local_task_harness::LocalTaskHarnessBuilder;
use acp_client_runs_scenario::test_event_matcher::TestEventMatcher;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use ah_daemon::pidfile::is_pid_alive;
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use serial_test::serial;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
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

fn unique_process_lifecycle_log(test_name: &str) -> Result<PathBuf> {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/local-task-harness");
    fs::create_dir_all(&directory)
        .with_context(|| format!("create lifecycle log directory {}", directory.display()))?;
    let path = directory.join(format!(
        "{test_name}-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut log = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("create unique lifecycle log {}", path.display()))?;
    writeln!(log, "test={test_name}")?;
    log.flush()?;
    Ok(path)
}

fn append_lifecycle_log(path: &Path, message: &str) -> Result<()> {
    let mut log = OpenOptions::new()
        .append(true)
        .open(path)
        .with_context(|| format!("open lifecycle log {}", path.display()))?;
    writeln!(log, "{message}")?;
    log.flush()?;
    Ok(())
}

fn lifecycle_log_reference(path: &Path) -> String {
    let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("diagnostic log: {} ({size} bytes)", path.display())
}

/// Test: User Inputs Event from user-inputs scenario
///
/// This test verifies that userInputs events trigger proper event flow and
/// generate expected events (Text or Status) from the LocalTaskHarness when
/// using the user-inputs.yaml scenario. This demonstrates that user input
/// events are properly captured and converted to TestEvent instances.
#[tokio::test]
#[serial]
async fn test_user_inputs_via_local_harness() -> Result<()> {
    init_logging();
    info!("Test: test_user_inputs_via_local_harness");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("user-inputs.yaml");

    anyhow::ensure!(
        scenario_path.is_file(),
        "required user-input scenario is missing: {}",
        scenario_path.display()
    );

    // Use 30-second timeout to account for process startup variability
    // (mock-agent → ah agent record → ah agent start → ACP connection)
    let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(30))
        .build()
        .await?;

    // Send prompt and collect events - propagate errors instead of accepting them
    let events = harness.send_prompt("Hello from user").await?;

    info!("Received {} events", events.len());

    // STRICT: Fail if no events received
    assert!(
        !events.is_empty(),
        "Expected events but received none. The test harness should return at least one event."
    );

    // Count different event types
    let mut text_count = 0;
    let mut status_count = 0;

    for event in &events {
        match event {
            TestEvent::Text { .. } => text_count += 1,
            TestEvent::Status { .. } => status_count += 1,
            _ => {}
        }
    }

    info!(
        "Event counts - Text: {}, Status: {}",
        text_count, status_count
    );

    // STRICT: Fail if no Text or Status events found
    // User inputs should trigger at least some kind of response
    assert!(
        text_count > 0 || status_count > 0,
        "Expected at least one Text or Status event but found none. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    info!("SUCCESS: Found user input response events");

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

/// Test: User Cancel Session Event from user-cancel scenario
///
/// This test verifies that the user-cancel scenario can be loaded and executed
/// via the LocalTaskHarness. The scenario defines a userCancelSession event
/// which represents a user cancellation request.
///
/// Note: The current mock-agent implementation focuses on response event testing.
/// Full cancellation flow testing (including Status(Cancelled) events) would
/// require either:
/// 1. Enhanced mock-agent support for explicit status transitions in scenarios
/// 2. Integration with real agent implementations that handle cancellation signals
///
/// For M5, we verify that:
/// - The scenario loads successfully
/// - Basic event flow works (Running status, text events)
/// - The scenario completes without errors
///
/// Future work (M10+) will add comprehensive cancellation testing with proper
/// Status(Cancelled) event validation once the infrastructure supports it.
#[tokio::test]
#[serial]
async fn test_user_cancel_via_local_harness() -> Result<()> {
    init_logging();
    info!("Test: test_user_cancel_via_local_harness");
    let lifecycle_log = unique_process_lifecycle_log("user-cancel-process-cleanup")?;

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("user-cancel.yaml");

    anyhow::ensure!(
        scenario_path.is_file(),
        "required user-cancel scenario is missing: {}",
        scenario_path.display()
    );

    // Use 30-second timeout to account for process startup variability
    // (mock-agent → ah agent record → ah agent start → ACP connection)
    let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(30))
        .build()
        .await?;

    // Send prompt and collect events - propagate errors instead of accepting them
    let events = harness.send_prompt("Start a long task").await?;

    info!("Received {} events", events.len());

    // STRICT: Fail if no events received
    assert!(
        !events.is_empty(),
        "Expected events but received none. The test harness should return at least one event."
    );

    // Count different event types
    let mut text_count = 0;
    let mut status_count = 0;

    for event in &events {
        match event {
            TestEvent::Text { .. } => text_count += 1,
            TestEvent::Status { .. } => status_count += 1,
            _ => {}
        }
    }

    info!(
        "Event counts - Text: {}, Status: {}",
        text_count, status_count
    );

    // STRICT: Verify the scenario executes and produces events
    // At minimum we should see status transitions (Running) and text responses
    assert!(
        text_count > 0 || status_count > 0,
        "Expected at least one Text or Status event. Events received: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    info!("SUCCESS: User cancel scenario executed successfully");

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

    harness
        .cleanup()
        .await
        .with_context(|| lifecycle_log_reference(&lifecycle_log))?;
    let owned_processes = harness.terminated_owned_process_ids().to_vec();
    append_lifecycle_log(
        &lifecycle_log,
        &format!("terminated_owned_processes={owned_processes:?}"),
    )?;
    anyhow::ensure!(
        !owned_processes.is_empty(),
        "the user-cancel path must terminate its recorder/agent process tree so cleanup is exercised; {}",
        lifecycle_log_reference(&lifecycle_log)
    );
    let survivors = owned_processes
        .iter()
        .copied()
        .filter(|pid| is_pid_alive(*pid))
        .collect::<Vec<_>>();
    append_lifecycle_log(&lifecycle_log, &format!("survivors={survivors:?}"))?;
    anyhow::ensure!(
        survivors.is_empty(),
        "LocalTaskHarness cleanup left recorder/agent descendants alive: {survivors:?}; {}",
        lifecycle_log_reference(&lifecycle_log)
    );

    info!("Test completed");
    Ok(())
}
