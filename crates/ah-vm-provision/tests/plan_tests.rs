// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock tests for provisioning plans.
//!
//! These tests use MockRemoteExecutor to script full provisioning sequences
//! and verify:
//! - Correct commands are sent in the right order
//! - Steps are skipped when preconditions are met
//! - OS context is properly propagated between steps
//! - M5C: Follower install and fleet enrollment steps work correctly

use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};
use ah_vm_provision::{
    EnrollmentConfig, FollowerConfig, PlanSummary, ProvisionPlan, ProvisionStep, StepStatus,
    steps::{
        FleetEnrollStep, FollowerInstallStep, NixInstallStep, OsDetectionStep, WorkspaceSetupStep,
    },
};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

const TEST_PUBLIC_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI... test@example.com";
const NIX_SOURCE: &str =
    ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true";

/// Script a mock executor for a complete Linux provisioning sequence.
fn script_linux_provisioning_sequence(mock: &mut MockRemoteExecutor) {
    // OS detection.
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0-generic\n"));

    // Nix already installed (idempotent).
    mock.script_response(
        ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
        ScriptedResponse::success("nix (Nix) 2.18.1\n"),
    );

    // Build prerequisites already installed.
    mock.script_response(
        "git --version",
        ScriptedResponse::success("git version 2.40.0\n"),
    );
    mock.script_response("curl --version", ScriptedResponse::success("curl 8.0.0\n"));
    mock.script_response(
        "rsync --version",
        ScriptedResponse::success("rsync version 3.2.7\n"),
    );

    // SSH key already in authorized_keys.
    let key_id = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI...";
    mock.script_response(
        &format!(
            "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
            key_id
        ),
        ScriptedResponse::success(&format!("{}\n", TEST_PUBLIC_KEY)),
    );

    // Workspace already exists.
    mock.script_response(
        "test -d ~/workspace && echo 'exists' || true",
        ScriptedResponse::success("exists\n"),
    );
}

/// Verify the standard plan contains all expected steps.
#[test]
fn test_standard_plan_step_count() {
    let plan = ProvisionPlan::standard(TEST_PUBLIC_KEY);

    assert_eq!(plan.step_count(), 5);

    let names = plan.step_names();
    assert_eq!(names[0], "OsDetection");
    assert_eq!(names[1], "NixInstall");
    assert_eq!(names[2], "BuildPrerequisites");
    assert_eq!(names[3], "SshKeySetup");
    assert_eq!(names[4], "WorkspaceSetup");
}

/// Verify an empty plan returns an error.
#[tokio::test]
async fn test_empty_plan_error() {
    let plan = ProvisionPlan::new();
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    let result = plan.execute(&mock).await;
    assert!(result.is_err());
}

/// Verify a fully provisioned system results in all steps being skipped
/// (except OS detection which always runs).
#[tokio::test]
async fn test_idempotent_provisioning_all_skipped() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    script_linux_provisioning_sequence(&mut mock);

    let plan = ProvisionPlan::standard(TEST_PUBLIC_KEY);
    let results = plan.execute(&mock).await.unwrap();

    assert_eq!(results.len(), 5);

    // OS detection always completes.
    assert_eq!(results[0].step_name, "OsDetection");
    assert_eq!(results[0].status, StepStatus::Completed);

    // All other steps should be skipped.
    assert_eq!(results[1].step_name, "NixInstall");
    assert_eq!(results[1].status, StepStatus::Skipped);

    assert_eq!(results[2].step_name, "BuildPrerequisites");
    assert_eq!(results[2].status, StepStatus::Skipped);

    assert_eq!(results[3].step_name, "SshKeySetup");
    assert_eq!(results[3].status, StepStatus::Skipped);

    assert_eq!(results[4].step_name, "WorkspaceSetup");
    assert_eq!(results[4].status, StepStatus::Skipped);
}

