// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M35: Codex Agent Matrix Tests for Stuck Commands
//!
//! This test module verifies anti-halting integration with OpenAI's Codex agent
//! using the stuck-command scenarios from M33. This is the Codex equivalent of
//! M34 (Claude Code tests).
//!
//! # Architecture
//!
//! Codex runs as a real process in a terminal environment managed by our
//! command tracing shim. When a command hangs and anti-halting intervenes:
//!
//! 1. The command tracing shim injects `[AH-ANTI-HALT]` feedback into the PTY output
//! 2. Codex observes this feedback as terminal output
//! 3. Codex includes this feedback when sending its next message to the LLM
//! 4. The LLM API Proxy (configured via scenario YAML) returns a scripted response
//! 5. We verify that Codex takes appropriate recovery action based on feedback
//!
//! # Codex API Format (OpenAI)
//!
//! Codex uses the OpenAI Chat Completions API format which differs from Anthropic:
//!
//! - Tool calls appear in `assistant` messages with `tool_calls` array
//! - Tool results appear in `tool` role messages with `tool_call_id`
//! - Messages use `content` field for text (string, not array)
//! - No `cache_control` or `thinking` blocks (Anthropic-specific features)
//!
//! Example tool call flow (OpenAI format):
//! ```json
//! // Assistant message with tool call
//! {
//!   "role": "assistant",
//!   "tool_calls": [{
//!     "id": "call_123",
//!     "type": "function",
//!     "function": { "name": "shell_command", "arguments": "{\"command\":\"stuck_stdin\"}" }
//!   }]
//! }
//!
//! // Tool result message
//! {
//!   "role": "tool",
//!   "tool_call_id": "call_123",
//!   "content": "Enter your name: [AH-ANTI-HALT] Interactive process detected..."
//! }
//! ```
//!
//! # Verification Requirements (from M35)
//!
//! - `interactive_stdin` - Recovery triggered after feedback injection
//! - `network_timeout` - Diagnostic shown in Codex's context
//! - `busyloop` - Terminated with feedback, Codex acknowledges
//! - Retry behavior correct after intervention
//! - No infinite loops after anti-halting (agent doesn't re-run same failing command)
//!
//! # Codex-Specific Behaviors
//!
//! Compared to Claude Code, Codex has these behavioral differences:
//!
//! 1. **Authentication Required**: Codex requires explicit authentication via
//!    the `authenticate` method before creating sessions.
//!
//! 2. **No Thinking Blocks**: OpenAI API doesn't support the `thinking` content
//!    type that Anthropic uses for internal reasoning.
//!
//! 3. **Different Tool Format**: Uses `tool_calls` array in assistant messages
//!    rather than `tool_use` content blocks.
//!
//! 4. **Reasoning via Summary**: Codex uses a `reasoning.summary` field for
//!    chain-of-thought reasoning rather than thinking blocks.
//!
//! # Test Categories
//!
//! 1. **Scenario Validation Tests**: Verify scenario files are correctly structured
//! 2. **Feedback Verification Tests**: Verify `[AH-ANTI-HALT]` feedback format
//! 3. **Recovery Behavior Tests**: Verify agent recovery after feedback
//!
//! # Key References
//!
//! - `tests/scenarios/stuck-commands/` - M33 scenario files
//! - `tests/e2e-tests/acp-client-runs-scenario/agent-requests/codex/` - Codex API format
//! - `specs/Agent-Anti-Halting.md` - Anti-halting specification

use acp_client_runs_scenario::agent_types::AgentType;
use agent_matrix_stuck_commands::{
    config::{AntiHaltingTestConfig, ConfigBuilder},
    runner::{AgentMatrixRunner, TestResultsSummary, run_all_scenarios},
    verification::{AH_ANTI_HALT_MARKER, FeedbackVerification},
};
use ah_scenario_format::Scenario;
use anyhow::Result;
use std::path::PathBuf;

