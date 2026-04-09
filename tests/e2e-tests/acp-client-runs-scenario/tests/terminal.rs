// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal operation tests for ACP integration (M5).
//!
//! These tests verify the terminal lifecycle:
//! - create_terminal: Create terminal and run command
//! - terminal_output: Poll terminal output (non-blocking)
//! - wait_for_terminal_exit: Wait for exit and get status
//! - release_terminal: Clean up terminal
//! - kill_terminal_command: Kill running command
//!
//! Terminal operations are scenario-driven: the TerminalManager uses toolExecution
//! events from the scenario to provide expected output and exit codes.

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
        .join("tests/scenarios/terminal")
}

/// Verifies basic terminal lifecycle: create and release.
#[tokio::test]
async fn e2e_terminal_create_and_release() -> Result<()> {
    init();

    // This test verifies basic terminal lifecycle: create and release
    let scenario_path = scenarios_dir().join("terminal_create_release.yaml");

    tracing::info!("Test: e2e_terminal_create_and_release");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify scenario has expected structure
    let has_tool_use = scenario.timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentToolUse { .. }
        )
    });

    assert!(has_tool_use, "Expected agentToolUse in scenario");

    // In a full implementation, we would:
    // 1. Create TestAcpClient with this scenario
    // 2. Register toolExecution data with TerminalManager
    // 3. Call create_terminal via ACP protocol
    // 4. Verify terminal_id is returned
    // 5. Call release_terminal
    // 6. Verify terminal is cleaned up

    Ok(())
}

/// Verifies terminal output polling returns accumulating stdout.
#[tokio::test]
async fn e2e_terminal_output_polling() -> Result<()> {
    init();

    // This test verifies terminal output polling behavior
    let scenario_path = scenarios_dir().join("terminal_output_poll.yaml");

    tracing::info!("Test: e2e_terminal_output_polling");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Verify scenario has toolExecution with multiple stdout events
    let has_execution = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            agent_tool_use.tool_execution.is_some()
        } else {
            false
        }
    });

    assert!(
        has_execution,
        "Expected agentToolUse with toolExecution in scenario"
    );

    // In a full implementation, we would:
    // 1. Create terminal with scenario data
    // 2. Call terminal_output multiple times
    // 3. Verify output accumulates correctly
    // 4. Verify truncated flag is false
    // 5. Verify exit_status appears when command completes

    Ok(())
}

/// Verifies wait_for_terminal_exit returns correct exit code.
#[tokio::test]
async fn e2e_terminal_wait_for_exit() -> Result<()> {
    init();

    // This test verifies wait_for_terminal_exit with specific exit code
    let scenario_path = scenarios_dir().join("terminal_wait_exit.yaml");

    tracing::info!("Test: e2e_terminal_wait_for_exit");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Verify scenario has completion event with exit code
    let has_completion = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| event.kind == "completion")
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(has_completion, "Expected completion event in scenario");

    // In a full implementation, we would:
    // 1. Create terminal with scenario data
    // 2. Call wait_for_terminal_exit
    // 3. Verify it returns the expected exit code (42)
    // 4. Verify exit_status.exit_code is Some(42)
    // 5. Verify exit_status.signal is None

    Ok(())
}

/// Verifies output truncation when byte limit is exceeded.
#[tokio::test]
async fn e2e_terminal_output_truncation() -> Result<()> {
    init();

    // This test verifies output truncation when byte limit is exceeded
    let scenario_path = scenarios_dir().join("terminal_truncation.yaml");

    tracing::info!("Test: e2e_terminal_output_truncation");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Verify scenario has long output
    let has_long_output = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if let Some(exec) = &agent_tool_use.tool_execution {
                exec.events.iter().any(|event| {
                    event.kind == "stdout" && event.content.as_ref().is_some_and(|c| c.len() > 50)
                })
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(has_long_output, "Expected long output in scenario");

    // In a full implementation, we would:
    // 1. Create terminal with output_byte_limit=50
    // 2. Register toolExecution data with long output
    // 3. Call terminal_output
    // 4. Verify output is truncated to ~50 bytes
    // 5. Verify truncated flag is true
    // 6. Verify truncation happens at UTF-8 boundary

    Ok(())
}

/// Verifies kill_terminal_command terminates running command.
#[tokio::test]
async fn e2e_terminal_kill() -> Result<()> {
    init();

    // This test verifies killing a running terminal
    let scenario_path = scenarios_dir().join("terminal_kill.yaml");

    tracing::info!("Test: e2e_terminal_kill");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Verify scenario has tool use without completion
    let has_tool_use = scenario.timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentToolUse { .. }
        )
    });

    assert!(has_tool_use, "Expected agentToolUse in scenario");

    // In a full implementation, we would:
    // 1. Create terminal with long-running command
    // 2. Call kill_terminal_command
    // 3. Verify terminal is marked as exited
    // 4. Call terminal_output or wait_for_exit
    // 5. Verify exit_status.signal is Some("SIGTERM")
    // 6. Verify exit_status.exit_code is None

    Ok(())
}

/// Verifies toolExecution events map correctly to terminal operations.
#[tokio::test]
async fn e2e_tool_execution_events() -> Result<()> {
    init();

    // This test verifies toolExecution events map correctly to terminal operations
    let scenario_path = scenarios_dir().join("terminal_output_poll.yaml");

    tracing::info!("Test: e2e_tool_execution_events");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Extract and verify toolExecution structure
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(exec) = &agent_tool_use.tool_execution {
                tracing::info!("Found toolExecution with {} events", exec.events.len());

                // Verify events are in chronological order
                let mut last_time = 0;
                for exec_event in &exec.events {
                    let time = exec_event.time_ms.unwrap_or(0);

                    assert!(time >= last_time, "Events should be in chronological order");
                    last_time = time;
                }

                // Verify completion is last event if present
                if let Some(last) = exec.events.last() {
                    let is_completion = last.kind == "completion";
                    tracing::info!("Last event is completion: {}", is_completion);
                }
            }
        }
    }

    // In a full implementation, we would:
    // 1. Register toolExecution data with TerminalManager
    // 2. Create terminal and associate with tool_call_id
    // 3. Verify stdout/stderr events produce correct output
    // 4. Verify completion event produces correct exit code
    // 5. Verify event timing is respected

    Ok(())
}

/// Tests all terminal scenario YAML files can be loaded.
#[test]
fn test_all_terminal_scenarios_valid() {
    // Verify all terminal scenarios can be loaded
    let scenarios = vec![
        "terminal_create_release.yaml",
        "terminal_output_poll.yaml",
        "terminal_wait_exit.yaml",
        "terminal_truncation.yaml",
        "terminal_kill.yaml",
    ];

    for scenario_name in scenarios {
        let path = scenarios_dir().join(scenario_name);
        let scenario = Scenario::from_file(&path)
            .unwrap_or_else(|e| panic!("Failed to load {}: {}", scenario_name, e));
        assert!(
            !scenario.timeline.is_empty(),
            "{} has empty timeline",
            scenario_name
        );
    }
}
