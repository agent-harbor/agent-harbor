// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4: Tool Execution Verification Tests for RestTaskHarness
//!
//! These tests verify that actual tool execution works through the REST->ACP pipeline.
//! Unlike previous tests that only verify event generation, these tests assert on:
//! - REAL filesystem side-effects (files created, modified, or read)
//! - Tool execution events (ToolUse, ToolResult, FileEdit, FileRead)
//! - Correct content being passed through the pipeline
//!
//! # Test Scenarios
//!
//! 1. **File Read Test**: Pre-create a file, have agent read it, verify content is returned
//! 2. **File Write Test**: Have agent write a file, verify it exists on filesystem
//! 3. **Terminal Execution Test**: Have agent run command, verify output and side-effects
//!
//! # Architecture
//!
//! The tests use RestTaskHarness which:
//! - Spawns a local REST server with ACP support
//! - Launches mock-agent configured with the scenario file
//! - Collects events via SSE streaming
//! - Converts SessionEvent to TestEvent for assertions
//!
//! # Requirements
//!
//! - mock-agent binary must be available in PATH (workspace test runner builds it)
//!
//! NOTE: An earlier draft of this file documented these tests as ignored
//! pending a session-centric API rewrite of `RestTaskHarness`. That blocker
//! is gone — `RestTaskHarness` now drives the task via `create_task` and
//! collects events through the task-manager broadcast channel, which is
//! sufficient for the assertions below. The tests run in the regular
//! `cargo nextest run` set.

use acp_client_runs_scenario::rest_task_harness::RestTaskHarnessBuilder;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use anyhow::{Context, Result};
use ci_skip_tracker::{skip_if_binary_unavailable, skip_if_path_missing};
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

