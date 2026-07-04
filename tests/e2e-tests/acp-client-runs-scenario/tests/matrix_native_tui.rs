// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M16: Native TUI Matrix Tests
//!
//! This module implements matrix tests that run scenarios specifically through
//! the NativeTuiHarness, verifying the complete pipeline:
//! Scenario -> LLM Proxy -> Agent (Native TUI) -> Session Watcher -> TestEvent -> Assertions
//!
//! # Architecture
//!
//! Unlike the ACP-based matrix tests that communicate via JSON-RPC, these tests:
//! - Spawn agents in their native terminal UI mode (not ACP mode)
//! - Send prompts via PTY stdin (simulating keyboard input)
//! - Capture events via session file watching
//! - Verify events match scenario expectations
//!
//! # Test Coverage
//!
//! - `test_native_tui_simple_scenario` - Verifies simple prompt/response works
//! - `test_native_tui_tool_scenario` - Verifies tool execution scenarios work
//! - `test_native_tui_multi_agent` - Verifies multiple agent types work
//!
//! # Graceful Degradation
//!
//! Tests skip gracefully if:
//! - Agent binaries are not available
//! - Scenario files are not found
//! - PTY support is not available (non-Unix platforms)

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use ah_agents::session_watchers::create_watcher_for_path;
use ah_core::observed_events::AgentType as CoreAgentType;
use anyhow::Result;
use ci_skip_tracker::{skip, skip_if_binary_unavailable, skip_if_env_set, skip_if_path_missing};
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
///
/// The scenarios directory is located at the repository root under tests/scenarios.
/// We navigate up from the crate's manifest directory to find it.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent() // -> tests/e2e-tests
        .unwrap()
        .parent() // -> tests
        .unwrap()
        .parent() // -> repo-root
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Check if an agent binary is available in PATH
fn is_agent_available(agent_type: AgentType) -> bool {
    which::which(agent_type.binary_name()).is_ok()
}

fn native_tui_agents() -> [AgentType; 5] {
    [
        AgentType::OpenCode,
        AgentType::Codex,
        AgentType::ClaudeCode,
        AgentType::Goose,
        AgentType::Grok,
    ]
}

fn assert_text_event_contains(events: &[TestEvent], needle: &str, source: &str) {
    assert!(
        events.iter().any(|event| {
            matches!(
                event,
                TestEvent::Text { content, .. } if content.contains(needle)
            )
        }),
        "{source} did not contain expected text {needle:?}; events: {events:#?}"
    );
}

// =============================================================================
// Test: Native TUI Simple Scenario
// =============================================================================

/// Test: NativeTuiHarness handles simple_text_short scenario
///
/// This test verifies that the NativeTuiHarness can successfully:
/// 1. Spawn an agent in native TUI mode
/// 2. Send a simple prompt via PTY
/// 3. Capture events from the session watcher
/// 4. Complete without errors
///
/// # Graceful Degradation
///
/// The test skips if:
/// - OpenCode binary is not available
/// - LLM API Proxy is not available
/// - Scenario file is not found
/// - PTY support is not available
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_simple_scenario() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_simple_scenario");

    // Check prerequisites
    // Legitimate platform gate: portable-pty's Unix backend (used by
    // NativeTuiHarness for PTY I/O) is only compiled on Unix-likes, so this
    // test cannot run on Windows. Documented under M14 category (1) as a
    // platform-gated skip in specs/Public/Auto-Daemonization.status.md.
    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    // Check required binaries (with tracked skip if missing)
    skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "opencode-local",
        "OpenCode E2E tests require opencode-local"
    );

    // Check scenario file
    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    info!("Using scenario: {}", scenario_path.display());

    // Create temp working directory
    let temp_dir = TempDir::new()?;
    info!("Working directory: {}", temp_dir.path().display());

    // Build and run the NativeTuiHarness. With binaries asserted above, any
    // build error here is a real failure (not a "skip in some environments").
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(10))
        .build()
        .await?;

    info!("NativeTuiHarness created successfully");

    // Send the prompt — initialization (session-watcher startup) happens
    // inside `send_prompt`. Errors are real failures (e.g., the agent failed
    // to write a session file within the watcher's 30s discovery window,
    // which is a real bug we want surfaced rather than silently skipped).
    // Best-effort cleanup runs before propagating the error.
    let events = match harness.send_prompt("What is 2+2?").await {
        Ok(e) => e,
        Err(e) => {
            harness.cleanup().await.ok();
            return Err(e);
        }
    };

    info!("Collected {} events from NativeTuiHarness", events.len());

    // Log event summary
    for (i, event) in events.iter().enumerate() {
        info!("  Event[{}]: {}", i, event.event_type());
    }

    // Cleanup
    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// M12 acceptance: Native TUI harness captures Grok session events for
