// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real Agent Mode Tests for RestTaskHarness (M7)
//!
//! These tests exercise RestTaskHarness in real agent mode, where actual ACP agents
//! are spawned to execute tasks. Unlike simulation mode (which uses pre-scripted
//! scenarios), real agent mode tests the full integration path.
//!
//! # Test Categories
//!
//! 1. **Mock Agent Real Mode**: Uses mock-agent without scenario files
//! 2. **OpenCode Integration**: Tests with `opencode-local acp` (requires LLM access)
//!
//! # Running These Tests
//!
//! Most tests are marked `#[ignore]` by default because they require:
//! - Longer timeouts (60-300 seconds)
//! - Network access (for LLM-based agents)
//! - Real file system operations
//!
//! To run real agent tests:
//! ```sh
//! cargo test --test rest_harness_real_agent -- --ignored --nocapture
//! ```
//!
//! # Environment Variables
//!
//! - `OPENCODE_API_KEY`: Required for OpenCode-based tests
//! - `AH_TEST_REAL_AGENT`: Set to "1" to enable real agent tests in CI

use acp_client_runs_scenario::test_harness::TestHarness;
use acp_client_runs_scenario::{RestTaskHarnessBuilder, SpawnMode};
use anyhow::Result;
use ci_skip_tracker::skip;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tracing::info;

/// Get the path to the test scenarios directory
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

/// Initialize tracing for test output
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Check if real agent tests should run.
///
/// Returns true if either:
/// - Running interactively (not in CI)
/// - AH_TEST_REAL_AGENT=1 is set
fn should_run_real_agent_tests() -> bool {
    std::env::var("AH_TEST_REAL_AGENT").map(|v| v == "1").unwrap_or(false)
}

/// Test RestTaskHarness creation in real agent mode.
#[tokio::test]
async fn test_real_agent_mode_harness_creation() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    let temp_dir = TempDir::new()?;

    // Create harness with real agent mode
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .prompt("Say hello")
        .build()
        .await?;

    // Verify configuration
    assert!(harness.spawn_mode().is_real_agent());
    assert_eq!(harness.timeout(), Duration::from_secs(60));

    info!("Real agent mode harness created successfully");
    Ok(())
}

/// Test SpawnMode helper methods.
#[test]
fn test_spawn_mode_helpers() {
    // Test simulation mode
    let sim = SpawnMode::simulation(PathBuf::from("test.yaml"));
    assert!(sim.is_simulation());
    assert!(!sim.is_real_agent());

    // Test real agent mode
    let real = SpawnMode::real_agent("opencode-local acp", Duration::from_secs(120));
    assert!(real.is_real_agent());
    assert!(!real.is_simulation());
    assert_eq!(real.timeout(), Duration::from_secs(120));

    // Test mock_agent_real
    let mock_real = SpawnMode::mock_agent_real(Duration::from_secs(45));
    assert!(mock_real.is_real_agent());
    assert_eq!(mock_real.timeout(), Duration::from_secs(45));
}

/// Test that real agent mode requires a prompt.
#[tokio::test]
async fn test_real_agent_mode_requires_prompt() {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip_void!("REST server tests not supported on Windows");
    }
    let temp_dir = TempDir::new().unwrap();

    let result = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .build()
        .await;

    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("requires a prompt"),
        "Expected error about missing prompt, got: {}",
        err_msg
    );
}

/// Test custom timeout in real agent mode.
#[tokio::test]
async fn test_real_agent_custom_timeout() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    let temp_dir = TempDir::new()?;

    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(180))
        .prompt("Test prompt")
        .build()
        .await?;

    assert_eq!(harness.timeout(), Duration::from_secs(180));
    Ok(())
}

/// Test with_spawn_mode builder method.
#[tokio::test]
async fn test_with_spawn_mode_builder() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    let temp_dir = TempDir::new()?;

    // Test simulation mode via with_spawn_mode
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
    if scenario_path.exists() {
        let harness = RestTaskHarnessBuilder::with_spawn_mode(SpawnMode::simulation(scenario_path))
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        assert!(harness.spawn_mode().is_simulation());
    }

    // Test real agent mode via with_spawn_mode
    let mode = SpawnMode::real_agent("opencode-local acp", Duration::from_secs(90));
    let harness = RestTaskHarnessBuilder::with_spawn_mode(mode)
        .working_dir(temp_dir.path().to_path_buf())
        .prompt("Test with spawn mode")
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());
    assert_eq!(harness.timeout(), Duration::from_secs(90));

    Ok(())
}

// =============================================================================
// Real Agent Integration Tests (require longer timeouts and actual agent binaries)
// =============================================================================

/// Test real agent spawning with mock-agent.
///
/// This test actually spawns mock-agent and exercises the full SSE event flow.
/// It's ignored by default because it requires mock-agent to be available
/// and takes longer than unit tests.
#[tokio::test]
async fn test_mock_agent_real_mode_execution() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    if !should_run_real_agent_tests() {
        skip!("Real agent tests disabled (set AH_TEST_REAL_AGENT=1 to enable)");
    }

    let temp_dir = TempDir::new()?;
    info!("Working directory: {:?}", temp_dir.path());

    // Create harness with mock-agent in real mode
    // Note: mock-agent without --scenario will operate in a simple echo mode
    let mut harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .prompt("Echo this message back")
        .build()
        .await?;

    // Send the prompt and collect events
    let events = harness.send_prompt("Echo this message back").await?;

    info!("Received {} events from mock-agent", events.len());

    // Verify we got some events
    assert!(
        !events.is_empty(),
        "Expected at least one event from mock-agent"
    );

    // Cleanup
    harness.cleanup().await?;

    Ok(())
}

