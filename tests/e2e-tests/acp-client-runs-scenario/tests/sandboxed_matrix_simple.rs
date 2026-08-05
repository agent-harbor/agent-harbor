// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Basic sandboxed matrix tests for simple scenarios.
//!
//! These tests verify that simple scenarios work correctly across different
//! working copy modes and sandbox configurations.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::sandboxed_matrix_runner::{
    ExecutionMode, SandboxedMatrixConfig, run_sandboxed_matrix_test,
};
use acp_client_runs_scenario::test_filesystem_detection::{
    SandboxProfile, TestFilesystemCapabilities,
};
use std::path::PathBuf;
use std::time::Duration;
use tracing::{info, warn};

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn require_grok_matrix_prerequisites() {
    assert!(
        which::which("grok").is_ok(),
        "grok must be on PATH for Grok matrix coverage"
    );
    assert!(
        which::which("llm-api-proxy").is_ok(),
        "llm-api-proxy must be on PATH for Grok matrix coverage"
    );
}

fn require_antigravity_matrix_prerequisites() {
    assert!(
        which::which("agy").is_ok(),
        "agy must be on PATH for AntiGravity matrix coverage"
    );
    assert!(
        which::which("llm-api-proxy").is_ok(),
        "llm-api-proxy must be on PATH for AntiGravity matrix coverage"
    );
}

/// Test simple text scenario across available working copy modes.
///
/// This test verifies that a basic text-only scenario produces consistent
/// results across all available working copy modes (in_place, git_worktree,
/// overlay, snapshot).
///
/// Uses MockAgent for fast, reliable testing. Real agent tests with all
/// available agents are in dedicated test files (matrix_native_tui.rs).
#[tokio::test(flavor = "multi_thread")]
async fn test_simple_text_across_working_copy_modes() {
    let caps = TestFilesystemCapabilities::detect();
    caps.log_capabilities();

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Use MockAgent for this test - the focus is on verifying working copy modes,
    // not testing all agents. Real agent tests are in dedicated test files.
    info!("Testing working copy modes with MockAgent");

    // Use REST API execution mode to test full integration including
    // workspace provisioning via TaskExecutor. This is important for
    // overlay and snapshot modes which require proper workspace setup.
    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: caps
            .available_working_copy_modes()
            .into_iter()
            .map(String::from)
            .collect(),
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(60),
        // Use RestApi mode for regular matrix tests (tests full server integration)
        // NativeTui tests are in dedicated test files (matrix_native_tui.rs)
        execution_modes: vec![
            acp_client_runs_scenario::sandboxed_matrix_runner::ExecutionMode::RestApi,
        ],
        ..Default::default()
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("Matrix test infrastructure should not fail");

    info!("{}", results.detailed_report());

    // At least one mode should pass
    assert!(
        results.has_passes() || results.skipped_count() == results.cells.len(),
        "At least one mode should pass or all should be skipped"
    );

    // No hard failures (skips are OK)
    assert!(
        !results.has_failures(),
        "No modes should fail: {}",
        results.detailed_report()
    );
}

