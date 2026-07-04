// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M2** — Real-Agent Question-Automation Matrix.
//!
//! This is the core M2 deliverable (Agent-Question-Automation.md §Test Design,
//! Layer 3): a parametrized matrix that runs a canonical scenario in which a
//! **real agent asks an `agentQuestion`** and the harness **automates the
//! `expectedAnswer`**, mocking **only the LLM** (via the LLM API Proxy). The
//! agent binary runs for real; the answer is delivered through the production
//! `session/request_permission` path using the M1 translation + answer layer
//! (`ah_scenario_format::agent_question::{translate, build_answer}`), wired into
//! the harness's permission handler in `src/client.rs`.
//!
//! # What "asks a question and is answered" means per agent
//!
//! The canonical scenario uses a **confirmation** question. Per the capability
//! matrix (Agent-Question-Automation.md §Per-Agent Mapping & Capability
//! Degradation), `agentQuestion[kind=confirmation]` is the agent-agnostic
//! surface over each agent's approval mechanism — an ACP `request_permission`
//! for every ACP agent here. This is the one question shape every supported
//! real agent surfaces natively in the ACP harness, so it is the reliable
//! cross-agent cell. The structured free-form / choice tool mechanisms
//! (`AskUserQuestion`, `request_user_input`, `ask_user`, `ask_followup_question`,
//! Goose elicitation) are agent-private tools that a real agent does not expose
//! through this ACP client; they are pinned at the pure-function layer by the
//! M1 translation + TUI tests (`crates/ah-scenario-format/tests/agent_question*`),
//! which is the correct layer for them per the contributor testing guide.
//!
//! # Per-agent quirks (documented in the matrix)
//!
//! - **OpenCode**: on hosts whose CPU lacks the instruction set the vendored
//!   `opencode-local` binary was built for (e.g. no AVX2), the binary SIGILLs on
//!   launch. The runner script (`scripts/run-test-suite.sh`) probes this and sets
//!   `AH_TEST_OPENCODE_INCOMPATIBLE`; the matrix runner then records a **tracked
//!   skip** (via `ci_skip_tracker`) instead of a failure. On a capable host
//!   OpenCode runs and must pass like the others.
//! - **Goose**: excluded from question/tool-call cells because the proxy's
//!   handling of Goose tool calls is incomplete and hangs — the same documented
//!   exclusion used by `matrix_tools.rs` / `matrix_advanced.rs::matrix_permissions`.
//! - **Codex / ClaudeCode**: request approval before the gated operation; the
//!   harness answers with the M1-derived allow decision and they continue.
//! - **Grok**: excluded from this permission-question matrix because the
//!   non-interactive ACP launcher intentionally uses `--always-approve`, which
//!   suppresses `session/request_permission` and would not exercise the Manager
//!   answer path this matrix verifies.
//! - **MockAgent**: excluded — it replays scenarios directly and does not drive a
//!   real `request_permission`, so it does not exercise the real-agent question
//!   path this matrix is about (it is covered by the mock-agent layer tests).
//!
//! Availability is handled exactly as `matrix_simple.rs` does: configured agents
//! must be present and pass; a missing binary fails the strict matrix assertion,
//! except the env-explained OpenCode host-incompatibility which is a tracked skip.

use acp_client_runs_scenario::{
    agent_types::AgentType,
    matrix_runner::{ensure_matrix_results_all_passed, run_matrix_test},
    test_template::run_agent_scenario_test,
};
use anyhow::Result;
use std::path::PathBuf;
use tracing::info;

/// Initialize logging for tests.
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// Path to the shared test scenarios directory (repo-root `tests/scenarios`).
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

/// The agents this matrix drives with a real binary.
///
/// OpenCode / Codex / ClaudeCode mirror the proven `matrix_permissions` cell.
/// Grok, Goose, and MockAgent are documented exclusions (see the module docs).
fn matrix_agents() -> Vec<AgentType> {
    vec![AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode]
}

