// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for `UltimateTestOrchestrator` (M9).
//!
//! Verifies that the orchestrator starts the proxy, REST server, and workspace
//! correctly and shuts down cleanly.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use unified_e2e::process_orchestrator::UltimateTestOrchestrator;

/// Return the path to the seeded workspace fixture.
fn fixture_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("fixtures/seeded-workspace")
}

/// Find the multi-phase scenario YAML file.
fn find_multi_phase_scenario() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("scenarios/multi-phase-loop.yaml")
}

/// Test that the orchestrator starts all components and stops cleanly.
///
/// Verifies:
/// - Proxy health check passes
/// - REST server health check passes
/// - Workspace fixture was copied with expected files
/// - Git repo was initialized in the workspace
/// - Cleanup completes without errors
#[tokio::test(flavor = "multi_thread")]
async fn test_orchestrator_starts_and_stops() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    let scenario_path = find_multi_phase_scenario();
    assert!(
        scenario_path.exists(),
        "Multi-phase scenario not found at {}",
        scenario_path.display()
    );

    let fixture_path = fixture_dir();
    assert!(
        fixture_path.exists(),
        "Seeded workspace fixture not found at {}",
        fixture_path.display()
    );

    let mut orch = UltimateTestOrchestrator::start(&scenario_path, &fixture_path)
        .await
        .expect("Orchestrator should start");

    // --- Verify REST server is healthy ---
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("Failed to build HTTP client");

    let health_url = format!("{}/api/v1/healthz", orch.server_url());
    let resp = client
        .get(&health_url)
        .send()
        .await
        .expect("REST server health check request failed");
    assert!(
        resp.status().is_success(),
        "REST server health check returned non-success status: {}",
        resp.status()
    );

    // --- Verify proxy is healthy ---
    let proxy_health_url = format!("{}/health", orch.proxy_url());
    let resp = client
        .get(&proxy_health_url)
        .send()
        .await
        .expect("Proxy health check request failed");
    assert!(
        resp.status().is_success(),
        "Proxy health check returned non-success status: {}",
        resp.status()
    );

    // --- Verify workspace was copied ---
    assert!(
        orch.workspace_dir.exists(),
        "Workspace directory should exist"
    );
    assert!(
        orch.workspace_dir.join("Feature.milestones.org").exists(),
        "Feature.milestones.org should exist in workspace"
    );
    assert!(
        orch.workspace_dir.join(".ah/memory/preferences.md").exists(),
        "preferences.md should exist in workspace"
    );
    assert!(
        orch.workspace_dir.join(".ah/memory/decisions.md").exists(),
        "decisions.md should exist in workspace"
    );
    assert!(
        orch.workspace_dir.join("specs/Feature-Spec.md").exists(),
        "Feature-Spec.md should exist in workspace"
    );

    // --- Verify git was initialized ---
    assert!(
        orch.workspace_dir.join(".git").exists(),
        ".git directory should exist (workspace should be a git repo)"
    );

    // Verify there is at least one commit.
    let git_log = std::process::Command::new("git")
        .args(["log", "--oneline", "-1"])
        .current_dir(&orch.workspace_dir)
        .reliable_output()
        .expect("Failed to run git log");
    assert!(
        git_log.status.success(),
        "git log should succeed in initialized workspace"
    );
    let log_output = String::from_utf8_lossy(&git_log.stdout);
    assert!(
        !log_output.trim().is_empty(),
        "git log should show at least one commit"
    );

    // --- Clean shutdown ---
    orch.cleanup().await;
}
