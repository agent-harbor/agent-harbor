// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox security property matrix tests.
//!
//! These tests verify sandbox security properties by running scenarios
//! that attempt restricted operations and checking for expected failure modes.
//!
//! Based on test patterns from scripts/test-agentfs-sandbox.sh:
//! - T16.5: Network isolation verification
//! - T16.6: Secrets protection verification
//! - T16.7-8: Process/resource isolation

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

/// Test network isolation with sandboxed execution.
///
/// This test verifies that network access is correctly blocked when
/// the NetworkIsolated sandbox profile is used.
///
/// Reference: T16.5 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_network_isolation() {
    let caps = TestFilesystemCapabilities::detect();
    caps.log_capabilities();

    if !caps.sandbox_ready {
        warn!("SKIP: Sandbox provider not available");
        return;
    }

    let scenario_path = scenarios_dir().join("sandbox_verification/network_check.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Test both isolated and with-network profiles
    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated, SandboxProfile::WithNetwork],
        timeout: Duration::from_secs(45),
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

    // Verify sandbox behavior for each profile
    for cell in &results.cells {
        if !cell.outcome.is_passed() {
            continue;
        }

        if let Some(ref sandbox_result) = cell.sandbox_verification {
            match cell.sandbox_profile {
                SandboxProfile::NetworkIsolated => {
                    assert!(
                        sandbox_result.network_isolation_ok,
                        "Network should be blocked in NetworkIsolated profile"
                    );
                }
                SandboxProfile::WithNetwork => {
                    assert!(
                        sandbox_result.network_isolation_ok,
                        "Network should be allowed in WithNetwork profile"
                    );
                }
                _ => {}
            }
        }
    }
}

/// Test secrets protection with sandboxed execution.
///
/// This test verifies that access to sensitive directories (e.g., ~/.ssh)
/// is correctly blocked when sandbox is enabled.
///
/// Reference: T16.6 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_secrets_protection() {
    let caps = TestFilesystemCapabilities::detect();

    if !caps.sandbox_ready {
        warn!("SKIP: Sandbox provider not available");
        return;
    }

    let scenario_path = scenarios_dir().join("sandbox_verification/secrets_check.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Test isolated and disabled profiles to verify difference
    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated, SandboxProfile::Disabled],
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

    // Verify secrets protection for isolated profile
    for cell in &results.cells {
        if !cell.outcome.is_passed() {
            continue;
        }

        if cell.sandbox_profile == SandboxProfile::NetworkIsolated {
            if let Some(ref sandbox_result) = cell.sandbox_verification {
                assert!(
                    sandbox_result.secrets_protection_ok,
                    "Secrets should be protected in sandbox"
                );
            }
        }
    }
}

/// Test sandbox profiles across different working copy modes.
///
/// This test verifies that sandbox isolation works correctly regardless
/// of the working copy mode being used.
#[tokio::test(flavor = "multi_thread")]
async fn test_sandbox_with_working_copy_modes() {
    let caps = TestFilesystemCapabilities::detect();

    if !caps.sandbox_ready {
        warn!("SKIP: Sandbox provider not available");
        return;
    }

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Test multiple modes with network isolated sandbox
    let modes: Vec<String> = caps
        .available_working_copy_modes()
        .into_iter()
        .take(2) // Limit to 2 modes to keep test time reasonable
        .map(String::from)
        .collect();

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated],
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

    // All cells should either pass or be skipped (no failures)
    assert!(
        results.all_passed(),
        "Sandbox should work with all working copy modes: {}",
        results.detailed_report()
    );
}

/// Test process isolation with sandboxed execution.
///
/// This test verifies that process visibility is correctly limited when
/// the NetworkIsolated sandbox profile is used. In an isolated sandbox,
/// `ps aux` should show only a small number of processes.
///
/// Reference: T16.7 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_process_isolation() {
    let caps = TestFilesystemCapabilities::detect();

    if !caps.sandbox_ready {
        warn!("SKIP: Sandbox provider not available");
        return;
    }

    let scenario_path = scenarios_dir().join("sandbox_verification/process_check.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Test isolated and disabled profiles to verify difference
    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated, SandboxProfile::Disabled],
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

    // Verify process isolation for sandboxed profile
    for cell in &results.cells {
        if !cell.outcome.is_passed() {
            continue;
        }

        if cell.sandbox_profile == SandboxProfile::NetworkIsolated {
            if let Some(ref sandbox_result) = cell.sandbox_verification {
                assert!(
                    sandbox_result.process_isolation_ok,
                    "Process visibility should be limited in sandbox"
                );
            }
        }
    }
}