/// Test simple scenario with different sandbox profiles.
///
/// This test verifies that scenarios work with and without sandbox enabled.
#[tokio::test(flavor = "multi_thread")]
async fn test_simple_with_sandbox_profiles() {
    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    let mut profiles = vec![SandboxProfile::Disabled];
    if caps.sandbox_ready {
        profiles.push(SandboxProfile::NetworkIsolated);
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        // Use only in_place for sandbox testing to isolate variables
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: profiles,
        timeout: Duration::from_secs(30),
        ..Default::default()
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("Matrix test infrastructure should not fail");

    info!("{}", results.detailed_report());

    // Disabled profile should always work
    assert!(
        results.has_passes() || results.skipped_count() > 0,
        "Disabled sandbox profile should work"
    );
}

/// Test event parity across working copy modes.
///
/// This test verifies that different working copy modes produce similar
/// event sequences for the same scenario.
#[tokio::test(flavor = "multi_thread")]
async fn test_event_parity_across_modes() {
    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Test with at least two modes to verify parity
    let modes = caps.available_working_copy_modes();
    if modes.len() < 2 {
        warn!("SKIP: Need at least 2 working copy modes for parity testing");
        return;
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes.into_iter().map(String::from).collect(),
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(30),
        ..Default::default()
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("Matrix test infrastructure should not fail");

    info!("{}", results.detailed_report());

    // Check event parity if we have multiple passing cells
    if results.passed_count() >= 2 {
        assert!(
            results.has_event_parity(),
            "Event parity check failed across working copy modes"
        );
    }
}

/// Covers the Grok real-agent cell in the simple REST API sandbox matrix.
#[tokio::test(flavor = "multi_thread")]
async fn test_grok_simple_rest_api_matrix_cell() {
    require_grok_matrix_prerequisites();

    let scenario_path = repo_root().join("tests/scenarios/e2e/simple_text.yaml");
    assert!(
        scenario_path.exists(),
        "Scenario file not found at {}",
        scenario_path.display()
    );

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::Grok],
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120),
        execution_modes: vec![ExecutionMode::RestApi],
        snapshot_preference: Vec::new(),
        log_dir: Some(repo_root().join("target/m13-grok-matrix-logs/simple")),
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("Grok simple REST matrix infrastructure should not fail");

    info!("{}", results.detailed_report());

    assert_eq!(results.cells.len(), 1);
    assert_eq!(results.skipped_count(), 0, "Grok cell must not be skipped");
    assert_eq!(results.failed_count(), 0, "{}", results.detailed_report());
    assert_eq!(results.passed_count(), 1, "{}", results.detailed_report());
    assert!(
        !results.cells[0].events.is_empty(),
        "Grok simple REST cell must emit events"
    );
}

/// Covers the AntiGravity real-agent cell in the simple REST API sandbox matrix.
#[tokio::test(flavor = "multi_thread")]
async fn test_antigravity_simple_rest_api_matrix_cell() {
    require_antigravity_matrix_prerequisites();

    let scenario_path = repo_root().join("tests/scenarios/e2e/simple_text.yaml");
    assert!(
        scenario_path.exists(),
        "Scenario file not found at {}",
        scenario_path.display()
    );

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::AntiGravity],
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120),
        execution_modes: vec![ExecutionMode::RestApi],
        snapshot_preference: Vec::new(),
        log_dir: Some(repo_root().join("target/m13-antigravity-matrix-logs/simple")),
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("AntiGravity simple REST matrix infrastructure should not fail");

    info!("{}", results.detailed_report());

    assert_eq!(results.cells.len(), 1);
    assert_eq!(
        results.skipped_count(),
        0,
        "AntiGravity cell must not be skipped"
    );
    assert_eq!(results.failed_count(), 0, "{}", results.detailed_report());
    assert_eq!(results.passed_count(), 1, "{}", results.detailed_report());
    assert!(
        !results.cells[0].events.is_empty(),
        "AntiGravity simple REST cell must emit events"
    );
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    /// Test that capabilities can be detected without error.
    #[test]
    fn test_capabilities_detection() {
        let caps = TestFilesystemCapabilities::detect();

        // Should always have at least in_place and git_worktree
        assert!(caps.is_mode_available("in_place"));
        assert!(caps.is_mode_available("git_worktree"));

        info!("Detected capabilities: {}", caps.summary());
    }

    /// Test that config builder works correctly.
    #[test]
    fn test_config_builder() {
        let caps = TestFilesystemCapabilities::detect();

        let config = SandboxedMatrixConfig::default()
            .with_detected_modes(&caps)
            .with_agents(vec![AgentType::MockAgent])
            .with_timeout(Duration::from_secs(60));

        assert!(!config.working_copy_modes.is_empty());
        assert_eq!(config.agents.len(), 1);
        assert_eq!(config.timeout, Duration::from_secs(60));
    }
}