/// M4 Test 1: File Read Execution Verification
///
/// This test verifies that the RestTaskHarness correctly executes file read operations:
/// 1. Pre-creates a test file with known content
/// 2. Runs a scenario that reads the file via the agent
/// 3. Verifies FileRead event is emitted
/// 4. Verifies the correct content was returned (via ToolResult event)
///
/// # Real Side-Effect Verification
///
/// The test creates an actual file on the filesystem BEFORE the scenario runs,
/// then verifies that the agent was able to read the correct content from it.
#[tokio::test]
#[serial]
async fn test_rest_harness_file_read_execution() -> Result<()> {
    init_logging();
    info!("Test: test_rest_harness_file_read_execution (M4)");

    // Check if mock-agent is available
    skip_if_binary_unavailable!("mock-agent", "M4 tests require mock-agent");

    // Get scenario file
    let scenario_path = scenarios_dir().join("e2e").join("tool_execution_file_read.yaml");
    skip_if_path_missing!(&scenario_path, "Scenario file");
    info!("Using scenario: {}", scenario_path.display());

    // Create temporary working directory
    let temp_dir = TempDir::new().context("Failed to create temp dir")?;
    let working_dir = temp_dir.path();
    info!("Test working directory: {}", working_dir.display());

    // Pre-create the test file with known content
    // This is the REAL side-effect setup - the agent will read this actual file
    let test_file_content = "Test content for file read verification";
    let test_file_path = working_dir.join("test-input.txt");
    std::fs::write(&test_file_path, test_file_content)
        .context("Failed to create test input file")?;
    info!(
        "Created test file: {} with content: {:?}",
        test_file_path.display(),
        test_file_content
    );

    // Verify the file exists before running the test
    assert!(
        test_file_path.exists(),
        "Test file should exist before scenario execution"
    );

    // Create and configure harness
    let mut harness = RestTaskHarnessBuilder::new(scenario_path)
        .working_dir(working_dir.to_path_buf())
        .timeout(Duration::from_secs(60))
        // `.model("")` for the same reason as the write and terminal tests
        // below: an unset model makes the launch pass `--model test-model`,
        // which `AcpScenarioPlaybackAgent` rejects with `-32601`, which
        // `ah acp client` treats as fatal for an EXPLICIT model. The session
        // then ends `failed` before a scripted step plays, and the assertions
        // below — which were conditional until this change — passed on the
        // handful of status events a dead session still emits. See
        // `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`.
        .model("")
        .build()
        .await
        .context("Failed to build harness")?;

    info!("RestTaskHarness created successfully");

    // Send prompt and collect events
    let prompt = "Read the test-input.txt file and tell me what it contains";
    info!("Sending prompt: {}", prompt);
    let events = harness.send_prompt(prompt).await?;

    info!("Collected {} events", events.len());

    // Log all events for debugging
    for (i, event) in events.iter().enumerate() {
        info!("Event {}: {:?}", i, event.event_type());
    }

    // Verify: Check for FileRead event
    let file_read_events: Vec<_> =
        events.iter().filter(|e| matches!(e, TestEvent::FileRead { .. })).collect();

    info!("Found {} FileRead events", file_read_events.len());

    // Verify: Check for ToolUse event with Read tool
    let tool_use_events: Vec<_> = events
        .iter()
        .filter(|e| {
            if let TestEvent::ToolUse { name, .. } = e {
                name == "Read" || name == "read_file" || name.to_lowercase().contains("read")
            } else {
                false
            }
        })
        .collect();

    info!("Found {} ToolUse events for read", tool_use_events.len());

    // Verify: Check for ToolResult event that contains the expected content
    let tool_result_events: Vec<_> = events
        .iter()
        .filter(|e| {
            if let TestEvent::ToolResult { output, .. } = e {
                output.contains(test_file_content)
            } else {
                false
            }
        })
        .collect();

    info!(
        "Found {} ToolResult events with expected content",
        tool_result_events.len()
    );

    // Assertions. These are deliberately UNCONDITIONAL.
    //
    // Steps 3 and 4 of this test's doc comment ("Verifies FileRead event is
    // emitted", "Verifies the correct content was returned") used to sit
    // inside `if !file_read_events.is_empty()`, so the test asserted only
    // `!events.is_empty()` — which a session that died at `session/set_model`
    // satisfied with its status events alone. A check guarded by the very
    // condition it is checking is not a check; the same shape is what let
    // `tool_execution_file_write.yaml`'s mis-keyed destination survive. See
    // `issues/2026-10-31-writefile-fixtures-name-file-path-and-the-m4-artifact-assertion-is-conditional.org`.
    assert!(
        !events.is_empty(),
        "Should have received at least one event from the scenario"
    );

    assert!(
        !file_read_events.is_empty(),
        "scenario {} declares an agentFileReads of test-input.txt, so the \
         session must emit a FileRead event; {} events arrived in total and \
         none was a FileRead. An event count is not evidence the read \
         happened.",
        "tests/scenarios/e2e/tool_execution_file_read.yaml",
        events.len(),
    );

    // `let ... else`, not `if let`: the vector is filtered to `FileRead`, so the
    // pattern always matches -- but an `if let` around an assertion can skip it
    // silently, and that is the shape this test file exists to stop having.
    let TestEvent::FileRead { path, .. } = file_read_events[0] else {
        panic!(
            "file_read_events is filtered to FileRead, so its first element must \
             be one; got {:?}",
            file_read_events[0]
        );
    };
    assert!(
        path.contains("test-input.txt"),
        "FileRead event should reference test-input.txt, got: {}",
        path
    );

    // The scenario's `readFile` step scripts the real file's content as its
    // result, so a ToolResult carrying that content is what proves the read
    // reached the client rather than only the event tap.
    assert!(
        !tool_result_events.is_empty(),
        "no ToolResult event carried the pre-created file's content {:?}; \
         {} events arrived in total, {} of them read-shaped ToolUse events, \
         which is NOT evidence the content was returned.",
        test_file_content,
        events.len(),
        tool_use_events.len(),
    );

    // Cleanup
    harness.cleanup().await.context("Failed to cleanup")?;

    info!("Test test_rest_harness_file_read_execution completed successfully");
    Ok(())
}