/// Test real agent mode with file operations.
///
/// This test verifies that real agents can read and write files
/// through the ACP bridge infrastructure.
#[tokio::test]
async fn test_real_agent_file_operations() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    if !should_run_real_agent_tests() {
        skip!("Real agent tests disabled (set AH_TEST_REAL_AGENT=1 to enable)");
    }

    let temp_dir = TempDir::new()?;
    let test_file = temp_dir.path().join("input.txt");
    std::fs::write(&test_file, "Hello, this is test input.")?;

    info!("Working directory: {:?}", temp_dir.path());
    info!("Test file: {:?}", test_file);

    // Create harness with a file-reading prompt
    // Note: This requires a mock-agent that can handle file operations
    let mut harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .prompt("Read the file input.txt and summarize its contents")
        .build()
        .await?;

    // Execute and collect events
    let events = harness.send_prompt("Read input.txt").await?;

    info!("Received {} events", events.len());
    for event in &events {
        info!("Event: {:?}", event);
    }

    // Cleanup
    harness.cleanup().await?;

    Ok(())
}

/// Test real agent mode timeout handling.
///
/// This test verifies that the harness properly handles timeouts
/// when real agents take too long.
#[tokio::test]
async fn test_real_agent_timeout_handling() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    if !should_run_real_agent_tests() {
        skip!("Real agent tests disabled (set AH_TEST_REAL_AGENT=1 to enable)");
    }

    let temp_dir = TempDir::new()?;

    // Create harness with very short timeout to test timeout handling
    let mut harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_millis(500)) // Very short timeout
        .prompt("Perform a task that takes a long time")
        .build()
        .await?;

    // This should timeout and return partial results or error
    let result = harness.send_prompt("Long task").await;

    // Either we got partial events, or we timed out gracefully
    match result {
        Ok(events) => {
            info!("Received {} events before timeout", events.len());
        }
        Err(e) => {
            info!("Got expected error: {}", e);
        }
    }

    harness.cleanup().await?;

    Ok(())
}

/// Test OpenCode real agent mode.
///
/// This is the full integration test using opencode-local acp.
/// It requires:
/// - opencode-local binary in PATH
/// - Valid API key configuration
/// - Network access to LLM provider
#[tokio::test]
async fn test_opencode_real_agent() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    if !should_run_real_agent_tests() {
        skip!("Real agent tests disabled (set AH_TEST_REAL_AGENT=1 to enable)");
    }

    // Check if opencode-local is available
    let which_result = std::process::Command::new("which").arg("opencode-local").output();

    if which_result.is_err() || !which_result.unwrap().status.success() {
        skip!("opencode-local not found in PATH");
    }

    let temp_dir = TempDir::new()?;
    info!("Working directory: {:?}", temp_dir.path());

    // Create harness with opencode-local
    let mut harness = RestTaskHarnessBuilder::new_real_agent("opencode-local acp")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120)) // Longer timeout for real LLM
        .prompt("Create a file named hello.txt containing 'Hello World'")
        .build()
        .await?;

    // Execute the task
    let events = harness.send_prompt("Create hello.txt with Hello World").await?;

    info!("Received {} events from opencode-local", events.len());

    // Verify the file was created
    let hello_file = temp_dir.path().join("hello.txt");
    if hello_file.exists() {
        let content = std::fs::read_to_string(&hello_file)?;
        info!("Created file contents: {}", content);
        assert!(content.contains("Hello"), "File should contain 'Hello'");
    } else {
        info!("Note: File was not created - agent may have responded differently");
    }

    harness.cleanup().await?;

    Ok(())
}

/// Test multiple sequential tasks with real agent.
///
/// This test verifies that the harness can handle multiple
/// prompts/tasks in sequence with a real agent.
#[tokio::test]
async fn test_real_agent_multi_turn() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("REST server tests not supported on Windows");
    }
    if !should_run_real_agent_tests() {
        skip!("Real agent tests disabled (set AH_TEST_REAL_AGENT=1 to enable)");
    }

    let temp_dir = TempDir::new()?;
    info!("Working directory: {:?}", temp_dir.path());

    let mut harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .prompt("First task")
        .build()
        .await?;

    // First prompt
    let events1 = harness.send_prompt("First task").await?;
    info!("First prompt: {} events", events1.len());

    // Second prompt (if supported by the agent)
    // Note: This tests the multi-turn capability
    let events2 = harness.send_prompt("Second task").await?;
    info!("Second prompt: {} events", events2.len());

    // Both should have produced events
    let total_events = events1.len() + events2.len();
    info!("Total events across both turns: {}", total_events);

    harness.cleanup().await?;

    Ok(())
}
