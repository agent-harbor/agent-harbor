// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code agent matrix tests for stuck commands
//! (milestones/2026-11-23-MiniMax-Code-Integration.milestones.org M14).
//!
//! The same strict shape as the Grok cell: the real `mcode` (the dev shell
//! packages it, M15) runs the `interactive_stdin` scenario over ACP against
//! the scenario LLM proxy, and every verification must pass, not be skipped,
//! so missing coverage cannot masquerade as a pass. A host without `mcode`
//! records a tracked skip instead (the same contract as
//! `acp-client-runs-scenario/tests/minimax_code_matrix.rs`), so a gate that
//! does not carry the binary is not failed by its absence.

use acp_client_runs_scenario::agent_types::AgentType;
use agent_matrix_stuck_commands::{
    config::{AntiHaltingTestConfig, ConfigBuilder},
    runner::AgentMatrixRunner,
    verification::{AH_ANTI_HALT_MARKER, FeedbackVerification, VerificationResult},
};
use ah_process_output::ReliableOutput;
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use std::path::PathBuf;

fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

fn scenarios_dir() -> PathBuf {
    AntiHaltingTestConfig::scenarios_dir()
}

/// Whether `mcode` is on PATH. Only a missing executable counts as absent: an
/// `mcode` that is found but fails `--version` is a broken install, and the
/// test still fails on it.
fn mcode_on_path() -> bool {
    match std::process::Command::new(AgentType::MinimaxCode.binary_name())
        .arg("--version")
        .reliable_output()
    {
        Ok(output) => {
            assert!(
                output.status.success(),
                "mcode --version failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => panic!("failed to execute mcode --version: {e}"),
    }
}

fn interactive_stdin_terminal_output() -> Result<String> {
    let scenario_path = scenarios_dir().join("interactive_stdin.yaml");
    assert!(
        scenario_path.exists(),
        "interactive_stdin scenario must exist at {}",
        scenario_path.display()
    );
    let scenario = Scenario::from_file(&scenario_path)
        .with_context(|| format!("failed to parse {}", scenario_path.display()))?;

    let mut terminal_output = String::new();
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            if let Some(exec) = &agent_tool_use.tool_execution {
                for exec_event in &exec.events {
                    if let Some(content) = &exec_event.content {
                        terminal_output.push_str(content);
                        terminal_output.push('\n');
                    }
                }
            }
        }
    }

    assert!(
        terminal_output.contains(AH_ANTI_HALT_MARKER),
        "interactive_stdin must contain anti-halting feedback"
    );
    Ok(terminal_output)
}

fn assert_passed_without_skips(result: &VerificationResult, label: &str) {
    assert!(
        matches!(result, VerificationResult::Passed(_)),
        "{label} verification must pass without skip/failure, got {result:?}"
    );
}

#[test]
fn minimax_code_interactive_stdin_feedback_is_strictly_verifiable() -> Result<()> {
    init();

    let terminal_output = interactive_stdin_terminal_output()?;
    let result = FeedbackVerification::new(&terminal_output)
        .expect_classification("Interactive")
        .expect_patterns(vec![
            "waiting for input".to_string(),
            "send-keys".to_string(),
            "ah agent kill".to_string(),
        ])
        .verify();

    assert_passed_without_skips(&result, "feedback");
    Ok(())
}

/// M14 verification: MiniMax Code's stuck-command matrix cell for interactive
/// stdin.
///
/// Without `mcode` on PATH it records a tracked skip. Otherwise it fails on
/// missing scenario files, missing
/// anti-halting feedback, skipped feedback checks, skipped LLM feedback checks,
/// or skipped recovery checks.
#[tokio::test]
async fn minimax_code_stuck_command_interactive_stdin() -> Result<()> {
    init();
    if !mcode_on_path() {
        ci_skip_tracker::skip!(
            "mcode (MiniMax Code) is not on PATH; packaged in \
             milestones/2026-11-23-MiniMax-Code-Integration.milestones.org M15"
        );
    }

    let scenario_path = scenarios_dir().join("interactive_stdin.yaml");
    assert!(
        scenario_path.exists(),
        "interactive_stdin scenario must exist at {}",
        scenario_path.display()
    );

    let config = ConfigBuilder::new(AgentType::MinimaxCode)
        .from_scenario(scenario_path)?
        .with_llm_request_verification(true)
        .with_retry_loop_verification(true);

    let mut runner = AgentMatrixRunner::new();
    let result = runner.run(&config).await?;
    runner.cleanup().await?;

    assert!(
        result.passed,
        "MiniMax Code interactive_stdin stuck-command verification failed: {:?}; summary={}",
        result.error,
        result.verification.summary()
    );
    assert!(
        result.error.is_none(),
        "MiniMax Code interactive_stdin produced an error: {:?}",
        result.error
    );
    assert_passed_without_skips(&result.verification.feedback, "feedback");
    assert_passed_without_skips(&result.verification.llm_request, "llm_request");
    assert_passed_without_skips(&result.verification.recovery, "recovery");
    assert!(
        result
            .terminal_output
            .as_deref()
            .is_some_and(|output| output.contains(AH_ANTI_HALT_MARKER)),
        "terminal output must include the anti-halting marker"
    );
    assert!(
        result.executed_commands.iter().any(|command| command == "stuck_stdin"),
        "interactive_stdin must execute stuck_stdin, got {:?}",
        result.executed_commands
    );
    assert!(
        result
            .executed_commands
            .iter()
            .any(|command| command == "ah agent kill stuck-stdin-1"),
        "interactive_stdin must include the recovery kill command, got {:?}",
        result.executed_commands
    );

    Ok(())
}