/// M4 Test 2: File Write Execution Verification
///
/// This test verifies that the RestTaskHarness correctly executes file write operations:
/// 1. Runs a scenario that writes a file via the agent
/// 2. Verifies FileEdit event is emitted
/// 3. Verifies the file is ACTUALLY created on the filesystem
/// 4. Verifies the file contents match the expected content
///
/// # Real Side-Effect Verification
///
/// This is the key M4 requirement: the test asserts on REAL filesystem state
/// after the scenario completes, not just on events.
#[tokio::test]
#[serial]
async fn test_rest_harness_file_write_execution() -> Result<()> {
    init_logging();
    info!("Test: test_rest_harness_file_write_execution (M4)");

    // Check if mock-agent is available
    skip_if_binary_unavailable!("mock-agent", "M4 tests require mock-agent");

    // Get scenario file
    let scenario_path = scenarios_dir().join("e2e").join("tool_execution_file_write.yaml");
    skip_if_path_missing!(&scenario_path, "Scenario file");
    info!("Using scenario: {}", scenario_path.display());

    // Create temporary working directory
    let temp_dir = TempDir::new().context("Failed to create temp dir")?;
    let working_dir = temp_dir.path();
    info!("Test working directory: {}", working_dir.display());

    // Expected file that will be created by the scenario
    let expected_file_path = working_dir.join("test-output.txt");
    let expected_content = "Hello from M4 test";

    // Verify the file does NOT exist before running the test
    assert!(
        !expected_file_path.exists(),
        "Output file should NOT exist before scenario execution"
    );

    // Create and configure harness
    let mut harness = RestTaskHarnessBuilder::new(scenario_path)
        .working_dir(working_dir.to_path_buf())
        .timeout(Duration::from_secs(60))
        // `.model("")` — an EMPTY model, not an unset one, and it is
        // load-bearing. An unset model falls through to
        // `model_for_acp_launch_command`, so the launch passes
        // `--model test-model`; that makes the model EXPLICIT, and
        // `ah acp client` treats a rejected explicit model as fatal.
        // `AcpScenarioPlaybackAgent` implements no `session/set_model`, so the
        // session ends `failed` with "ACP session/set_model rejected
        // test-model: Method not found (JSON-RPC code -32601)" before a single
        // scripted step plays — which is why the unconditional assertion below
        // first failed with 0 FileEdit and 0 ToolUse events. That is the open
        // defect
        // `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`,
        // and this is the remedy its Expected section gives a harness caller
        // ("the harnesses should stop naming a model the agent cannot
        // select"). `scenario_task_only_llm_mocked_m29.rs` already calls
        // `.model("")`; `wa5_admission_e2e.rs` adopts the same remedy through
        // the other surface, `"model": ""` in the agents payload its `agents()`
        // helper builds. An empty model emits no
        // `--model` argument (`normalize_model_id_for_launch`,
        // `crates/ah-core/src/agent_executor.rs`), leaving the model implicit
        // and the `-32601` tolerated. The model is not part of what M4
        // verifies, and the strict behaviour for an explicitly named model is
        // intended and stays.
        .model("")
        .build()
        .await
        .context("Failed to build harness")?;

    info!("RestTaskHarness created successfully");

    // Send prompt and collect events
    let prompt = "Create a file called test-output.txt with the content \"Hello from M4 test\"";
    info!("Sending prompt: {}", prompt);
    let events = harness.send_prompt(prompt).await?;

    info!("Collected {} events", events.len());

    // Log all events for debugging
    for (i, event) in events.iter().enumerate() {
        info!("Event {}: {:?}", i, event.event_type());
    }

    // Verify: Check for FileEdit event
    let file_edit_events: Vec<_> =
        events.iter().filter(|e| matches!(e, TestEvent::FileEdit { .. })).collect();

    info!("Found {} FileEdit events", file_edit_events.len());

    // Verify: Check for ToolUse event with Write tool
    let tool_use_events: Vec<_> = events
        .iter()
        .filter(|e| {
            if let TestEvent::ToolUse { name, .. } = e {
                name == "Write" || name == "write_file" || name.to_lowercase().contains("write")
            } else {
                false
            }
        })
        .collect();

    info!("Found {} ToolUse events for write", tool_use_events.len());

    // Assertions on events
    assert!(
        !events.is_empty(),
        "Should have received at least one event from the scenario"
    );

    // CRITICAL M4 ASSERTION: Verify REAL filesystem side-effect.
    //
    // This assertion is deliberately UNCONDITIONAL. It used to be the body of
    // an `if expected_file_path.exists()` whose `else` branch logged the
    // absence as "expected ... in simulation mode", so the one test that
    // exists to prove the write lands passed whether it landed or not — which
    // is how `tool_execution_file_write.yaml` spelling the destination key
    // `file_path` (a key `mock-agent` did not read) survived. See
    // `issues/2026-10-31-writefile-fixtures-name-file-path-and-the-m4-artifact-assertion-is-conditional.org`.
    assert!(
        expected_file_path.exists(),
        "CRITICAL M4: scenario {} declares a writeFile of {:?}, but no file \
         exists at {} after the scenario ran. {} FileEdit and {} write ToolUse \
         events were observed, which is NOT evidence the write landed: a \
         writeFile whose destination mock-agent cannot resolve still appears \
         in the event stream.",
        "tests/scenarios/e2e/tool_execution_file_write.yaml",
        expected_content,
        expected_file_path.display(),
        file_edit_events.len(),
        tool_use_events.len(),
    );

    info!(
        "SUCCESS: Output file was created at {}",
        expected_file_path.display()
    );

    // Read and verify the content
    let actual_content =
        std::fs::read_to_string(&expected_file_path).context("Failed to read output file")?;

    info!("File content: {:?}", actual_content);

    // Verify content matches expected
    assert_eq!(
        actual_content.trim(),
        expected_content,
        "File content should match expected content"
    );

    info!("SUCCESS: File content matches expected value");

    // Cleanup
    harness.cleanup().await.context("Failed to cleanup")?;

    info!("Test test_rest_harness_file_write_execution completed successfully");
    Ok(())
}