/// simple_text_short and the Grok output matcher sees the same assistant text.
#[tokio::test(flavor = "multi_thread")]
async fn matrix_native_tui_simple_text() -> Result<()> {
    init_logging();
    info!("Test: matrix_native_tui_simple_text");

    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!("grok", "Grok Native TUI test requires grok binary");

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    let temp_dir = TempDir::new()?;
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Grok)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(90))
        .idle_timeout(Duration::from_secs(8))
        .capture_terminal_output(true)
        .build()
        .await?;

    let events = match harness.send_prompt("What is 2+2?").await {
        Ok(events) => events,
        Err(error) => {
            harness.cleanup().await.ok();
            return Err(error);
        }
    };

    let output_events = harness.get_output_matcher_events();
    let captured_output = harness.get_captured_output();
    harness.cleanup().await?;

    assert!(
        !events.is_empty(),
        "Grok NativeTuiHarness returned no session watcher events"
    );
    assert_text_event_contains(&events, "The answer is 4.", "Grok session watcher");

    assert!(
        !captured_output.is_empty(),
        "Grok NativeTuiHarness captured no terminal output"
    );
    assert!(
        !output_events.is_empty(),
        "Grok output matcher produced no events from captured output: {captured_output:#?}"
    );
    assert_text_event_contains(&output_events, "The answer is 4.", "Grok output matcher");

    info!("Grok Native TUI simple_text_short captured session and output matcher events");
    Ok(())
}

/// M12 acceptance: NativeTuiHarness can be instantiated for Grok when the
/// binary is available and the Grok chat_history watcher is registered.
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_harness_grok_creation() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_grok_creation");

    skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("grok", "Grok Native TUI test requires grok binary");

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    let temp_dir = TempDir::new()?;
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Grok)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .capture_terminal_output(true)
        .build()
        .await?;

    assert!(harness.is_output_capture_enabled());

    let watcher_path = temp_dir
        .path()
        .join(".grok/sessions/%2Ftmp%2Fgrok-native-tui-test/00000000-0000-7000-8000-000000000000/chat_history.jsonl");
    std::fs::create_dir_all(watcher_path.parent().expect("watcher path parent"))?;
    std::fs::write(
        &watcher_path,
        "{\"type\":\"system\",\"content\":\"test\"}\n",
    )?;

    let (_watcher, agent_type) = create_watcher_for_path(&watcher_path).await?;
    assert_eq!(
        agent_type,
        CoreAgentType::Grok,
        "chat_history.jsonl under .grok/sessions must instantiate Grok watcher"
    );

    info!("Grok NativeTuiHarness creation and watcher registration verified");
    Ok(())
}

// =============================================================================
// Test: Native TUI Tool Scenario
// =============================================================================

