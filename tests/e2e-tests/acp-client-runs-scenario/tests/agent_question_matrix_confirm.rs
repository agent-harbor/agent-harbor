// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M9** — Real-Agent **tool-approval** matrix
//! (corrected from the M2 substitution model).
//!
//! CANDID CORRECTION (M9): this matrix was written under the earlier
//! *substitution* model, where an `agentQuestion[kind=confirmation]` was treated
//! as the "agent-agnostic surface" over each agent's approval mechanism and
//! driven through an ACP `session/request_permission`. Under the M9
//! no-substitution model that is WRONG: `request_permission` is a
//! **client-mediated approval GATE** (the `permissions` category), never an
//! agent-initiated question. Per the validity gate
//! (`ah_scenario_format::agent_question::classify`), a `confirmation`
//! `agentQuestion` is **INVALID** for every ACP agent this matrix drives:
//!
//! - **ClaudeCode** — the ACP build (`v0.16.1-acp`) OMITS `AskUserQuestion`, so
//!   its only consent mechanism is the approval gate → Invalid (approval-gate
//!   only).
//! - **Codex** — `request_user_input` is Plan-mode-only and has no `confirmation`
//!   shape; the matrix drives default mode → Invalid.
//! - **OpenCode** — the current build dropped `question` → Invalid (approval-gate
//!   only).
//!
//! So this matrix no longer claims to verify a **genuine agent-initiated
//! question**. It is reframed as **tool-approval coverage**: the real agent
//! raises a `request_permission` approval gate for the gated deletion, and the
//! harness answers it (allow) so the operation proceeds — valuable coverage of
//! the approval-gate path, correctly labeled. `test_corrected_matrix_skips_invalid_cells`
//! asserts each cell is INVALID *as a genuine question* (skipped as inapplicable,
//! not substituted). The genuine agent-initiated question E2E is **M10** (a real
//! Codex `request_user_input` in Plan mode) — out of scope here.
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

/// M9 verification: `e2e_agent_tool_approval_gate_per_agent` (reframed from the
/// M2 `e2e_agent_question_answered_per_agent`).
///
/// For each available agent: run the canonical scenario against the real agent
/// binary. The gated deletion raises an ACP `request_permission` APPROVAL GATE;
/// the harness answers it (allow) so the operation proceeds — proven by the gated
/// deletion tool reaching `Completed` and the file-effect assertions in the test
/// template (scratch.tmp deleted, keep.txt preserved). This is **tool-approval**
/// coverage, NOT genuine agent-initiated question coverage (the `confirmation`
/// `agentQuestion` is Invalid for these agents under the M9 validity gate — see
/// `test_corrected_matrix_skips_invalid_cells`).
///
/// Only the LLM is mocked (LLM API Proxy). Agent availability follows the same
/// strict policy as `matrix_simple.rs`; OpenCode's SIGILL host-incompatibility is
/// an env-explained tracked skip, never a silent one.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_agent_tool_approval_gate_per_agent() -> Result<()> {
    init_logging();
    info!("Test: e2e_agent_tool_approval_gate_per_agent");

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

    /// M9 verification: `test_corrected_matrix_skips_invalid_cells`.
    ///
    /// The corrected matrix treats the `confirmation` `agentQuestion` as INVALID
    /// (skipped as inapplicable) for every real agent it drives — NOT substituted
    /// onto `request_permission` and NOT collapsed. Each cell's validity is
    /// asserted with its specific Invalid reason; the `request_permission`
    /// coverage that remains is reframed as tool-approval, not genuine-question.
    #[test]
    fn test_corrected_matrix_skips_invalid_cells() {
        use ah_scenario_format::agent_question::{InvalidReason, QuestionValidity};
        use ah_scenario_format::{Scenario, TimelineEvent};

        let scenario_file = scenarios_dir().join("e2e").join("agent_question_confirm.yaml");
        let scenario = Scenario::from_file(&scenario_file).expect("scenario parses");
        let event = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question.clone()),
                _ => None,
            })
            .expect("scenario contains an agentQuestion event");

        // Every agent this matrix drives classifies the confirmation question as
        // INVALID under the M9 validity gate — a skipped-as-inapplicable cell,
        // never a substituted or collapsed one.
        for agent in matrix_agents() {
            let validity = agent
                .classify_agent_question(&event)
                .expect("matrix agent is described by the registry");
            assert!(
                validity.is_invalid(),
                "{agent:?}: a confirmation agentQuestion must be INVALID (not substituted onto \
                 request_permission), got {validity:?}"
            );
            // Pin the specific reason per agent so the assertion stays strong.
            let reason = validity.invalid_reason().unwrap();
            match agent {
                AgentType::ClaudeCode | AgentType::OpenCode => assert!(
                    matches!(reason, InvalidReason::ApprovalGateOnly { .. }),
                    "{agent:?}: expected approval-gate-only, got {reason:?}"
                ),
                AgentType::Codex => assert!(
                    matches!(
                        reason,
                        InvalidReason::PlanModeRequired { .. }
                            | InvalidReason::UnsupportedKind { .. }
                    ),
                    "{agent:?}: expected Plan-mode/unsupported-kind, got {reason:?}"
                ),
                other => panic!("unexpected matrix agent {other:?}"),
            }
            // And a Supported cell would NEVER resolve to an approval gate.
            assert!(
                !matches!(validity, QuestionValidity::Supported { .. }),
                "{agent:?}: the confirmation cell must not be Supported"
            );
        }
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