/// Verify command ordering - OS detection must run before other steps.
#[tokio::test]
async fn test_os_detection_runs_first() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // OS detection succeeds.
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0\n"));

    let mut plan = ProvisionPlan::new();
    let os_detect = Arc::new(OsDetectionStep::new());
    plan.add_step(os_detect);

    let results = plan.execute(&mock).await.unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].step_name, "OsDetection");
    assert!(results[0].is_success());

    // Verify commands were executed in order.
    let commands = mock.recorded_commands();
    assert!(commands[0].contains("uname -s"));
}

/// Verify that when Nix install fails, subsequent steps still run.
#[tokio::test]
async fn test_plan_continues_after_step_failure() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // OS detection succeeds.
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0\n"));

    // Nix not installed.
    mock.script_response(
        ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
        ScriptedResponse::failure(127, "command not found"),
    );

    // Nix installation fails.
    mock.script_response(
        "curl -L https://nixos.org/nix/install | sh -s -- --daemon --yes",
        ScriptedResponse::failure(1, "Permission denied"),
    );

    // Workspace check still runs.
    mock.script_response(
        "test -d ~/workspace && echo 'exists' || true",
        ScriptedResponse::success("exists\n"),
    );

    // Create a minimal plan with just OS detection, Nix, and workspace.
    let mut plan = ProvisionPlan::new();
    let os_detect = Arc::new(OsDetectionStep::new());
    let nix_install = Arc::new(NixInstallStep::new());
    let workspace = Arc::new(WorkspaceSetupStep::new());

    plan.add_step(os_detect);
    plan.add_step(nix_install);
    plan.add_step(workspace);

    let results = plan.execute(&mock).await.unwrap();

    // All steps should have run.
    assert_eq!(results.len(), 3);

    // OS detection succeeded.
    assert_eq!(results[0].status, StepStatus::Completed);

    // Nix failed.
    assert_eq!(results[1].status, StepStatus::Failed);

    // Workspace was skipped (already exists).
    assert_eq!(results[2].status, StepStatus::Skipped);
}

/// Verify PlanSummary correctly aggregates results.
#[test]
fn test_plan_summary_aggregation() {
    use ah_vm_provision::StepResult;
    use std::time::Duration;

    let results = vec![
        StepResult::completed("OsDetection", "Detected Linux", Duration::from_secs(1)),
        StepResult::skipped(
            "NixInstall",
            "Already installed",
            Duration::from_millis(100),
        ),
        StepResult::skipped(
            "BuildPrerequisites",
            "All present",
            Duration::from_millis(200),
        ),
        StepResult::failed("SshKeySetup", "Permission denied", Duration::from_secs(2)),
        StepResult::unsupported("SomeStep", "Not supported", Duration::from_millis(10)),
    ];

    let summary = PlanSummary::from_results(results, Duration::from_secs(5));

    assert_eq!(summary.total_steps, 5);
    assert_eq!(summary.completed, 1);
    assert_eq!(summary.skipped, 2);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.unsupported, 1);
    assert!(!summary.success); // Has a failure.
    assert_eq!(summary.duration_ms, 5000);
}

/// Verify PlanSummary reports success when no failures.
#[test]
fn test_plan_summary_success() {
    use ah_vm_provision::StepResult;
    use std::time::Duration;

    let results = vec![
        StepResult::completed("OsDetection", "Done", Duration::from_secs(1)),
        StepResult::skipped(
            "NixInstall",
            "Already installed",
            Duration::from_millis(100),
        ),
        StepResult::unsupported("WindowsOnly", "Not supported", Duration::from_millis(10)),
    ];

    let summary = PlanSummary::from_results(results, Duration::from_secs(2));

    assert_eq!(summary.total_steps, 3);
    assert!(summary.success); // No failures = success.
}