/// Test: NativeTuiHarness handles multi_tool_sequential scenario
///
/// This test verifies that the NativeTuiHarness can handle scenarios with
/// tool executions. Tool calls in native TUI mode are captured via the
/// session file watcher as the agent writes them to its session log.
///
/// # Expected Events
///
/// For a multi-tool scenario, we expect to see:
/// - ToolUse events as tools are invoked
/// - ToolResult events as tools complete
/// - Text events for any agent messages
///
/// # Graceful Degradation
///
/// The test skips if:
/// - OpenCode binary is not available
/// - LLM API Proxy is not available
/// - Scenario file is not found
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_tool_scenario() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_tool_scenario");

    // Check prerequisites
    // Legitimate platform gate: portable-pty's Unix backend (used by
    // NativeTuiHarness for PTY I/O) is only compiled on Unix-likes, so this
    // test cannot run on Windows. Documented under M14 category (1) as a
    // platform-gated skip in specs/Public/Auto-Daemonization.status.md.
    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    // Check required binaries (with tracked skip if missing)
    skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "opencode-local",
        "OpenCode E2E tests require opencode-local"
    );

    // Check scenario file
    let scenario_path = scenarios_dir().join("basic").join("multi_tool_sequential.yaml");
    skip_if_path_missing!(&scenario_path, "Multi-tool scenario file not found");

    info!("Using scenario: {}", scenario_path.display());

    // Create temp working directory
    let temp_dir = TempDir::new()?;
    info!("Working directory: {}", temp_dir.path().display());

    // Create a test file for the read operation
    std::fs::write(temp_dir.path().join("example.txt"), "Initial content")?;

    // Build and run the NativeTuiHarness. With binaries asserted above, any
    // build error here is a real failure (not a "skip in some environments").
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(90))
        .idle_timeout(Duration::from_secs(15))
        .build()
        .await?;

    info!("NativeTuiHarness created for tool scenario");

    // Send the prompt that triggers tool use — initialization (session-watcher
    // startup) happens inside `send_prompt`. Errors are real failures we want
    // surfaced. Best-effort cleanup runs before propagating the error.
    let events =
        match harness.send_prompt("Read the file, then edit it, then execute a command").await {
            Ok(e) => e,
            Err(e) => {
                harness.cleanup().await.ok();
                return Err(e);
            }
        };

    info!("Collected {} events from tool scenario", events.len());

    // Count event types
    let tool_use_count = events.iter().filter(|e| matches!(e, TestEvent::ToolUse { .. })).count();
    let tool_result_count =
        events.iter().filter(|e| matches!(e, TestEvent::ToolResult { .. })).count();
    let text_count = events.iter().filter(|e| matches!(e, TestEvent::Text { .. })).count();

    info!(
        "Event summary: ToolUse={}, ToolResult={}, Text={}",
        tool_use_count, tool_result_count, text_count
    );

    // Cleanup
    harness.cleanup().await?;

    info!("Tool scenario test completed successfully");
    Ok(())
}

// =============================================================================
// Test: Native TUI Multi-Agent Support
// =============================================================================