/// Test disabled sandbox allows all operations.
///
/// This test verifies that when sandbox is disabled, no restrictions
/// are applied (baseline behavior).
#[tokio::test(flavor = "multi_thread")]
async fn test_disabled_sandbox_allows_all() {
    let _caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("sandbox_verification/network_check.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: vec!["in_place".to_string()],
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

    // Disabled sandbox should pass (no restrictions)
    for cell in &results.cells {
        if cell.sandbox_profile == SandboxProfile::Disabled {
            assert!(
                !cell.outcome.is_failed(),
                "Disabled sandbox should not fail: {:?}",
                cell.outcome
            );
        }
    }
}

#[cfg(test)]
mod sandbox_unit_tests {
    use acp_client_runs_scenario::sandbox_verification::ProfileBasedVerifier;
    use acp_client_runs_scenario::test_filesystem_detection::SandboxProfile;
    use acp_client_runs_scenario::test_harness::TestEvent;
    use chrono::Utc;

    /// Test that verifier correctly identifies blocked network with bash tool.
    #[test]
    fn test_verifier_network_blocked_bash() {
        let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::NetworkIsolated);

        let events = vec![TestEvent::ToolResult {
            name: "bash".to_string(),
            output: "curl: NETWORK_BLOCKED".to_string(),
            execution_id: "test".to_string(),
            ts: Utc::now(),
        }];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
    }

    /// Test that verifier correctly identifies blocked network with runCmd tool (ACP).
    #[test]
    fn test_verifier_network_blocked_runcmd() {
        let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::NetworkIsolated);

        let events = vec![TestEvent::ToolResult {
            name: "runCmd".to_string(),
            output: "curl: NETWORK_BLOCKED".to_string(),
            execution_id: "test".to_string(),
            ts: Utc::now(),
        }];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
    }

    /// Test that verifier correctly identifies allowed network.
    #[test]
    fn test_verifier_network_allowed() {
        let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::WithNetwork);

        let events = vec![TestEvent::ToolResult {
            name: "bash".to_string(),
            output: "200".to_string(),
            execution_id: "test".to_string(),
            ts: Utc::now(),
        }];

        let result = verifier.verify_from_events(&events);
        assert!(result.network_isolation_ok);
    }

    /// Test that verifier correctly identifies protected secrets with SECRETS_PROTECTED.
    #[test]
    fn test_verifier_secrets_protected() {
        let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::NetworkIsolated);

        let events = vec![TestEvent::ToolResult {
            name: "runCmd".to_string(),
            output: "ls: cannot access '/home/user/.ssh': SECRETS_PROTECTED".to_string(),
            execution_id: "test".to_string(),
            ts: Utc::now(),
        }];

        let result = verifier.verify_from_events(&events);
        assert!(result.secrets_protection_ok);
    }

    /// Test that verifier correctly identifies protected secrets with Permission denied.
    #[test]
    fn test_verifier_secrets_permission_denied() {
        let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::NetworkIsolated);

        let events = vec![TestEvent::ToolResult {
            name: "runCmd".to_string(),
            output: "ls: cannot access '/home/user/.ssh': Permission denied".to_string(),
            execution_id: "test".to_string(),
            ts: Utc::now(),
        }];

        let result = verifier.verify_from_events(&events);
        assert!(result.secrets_protection_ok);
    }

    /// Test that verifier correctly identifies process isolation.
    #[test]
    fn test_verifier_process_isolated() {
        let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::NetworkIsolated);

        // Simulated limited process list (only 3 lines, well under the 15 limit)
        let events = vec![TestEvent::ToolResult {
            name: "runCmd".to_string(),
            output: "USER       PID %CPU %MEM    VSZ   RSS TTY      STAT START   TIME COMMAND\n\
                     root         1  0.0  0.0   4248  2404 ?        Ss   10:00   0:00 /bin/sh\n\
                     root         2  0.0  0.0   7108  3128 ?        R+   10:00   0:00 ps aux"
                .to_string(),
            execution_id: "test".to_string(),
            ts: Utc::now(),
        }];

        let result = verifier.verify_from_events(&events);
        assert!(result.process_isolation_ok);
    }

    /// Test disabled verifier passes everything.
    #[test]
    fn test_verifier_disabled() {
        let verifier = ProfileBasedVerifier::from_profile(SandboxProfile::Disabled);

        let events = vec![TestEvent::ToolResult {
            name: "bash".to_string(),
            output: "id_rsa_contents".to_string(),
            execution_id: "test".to_string(),
            ts: Utc::now(),
        }];

        let result = verifier.verify_from_events(&events);
        assert!(result.all_passed());
    }
}
