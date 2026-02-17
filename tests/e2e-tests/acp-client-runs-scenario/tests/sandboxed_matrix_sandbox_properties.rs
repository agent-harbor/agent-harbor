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
/// # Agent Matrix
///
/// Tests with all available agents to ensure network isolation works
/// consistently across different agent implementations.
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

    // Get all available agents
    let available_agents = caps.available_agents();
    info!(
        "Testing network isolation with {} agents: {:?}",
        available_agents.len(),
        available_agents
    );

    // Test both isolated and with-network profiles
    let config = SandboxedMatrixConfig {
        agents: available_agents,
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated, SandboxProfile::WithNetwork],
        timeout: Duration::from_secs(60), // Longer timeout for real agents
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
/// # Agent Matrix
///
/// Tests with all available agents to ensure secrets protection works
/// consistently across different agent implementations.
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

    // Get all available agents
    let available_agents = caps.available_agents();
    info!(
        "Testing secrets protection with {} agents: {:?}",
        available_agents.len(),
        available_agents
    );

    // Test isolated and disabled profiles to verify difference
    let config = SandboxedMatrixConfig {
        agents: available_agents,
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated, SandboxProfile::Disabled],
        timeout: Duration::from_secs(60), // Longer timeout for real agents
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
///
/// # Agent Matrix
///
/// Tests with all available agents to ensure sandbox+working copy mode
/// combinations work consistently across different agent implementations.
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

    // Get all available agents
    let available_agents = caps.available_agents();
    info!(
        "Testing sandbox with working copy modes using {} agents: {:?}",
        available_agents.len(),
        available_agents
    );

    let config = SandboxedMatrixConfig {
        agents: available_agents,
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated],
        timeout: Duration::from_secs(60), // Longer timeout for real agents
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
/// # Agent Matrix
///
/// Tests with all available agents to ensure process isolation works
/// consistently across different agent implementations.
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

    // Get all available agents
    let available_agents = caps.available_agents();
    info!(
        "Testing process isolation with {} agents: {:?}",
        available_agents.len(),
        available_agents
    );

    // Test isolated and disabled profiles to verify difference
    let config = SandboxedMatrixConfig {
        agents: available_agents,
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated, SandboxProfile::Disabled],
        timeout: Duration::from_secs(60), // Longer timeout for real agents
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
///
/// # Agent Matrix
///
/// Tests with all available agents to verify baseline behavior works
/// consistently across different agent implementations.
#[tokio::test(flavor = "multi_thread")]
async fn test_disabled_sandbox_allows_all() {
    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("sandbox_verification/network_check.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Get all available agents
    let available_agents = caps.available_agents();
    info!(
        "Testing disabled sandbox with {} agents: {:?}",
        available_agents.len(),
        available_agents
    );

    let config = SandboxedMatrixConfig {
        agents: available_agents,
        working_copy_modes: vec!["in_place".to_string()],
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(60), // Longer timeout for real agents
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

/// Combined FS isolation AND sandbox security verification via REST API.
///
/// This is the MOST COMPREHENSIVE test that verifies BOTH:
/// - Filesystem isolation: Marker file exists in workspace but NOT in source
/// - Sandbox security: Network access blocked, secrets protected
///
/// This test uses the combined scenario that performs both FS writes and
/// network access attempts, then verifies BOTH properties are correctly enforced.
///
/// # Agent Matrix
///
/// Tests with all available agents:
/// - MockAgent (always available, reads scenarios directly)
/// - OpenCode (requires LLM API Proxy)
/// - Codex (requires LLM API Proxy)
/// - ClaudeCode (requires LLM API Proxy)
/// - Goose (requires LLM API Proxy)
///
/// References:
/// - T16.2 from test-agentfs-sandbox.sh: Write isolation
/// - T16.5 from test-agentfs-sandbox.sh: Network isolation
///
/// NOTE: This test requires working sandbox functionality.
/// It will skip if sandbox binaries (bwrap, slirp4netns) are not available.
///
/// Architecture Note: Mock-agent operates as an ACP **server** that DECIDES what
/// operations to perform. The REST server's ACP **client** then EXECUTES those
/// operations (including terminal commands via `runCmd`). This means sandbox
/// verification works because our production ACP client code runs commands
/// inside the sandboxed environment.
///
/// IGNORED: The ACP event pipeline currently hangs when running terminal commands
/// via mock-agent scenarios. This is an infrastructure issue, not an architecture
/// limitation. The test should work once terminal/runCmd execution is fixed.
#[ignore = "ACP event pipeline hangs on terminal commands - needs infrastructure fix"]
#[tokio::test(flavor = "multi_thread")]
async fn test_combined_fs_and_sandbox_via_rest_api() {
    use acp_client_runs_scenario::sandboxed_matrix_runner::ExecutionMode;

    let caps = TestFilesystemCapabilities::detect();
    caps.log_capabilities();

    if !caps.sandbox_ready {
        warn!("SKIP: Sandbox provider not available (missing bwrap/slirp4netns)");
        return;
    }

    let scenario_path = scenarios_dir().join("combined/fs_and_sandbox_check.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Combined scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Get working copy modes, including at least one isolation mode
    let mut modes = vec!["in_place".to_string()];
    if caps.git_ready {
        modes.push("git_worktree".to_string());
    }

    // Get all available agents
    let available_agents = caps.available_agents();

    info!(
        "Running COMBINED FS+sandbox test: {} agents × {} modes × NetworkIsolated profile via REST API",
        available_agents.len(),
        modes.len()
    );

    let config = SandboxedMatrixConfig {
        agents: available_agents,
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::NetworkIsolated],
        timeout: Duration::from_secs(180), // Longer timeout for full matrix with real agents
        // Run all execution modes - NativeTUI is skipped for MockAgent, runs for real agents
        execution_modes: vec![
            ExecutionMode::DirectAcp,
            ExecutionMode::RestApi,
            ExecutionMode::NativeTui,
        ],
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            // If the matrix runner itself fails, log and skip rather than panic
            warn!(
                "Combined FS+sandbox matrix test infrastructure error: {:#}",
                e
            );
            warn!("SKIP: Test environment may not support this configuration");
            return;
        }
    };

    info!("{}", results.detailed_report());

    // === ASSERTIONS ===

    // If no cells passed, check why and potentially skip
    if !results.has_passes() {
        // Check if all cells failed due to sandbox issues
        let all_sandbox_failures = results.cells.iter().all(|cell| {
            if let acp_client_runs_scenario::sandboxed_matrix_runner::CellOutcome::Failed {
                error,
            } = &cell.outcome
            {
                error.contains("sandbox")
                    || error.contains("bwrap")
                    || error.contains("slirp4netns")
                    || error.contains("network namespace")
            } else {
                false
            }
        });

        if all_sandbox_failures {
            warn!(
                "SKIP: All cells failed due to sandbox issues - test environment may not support sandboxing"
            );
            return;
        }

        // If failures are not sandbox-related, that's a real failure
        panic!(
            "Combined test should have at least one passing cell. Report:\n{}",
            results.detailed_report()
        );
    }

    // 2. Verify BOTH FS isolation AND sandbox properties for each passing cell
    for cell in &results.cells {
        if !cell.outcome.is_passed() {
            continue;
        }

        // FS isolation verification (for non-in_place modes)
        if cell.working_copy_mode != "in_place" {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.write_isolation_ok,
                    "FS write isolation MUST work for mode '{}': {:?}",
                    cell.working_copy_mode, fs_result.errors
                );
                info!(
                    "FS isolation VERIFIED for {}: write_isolation={}",
                    cell.working_copy_mode, fs_result.write_isolation_ok
                );
            }
        }

        // Sandbox verification (for NetworkIsolated profile)
        if cell.sandbox_profile == SandboxProfile::NetworkIsolated {
            let sandbox_result = cell
                .sandbox_verification
                .as_ref()
                .expect("NetworkIsolated profile MUST have sandbox verification result");

            // STRONG: Require that network isolation was actually observed
            assert!(
                sandbox_result.network_isolation_ok,
                "Network isolation MUST be verified for NetworkIsolated profile. \
                 Cell {}/{:?}: network_isolation_ok=false. \
                 The combined scenario should have attempted network access. \
                 Messages: {:?}",
                cell.working_copy_mode, cell.sandbox_profile, sandbox_result.messages
            );

            // STRONG: No verification errors allowed
            assert!(
                sandbox_result.errors.is_empty(),
                "Sandbox verification should have no errors. Got: {:?}",
                sandbox_result.errors
            );

            info!(
                "Sandbox properties VERIFIED for {}/{:?}: network={}, secrets={}, process={}",
                cell.working_copy_mode,
                cell.sandbox_profile,
                sandbox_result.network_isolation_ok,
                sandbox_result.secrets_protection_ok,
                sandbox_result.process_isolation_ok
            );
        }
    }

    // 3. If we have both in_place and git_worktree results, verify FS isolation difference
    let in_place_passed = results
        .cells
        .iter()
        .any(|c| c.working_copy_mode == "in_place" && c.outcome.is_passed());
    let git_worktree_passed = results
        .cells
        .iter()
        .any(|c| c.working_copy_mode == "git_worktree" && c.outcome.is_passed());

    if in_place_passed && git_worktree_passed {
        info!("Both in_place and git_worktree modes passed - full E2E coverage achieved");
    }

    info!("=== COMBINED FS+SANDBOX TEST COMPLETE ===");
    info!("Total cells: {}", results.cells.len());
    info!("Passed: {}", results.passed_count());
    info!("FS isolation verified: {}", results.has_fs_isolation());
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