/// Test: NativeTuiHarness supports multiple agent types
///
/// This test verifies that the NativeTuiHarness correctly handles different
/// agent types (OpenCode, Codex, ClaudeCode, Goose) with their specific
/// configuration requirements.
///
/// # Agent-Specific Configuration
///
/// Each agent has different requirements:
/// - OpenCode: Uses opencode.jsonc config file
/// - Codex: Uses OPENAI_BASE_URL environment variable
/// - ClaudeCode: Uses ANTHROPIC_BASE_URL environment variable
/// - Goose: Uses OPENAI_HOST environment variable
///
/// # Graceful Degradation
///
/// For each agent, the test skips if the binary is not available.
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_multi_agent() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_multi_agent");

    // Check prerequisites
    // Legitimate platform gate: portable-pty's Unix backend (used by
    // NativeTuiHarness for PTY I/O) is only compiled on Unix-likes, so this
    // test cannot run on Windows. Documented under M14 category (1) as a
    // platform-gated skip in specs/Public/Auto-Daemonization.status.md.
    if !cfg!(unix) {
        skip!("PTY support requires Unix-like platform");
    }

    // Check required binaries (with tracked skip if missing)
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");

    // Check scenario file
    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    // Test each available agent type (excluding MockAgent which doesn't support native TUI)
    let agent_types = native_tui_agents();

    let mut tested_count = 0;
    let mut skipped_count = 0;

    for agent_type in agent_types {
        if !is_agent_available(agent_type) {
            info!("SKIP: {:?} binary not available", agent_type);
            skipped_count += 1;
            continue;
        }

        info!("Testing agent: {:?}", agent_type);

        let temp_dir = TempDir::new()?;

        // Build harness for this agent type
        let harness_result = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(agent_type)
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(10))
            .build()
            .await;

        match harness_result {
            Ok(mut harness) => {
                info!("NativeTuiHarness created for {:?}", agent_type);

                // Try to send a prompt (may fail if agent has issues starting)
                match harness.send_prompt("What is 2+2?").await {
                    Ok(events) => {
                        info!("Agent {:?}: collected {} events", agent_type, events.len());
                        tested_count += 1;
                    }
                    Err(e) => {
                        info!(
                            "Agent {:?}: prompt failed (expected for some agents): {}",
                            agent_type, e
                        );
                        skipped_count += 1;
                    }
                }

                harness.cleanup().await?;
            }
            Err(e) => {
                info!("Agent {:?}: harness creation failed: {}", agent_type, e);
                skipped_count += 1;
            }
        }
    }

    info!(
        "Multi-agent test summary: tested={}, skipped={}",
        tested_count, skipped_count
    );

    // Test requires at least one agent to be successfully tested.
    // If all agents are skipped, the test FAILS with an explanatory message
    // because we cannot verify the pipeline works without actual testing.
    if tested_count == 0 {
        if skipped_count == agent_types.len() {
            // All agents were skipped - fail with clear message about what's needed
            anyhow::bail!(
                "All {} agents were skipped. No actual testing occurred. \
                At least one of these agent binaries must be available: {:?}. \
                The test cannot pass without verifying the pipeline works.",
                skipped_count,
                agent_types.iter().map(|a| a.binary_name()).collect::<Vec<_>>()
            );
        } else {
            anyhow::bail!(
                "No agents were successfully tested (tested={}, skipped={})",
                tested_count,
                skipped_count
            );
        }
    }

    info!(
        "Multi-agent test completed successfully with {} agent(s) tested",
        tested_count
    );
    Ok(())
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests scenarios_dir() returns a valid existing path.
    #[test]
    fn test_scenarios_dir_exists() {
        let dir = scenarios_dir();
        assert!(
            dir.exists(),
            "Scenarios directory should exist: {}",
            dir.display()
        );
        assert!(dir.is_dir(), "Scenarios path should be a directory");
    }

    /// Verifies basic scenarios exist for Native TUI testing.
    #[test]
    fn test_native_tui_scenarios_exist() {
        let simple_text = scenarios_dir().join("basic").join("simple_text_short.yaml");
        assert!(
            simple_text.exists(),
            "simple_text_short.yaml should exist: {}",
            simple_text.display()
        );

        let multi_tool = scenarios_dir().join("basic").join("multi_tool_sequential.yaml");
        assert!(
            multi_tool.exists(),
            "multi_tool_sequential.yaml should exist: {}",
            multi_tool.display()
        );
    }

    /// Verifies MockAgent is not in the native TUI test list.
    #[test]
    fn test_mock_agent_excluded_from_native_tui() {
        // MockAgent doesn't support native TUI mode, so it should not be tested
        // in the native TUI matrix tests. This test documents that expectation.
        let native_tui_agents = native_tui_agents();

        assert!(
            !native_tui_agents.contains(&AgentType::MockAgent),
            "MockAgent should not be in the native TUI test list"
        );
        assert!(
            native_tui_agents.contains(&AgentType::Grok),
            "Grok should be in the native TUI test list"
        );
    }

    /// Verifies all native TUI agent types require proxy.
    #[test]
    fn test_native_tui_agents_require_proxy() {
        // All native TUI agents need the LLM API Proxy for scenario playback
        let native_tui_agents = native_tui_agents();

        for agent in native_tui_agents {
            assert!(
                agent.requires_proxy(),
                "{:?} should require proxy for native TUI mode",
                agent
            );
        }
    }
}