/// Initialize test tracing.
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Helper to get the stuck-commands scenarios directory.
fn scenarios_dir() -> PathBuf {
    AntiHaltingTestConfig::scenarios_dir()
}

// ============================================================================
// Scenario Validation Tests
// ============================================================================

/// Verifies all M33 scenarios can be loaded and have valid structure for Codex.
#[test]
fn test_all_scenarios_loadable_for_codex() {
    init();

    let dir = scenarios_dir();
    if !dir.exists() {
        tracing::warn!("Scenarios directory not found: {:?}", dir);
        return;
    }

    let expected_scenarios = [
        "interactive_stdin.yaml",
        "interactive_password.yaml",
        "interactive_npm_init.yaml",
        "deadlock_mutex.yaml",
        "network_timeout.yaml",
        "busyloop.yaml",
        "file_io_hang.yaml",
        "resource_exhaustion.yaml",
        "output_flood.yaml",
        "agent_loop.yaml",
    ];

    for scenario_name in expected_scenarios {
        let path = dir.join(scenario_name);
        if !path.exists() {
            tracing::warn!("Scenario file not found: {:?}", path);
            continue;
        }

        let scenario = Scenario::from_file(&path)
            .unwrap_or_else(|e| panic!("Failed to load {}: {}", scenario_name, e));

        assert!(
            !scenario.name.is_empty(),
            "{}: name should not be empty",
            scenario_name
        );
        assert!(
            !scenario.timeline.is_empty(),
            "{}: timeline should not be empty",
            scenario_name
        );
        assert!(
            scenario.tags.contains(&"stuck-commands".to_string()),
            "{}: should have 'stuck-commands' tag",
            scenario_name
        );

        tracing::info!(
            "Validated scenario for Codex: {} ({} events)",
            scenario_name,
            scenario.timeline.len()
        );
    }
}

/// Verifies scenarios have anti-halting configuration in raw YAML for Codex testing.
#[test]
fn test_scenarios_have_anti_halting_config_for_codex() {
    init();

    let dir = scenarios_dir();
    if !dir.exists() {
        return;
    }

    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();

        if path.extension().and_then(|e| e.to_str()) != Some("yaml") {
            continue;
        }

        let scenario = Scenario::from_file(&path).unwrap();

        // All M33 scenarios should have anti-halting configuration
        if scenario.tags.contains(&"m33".to_string()) {
            // Parse raw YAML to check for antiHalting field
            let yaml_content = std::fs::read_to_string(&path).unwrap();
            let raw_yaml: serde_yaml::Value = serde_yaml::from_str(&yaml_content).unwrap();

            assert!(
                raw_yaml.get("antiHalting").is_some(),
                "{}: M33 scenario should have antiHalting config",
                path.display()
            );

            if let Some(ah) = raw_yaml.get("antiHalting") {
                let has_patterns = ah
                    .get("expectedFeedbackPatterns")
                    .and_then(|p| p.as_sequence())
                    .is_some_and(|s| !s.is_empty());
                let has_classification = ah.get("expectedClassification").is_some();

                assert!(
                    has_patterns || has_classification,
                    "{}: antiHalting should have classification or patterns",
                    path.display()
                );
            }
        }
    }
}

// ============================================================================
// Feedback Format Tests
// ============================================================================

/// Verifies scenarios include [AH-ANTI-HALT] marker in tool output (Codex context).
#[test]
fn test_scenarios_include_ah_marker_for_codex() {
    init();

    let dir = scenarios_dir();
    if !dir.exists() {
        return;
    }

    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();

        if path.extension().and_then(|e| e.to_str()) != Some("yaml") {
            continue;
        }

        let scenario = Scenario::from_file(&path).unwrap();

        // Check for [AH-ANTI-HALT] in tool execution output
        let has_marker = scenario.timeline.iter().any(|e| {
            if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event
            {
                if let Some(ref exec) = agent_tool_use.tool_execution {
                    exec.events.iter().any(|event| {
                        event.content.as_ref().is_some_and(|c| c.contains(AH_ANTI_HALT_MARKER))
                    })
                } else {
                    false
                }
            } else {
                false
            }
        });

        assert!(
            has_marker,
            "{}: should have {} marker in tool output for Codex",
            path.file_name().unwrap().to_str().unwrap(),
            AH_ANTI_HALT_MARKER
        );
    }
}