/// M4 Test 3: Terminal Execution Verification
///
/// This test verifies that the RestTaskHarness correctly executes terminal commands:
/// 1. Runs a scenario that executes a shell command via the agent
/// 2. Verifies ToolUse/ToolResult events are emitted for the terminal command
/// 3. Verifies the command's side-effects (file created by echo > file)
///
/// # Real Side-Effect Verification
///
/// The test uses `echo "hello" > file.txt` as the command, then verifies
/// that the file was actually created and contains the expected content.
#[tokio::test]
#[serial]
async fn test_rest_harness_terminal_execution() -> Result<()> {
    init_logging();
    info!("Test: test_rest_harness_terminal_execution (M4)");

    // Check if mock-agent is available
    skip_if_binary_unavailable!("mock-agent", "M4 tests require mock-agent");

    // Get scenario file
    let scenario_path = scenarios_dir().join("e2e").join("tool_execution_terminal.yaml");
    skip_if_path_missing!(&scenario_path, "Scenario file");
    info!("Using scenario: {}", scenario_path.display());

    // Create temporary working directory
    let temp_dir = TempDir::new().context("Failed to create temp dir")?;
    let working_dir = temp_dir.path();
    info!("Test working directory: {}", working_dir.display());

    // Expected file that will be created by the terminal command
    let expected_file_path = working_dir.join("terminal-output.txt");

    // Verify the file does NOT exist before running the test
    assert!(
        !expected_file_path.exists(),
        "Output file should NOT exist before scenario execution"
    );

    // Create and configure harness
    let mut harness = RestTaskHarnessBuilder::new(scenario_path)
        .working_dir(working_dir.to_path_buf())
        .timeout(Duration::from_secs(60))
        // `.model("")` — an EMPTY model, not an unset one, and it is
        // load-bearing. An unset model falls through to
        // `model_for_acp_launch_command`, so the launch passes
        // `--model test-model`; that makes the model EXPLICIT, and
        // `ah acp client` treats a rejected explicit model as fatal.
        // `AcpScenarioPlaybackAgent` implements no `session/set_model`, so the
        // session ends `failed` with "ACP session/set_model rejected
        // test-model: Method not found (JSON-RPC code -32601)" before a single
        // scripted step plays — which is why the unconditional assertion below
        // first failed with 0 FileEdit and 0 ToolUse events. That is the open
        // defect
        // `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`,
        // and this is the remedy its Expected section gives a harness caller
        // ("the harnesses should stop naming a model the agent cannot
        // select"). `scenario_task_only_llm_mocked_m29.rs` already calls
        // `.model("")`; `wa5_admission_e2e.rs` adopts the same remedy through
        // the other surface, `"model": ""` in the agents payload its `agents()`
        // helper builds. An empty model emits no
        // `--model` argument (`normalize_model_id_for_launch`,
        // `crates/ah-core/src/agent_executor.rs`), leaving the model implicit
        // and the `-32601` tolerated. The model is not part of what M4
        // verifies, and the strict behaviour for an explicitly named model is
        // intended and stays.
        .model("")
        .build()
        .await
        .context("Failed to build harness")?;

    info!("RestTaskHarness created successfully");

    // Send prompt and collect events
    let prompt = "Run echo command to print hello and redirect to terminal-output.txt";
    info!("Sending prompt: {}", prompt);
    let events = harness.send_prompt(prompt).await?;

    info!("Collected {} events", events.len());

    // Log all events for debugging
    for (i, event) in events.iter().enumerate() {
        info!("Event {}: {:?}", i, event.event_type());
    }

    // Verify: Check for ToolUse event with Bash/terminal tool
    let tool_use_events: Vec<_> = events
        .iter()
        .filter(|e| {
            if let TestEvent::ToolUse { name, .. } = e {
                name == "Bash"
                    || name == "terminal"
                    || name.to_lowercase().contains("bash")
                    || name.to_lowercase().contains("terminal")
            } else {
                false
            }
        })
        .collect();

    info!(
        "Found {} ToolUse events for terminal/bash",
        tool_use_events.len()
    );

    // Verify: Check for ToolResult events
    let tool_result_events: Vec<_> =
        events.iter().filter(|e| matches!(e, TestEvent::ToolResult { .. })).collect();

    info!("Found {} ToolResult events", tool_result_events.len());

    // Assertions on events
    assert!(
        !events.is_empty(),
        "Should have received at least one event from the scenario"
    );

    // CRITICAL M4 ASSERTION: Verify REAL filesystem side-effect from terminal
    // command. Unconditional for the same reason as the file-write test above:
    // the `if expected_file_path.exists()` guard this replaces meant a runCmd
    // whose command `mock-agent` could not resolve (it reads `args.cmd`, and
    // the fixture spelled the key `command`) still passed the test.
    assert!(
        expected_file_path.exists(),
        "CRITICAL M4: scenario {} declares a runCmd that redirects into {:?}, \
         but no file exists at {} after the scenario ran. {} terminal ToolUse \
         and {} ToolResult events were observed, which is NOT evidence the \
         command ran: a runCmd whose command mock-agent cannot resolve is \
         dispatched as an empty command and still appears in the event stream.",
        "tests/scenarios/e2e/tool_execution_terminal.yaml",
        "terminal-output.txt",
        expected_file_path.display(),
        tool_use_events.len(),
        tool_result_events.len(),
    );

    info!(
        "SUCCESS: Output file was created by terminal command at {}",
        expected_file_path.display()
    );

    // Read and verify the content
    let actual_content =
        std::fs::read_to_string(&expected_file_path).context("Failed to read output file")?;

    info!("File content: {:?}", actual_content);

    // Verify content matches expected (allow for variations in whitespace/newlines)
    assert!(
        actual_content.trim().contains("hello"),
        "File should contain 'hello', got: {:?}",
        actual_content
    );

    info!("SUCCESS: Terminal command produced expected output");

    // Cleanup
    harness.cleanup().await.context("Failed to cleanup")?;

    info!("Test test_rest_harness_terminal_execution completed successfully");
    Ok(())
}

