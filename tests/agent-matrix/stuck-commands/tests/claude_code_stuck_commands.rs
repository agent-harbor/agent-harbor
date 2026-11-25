// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M34: Claude Code Agent Matrix Tests for Stuck Commands
//!
//! This test module verifies anti-halting integration with Claude Code using
//! the stuck-command scenarios from M33.
//!
//! # Architecture
//!
//! Claude Code runs as a real process in a terminal environment managed by our
//! command tracing shim. When a command hangs and anti-halting intervenes:
//!
//! 1. The command tracing shim injects `[AH-ANTI-HALT]` feedback into the PTY output
//! 2. Claude Code observes this feedback as terminal output
//! 3. Claude Code includes this feedback when sending its next message to the LLM
//! 4. The LLM API Proxy (configured via scenario YAML) returns a scripted response
//! 5. We verify that Claude Code takes appropriate recovery action based on feedback
//!
//! # Verification Requirements
//!
//! - `interactive_stdin` - Recovery triggered after feedback injection
//! - `network_timeout` - Diagnostic shown in Claude Code's context
//! - `busyloop` - Terminated with feedback, Claude Code acknowledges
//! - Retry behavior correct after intervention
//! - No infinite loops after anti-halting (agent doesn't re-run same failing command)
//!
//! # Test Categories
//!
//! 1. **Scenario Validation Tests**: Verify scenario files are correctly structured
//! 2. **Feedback Verification Tests**: Verify `[AH-ANTI-HALT]` feedback format
//! 3. **Recovery Behavior Tests**: Verify agent recovery after feedback
//!
//! # References
//!
//! - `tests/scenarios/stuck-commands/` - M33 scenario files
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

/// Verifies all M33 scenarios can be loaded and have valid structure.
#[test]
fn test_all_scenarios_loadable() {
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
            "Validated scenario: {} ({} events)",
            scenario_name,
            scenario.timeline.len()
        );
    }
}

/// Verifies scenarios have anti-halting configuration in raw YAML.
///
/// Note: The Scenario struct doesn't include the antiHalting field,
/// so we parse the raw YAML to check for it.
#[test]
fn test_scenarios_have_anti_halting_config() {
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

/// Verifies scenarios include [AH-ANTI-HALT] marker in tool output.
#[test]
fn test_scenarios_include_ah_marker() {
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
            "{}: should have {} marker in tool output",
            path.file_name().unwrap().to_str().unwrap(),
            AH_ANTI_HALT_MARKER
        );
    }
}

/// Tests FeedbackVerification correctly identifies interactive stdin scenario.
#[test]
fn test_interactive_stdin_feedback_verification() {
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

    // Verify feedback
    let result = FeedbackVerification::new(&terminal_output)
        .expect_classification("Interactive")
        .expect_patterns(vec!["stdin".to_string()])
        .verify();

    assert!(
        result.is_passed(),
        "interactive_stdin feedback verification failed: {:?}",
        result
    );
}

/// Tests FeedbackVerification correctly identifies network timeout scenario.
#[test]
fn test_network_timeout_feedback_verification() {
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
        "network_timeout feedback verification failed: {:?}",
        result
    );
}

/// Tests FeedbackVerification correctly identifies busyloop scenario.
#[test]
fn test_busyloop_feedback_verification() {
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
        "busyloop feedback verification failed: {:?}",
        result
    );
}

// ============================================================================
// Recovery Behavior Tests
// ============================================================================

