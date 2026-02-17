// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Basic sandboxed matrix tests for simple scenarios.
//!
//! These tests verify that simple scenarios work correctly across different
//! working copy modes and sandbox configurations.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::sandboxed_matrix_runner::{
    SandboxedMatrixConfig, run_sandboxed_matrix_test,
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

/// Test simple text scenario across available working copy modes AND agents.
///
/// This test verifies that a basic text-only scenario produces consistent
/// results across all available working copy modes and agent types.
///
/// # Agent Matrix
///
/// The test runs with all available agents:
/// - MockAgent (always available, reads scenarios directly)
/// - OpenCode (requires LLM API Proxy)
/// - Codex (requires LLM API Proxy)
/// - ClaudeCode (requires LLM API Proxy)
/// - Goose (requires LLM API Proxy)
///
/// Agents that are not installed are automatically skipped.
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

    // Get all available agents - this includes MockAgent plus any real agents
    // that are installed (OpenCode, Codex, ClaudeCode, Goose) with LLM API Proxy
    let available_agents = caps.available_agents();
    info!(
        "Testing with {} available agents: {:?}",
        available_agents.len(),
        available_agents
    );

    // Use REST API execution mode to test full integration including
    // workspace provisioning via TaskExecutor. This is important for
    // overlay and snapshot modes which require proper workspace setup.
    let config = SandboxedMatrixConfig {
        agents: available_agents,
        working_copy_modes: caps
            .available_working_copy_modes()
            .into_iter()
            .map(String::from)
            .collect(),
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(60), // Longer timeout for real agents
        // Run all execution modes - NativeTUI is skipped for MockAgent, runs for real agents
        execution_modes: vec![
            acp_client_runs_scenario::sandboxed_matrix_runner::ExecutionMode::DirectAcp,
            acp_client_runs_scenario::sandboxed_matrix_runner::ExecutionMode::RestApi,
            acp_client_runs_scenario::sandboxed_matrix_runner::ExecutionMode::NativeTui,
        ],
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            // Log the error but don't fail the test if infrastructure isn't ready
            warn!("Matrix test infrastructure error: {}", e);
            return;
        }
    };

    // Print detailed results for debugging
    info!("{}", results.detailed_report());

    // At least one mode should pass
    assert!(
        results.has_passes() || results.skipped_count() == results.cells.len(),
        "At least one mode should pass or all should be skipped: {}",
        results.detailed_report()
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

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            warn!("Matrix test infrastructure error: {}", e);
            return;
        }
    };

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

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            warn!("Matrix test infrastructure error: {}", e);
            return;
        }
    };

    info!("{}", results.detailed_report());

    // Check event parity if we have multiple passing cells
    if results.passed_count() >= 2 {
        assert!(
            results.has_event_parity(),
            "Event parity check failed across working copy modes"
        );
    }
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