/// Verify verify mode checks preconditions without executing.
#[tokio::test]
async fn test_verify_mode() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // OS detection (runs in verify mode).
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0\n"));

    // Workspace exists (precondition check).
    mock.script_response(
        "test -d ~/workspace && echo 'exists' || true",
        ScriptedResponse::success("exists\n"),
    );

    let mut plan = ProvisionPlan::new();
    let os_detect = Arc::new(OsDetectionStep::new());
    let workspace = Arc::new(WorkspaceSetupStep::new());

    plan.add_step(os_detect);
    plan.add_step(workspace);

    let results = plan.verify(&mock).await.unwrap();

    // Should have results for both steps.
    assert_eq!(results.len(), 2);

    // OS detection runs in verify mode.
    assert_eq!(results[0].step_name, "OsDetection");
    assert_eq!(results[0].status, StepStatus::Completed);

    // Workspace would be skipped (already exists).
    assert_eq!(results[1].step_name, "WorkspaceSetup");
    assert_eq!(results[1].status, StepStatus::Skipped);
}

/// Verify commands are recorded correctly for analysis.
#[tokio::test]
async fn test_command_recording() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0\n"));

    let mut plan = ProvisionPlan::new();
    plan.add_step(Arc::new(OsDetectionStep::new()));

    let _ = plan.execute(&mock).await.unwrap();

    // Verify commands were recorded.
    let commands = mock.recorded_commands();
    assert!(commands.iter().any(|c| c.contains("uname -s")));
    assert!(commands.iter().any(|c| c.contains("uname -r")));
}

/// Verify Windows handling - Nix should return Unsupported.
#[tokio::test]
async fn test_windows_nix_unsupported() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // OS detection returns Windows.
    mock.script_response("uname -s", ScriptedResponse::failure(1, "not found"));
    mock.script_response(
        "powershell -Command \"Write-Output Windows\"",
        ScriptedResponse::success("Windows\n"),
    );
    mock.script_response(
        "powershell -Command \"(Get-WmiObject -Class Win32_OperatingSystem).Version\"",
        ScriptedResponse::success("10.0.19045\n"),
    );

    // Build prereqs check.
    mock.script_response("git --version", ScriptedResponse::success("git 2.40.0\n"));
    mock.script_response("curl --version", ScriptedResponse::success("curl 8.0.0\n"));
    mock.script_response(
        "rsync --version",
        ScriptedResponse::success("rsync 3.2.7\n"),
    );

    // SSH key check (Windows path).
    let key_id = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI...";
    mock.script_response(
        &format!(
            "if (Test-Path ~\\.ssh\\authorized_keys) {{ Get-Content ~\\.ssh\\authorized_keys | Select-String -Pattern '{}' -SimpleMatch }}",
            key_id.replace("'", "''")
        ),
        ScriptedResponse::success(&format!("{}\n", TEST_PUBLIC_KEY)),
    );

    // Workspace check (Windows path).
    mock.script_response(
        "if (Test-Path 'C:\\workspace' -PathType Container) { Write-Output 'exists' }",
        ScriptedResponse::success("exists\n"),
    );

    let plan = ProvisionPlan::standard(TEST_PUBLIC_KEY);
    let results = plan.execute(&mock).await.unwrap();

    // Find Nix install step.
    let nix_result = results.iter().find(|r| r.step_name == "NixInstall").unwrap();
    assert_eq!(nix_result.status, StepStatus::Unsupported);
    assert!(nix_result.message.contains("not supported on Windows"));
}

// ===========================================================================
// M5C: Full Provision Plan Tests (including follower install and enrollment)
// ===========================================================================