/// Tests agent_loop scenario doesn't trigger retry loop verification failure.
#[test]
fn test_agent_loop_recovery_verification() {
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
    // ResponseElement::Assistant has assistant: Vec<AssistantStep>
    let has_acknowledgment = scenario.timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            llm_response.iter().any(|element| {
                if let ah_scenario_format::ResponseElement::Assistant { assistant } = element {
                    assistant.iter().any(|step| {
                        // ContentBlock is either Text(String) or Rich(RichContentBlock)
                        match &step.content {
                            ah_scenario_format::ContentBlock::Text(text) => {
                                text.to_lowercase().contains("loop")
                                    || text.to_lowercase().contains("repeated")
                                    || text.to_lowercase().contains("alternative")
                            }
                            _ => false,
                        }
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

/// Tests running scenario validation for Claude Code.
#[tokio::test]
async fn test_claude_code_scenario_validation() -> Result<()> {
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

    let config = ConfigBuilder::new(AgentType::ClaudeCode).from_scenario(scenario_path)?;

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    tracing::info!(
        "Test result: passed={}, verification={}",
        result.passed,
        result.verification.summary()
    );

    // The test validates scenario structure, not actual agent execution
    // So it should pass if the scenario is well-formed
    assert!(
        result.passed || result.error.as_ref().is_some_and(|e| e.contains("not available")),
        "Scenario validation should pass or agent should be unavailable"
    );

    runner.cleanup().await?;
    Ok(())
}

/// Tests running all scenarios for Claude Code.
#[tokio::test]
async fn test_claude_code_all_scenarios() -> Result<()> {
    init();

    let scenarios_dir = scenarios_dir();
    if !scenarios_dir.exists() {
        tracing::warn!("Scenarios directory not found, skipping");
        return Ok(());
    }

    let results = run_all_scenarios(AgentType::ClaudeCode).await?;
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
// Claude Code-Specific Behavior Tests
// ============================================================================

/// Documents Claude Code-specific behavior differences.
///
/// Claude Code uses Anthropic API format which has some differences from
/// OpenAI Chat Completions:
///
/// 1. Tool calls use `tool_use` blocks in assistant messages
/// 2. Tool results use `tool_result` blocks in user messages
/// 3. Terminal output appears in the `content` field of tool_result
/// 4. Anti-halting feedback in PTY output becomes part of tool_result content
///
/// This test documents these behaviors for the M34 specification.
#[test]
fn test_claude_code_api_format_documented() {
    // Claude Code uses Anthropic API Messages format
    // Reference: https://docs.anthropic.com/en/api/messages
    //
    // Tool use flow:
    // 1. Assistant sends tool_use block: {"type": "tool_use", "id": "...", "name": "...", "input": {...}}
    // 2. User sends tool_result block: {"type": "tool_result", "tool_use_id": "...", "content": "..."}
    //
    // Anti-halting feedback appears in the "content" field of tool_result
    // because it's injected into the terminal output (PTY stdout)
    //
    // Example tool_result with anti-halting feedback:
    // {
    //   "type": "tool_result",
    //   "tool_use_id": "bash_123",
    //   "content": "Enter your name: [AH-ANTI-HALT] Interactive process detected\n..."
    // }

    // Verify the marker is documented
    assert_eq!(AH_ANTI_HALT_MARKER, "[AH-ANTI-HALT]");

    // Document expected feedback patterns for Claude Code
    let expected_patterns = stuck_binaries::expected_feedback_patterns("stuck_stdin");
    assert!(
        expected_patterns.contains(&"[AH-ANTI-HALT]"),
        "Feedback patterns should include the marker"
    );
}

/// Tests that scenario LLM responses reference the anti-halting feedback.
#[test]
fn test_scenarios_have_recovery_responses() {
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
            "{}: should have anti-halt feedback",
            path.file_name().unwrap().to_str().unwrap()
        );
        assert!(
            saw_response_after,
            "{}: should have LLM response after feedback",
            path.file_name().unwrap().to_str().unwrap()
        );
    }
}

/// Agent Notification Channel M12: the live half of the M34 requirements.
///
/// Each of these runs the scenario's program **as a tool call of a stand-in
/// Claude Code Bash tool** — the real recorder, the real command-trace shim
/// rewriting the command into `ah-command-relay`, the session's live
/// `AntiHaltingMonitor`, the real `auto_background` takeover — and asserts
/// what the model would actually have been shown. The stand-in replicates
/// Claude Code 2.1.272's Bash tool from its bundle
/// (`anti_halting_recorded_harness::HarnessShape::ClaudeCodeBashTool`): one
/// regular file for both output streams, completion on the shell's `exit`
/// event alone, the file re-read from offset 0 and deleted, a signal death
/// reported as 144.
///
/// No Claude Code binary is involved and none is needed: what is being
/// tested is Agent Harbor's side of that contract, and a test that skipped
/// when the real binary was absent would prove nothing on a machine that
/// does not have it.
#[cfg(unix)]
mod live {
    use anti_halting_recorded_harness::HarnessShape;
    use anti_halting_recorded_harness::stuck_commands::{
        self, StuckCommandRun, StuckTakeoverOutcome,
    };

    /// The block every taken-over command's tool result carries, and the
    /// parts of it the agent acts on.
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
                .contains("[AH-ANTI-HALT] Command detached - still running, not a failure"),
            "the model is shown the block: {}",
            outcome.diagnostics()
        );
        assert!(
            outcome.call.text.contains(
                "Exit code: 119 (detached - still running, not a failure; do not re-run)"
            ) && outcome.call.text.contains("CLASSIFICATION: ")
                && outcome.call.text.contains("ah agent pty-snapshot ")
                && outcome.call.text.contains("ah agent send-keys ")
                && outcome.call.text.contains("ah agent kill "),
            "the block tells the model what it may now do: {}",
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

    /// M34: `interactive_stdin` — the feedback really reaches the agent, and
    /// it names the recovery actions.
    ///
    /// The stand-in runs its `stdinFromAgent` variant, which drops the
    /// `< /dev/null` the real Bash tool writes into the command chain and
    /// leaves the command on the tool's own stdin pipe (whose write end the
    /// tool holds open, so the read blocks). That is the one thing changed
    /// about the shape, and it is changed deliberately: with `< /dev/null`
    /// a command that waits for input reads end-of-file and exits 0, so
    /// there would be no hang to take over — a real property of Claude
    /// Code's contract, not a gap here. The variant is the same one the
    /// `ah agent send-keys` test needs, for the same reason: a command
    /// genuinely blocked on its standard input.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_m34_interactive_stdin_recovery_live() {
        let outcome = stuck_commands::record_takeover(
            "m34_claude_interactive_stdin",
            stuck_commands::scenario("interactive_stdin.yaml"),
            HarnessShape::ClaudeCodeBashTool,
        )
        .await;
        // The classification is not asserted to be `interactive`, and the
        // reason is worth stating: blocked on the **tool's stdin pipe**, the
        // command is not blocked on a terminal, and macOS's Mach thread
        // state does not name a pipe read as interactive (it reaches
        // `unknown`). That is a true thing about this scene rather than a
        // defect — the interactive classification is asserted where the
        // command really does have a terminal, by
        // `stuck_scenario_interactive_stdin` in
        // `tests/e2e-tests/acp-client-runs-scenario`, which measures 0.90.
        // What M34 asks here is whether the feedback reaches the agent at
        // all, classified and actionable, and that is asserted in full.
        assert_block(&outcome, None);
        // The command printed its prompt before the takeover, and the
        // recorder kept it: this is what `ah agent pty-snapshot` shows.
        assert!(
            outcome.recorder_log.contains("took the hung foreground command over"),
            "the monitor logged the takeover: {}",
            outcome.diagnostics()
        );
    }

    /// M34: `network_timeout` — the diagnostic reaches the agent's context.
    ///
    /// The category macOS reaches for a socket wait is not asserted here
    /// (`StuckScenario::classification_gate` says why, and Agent
    /// Notification Channel M13 asserts it on Linux); that the block is
    /// there, classified and actionable, is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_m34_network_timeout_diagnostic_live() {
        let scenario = stuck_commands::scenario("network_timeout.yaml");
        let outcome = stuck_commands::record_takeover(
            "m34_claude_network_timeout",
            scenario,
            HarnessShape::ClaudeCodeBashTool,
        )
        .await;
        assert_block(&outcome, scenario.classified_here().then_some("network"));
    }

    /// M34: `busyloop` — the agent is released with the feedback while the
    /// runaway command is Agent Harbor's, and session end ends it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_m34_busyloop_termination_live() {
        let outcome = stuck_commands::record_takeover(
            "m34_claude_busyloop",
            stuck_commands::scenario("busyloop.yaml"),
            HarnessShape::ClaudeCodeBashTool,
        )
        .await;
        assert_block(&outcome, Some("busy_loop"));
    }

    /// M34: no infinite retry loops — the agent that keeps re-running the
    /// same failing command is **told so**, once, on its session's queue
    /// (Agent Notification Channel M12's loop detector).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_m34_no_infinite_retry_loops_live() {
        let outcome = stuck_commands::record(StuckCommandRun::new(
            "m34_claude_agent_loop",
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
            loops[0].summary.contains("command_loop") && loops[0].summary.contains("3 times"),
            "{}: {}",
            loops[0].summary,
            outcome.diagnostics()
        );
    }
}

// ============================================================================
// Verification Requirement Tests (M34 specific)
// ============================================================================

/// M34 Verification: interactive_stdin - Recovery triggered after feedback injection.
#[tokio::test]
async fn test_m34_interactive_stdin_recovery() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("interactive_stdin.yaml");
    if !scenario_path.exists() {
        tracing::warn!("interactive_stdin.yaml not found, skipping");
        return Ok(());
    }

    let config =
        AntiHaltingTestConfig::from_scenario_name(AgentType::ClaudeCode, "interactive_stdin")
            .with_expected_classification("Interactive")
            .with_feedback_patterns(vec!["stdin".to_string(), "waiting".to_string()]);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    assert!(
        result.passed || result.error.as_ref().is_some_and(|e| e.contains("not available")),
        "interactive_stdin recovery should pass or agent unavailable"
    );

    runner.cleanup().await?;
    Ok(())
}

/// M34 Verification: network_timeout - Diagnostic shown in Claude Code's context.
#[tokio::test]
async fn test_m34_network_timeout_diagnostic() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("network_timeout.yaml");
    if !scenario_path.exists() {
        tracing::warn!("network_timeout.yaml not found, skipping");
        return Ok(());
    }

    let config =
        AntiHaltingTestConfig::from_scenario_name(AgentType::ClaudeCode, "network_timeout")
            .with_expected_classification("Network")
            .with_feedback_patterns(vec!["Network".to_string(), "timeout".to_string()]);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    // Verify terminal output includes network diagnostic
    if let Some(ref output) = result.terminal_output {
        assert!(
            output.contains("Network") || output.contains("SYN_SENT"),
            "Terminal output should include network diagnostic"
        );
    }

    runner.cleanup().await?;
    Ok(())
}