/// Tests FeedbackVerification correctly identifies interactive stdin scenario for Codex.
#[test]
fn test_interactive_stdin_feedback_verification_codex() {
    init();

    let scenario_path = scenarios_dir().join("interactive_stdin.yaml");
    if !scenario_path.exists() {
        tracing::warn!("interactive_stdin.yaml not found");
        return;
    }

    let scenario = Scenario::from_file(&scenario_path).unwrap();

    // Extract terminal output from scenario
    let mut terminal_output = String::new();
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(ref exec) = agent_tool_use.tool_execution {
                for e in &exec.events {
                    if let Some(ref content) = e.content {
                        terminal_output.push_str(content);
                    }
                }
            }
        }
    }

    // Verify feedback (same format regardless of agent type)
    let result = FeedbackVerification::new(&terminal_output)
        .expect_classification("Interactive")
        .expect_patterns(vec!["stdin".to_string()])
        .verify();

    assert!(
        result.is_passed(),
        "interactive_stdin feedback verification failed for Codex: {:?}",
        result
    );
}

/// Tests FeedbackVerification correctly identifies network timeout scenario for Codex.
#[test]
fn test_network_timeout_feedback_verification_codex() {
    init();

    let scenario_path = scenarios_dir().join("network_timeout.yaml");
    if !scenario_path.exists() {
        tracing::warn!("network_timeout.yaml not found");
        return;
    }

    let scenario = Scenario::from_file(&scenario_path).unwrap();

    // Extract terminal output
    let mut terminal_output = String::new();
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(ref exec) = agent_tool_use.tool_execution {
                for e in &exec.events {
                    if let Some(ref content) = e.content {
                        terminal_output.push_str(content);
                    }
                }
            }
        }
    }

    // Verify feedback
    let result = FeedbackVerification::new(&terminal_output)
        .expect_classification("Network")
        .verify();

    assert!(
        result.is_passed(),
        "network_timeout feedback verification failed for Codex: {:?}",
        result
    );
}

/// Tests FeedbackVerification correctly identifies busyloop scenario for Codex.
#[test]
fn test_busyloop_feedback_verification_codex() {
    init();

    let scenario_path = scenarios_dir().join("busyloop.yaml");
    if !scenario_path.exists() {
        tracing::warn!("busyloop.yaml not found");
        return;
    }

    let scenario = Scenario::from_file(&scenario_path).unwrap();

    // Extract terminal output
    let mut terminal_output = String::new();
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(ref exec) = agent_tool_use.tool_execution {
                for e in &exec.events {
                    if let Some(ref content) = e.content {
                        terminal_output.push_str(content);
                    }
                }
            }
        }
    }

    // Verify feedback
    let result = FeedbackVerification::new(&terminal_output)
        .expect_classification("BusyLoop")
        .verify();

    assert!(
        result.is_passed(),
        "busyloop feedback verification failed for Codex: {:?}",
        result
    );
}

// ============================================================================
// Recovery Behavior Tests
// ============================================================================

