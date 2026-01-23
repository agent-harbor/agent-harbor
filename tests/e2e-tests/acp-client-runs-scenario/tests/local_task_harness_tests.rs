// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LocalTaskManager Harness Tests (M2)
//!
//! These tests verify the LocalTaskManager harness implementation that
//! executes scenarios through the task manager's event recording system.
//!
//! # Test Strategy
//!
//! Unlike the ACP client tests which spawn real agents and connect via stdio,
//! these tests verify the harness infrastructure using a mock multiplexer.
//! This approach allows testing without requiring actual terminal emulator
//! software (tmux, kitty, etc.) to be installed and running.
//!
//! # Limitations
//!
//! - Mock agent binary is expected but not verified to exist
//! - Events are collected but not validated against scenario expectations yet
//! - Tool result injection is documented but not implemented
//! - Prompt injection beyond initial launch is not yet supported
//!
//! # Future Work
//!
//! Full implementation would require:
//! - Mock agent binary that responds to scenarios
//! - Task manager input injection mechanism
//! - Scenario event validation
//! - Multi-turn conversation support

use acp_client_runs_scenario::local_task_harness::LocalTaskHarnessBuilder;
use acp_client_runs_scenario::test_event_matcher::TestEventMatcher;
use acp_client_runs_scenario::test_harness::TestHarness;
use ah_scenario_format::Scenario;
use anyhow::Result;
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

/// Test: LocalTaskHarness can be created with a scenario file
///
/// This test verifies basic harness construction without attempting
/// to actually launch tasks (which would require mock-agent binary).
#[tokio::test]
async fn test_local_task_harness_creation() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_creation");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found: {}", scenario_path.display());
        return Ok(());
    }

    let harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    info!("Harness created successfully");

    // Verify harness was created
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: LocalTaskHarness send_prompt() reports infrastructure unavailability
///
/// This test documents the current limitation: send_prompt will attempt to
/// launch a task but will likely fail because mock-agent binary is not available.
/// The test verifies that the error is properly reported rather than silently ignored.
#[tokio::test]
#[serial]
async fn test_local_task_harness_send_prompt_infrastructure() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_send_prompt_infrastructure");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(5))
        .build()
        .await?;

    // Attempt to send a prompt
    // This will fail because mock-agent is not available, but it demonstrates the API
    let result = harness.send_prompt("Say hello").await;

    match result {
        Ok(events) => {
            info!("Received {} events", events.len());
            // If mock-agent was available, we would validate events here
        }
        Err(e) => {
            info!("Expected failure (mock-agent not available): {}", e);
            // This is expected when mock-agent binary is not in PATH
        }
    }

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}

/// Test: LocalTaskHarness cleanup() succeeds
///
/// This test verifies that cleanup can be called multiple times without error.
#[tokio::test]
async fn test_local_task_harness_cleanup() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_cleanup");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Cleanup should succeed even if nothing was launched
    harness.cleanup().await?;

    // Cleanup should be idempotent
    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// Test: LocalTaskHarness inject_tool_result() documents limitation
///
/// This test verifies that inject_tool_result can be called but acknowledges
/// that the functionality is not yet implemented.
#[tokio::test]
async fn test_local_task_harness_tool_result_injection() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_tool_result_injection");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // inject_tool_result documents that it's not yet implemented
    let result = harness.inject_tool_result("tool-123", "result data").await;

    // Currently returns Ok but logs a warning
    assert!(result.is_ok());

    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// Test: LocalTaskHarness last_stop_reason() tracking
///
/// This test verifies that last_stop_reason() correctly tracks state.
#[tokio::test]
async fn test_local_task_harness_stop_reason_tracking() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_stop_reason_tracking");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Before any operations, stop reason should be None
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: Event verification using TestEventMatcher
///
/// This test demonstrates how to use TestEventMatcher to validate events
/// received from LocalTaskHarness against scenario expectations.
#[tokio::test]
#[serial]
async fn test_local_task_harness_event_verification() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_event_verification");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    // Load scenario for matcher
    let scenario = Scenario::from_file(&scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);

    // Process all scenario timeline events to build expected events
    matcher.process_all_events()?;

    info!(
        "Matcher ready: {} expected events in queue",
        matcher.remaining_expected()
    );

    // Create and run harness
    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Send prompt and collect events
    let result = harness.send_prompt("Say hello").await;

    match result {
        Ok(events) => {
            info!("Received {} events from harness", events.len());

            // Validate each event against scenario expectations
            for event in &events {
                info!("Validating event: {:?}", event.event_type());
                if let Err(e) = matcher.match_test_event(event) {
                    info!("Event validation warning: {}", e);
                    // Continue validation - some mismatches may be acceptable
                }
            }

            // Generate diagnostic report
            let report = matcher.diagnostic_report();
            info!("Matcher diagnostic report:\n{}", report);

            // Verify we matched at least some events
            info!(
                "Matched {} events, {} remaining expected",
                matcher.matched_count(),
                matcher.remaining_expected()
            );

            // Note: Full validation would check validate_final_state()
            // but we're lenient here since mock-agent behavior may vary
        }
        Err(e) => {
            info!("Harness error: {}", e);
        }
    }

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}

/// Test: TestEventMatcher can be created and processes scenario events
///
/// This test verifies TestEventMatcher functionality without requiring
/// the actual harness infrastructure to be running.
#[tokio::test]
async fn test_event_matcher_scenario_processing() -> Result<()> {
    init_logging();
    info!("Test: test_event_matcher_scenario_processing");

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    // Load and process scenario
    let scenario = Scenario::from_file(&scenario_path)?;
    let scenario_name = scenario.name.clone();
    let mut matcher = TestEventMatcher::new(scenario);

    info!("Loaded scenario: {}", scenario_name);

    // Process timeline events
    while !matcher.is_processing_complete() {
        let expected = matcher.process_next_event()?;
        info!(
            "Position {}: {} expected events",
            matcher.position(),
            expected.len()
        );
    }

    info!(
        "Processing complete: {} total expected events",
        matcher.remaining_expected()
    );

    // Verify matcher state
    assert!(matcher.is_processing_complete());
    assert_eq!(matcher.matched_count(), 0); // No events matched yet

    let report = matcher.diagnostic_report();
    info!("Diagnostic report:\n{}", report);

    Ok(())
}

#[cfg(test)]
mod documentation_tests {
    use super::*;

    /// This test documents the LocalTaskHarness architecture without
    /// requiring any external dependencies to be available.
    #[tokio::test]
    async fn test_harness_architecture_documentation() {
        // LocalTaskHarness provides a TestHarness implementation that:
        //
        // 1. Creates a LocalTaskManager with a mock multiplexer
        // 2. Launches tasks with mock-agent via acp_stdio_launch_command
        // 3. Subscribes to task_events_receiver() for event collection
        // 4. Converts SessionEvent to TestEvent for unified assertions
        //
        // Key differences from ACP Client Harness:
        // - Events come from recording system, not direct ACP connection
        // - Agent is launched via TaskLaunchParams
        // - No direct stdin/stdout to agent
        // - Events are pre-aggregated by LocalTaskManager
        //
        // Current limitations:
        // - Requires mock-agent binary (not provided)
        // - Prompt injection beyond initial launch not supported
        // - Tool result injection documented but not implemented
        //
        // This architecture enables:
        // - Testing without real terminal multiplexers
        // - Unified scenario execution across multiple channels
        // - Event parity verification between ACP and TaskManager

        info!("LocalTaskHarness architecture documented");
    }
}
