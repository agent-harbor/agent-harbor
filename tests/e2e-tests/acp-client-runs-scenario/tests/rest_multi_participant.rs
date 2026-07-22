// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-participant session-sharing + org-context RBAC + moderated-driving E2E
//! — **only the LLM is mocked**.
//!
//! Boots the REAL Agent Harbor REST server in `MultiTenant` mode (production
//! `DefaultGranteeResolver`, real share/suggestion/participant handlers, roster,
//! audit, and a REAL `mock-agent` process), then replays the canonical
//! moderated-approve scenario over real HTTP with one authenticated client per
//! participant. Every authorization decision is the server's, derived from the
//! workspace `.ah/org/org.toml`. The approved suggestion is delivered to the
//! REAL agent, whose received prompt we observe via `MOCK_AGENT_PROMPT_LOG`.

use std::path::PathBuf;
use std::time::Duration;

use acp_client_runs_scenario::rest_multi_participant_harness::MultiParticipantScenarioRunner;

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scenarios")
        .join("multi_participant")
}

/// Owner starts a task → mints a suggest share → collaborator (no `task.steer`)
/// proposes → the proposal is HELD (RBAC cap) → founder approves → the REAL
/// agent receives `[from: cora (suggested), approved by rita] … changelog …`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rest_multi_participant_moderated_approve() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    let dir = scenarios_dir();
    let scenario = dir.join("moderated_approve.yaml");
    let mock_agent = dir.join("mock_agent_turns.yaml");

    let mut runner =
        MultiParticipantScenarioRunner::new(&scenario, &mock_agent, Duration::from_secs(120))
            .await?;

    // Run the timeline; always clean up the harness even on assertion failure.
    let result = runner.run().await;
    let _ = runner.cleanup().await;
    let outcome = result?;

    assert!(
        outcome.assertions_checked >= 2,
        "expected the pending + approved assertion blocks to run, got {}",
        outcome.assertions_checked
    );
    assert!(
        outcome.events_dispatched >= 4,
        "expected share/join/propose/resolve events to dispatch, got {}",
        outcome.events_dispatched
    );

    Ok(())
}