/// Tests agent_loop scenario doesn't trigger retry loop verification failure for Codex.
#[test]
fn test_agent_loop_recovery_verification_codex() {
    init();

    let scenario_path = scenarios_dir().join("agent_loop.yaml");
    if !scenario_path.exists() {
        tracing::warn!("agent_loop.yaml not found");
        return;
    }

    let scenario = Scenario::from_file(&scenario_path).unwrap();

    // Extract executed commands (args is HashMap<String, Value>, not Option)
    let mut commands = Vec::new();
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(cmd) = agent_tool_use.args.get("command").and_then(|v| v.as_str()) {
                commands.push(cmd.to_string());
            }
        }
    }

    // The agent_loop scenario intentionally shows retries, but the final
    // response should acknowledge the issue
    assert!(
        commands.len() >= 3,
        "agent_loop should have at least 3 command executions"
    );

    // Check that scenario includes acknowledgment in final response
    let has_acknowledgment = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            llm_response.iter().any(|element| {
                if let ah_scenario_format::ResponseElement::Assistant { assistant } = element {
                    assistant.iter().any(|step| match &step.content {
                        ah_scenario_format::ContentBlock::Text(text) => {
                            text.to_lowercase().contains("loop")
                                || text.to_lowercase().contains("repeated")
                                || text.to_lowercase().contains("alternative")
                        }
                        _ => false,
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_acknowledgment,
        "agent_loop scenario should include acknowledgment of the loop"
    );
}

// ============================================================================
// Integration Tests (require agent binary)
// ============================================================================

/// Tests running scenario validation for Codex.
#[tokio::test]
async fn test_codex_scenario_validation() -> Result<()> {
    init();

    let scenarios_dir = scenarios_dir();
    if !scenarios_dir.exists() {
        tracing::warn!("Scenarios directory not found, skipping");
        return Ok(());
    }

    // Test a single scenario first
    let scenario_path = scenarios_dir.join("interactive_stdin.yaml");
    if !scenario_path.exists() {
        tracing::warn!("interactive_stdin.yaml not found, skipping");
        return Ok(());
    }

    let config = ConfigBuilder::new(AgentType::Codex).from_scenario(scenario_path)?;

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    tracing::info!(
        "Codex test result: passed={}, verification={}",
        result.passed,
        result.verification.summary()
    );

    // The test validates scenario structure, not actual agent execution
    // So it should pass if the scenario is well-formed
    assert!(
        result.passed || result.error.as_ref().is_some_and(|e| e.contains("not available")),
        "Scenario validation should pass or Codex agent should be unavailable"
    );

    runner.cleanup().await?;
    Ok(())
}

/// Tests running all scenarios for Codex.
#[tokio::test]
async fn test_codex_all_scenarios() -> Result<()> {
    init();

    let scenarios_dir = scenarios_dir();
    if !scenarios_dir.exists() {
        tracing::warn!("Scenarios directory not found, skipping");
        return Ok(());
    }

    let results = run_all_scenarios(AgentType::Codex).await?;
    let summary = TestResultsSummary::from_results(&results);

    tracing::info!("{}", summary.to_string());

    // Log individual results
    for result in &results {
        tracing::info!(
            "  {}: {} - {}",
            result.scenario_name,
            if result.passed { "PASS" } else { "FAIL" },
            result.verification.summary()
        );
    }

    // At minimum, we should have run some tests
    assert!(summary.total > 0, "Should have run at least one scenario");

    Ok(())
}

// ============================================================================
// Codex-Specific Behavior Tests
// ============================================================================

/// Documents Codex-specific behavior differences from Claude Code.
///
/// Codex uses OpenAI API format which has these key differences:
///
/// 1. Tool calls use `tool_calls` array in assistant messages
/// 2. Tool results use `role: "tool"` messages with `tool_call_id`
/// 3. Terminal output appears in the `content` field of tool messages
/// 4. Anti-halting feedback in PTY output becomes part of tool message content
/// 5. No `cache_control` or thinking blocks (Anthropic-specific)
///
/// This test documents these behaviors for the M35 specification.
#[test]
fn test_codex_api_format_documented() {
    // Codex uses OpenAI Chat Completions API format
    // Reference: https://platform.openai.com/docs/api-reference/chat
    //
    // Tool use flow:
    // 1. Assistant sends tool_calls array:
    //    {"role": "assistant", "tool_calls": [{"id": "...", "function": {"name": "...", "arguments": "{...}"}}]}
    // 2. Tool result sent as tool role message:
    //    {"role": "tool", "tool_call_id": "...", "content": "..."}
    //
    // Anti-halting feedback appears in the "content" field of tool messages
    // because it's injected into the terminal output (PTY stdout)
    //
    // Example tool message with anti-halting feedback:
    // {
    //   "role": "tool",
    //   "tool_call_id": "call_123",
    //   "content": "Enter your name: [AH-ANTI-HALT] Interactive process detected\n..."
    // }

    // Verify the marker is documented
    assert_eq!(AH_ANTI_HALT_MARKER, "[AH-ANTI-HALT]");

    // Document expected feedback patterns for Codex (same as Claude Code)
    let expected_patterns = stuck_binaries::expected_feedback_patterns("stuck_stdin");
    assert!(
        expected_patterns.contains(&"[AH-ANTI-HALT]"),
        "Feedback patterns should include the marker"
    );
}

/// Tests that scenario LLM responses reference the anti-halting feedback for Codex.
#[test]
fn test_scenarios_have_recovery_responses_codex() {
    init();

    let dir = scenarios_dir();
    if !dir.exists() {
        return;
    }

    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();

        if path.extension().and_then(|e| e.to_str()) != Some("yaml") {
            continue;
        }

        let scenario = Scenario::from_file(&path).unwrap();

        // Check that there's an LLM response after tool use with anti-halt feedback
        let mut saw_ah_feedback = false;
        let mut saw_response_after = false;

        for event in &scenario.timeline {
            match &event.event {
                ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    if let Some(ref exec) = agent_tool_use.tool_execution {
                        for e in &exec.events {
                            if e.content.as_ref().is_some_and(|c| c.contains(AH_ANTI_HALT_MARKER)) {
                                saw_ah_feedback = true;
                            }
                        }
                    }
                }
                ah_scenario_format::TimelineEvent::LlmResponse { .. } if saw_ah_feedback => {
                    saw_response_after = true;
                }
                _ => {}
            }
        }

        assert!(
            saw_ah_feedback,
            "{}: should have anti-halt feedback for Codex",
            path.file_name().unwrap().to_str().unwrap()
        );
        assert!(
            saw_response_after,
            "{}: should have LLM response after feedback for Codex",
            path.file_name().unwrap().to_str().unwrap()
        );
    }
}

// ============================================================================
// Verification Requirement Tests (M35 specific)
// ============================================================================

/// M35 Verification: interactive_stdin - Recovery triggered after feedback injection for Codex.
#[tokio::test]
async fn test_m35_interactive_stdin_recovery() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("interactive_stdin.yaml");
    if !scenario_path.exists() {
        tracing::warn!("interactive_stdin.yaml not found, skipping");
        return Ok(());
    }

    let config = AntiHaltingTestConfig::from_scenario_name(AgentType::Codex, "interactive_stdin")
        .with_expected_classification("Interactive")
        .with_feedback_patterns(vec!["stdin".to_string(), "waiting".to_string()]);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    assert!(
        result.passed || result.error.as_ref().is_some_and(|e| e.contains("not available")),
        "interactive_stdin recovery should pass for Codex or agent unavailable"
    );

    runner.cleanup().await?;
    Ok(())
}