/// Script a mock executor for a full provisioning sequence including follower and enrollment.
fn script_full_provisioning_sequence(mock: &mut MockRemoteExecutor) {
    // OS detection.
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0-generic\n"));

    // Nix already installed.
    mock.script_response(
        &format!("{}; nix --version", NIX_SOURCE),
        ScriptedResponse::success("nix (Nix) 2.18.1\n"),
    );

    // Build prerequisites already installed.
    mock.script_response(
        "git --version",
        ScriptedResponse::success("git version 2.40.0\n"),
    );
    mock.script_response("curl --version", ScriptedResponse::success("curl 8.0.0\n"));
    mock.script_response(
        "rsync --version",
        ScriptedResponse::success("rsync version 3.2.7\n"),
    );

    // SSH key already in authorized_keys.
    let key_id = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI...";
    mock.script_response(
        &format!(
            "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
            key_id
        ),
        ScriptedResponse::success(&format!("{}\n", TEST_PUBLIC_KEY)),
    );

    // Workspace already exists.
    mock.script_response(
        "test -d ~/workspace && echo 'exists' || true",
        ScriptedResponse::success("exists\n"),
    );

    // ah-followerd already installed.
    mock.script_response(
        &format!("{}; ah-followerd --version", NIX_SOURCE),
        ScriptedResponse::success("ah-followerd 1.0.0\n"),
    );

    // Fleet enrollment - host already enrolled (status check).
    mock.script_response(
        &format!(
            "{}; ah-followerd status --fleet 'dev-fleet' --name 'test-host'",
            NIX_SOURCE
        ),
        ScriptedResponse::success("enrolled\n"),
    );
}

/// Verify full plan contains all expected steps including follower and enrollment.
#[test]
fn test_full_plan_step_count() {
    let follower_config = FollowerConfig::default();
    let enrollment_config = EnrollmentConfig {
        fleet_name: "dev-fleet".to_string(),
        host_name_template: "{hostname}".to_string(),
        tags: vec!["arch=x86_64".to_string()],
        enrollment_records_dir: PathBuf::from("/tmp/enrollments"),
    };

    let plan = ProvisionPlan::full(
        TEST_PUBLIC_KEY,
        &follower_config,
        &enrollment_config,
        "test-host",
    );

    assert_eq!(plan.step_count(), 7);

    let names = plan.step_names();
    assert_eq!(names[0], "OsDetection");
    assert_eq!(names[1], "NixInstall");
    assert_eq!(names[2], "BuildPrerequisites");
    assert_eq!(names[3], "SshKeySetup");
    assert_eq!(names[4], "WorkspaceSetup");
    assert_eq!(names[5], "FollowerInstall");
    assert_eq!(names[6], "FleetEnroll");
}

/// Verify a fully provisioned system with follower and enrollment already done
/// results in all steps being skipped (except OS detection).
#[tokio::test]
async fn test_full_plan_idempotent_all_skipped() {
    let temp_dir = TempDir::new().unwrap();

    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    script_full_provisioning_sequence(&mut mock);

    // Create a pre-existing enrollment record.
    let enrollment_record = ah_vm_provision::EnrollmentRecord::new(
        "test-host",
        "dev-fleet",
        ah_vm_provision::OperatingSystem::Linux,
        vec!["arch=x86_64".to_string()],
    );
    enrollment_record.save(temp_dir.path()).unwrap();

    let follower_config = FollowerConfig::default();
    let enrollment_config = EnrollmentConfig {
        fleet_name: "dev-fleet".to_string(),
        host_name_template: "{hostname}".to_string(),
        tags: vec!["arch=x86_64".to_string()],
        enrollment_records_dir: temp_dir.path().to_path_buf(),
    };

    let plan = ProvisionPlan::full(
        TEST_PUBLIC_KEY,
        &follower_config,
        &enrollment_config,
        "test-host",
    );

    let results = plan.execute(&mock).await.unwrap();

    assert_eq!(results.len(), 7);

    // OS detection always completes.
    assert_eq!(results[0].step_name, "OsDetection");
    assert_eq!(results[0].status, StepStatus::Completed);

    // All other steps should be skipped.
    for result in results.iter().skip(1) {
        assert!(
            result.status == StepStatus::Skipped,
            "Expected {} to be skipped, but was {:?}",
            result.step_name,
            result.status
        );
    }
}

/// Verify follower install step is invoked with correct commands.
#[tokio::test]
async fn test_follower_install_commands() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // ah-followerd already installed.
    mock.script_response(
        &format!("{}; ah-followerd --version", NIX_SOURCE),
        ScriptedResponse::success("ah-followerd 1.0.0\n"),
    );

    let step = FollowerInstallStep::new();
    step.set_os(ah_vm_provision::OperatingSystem::Linux).await;
    step.set_nix_available(true).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
    assert!(result.message.contains("already installed"));
}