/// M2 verification: `e2e_agent_question_answered_per_agent`.
///
/// For each supported, available agent: run the canonical `agentQuestion`
/// (confirmation) scenario against the real agent binary. The agent asks the
/// scripted question (surfaced as an ACP `request_permission`); the harness
/// detects it and answers with the M1-derived `expectedAnswer` (allow); the
/// agent receives the answer and continues — proven by the gated deletion tool
/// reaching `Completed` and the file-effect assertions in the test template
/// (scratch.tmp deleted, keep.txt preserved).
///
/// Only the LLM is mocked (LLM API Proxy). Agent availability follows the same
/// strict policy as `matrix_simple.rs`; OpenCode's SIGILL host-incompatibility is
/// an env-explained tracked skip, never a silent one.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_agent_question_answered_per_agent() -> Result<()> {
    init_logging();
    info!("Test: e2e_agent_question_answered_per_agent");

    let scenario_file = scenarios_dir().join("e2e").join("agent_question_confirm.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    info!("Scenario file: {}", scenario_file.display());

    let agents = matrix_agents();
    info!(
        "Running agent-question matrix across {} agent types: {:?}",
        agents.len(),
        agents
    );

    let results = run_matrix_test(
        &agents,
        &scenario_file,
        |agent_type, scenario_path| async move {
            info!(
                "Testing agent {:?} with agentQuestion scenario {}",
                agent_type,
                scenario_path.display()
            );
            run_agent_scenario_test(agent_type, &scenario_path).await
        },
    )
    .await;

    info!("Matrix results: {}", results.summary());
    info!("  Passed: {:?}", results.passed);
    info!(
        "  Failed: {:?}",
        results.failed.iter().map(|(agent, _)| agent).collect::<Vec<_>>()
    );
    info!(
        "  Skipped: {:?}",
        results.skipped.iter().map(|(agent, _)| agent).collect::<Vec<_>>()
    );

    if results.has_failures() {
        for (agent, error) in &results.failed {
            info!("Agent {:?} FAILED: {}", agent, error);
        }
    }
    if results.has_skips() {
        for (agent, reason) in &results.skipped {
            info!("Agent {:?} SKIPPED: {}", agent, reason);
        }
    }

    ensure_matrix_results_all_passed(&results, &agents)?;

    info!("Agent-question matrix completed successfully!");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The canonical M2 scenario exists on disk.
    #[test]
    fn agent_question_scenario_exists() {
        let scenario_file = scenarios_dir().join("e2e").join("agent_question_confirm.yaml");
        assert!(
            scenario_file.exists(),
            "agent_question_confirm.yaml scenario should exist: {}",
            scenario_file.display()
        );
        assert!(scenario_file.is_file(), "scenario should be a file");
    }

    /// The canonical M2 scenario parses and its `agentQuestion` validates.
    #[test]
    fn agent_question_scenario_parses_and_validates() {
        use ah_scenario_format::{Scenario, TimelineEvent};
        let scenario_file = scenarios_dir().join("e2e").join("agent_question_confirm.yaml");
        let scenario = Scenario::from_file(&scenario_file).expect("scenario parses");

        let question = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question),
                _ => None,
            })
            .expect("scenario contains an agentQuestion event");
        question.validate().expect("agentQuestion validates");

        // The canonical cell is a confirmation the harness answers with `confirm: true`.
        let first = question.questions.first().expect("at least one question");
        assert_eq!(
            first.kind,
            ah_scenario_format::QuestionKind::Confirmation,
            "canonical M2 question is a confirmation"
        );
        assert_eq!(
            first.expected_answer.confirm,
            Some(true),
            "expectedAnswer confirms the operation"
        );
    }

    /// Grok, Goose, and MockAgent are intentionally excluded from this matrix.
    #[test]
    fn matrix_agents_are_the_documented_set() {
        let agents = matrix_agents();
        assert!(agents.contains(&AgentType::OpenCode));
        assert!(agents.contains(&AgentType::Codex));
        assert!(agents.contains(&AgentType::ClaudeCode));
        assert!(
            !agents.contains(&AgentType::Grok),
            "Grok is excluded because ACP automation uses --always-approve"
        );
        assert!(
            !agents.contains(&AgentType::Goose),
            "Goose is excluded (incomplete proxy tool-call handling)"
        );
        assert!(
            !agents.contains(&AgentType::MockAgent),
            "MockAgent replays directly and does not exercise the real-agent question path"
        );
    }
}