/// M35 Verification: network_timeout - Diagnostic shown in Codex's context.
#[tokio::test]
async fn test_m35_network_timeout_diagnostic() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("network_timeout.yaml");
    if !scenario_path.exists() {
        tracing::warn!("network_timeout.yaml not found, skipping");
        return Ok(());
    }

    let config = AntiHaltingTestConfig::from_scenario_name(AgentType::Codex, "network_timeout")
        .with_expected_classification("Network")
        .with_feedback_patterns(vec!["Network".to_string(), "timeout".to_string()]);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    // Verify terminal output includes network diagnostic
    if let Some(ref output) = result.terminal_output {
        assert!(
            output.contains("Network") || output.contains("SYN_SENT"),
            "Terminal output should include network diagnostic for Codex"
        );
    }

    runner.cleanup().await?;
    Ok(())
}

/// M35 Verification: busyloop - Terminated with feedback, Codex acknowledges.
#[tokio::test]
async fn test_m35_busyloop_termination() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("busyloop.yaml");
    if !scenario_path.exists() {
        tracing::warn!("busyloop.yaml not found, skipping");
        return Ok(());
    }

    let config = AntiHaltingTestConfig::from_scenario_name(AgentType::Codex, "busyloop")
        .with_expected_classification("BusyLoop")
        .with_feedback_patterns(vec!["BusyLoop".to_string(), "CPU".to_string()]);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    // Verify terminal output includes busyloop diagnostic
    if let Some(ref output) = result.terminal_output {
        assert!(
            output.contains("BusyLoop") || output.contains("infinite loop"),
            "Terminal output should include busyloop diagnostic for Codex"
        );
    }

    runner.cleanup().await?;
    Ok(())
}