/// Verify fleet enrollment step is invoked and record is saved.
#[tokio::test]
async fn test_fleet_enrollment_saves_record() {
    let temp_dir = TempDir::new().unwrap();
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // Not enrolled yet (status check fails).
    mock.script_response(
        &format!(
            "{}; ah-followerd status --fleet 'dev-fleet' --name 'test-host'",
            NIX_SOURCE
        ),
        ScriptedResponse::failure(1, "not enrolled"),
    );

    // Enrollment succeeds.
    mock.script_response(
        &format!(
            "{}; ah-followerd enroll --fleet 'dev-fleet' --name 'test-host' --os linux --tag 'arch=x86_64'",
            NIX_SOURCE
        ),
        ScriptedResponse::success(""),
    );

    let step = FleetEnrollStep::new("dev-fleet", "test-host", vec!["arch=x86_64".to_string()])
        .with_enrollment_dir(temp_dir.path());
    step.set_os(ah_vm_provision::OperatingSystem::Linux).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Completed);
    assert!(result.message.contains("enrolled"));

    // Verify record was saved.
    let record_path = temp_dir.path().join("test-host.json");
    assert!(record_path.exists());
}

/// Verify verify mode on full plan.
#[tokio::test]
async fn test_full_plan_verify_mode() {
    let temp_dir = TempDir::new().unwrap();
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // OS detection for verify mode.
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0\n"));

    // Nix installed.
    mock.script_response(
        &format!("{}; nix --version", NIX_SOURCE),
        ScriptedResponse::success("nix (Nix) 2.18.1\n"),
    );

    // ah-followerd installed.
    mock.script_response(
        &format!("{}; ah-followerd --version", NIX_SOURCE),
        ScriptedResponse::success("ah-followerd 1.0.0\n"),
    );

    // Workspace exists.
    mock.script_response(
        "test -d ~/workspace && echo 'exists' || true",
        ScriptedResponse::success("exists\n"),
    );

    // Build prereqs.
    mock.script_response("git --version", ScriptedResponse::success("git 2.40.0\n"));
    mock.script_response("curl --version", ScriptedResponse::success("curl 8.0.0\n"));
    mock.script_response(
        "rsync --version",
        ScriptedResponse::success("rsync 3.2.7\n"),
    );

    // SSH key.
    let key_id = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI...";
    mock.script_response(
        &format!(
            "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
            key_id
        ),
        ScriptedResponse::success(&format!("{}\n", TEST_PUBLIC_KEY)),
    );

    // Fleet enrollment - status check.
    mock.script_response(
        &format!(
            "{}; ah-followerd status --fleet 'dev-fleet' --name 'test-host'",
            NIX_SOURCE
        ),
        ScriptedResponse::failure(1, "not enrolled"),
    );

    let follower_config = FollowerConfig::default();
    let enrollment_config = EnrollmentConfig {
        fleet_name: "dev-fleet".to_string(),
        host_name_template: "{hostname}".to_string(),
        tags: vec![],
        enrollment_records_dir: temp_dir.path().to_path_buf(),
    };

    let plan = ProvisionPlan::full(
        TEST_PUBLIC_KEY,
        &follower_config,
        &enrollment_config,
        "test-host",
    );

    let results = plan.verify(&mock).await.unwrap();

    // Verify mode should return results for all steps.
    assert_eq!(results.len(), 7);

    // OS detection always runs.
    assert_eq!(results[0].status, StepStatus::Completed);

    // Most steps should be skipped (preconditions satisfied).
    // FleetEnroll should indicate it would be executed.
    let enroll_result = results.iter().find(|r| r.step_name == "FleetEnroll").unwrap();
    assert_eq!(enroll_result.status, StepStatus::Completed); // "Would be executed"
}