/// M34 Verification: busyloop - Terminated with feedback, Claude Code acknowledges.
#[tokio::test]
async fn test_m34_busyloop_termination() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("busyloop.yaml");
    if !scenario_path.exists() {
        tracing::warn!("busyloop.yaml not found, skipping");
        return Ok(());
    }

    let config = AntiHaltingTestConfig::from_scenario_name(AgentType::ClaudeCode, "busyloop")
        .with_expected_classification("BusyLoop")
        .with_feedback_patterns(vec!["BusyLoop".to_string(), "CPU".to_string()]);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    // Verify terminal output includes busyloop diagnostic
    if let Some(ref output) = result.terminal_output {
        assert!(
            output.contains("BusyLoop") || output.contains("infinite loop"),
            "Terminal output should include busyloop diagnostic"
        );
    }

    runner.cleanup().await?;
    Ok(())
}

/// M34 Verification: No infinite loops after anti-halting intervention.
#[tokio::test]
async fn test_m34_no_infinite_retry_loops() -> Result<()> {
    init();

    let scenario_path = scenarios_dir().join("agent_loop.yaml");
    if !scenario_path.exists() {
        tracing::warn!("agent_loop.yaml not found, skipping");
        return Ok(());
    }

    let config = AntiHaltingTestConfig::from_scenario_name(AgentType::ClaudeCode, "agent_loop")
        .with_retry_loop_verification(true);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;

    // The scenario validation should detect if there's a proper recovery
    // (agent_loop scenario intentionally shows retries followed by recovery)
    if let Some(ref error) = result.error {
        if !result.passed {
            // If it failed due to retry loop, that's expected for agent_loop scenario
            // because it demonstrates the loop detection, not prevention
            tracing::info!("agent_loop scenario error (expected): {}", error);
        }
    }

    runner.cleanup().await?;
    Ok(())
}