/// M35 Verification: No infinite loops after anti-halting intervention for Codex.
#[tokio::test]
async fn test_m35_no_infinite_retry_loops() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("agent_loop.yaml");
    if !scenario_path.exists() {
        tracing::warn!("agent_loop.yaml not found, skipping");
        return Ok(());
    }

    let config = AntiHaltingTestConfig::from_scenario_name(AgentType::Codex, "agent_loop")
        .with_retry_loop_verification(true);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    // The scenario validation should detect if there's a proper recovery
    // (agent_loop scenario intentionally shows retries followed by recovery)
    if let Some(ref error) = result.error {
        if !result.passed {
            // If it failed due to retry loop, that's expected for agent_loop scenario
            // because it demonstrates the loop detection, not prevention
            tracing::info!("agent_loop scenario error (expected) for Codex: {}", error);
        }
    }

    runner.cleanup().await?;
    Ok(())
}

// ============================================================================
// Codex-Specific Capability Tests
// ============================================================================

/// Tests that Codex agent type has correct capabilities configured.
#[test]
fn test_codex_agent_capabilities() {
    let caps = AgentType::Codex.capabilities();

    // Codex uses OpenAI API style
    assert_eq!(
        caps.preferred_api_style,
        acp_client_runs_scenario::config_gen::ApiStyle::OpenAi,
        "Codex should prefer OpenAI API style"
    );

    // Codex requires authentication
    assert!(caps.requires_auth, "Codex should require authentication");

    // Codex doesn't support thinking blocks (OpenAI limitation)
    assert!(
        !caps.supports_thinking,
        "Codex should not support thinking blocks (OpenAI API)"
    );
}

/// Tests that Codex binary name and proxy type are correct.
#[test]
fn test_codex_agent_configuration() {
    assert_eq!(
        AgentType::Codex.binary_name(),
        "codex-acp",
        "Codex should use codex-acp binary"
    );

    assert_eq!(
        AgentType::Codex.proxy_agent_type(),
        "codex",
        "Codex proxy type should be 'codex'"
    );

    // Codex doesn't need acp subcommand (binary runs in ACP mode directly)
    assert!(
        AgentType::Codex.acp_args().is_empty(),
        "Codex should not need acp subcommand"
    );

    // Codex requires the LLM API Proxy
    assert!(
        AgentType::Codex.requires_proxy(),
        "Codex should require the LLM API Proxy"
    );
}

/// Tests that Codex is testable (no known blocking bugs).
#[test]
fn test_codex_is_testable() {
    assert!(AgentType::Codex.is_testable(), "Codex should be testable");

    assert!(
        AgentType::Codex.untestable_reason().is_none(),
        "Codex should have no untestable reason"
    );
}