/// M4 Test 4: Event Content Verification
///
/// This test focuses on verifying that the event content is correctly
/// propagated through the REST->ACP pipeline, without requiring real
/// filesystem side-effects. This provides a lower bar for verification
/// that the pipeline is working.
#[tokio::test]
#[serial]
async fn test_rest_harness_event_content() -> Result<()> {
    init_logging();
    info!("Test: test_rest_harness_event_content (M4)");

    // Check if mock-agent is available
    skip_if_binary_unavailable!("mock-agent", "M4 tests require mock-agent");

    // Get scenario file - use simple_text as it should always work
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
    skip_if_path_missing!(&scenario_path, "Scenario file");
    info!("Using scenario: {}", scenario_path.display());

    // Create temporary working directory
    let temp_dir = TempDir::new().context("Failed to create temp dir")?;
    let working_dir = temp_dir.path();
    info!("Test working directory: {}", working_dir.display());

    // Create and configure harness
    let mut harness = RestTaskHarnessBuilder::new(scenario_path)
        .working_dir(working_dir.to_path_buf())
        .timeout(Duration::from_secs(60))
        // `.model("")` for the same reason as the other three tests in this
        // file: an unset model makes the launch pass `--model test-model`,
        // `AcpScenarioPlaybackAgent` answers `-32601`, and `ah acp client`
        // treats that as fatal for an explicitly named model. This test exists
        // to prove the scripted assistant text propagates REST -> ACP, which a
        // session that dies before the prompt cannot show. See
        // `issues/2026-10-17-mock-agent-rejects-set-model-so-test-model-harnesses-fail-at-startup.org`.
        .model("")
        .build()
        .await
        .context("Failed to build harness")?;

    info!("RestTaskHarness created successfully");

    // Send prompt and collect events
    let prompt = "Say hello";
    info!("Sending prompt: {}", prompt);
    let events = harness.send_prompt(prompt).await?;

    info!("Collected {} events", events.len());

    // Log all events for debugging
    for (i, event) in events.iter().enumerate() {
        match event {
            TestEvent::Text { content, .. } => {
                info!("Event {}: Text - {:?}", i, content);
            }
            TestEvent::ToolUse { name, args, .. } => {
                info!("Event {}: ToolUse - {} with args {:?}", i, name, args);
            }
            TestEvent::ToolResult { name, output, .. } => {
                info!(
                    "Event {}: ToolResult - {} with output {:?}",
                    i, name, output
                );
            }
            TestEvent::Status { state, .. } => {
                info!("Event {}: Status - {:?}", i, state);
            }
            _ => {
                info!("Event {}: {:?}", i, event.event_type());
            }
        }
    }

    // Verify we got events
    assert!(
        !events.is_empty(),
        "Should have received at least one event from the scenario"
    );

    // Check for text events (simple_text scenario should produce text)
    let text_events: Vec<_> =
        events.iter().filter(|e| matches!(e, TestEvent::Text { .. })).collect();

    info!("Found {} Text events", text_events.len());

    // Check for status events
    let status_events: Vec<_> =
        events.iter().filter(|e| matches!(e, TestEvent::Status { .. })).collect();

    info!("Found {} Status events", status_events.len());

    // This test's whole purpose is that event CONTENT propagates REST -> ACP,
    // so it asserts on the content rather than only counting events.
    // `!events.is_empty()` alone was satisfied by the status events a session
    // that died at `session/set_model` still emitted, which made this test
    // vacuous in both halves: it never reached the scripted text, and it never
    // required it. `simple_text.yaml` scripts exactly one assistant message.
    assert!(
        !text_events.is_empty(),
        "scenario {} scripts one assistant message, so the session must emit \
         a Text event; {} events arrived in total, {} of them Status events, \
         and none was Text.",
        "tests/scenarios/e2e/simple_text.yaml",
        events.len(),
        status_events.len(),
    );

    const SCRIPTED_TEXT: &str = "Hello! How can I help you today?";
    let scripted_text_seen = text_events.iter().any(
        |event| matches!(event, TestEvent::Text { content, .. } if content.contains(SCRIPTED_TEXT)),
    );
    assert!(
        scripted_text_seen,
        "no Text event carried the assistant message {:?} scripted by {}; \
         the {} Text events that arrived were {:?}. Text events of the wrong \
         content do not show the pipeline propagated the scenario.",
        SCRIPTED_TEXT,
        "tests/scenarios/e2e/simple_text.yaml",
        text_events.len(),
        text_events,
    );

    // Cleanup
    harness.cleanup().await.context("Failed to cleanup")?;

    info!("Test test_rest_harness_event_content completed successfully");
    Ok(())
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Verify that the M4 scenario files exist
    #[tokio::test]
    async fn test_m4_scenarios_exist() {
        let scenarios = [
            "tool_execution_file_read.yaml",
            "tool_execution_file_write.yaml",
            "tool_execution_terminal.yaml",
        ];

        for scenario_name in scenarios {
            let path = scenarios_dir().join("e2e").join(scenario_name);
            assert!(
                path.exists(),
                "M4 scenario file should exist: {}",
                path.display()
            );
        }
    }

    /// Test helper function scenarios_dir returns valid path
    #[test]
    fn test_scenarios_dir_valid() {
        let dir = scenarios_dir();
        assert!(dir.exists(), "Scenarios directory should exist");
        assert!(dir.is_dir(), "Scenarios path should be a directory");
    }
}
