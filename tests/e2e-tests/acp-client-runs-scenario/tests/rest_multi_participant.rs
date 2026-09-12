// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-participant session-sharing + org-context RBAC + moderated-driving E2E
//! -- only the scripted ACP agent is mocked.
//!
//! Boots the REAL Agent Harbor REST server in `MultiTenant` mode (production
//! `DefaultGranteeResolver`, real share/suggestion/participant handlers, roster,
//! audit, and a REAL `mock-agent` process), then replays the canonical
//! moderated-approve scenario over real HTTP with one authenticated client per
//! participant. Every authorization decision is the server's, derived from the
//! merged org configuration. Approval traverses the durable REST operation,
//! production prompt registry and launcher socket, and a real ACP
//! `session/prompt` request/response.

use std::path::PathBuf;
use std::time::Duration;
use std::{fs::File, io::Write};

use acp_client_runs_scenario::rest_multi_participant_harness::MultiParticipantScenarioRunner;

struct FailureLog {
    path: PathBuf,
    file: File,
}

impl FailureLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "acp-client-runs-scenario-{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create multi-participant test log");
        Self { path, file }
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scenarios")
        .join("multi_participant")
}

/// Owner starts a task -> mints a suggest share -> collaborator (no `task.steer`)
/// proposes -> the proposal is HELD (RBAC cap) -> founder approves -> the REAL
/// ACP agent receives exactly one
/// `[from: cora (suggested), approved by rita] ... changelog ...` prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn rest_multi_participant_moderated_approve() -> anyhow::Result<()> {
    let mut log = FailureLog::new("rest-multi-participant-moderated-approve");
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
    let cleanup_result = runner.cleanup().await;
    let outcome = match (result, cleanup_result) {
        (Ok(outcome), Ok(())) => outcome,
        (Err(run_error), Ok(())) => return Err(run_error),
        (Ok(_), Err(cleanup_error)) => return Err(cleanup_error),
        (Err(run_error), Err(cleanup_error)) => {
            return Err(anyhow::anyhow!(
                "scenario failed: {run_error:#}; cleanup also failed: {cleanup_error:#}"
            ));
        }
    };
    writeln!(
        log.file,
        "scenario={} mock_agent={} session={} assertions_checked={} events_dispatched={}",
        scenario.display(),
        mock_agent.display(),
        outcome.session_id,
        outcome.assertions_checked,
        outcome.events_dispatched
    )?;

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