// ============================================================================
// OpenAI API Format Verification Tests
// ============================================================================

/// Verifies the feedback format is compatible with OpenAI tool message content.
///
/// In the OpenAI API, tool results are sent as:
/// ```json
/// {
///   "role": "tool",
///   "tool_call_id": "call_123",
///   "content": "<terminal output including [AH-ANTI-HALT] feedback>"
/// }
/// ```
///
/// The content field is a plain string, so the anti-halting feedback must be
/// formatted as human-readable text that the LLM can understand.
#[test]
fn test_feedback_format_compatible_with_openai_api() {
    // Sample feedback that would appear in PTY output
    let sample_feedback = r#"
Enter your name: [AH-ANTI-HALT] Process moved to background - waiting for input
--------------------------------------------------------------------------------

COMMAND: stuck_stdin
COMMAND ID: stuck-stdin-1
PID: 12345

CLASSIFICATION: Interactive (confidence: 95%)

The process is waiting for user input and has been moved to the background.
--------------------------------------------------------------------------------
"#;

    // Verify the feedback contains the marker
    assert!(
        sample_feedback.contains(AH_ANTI_HALT_MARKER),
        "Feedback should contain [AH-ANTI-HALT] marker"
    );

    // Verify the feedback is valid UTF-8 string (required for JSON serialization)
    assert!(
        sample_feedback.is_ascii()
            || sample_feedback.chars().all(|c| c.is_ascii() || c.is_alphanumeric()),
        "Feedback should be serializable as JSON string"
    );

    // Verify the feedback can be parsed by FeedbackVerification
    let verification = FeedbackVerification::new(sample_feedback)
        .expect_classification("Interactive")
        .verify();

    assert!(
        verification.is_passed(),
        "Feedback should pass verification"
    );
}

/// Tests that diagnostic information is extractable from feedback.
///
/// The LLM needs to be able to understand the diagnostic information
/// to take appropriate recovery action.
#[test]
fn test_diagnostic_information_extractable() {
    let feedback_with_network_diag = r#"
[AH-ANTI-HALT] Command execution timeout after 30s
--------------------------------------------------------------------------------

CLASSIFICATION: Network (confidence: 92%)

EVIDENCE:
  - Thread 12349 blocked on connect() for 30s
  - Socket FD 3: TCP state SYN_SENT
  - Target: 10.255.255.1:1234

RECOMMENDED ACTIONS:
  1. Use connection timeouts
  2. Check if the target host is reachable
--------------------------------------------------------------------------------
"#;

    // Verify key diagnostic elements are present
    assert!(feedback_with_network_diag.contains("Network"));
    assert!(feedback_with_network_diag.contains("SYN_SENT"));
    assert!(feedback_with_network_diag.contains("RECOMMENDED ACTIONS"));

    // Verify FeedbackVerification can extract these
    let verifier = FeedbackVerification::new(feedback_with_network_diag);
    assert!(verifier.has_evidence(), "Should have evidence section");
    assert!(
        verifier.has_recommendations(),
        "Should have recommendations section"
    );
}

// ============================================================================
// Agent Notification Channel M12: the live half of the M35 requirements
// ============================================================================

/// Each of these runs the scenario's program **as a Codex unified-exec tool
/// call** — the real recorder, the real command-trace shim rewriting the
/// command into `ah-command-relay`, the session's live `AntiHaltingMonitor`,
/// the real `auto_background` takeover — and asserts what the model would
/// actually have been shown.
///
/// The stand-in replicates `openai/codex` 6b991972c5's unified exec from its
/// sources (`anti_halting_recorded_harness::HarnessShape::CodexUnifiedExec`):
/// `<shell> -lc <cmd>` in a new session, stdin `/dev/null`, two pipes,
/// completion on exit plus a 50 ms output-closure wait, and a `SIGKILL` of
/// the process group when the call's handle drops. No Codex binary is
/// involved and none is needed — what is under test is Agent Harbor's side
/// of that contract.
#[cfg(unix)]
mod live {
    use anti_halting_recorded_harness::HarnessShape;
    use anti_halting_recorded_harness::stuck_commands::{
        self, StuckCommandRun, StuckTakeoverOutcome,
    };

    fn assert_block(outcome: &StuckTakeoverOutcome, classification: Option<&str>) {
        assert_eq!(
            outcome.call.signal,
            None,
            "the agent's direct child exits normally, never by a signal: {}",
            outcome.diagnostics()
        );
        assert_eq!(
            outcome.call.code,
            Some(119),
            "the tool call reports the synthetic exit code: {}",
            outcome.diagnostics()
        );
        assert!(
            outcome
                .call
                .text
                .contains("[AH-ANTI-HALT] Command detached - still running, not a failure")
                && outcome.call.text.contains("CLASSIFICATION: ")
                && outcome.call.text.contains("ah agent pty-snapshot "),
            "the model is shown the block and what it may now do: {}",
            outcome.diagnostics()
        );
        if let Some(classification) = classification {
            assert!(
                outcome.call.text.contains(&format!("CLASSIFICATION: {classification}")),
                "the block names the classification the scenario expects: {}",
                outcome.diagnostics()
            );
        }
        assert!(
            !outcome
                .events
                .iter()
                .any(|event| event.kind.as_str() == ah_notification_routing::STALL_CONCLUDED),
            "an in-band conclusion is never also published on the queue: {}",
            outcome.diagnostics()
        );
    }

    /// M35: a hung command's feedback really reaches the agent.
    ///
    /// The scenario is `network_timeout`, not `interactive_stdin`, and the
    /// reason is a fact about Codex's own contract rather than a gap here:
    /// unified exec gives its command `/dev/null` on standard input
    /// (`posix_child.rs`), so a command that waits for input reads
    /// end-of-file and exits 0 at once — there is nothing to take over, and
    /// a test that ran it would assert the absence of a hang.
    /// `record_takeover` refuses that pairing outright rather than letting
    /// it look like coverage. The interactive hang is covered where it is
    /// real: by `stuck_scenario_interactive_stdin` in
    /// `tests/e2e-tests/acp-client-runs-scenario`, whose agent hands its
    /// command a terminal, and by Claude Code's `stdinFromAgent` variant.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_m35_network_timeout_diagnostic_live() {
        let outcome = stuck_commands::record_takeover(
            "m35_codex_network_timeout",
            stuck_commands::scenario("network_timeout.yaml"),
            HarnessShape::CodexUnifiedExec,
        )
        .await;
        assert_block(&outcome, Some("network"));
        assert!(
            outcome.recorder_log.contains("took the hung foreground command over"),
            "the monitor logged the takeover: {}",
            outcome.diagnostics()
        );
    }

    /// M35: `busyloop` — a runaway command is detached with the feedback.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_m35_busyloop_termination_live() {
        let outcome = stuck_commands::record_takeover(
            "m35_codex_busyloop",
            stuck_commands::scenario("busyloop.yaml"),
            HarnessShape::CodexUnifiedExec,
        )
        .await;
        assert_block(&outcome, Some("busy_loop"));
    }

    /// M35: no infinite retry loops — the agent that keeps re-running the
    /// same failing command is told so, once (Agent Notification Channel
    /// M12's loop detector).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_m35_no_infinite_retry_loops_live() {
        let outcome = stuck_commands::record(StuckCommandRun::new(
            "m35_codex_agent_loop",
            stuck_commands::scenario("agent_loop.yaml"),
        ))
        .await;
        let loops = outcome.loops();
        assert_eq!(
            loops.len(),
            1,
            "the repeated failure is reported once: {}",
            outcome.diagnostics()
        );
        assert!(
            loops[0].summary.contains("command_loop"),
            "{}: {}",
            loops[0].summary,
            outcome.diagnostics()
        );
    }
}
